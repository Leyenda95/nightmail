//! Sending a mail to a NightMail address (`nightmail:e2e`, README §4.3) and keeping it in the local «Sent» store.
//!
//! [`Outbox::send`]:
//! 1. The sending address must be one of ours and not abandoned; subject and body within the format's limits.
//! 2. The recipient is looked up in the registry on this device ([`SendContext::resolve_recipient`], that is
//!    `Orchestrator::resolve_new_recipient`, which waits a little for an address created a moment ago): nobody is
//!    asked which address we are after.
//! 3. The date is the sending address's server time (`GET /v1/time` in a session of its own, `mail::client`), never
//!    the local clock: a clock offset shared by all of a user's addresses would link them. Without it nothing is sent.
//! 4. The mail is signed with the sending address's auth key and sealed to the recipient's `encPk`
//!    (`e2e::seal_mail`), with a random Message-ID.
//! 5. It is saved as `queued` before anything goes out for delivery.
//! 6. Delivery is anonymous (`MailboxClient::deliver`): no signature, no header that says who sends, the app's only
//!    HTTP path (`Transport`: fixed `User-Agent`, no cookies, no redirects, deadlines, one connection per request).
//! 7. The answer becomes the stored state ([`outcome`]). Only a `200` makes it `sent`.
//!
//! Once a mail is `sent`, a copy of it is queued for the sender's own address ([`super::sent_copies`]), so a
//! restore brings «Sent» back; [`Outbox::deliver_batch`] sends it with the other copies of its mailbox when their
//! moment comes.
//!
//! [`Outbox::retry`] signs and seals the same Message-ID and date again (a new envelope: fresh ephemeral key and
//! nonce) and delivers it; the recipient keeps one mail per sender and Message-ID, so a mail delivered twice shows
//! once. A message is delivered by one call at a time.
//!
//! Errors are fixed codes ([`SendError`]): never an address, a subject, a body or server text, and nothing is logged.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use ts_rs::TS;
use zeroize::Zeroizing;

use super::client::{MailboxClient, local_now};
use super::directory::{DirectoryError, Recipient};
use super::privacy::Privacy;
use super::sent_copies::{first_piece, piece_spacing};
use super::sync::SyncTarget;
use super::e2e::{
    self, FIXED_LENGTH, MAX_DATE, MAX_MAIL_LENGTH, MESSAGE_ID_LENGTH, MailBuildError, MailField, OutgoingMail, Party,
};
use crate::crypto::random_bytes;
use crate::store::{
    Address, LocalStore, NewSentMessage, PendingCopy, SendFailure, SentInsert, SentMessage, SentState, StoreError,
};
use crate::transport::{HttpResponse, TransportError};

/// Why a mail was not sent. Nothing was stored and nothing went out for delivery. Fixed codes for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "code", rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum SendError {
    /// The sending address is not one of ours, has been abandoned, or has no full address yet (a restored mailbox
    /// still without its name).
    SenderUnavailable,
    /// The subject is too long or has a character a subject cannot have (a line break, a hidden character).
    SubjectInvalid,
    /// The body has a character a body cannot have (a control or hidden character).
    BodyInvalid,
    /// The mail is larger than 25 MiB.
    MessageTooLarge,
    /// The recipient is not an address.
    RecipientInvalid,
    /// An address outside NightMail: for now only NightMail addresses can be written to.
    RecipientForeignDomain,
    /// No such NightMail address.
    RecipientNotFound,
    /// The address exists but cannot receive mail.
    RecipientUnusable,
    /// The registry cannot be read right now (Midnight, the indexer or the sidecar not answering).
    RegistryUnavailable,
    /// The registry read is too old to trust.
    RegistryStale,
    /// The registry is ahead of the system clock: check the time.
    RegistryClock,
    /// The server's time could not be obtained, and a mail is never dated with the local clock.
    ServerTimeUnavailable,
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "send error: {self:?}")
    }
}

impl std::error::Error for SendError {}

impl From<DirectoryError> for SendError {
    fn from(error: DirectoryError) -> Self {
        match error {
            DirectoryError::InvalidAddress => Self::RecipientInvalid,
            DirectoryError::ForeignDomain => Self::RecipientForeignDomain,
            DirectoryError::NotFound => Self::RecipientNotFound,
            DirectoryError::Unusable => Self::RecipientUnusable,
            DirectoryError::RegistryUnavailable => Self::RegistryUnavailable,
            DirectoryError::RegistryStale => Self::RegistryStale,
            DirectoryError::Clock => Self::RegistryClock,
        }
    }
}

