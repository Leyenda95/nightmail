//! Sending a mail to a NightMail address (`nightmail:e2e`, README §4.3) and keeping it in the local «Sent» store.
//!
//! [`Outbox::send`]:
//! 1. The sending address must be one of ours and not abandoned; subject and body within the format's limits.
//! 2. Each recipient (1 to [`e2e::MAX_RECIPIENTS`], none twice) is looked up in the registry on this device
//!    ([`SendContext::resolve_recipient`], that is `Orchestrator::resolve_new_recipient`, which waits a little for an
//!    address created a moment ago): nobody is asked which address we are after. One that fails stops it all, and
//!    says which ([`OutboxError::Recipient`]).
//! 3. The date is the mail server's time, never the local clock (a clock offset shared by all of a user's addresses
//!    would link them), and never asked on the sending mailbox's circuit: the time last heard on a
//!    request that names nobody (a bulletin download), or `GET /v1/time` on a circuit of its own
//!    (`MailboxClient::unlinked_time`). Without it nothing is sent.
//! 4. The mail, with the whole list, is signed with the sending address's auth key (`e2e` `0x05`, a random
//!    Message-ID) and sealed to each recipient's X-Wing key in an envelope of its own (`crate::envelope`). The key
//!    is the one stored for the recipient, or is asked the mail server for with its group when the envelope goes
//!    ([`super::kem`]), and is used only if its hash is the `encPk` the registry holds: with no key that checks
//!    out the mail does not go to that recipient, and it is never sealed to anything else ([`Outbox::no_key`]).
//! 5. It is saved as `queued` before anything goes out for delivery, each recipient with its own state.
//! 6. Delivery is anonymous (`MailboxClient::deliver`): no signature, no header that says who sends, the app's only
//!    HTTP path (`Transport`: fixed `User-Agent`, no cookies, no redirects, deadlines, one connection per request).
//!    The first recipient's envelope goes after a short random wait ([`FIRST_DELAY`]); each of the others
//!    at a random moment of its own,
//!    [`SPREAD_MIN`]-[`SPREAD_MAX`] after the first, so the server does not see them go together.
//!    Their moments are stored: an app closed meanwhile sends them when it opens again ([`Outbox::deliver_due`],
//!    driven by the session).
//!    Each envelope carries a send stamp (`crate::stamp`) when one is ready, or comes within a few
//!    seconds; then no proof of work is asked for first. The stamp is proved for the envelope's ephemeral key, so the
//!    envelope is sealed at each try, with the key of the stamp it goes with ([`Outbox::deliver_stamped`]). A stamp
//!    already used (`409`) gives way to the next, one the server does not take (`400`, or `431` from a server from
//!    before stamps) to none; with none, the delivery goes as before.
//! 7. The answer becomes the recipient's stored state ([`outcome`]); the message's is what they add up to. Only a
//!    `200` makes a recipient `sent`.
//!
//! With «Casilleros privados» on, nothing goes when the user presses send: every envelope, and every box, waits for a
//! moment of the cover traffic's pace instead of those of step 6 ([`paced`]).
//!
//! Once one recipient has the mail, a copy of it is queued for the sender's own address ([`super::sent_copies`]),
//! so a restore brings «Sent» back; [`Outbox::deliver_batch`] sends it with the other copies of its mailbox when their
//! moment comes.
//!
//! [`Outbox::retry`] signs the same mail again (Ed25519 is deterministic: the very same bytes) and seals it anew
//! (another ephemeral key and nonce) to each recipient that does not have it; the recipient keeps one mail per sender
//! and Message-ID, so a mail delivered twice shows once. A message is delivered by one call at a time.
//!
//! Errors are fixed codes ([`SendError`]): never an address, a subject, a body or server text, and nothing is logged.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use ts_rs::TS;
use zeroize::Zeroizing;

use super::channels::{Channels, Placing};
use super::client::{MailboxClient, local_now};
use super::cover::Turn;
use super::directory::{DirectoryError, Recipient};
use super::privacy::Privacy;
use super::sent_copies::{first_piece, piece_spacing};
use super::sync::SyncTarget;
use super::e2e::{
    self, MAX_DATE, MAX_MAIL_LENGTH, MESSAGE_ID_LENGTH, MailBuildError, MailField, OutgoingMail, Party,
};
use crate::boxes::{self, SealedBox};
use super::kem::{self, KeyError};
use crate::crypto::random_bytes;
use crate::envelope::{seal_envelope, seal_envelope_stamped};
use crate::stamp::{STAMP_NEEDED_WAIT, STAMP_WAIT, Stamp, StampReserve};
use crate::store::{
    Address, Delivery, LocalStore, NewRecipient, NewSentMessage, PendingCopy, SendFailure, SentInsert, SentMessage,
    SentRecipient, SentState, StoreError,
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
    /// The sending address was created with the encryption used before: nobody can answer it, so nothing is sent
    /// from it. Another address has to be created.
    SenderOutdated,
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
    /// The registry read contradicts what this device saw before: it is not used (see the key alarm).
    RegistryChanged,
    /// The server's time could not be obtained, and a mail is never dated with the local clock.
    ServerTimeUnavailable,
    /// More recipients than a mail can have ([`e2e::MAX_RECIPIENTS`]).
    TooManyRecipients,
    /// The same address twice among the recipients.
    RecipientRepeated,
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
            DirectoryError::RegistryChanged => Self::RegistryChanged,
        }
    }
}

/// An [`Outbox`] call that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxError {
    Send(SendError),
    /// The recipient at this position (0 is the first written) is why nothing was sent.
    Recipient { position: u8, error: SendError },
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

/// The soonest moment after the first envelope that each other recipient's goes at.
pub const SPREAD_MIN: std::time::Duration = std::time::Duration::from_secs(5);
/// The latest. See [`SPREAD_MIN`].
pub const SPREAD_MAX: std::time::Duration = std::time::Duration::from_secs(60);

/// A random moment [`SPREAD_MIN`]-[`SPREAD_MAX`] after `now` (local Unix seconds).
pub fn spread_due(now: i64) -> i64 {
    let after = super::random_between(SPREAD_MIN, SPREAD_MAX).as_secs();
    now.saturating_add(i64::try_from(after).unwrap_or(i64::MAX))
}

/// What sending needs from the session: our keys and the registry.
pub trait SendContext: Sync {
    /// The auth seed of one of our addresses (derived from the seed phrase).
    fn auth_seed(&self, address: &Address) -> Option<Zeroizing<[u8; 32]>>;

    /// `Orchestrator::resolve_new_recipient`. If the registry cannot be read at all (Midnight not started),
    /// `RegistryUnavailable`.
    fn resolve_recipient(&self, text: &str) -> impl Future<Output = Lookup> + Send;
}

/// What a recipient's delivery came to: the answer that decides its state, and when the server took it whole for its
/// private boxes (the server's time), if that is the way it went.
struct Handed {
    answer: std::result::Result<HttpResponse, TransportError>,
    boxed_at: Option<i64>,
}

