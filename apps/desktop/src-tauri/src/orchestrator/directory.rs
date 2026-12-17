//! NightMail addresses looked up in the registry on this device (`mail::directory`): the recipient of a mail and the
//! sender of one received. The registry is the full contract state from the sidecar (`chain_view`, the same read as
//! `check_name`), kept in memory for a short while and never used once it is too old.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use super::ports::{Chain, Issuer, Relayer};
use super::{OrchError, Orchestrator, Progress, bytes32};
use crate::mail::directory::{
    DirectoryError, LocalPart, Recipient, Registry, SenderRecord, Target, parse_address,
};
use crate::protocol::{AddressKind, NameProblem};

/// A registry read is reused for this long (seconds) while it is still recent enough.
const CACHE_TTL_S: i64 = 30;
/// An address not found in a read older than this (seconds) is looked up again in a new one, so an address
/// registered a moment ago is found, without a full read for every unknown sender.
const RECHECK_AFTER_S: i64 = 5;
/// Pause before looking up again a recipient that may have been created a moment ago: just over
/// [`RECHECK_AFTER_S`], so every look is a new read.
const RECIPIENT_RECHECK: Duration = Duration::from_secs(RECHECK_AFTER_S as u64 + 1);
/// How long such a recipient is waited for (seconds): an address is shown as created once in a block, some 15 to
/// 20 s before the registry read (finalized blocks) has it.
const RECIPIENT_WAIT_S: i64 = 30;

/// The last registry read and when it was made (Unix seconds).
pub(crate) struct CachedRegistry {
    registry: Arc<Registry>,
    fetched_at: i64,
}

/// An orchestrator error while reading the registry, as the UI sees it.
fn registry_error(error: OrchError) -> DirectoryError {
    match error {
        OrchError::StaleState => DirectoryError::RegistryStale,
        OrchError::RegistryChanged => DirectoryError::RegistryChanged,
        OrchError::Clock => DirectoryError::Clock,
        _ => DirectoryError::RegistryUnavailable,
    }
}

impl<C: Chain, I: Issuer, R: Relayer> Orchestrator<C, I, R> {
    /// The NightMail address in `text` and the keys to write to it, from the registry. Case and surrounding spaces do
    /// not matter; the address returned is the one to put in the mail.
    pub async fn resolve_recipient(&self, text: &str) -> Result<Recipient, DirectoryError> {
        let domain = self.d.config.mail_domain.to_ascii_lowercase();
        let (local, mailbox_key) = match parse_address(text, &domain)? {
            LocalPart::Alias(text) => (text, None),
            LocalPart::Mailbox(name) => {
                let (normalized, addr_key) = self.mailbox_key(&name).await?;
                (normalized, Some(addr_key))
            }
        };
        let target = match &mailbox_key {
            Some(addr_key) => Target::Mailbox(addr_key),
            None => Target::Alias(&local),
        };
        let registry = self.registry(CACHE_TTL_S).await?;
        let (registry, found) = match registry.lookup(target) {
            Err(DirectoryError::NotFound) => {
                let again = self.registry(RECHECK_AFTER_S).await?;
                let found = again.lookup(target)?;
                (again, found)
            }
            other => (registry, other?),
        };
        self.note_correspondent(found.addr_key, &format!("{local}@{domain}")).await;
        Ok(Recipient {
            address: format!("{local}@{domain}"),
            addr_key: found.addr_key,
            enc_pk: found.enc_pk,
            auth_pk: found.auth_pk,
            group: Arc::new(registry.kem_group(&found.addr_key)),
        })
    }

    /// [`Self::resolve_recipient`] for sending: a recipient not found that could still be registered
    /// ([`Self::registrable`]) may be an address created a moment ago, shown as created once in a block but not yet in
    /// the registry read, so it is looked up again every few seconds for up to [`RECIPIENT_WAIT_S`] before "not
    /// found", saying so ([`Progress::CheckingRecipient`]).
    pub async fn resolve_new_recipient(&self, text: &str) -> Result<Recipient, DirectoryError> {
        let started = self.now();
        loop {
            match self.resolve_recipient(text).await {
                Err(DirectoryError::NotFound)
                    if self.now().saturating_sub(started) < RECIPIENT_WAIT_S && self.registrable(text).await?.is_some() =>
                {
                    self.emit(Progress::CheckingRecipient);
                    self.sleep(RECIPIENT_RECHECK).await;
                }
                other => return other,
            }
        }
    }

    /// The `authPk` of the sender of a received mail (`e2e::declared_sender`), only if `address` resolves exactly as
    /// [`Self::resolve_recipient`] would resolve it to send (domain exactly the configured one, alias by its full
    /// text, mailbox by `H(name)`, reserved names never), to this same `addr_key`, written byte for byte as the
    /// resolved address, and can receive mail: the address a reply would go to. `Ok(None)` if not (another domain
    /// included); an error only if the registry cannot answer (try again later rather than marking the mail
    /// unverified). With [`crate::mail::directory::sender_resolver`] it becomes the argument of `e2e::open_mail`.
    pub async fn resolve_sender(&self, addr_key: &[u8; 32], address: &str) -> Result<Option<[u8; 32]>, DirectoryError> {
        self.look_up_sender(addr_key, address).await.map(SenderRecord::key)
    }