/// An [`Outbox`] call that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxError {
    Send(SendError),
    /// No such sent message (or it belongs to an abandoned address).
    NotFound,
    Store,
}

impl From<SendError> for OutboxError {
    fn from(error: SendError) -> Self {
        Self::Send(error)
    }
}

impl From<StoreError> for OutboxError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound => Self::NotFound,
            _ => Self::Store,
        }
    }
}

type Result<T> = std::result::Result<T, OutboxError>;

/// A recipient looked up in the registry.
pub type Lookup = std::result::Result<Recipient, DirectoryError>;

/// What sending needs from the session: our keys and the registry.
pub trait SendContext: Sync {
    /// The auth seed of one of our addresses (derived from the seed phrase).
    fn auth_seed(&self, address: &Address) -> Option<Zeroizing<[u8; 32]>>;

    /// `Orchestrator::resolve_new_recipient`. If the registry cannot be read at all (Midnight not started),
    /// `RegistryUnavailable`.
    fn resolve_recipient(&self, text: &str) -> impl Future<Output = Lookup> + Send;
}

/// The stored state a delivery answer leads to, and the `Retry-After` (seconds) of a refusal that gives one.
///
/// | Answer | State |
/// |---|---|
/// | `200` | `sent` |
/// | `404` | `failed` `no-recipient` |
/// | `429` | `failed` `rate-limited` (with `Retry-After`) |
/// | `507` | `failed` `mailbox-full` |
/// | `413` | `failed` `too-large` |
/// | `503` | `failed` `chain-unavailable` (with `Retry-After`): the server cannot check the box now |
/// | `502`, `504` (a proxy without the server behind) | `failed` `network` |
/// | `400`, a redirect, anything else | `failed` `failed` |
/// | no answer, deadline, answer cut short | `failed` `network` |
///
/// Every failure can be retried ([`Outbox::retry`]); `network` is the one expected to go away by itself. A `200` whose
/// body is cut short stays `network`: the mail may have arrived, and a retry is harmless (same Message-ID).
pub fn outcome(answer: std::result::Result<HttpResponse, TransportError>) -> (SentState, Option<u64>) {
    let response = match answer {
        Ok(response) => response,
        Err(TransportError::BadUrl) => return (SentState::Failed(SendFailure::Failed), None),
        Err(_) => return (SentState::Failed(SendFailure::Network), None),
    };
    let reason = match response.status {
        200 => return (SentState::Sent, None),
        404 => SendFailure::NoRecipient,
        429 => SendFailure::RateLimited,
        507 => SendFailure::MailboxFull,
        413 => SendFailure::TooLarge,
        503 => SendFailure::ChainUnavailable,
        502 | 504 => SendFailure::Network,
        _ => SendFailure::Failed,
    };
    let waits = matches!(reason, SendFailure::RateLimited | SendFailure::ChainUnavailable);
    (SentState::Failed(reason), response.retry_after.filter(|_| waits))
}

/// The failure a retry stores when the recipient cannot be looked up again.
fn lookup_failure(error: DirectoryError) -> SendFailure {
    match error {
        DirectoryError::InvalidAddress | DirectoryError::ForeignDomain | DirectoryError::NotFound => {
            SendFailure::NoRecipient
        }
        DirectoryError::Unusable => SendFailure::RecipientKey,
        DirectoryError::RegistryUnavailable | DirectoryError::RegistryStale | DirectoryError::Clock => {
            SendFailure::ChainUnavailable
        }
    }
}

/// A mail the format refuses, as the user sees it. The body is the only field without a limit of its own, so a body
/// refusal is "too large" when the whole mail would be over [`MAX_MAIL_LENGTH`].
fn build_error(error: MailBuildError, mail: &OutgoingMail<'_>) -> SendError {
    match error {
        MailBuildError::Field(MailField::Sender) => SendError::SenderUnavailable,
        MailBuildError::Field(MailField::Recipient) => SendError::RecipientInvalid,
        MailBuildError::Field(MailField::Subject) => SendError::SubjectInvalid,
        MailBuildError::Field(MailField::Body) => {
            let length = [mail.sender.address.len(), mail.recipient.address.len(), mail.subject.len(), mail.body.len()]
                .into_iter()
                .fold(FIXED_LENGTH, usize::saturating_add);
            if length > MAX_MAIL_LENGTH { SendError::MessageTooLarge } else { SendError::BodyInvalid }
        }
        // Never from what the user wrote: the date and id come from the server time, the answered id from the store.
        MailBuildError::Field(MailField::Date | MailField::MessageId | MailField::InReplyTo) => {
            SendError::ServerTimeUnavailable
        }
        MailBuildError::RecipientKey => SendError::RecipientUnusable,
    }
}