/// The stored state a delivery answer leads to, and the `Retry-After` (seconds) of a refusal that gives one.
///
/// | Answer | State |
/// |---|---|
/// | `200` | `sent` |
/// | `404` | `failed` `no-recipient` |
/// | `429` | `failed` `rate-limited` (with `Retry-After`) |
/// | `429` `{"error":"stamp_required"}` | `failed` `daily-limit` (with `Retry-After`): the server wants a send stamp |
/// | `507` | `failed` `mailbox-full` |
/// | `413` | `failed` `too-large` |
/// | `503` | `failed` `chain-unavailable` (with `Retry-After`): the server cannot check the box or the stamp, or keep a piece of a parcel, now (shown as "the server cannot handle this send now") |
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
        429 if answer_error(&response) == Some(STAMP_REQUIRED) => SendFailure::DailyLimit,
        429 => SendFailure::RateLimited,
        507 => SendFailure::MailboxFull,
        413 => SendFailure::TooLarge,
        503 => SendFailure::ChainUnavailable,
        502 | 504 => SendFailure::Network,
        _ => SendFailure::Failed,
    };
    let waits = matches!(reason, SendFailure::RateLimited | SendFailure::ChainUnavailable | SendFailure::DailyLimit);
    (SentState::Failed(reason), response.retry_after.filter(|_| waits))
}

/// `409`: the stamp's nullifier was already used (another device with the same bono): the next one is tried.
const STAMP_USED: &str = "stamp_used";
/// `400`: the server does not take the stamp: the envelope goes without one.
const STAMP_INVALID: &str = "stamp_invalid";
/// `400`: the stamp was proved for a checkpoint or a period the server no longer takes: the envelope goes without
/// one, and the stamps kept ready (proved for the same) are dropped.
const STAMP_STALE: &str = "stamp_stale";
/// `429`: the server wants a stamp and the delivery had none (its `required` mode).
const STAMP_REQUIRED: &str = "stamp_required";
/// `503`: the server does not know the stamp's checkpoint yet (it reads the registry a little behind us). The stamp
/// was not spent: the same one goes again, with the same envelope, after the `Retry-After`.
const ROOT_UNKNOWN: &str = "root_unknown";
/// How many times the same stamp and envelope go again after a `root_unknown`.
pub const ROOT_UNKNOWN_RETRIES: u8 = 2;
/// The longest wait before each of them, whatever the `Retry-After` (the server reads the registry every 30 s), and
/// the wait when it gives none.
const ROOT_UNKNOWN_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(35);
const ROOT_UNKNOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
/// Most stamps one envelope tries when the server answers that they were used.
pub const MAX_STAMPS_PER_ENVELOPE: u8 = 3;

/// The `error` of a delivery's short JSON answer (`{"error":"…"}`), if it is one of the stamp ones.
fn answer_error(response: &HttpResponse) -> Option<&'static str> {
    let value: serde_json::Value = serde_json::from_slice(&response.body).ok()?;
    [STAMP_USED, STAMP_INVALID, STAMP_STALE, STAMP_REQUIRED, ROOT_UNKNOWN].into_iter().find(|code| value["error"] == *code)
}

