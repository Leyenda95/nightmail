//! MailSync: downloads each address's mail separately.
//!
//! A round ([`MailSync::sync_one`]) fetches one address, with its own [`Session`] (its own server time and pace).
//! Two rounds of the same address never overlap; when each address is fetched is decided by [`super::schedule`] (one by
//! one, each at its own random moment, beside one that is stuck). Rounds of different addresses may run together: all
//! they share in memory is per address, and in the store each write is one transaction on the single connection, with
//! each address's rows its own (see the locks on [`MailSync`]). Per address:
//! 1. **Pass from the stored cursor**, so new mail arrives first.
//! 2. **Relist from 0**, once per app session: recovers what the cursor may have skipped, retries `failed` messages
//!    and, if the server is behind the stored cursor, moves back to it. It may span several rounds and only advances
//!    over gap-free stretches.
//!
//! What counts as new mail (the app's notification) is decided here, per address: `SyncReport::fresh`.
//!
//! End-to-end mail ([`super::inbox`]) needs its sender looked up in the registry before it is stored, through the
//! [`SenderDirectory`] each round is given. If the registry does not answer, the mail is kept aside in the store and
//! tried again at the start of later rounds for that address: `sender_retry_base` after the first try, doubling up to
//! `sender_retry_cap`, at most `sender_max_attempts` times per app session (each session starts them again). Mail
//! waiting this way is not downloaded again and does not hold the cursor back. If the registry answers that it does not
//! have the sender, the mail is stored unverified and shown as "checking sender": it is looked up again
//! `sender_checks` times, `sender_check_base` after it arrived and doubling, also at the start of later rounds, and
//! only then is it unverified for good ("sender not found", softer than the other reasons, which are proof of a
//! forgery: `e2e::SenderProblem`). These lookups are kept in the store, so they go on after a restart.
//!
//! A sent copy (our own sent mail, delivered to our own address: [`super::send`]) needs no lookup: it is checked
//! against the address's own key and stored in Sent, marked read, once per `messageId`, and its envelope gets a read
//! mark for the server like any mail read (`push_read_marks`). A forged one is skipped as `forged-sender`.
//!
//! In each pass:
//! - anything already stored or skipped is not requested again (when relisting, `failed` ones are);
//! - per message: download (at most its bucket) → open, parse (with the circuit breaker, [`parser::parse_once`]) and
//!   store, all on one blocking thread;
//! - **definitive** skips: cannot be opened (`undecryptable`), the server does not have it (`not-found`), larger than
//!   its bucket (`too-large`), forged (`forged-sender`: not end-to-end mail, yet a `From`, `Sender`, `Reply-To`,
//!   `Resent-From` or `Resent-Sender` address is at our mail domain or a subdomain of it; NightMail only ever sends
//!   end-to-end mail, so it is dropped unseen and nobody is told). A transient failure (timeout, cut, 5xx…) only
//!   counts an attempt if the previous counted one was more than `attempt_spacing` ago; at `max_attempts` it becomes
//!   `failed`, which is not definitive: each session's relist retries it. `max_pending_in_a_row` consecutive
//!   transient failures stop the address (something is wrong with the network or server; no point burning attempts);
//! - the stored (monotonic) cursor and the relist progress only advance up to the last gap-free point;
//! - a byte budget per address and round, and a round deadline.
//!
//! [`MailSync::stop`] is immediate and awaitable: it interrupts pauses, waits and in-flight requests, and returns once
//! the round has released the store. Dropping the [`MailSync::sync_one`] future is also safe: every store write is
//! atomic and one already running finishes on its own blocking thread.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use zeroize::{Zeroize, Zeroizing};

use super::client::{
    ListedMessage, MAX_CURSOR, MAX_READ_MARKS, MailError, MailboxClient, MessagePage, Session, is_message_id,
    local_now,
};
use super::directory::DirectoryError;
use super::e2e::{Address, Party, SenderProblem, SentCopyError, is_e2e_mail, is_sent_copy, open_sent_copy};
use super::inbox::{self, Arrival, SenderAnswer, SenderDirectory, Settled};
use super::parser::{self, Breaker};
use super::read_marks::mark_set_now;
use super::sent_copies::copy_mark_delay;
use crate::crypto::open_envelope;
use crate::keys::AddressKeys;
use crate::store::{
    CopyInsert, E2eInsert, LocalStore, NewMessage, NewSentMessage, PendingE2e, ReadMark, SkipReason, StoreError,
};
use crate::transport::TransportError;

/// Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncConfig {
    /// Maximum pages per pass.
    pub max_pages: u32,
    /// Wait after an address's first failure; doubles with each consecutive failure up to `backoff_cap`.
    pub backoff_base: Duration,
    pub backoff_cap: Duration,
    /// Counted attempts before a message is marked `failed`.
    pub max_attempts: u32,
    /// Minimum gap between two counted attempts on the same message.
    pub attempt_spacing: Duration,
    /// Consecutive transient failures that stop the address for this round.
    pub max_pending_in_a_row: u32,
    /// Envelope bytes per address and round.
    pub round_budget: u64,
    /// Deadline for a round (one address in the app: `MailSync::sync_one`).
    pub round_timeout: Duration,
    /// Wait before looking up the sender of an end-to-end mail again after the registry did not answer; doubles with
    /// each try up to `sender_retry_cap`.
    pub sender_retry_base: Duration,
    pub sender_retry_cap: Duration,
    /// Tries per app session to look up the sender of one mail.
    pub sender_max_attempts: u32,
    /// Wait before looking up again the sender of an end-to-end mail that the registry did not have; doubles with
    /// each lookup (by default 10, 20, 40, 80, 160, 320 s: lookups at 10, 30, 70, 150, 310 and 630 s after arrival,
    /// some 10 minutes in all). A new address is seen by other apps some 15 s after it is shown as ready on the local
    /// devnet; finality can be slower on other networks.
    pub sender_check_base: Duration,
    /// Lookups after the first one before such a mail stays unverified for good.
    pub sender_checks: u32,
    /// Such lookups per address and round, so a backlog of them never holds up downloading new mail; the rest wait
    /// for the next round.
    pub sender_checks_per_round: u32,
    /// Read-marks requests per address in one go ([`MailSync::push_read_marks`]); what is left waits for the next.
    pub max_read_mark_requests: u32,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            max_pages: 20,
            backoff_base: Duration::from_secs(1),
            backoff_cap: Duration::from_secs(300),
            max_attempts: 5,
            attempt_spacing: Duration::from_secs(10 * 60),
            max_pending_in_a_row: 3,
            round_budget: 256 << 20,
            // Per address (a round is one address: `sync_one`). Two whole requests at Tor's limit
            // (`deadlines::SYNC_ROUND`), so one slow request does not cut every turn. A stalled address holds the
            // others back `schedule::STUCK_AFTER` (30 s without progress), but with `schedule::MAX_IN_FLIGHT` stalled
            // at once the others wait until one of them ends, up to this deadline. What it leaves (a long backlog)
            // goes on from its cursor at its next turn.
            round_timeout: crate::deadlines::SYNC_ROUND,
            sender_retry_base: Duration::from_secs(60),
            sender_retry_cap: Duration::from_secs(60 * 60),
            sender_max_attempts: 8,
            sender_check_base: Duration::from_secs(10),
            sender_checks: 6,
            sender_checks_per_round: 10,
            // 20 × 60 marks: a whole "mark all as read" of a big mailbox in one go, still a bounded burst.
            max_read_mark_requests: 20,
        }
    }
}

