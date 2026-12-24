//! The X-Wing keys of the addresses (`crate::envelope`), which the mail server keeps and hands out.
//!
//! The registry holds, as `encPk`, only the hash of an address's key (`envelope::kem_key_hash`): the key itself, 1216
//! bytes, is handed in to the mail server by its owner and asked for by whoever writes to the address. The server is
//! not trusted with any of it: a key is used only if its hash is the `encPk` this device has pinned for the address
//! (`orchestrator::pins`), so the server can withhold a key (then the mail does not go: it is never sealed to
//! anything else) but cannot put another in its place.
//!
//! **Asking for a recipient's key** ([`recipient_key`]): only when a mail goes, never while it is written.
//! - A key already stored is used and nobody is asked, ever again.
//! - Otherwise the keys of a whole group are asked for (`directory::KemGroup`: the longest prefix of the recipient's
//!   `addrKey` that at least 50 registered addresses share, every address if there are fewer), on a Tor circuit of
//!   its own, without a signature. The server learns that somebody wants one of at least 50 keys, not which. The
//!   group is fixed by the registry: asking twice for the same recipient asks twice the same.
//! - Every key of the answer whose hash is the pinned `encPk` of its address is stored, not only the recipient's
//!   (decided 2026-12-17). With the recipient's alone, the table would be a list of the people written to, one that
//!   outlives the mail if it is deleted; with the whole group it holds at least 50 addresses for each one, without
//!   dates or order (`store::kem`), which is all a stolen and unlocked device would show. It also spares a request,
//!   and what a request tells the server, when another address of the group is written to later. The price is about
//!   62 KB of disk for each group.
//!
//! **Handing in our own** ([`publish_step`]): after an address is created, and again if the server stops having it.
//! - Each address on a circuit of its own.
//! - The key of an address created a moment ago goes at once, whatever else is going: the registry has just shown
//!   everybody the address and its moment, so a key that follows it says nothing new, and one held back because of
//!   another address would say that its owner has another.
//! - Any other address never goes right after another one (the session's loop spaces them): no registration explains
//!   several old addresses showing up together, which would tell the server that they are one person's.
//! - Whether the server still has a key is learnt as anybody writing to the address would learn it: by asking for
//!   its group, on a circuit of its own, at a moment of its own. Nothing in that request is the owner's.
//! - The key is handed in again only when that answer does not have it.

use std::sync::Arc;
use std::time::Duration;

use super::client::{KemGroupAnswer, KemUpload, MailError, MailboxClient};
use super::directory::{KemGroup, Recipient};
use crate::envelope::{is_usable_kem_public_key, kem_key_hash};
use crate::store::{LocalStore, StoreError};

/// Why a recipient's key could not be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    /// The server did not answer, or asked to wait: to try again later.
    Later,
    /// The server answered, and the group it gave does not have the recipient's key, although the registry has the
    /// address: its owner has not handed it in yet, or the server withholds it.
    Missing,
    /// The server gave a key for the recipient that is not the one the registry names, or that nothing can be sealed
    /// to.
    Mismatch,
    Store,
}

impl From<StoreError> for KeyError {
    fn from(_: StoreError) -> Self {
        Self::Store
    }
}

/// Whether `key` is the X-Wing key the registry names with `enc_pk`, and mail can be sealed to it.
pub fn key_checks_out(key: &[u8], enc_pk: &[u8; 32]) -> bool {
    kem_key_hash(key).is_some_and(|hash| hash == *enc_pk) && is_usable_kem_public_key(key)
}

/// X-Wing keys by the address each is of.
pub type AddressedKeys = Vec<([u8; 32], Vec<u8>)>;

/// What a group's answer holds for the recipient `wanted` (whose pinned `encPk` is `enc_pk`), and every key of it
/// that checks out against the registry's `encPk` of its address in `group`, to be stored. A key for an address the
/// group does not have (registered after our read, or made up) is dropped: nothing says what it should be.
pub fn sift(
    keys: AddressedKeys,
    group: &KemGroup,
    wanted: &[u8; 32],
    enc_pk: &[u8; 32],
) -> (Result<Vec<u8>, KeyError>, AddressedKeys) {
    let mut found = Err(KeyError::Missing);
    let mut keep = Vec::with_capacity(keys.len());
    for (addr_key, key) in keys {
        if addr_key == *wanted {
            // One that checks out is enough, whatever else the server says of the same address.
            if key_checks_out(&key, enc_pk) {
                found = Ok(key.clone());
                keep.push((addr_key, key));
            } else if found.is_err() {
                found = Err(KeyError::Mismatch);
            }
        } else if group.enc_pk(&addr_key).is_some_and(|expected| key_checks_out(&key, expected)) {
            keep.push((addr_key, key));
        }
    }
    keep.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    keep.dedup_by(|a, b| a.0 == b.0);
    (found, keep)
}