/// One delivery per key at a time (a Message-ID, or a mailbox for its batch of sent copies): a second call for the
/// same key waits for the first, then sees what it left (a `sent` message, or a copy already on the server, is not
/// delivered again).
struct Locks<K>(Mutex<HashMap<K, Arc<tokio::sync::Mutex<()>>>>);

impl<K> Default for Locks<K> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

struct LockGuard<'a, K: Eq + std::hash::Hash> {
    locks: &'a Locks<K>,
    key: K,
    lock: Arc<tokio::sync::Mutex<()>>,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl<K: Eq + std::hash::Hash + Copy> Locks<K> {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<K, Arc<tokio::sync::Mutex<()>>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn lock(&self, key: K) -> LockGuard<'_, K> {
        let lock = Arc::clone(self.map().entry(key).or_default());
        let guard = Arc::clone(&lock).lock_owned().await;
        LockGuard { locks: self, key, lock, guard: Some(guard) }
    }
}

impl<K: Eq + std::hash::Hash> Drop for LockGuard<'_, K> {
    fn drop(&mut self) {
        self.guard.take();
        let mut map = self.locks.0.lock().unwrap_or_else(|e| e.into_inner());
        // Only the map and this guard hold it: nobody is waiting, so the entry goes.
        if Arc::strong_count(&self.lock) == 2 {
            map.remove(&self.key);
        }
    }
}

/// Sends mail and keeps the «Sent» store's delivery states.
pub struct Outbox {
    client: MailboxClient,
    store: Arc<LocalStore>,
    in_flight: Locks<[u8; MESSAGE_ID_LENGTH]>,
    /// When a refused message may go out again (local Unix seconds), from the refusal's `Retry-After`. In memory
    /// only: the sent store has no column for it, so it does not outlive the session.
    retry_at: Mutex<HashMap<i64, i64>>,
    /// The profile's privacy mode: when the copies of sent mail go ([`super::sent_copies`]), read at every draw.
    privacy: Arc<Privacy>,
    /// One batch of sent copies per mailbox at a time ([`Outbox::deliver_batch`]).
    batches: Locks<[u8; 32]>,
    /// What the session learnt of each mailbox's pieces ([`Pieces`]).
    piece_limits: Mutex<HashMap<[u8; 32], Pieces>>,
    /// Mailboxes whose batch the server asked to wait (`Retry-After`), for «Subir todo ahora» to say so.
    asked_to_wait: Mutex<std::collections::HashSet<[u8; 32]>>,
}

/// A piece of a batch larger than this (bytes of the batch plaintext, the smallest envelope) that went without an
/// answer [`CUTS_BEFORE_SPLIT`] times in a row is taken as too large: the server answers `413` from the headers and
/// closes, and the transport may see only the connection cut while the body still goes out.
const CUT_SPLIT_MIN: usize = 4096;

/// See [`CUT_SPLIT_MIN`].
const CUTS_BEFORE_SPLIT: u32 = 2;

/// What the session learnt of one mailbox's pieces.
#[derive(Debug, Clone, Copy)]
struct Pieces {
    /// The largest piece (bytes of the batch plaintext): halved at each `413`.
    limit: usize,
    /// Pieces of more than one mail, above [`CUT_SPLIT_MIN`], that went without an answer, in a row.
    cuts: u32,
}

impl Default for Pieces {
    fn default() -> Self {
        Self { limit: e2e::MAX_SENT_BATCH_LENGTH, cuts: 0 }
    }
}

/// What came of a mailbox's batch of sent copies ([`Outbox::deliver_batch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchDelivery {
    /// The server took a piece: its copies are forgotten. What is left (another piece, copies too young) has its
    /// moment.
    Delivered,
    /// Not taken this time: the whole batch goes again later.
    Later,
    /// Too large for the server: packed again in smaller pieces, after the gap.
    Split,
    /// Copies that would never be taken were given up (rows kept as a trace, `gave_up_at`); the rest goes after the
    /// gap.
    GaveUp,
    /// Nothing old enough to go (no copy, or only young ones, whose moment was drawn again): nothing went out.
    Gone,
}