/// One of our addresses, with its keys.
pub struct SyncTarget {
    pub addr_key: [u8; 32],
    /// As `local@domain` in lowercase: an end-to-end mail is verified only if it was signed for exactly this text.
    pub address: String,
    pub keys: AddressKeys,
}

/// Round summary, without saying which addresses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// New messages stored.
    pub stored: usize,
    /// Messages skipped in this round.
    pub skipped: usize,
    /// Addresses that failed in this round.
    pub failed: usize,
    /// Addresses postponed because of earlier failures.
    pub deferred: usize,
    /// The new mail within `stored`: what the from-cursor pass stored for addresses that were already caught up when
    /// the round started (see `MailSync::caught_up`). Backlog and relist recoveries do not count.
    pub fresh: usize,
}

/// What a round ([`MailSync::sync_one`]) did: its report, and how many stored mails got their final sender verdict
/// (shown in the reader as "checking sender" until then; not in the report, which the UI gets as it is), and how many
/// copies of our own sent mail went back to «Sent» (a restore: never new mail, so never in `stored`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fetched {
    pub report: SyncReport,
    pub verdicts: usize,
    pub sent_restored: usize,
}

impl Fetched {
    /// Whether the UI has anything new to read: mail stored or skipped, a sender verdict, or a sent mail back in
    /// «Sent». A round that only found nothing new (or an address still waiting after a failure) changes nothing on
    /// screen.
    pub fn changed_anything(&self) -> bool {
        self.report.stored > 0 || self.report.skipped > 0 || self.verdicts > 0 || self.sent_restored > 0
    }
}

#[derive(Debug, Clone, Copy)]
struct Backoff {
    failures: u32,
    not_before: Instant,
}

/// Relist from 0, once per app session and address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relist {
    /// To do or in progress: continue from this cursor.
    Pending(u64),
    Done,
}

/// Why an address is left unfinished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Halt {
    /// Failure: postponed.
    Error(MailError),
    /// Budget, deadline or stop: not a failure.
    Pause,
}

impl From<MailError> for Halt {
    fn from(error: MailError) -> Self {
        Self::Error(error)
    }
}

impl From<StoreError> for Halt {
    fn from(_: StoreError) -> Self {
        Self::Error(MailError::Store)
    }
}

/// What happened to a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Stored or skipped: not requested again.
    Done,
    /// Transient failure: will be retried.
    Pending(MailError),
}

/// A round: its stop generation, deadline and where to look up the senders of end-to-end mail.
struct Round<'a> {
    generation: u64,
    deadline: Instant,
    senders: &'a dyn SenderDirectory,
    /// A lookup in this round found the registry not answering: the rest of the round does not ask again.
    registry_down: AtomicBool,
    /// Stored mail whose sender check got its final verdict in this round ([`Fetched::verdicts`]).
    verdicts: AtomicUsize,
    /// Sent mail back in «Sent» from its copy in this round ([`Fetched::sent_restored`]).
    sent_restored: AtomicUsize,
}

/// One address in one round.
struct Pass<'a> {
    target: &'a SyncTarget,
    session: Session<'a>,
    budget: u64,
    round: &'a Round<'a>,
    report: &'a mut SyncReport,
    /// Whatever is stored now is new mail (`SyncReport::fresh`).
    fresh: bool,
    /// Messages already downloaded this round and whether they finished, so the second pass does not request them
    /// again.
    tried: HashMap<String, bool>,
}

impl Pass<'_> {
    fn addr_key(&self) -> [u8; 32] {
        self.target.addr_key
    }

    /// Takes `bytes` from the budget if they fit.
    fn spend(&mut self, bytes: u64) -> bool {
        let fits = bytes <= self.budget;
        self.budget = self.budget.saturating_sub(if fits { bytes } else { 0 });
        fits
    }
}

/// Local Unix seconds (see [`MailSync::with_clock`]).
pub(crate) type LocalClock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub struct MailSync {
    client: MailboxClient,
    store: Arc<LocalStore>,
    config: SyncConfig,
    backoff: Mutex<HashMap<[u8; 32], Backoff>>,
    relists: Mutex<HashMap<[u8; 32], Relist>>,
    /// Addresses caught up in this session: their from-cursor pass reached the end of the list in a round without
    /// failure or postponement. From then on, what that pass stores is new mail. Locking creates a new `MailSync`, so
    /// mail that arrived meanwhile, and older mail of a restored or newly created address, counts as backlog.
    caught_up: Mutex<HashSet<[u8; 32]>>,
    /// Last counted attempt per message (in memory: after an app restart the first one counts again).
    attempts: Mutex<HashMap<([u8; 32], String), Instant>>,
    /// Addresses whose end-to-end mail waiting for a sender lookup got its tries back in this session.
    rearmed: Mutex<HashSet<[u8; 32]>>,
    /// Held shared by every round and read-marks push; [`MailSync::stop`] takes it alone, so it returns once none of
    /// them uses the store.
    rounds: tokio::sync::RwLock<()>,
    /// One lock per address: never two rounds of the same address, and its read marks wait for its own round only.
    mailboxes: Mutex<HashMap<[u8; 32], Arc<tokio::sync::Mutex<()>>>>,
    /// When each address's round last received something (a listing page or a message): [`MailSync::progress`].
    progress: Mutex<HashMap<[u8; 32], Instant>>,
    /// Bumped by every `stop()`; a round stops once it is no longer its own.
    stop_generation: AtomicU64,
    stop_notify: Notify,
    /// Local Unix seconds for the dates and waits kept in the store: [`local_now`]. Tests give their own clock, so
    /// what is due does not depend on the system clock being stepped (a time sync) in the middle of a test.
    now: LocalClock,
    /// Our mail domain (the network's): mail that is not end-to-end and claims to come from it is forged.
    mail_domain: Arc<str>,
}