    /// [`Self::resolve_sender`], telling apart a sender that may still appear in the registry as declared
    /// ([`SenderRecord::NotYetRegistered`]: only a NightMail address the registry does not have, written as it would
    /// be written, and for a mailbox with the `addrKey` of its name) from one that never can
    /// ([`SenderRecord::Refused`]): registered to another `addrKey`, another domain, unusable keys…
    pub async fn look_up_sender(&self, addr_key: &[u8; 32], address: &str) -> Result<SenderRecord, DirectoryError> {
        match self.resolve_recipient(address).await {
            Ok(found) if found.addr_key == *addr_key && found.address == address => Ok(SenderRecord::Key(found.auth_pk)),
            Ok(_) => Ok(SenderRecord::Refused),
            Err(error) if error.is_registry() => Err(error),
            Err(DirectoryError::NotFound) if self.could_be_registered(addr_key, address).await? => {
                Ok(SenderRecord::NotYetRegistered)
            }
            Err(_) => Ok(SenderRecord::Refused),
        }
    }

    /// Whether `address`, not found in the registry, could appear there exactly as declared with `addr_key`: written
    /// byte for byte as the registry would write it and, for a mailbox, `addr_key` = H(name) (a reserved name never).
    /// An alias's `addrKey` cannot be derived from its text, so for an alias its text is checked, and that its suffix
    /// is not already held by another alias (other words with a taken suffix can never be registered).
    async fn could_be_registered(&self, addr_key: &[u8; 32], address: &str) -> Result<bool, DirectoryError> {
        Ok(self
            .registrable(address)
            .await?
            .is_some_and(|(canonical, key)| canonical == address && key.is_none_or(|key| key == *addr_key)))
    }

    /// `text` as the registry would write it and, for a mailbox, its `addrKey`, if it could appear in the registry;
    /// `None` if it never can: not an address of our domain, a reserved name, or an alias whose suffix another alias
    /// already holds (an alias's `addrKey` cannot be derived from its text).
    async fn registrable(&self, text: &str) -> Result<Option<(String, Option<[u8; 32]>)>, DirectoryError> {
        let domain = self.d.config.mail_domain.to_ascii_lowercase();
        let (canonical, key) = match parse_address(text, &domain) {
            Ok(LocalPart::Alias(local)) => {
                // The read `resolve_recipient` has just used (at most a few seconds old).
                if self.registry(RECHECK_AFTER_S).await?.suffix_taken(&local) {
                    return Ok(None);
                }
                (local, None)
            }
            Ok(LocalPart::Mailbox(name)) => match self.mailbox_key(&name).await {
                Ok((normalized, key)) => (normalized, Some(key)),
                Err(error) if error.is_registry() => return Err(error),
                Err(_) => return Ok(None),
            },
            Err(_) => return Ok(None),
        };
        Ok(Some((format!("{canonical}@{domain}"), key)))
    }

    /// Normalised mailbox name and its `addrKey`, hashed by the sidecar (as `check_name` does). A reserved name is
    /// nobody's address.
    async fn mailbox_key(&self, name: &str) -> Result<(String, [u8; 32]), DirectoryError> {
        match self.normalize(name).await {
            Ok((normalized, addr_key)) => {
                Ok((normalized, bytes32(&addr_key).map_err(|_| DirectoryError::RegistryUnavailable)?))
            }
            Err(OrchError::NameRejected { reason: NameProblem::Invalid }) => Err(DirectoryError::InvalidAddress),
            Err(OrchError::NameRejected { .. }) => Err(DirectoryError::NotFound),
            Err(error) => Err(registry_error(error)),
        }
    }

    /// The group the X-Wing key of one of our own addresses is asked for with, as anybody writing to it would ask
    /// (`mail::kem`): from the registry read, never from the mail server.
    pub async fn kem_group(&self, addr_key: &[u8; 32]) -> Result<Arc<crate::mail::directory::KemGroup>, DirectoryError> {
        Ok(Arc::new(self.registry(CACHE_TTL_S).await?.kem_group(addr_key)))
    }

    /// The cached registry if it was read at most `max_age_s` seconds ago and is still recent; otherwise a new read.
    /// A read older than [`crate::mail::directory::MAX_STATE_AGE_MS`], or at a lower height than the cached one (the
    /// indexer went back), is not used: `RegistryStale`.
    async fn registry(&self, max_age_s: i64) -> Result<Arc<Registry>, DirectoryError> {
        // Held across the read: one registry read at a time (the sidecar keeps only the latest snapshot walk).
        let mut cache = self.directory.lock().await;
        let now = self.now();
        if let Some(cached) = cache.as_ref()
            && now.saturating_sub(cached.fetched_at) <= max_age_s
            && cached.registry.check_age(now.saturating_mul(1000)).is_ok()
        {
            return Ok(cached.registry.clone());
        }
        let (view, growth) = self.chain_view_growth().await.map_err(registry_error)?;
        // Below a read this device already pinned (in this session or an earlier one): it may miss addresses.
        if growth == super::pins::Growth::Behind {
            return Err(DirectoryError::RegistryStale);
        }
        let aliases: Vec<String> =
            view.addresses.iter().filter(|a| a.kind == AddressKind::Alias).map(|a| a.addr_key.clone()).collect();
        let texts = self.alias_texts(aliases.clone()).await.map_err(registry_error)?;
        let texts: HashMap<String, String> = aliases.into_iter().zip(texts).collect();
        let registry = Registry::new(view.block_height, view.block_timestamp, &view.addresses, |addr_key| {
            texts.get(addr_key).map(String::as_str)
        })
        .ok_or(DirectoryError::RegistryUnavailable)?;
        registry.check_age(self.now().saturating_mul(1000))?;
        if cache.as_ref().is_some_and(|cached| registry.block_height < cached.registry.block_height) {
            return Err(DirectoryError::RegistryStale);
        }
        let registry = Arc::new(registry);
        *cache = Some(CachedRegistry { registry: registry.clone(), fetched_at: now });
        Ok(registry)
    }
}

#[cfg(test)]
mod tests;