/// The X-Wing key to seal mail for `to` with: the stored one, or the one the mail server hands out with its group,
/// checked against the `encPk` the registry holds for the address and stored. See the top of this file.
pub async fn recipient_key(
    client: &MailboxClient,
    store: &Arc<LocalStore>,
    to: &Recipient,
) -> Result<Vec<u8>, KeyError> {
    let (addr_key, enc_pk) = (to.addr_key, to.enc_pk);
    if let Some(key) = store.with(move |s| s.kem_key(&addr_key)).await?
        && key_checks_out(&key, &enc_pk)
    {
        return Ok(key);
    }
    // A first contact: the fake writes ask for a group as often (`cover::Cover::looked_up`).
    let query = to.group.query();
    client.looked_up(&query);
    let keys = match client.kem_group(&query).await {
        Ok(KemGroupAnswer::Keys(keys)) => keys,
        // Our read of the registry and the server's differ: the next try reads it again.
        Ok(KemGroupAnswer::TooLarge) => return Err(KeyError::Later),
        // A server that hands out no keys at all.
        Ok(KemGroupAnswer::NoService) => return Err(KeyError::Missing),
        Err(MailError::Store) => return Err(KeyError::Store),
        Err(_) => return Err(KeyError::Later),
    };
    let (found, keep) = sift(keys, &to.group, &addr_key, &enc_pk);
    if !keep.is_empty() {
        store.with(move |s| s.keep_kem_keys(&keep)).await?;
    }
    found
}

/// When the session's loop looks at an address's key again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublishTimes {
    /// After the server was found to have the key: about once a day.
    pub confirmed: (Duration, Duration),
    /// After a try that could not be made (no network, no registry read, a busy server).
    pub retry: (Duration, Duration),
    /// After the server refused the key for good, or has no way to take it: nothing to do but look much later.
    pub refused: (Duration, Duration),
    /// Between the requests about two different addresses that were not created a moment ago: never one right after
    /// the other.
    pub between: (Duration, Duration),
    /// Before each try for an address created a moment ago, the same for all of them: two whose tries fall due in the
    /// same second do not go at the same instant.
    pub new: (Duration, Duration),
}

impl Default for PublishTimes {
    fn default() -> Self {
        let (minute, hour) = (Duration::from_secs(60), Duration::from_secs(3600));
        Self {
            confirmed: (20 * hour, 28 * hour),
            retry: (2 * minute, 6 * minute),
            refused: (6 * hour, 12 * hour),
            between: (minute, 5 * minute),
            new: (Duration::ZERO, Duration::from_secs(5)),
        }
    }
}

/// What a step did with the key of one of our addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Published {
    /// The server has it.
    Confirmed,
    /// Handed in, but the server does not know the address yet: again after this long.
    Soon(Duration),
    /// Could not be tried now.
    Later,
    /// The server will never take it: the registry names another key for the address, or the server takes no keys.
    Refused,
}

/// Whether the mail server hands out the key `enc_pk` names for our address `addr_key`, asked as anybody writing to
/// it would ask: its group, on a circuit of its own.
pub async fn server_has(
    client: &MailboxClient,
    group: &KemGroup,
    addr_key: &[u8; 32],
    enc_pk: &[u8; 32],
) -> Result<bool, MailError> {
    match client.kem_group(&group.query()).await? {
        KemGroupAnswer::Keys(keys) => {
            Ok(keys.iter().any(|(address, key)| address == addr_key && key_checks_out(key, enc_pk)))
        }
        KemGroupAnswer::NoService => Ok(false),
        KemGroupAnswer::TooLarge => Err(MailError::Protocol),
    }
}

/// One step for the key of our address `addr_key`: with `look` (its group, from the registry), first whether the
/// server already hands it out; if it does not, or nobody looked, the key is handed in.
pub async fn publish_step(
    client: &MailboxClient,
    addr_key: &[u8; 32],
    key: &[u8],
    enc_pk: &[u8; 32],
    look: Option<&KemGroup>,
) -> Published {
    if let Some(group) = look {
        match server_has(client, group, addr_key, enc_pk).await {
            Ok(true) => return Published::Confirmed,
            Ok(false) => {}
            Err(_) => return Published::Later,
        }
    }
    match client.kem_upload(addr_key, key.to_vec()).await {
        Ok(KemUpload::Stored) => Published::Confirmed,
        Ok(KemUpload::UnknownAddress { retry_after }) => Published::Soon(Duration::from_secs(retry_after.clamp(5, 120))),
        Ok(KemUpload::Mismatch | KemUpload::Unusable) => {
            log::error!("mail: the server does not take the key of one of our addresses");
            Published::Refused
        }
        Ok(KemUpload::NoService) => {
            log::warn!("mail: the server takes no keys; mail cannot reach our addresses through it");
            Published::Refused
        }
        Err(_) => Published::Later,
    }
}

#[cfg(test)]
mod tests;