/// Cursor after finishing the first `done` messages of the page. Without the whole page, a message's sequence number
/// is only known if the page is contiguous (`next` = `since` + messages).
fn cursor_after(since: u64, page: &MessagePage, done: usize) -> u64 {
    let contiguous = page.next == since + page.messages.len() as u64;
    match done {
        _ if done == page.messages.len() => page.next,
        _ if contiguous => since + done as u64,
        _ => since,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the blocking step made of a downloaded envelope.
enum Kept {
    /// It does not open.
    Undecryptable,
    /// Stored; `true` if it is new.
    Stored(bool),
    /// A copy of our own sent mail ([`keep_sent_copy`]); `restored`: it put a sent mail back in «Sent». Never new mail.
    SentCopy { restored: bool },
    /// Marked as an end-to-end mail, but neither that nor a MIME message the parser can read ([`inbox`]).
    Unparseable,
    /// Not end-to-end mail, yet it claims to come from our mail domain ([`claims_our_domain`]): dropped unseen.
    Forged,
    /// An end-to-end mail: its sender must be looked up before it is stored.
    E2e { plaintext: Zeroizing<Vec<u8>>, declared: Address },
    /// An end-to-end mail kept aside until its sender can be looked up.
    Pending,
}

/// Opens the envelope and stores it as a MIME message ([`keep_mime`]), unless it holds a copy of our own sent mail
/// ([`keep_sent_copy`]) or an end-to-end mail, readable or not ([`inbox`]). On a blocking thread.
fn keep_envelope(
    store: &LocalStore,
    (secret, auth_public): (&[u8; 32], &[u8; 32]),
    (addr_key, domain): ([u8; 32], &str),
    listed: &ListedMessage,
    envelope: Vec<u8>,
) -> crate::store::Result<Kept> {
    let Ok(raw) = open_envelope(secret, &envelope) else { return Ok(Kept::Undecryptable) };
    drop(envelope);
    if is_sent_copy(&raw) {
        return keep_sent_copy(store, (addr_key, auth_public), listed, &raw);
    }
    if let Some(declared) = inbox::declared_sender(&raw) {
        return Ok(Kept::E2e { plaintext: raw, declared });
    }
    if inbox::is_unreadable_e2e(&raw) {
        return Ok(Kept::Unparseable);
    }
    keep_mime(store, (addr_key, domain), listed, raw)
}

/// A copy of a mail sent from this address: back in «Sent» on a restored device, only seen on the one that sent it
/// (deduplicated by Message-ID), never in the inbox. Only a copy signed with this address's own key is taken; anything
/// else is dropped unseen, as forged if it decodes ([`Kept::Forged`]), as unparseable if it does not.
fn keep_sent_copy(
    store: &LocalStore,
    (addr_key, auth_public): ([u8; 32], &[u8; 32]),
    listed: &ListedMessage,
    raw: &[u8],
) -> crate::store::Result<Kept> {
    let mail = match open_sent_copy(raw, &addr_key, auth_public) {
        Ok(mail) => mail,
        Err(SentCopyError::Forged) => return Ok(Kept::Forged),
        Err(SentCopyError::Invalid) => return Ok(Kept::Unparseable),
    };
    let Ok(sent_at) = i64::try_from(mail.date) else { return Ok(Kept::Unparseable) };
    let sent = NewSentMessage {
        message_id: mail.message_id,
        addr_key,
        from_addr: mail.sender.address.clone(),
        to_addr: mail.recipient.address.clone(),
        subject: mail.subject.to_string(),
        body: Zeroizing::new(mail.body.to_string()),
        sent_at,
    };
    // Its read mark is set at a random moment up to some hours ahead, so it is not always read within the hour.
    let mark_at = (listed.read != Some(true)).then(|| mark_set_now().saturating_add(copy_mark_delay()));
    let inserted = store.insert_sent_from_copy(&addr_key, &listed.id, &sent, mark_at)?;
    if inserted == CopyInsert::Dropped {
        log::warn!("mail: a sent copy was not kept (address abandoned, or its Message-ID taken)");
    }
    Ok(Kept::SentCopy { restored: matches!(inserted, CopyInsert::New(_)) })
}

/// Whether a message that is not end-to-end mail names a sender at our mail `domain` or a subdomain of it. NightMail
/// only sends end-to-end mail, so such a message is forged.
fn claims_our_domain(raw: &[u8], domain: &str) -> bool {
    parser::claimed_senders(raw).iter().any(|address| parser::at_domain(address, domain))
}

/// Parses (with the circuit breaker) and stores a MIME message, and forgets its failed attempts. A plaintext with the
/// end-to-end marker that does not parse either is not stored ([`Kept::Unparseable`]), nor one that claims to come
/// from our mail `domain` ([`Kept::Forged`]).
fn keep_mime(
    store: &LocalStore,
    (addr_key, domain): ([u8; 32], &str),
    listed: &ListedMessage,
    mut raw: Zeroizing<Vec<u8>>,
) -> crate::store::Result<Kept> {
    if claims_our_domain(&raw, domain) {
        return Ok(Kept::Forged);
    }
    // `raw` stays in `Zeroizing` until `NewMessage` is built, so it is wiped on drop if `parse_once` fails.
    let marker = [&addr_key[..], listed.id.as_bytes()].concat();
    let parsed = parser::parse_once(store, Breaker::Sync, &marker, &raw)?;
    if parsed.is_none() && is_e2e_mail(&raw) {
        return Ok(Kept::Unparseable);
    }
    let mut message = NewMessage {
        addr_key,
        server_id: listed.id.clone(),
        received_at: listed.received_at,
        size_bucket: listed.size,
        raw: std::mem::take(&mut *raw),
        parsed: parsed.map(|message| message.fields()).unwrap_or_default(),
    };
    let inserted = store.insert_message(&message);
    // Do not leave plaintext in freed memory. Partial: the parser's copies (strings in `ParsedMessage`) are not
    // wiped.
    message.raw.zeroize();
    let new = inserted?.is_some();
    store.forget_skipped(&addr_key, &listed.id)?;
    Ok(Kept::Stored(new))
}

/// When to look up again: `next_at` for a mail kept aside because the registry did not answer (its first try counted),
/// `check_at` for one stored while the registry does not have its sender yet.
#[derive(Debug, Clone, Copy)]
struct Due {
    next_at: i64,
    check_at: i64,
}

/// Stores an end-to-end mail with the registry's answer about its sender, or keeps it aside if there was none. On a
/// blocking thread.
fn keep_e2e(
    store: &LocalStore,
    (arrival, domain): (&Arrival, &str),
    listed: &ListedMessage,
    plaintext: Zeroizing<Vec<u8>>,
    (declared, answer): (&Address, SenderAnswer),
    due: Due,
) -> crate::store::Result<Kept> {
    let next_at = due.next_at;
    match inbox::settle(store, arrival, &plaintext, declared, answer, due.check_at)? {
        Settled::Stored(inserted) => Ok(Kept::Stored(matches!(inserted, E2eInsert::Stored { .. }))),
        Settled::SenderUnavailable => {
            let pending = PendingE2e {
                addr_key: arrival.addr_key,
                server_id: arrival.server_id.clone(),
                received_at: arrival.received_at,
                size_bucket: arrival.size_bucket,
                plaintext,
            };
            store.add_e2e_pending(&pending, next_at)?;
            Ok(Kept::Pending)
        }
        // `declared_sender` decoded it, so this does not happen; if it did, it is a MIME message like any other.
        Settled::NotE2e => keep_mime(store, (arrival.addr_key, domain), listed, plaintext),
    }
}

/// Tries a mail waiting for its sender lookup again: `Some(true)` if it was stored as a new message, `None` if it
/// still waits (`attempts` tries so far, the next one due at `next_at`). On a blocking thread.
fn retry_e2e(
    store: &LocalStore,
    arrival: &Arrival,
    pending: &PendingE2e,
    declared: &Address,
    answer: SenderAnswer,
    (attempts, due): (u32, Due),
) -> crate::store::Result<Option<bool>> {
    let (addr_key, id, next_at) = (&arrival.addr_key, &arrival.server_id, due.next_at);
    match inbox::settle(store, arrival, &pending.plaintext, declared, answer, due.check_at)? {
        Settled::Stored(inserted) => Ok(Some(matches!(inserted, E2eInsert::Stored { .. }))),
        Settled::SenderUnavailable => store.retry_e2e_pending(addr_key, id, attempts, next_at).map(|()| None),
        Settled::NotE2e => store.drop_e2e_pending(addr_key, id).map(|()| Some(false)),
    }
}

/// A skip that is never retried.
fn is_definitive(reason: SkipReason) -> bool {
    matches!(reason, SkipReason::Undecryptable | SkipReason::TooLarge | SkipReason::NotFound | SkipReason::ForgedSender)
}

/// Of `ids`, those not to request: stored or skipped (when relisting, only definitive skips).
fn done_ids(
    store: &LocalStore,
    addr_key: &[u8; 32],
    ids: &[String],
    relisting: bool,
) -> crate::store::Result<HashSet<String>> {
    let mut done = store.known_server_ids(addr_key, ids)?;
    for id in ids {
        if done.contains(id) {
            continue;
        }
        if store.skip_reason(addr_key, id)?.is_some_and(|reason| !relisting || is_definitive(reason)) {
            done.insert(id.clone());
        }
    }
    Ok(done)
}

impl MailSync {
    /// `mail_domain` is the network's mail domain: mail that is not end-to-end and claims to come from it (or from a
    /// subdomain) is dropped unseen.
    pub fn new(client: MailboxClient, store: Arc<LocalStore>, config: SyncConfig, mail_domain: &str) -> Self {
        Self {
            client,
            store,
            config,
            backoff: Mutex::default(),
            relists: Mutex::default(),
            caught_up: Mutex::default(),
            attempts: Mutex::default(),
            rearmed: Mutex::default(),
            rounds: tokio::sync::RwLock::new(()),
            mailboxes: Mutex::default(),
            progress: Mutex::default(),
            stop_generation: AtomicU64::new(0),
            stop_notify: Notify::new(),
            now: Arc::new(local_now),
            mail_domain: Arc::from(mail_domain),
        }
    }

    /// The same, with `now` as its local clock.
    #[cfg(test)]
    pub(crate) fn with_clock(mut self, now: LocalClock) -> Self {
        self.now = now;
        self
    }

    fn now(&self) -> i64 {
        (self.now)()
    }

    /// Stops the current rounds as soon as possible and returns once all have released the store (stored data is
    /// kept). With no round running it returns at once and does not affect the next one.
    pub async fn stop(&self) {
        self.interrupt();
        drop(self.rounds.write().await);
    }

    /// Like [`MailSync::stop`] without waiting: the current round stops at its next safe point on its own.
    pub fn interrupt(&self) {
        self.stop_generation.fetch_add(1, Ordering::SeqCst);
        self.stop_notify.notify_waiters();
    }

    /// Tests: waits for every round to end and holds the next ones, like a stop that cannot finish.
    #[cfg(test)]
    pub(crate) async fn hold_round(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.rounds.write().await
    }

    /// Tests: holds `addr_key` like a round of it stuck on a blocking thread (which cannot be interrupted).
    #[cfg(test)]
    pub(crate) async fn hold_mailbox(
        &self,
        addr_key: [u8; 32],
    ) -> (tokio::sync::RwLockReadGuard<'_, ()>, tokio::sync::OwnedMutexGuard<()>) {
        (self.rounds.read().await, self.mailbox(addr_key).lock_owned().await)
    }

    /// When a round of `addr_key` last received a listing page or a message (the schedule's sign that it is not
    /// stuck).
    pub fn progress(&self, addr_key: &[u8; 32]) -> Option<Instant> {
        lock(&self.progress).get(addr_key).copied()
    }

    fn progressed(&self, addr_key: [u8; 32]) {
        lock(&self.progress).insert(addr_key, Instant::now());
    }

    /// The lock of `addr_key`'s rounds.
    fn mailbox(&self, addr_key: [u8; 32]) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(lock(&self.mailboxes).entry(addr_key).or_default())
    }

    /// The current stop generation. Read it BEFORE checking that the caller may still fetch (not locked) and hand it
    /// to [`MailSync::sync_one_since`]: a stop between the two then still stops the round before any request.
    pub fn generation(&self) -> u64 {
        self.stop_generation.load(Ordering::SeqCst)
    }

    /// One round for one address, looking up the senders of end-to-end mail in `senders`; `None` if one of the same
    /// address is already running (or a stop is waiting for the rounds to end).
    pub async fn sync_one(&self, target: &SyncTarget, senders: &dyn SenderDirectory) -> Option<Fetched> {
        self.sync_one_since(target, senders, self.generation()).await
    }

    /// [`MailSync::sync_one`] as of `generation` ([`MailSync::generation`]): if a stop came after it, nothing is
    /// requested.
    pub async fn sync_one_since(
        &self,
        target: &SyncTarget,
        senders: &dyn SenderDirectory,
        generation: u64,
    ) -> Option<Fetched> {
        self.round_over(std::slice::from_ref(target), senders, generation).await
    }

    /// Tests: one round over several addresses in a row, in their order and without pauses (the app only ever fetches
    /// one per round, at its own moment: [`super::schedule`]).
    #[cfg(test)]
    pub async fn sync_all(&self, targets: &[SyncTarget], senders: &dyn SenderDirectory) -> Option<SyncReport> {
        Some(self.round_over(targets, senders, self.generation()).await?.report)
    }

    /// Sends `target`'s read marks still waiting for the server ([`crate::store::ReadMark`]), up to
    /// [`MAX_READ_MARKS`] per request and `max_read_mark_requests` requests, in a session of its own on the mailbox's
    /// circuit. Waits for a round of the same address to end and holds its next ones meanwhile (other addresses go on).
    /// A stop after `generation` ([`MailSync::generation`]) cuts it short (`Interrupted`). Returns how many the server
    /// now has; what it did not get stays for a later try. Only marks set at `queued_by` (local Unix seconds) or before
    /// go, so none goes right after the user read. A mark with an id the server could never take (not 32 hex digits)
    /// is dropped, so it never holds up the others.
    pub async fn push_read_marks(
        &self,
        target: &SyncTarget,
        generation: u64,
        queued_by: i64,
    ) -> Result<usize, MailError> {
        let addr_key = target.addr_key;
        let mailbox = self.mailbox(addr_key);
        let holding = async { Ok((self.rounds.read().await, mailbox.lock_owned().await)) };
        let _round = self.until_stopped(generation, holding).await?;
        let pending = move || async move {
            let limit = MAX_READ_MARKS as u32;
            let marks = self.store.with(move |store| store.pending_read_marks(&addr_key, queued_by, limit)).await;
            let (valid, invalid): (Vec<ReadMark>, Vec<ReadMark>) =
                marks.map_err(|_| MailError::Store)?.into_iter().partition(|mark| is_message_id(&mark.server_id));
            if !invalid.is_empty() {
                log::warn!("mail: dropping {} read marks with an invalid id", invalid.len());
                let dropping = move |store: &LocalStore| store.sent_read_marks(&addr_key, &invalid);
                self.store.with(dropping).await.map_err(|_| MailError::Store)?;
            }
            Ok::<_, MailError>(valid)
        };
        let mut marks = pending().await?;
        if marks.is_empty() {
            return Ok(0);
        }
        let opening = self.client.open_session(&target.addr_key, &target.keys.auth_seed);
        let mut session = self.until_stopped(generation, opening).await?;
        let mut sent = 0;
        for _ in 0..self.config.max_read_mark_requests {
            let (read, unread): (Vec<&ReadMark>, Vec<&ReadMark>) = marks.iter().partition(|mark| mark.is_read);
            let ids = |marks: Vec<&ReadMark>| marks.into_iter().map(|mark| mark.server_id.clone()).collect::<Vec<_>>();
            let (read, unread) = (ids(read), ids(unread));
            self.until_stopped(generation, self.client.set_read(&mut session, &read, &unread)).await?;
            sent += marks.len();
            self.store.with(move |store| store.sent_read_marks(&addr_key, &marks)).await.map_err(|_| MailError::Store)?;
            marks = pending().await?;
            if marks.is_empty() {
                break;
            }
        }
        Ok(sent)
    }

    /// `call`, unless a stop after `generation` comes first: then `Interrupted`, at once.
    pub async fn until_stopped<T>(
        &self,
        generation: u64,
        call: impl Future<Output = Result<T, MailError>>,
    ) -> Result<T, MailError> {
        let stopped = async {
            loop {
                let notified = self.stop_notify.notified();
                if self.generation() != generation {
                    return;
                }
                notified.await;
            }
        };
        tokio::select! {
            biased;
            () = stopped => Err(MailError::Transport(TransportError::Interrupted)),
            result = call => result,
        }
    }

    async fn round_over(
        &self,
        targets: &[SyncTarget],
        senders: &dyn SenderDirectory,
        generation: u64,
    ) -> Option<Fetched> {
        let _rounds = self.rounds.try_read().ok()?;
        let mut held = Vec::with_capacity(targets.len());
        for target in targets {
            held.push(self.mailbox(target.addr_key).try_lock_owned().ok()?);
        }
        let deadline = Instant::now() + self.config.round_timeout;
        let round = Round {
            generation,
            deadline,
            senders,
            registry_down: AtomicBool::new(false),
            verdicts: AtomicUsize::new(0),
            sent_restored: AtomicUsize::new(0),
        };
        let mut report = SyncReport::default();
        for target in targets {
            if self.halted(&round) {
                break;
            }
            self.sync_target(target, &round, &mut report).await;
        }
        let (verdicts, sent_restored) =
            (round.verdicts.load(Ordering::SeqCst), round.sent_restored.load(Ordering::SeqCst));
        Some(Fetched { report, verdicts, sent_restored })
    }

    fn halted(&self, round: &Round<'_>) -> bool {
        self.stop_generation.load(Ordering::SeqCst) != round.generation || Instant::now() >= round.deadline
    }

    /// Returns when the round must stop (stop requested or deadline passed).
    async fn interrupted(&self, round: &Round<'_>) {
        loop {
            let notified = self.stop_notify.notified();
            if self.halted(round) {
                return;
            }
            tokio::select! {
                () = notified => {}
                () = tokio::time::sleep_until(round.deadline.into()) => {}
            }
        }
    }

    /// A wait or request that a stop or the deadline cuts off immediately.
    async fn interruptible<T>(
        &self,
        round: &Round<'_>,
        call: impl Future<Output = Result<T, MailError>>,
    ) -> Result<T, Halt> {
        tokio::select! {
            result = call => result.map_err(Halt::from),
            () = self.interrupted(round) => Err(Halt::Pause),
        }
    }

    async fn sync_target(&self, target: &SyncTarget, round: &Round<'_>, report: &mut SyncReport) {
        if !self.is_due(&target.addr_key) {
            report.deferred += 1;
            return;
        }
        match self.sync_address(target, round, report).await {
            Ok(()) => {
                lock(&self.backoff).remove(&target.addr_key);
            }
            Err(Halt::Pause) => {}
            Err(Halt::Error(error)) => {
                report.failed += 1;
                self.defer(target.addr_key, error);
            }
        }
    }

    fn is_due(&self, addr_key: &[u8; 32]) -> bool {
        lock(&self.backoff).get(addr_key).is_none_or(|b| Instant::now() >= b.not_before)
    }

    /// Waits `base · 2^(failures − 1)`, capped, or longer if the server asked for it.
    fn defer(&self, addr_key: [u8; 32], error: MailError) {
        let mut backoffs = lock(&self.backoff);
        let failures = backoffs.get(&addr_key).map_or(1, |b| b.failures.saturating_add(1));
        let doubling = self.config.backoff_base.saturating_mul(1 << (failures - 1).min(20));
        let asked = match error {
            MailError::Busy { retry_after } => Duration::from_secs(retry_after),
            _ => Duration::ZERO,
        };
        let wait = doubling.min(self.config.backoff_cap).max(asked);
        let not_before = Instant::now().checked_add(wait).unwrap_or_else(|| Instant::now() + self.config.backoff_cap);
        backoffs.insert(addr_key, Backoff { failures, not_before });
    }

    async fn sync_address(&self, target: &SyncTarget, round: &Round<'_>, report: &mut SyncReport) -> Result<(), Halt> {
        self.retry_senders(target, round, report).await?;
        let opening = self.client.open_session(&target.addr_key, &target.keys.auth_seed);
        let session = self.interruptible(round, opening).await?;
        let fresh = lock(&self.caught_up).contains(&target.addr_key);
        let mut pass =
            Pass { target, session, budget: self.config.round_budget, round, report, fresh, tried: HashMap::new() };
        let stored = self.load_cursor(target.addr_key).await?;
        let reached_end = self.walk(&mut pass, stored, false).await?;
        pass.fresh = false;
        let relist = *lock(&self.relists).entry(target.addr_key).or_insert(Relist::Pending(0));
        if let Relist::Pending(from) = relist {
            self.walk(&mut pass, from, true).await?;
        }
        if reached_end {
            lock(&self.caught_up).insert(target.addr_key);
        }
        Ok(())
    }

    /// Walks the pages from `since`; `true` if it reached the end of the list. The stored cursor (and relist progress)
    /// only advance while the pass has no gaps.
    async fn walk(&self, pass: &mut Pass<'_>, mut since: u64, relisting: bool) -> Result<bool, Halt> {
        let mut clean = true;
        for _ in 0..self.config.max_pages {
            let page = self.interruptible(pass.round, self.client.list(&mut pass.session, since)).await?;
            self.progressed(pass.addr_key());
            if page.messages.is_empty() {
                self.finish_listing(pass.addr_key(), since, relisting && clean).await?;
                return Ok(true);
            }
            let (done, result) = self.sync_page(pass, &page, relisting).await;
            if clean {
                self.advance(pass.addr_key(), cursor_after(since, &page, done), relisting).await?;
            }
            clean &= done == page.messages.len();
            result?;
            since = page.next;
        }
        Ok(false)
    }

    async fn advance(&self, addr_key: [u8; 32], reached: u64, relisting: bool) -> Result<(), Halt> {
        self.save_cursor(addr_key, reached).await?;
        if relisting {
            lock(&self.relists).insert(addr_key, Relist::Pending(reached));
        }
        Ok(())
    }

    /// End of the list. A complete, gap-free relist finishes; if the server is behind the stored cursor, move back to
    /// it.
    async fn finish_listing(&self, addr_key: [u8; 32], since: u64, completed_relist: bool) -> Result<(), Halt> {
        if !completed_relist {
            return Ok(());
        }
        lock(&self.relists).insert(addr_key, Relist::Done);
        if self.load_cursor(addr_key).await? > since {
            log::warn!("mail: the mailbox server is behind the saved cursor; restarting");
            self.store.with(move |store| store.reset_sync_cursor(&addr_key)).await?;
            self.save_cursor(addr_key, since).await?;
        }
        Ok(())
    }

    /// The messages of one page, not cut short by a transient failure (unless `max_pending_in_a_row` in a row).
    /// Returns how many from the start finished and, if it had to stop, why.
    async fn sync_page(&self, pass: &mut Pass<'_>, page: &MessagePage, relisting: bool) -> (usize, Result<(), Halt>) {
        let ids: Vec<String> = page.messages.iter().map(|m| m.id.clone()).collect();
        let addr_key = pass.addr_key();
        let done = match self.store.with(move |store| done_ids(store, &addr_key, &ids, relisting)).await {
            Ok(done) => done,
            Err(error) => return (0, Err(error.into())),
        };
        let (mut prefix, mut gap, mut in_a_row) = (0, false, 0);
        for listed in &page.messages {
            let finished = if done.contains(&listed.id) { Some(true) } else { pass.tried.get(&listed.id).copied() };
            if let Some(finished) = finished {
                prefix += usize::from(!gap && finished);
                gap |= !finished;
                continue;
            }
            match self.sync_message(pass, listed).await {
                Ok(Outcome::Done) => {
                    pass.tried.insert(listed.id.clone(), true);
                    prefix += usize::from(!gap);
                    in_a_row = 0;
                }
                Ok(Outcome::Pending(error)) => {
                    pass.tried.insert(listed.id.clone(), false);
                    gap = true;
                    in_a_row += 1;
                    if in_a_row >= self.config.max_pending_in_a_row {
                        return (prefix, Err(Halt::Error(error)));
                    }
                }
                Err(halt) => return (prefix, Err(halt)),
            }
        }
        (prefix, Ok(()))
    }

    async fn sync_message(&self, pass: &mut Pass<'_>, listed: &ListedMessage) -> Result<Outcome, Halt> {
        if self.halted(pass.round) || !pass.spend(listed.envelope_length() as u64) {
            return Err(Halt::Pause);
        }
        let download = self.client.download(&mut pass.session, listed);
        match self.interruptible(pass.round, download).await {
            Ok(envelope) => {
                self.progressed(pass.addr_key());
                self.keep(pass, listed, envelope).await
            }
            Err(Halt::Error(error)) => self.failed_download(pass, listed, error).await,
            Err(Halt::Pause) => Err(Halt::Pause),
        }
    }

    async fn failed_download(
        &self,
        pass: &mut Pass<'_>,
        listed: &ListedMessage,
        error: MailError,
    ) -> Result<Outcome, Halt> {
        match error {
            MailError::NotFound => self.skip(pass, listed, SkipReason::NotFound).await,
            MailError::Transport(TransportError::TooLarge) => self.skip(pass, listed, SkipReason::TooLarge).await,
            MailError::Transport(TransportError::Timeout | TransportError::Interrupted) | MailError::Protocol => {
                self.count_attempt(pass, listed, error).await
            }
            other => Err(Halt::Error(other)),
        }
    }

    /// Whether this attempt counts: only if the previous counted one on the same message was over `attempt_spacing`
    /// ago.
    fn attempt_counts(&self, addr_key: [u8; 32], id: &str) -> bool {
        let mut attempts = lock(&self.attempts);
        let key = (addr_key, id.to_owned());
        let recent = attempts.get(&key).is_some_and(|at| at.elapsed() < self.config.attempt_spacing);
        if !recent {
            attempts.insert(key, Instant::now());
        }
        !recent
    }

    async fn count_attempt(
        &self,
        pass: &mut Pass<'_>,
        listed: &ListedMessage,
        error: MailError,
    ) -> Result<Outcome, Halt> {
        if !self.attempt_counts(pass.addr_key(), &listed.id) {
            return Ok(Outcome::Pending(error));
        }
        let (addr_key, id) = (pass.addr_key(), listed.id.clone());
        let now = self.now();
        let attempts = self.store.with(move |store| store.bump_message_attempt(&addr_key, &id, now)).await?;
        if attempts >= self.config.max_attempts {
            self.skip(pass, listed, SkipReason::Failed).await
        } else {
            Ok(Outcome::Pending(error))
        }
    }

    async fn skip(&self, pass: &mut Pass<'_>, listed: &ListedMessage, reason: SkipReason) -> Result<Outcome, Halt> {
        log::warn!("mail: skipping a message ({})", reason.as_str());
        let (addr_key, id) = (pass.addr_key(), listed.id.clone());
        let now = self.now();
        self.store.with(move |store| store.mark_skipped(&addr_key, &id, reason, now)).await?;
        pass.report.skipped += 1;
        Ok(Outcome::Done)
    }

    async fn keep(&self, pass: &mut Pass<'_>, listed: &ListedMessage, envelope: Vec<u8>) -> Result<Outcome, Halt> {
        let (addr_key, entry) = (pass.addr_key(), listed.clone());
        let (secret, auth_public) = (Zeroizing::new(*pass.target.keys.enc_secret), pass.target.keys.auth_public);
        let domain = Arc::clone(&self.mail_domain);
        let keeping = move |store: &LocalStore| {
            keep_envelope(store, (&secret, &auth_public), (addr_key, &domain), &entry, envelope)
        };
        let mut kept = self.store.with(keeping).await?;
        if let Kept::E2e { plaintext, declared } = kept {
            let answer = self.lookup(pass.round, &declared).await?;
            let arrival = arrival(pass.target, &listed.id, listed.received_at, listed.size);
            let (entry, due, domain) = (listed.clone(), self.due_after(1), Arc::clone(&self.mail_domain));
            let keeping = move |store: &LocalStore| {
                keep_e2e(store, (&arrival, &domain), &entry, plaintext, (&declared, answer), due)
            };
            kept = self.store.with(keeping).await?;
        }
        match kept {
            Kept::Undecryptable => self.skip(pass, listed, SkipReason::Undecryptable).await,
            Kept::Unparseable => self.skip(pass, listed, SkipReason::Unparseable).await,
            Kept::Forged => self.skip(pass, listed, SkipReason::ForgedSender).await,
            Kept::Stored(new) => {
                if let (true, Some(read)) = (new, listed.read) {
                    let (addr_key, id) = (pass.addr_key(), listed.id.clone());
                    self.store.with(move |store| store.take_server_read_mark(&addr_key, &id, read)).await?;
                }
                pass.report.stored += usize::from(new);
                pass.report.fresh += usize::from(new && pass.fresh);
                Ok(Outcome::Done)
            }
            Kept::SentCopy { restored } => {
                pass.round.sent_restored.fetch_add(usize::from(restored), Ordering::SeqCst);
                Ok(Outcome::Done)
            }
            Kept::Pending | Kept::E2e { .. } => Ok(Outcome::Done),
        }
    }

    /// Asks the round's directory about a declared sender; a stop or the deadline cut it short. Once the registry did
    /// not answer in this round, it is not asked again until the next one.
    async fn lookup(&self, round: &Round<'_>, declared: &Address) -> Result<SenderAnswer, Halt> {
        if round.registry_down.load(Ordering::SeqCst) {
            return Ok(Err(DirectoryError::RegistryUnavailable));
        }
        let lookup = round.senders.resolve_sender(&declared.addr_key, &declared.address);
        let answer = self.interruptible(round, async { Ok(lookup.await) }).await?;
        if answer.is_err() {
            round.registry_down.store(true, Ordering::SeqCst);
        }
        Ok(answer)
    }

    /// Seconds to wait before the next sender lookup of a mail that already had `attempts` tries.
    fn sender_wait(&self, attempts: u32) -> i64 {
        let doubling = self.config.sender_retry_base.saturating_mul(1 << attempts.saturating_sub(1).min(20));
        i64::try_from(doubling.min(self.config.sender_retry_cap).as_secs()).unwrap_or(i64::MAX)
    }

    /// Seconds to wait before looking up again a sender the registry did not have, after `attempts` lookups since the
    /// mail arrived (the first one not counted): `sender_check_base · 2^attempts`.
    fn sender_check_wait(&self, attempts: u32) -> i64 {
        let doubling = self.config.sender_check_base.saturating_mul(1 << attempts.min(20));
        i64::try_from(doubling.as_secs()).unwrap_or(i64::MAX)
    }

    /// When the next lookups are due for a mail that just had its `attempts`-th try kept aside, or its first lookup.
    fn due_after(&self, attempts: u32) -> Due {
        let now = self.now();
        Due {
            next_at: now.saturating_add(self.sender_wait(attempts)),
            check_at: now.saturating_add(self.sender_check_wait(0)),
        }
    }

    /// Tries again the end-to-end mail of this address that waits for its sender lookup and is due. The first time in
    /// this session, all of it gets its tries back. Once the registry does not answer, the rest waits for a later
    /// round.
    async fn retry_senders(&self, target: &SyncTarget, round: &Round<'_>, report: &mut SyncReport) -> Result<(), Halt> {
        let addr_key = target.addr_key;
        if lock(&self.rearmed).insert(addr_key) {
            self.store.with(move |store| store.rearm_e2e_pending(&addr_key)).await?;
        }
        let max = self.config.sender_max_attempts;
        let now = self.now();
        let due = self.store.with(move |store| store.due_e2e_pending(&addr_key, now, max)).await?;
        let fresh = lock(&self.caught_up).contains(&addr_key);
        for entry in due {
            if self.halted(round) {
                return Err(Halt::Pause);
            }
            let id = entry.server_id.clone();
            let Some(pending) = self.store.with(move |store| store.get_e2e_pending(&addr_key, &id)).await? else {
                continue;
            };
            let arrival = arrival(target, &pending.server_id, pending.received_at, pending.size_bucket);
            let Some(declared) = inbox::declared_sender(&pending.plaintext) else {
                // It decoded when it arrived; if a newer app reads it differently, it is dropped rather than retried.
                self.store.with(move |store| store.drop_e2e_pending(&addr_key, &arrival.server_id)).await?;
                continue;
            };
            let answer = self.lookup(round, &declared).await?;
            let unavailable = answer.is_err();
            let attempts = entry.attempts.saturating_add(1);
            let retry = (attempts, self.due_after(attempts));
            let retrying = move |store: &LocalStore| retry_e2e(store, &arrival, &pending, &declared, answer, retry);
            if let Some(new) = self.store.with(retrying).await? {
                report.stored += usize::from(new);
                report.fresh += usize::from(new && fresh);
            }
            if unavailable {
                break;
            }
        }
        self.recheck_senders(target, round).await
    }

    /// Looks up again the senders that the registry did not have yet, for the stored mail of this address that is due
    /// (at most `sender_checks_per_round`, so new mail is not held up). Once the registry does not answer, the rest
    /// waits for a later round, with no lookup counted.
    async fn recheck_senders(&self, target: &SyncTarget, round: &Round<'_>) -> Result<(), Halt> {
        let (addr_key, limit) = (target.addr_key, self.config.sender_checks_per_round);
        let now = self.now();
        let due = self.store.with(move |store| store.due_sender_checks(&addr_key, now, limit)).await?;
        for entry in due {
            if self.halted(round) {
                return Err(Halt::Pause);
            }
            let id = entry.message_id;
            let Some(plaintext) = self.store.with(move |store| store.sender_check_plaintext(id)).await? else {
                continue;
            };
            let Some(declared) = inbox::declared_sender(&plaintext) else {
                // It decoded when it arrived; if a newer app reads it differently, it stays unverified.
                let problem = Some(SenderProblem::Undecodable);
                self.store.with(move |store| store.settle_sender_check(id, &plaintext, problem)).await?;
                round.verdicts.fetch_add(1, Ordering::SeqCst);
                continue;
            };
            let answer = self.lookup(round, &declared).await?;
            if answer.is_err() {
                break;
            }
            let attempts = entry.attempts.saturating_add(1);
            let last = attempts >= self.config.sender_checks;
            let next = (attempts, self.now().saturating_add(self.sender_check_wait(attempts)), last);
            let address = target.address.clone();
            let rechecked = self
                .store
                .with(move |store| {
                    let me = Party { addr_key, address: &address };
                    inbox::recheck(store, &me, id, &plaintext, (&declared, answer), next)
                })
                .await?;
            if matches!(rechecked, inbox::Rechecked::Settled(_)) {
                round.verdicts.fetch_add(1, Ordering::SeqCst);
            }
        }
        Ok(())
    }

    /// Stored cursor; an unreadable one is reset to 0.
    async fn load_cursor(&self, addr_key: [u8; 32]) -> Result<u64, Halt> {
        let text = self.store.with(move |store| store.get_sync_cursor(&addr_key)).await?;
        match text.map(|t| t.parse::<u64>().ok().filter(|&n| n <= MAX_CURSOR)) {
            None => Ok(0),
            Some(Some(cursor)) => Ok(cursor),
            Some(None) => {
                log::warn!("mail: unreadable cursor; restarting");
                self.store.with(move |store| store.reset_sync_cursor(&addr_key)).await?;
                Ok(0)
            }
        }
    }

    /// Monotonic (guaranteed by the store).
    async fn save_cursor(&self, addr_key: [u8; 32], cursor: u64) -> Result<(), Halt> {
        Ok(self.store.with(move |store| store.set_sync_cursor(&addr_key, &cursor.to_string())).await?)
    }
}

/// Where a message of `target` arrived, for [`inbox`].
fn arrival(target: &SyncTarget, server_id: &str, received_at: i64, size_bucket: u32) -> Arrival {
    Arrival {
        addr_key: target.addr_key,
        address: target.address.clone(),
        server_id: server_id.to_owned(),
        received_at,
        size_bucket,
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod e2e_tests;