impl Outbox {
    pub fn new(client: MailboxClient, store: Arc<LocalStore>) -> Self {
        let privacy = Arc::new(Privacy::default());
        let (in_flight, batches, piece_limits) = (Locks::default(), Locks::default(), Mutex::default());
        let asked_to_wait = Mutex::default();
        Self { client, store, in_flight, retry_at: Mutex::default(), privacy, batches, piece_limits, asked_to_wait }
    }

    /// With the session's privacy mode.
    pub fn with_privacy(mut self, privacy: Arc<Privacy>) -> Self {
        self.privacy = privacy;
        self
    }

    fn retry_map(&self) -> std::sync::MutexGuard<'_, HashMap<i64, i64>> {
        self.retry_at.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Until when (local Unix seconds) a retry of this message is not sent, after a refusal that said so.
    pub fn retry_at(&self, id: i64) -> Option<i64> {
        let mut map = self.retry_map();
        match map.get(&id) {
            Some(&at) if at > local_now() => Some(at),
            Some(_) => {
                map.remove(&id);
                None
            }
            None => None,
        }
    }

    /// Sends a mail from our address `from` (its `addrKey`) to the address written in `to`, and returns the id of the
    /// stored message. An `Err` means that nothing was stored or delivered; once stored, a refused delivery is not an
    /// error but the message's state (`failed` and its reason), to retry with [`Self::retry`].
    pub async fn send(
        &self,
        ctx: &impl SendContext,
        from: &[u8; 32],
        to: &str,
        subject: &str,
        body: Zeroizing<String>,
        reply_to: Option<i64>,
    ) -> Result<i64> {
        let (sender, auth_seed) = self.sender(ctx, from).await?;
        // The mail it answers, if it was received at this very address; a link that is gone is no reason not to send.
        let from_key = *from;
        let link = match reply_to {
            Some(id) => self.store.with(move |s| s.reply_link(id, &from_key)).await.map_err(|_| OutboxError::Store)?,
            None => None,
        };
        let draft = OutgoingMail {
            message_id: [0; MESSAGE_ID_LENGTH],
            date: 0,
            sender: Party { addr_key: *from, address: &sender.display },
            // A stand-in until the recipient is known: the format checks it again with the real one.
            recipient: Party { addr_key: *from, address: &sender.display },
            in_reply_to: None,
            subject,
            body: &body,
        };
        e2e::check_mail(&draft).map_err(|error| build_error(error, &draft))?;

        let recipient = ctx.resolve_recipient(to).await.map_err(SendError::from)?;
        let date = self.server_time(from, &auth_seed).await?;
        let message_id: [u8; MESSAGE_ID_LENGTH] = random_bytes();
        // Only to the one who wrote it: an id of someone else's mail is not for this recipient to see.
        let in_reply_to = link.filter(|(sender, _)| *sender == recipient.addr_key).map(|(_, id)| id);
        let mail = OutgoingMail {
            message_id,
            date,
            sender: Party { addr_key: *from, address: &sender.display },
            recipient: Party { addr_key: recipient.addr_key, address: &recipient.address },
            in_reply_to,
            subject,
            body: &body,
        };
        let envelope =
            e2e::seal_mail(&auth_seed, &recipient.enc_pk, &mail).map_err(|error| build_error(error, &mail))?;

        let _delivering = self.in_flight.lock(message_id).await;
        let new = NewSentMessage {
            message_id,
            addr_key: *from,
            from_addr: sender.display.clone(),
            to_addr: recipient.address.clone(),
            subject: subject.to_owned(),
            body,
            sent_at: i64::try_from(date).map_err(|_| SendError::ServerTimeUnavailable)?,
            in_reply_to,
        };
        let to_addr_key = recipient.addr_key;
        let id = match self.store.with(move |s| s.insert_sent_to(&new, Some(&to_addr_key))).await {
            Ok(SentInsert::New(id)) => id,
            // The address was abandoned a moment ago.
            Err(StoreError::NotFound) => return Err(SendError::SenderUnavailable.into()),
            // A fresh random Message-ID is never already there.
            Ok(SentInsert::Existing(_)) | Err(_) => return Err(OutboxError::Store),
        };
        self.deliver(id, &recipient.addr_key, envelope).await?;
        Ok(id)
    }