/// The failure a retry stores when the recipient cannot be looked up again.
fn lookup_failure(error: DirectoryError) -> SendFailure {
    match error {
        DirectoryError::InvalidAddress | DirectoryError::ForeignDomain | DirectoryError::NotFound => {
            SendFailure::NoRecipient
        }
        DirectoryError::Unusable => SendFailure::RecipientKey,
        DirectoryError::RegistryUnavailable
        | DirectoryError::RegistryStale
        | DirectoryError::Clock
        | DirectoryError::RegistryChanged => {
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
            let recipients: Vec<usize> = mail.recipients.iter().map(|party| party.address.len()).collect();
            let length = e2e::mail_length(mail.sender.address.len(), &recipients, mail.subject.len(), mail.body.len());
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
    /// When a refused recipient may get it again (local Unix seconds), from the refusal's `Retry-After`. In memory
    /// only: the sent store has no column for it, so it does not outlive the session.
    /// By message and recipient position: a `Retry-After` is about the one it was delivered to.
    retry_at: Mutex<HashMap<(i64, u8), i64>>,
    /// How many times a recipient's key was asked for and not had ([`Outbox::no_key`]), by message and position. In
    /// memory only: a new session starts the count again.
    key_tries: Mutex<HashMap<(i64, u8), u8>>,
    /// The profile's privacy mode: when the copies of sent mail go ([`super::sent_copies`]), read at every draw.
    privacy: Arc<Privacy>,
    /// One batch of sent copies per mailbox at a time ([`Outbox::deliver_batch`]).
    batches: Locks<[u8; 32]>,
    /// What the session learnt of each mailbox's pieces ([`Pieces`]).
    piece_limits: Mutex<HashMap<[u8; 32], Pieces>>,
    /// Mailboxes whose batch the server asked to wait (`Retry-After`), for «Subir todo ahora» to say so.
    asked_to_wait: Mutex<std::collections::HashSet<[u8; 32]>>,
    /// Told when a message with recipients waiting for their moment is saved ([`Self::deliveries_changed`]).
    deliveries: Arc<paced::Deliveries>,
    /// The profile's send stamps (`crate::stamp`): one per envelope to a recipient when there is one. None: no stamps.
    stamps: Option<Arc<StampReserve>>,
    /// How long the first recipient's envelope waits before it goes ([`Outbox::with_first_delay`]).
    first_delay: (std::time::Duration, std::time::Duration),
    /// Drawn when the session opens: where each mailbox's copy slots fall ([`Outbox::copy_slot`]).
    copy_salt: [u8; 32],
    /// The conversations through private boxes (`super::channels`, experimental): consulted only while their setting
    /// is on. None: mail goes as always.
    channels: Option<Arc<Channels>>,
}

/// The wait of the first recipient's envelope after the user presses send: a random moment in this
/// window, so the anonymous delivery does not come right after what the sending mailbox was last seen doing (reading
/// the mail it answers). Short on purpose: the user waits for it with the compose window still saying "sending".
pub const FIRST_DELAY: (std::time::Duration, std::time::Duration) =
    (std::time::Duration::from_secs(2), std::time::Duration::from_secs(10));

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
        let deliveries = Arc::default();
        Self {
            client,
            store,
            in_flight,
            retry_at: Mutex::default(),
            key_tries: Mutex::default(),
            privacy,
            batches,
            piece_limits,
            asked_to_wait,
            deliveries,
            stamps: None,
            first_delay: (std::time::Duration::ZERO, std::time::Duration::ZERO),
            copy_salt: random_bytes(),
            channels: None,
        }
    }

    /// With the profile's conversations through private boxes.
    pub fn with_channels(mut self, channels: Arc<Channels>) -> Self {
        self.channels = Some(channels);
        self
    }

    /// With a wait before the first recipient's envelope goes: a random moment in `window` (the session gives
    /// [`FIRST_DELAY`]; without this call, none).
    pub fn with_first_delay(mut self, window: (std::time::Duration, std::time::Duration)) -> Self {
        self.first_delay = window;
        self
    }

    /// With the profile's send stamps.
    pub fn with_stamps(mut self, stamps: Arc<StampReserve>) -> Self {
        self.stamps = Some(stamps);
        self
    }

    /// Resolves once a message with recipients waiting for their moment has been saved since the last call (or
    /// during it): the session then looks at the moments again.
    pub async fn deliveries_changed(&self) {
        self.deliveries.changed.notified().await;
    }

    /// With the session's privacy mode.
    pub fn with_privacy(mut self, privacy: Arc<Privacy>) -> Self {
        self.privacy = privacy;
        self
    }

    fn retry_map(&self) -> std::sync::MutexGuard<'_, HashMap<(i64, u8), i64>> {
        self.retry_at.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Until when (local Unix seconds) a retry of this message sends nothing, after a refusal that said so: the
    /// earliest wait of its recipients, as from then a retry delivers to the one whose wait ran out.
    pub fn retry_at(&self, id: i64) -> Option<i64> {
        let now = local_now();
        let mut map = self.retry_map();
        map.retain(|_, at| *at > now);
        map.iter().filter(|((m, _), _)| *m == id).map(|(_, &at)| at).min()
    }

    /// Whether recipient `position` of message `id` was asked to wait and still has to.
    fn waits(&self, id: i64, position: u8) -> bool {
        self.retry_map().get(&(id, position)).is_some_and(|&at| at > local_now())
    }

    /// Sends a mail from our address `from` (its `addrKey`) to the addresses written in `to` (in that order), and
    /// returns the id of the stored message. An `Err` means that nothing was stored or delivered; once stored, a
    /// refused delivery is not an error but the recipient's state (`failed` and its reason), to retry with
    /// [`Self::retry`]. The first recipient's envelope goes before this returns; the others' at their moments. At the
    /// pace of the cover traffic ([`paced`]) none has gone yet when this returns.
    pub async fn send(
        &self,
        ctx: &impl SendContext,
        from: &[u8; 32],
        to: &[String],
        subject: &str,
        body: Zeroizing<String>,
        reply_to: Option<i64>,
    ) -> Result<i64> {
        if to.is_empty() {
            return Err(SendError::RecipientInvalid.into());
        }
        if to.len() > e2e::MAX_RECIPIENTS {
            return Err(SendError::TooManyRecipients.into());
        }
        let (sender, auth_seed) = self.sender(ctx, from).await?;
        // The mail it answers, if it was received at this very address; a link that is gone is no reason not to send.
        let from_key = *from;
        // With who had that mail: its sender and the list it was signed for (in our stored copy's `To`).
        let link = match reply_to {
            Some(id) => {
                let read = move |s: &LocalStore| {
                    let Some(link) = s.reply_link(id, &from_key)? else { return Ok(None) };
                    let raw = s.reply_mime(id, &from_key)?;
                    let had = raw.map(|raw| super::parser::to_addresses(&raw)).unwrap_or_default();
                    Ok(Some((link, had)))
                };
                self.store.with(read).await.map_err(|_| OutboxError::Store)?
            }
            None => None,
        };
        // A stand-in until the recipients are known: the format checks it again with the real ones.
        let stand_in = [Party { addr_key: *from, address: &sender.display }];
        let draft = OutgoingMail {
            message_id: [0; MESSAGE_ID_LENGTH],
            date: 0,
            sender: Party { addr_key: *from, address: &sender.display },
            recipients: &stand_in,
            in_reply_to: None,
            subject,
            body: &body,
        };
        e2e::check_mail(&draft).map_err(|error| build_error(error, &draft))?;

        let mut recipients: Vec<Recipient> = Vec::with_capacity(to.len());
        for (position, text) in (0u8..).zip(to) {
            let at = |error| OutboxError::Recipient { position, error };
            let recipient = ctx.resolve_recipient(text).await.map_err(|error| at(SendError::from(error)))?;
            if recipients.iter().any(|r| r.addr_key == recipient.addr_key || r.address == recipient.address) {
                return Err(at(SendError::RecipientRepeated));
            }
            recipients.push(recipient);
        }
        let date = self.server_time().await?;
        let message_id: [u8; MESSAGE_ID_LENGTH] = random_bytes();
        // The id of the mail answered only goes to those who had it (its sender and its list): to anyone else, added
        // by hand, it is a new mail. Kept with the message if one of them had it.
        let had_it = |r: &Recipient| {
            link.as_ref().is_some_and(|((sender, _), had)| r.addr_key == *sender || had.contains(&r.address))
        };
        let in_reply_to = link.as_ref().filter(|_| recipients.iter().any(had_it)).map(|((_, id), _)| *id);
        let parties: Vec<Party<'_>> =
            recipients.iter().map(|r| Party { addr_key: r.addr_key, address: &r.address }).collect();
        let mail = OutgoingMail {
            message_id,
            date,
            sender: Party { addr_key: *from, address: &sender.display },
            recipients: &parties,
            in_reply_to,
            subject,
            body: &body,
        };
        let first = &recipients[0];
        let first_mail = OutgoingMail { in_reply_to: in_reply_to.filter(|_| had_it(first)), ..mail };
        let signed = e2e::sign_mail(&auth_seed, &first_mail).map_err(|error| build_error(error, &mail))?;
        // Sealed when it goes, with its stamp's key and the recipient's, asked for then if it is not stored.

        let _delivering = self.in_flight.lock(message_id).await;
        let now = local_now();
        // Read once: a switch of the setting meanwhile changes nothing for this mail.
        let paced = self.paced();
        let list: Vec<NewRecipient> = (0..)
            .zip(&recipients)
            .map(|(i, r)| NewRecipient {
                address: r.address.clone(),
                addr_key: r.addr_key,
                due_at: if paced { Some(now) } else { (i > 0).then(|| spread_due(now)) },
                reply_hidden: in_reply_to.is_some() && !had_it(r),
            })
            .collect();
        let new = NewSentMessage {
            message_id,
            addr_key: *from,
            from_addr: sender.display.clone(),
            to_addr: first.address.clone(),
            subject: subject.to_owned(),
            body,
            sent_at: i64::try_from(date).map_err(|_| SendError::ServerTimeUnavailable)?,
            in_reply_to,
        };
        let id = match self.store.with(move |s| s.insert_sent_many(&new, &list)).await {
            Ok(SentInsert::New(id)) => id,
            // The address was abandoned a moment ago.
            Err(StoreError::NotFound) => return Err(SendError::SenderUnavailable.into()),
            // A fresh random Message-ID is never already there.
            Ok(SentInsert::Existing(_)) | Err(_) => return Err(OutboxError::Store),
        };
        if paced || recipients.len() > 1 {
            self.deliveries.changed.notify_one();
        }
        if paced {
            return Ok(id);
        }
        // Not at once: the mail is already stored as queued, so an app closed during this wait delivers
        // it when it opens again, like any queued mail.
        let wait = super::random_between(self.first_delay.0, self.first_delay.1);
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let delivered = self.deliver(id, 0, first, signed, (from, &auth_seed), &mut Way::default()).await;
        if recipients.len() > 1 {
            // The others' moments count from when the first one went, however long that took (Tor): drawn again
            // here, still under the lock that kept them from going meanwhile, so they never leave together.
            let now = local_now();
            let others: Vec<(u8, i64)> = (1..).zip(&recipients[1..]).map(|(p, _)| (p, spread_due(now))).collect();
            self.store
                .with(move |s| others.iter().try_for_each(|&(position, due)| s.set_recipient_due(id, position, due)))
                .await?;
        }
        delivered?;
        Ok(id)
    }

    /// Delivers again a stored message that is not `sent`: to each recipient that does not have it and is not waiting
    /// for its moment, the same mail (Message-ID, date, list, subject and body) signed and sealed anew to its key,
    /// looked up again. Already `sent`, or refused with a `Retry-After` that has not run out ([`Self::retry_at`]):
    /// nothing goes out. A recipient that cannot be looked up now stays `failed` with the reason. `NotFound` if there
    /// is no such message. At the pace of the cover traffic ([`paced`]) they wait for their turns, and this returns at
    /// once.
    pub async fn retry(&self, ctx: &impl SendContext, id: i64) -> Result<()> {
        let message_id = self.message_id(id).await?;
        let _delivering = self.in_flight.lock(message_id).await;
        // Read again under the lock: another call may have delivered it meanwhile.
        let (sent, list) = self.with_recipients(id).await?;
        if sent.summary.state == SentState::Sent {
            return Ok(());
        }
        let (_, auth_seed) = self.sender(ctx, &sent.summary.addr_key).await?;
        let paced = self.paced();
        let pending = |r: &&SentRecipient| {
            let has_it = r.state == SentState::Sent || r.delivery == Delivery::Received;
            !has_it && r.due_at.is_none() && !self.waits(id, r.position)
        };
        for r in list.iter().filter(pending) {
            if paced {
                let (position, now) = (r.position, local_now());
                self.store.with(move |s| s.queue_recipient(id, position, now)).await?;
                self.deliveries.changed.notify_one();
            } else {
                self.deliver_one(ctx, &sent, &list, r.position, &auth_seed, &mut Way::default()).await?;
            }
        }
        Ok(())
    }

    /// The envelope of recipient `position` of message `id`, at its moment (the session calls it when it comes): the
    /// stored mail signed again and sealed to the recipient's key, looked up again. One no longer waiting (delivered,
    /// failed, deleted, its address abandoned) is left as it is.
    pub async fn deliver_due(&self, ctx: &impl SendContext, id: i64, position: u8) -> Result<()> {
        self.deliver_at(ctx, id, position, &mut Way::default()).await
    }

    /// [`Self::deliver_due`], going `way`.
    async fn deliver_at(&self, ctx: &impl SendContext, id: i64, position: u8, way: &mut Way) -> Result<()> {
        let message_id = match self.message_id(id).await {
            Ok(message_id) => message_id,
            Err(OutboxError::NotFound) => return Ok(()),
            Err(error) => return Err(error),
        };
        let _delivering = self.in_flight.lock(message_id).await;
        let (sent, list) = match self.with_recipients(id).await {
            Ok(found) => found,
            Err(OutboxError::NotFound) => return Ok(()),
            Err(error) => return Err(error),
        };
        // Its moment may have been drawn again while the lock was held (the first delivery took long).
        let now = local_now();
        if !list.iter().any(|r| r.position == position && r.due_at.is_some_and(|due| due <= now)) {
            return Ok(());
        }
        let auth_seed = match self.sender(ctx, &sent.summary.addr_key).await {
            Ok((_, seed)) => seed,
            Err(_) => return self.refused(id, position, SendFailure::Failed, way).await,
        };
        self.deliver_one(ctx, &sent, &list, position, &auth_seed, way).await
    }

    /// The moments of the recipients still waiting that `now` has gone past by more than a little (an app that was
    /// closed or locked) are drawn again, [`SPREAD_MIN`]-[`SPREAD_MAX`] ahead, so they do not all go at once.
    pub async fn spread_overdue(&self, now: i64) -> Result<()> {
        let late = now.saturating_sub(i64::try_from(SPREAD_MIN.as_secs()).unwrap_or(0));
        self.store
            .with(move |s| {
                s.due_deliveries(late)?.iter().try_for_each(|d| s.set_recipient_due(d.sent_id, d.position, spread_due(now)))
            })
            .await?;
        Ok(())
    }

    /// The recipients whose moment has come at `now`, soonest first, and the next moment after them.
    pub async fn due(&self, now: i64) -> Result<(Vec<crate::store::DueDelivery>, Option<i64>)> {
        Ok(self.store.with(move |s| Ok((s.due_deliveries(now)?, s.next_delivery_due()?))).await?)
    }

    /// Seals the message's mail to recipient `position` (looked up again, and still the one signed) and delivers it.
    async fn deliver_one(
        &self,
        ctx: &impl SendContext,
        sent: &SentMessage,
        list: &[SentRecipient],
        position: u8,
        auth_seed: &[u8; 32],
        way: &mut Way,
    ) -> Result<()> {
        let id = sent.summary.id;
        let Some(stored) = list.iter().find(|r| r.position == position) else { return Ok(()) };
        let recipient = match ctx.resolve_recipient(&stored.address).await {
            // The list is signed: the key it holds must still be this address's.
            Ok(recipient)
                if recipient.address == stored.address
                    && stored.addr_key.is_none_or(|key| key == recipient.addr_key) =>
            {
                recipient
            }
            Ok(_) => return self.refused(id, position, SendFailure::NoRecipient, way).await,
            // Not read yet (the app has just opened, Midnight does not answer): nobody is there to press «Reintentar».
            Err(DirectoryError::RegistryUnavailable | DirectoryError::RegistryStale) if way.keeps_place => {
                return self.again_later(id, position).await;
            }
            Err(error) => return self.refused(id, position, lookup_failure(error), way).await,
        };
        let signed = match sign_again(sent, list, auth_seed, &recipient) {
            Ok(signed) => signed,
            Err(reason) => return self.refused(id, position, reason, way).await,
        };
        if !way.keeps_place {
            self.set_recipient(id, position, SentState::Queued).await?;
        }
        self.deliver(id, position, &recipient, signed, (&sent.summary.addr_key, auth_seed), way).await
    }

    /// The message and its recipients, under the caller's lock. `NotFound` if it is gone or hidden.
    async fn with_recipients(&self, id: i64) -> Result<(SentMessage, Vec<SentRecipient>)> {
        let found = self.store.with(move |s| Ok(s.get_sent(id)?.map(|sent| (sent, s.sent_recipients(id))))).await?;
        let (sent, list) = found.ok_or(OutboxError::NotFound)?;
        Ok((sent, list?))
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
        self.retry_map().retain(|(m, _), _| *m != id);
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
                Some(address) if !s.is_address_abandoned(&key)? => Ok(Some((address, s.is_address_outdated(&key)?))),
                _ => Ok(None),
            })
            .await?
            .ok_or(SendError::SenderUnavailable)?;
        let (address, outdated) = address;
        if outdated {
            return Err(SendError::SenderOutdated.into());
        }
        let auth_seed = ctx.auth_seed(&address).ok_or(SendError::SenderUnavailable)?;
        Ok((address, auth_seed))
    }

    /// The mail server's time, to date the mail: never asked on the sending mailbox's circuit
    /// ([`MailboxClient::unlinked_time`]).
    async fn server_time(&self) -> Result<u64> {
        let now = self.client.unlinked_time().await.map_err(|_| SendError::ServerTimeUnavailable)?;
        Some(now).filter(|&now| now <= MAX_DATE).ok_or(OutboxError::Send(SendError::ServerTimeUnavailable))
    }

    /// When the copy of a mail just delivered from the mailbox `from` goes, if its mailbox has no batch waiting.
    /// Not a moment counted from the delivery: the next slot of a grid of the mailbox's own, fixed
    /// when the session opened, that falls in the mode's window (`min_delay`-`max_delay` from `now`). The grid has
    /// one slot at a random place in each stretch of half the window's width; where each falls comes from the
    /// session's salt and the mailbox, so two mailboxes of one profile do not share their slots, and a slot says
    /// nothing of when the mail went.
    fn copy_slot(&self, from: &[u8; 32], now: i64) -> i64 {
        let config = self.privacy.sent_copies();
        let (min, max) = (config.min_delay.as_secs(), config.max_delay.as_secs());
        let width = (max.saturating_sub(min) / 2).max(1);
        let earliest = u64::try_from(now).unwrap_or(0).saturating_add(min);
        let slot_of = |stretch: u64| {
            use sha2::{Digest, Sha256};
            let mut hash = Sha256::new();
            hash.update(b"nightmail:copy-slot");
            hash.update(self.copy_salt);
            hash.update(from);
            hash.update(stretch.to_le_bytes());
            let digest: [u8; 32] = hash.finalize().into();
            let offset = u64::from_le_bytes(digest[..8].try_into().unwrap_or([0; 8])) % width;
            stretch.saturating_mul(width).saturating_add(offset)
        };
        let first = earliest / width;
        let slot = (first..first.saturating_add(3)).map(slot_of).find(|&slot| slot >= earliest).unwrap_or(earliest);
        i64::try_from(slot).unwrap_or(i64::MAX)
    }

    async fn set_recipient(&self, id: i64, position: u8, state: SentState) -> Result<()> {
        Ok(self.store.with(move |s| s.set_recipient_state(id, position, state)).await?)
    }

    /// Recipient `position` does not get it, and nothing tries again by itself. One that waited for its turn failed
    /// with nobody looking: the app tells the user ([`LocalStore::failed_unseen`]).
    async fn refused(&self, id: i64, position: u8, reason: SendFailure, way: &Way) -> Result<()> {
        if way.keeps_place {
            return Ok(self.store.with(move |s| s.fail_in_queue(id, position, reason)).await?);
        }
        self.set_recipient(id, position, SentState::Failed(reason)).await
    }

    /// Seals the signed mail to recipient `position`, hands the envelope to the server and stores what it answered.
    /// Once the first recipient has it, the message's copy is queued in the same store transaction.
    ///
    /// With the experimental private boxes on (`super::channels`), the mail goes inside a wrapper that carries our
    /// channel offer for that recipient, and to the boxes of the channel it gave us, once it has, instead of its mailbox.
    async fn deliver(
        &self,
        id: i64,
        position: u8,
        to: &Recipient,
        signed: Zeroizing<Vec<u8>>,
        (from, auth_seed): (&[u8; 32], &[u8; 32]),
        way: &mut Way,
    ) -> Result<()> {
        let recipient = &to.addr_key;
        let channels = self.channels.as_ref().filter(|channels| channels.enabled());
        let handed = match channels {
            Some(channels) => {
                self.deliver_wrapped(channels, (id, position), to, &signed, (from, auth_seed), &mut way.turn).await
            }
            None => self.deliver_to_mailbox(to, &signed, &mut way.turn).await,
        };
        if way.keeps_place && matches!(&handed, Ok(Handed { answer: Err(TransportError::NoTor), .. })) {
            // Nothing was sent.
            return self.again_later(id, position).await;
        }
        let ((state, retry_after), boxed_at) = match handed {
            Ok(Handed { answer, boxed_at }) => (outcome(answer), boxed_at),
            Err(NotHanded::Unsealable) => ((SentState::Failed(SendFailure::RecipientKey), None), None),
            // Nothing was sent: there is no key to seal it with.
            Err(NotHanded::Key(error)) => return self.no_key(id, position, error, way).await,
        };
        self.key_tries().remove(&(id, position));
        drop(signed);
        if state == SentState::Sent {
            // Drawn and stored under the mode's guard: a switch never falls in between.
            let _mode = self.privacy.guard().await;
            let now = local_now();
            // Its copy joins its mailbox's batch, at the batch's moment. If it is the first, that moment is the
            // mailbox's next slot, which does not depend on when this delivery went.
            let sent = self.store.with(move |s| Ok(s.get_sent(id)?.map(|sent| sent.summary))).await?;
            // First, so that the mail is never told to the other installations before where it was left.
            if let (Some(channels), Some(boxed_at), Some(sent)) = (channels, boxed_at, &sent) {
                // Without a date in the answer, never earlier than the mail's own.
                let boxed_at = boxed_at.max(sent.sent_at);
                channels.mail_boxed(sent.addr_key, *recipient, sent.message_id, boxed_at).await;
            }
            let due_if_first = match sent {
                Some(sent) => self.copy_slot(&sent.addr_key, now),
                None => self.privacy.sent_copies().due_at(now),
            };
            let key = *recipient;
            self.store.with(move |s| s.recipient_delivered(id, position, &key, now, due_if_first)).await?;
        } else if let SentState::Failed(reason) = state {
            self.refused(id, position, reason, way).await?;
        }
        let mut retry = self.retry_map();
        match retry_after {
            Some(seconds) => retry.insert((id, position), local_now().saturating_add_unsigned(seconds)),
            None => retry.remove(&(id, position)),
        };
        Ok(())
    }
}