    /// Delivers a stored message that is not `sent` again: the same Message-ID, date, subject and body, signed and
    /// sealed anew to the recipient's key, looked up again. Already `sent`, or refused with a `Retry-After` that has
    /// not run out ([`Self::retry_at`]): nothing goes out. If the recipient cannot be looked up now, the message stays
    /// `failed` with the reason. `NotFound` if there is no such message.
    pub async fn retry(&self, ctx: &impl SendContext, id: i64) -> Result<()> {
        let message_id = self.message_id(id).await?;
        let _delivering = self.in_flight.lock(message_id).await;
        // Read again under the lock: another call may have delivered it meanwhile.
        let sent = self.store.with(move |s| s.get_sent(id)).await?.ok_or(OutboxError::NotFound)?;
        if sent.summary.state == SentState::Sent || self.retry_at(id).is_some() {
            return Ok(());
        }
        let (_, auth_seed) = self.sender(ctx, &sent.summary.addr_key).await?;
        let recipient = match ctx.resolve_recipient(&sent.summary.to_addr).await {
            Ok(recipient) if recipient.address == sent.summary.to_addr => recipient,
            Ok(_) => return self.set_state(id, SentState::Failed(SendFailure::NoRecipient)).await,
            Err(error) => return self.set_state(id, SentState::Failed(lookup_failure(error))).await,
        };
        let envelope = match seal_again(&sent, &auth_seed, &recipient) {
            Ok(envelope) => envelope,
            Err(reason) => return self.set_state(id, SentState::Failed(reason)).await,
        };
        self.set_state(id, SentState::Queued).await?;
        self.deliver(id, &recipient.addr_key, envelope).await
    }

    /// Deletes a sent message from this device, after any delivery of it in flight. `NotFound` if there is none.
    pub async fn delete(&self, id: i64) -> Result<()> {
        let message_id = self.message_id(id).await?;
        let _delivering = self.in_flight.lock(message_id).await;
        // Drawn and stored under the mode's guard: a switch never falls in between.
        let _mode = self.privacy.guard().await;
        let now = local_now();
        let due_if_first = self.privacy.sent_copies().due_at(now);
        self.store.with(move |s| s.delete_sent_with(id, now, due_if_first)).await?;
        self.retry_map().remove(&id);
        Ok(())
    }

    async fn message_id(&self, id: i64) -> Result<[u8; MESSAGE_ID_LENGTH]> {
        let summary = self.store.with(move |s| s.get_sent(id)).await?.ok_or(OutboxError::NotFound)?;
        Ok(summary.summary.message_id)
    }

    /// Our address `addr_key`, if it is not abandoned, with its auth seed.
    async fn sender(&self, ctx: &impl SendContext, addr_key: &[u8; 32]) -> Result<(Address, Zeroizing<[u8; 32]>)> {
        let key = *addr_key;
        let address = self
            .store
            .with(move |s| match s.get_address(&key)? {
                Some(address) if !s.is_address_abandoned(&key)? => Ok(Some(address)),
                _ => Ok(None),
            })
            .await?
            .ok_or(SendError::SenderUnavailable)?;
        let auth_seed = ctx.auth_seed(&address).ok_or(SendError::SenderUnavailable)?;
        Ok((address, auth_seed))
    }

    /// The sending address's server time, from a session of its own (README §4.3).
    async fn server_time(&self, addr_key: &[u8; 32], auth_seed: &[u8; 32]) -> Result<u64> {
        let session =
            self.client.open_session(addr_key, auth_seed).await.map_err(|_| SendError::ServerTimeUnavailable)?;
        Some(session.now()).filter(|&now| now <= MAX_DATE).ok_or(OutboxError::Send(SendError::ServerTimeUnavailable))
    }

    async fn set_state(&self, id: i64, state: SentState) -> Result<()> {
        Ok(self.store.with(move |s| s.set_sent_state(id, state)).await?)
    }

    /// Hands the envelope to the server and stores what it answered. Once `sent`, its copy is queued in the same
    /// store transaction.
    async fn deliver(&self, id: i64, recipient: &[u8; 32], envelope: Vec<u8>) -> Result<()> {
        let (state, retry_after) = outcome(self.client.deliver(recipient, envelope).await);
        if state == SentState::Sent {
            // Drawn and stored under the mode's guard: a switch never falls in between.
            let _mode = self.privacy.guard().await;
            let (to, now) = (*recipient, local_now());
            // Its copy joins its mailbox's batch, at the batch's moment: drawn here only if it is the first.
            let due_if_first = self.privacy.sent_copies().due_at(now);
            self.store.with(move |s| s.mark_sent_with_batch_copy(id, &to, now, due_if_first)).await?;
        } else {
            self.set_state(id, state).await?;
        }
        let mut retry = self.retry_map();
        match retry_after {
            Some(seconds) => retry.insert(id, local_now().saturating_add_unsigned(seconds)),
            None => retry.remove(&id),
        };
        Ok(())
    }
}