/// How a delivery goes: with which moment of the pace, if it already has one (the first request takes it; each other
/// one waits for its own), and whether its recipient keeps its place in the queue until there is an answer
/// ([`paced`]). The default is the way without the private boxes.
#[derive(Default)]
struct Way {
    turn: Turn,
    keeps_place: bool,
}

/// Why nothing was handed to the server.
enum NotHanded {
    /// The envelope cannot be sealed to the recipient's key.
    Unsealable,
    /// There is no key to seal it to ([`Outbox::no_key`]).
    Key(KeyError),
}
use NotHanded::Unsealable;

/// How long a recipient whose key the server did not hand out waits before it is asked for again: an address created
/// a moment ago takes a little to hand its key in, and the server reads the registry every 30 s.
pub const KEY_WAIT: (std::time::Duration, std::time::Duration) =
    (std::time::Duration::from_secs(20), std::time::Duration::from_secs(40));
/// How many times in all the key of one recipient of one message is asked for before the user is told that the server
/// does not hand it out (some two minutes).
pub const KEY_MISSING_TRIES: u8 = 4;
/// The same when the server could not be asked (no network, a busy server): then the recipient stays `failed`
/// `network`, to retry by hand.
pub const KEY_NETWORK_TRIES: u8 = 6;

/// Where something goes through the server's anonymous way in.
#[derive(Clone, Copy)]
enum Target<'a> {
    /// An envelope to a mailbox (its `addrKey`).
    Mailbox(&'a [u8; 32]),
    /// The record of a private box (its id).
    Box(&'a [u8; 32]),
}

/// The server's answer to a box written before.
const BOX_EXISTS: &str = "box_exists";

impl Outbox {
    /// Holds a moment of the pace in `turn` to go with: the one it has, or the next. At once without a pace.
    async fn hold(&self, turn: &mut Turn) {
        if !turn.fresh() {
            *turn = self.client.turn().await;
        }
    }

    /// One request with the moment `turn`, which is spent.
    async fn post(
        &self,
        target: Target<'_>,
        body: bytes::Bytes,
        stamp: Option<&Stamp>,
        turn: &mut Turn,
    ) -> std::result::Result<HttpResponse, TransportError> {
        self.hold(turn).await;
        *turn = Turn::default();
        self.client.wrote(stamp);
        match target {
            Target::Mailbox(recipient) => self.client.deliver_stamped(recipient, body, stamp).await,
            Target::Box(id) => self.client.box_write_now(id, body, stamp).await,
        }
    }

    /// With the private boxes on: the signed mail goes inside a wrapper with our note for that recipient
    /// (`channels::Channels::prepare`), to the boxes of the channel it gave us if there is one (whole, or as a parcel
    /// and its ticket if it is too long for them: [`parcels`]) and otherwise to its mailbox, sealed like any mail.
    async fn deliver_wrapped(
        &self,
        channels: &Channels,
        key: (i64, u8),
        to: &Recipient,
        signed: &[u8],
        (from, auth_seed): (&[u8; 32], &[u8; 32]),
        turn: &mut Turn,
    ) -> std::result::Result<Handed, NotHanded> {
        let prepared = match channels.prepare(*from, auth_seed, to.addr_key, signed).await {
            Ok(Some(prepared)) => prepared,
            // To itself, or the store did not answer: as without the setting.
            Ok(None) | Err(_) => return self.deliver_to_mailbox(to, signed, turn).await,
        };
        let boxed = if prepared.private {
            self.write_boxes(channels, (from, &to.addr_key), auth_seed, &prepared.wrapped, turn).await
        } else if prepared.parcel {
            // Too long for the boxes: its pieces to the server's store, and only a ticket through the boxes.
            self.send_parcel(channels, key, (from, &to.addr_key), auth_seed, &prepared.wrapped, turn).await
        } else {
            None
        };
        if let Some(answer) = boxed {
            let taken = answer.as_ref().ok().filter(|answer| answer.status == 200);
            let boxed_at = taken.map(|answer| answer.date.and_then(|at| i64::try_from(at).ok()).unwrap_or_else(local_now));
            return Ok(Handed { answer, boxed_at });
        }
        self.deliver_to_mailbox(to, &prepared.wrapped, turn).await
    }

    /// `plaintext` sealed to the mailbox of `to` and delivered ([`Self::deliver_stamped`]), with the recipient's
    /// X-Wing key: the stored one, or the one the server hands out now, checked against the registry
    /// ([`kem::recipient_key`]). Without one nothing is sealed and nothing goes.
    async fn deliver_to_mailbox(
        &self,
        to: &Recipient,
        plaintext: &[u8],
        turn: &mut Turn,
    ) -> std::result::Result<Handed, NotHanded> {
        let key = kem::recipient_key(&self.client, &self.store, to).await.map_err(NotHanded::Key)?;
        let answer = self.deliver_stamped(&to.addr_key, &key, plaintext, turn).await?;
        Ok(Handed { answer, boxed_at: None })
    }

    fn key_tries(&self) -> std::sync::MutexGuard<'_, HashMap<(i64, u8), u8>> {
        self.key_tries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Recipient `position` of message `id` has no key to seal its envelope to, so nothing went out, and nothing ever
    /// goes sealed to anything else.
    ///
    /// - The server did not hand the key out ([`KeyError::Missing`]): the recipient may have created its address a
    ///   moment ago. It keeps waiting and is asked for again after [`KEY_WAIT`], [`KEY_MISSING_TRIES`] times in all;
    ///   then `failed` `key-unavailable`.
    /// - The server could not be asked ([`KeyError::Later`]): the same, [`KEY_NETWORK_TRIES`] times; then `failed`
    ///   `network`.
    /// - The key it gave is not the registry's ([`KeyError::Mismatch`]): `failed` `key-mismatch` at once.
    ///
    /// Only this recipient: the others of the message go at their own moments.
    async fn no_key(&self, id: i64, position: u8, error: KeyError, way: &Way) -> Result<()> {
        let (limit, reason) = match error {
            KeyError::Missing => (KEY_MISSING_TRIES, SendFailure::KeyUnavailable),
            KeyError::Later => (KEY_NETWORK_TRIES, SendFailure::Network),
            KeyError::Mismatch => (0, SendFailure::KeyMismatch),
            KeyError::Store => return Err(OutboxError::Store),
        };
        let tries = {
            let mut map = self.key_tries();
            let tries = map.entry((id, position)).or_insert(0);
            *tries = tries.saturating_add(1);
            *tries
        };
        if tries >= limit {
            self.key_tries().remove(&(id, position));
            if error == KeyError::Mismatch {
                log::error!("mail: the server gave a key that is not the recipient's; nothing was sent");
            }
            return self.refused(id, position, reason, way).await;
        }
        let after = super::random_between(KEY_WAIT.0, KEY_WAIT.1).as_secs();
        let at = local_now().saturating_add(i64::try_from(after).unwrap_or(i64::MAX));
        self.store.with(move |s| s.queue_recipient(id, position, at)).await?;
        self.deliveries.changed.notify_one();
        Ok(())
    }

    /// The receipts that go on their own now (`super::channels::receipts`): the ones no mail has taken in days, each in
    /// a box of its conversation's channel. One that cannot go is left for later.
    pub async fn deliver_receipts(&self, ctx: &impl SendContext) {
        let Some(channels) = &self.channels else { return };
        for (me, peer) in channels.receipts_alone().await.unwrap_or_default() {
            let Ok((_, auth_seed)) = self.sender(ctx, &me).await else { continue };
            let answer = self.write_boxes(channels, (&me, &peer), &auth_seed, &[], &mut Turn::default()).await;
            if !matches!(answer, Some(Ok(HttpResponse { status: 200, .. }))) {
                log::info!("mail: a receipt could not go now; tried again later");
                channels.receipt_later(me, peer).await;
            }
        }
    }

    /// Writes `wrapped` to the boxes of the channel `peer` gave `from`, one box after the other, each through the
    /// server's way in like an envelope (a send stamp, bound to the box, or the proof of work). Our place moves on with
    /// each box the server takes. A box already taken is another installation's of ours (or our own, from a try whose
    /// answer was lost): the mail starts again at the next free one, so its boxes are always together; the reader
    /// drops what was begun and keeps one mail per `messageId`. `None`: the server has no boxes, or there is no
    /// channel, and nothing was written: the mail goes to the mailbox. Otherwise the answer that decides the
    /// recipient's state: the last box's `200`, or the first refusal (a retry starts the mail again). The week's boxes
    /// are the server's week's (`Channels::place`): while the server's time is not known nothing is written, and the
    /// answer is that of a network that failed.
    ///
    /// The receipt we owe `peer` goes in what the mail leaves free of its last box; `wrapped` empty, it goes alone (and
    /// nothing goes if none is owed).
    async fn write_boxes(
        &self,
        channels: &Channels,
        (from, peer): (&[u8; 32], &[u8; 32]),
        auth_seed: &[u8; 32],
        wrapped: &[u8],
        turn: &mut Turn,
    ) -> Option<std::result::Result<HttpResponse, TransportError>> {
        let _writing = channels.write_guard().await;
        let (from, peer) = (*from, *peer);
        // Read under the guard: another mail may have moved it.
        let mut place = match channels.place(from, peer).await.ok()? {
            Placing::At(place) => place,
            Placing::Unknown => return None,
            // No week to write in: neither a box nor the mailbox, which would tell the server of the conversation.
            // The mail is tried again like one the network lost, a receipt at another moment.
            Placing::Later => return Some(Err(TransportError::Interrupted)),
        };
        let receipt = channels.receipt_for(from, auth_seed, peer, boxes::tail_room(wrapped.len())).await;
        if wrapped.is_empty() && receipt.ids.is_empty() {
            return None;
        }
        let pieces = boxes::split_with(wrapped, &receipt.block);
        let (mut next, mut conflicts, mut wrote) = (0, 0, false);
        loop {
            let piece = pieces.get(next)?;
            // The box's id is the same whatever goes in the box.
            let SealedBox { id, .. } = place.cap.seal(&[0; 32], piece).ok()?;
            let seal = |stamp: Option<&Stamp>| {
                // What the stamp was proved for: its key. Without one, bytes that say nothing.
                let bind = match stamp {
                    Some(stamp) => boxes::stamp_for(stamp.ephemeral(), &id).0,
                    None => random_bytes(),
                };
                place.cap.seal(&bind, piece).map(|sealed| bytes::Bytes::from(sealed.record)).map_err(|_| Unsealable)
            };
            let answer = match self.deliver_with(Target::Box(&id), seal, turn).await {
                Ok(Ok(answer)) => answer,
                Ok(Err(error)) => return Some(Err(error)),
                Err(_) => return None,
            };
            let exists = answer.status == 409
                && serde_json::from_slice::<serde_json::Value>(&answer.body).is_ok_and(|v| v["error"] == BOX_EXISTS);
            match answer.status {
                200 => {
                    wrote = true;
                    next += 1;
                    place.cap.advance();
                }
                _ if exists => {
                    conflicts += 1;
                    if conflicts > channels.config().max_conflicts {
                        return Some(Err(TransportError::Interrupted));
                    }
                    next = 0;
                    // One taken is most likely another device writing now; two, a device that has not been here.
                    if conflicts == 1 {
                        place.cap.advance();
                    } else if channels.next_free(&mut place).await.is_err() {
                        return Some(Err(TransportError::Interrupted));
                    }
                }
                // A server without private boxes: nothing of this mail is there.
                404 | 405 if !wrote => return None,
                _ => return Some(Ok(answer)),
            }
            if channels.keep_place(from, peer, &place).await.is_err() {
                // Not kept: the next mail finds these boxes taken, and goes on after them.
                log::warn!("mail: a conversation's position could not be kept");
            }
            if next == pieces.len() {
                channels.receipt_given(from, peer, receipt.ids).await;
                return Some(Ok(HttpResponse { status: 200, date: answer.date, retry_after: None, body: Vec::new() }));
            }
        }
    }
}

impl Outbox {
    /// A stamp for one envelope: one ready, or the one being made if it comes within [`STAMP_WAIT`]; with `needed`
    /// (the server refused the envelope for want of one), one made on request within [`STAMP_NEEDED_WAIT`]. Its
    /// number is stored as handed to the server before it goes (never proved again); if that cannot be stored, none.
    async fn stamp(&self, needed: bool) -> Option<Stamp> {
        let reserve = self.stamps.as_ref()?;
        let stamp = if needed { reserve.take_needed(STAMP_NEEDED_WAIT).await } else { reserve.take_within(STAMP_WAIT).await }?;
        let (n, day, index) = (stamp.bono(), stamp.day(), stamp.index());
        match self.store.with(move |s| s.stamp_spent(n, day, index)).await {
            Ok(()) => Some(stamp),
            Err(_) => {
                log::warn!("mail: a send stamp could not be noted; the delivery goes without one");
                None
            }
        }
    }

    /// Seals `plaintext` to the box `recipient` (its X-Wing key is `key`) and delivers it, with a send stamp if there
    /// is one ([`Self::stamp`]). Every envelope comes here: mail to its recipients and the batches of copies to our
    /// own box alike (the server cannot tell them apart, so both spend the day's quota).
    ///
    /// The envelope is sealed at each try: with a stamp, with the ephemeral key the stamp was proved for (the server
    /// checks that they match); without one, with a fresh key.
    ///
    /// - `409` `stamp_used` (another device with the same bono): the next stamp, and the envelope sealed again for
    ///   it, up to [`MAX_STAMPS_PER_ENVELOPE`].
    /// - `503` `root_unknown` (the server has not read the stamp's checkpoint yet): the same stamp and envelope again
    ///   after the `Retry-After`, up to [`ROOT_UNKNOWN_RETRIES`] times; then the answer stands (`chain-unavailable`).
    /// - `400` `stamp_invalid`, or `431` from a server from before stamps: without a stamp. `400` `stamp_stale`: the
    ///   same, and the stamps kept ready are dropped until the registry is read again.
    /// - `429` `stamp_required` to an envelope that went without a stamp, when one can still be made today: one is
    ///   waited for ([`STAMP_NEEDED_WAIT`]) and the envelope goes once more with it. Otherwise the answer stands
    ///   (`daily-limit`).
    ///
    /// Without a stamp, as before stamps (the proof of work if asked).
    async fn deliver_stamped(
        &self,
        recipient: &[u8; 32],
        key: &[u8],
        plaintext: &[u8],
        turn: &mut Turn,
    ) -> std::result::Result<std::result::Result<HttpResponse, TransportError>, NotHanded> {
        let seal = |stamp: Option<&Stamp>| {
            let sealed = match stamp {
                Some(stamp) => seal_envelope_stamped(recipient, key, plaintext, stamp.ephemeral()),
                None => seal_envelope(recipient, key, plaintext),
            };
            sealed.map(bytes::Bytes::from).map_err(|_| Unsealable)
        };
        self.deliver_with(Target::Mailbox(recipient), seal, turn).await
    }

    /// [`Self::deliver_stamped`] for anything that goes through the server's anonymous way in: `seal` makes the body
    /// for the stamp it goes with (or for none), and `target` says where it is posted. Each request goes at a moment of
    /// the pace, if there is one (the first at `turn`, if it holds one), and a stamp is taken once it has come: stamps
    /// are good for a day and a checkpoint, and the queue may be long.
    async fn deliver_with(
        &self,
        target: Target<'_>,
        seal: impl Fn(Option<&Stamp>) -> std::result::Result<bytes::Bytes, NotHanded>,
        turn: &mut Turn,
    ) -> std::result::Result<std::result::Result<HttpResponse, TransportError>, NotHanded> {
        // Stamps tried, whether the server refused one outright, and whether one was waited for on its request.
        let (mut tries, mut refused, mut waited) = (0u8, false, false);
        self.hold(turn).await;
        let mut stamp = self.stamp(false).await;
        loop {
            let Some(with) = stamp.take() else {
                let answer = match self.post(target, seal(None)?, None, turn).await {
                    Ok(answer) => answer,
                    Err(error) => return Ok(Err(error)),
                };
                let wants_stamp = answer.status == 429 && answer_error(&answer) == Some(STAMP_REQUIRED);
                let may_wait = !refused && !waited && tries < MAX_STAMPS_PER_ENVELOPE;
                if wants_stamp && may_wait && self.stamps.as_ref().is_some_and(|reserve| reserve.may_come()) {
                    waited = true;
                    stamp = self.stamp(true).await;
                    if stamp.is_some() {
                        log::info!("mail: the server wants a send stamp; the delivery goes again with one");
                        continue;
                    }
                }
                return Ok(Ok(answer));
            };
            tries += 1;
            let envelope = seal(Some(&with))?;
            let mut unknown = 0;
            let answer = loop {
                let answer = match self.post(target, envelope.clone(), Some(&with), turn).await {
                    Ok(answer) => answer,
                    Err(error) => return Ok(Err(error)),
                };
                if answer.status != 503 || answer_error(&answer) != Some(ROOT_UNKNOWN) || unknown >= ROOT_UNKNOWN_RETRIES {
                    break answer;
                }
                unknown += 1;
                log::info!("mail: the server does not know a send stamp's checkpoint yet; the same goes again");
                let wait = answer.retry_after.map_or(ROOT_UNKNOWN_WAIT, std::time::Duration::from_secs);
                tokio::time::sleep(wait.min(ROOT_UNKNOWN_MAX_WAIT)).await;
            };
            match (answer.status, answer_error(&answer)) {
                (409, Some(STAMP_USED)) => {
                    log::info!("mail: a send stamp was already used; the next one goes");
                    self.hold(turn).await;
                    stamp = if tries < MAX_STAMPS_PER_ENVELOPE { self.stamp(false).await } else { None };
                }
                // 431: a server from before stamps (its request head is at most 8 KiB, and a stamp alone is about
                // 7.9 KB) refuses the head; it would never take the delivery with one.
                (400, Some(STAMP_INVALID | STAMP_STALE)) | (431, _) => {
                    if answer_error(&answer) == Some(STAMP_STALE)
                        && let Some(reserve) = &self.stamps
                    {
                        reserve.forget_checkpoint();
                    }
                    log::warn!("mail: the server did not take a send stamp; the delivery goes without one");
                    refused = true;
                }
                _ => return Ok(Ok(answer)),
            }
        }
    }
}

impl Outbox {
    /// Delivers the batch of our mailbox `from`: every copy of it waiting to go and at least `min_delay` old
    /// (the privacy mode's), the very mails that were signed for their recipients, packed in age order into one
    /// envelope ([`first_piece`], `e2e::sign_sent_batch`) sealed to our own X-Wing key, and delivered anonymously like
    /// any mail, send stamp included ([`Self::deliver_stamped`]). What the server answers:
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
        // At the pace of the cover traffic the moment comes first: what goes is what is there by then (a mail deleted
        // while it waited has no copy in it).
        let mut turn = self.client.turn().await;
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
            let found = self.store.with(move |s| Ok(s.get_sent(sent_id)?.map(|sent| (sent, s.sent_recipients(sent_id))))).await?;
            let Some((sent, list)) = found else { continue };
            waiting.push((copy, sent, list?));
        }
        let lengths: Vec<usize> = waiting.iter().map(|(_, sent, list)| signed_length(sent, list)).collect();
        let mut mails = Vec::new();
        let mut unbuildable = Vec::new();
        for index in first_piece(&lengths, self.piece_limit(&addr_key)) {
            let (copy, sent, list) = &waiting[index];
            match sign_copy(sent, list, copy, from) {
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
        // Our own key, from the seed: nobody is asked for it.
        let own_key = from.keys.kem_public.as_slice();
        let answer = match e2e::sign_sent_batch(&from.keys.auth_seed, &addr_key, &bytes) {
            Ok(batch) => self.deliver_stamped(&addr_key, own_key, &batch, &mut turn).await.ok(),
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
fn signed_length(sent: &SentMessage, list: &[SentRecipient]) -> usize {
    let summary = &sent.summary;
    let recipients: Vec<usize> = list.iter().map(|r| r.address.len()).collect();
    e2e::mail_length(summary.from_addr.len(), &recipients, summary.subject.len(), sent.body.len())
}

/// The stored list as the mail's recipients. `first_key` stands in for the first one's key when it was never
/// stored (a message sent before v12 to one recipient); another without its key cannot be signed again: `None`.
fn parties(list: &[SentRecipient], first_key: Option<[u8; 32]>) -> Option<Vec<Party<'_>>> {
    list.iter()
        .map(|r| {
            let key = r.addr_key.or(if r.position == 0 { first_key } else { None })?;
            Some(Party { addr_key: key, address: &r.address })
        })
        .collect()
}

/// The stored message as the mail it was signed as (Message-ID, date, sender text as first sent, the list).
fn stored_mail<'a>(sent: &'a SentMessage, recipients: &'a [Party<'a>]) -> Option<OutgoingMail<'a>> {
    let summary = &sent.summary;
    Some(OutgoingMail {
        message_id: summary.message_id,
        date: u64::try_from(summary.sent_at).ok()?,
        sender: Party { addr_key: summary.addr_key, address: &summary.from_addr },
        recipients,
        in_reply_to: summary.in_reply_to,
        subject: &summary.subject,
        body: &sent.body,
    })
}