impl Outbox {
    /// Delivers the batch of our mailbox `from`: every copy of it waiting to go and at least `min_delay` old
    /// (the privacy mode's), the very mails that were signed for their recipients, packed in age order into one
    /// envelope ([`first_piece`], `e2e::seal_sent_batch`) sealed to our own `encPk`, and delivered anonymously like
    /// any mail. What the server answers:
    ///
    /// - `200`: the piece's copies are forgotten and their mails are on the server (`LocalStore::copies_delivered`,
    ///   which also releases the copy envelopes a repack was waiting for). A next piece goes after [`piece_spacing`];
    ///   copies too young to go draw their own moment ([`SentCopyConfig::leftover_due`]).
    /// - `413` (the server takes less than we thought): packed again in pieces half the size, for the rest of the
    ///   session, after the gap. A single mail refused as too large is given up.
    /// - `400`, `404`, or a piece that cannot be built: its copies are given up (rows kept as a trace).
    /// - Anything else (no network, Tor not ready, busy, the box full, a server error): the whole batch waits
    ///   ([`SentCopyConfig::retry_due`]), never less than the `Retry-After` the server gave. A piece of several mails
    ///   that goes unanswered twice in a row is also packed again half the size ([`CUT_SPLIT_MIN`]).
    ///
    /// One delivery per mailbox at a time. A mail deleted meanwhile has no copy left to send (`store::deletions`).
    ///
    /// [`SentCopyConfig::leftover_due`]: super::sent_copies::SentCopyConfig::leftover_due
    /// [`SentCopyConfig::retry_due`]: super::sent_copies::SentCopyConfig::retry_due
    pub async fn deliver_batch(&self, from: &SyncTarget) -> Result<BatchDelivery> {
        self.deliver_batch_of(from, None).await
    }

    /// «Subir todo ahora»: [`Self::deliver_batch`] with every copy of mailbox `from` queued at `queued_by` (local Unix
    /// seconds) or before, however young, and even if its batch waits after a failure (the user asked for everything
    /// now). Given up: not tried. One piece per call, as there.
    pub async fn deliver_whole_batch(&self, from: &SyncTarget, queued_by: i64) -> Result<BatchDelivery> {
        self.deliver_batch_of(from, Some(queued_by)).await
    }

    /// Whether the server asked mailbox `addr_key`'s batch to wait (a `Retry-After`) since the last call.
    pub fn take_asked_to_wait(&self, addr_key: &[u8; 32]) -> bool {
        self.asked_to_wait.lock().unwrap_or_else(|e| e.into_inner()).remove(addr_key)
    }

    async fn deliver_batch_of(&self, from: &SyncTarget, whole: Option<i64>) -> Result<BatchDelivery> {
        let addr_key = from.addr_key;
        let _delivering = self.batches.lock(addr_key).await;
        // Ripe at the start: a copy that ripens during the upload is not sent right after it as a second envelope.
        let ripe_by = whole.unwrap_or_else(|| self.privacy.sent_copies().ripe_by(local_now()));
        let copies = self.store.with(move |s| s.batch_copies(&addr_key, ripe_by)).await?;
        let attempts = copies.iter().map(|copy| copy.attempts).max().unwrap_or(0);
        // Packed by the stored sizes before anything is signed: only the piece's mails are signed.
        let mut waiting = Vec::with_capacity(copies.len());
        for copy in copies {
            let sent_id = copy.sent_id;
            // Gone meanwhile (deleted): its copy went with it.
            let Some(sent) = self.store.with(move |s| s.get_sent(sent_id)).await? else { continue };
            waiting.push((copy, sent));
        }
        let lengths: Vec<usize> = waiting.iter().map(|(_, sent)| signed_length(sent)).collect();
        let mut mails = Vec::new();
        let mut unbuildable = Vec::new();
        for index in first_piece(&lengths, self.piece_limit(&addr_key)) {
            let (copy, sent) = &waiting[index];
            match sign_copy(sent, copy, from) {
                Some(mail) => mails.push((copy.sent_id, mail)),
                None => unbuildable.push(copy.sent_id),
            }
        }
        drop(waiting);
        if !unbuildable.is_empty() {
            log::warn!("mail: a sent copy cannot be built; it is given up");
            self.give_up_copies(unbuildable.clone()).await?;
        }
        if mails.is_empty() {
            let _mode = self.privacy.guard().await;
            self.schedule_rest(addr_key, local_now(), ripe_by, false).await?;
            return Ok(if unbuildable.is_empty() { BatchDelivery::Gone } else { BatchDelivery::GaveUp });
        }
        let ids: Vec<i64> = mails.iter().map(|(id, _)| *id).collect();
        let bytes: Vec<&[u8]> = mails.iter().map(|(_, mail)| mail.as_slice()).collect();
        let size = e2e::sent_batch_length(bytes.iter().map(|mail| mail.len()));
        let answer = match e2e::seal_sent_batch(&from.keys.auth_seed, &addr_key, &from.keys.enc_public, &bytes) {
            Ok(envelope) => Some(self.client.deliver(&addr_key, envelope).await),
            Err(_) => None,
        };
        drop(bytes);
        drop(mails);
        // Drawn and stored under the mode's guard: a switch never falls in between.
        let _mode = self.privacy.guard().await;
        let now = local_now();
        let Some(answer) = answer else {
            log::warn!("mail: a batch of sent copies cannot be built; its copies are given up");
            self.give_up_copies(ids).await?;
            self.schedule_rest(addr_key, now, ripe_by, false).await?;
            return Ok(BatchDelivery::GaveUp);
        };
        match answer {
            Ok(HttpResponse { status: 200, .. }) => {
                self.limits().entry(addr_key).or_default().cuts = 0;
                self.store.with(move |s| s.copies_delivered(&ids, now)).await?;
                let spacing = i64::try_from(piece_spacing(size).as_secs()).unwrap_or(i64::MAX);
                // The server took it: what is left starts its count of failed tries again.
                self.schedule_rest(addr_key, now.saturating_add(spacing), ripe_by, true).await?;
                Ok(BatchDelivery::Delivered)
            }
            Ok(HttpResponse { status: 413, .. }) if ids.len() > 1 => {
                self.halve_pieces(addr_key, size);
                self.schedule_rest(addr_key, now, ripe_by, false).await?;
                Ok(BatchDelivery::Split)
            }
            Ok(HttpResponse { status: 400 | 404 | 413, .. }) => {
                self.give_up_copies(ids).await?;
                self.schedule_rest(addr_key, now, ripe_by, false).await?;
                Ok(BatchDelivery::GaveUp)
            }
            refused => {
                // No answer at all: maybe a `413` the transport did not see (see `CUT_SPLIT_MIN`). Never a reason to
                // give a single mail up.
                let cut = refused.is_err() && ids.len() > 1 && size > CUT_SPLIT_MIN;
                let cuts = {
                    let mut limits = self.limits();
                    let pieces = limits.entry(addr_key).or_default();
                    pieces.cuts = if cut { pieces.cuts + 1 } else { 0 };
                    pieces.cuts
                };
                if cuts >= CUTS_BEFORE_SPLIT {
                    log::warn!("mail: a batch of sent copies went unanswered twice; it goes in smaller pieces");
                    self.halve_pieces(addr_key, size);
                }
                let retry_after = refused.ok().and_then(|response| response.retry_after);
                if retry_after.is_some() {
                    self.asked_to_wait.lock().unwrap_or_else(|e| e.into_inner()).insert(addr_key);
                }
                let due_at = self.privacy.sent_copies().retry_due(attempts, retry_after, now);
                self.store.with(move |s| s.retry_batch(&addr_key, due_at)).await?;
                Ok(BatchDelivery::Later)
            }
        }
    }

    /// The batch of mailbox `addr_key`, after `attempts` failed tries, did not go now: it waits longer
    /// ([`super::sent_copies::SentCopyConfig::retry_wait`]) before the next.
    pub async fn postpone_batch(&self, addr_key: [u8; 32], attempts: u32) -> Result<()> {
        let _mode = self.privacy.guard().await;
        let due_at = self.privacy.sent_copies().retry_due(attempts, None, local_now());
        Ok(self.store.with(move |s| s.retry_batch(&addr_key, due_at)).await?)
    }