/// A copy's mail exactly as it was signed for its recipients: `None` if the format refuses it now.
fn sign_copy(
    sent: &SentMessage,
    list: &[SentRecipient],
    copy: &PendingCopy,
    from: &SyncTarget,
) -> Option<Zeroizing<Vec<u8>>> {
    let recipients = parties(list, Some(copy.to_addr_key))?;
    e2e::sign_mail(&from.keys.auth_seed, &stored_mail(sent, &recipients)?).ok()
}

/// The stored message as the same mail again, signed for `recipient` (one of its list; the first one of a message
/// sent before v12 gives its key here); the failure to store if the format refuses it now.
fn sign_again(
    sent: &SentMessage,
    list: &[SentRecipient],
    auth_seed: &[u8; 32],
    recipient: &Recipient,
) -> std::result::Result<Zeroizing<Vec<u8>>, SendFailure> {
    let first_key = list.first().filter(|r| r.address == recipient.address).map(|_| recipient.addr_key);
    let recipients = parties(list, first_key).ok_or(SendFailure::Failed)?;
    let mut mail = stored_mail(sent, &recipients).ok_or(SendFailure::Failed)?;
    if list.iter().any(|r| r.address == recipient.address && r.reply_hidden) {
        mail.in_reply_to = None;
    }
    e2e::sign_mail(auth_seed, &mail).map_err(|_| SendFailure::Failed)
}

pub mod paced;
mod parcels;

#[cfg(test)]
mod tests;