    /// The largest piece of mailbox `addr_key` this session (bytes of the batch plaintext): halved at each `413`.
    fn piece_limit(&self, addr_key: &[u8; 32]) -> usize {
        self.limits().get(addr_key).copied().unwrap_or_default().limit
    }

    /// A piece of `size` bytes was too large for mailbox `addr_key`: the next ones are at most half of it.
    fn halve_pieces(&self, addr_key: [u8; 32], size: usize) {
        let mut limits = self.limits();
        let pieces = limits.entry(addr_key).or_default();
        pieces.limit = pieces.limit.min(size / 2);
        pieces.cuts = 0;
    }

    fn limits(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 32], Pieces>> {
        self.piece_limits.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn give_up_copies(&self, sent_ids: Vec<i64>) -> Result<()> {
        let now = local_now();
        Ok(self.store.with(move |s| sent_ids.iter().try_for_each(|&id| s.give_up_sent_copy(id, now))).await?)
    }

    /// The moment of what is left of mailbox `addr_key`'s batch after a delivery (the caller holds the mode's guard):
    /// copies already ripe at its start (`ripe_by`) that did not go (a next piece, or the rest after a refusal), at
    /// `ripe_at`; only copies that were younger (even if they ripened during the upload), at their own moment
    /// ([`super::sent_copies::SentCopyConfig::leftover_due`]). With `restart`, their count of failed tries goes back
    /// to 0.
    async fn schedule_rest(&self, addr_key: [u8; 32], ripe_at: i64, ripe_by: i64, restart: bool) -> Result<()> {
        let config = self.privacy.sent_copies();
        let now = local_now();
        let schedule = move |s: &LocalStore| {
            let Some(oldest) = s.batch_copies(&addr_key, i64::MAX)?.first().map(|copy| copy.queued_at) else {
                return Ok(());
            };
            let due_at = if oldest <= ripe_by { ripe_at } else { config.leftover_due(oldest, now) };
            if restart { s.restart_batch(&addr_key, due_at) } else { s.set_batch_due(&addr_key, due_at) }
        };
        Ok(self.store.with(schedule).await?)
    }
}

/// The length of a sent message's mail as [`e2e::sign_mail`] writes it, from what is stored: a piece is packed
/// before anything is signed.
fn signed_length(sent: &SentMessage) -> usize {
    let summary = &sent.summary;
    [summary.from_addr.len(), summary.to_addr.len(), summary.subject.len(), sent.body.len()]
        .into_iter()
        .fold(e2e::FIXED_LENGTH, usize::saturating_add)
}

/// A copy's mail exactly as it was signed for its recipient: `None` if the format refuses it now.
fn sign_copy(sent: &SentMessage, copy: &PendingCopy, from: &SyncTarget) -> Option<Zeroizing<Vec<u8>>> {
    let summary = &sent.summary;
    let mail = OutgoingMail {
        message_id: summary.message_id,
        date: u64::try_from(summary.sent_at).ok()?,
        sender: Party { addr_key: summary.addr_key, address: &summary.from_addr },
        recipient: Party { addr_key: copy.to_addr_key, address: &summary.to_addr },
        in_reply_to: summary.in_reply_to,
        subject: &summary.subject,
        body: &sent.body,
    };
    e2e::sign_mail(&from.keys.auth_seed, &mail).ok()
}

/// The stored message as the same mail again (Message-ID, date, sender text as first sent), sealed to `recipient`;
/// the failure to store if the format refuses it now.
fn seal_again(
    sent: &SentMessage,
    auth_seed: &[u8; 32],
    recipient: &Recipient,
) -> std::result::Result<Vec<u8>, SendFailure> {
    let summary = &sent.summary;
    let mail = OutgoingMail {
        message_id: summary.message_id,
        date: u64::try_from(summary.sent_at).map_err(|_| SendFailure::Failed)?,
        sender: Party { addr_key: summary.addr_key, address: &summary.from_addr },
        recipient: Party { addr_key: recipient.addr_key, address: &recipient.address },
        in_reply_to: summary.in_reply_to,
        subject: &summary.subject,
        body: &sent.body,
    };
    e2e::seal_mail(auth_seed, &recipient.enc_pk, &mail).map_err(|error| match error {
        MailBuildError::RecipientKey => SendFailure::RecipientKey,
        MailBuildError::Field(_) => SendFailure::Failed,
    })
}

#[cfg(test)]
mod tests;
