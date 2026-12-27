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
//!    over gap-free stretches. It also does the one-time relink (`store::relink`): an envelope this device set
//!    aside before v12 is downloaded once more and settled ([`relink_envelope`]); when the relist ends clean, what is
//!    left to relink for the address is no longer on the server and is forgotten.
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
//! A sent copy (our own sent mail, delivered to our own address: [`super::send`]), single or a batch of many, needs no
//! lookup: it is checked against the address's own key and its mails stored in Sent, marked read, once per
//! `messageId`, unless deleted here; the envelope is recorded with the mails it holds (`store::deletions`) and gets a
//! read mark for the server like any mail read (`push_marks`). A forged one is skipped as `forged-sender`.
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
//! **The drawer** ([`super::drawer`]): mail nobody downloaded in a week, which the server took out of the list. A listing
//! that tells of tranches not seen here has them downloaded at the end of the round, and each message kept as above. The
//! tranches whose mail is all stored here are confirmed, and the server deletes them, only when the rule below lets
//! them go: otherwise they wait there until their time is over. Cut at any moment, what was not gone through whole is
//! downloaded again, and a message already here is not stored twice.
//!
//! **Mail that leaves the server** (behind its own setting, off unless set: `crate::store::held`). A message
//! stored here is read back and noted as held; the profile's other installations are told (`super::devices`). At the
//! end of a round, the messages of the list that [`Holding`] lets go (every installation holds them, or a week has
//! passed since the first download) get a delete mark, which leaves with the mailbox's next batch of marks; the
//! tranches of the drawer are confirmed the same way. Without a clear yes nothing is deleted: its time on the server
//! ends it.
//!
//! [`MailSync::stop`] is immediate and awaitable: it interrupts pauses, waits and in-flight requests, and returns once
//! the round has released the store. Dropping the [`MailSync::sync_one`] future is also safe: every store write is
//! atomic and one already running finishes on its own blocking thread.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use zeroize::{Zeroize, Zeroizing};

use super::bulletin::TagKey;
use super::channels;
use super::client::{
    ListedMessage, MAX_CURSOR, MAX_DELETES, MAX_READ_MARKS, MAX_TAKEN, MailError, MailboxClient, MessagePage, Session,
    TRANCHE_LENGTH, TRANCHES_PER_READ, is_message_id, local_now,
};
use super::directory::DirectoryError;
use super::drawer::{DrawerMail, Fed, Unpacker};
use super::e2e::{
    Address, Party, SenderProblem, SenderRecord, SentCopyError, declared_message, is_e2e_mail, is_sent_batch, is_sent_copy,
    open_sent_batch, open_sent_copy,
};
use super::inbox::{self, Arrival, SenderAnswer, SenderDirectory, Settled};
use super::parser::{self, Breaker};
use super::read_marks::mark_set_now;
use super::privacy::Privacy;
use super::sent_copies::copy_mark_delay;
use crate::envelope::open_envelope;
use crate::keys::AddressKeys;
use crate::store::{
    CopyEntry, CopyParcel, DeleteRule, E2eInsert, EnvelopeInsert, LocalStore, NewMessage, NewSentMessage, PendingE2e, ReadMark,
    SeenEnvelope, SkipReason, StoreError, TRANCHE, Unit,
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
    /// Marks requests (read and delete) per address in one go ([`MailSync::push_marks`]); what is left waits for the
    /// next.
    pub max_mark_requests: u32,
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
            max_mark_requests: 20,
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
    /// The round listed the mailbox from its cursor to the end and has every message up to there (stored or skipped
    /// for good): whatever the server held when the round started is here. What the bulletin of news counts as
    /// collected ([`super::bulletin::Watch::settled`]).
    pub settled: bool,
    /// The round left work that only another round does: it was not `settled`, or the session's relist or the
    /// confirmation of the drawer is not done.
    pub unfinished: bool,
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
    /// Addresses whose round was `settled` ([`Fetched::settled`]), and those that also left nothing to do.
    settled: AtomicUsize,
    finished: AtomicUsize,
}

/// How far a round of one address got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reached {
    /// The pass from the stored cursor reached the end of the list with no gaps.
    settled: bool,
    /// The session's relist is done, and the drawer too.
    complete: bool,
}

/// How a walk over the list ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Walked {
    /// It reached the end of the list.
    end: bool,
    /// Every message on the way finished.
    clean: bool,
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
    /// The last tranche of the mailbox's drawer, as the last listing said.
    drawer: Option<String>,
    /// What is being kept came in the drawer: it is not a message of the list.
    from_drawer: bool,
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

/// When mail may be deleted from the server now (`ProfileSync::delete_rule`); `None`: not now. What is deleted there
/// is gone for every other device, so anything but a clear yes is `None`.
pub type Holding = Arc<dyn Fn() -> inbox::BoxFuture<'static, Option<DeleteRule>> + Send + Sync>;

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
    /// Mailboxes whose signed requests the server is refusing (after the clock was corrected): since when, and how
    /// many rounds in a row ([`MailSync::refused`]).
    refusals: Mutex<HashMap<[u8; 32], (Instant, u32)>>,
    /// Addresses whose end-to-end mail waiting for a sender lookup got its tries back in this session.
    rearmed: Mutex<HashSet<[u8; 32]>>,
    /// The tag key each address's listing last carried ([`super::bulletin`]), so the store is written only when it
    /// changes.
    tag_keys: Mutex<HashMap<[u8; 32], TagKey>>,
    /// Held shared by every round and read-marks push; [`MailSync::stop`] takes it alone, so it returns once none of
    /// them uses the store.
    rounds: tokio::sync::RwLock<()>,
    /// One lock per address: never two rounds of the same address, and its read marks wait for its own round only.
    mailboxes: Mutex<HashMap<[u8; 32], Arc<tokio::sync::Mutex<()>>>>,
    /// When each address's round last received something (a listing page or a message): [`MailSync::progress`].
    progress: Mutex<HashMap<[u8; 32], Instant>>,
    /// The server answered that it does not know deletions (`NotFound`): delete marks stay on this device until
    /// [`MailSync::ask_deletes_again`]; read marks still go.
    deletes_refused: AtomicBool,
    /// Bumped by every `stop()`; a round stops once it is no longer its own.
    stop_generation: AtomicU64,
    stop_notify: Notify,
    /// Local Unix seconds for the dates and waits kept in the store: [`local_now`]. Tests give their own clock, so
    /// what is due does not depend on the system clock being stepped (a time sync) in the middle of a test.
    now: LocalClock,
    /// Our mail domain (the network's): mail that is not end-to-end and claims to come from it is forged.
    mail_domain: Arc<str>,
    /// The profile's privacy mode: how far ahead a downloaded copy's read mark is set, and a repack's moment.
    privacy: Arc<Privacy>,
    /// The conversations through private boxes ([`channels`], experimental): given the notes that come with mail
    /// while their setting is on. None: notes are dropped.
    channels: Option<Arc<channels::Channels>>,
    /// None: nothing is ever deleted from the server because it is held here, and the drawer is never confirmed.
    holding: Option<Holding>,
    /// Addresses whose damaged tranches were given another try in this session.
    drawers_retried: Mutex<HashSet<[u8; 32]>>,
}

/// Rounds in a row a mailbox's signature must be refused, and for how long, before the user is told
/// ([`MailSync::refused`]).
const REFUSALS_BEFORE_ALARM: u32 = 3;
const REFUSED_FOR_BEFORE_ALARM: Duration = Duration::from_secs(30 * 60);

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
    /// A copy or batch of our own sent mail ([`keep_sent_copy`]); `restored`: how many sent mails it put back in
    /// «Sent». Never new mail.
    SentCopy { restored: usize },
    /// Marked as an end-to-end mail, but neither that nor a MIME message the parser can read ([`inbox`]).
    Unparseable,
    /// Not end-to-end mail, yet it claims to come from our mail domain ([`claims_our_domain`]): dropped unseen.
    Forged,
    /// An end-to-end mail: its sender must be looked up before it is stored. `note`: what its sender says about the
    /// private boxes of the conversation, if the mail came inside a wrapper ([`channels`]).
    E2e { plaintext: Zeroizing<Vec<u8>>, declared: Address, note: Option<Box<channels::Note>> },
    /// An end-to-end mail kept aside until its sender can be looked up.
    Pending,
    /// Downloaded again by the one-time relink and settled ([`relink_envelope`]): never new mail, never skipped.
    Relinked,
}

/// Opens the envelope and stores it as a MIME message ([`keep_mime`]), unless it holds a copy of our own sent mail
/// ([`keep_sent_copy`]) or an end-to-end mail, readable or not ([`inbox`]). With `relink`, an envelope set aside
/// before v12, downloaded again by the one-time relink: [`relink_envelope`]. On a blocking thread.
fn keep_envelope(
    store: &LocalStore,
    (secret, auth_public): (&[u8; 32], &[u8; 32]),
    (addr_key, domain): ([u8; 32], &str),
    (listed, now, copies): (&ListedMessage, i64, CopyMoments),
    envelope: Vec<u8>,
    relink: bool,
) -> crate::store::Result<Kept> {
    let opened = open_envelope(secret, &addr_key, &envelope);
    drop(envelope);
    if relink {
        return relink_envelope(store, (addr_key, auth_public), listed, opened.ok(), (now, copies));
    }
    let Ok(raw) = opened else {
        // The server says it sealed this one itself, for this mailbox, and this mailbox's key does not open it: it
        // seals with another key. The user is told (`key_alarms`).
        if listed.via_smtp() {
            log::error!("mail: the server sealed a message with a key that is not this mailbox's");
            store.raise_key_alarm(crate::store::KeyAlarmKind::ServerSeal, &addr_key, now)?;
        }
        return Ok(Kept::Undecryptable);
    };
    if is_sent_copy(&raw) || is_sent_batch(&raw) {
        return keep_sent_copy(store, (addr_key, auth_public), listed, &raw, (now, copies), false);
    }
    // A wrapper (the sender has the private boxes on): the mail inside goes on as any other, and its note with it.
    // Read whatever our own setting says, so that mail from someone who has it on is never unreadable here.
    let unwrapped = channels::unwrap(&raw).map(|(note, mail)| (Zeroizing::new(mail.to_vec()), Box::new(note)));
    let (raw, note) = match unwrapped {
        Some((mail, note)) => (mail, Some(note)),
        None => (raw, None),
    };
    if let Some(declared) = inbox::declared_sender(&raw) {
        return Ok(Kept::E2e { plaintext: raw, declared, note });
    }
    // A wrapper only ever carries an end-to-end mail.
    if note.is_some() {
        return Ok(Kept::Unparseable);
    }
    if inbox::is_unreadable_e2e(&raw) {
        return Ok(Kept::Unparseable);
    }
    keep_mime(store, (addr_key, domain), listed, raw)
}

/// The one-time relink of an envelope this device set aside before v12 (`store::relink`), opened to
/// `raw` (`None`: it does not open). A copy or batch of our sent mail is recorded as a relink ([`keep_sent_copy`]): a
/// mail it holds that is no longer in «Sent» was deleted before the update, so it is tombstoned, never restored, and
/// the envelope deleted or repacked. An e2e mail with the sender and `messageId` of a verified mail stored here is a
/// duplicate and gets a delete mark. Anything else is left alone. Its relink row goes either way, so it is downloaded
/// again only this once. On a blocking thread.
fn relink_envelope(
    store: &LocalStore,
    (addr_key, auth_public): ([u8; 32], &[u8; 32]),
    listed: &ListedMessage,
    raw: Option<Zeroizing<Vec<u8>>>,
    (now, copies): (i64, CopyMoments),
) -> crate::store::Result<Kept> {
    if let Some(raw) = raw {
        if is_sent_copy(&raw) || is_sent_batch(&raw) {
            keep_sent_copy(store, (addr_key, auth_public), listed, &raw, (now, copies), true)?;
        } else if let Ok((sender, message_id)) = declared_message(&raw) {
            store.relink_duplicate(&addr_key, &listed.id, &sender.addr_key, &message_id)?;
        }
    }
    store.forget_relink(&addr_key, &listed.id)?;
    Ok(Kept::Relinked)
}

/// Drawn under the privacy mode for a copy envelope that may come ([`keep_sent_copy`]): how far ahead its read mark is
/// set (seconds), and the moment of a repack's copies when their mailbox has none waiting (local Unix seconds).
#[derive(Debug, Clone, Copy)]
struct CopyMoments {
    mark_delay: i64,
    due_if_first: i64,
}

/// A copy envelope of mail sent from this address: a single copy, or a batch of them. Its mails go back to
/// «Sent» on a restored device and are only seen on the one that sent them (deduplicated by Message-ID), never in the
/// inbox; a mail deleted here (tombstoned) never comes back. The envelope is recorded with the mails it holds, so a
/// later deletion finds it, and the deletion rule runs on it at once: one that holds a mail deleted meanwhile is
/// repacked or delete-marked. Only a copy or batch signed with this address's own key is taken; anything else is
/// dropped unseen, as forged if it decodes ([`Kept::Forged`]), as unparseable if it does not. A batch with an entry
/// this app cannot read keeps its good entries and is recorded opaque: never repacked nor deleted by this app. With
/// `relink`, it was seen here before v12 (`SeenEnvelope::relink`).
fn keep_sent_copy(
    store: &LocalStore,
    (addr_key, auth_public): ([u8; 32], &[u8; 32]),
    listed: &ListedMessage,
    raw: &[u8],
    (now, copies): (i64, CopyMoments),
    relink: bool,
) -> crate::store::Result<Kept> {
    let opened = if is_sent_batch(raw) {
        open_sent_batch(raw, &addr_key, auth_public).map(|batch| (batch.mails, batch.parcels, batch.opaque))
    } else {
        open_sent_copy(raw, &addr_key, auth_public).map(|mail| (vec![mail], Vec::new(), false))
    };
    let (mails, parcels, mut opaque) = match opened {
        Ok(opened) => opened,
        Err(SentCopyError::Forged) => return Ok(Kept::Forged),
        Err(SentCopyError::Invalid) => return Ok(Kept::Unparseable),
    };
    let mut entries = Vec::with_capacity(mails.len());
    for mail in mails {
        match copy_entry(&mail, addr_key) {
            Some(entry) => entries.push(entry),
            None => opaque = true,
        }
    }
    let parcels: Vec<CopyParcel> =
        parcels.into_iter().map(|p| CopyParcel { message_id: p.message_id, ticket: p.ticket }).collect();
    if opaque {
        log::warn!("mail: a sent batch holds entries this app cannot read: the rest is kept, the envelope as it is");
    }
    let envelope = SeenEnvelope { addr_key, server_id: &listed.id, entries: &entries, opaque, relink };
    // Its read mark is set at a random moment ahead (the privacy mode's window), so it is not read as it arrives.
    let mark_at = (listed.read != Some(true)).then(|| mark_set_now().saturating_add(copies.mark_delay));
    // Mails of a repack ride the mailbox's next batch: at its moment, or a moment of their own (in the privacy mode's
    // window) if none waits.
    let restored = match store.record_copy_envelope_with(&envelope, &parcels, mark_at, now, copies.due_if_first)? {
        EnvelopeInsert::Known => 0,
        EnvelopeInsert::Recorded { restored, .. } => restored.len(),
    };
    Ok(Kept::SentCopy { restored })
}

/// A sent mail of ours, taken from a copy, as «Enviados» keeps it. `None`: a date the store cannot hold, which makes
/// it a mail this app cannot read (never the case under `MAX_DATE`).
pub(crate) fn copy_entry(mail: &crate::mail::e2e::ReceivedMail, addr_key: [u8; 32]) -> Option<CopyEntry> {
    let sent_at = i64::try_from(mail.date).ok()?;
    let sent = NewSentMessage {
        message_id: mail.message_id,
        addr_key,
        from_addr: mail.sender.address.clone(),
        // The first recipient; the others go with the entry (`others`).
        to_addr: mail.recipients[0].address.clone(),
        subject: mail.subject.to_string(),
        body: Zeroizing::new(mail.body.to_string()),
        sent_at,
        in_reply_to: mail.in_reply_to,
    };
    let others = mail.recipients[1..].iter().map(|r| (r.address.clone(), r.addr_key)).collect();
    Some(CopyEntry { mail: sent, to_addr_key: mail.recipients[0].addr_key, others })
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
    // Where it came in by: mail handed to the anonymous delivery can claim any sender.
    store.set_message_origin(&addr_key, &listed.id, listed.via_smtp())?;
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
            refusals: Mutex::default(),
            tag_keys: Mutex::default(),
            rounds: tokio::sync::RwLock::new(()),
            mailboxes: Mutex::default(),
            progress: Mutex::default(),
            deletes_refused: AtomicBool::new(false),
            stop_generation: AtomicU64::new(0),
            stop_notify: Notify::new(),
            now: Arc::new(local_now),
            mail_domain: Arc::from(mail_domain),
            privacy: Arc::new(Privacy::default()),
            channels: None,
            holding: None,
            drawers_retried: Mutex::default(),
        }
    }

    /// With a way to know when mail may leave the server.
    pub fn with_holding(mut self, holding: Holding) -> Self {
        self.holding = Some(holding);
        self
    }

    /// Whether what is stored here is noted as held (the setting, read each time: it may change in a session).
    async fn holds(&self) -> bool {
        self.store.with(|s| s.holding_enabled()).await.unwrap_or(false)
    }

    async fn rule(&self) -> Option<DeleteRule> {
        match &self.holding {
            Some(holding) => holding().await,
            None => None,
        }
    }

    /// Notes as held the messages `ids` of the list that are stored here and read back as stored.
    async fn hold_listed(&self, pass: &Pass<'_>, ids: Vec<String>) -> Result<(), Halt> {
        let (addr_key, at, now) = (pass.addr_key(), i64::try_from(pass.session.now()).ok(), self.now());
        self.store.with(move |store| store.hold_messages(&addr_key, &ids, at, now)).await?;
        Ok(())
    }

    /// Asks for the messages of the list that may leave the server to be deleted there, with the next batch of marks:
    /// received mail and copies of «Enviados». Run after each download of the mailbox, and by the app when another
    /// installation said what it holds or the rule changed (the mailbox, with nothing new, is not downloaded again).
    /// Returns how many were not waiting yet.
    pub(crate) async fn release(&self, addr_key: [u8; 32]) -> Result<usize, StoreError> {
        if !self.holds().await {
            return Ok(0);
        }
        let Some(rule) = self.rule().await else { return Ok(0) };
        let at = super::read_marks::mark_set_now();
        let released = self.store.with(move |store| Ok((store.release_mail(&addr_key, &rule, at)?, store.release_copies(&addr_key, &rule, at)?)));
        let (mail, copies) = released.await?;
        // Diagnosis (window.log): what leaves the server with the mailbox's next marks.
        if mail > 0 {
            log::info!("held: {mail} message(s) due to leave the server, with the next marks");
        }
        if copies > 0 {
            log::info!("sent copies: {copies} copy envelope(s) due to leave the server, with the next marks");
        }
        Ok(mail + copies)
    }

    /// With the profile's conversations through private boxes.
    pub fn with_channels(mut self, channels: Arc<channels::Channels>) -> Self {
        self.channels = Some(channels);
        self
    }

    /// With the session's privacy mode.
    pub fn with_privacy(mut self, privacy: Arc<Privacy>) -> Self {
        self.privacy = privacy;
        self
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

    /// The bulletin of news says nothing reached `addr_key` since its last clean pass: its list is up to date, so it
    /// counts as caught up, and what a later pass stores is new mail. Without this, an address that the bulletin keeps
    /// quiet is never fetched, never caught up, and its first new mail of the session would pass for backlog.
    pub fn quiet(&self, addr_key: [u8; 32]) {
        lock(&self.caught_up).insert(addr_key);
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

    /// Sends `target`'s marks still waiting for the server: its read marks ([`crate::store::ReadMark`]), up to
    /// [`MAX_READ_MARKS`] per request, then its delete marks (`store::deletions`), up to [`MAX_DELETES`] per request,
    /// at most `max_mark_requests` requests in all, in a session of its own on the mailbox's circuit. Waits for a
    /// round of the same address to end and holds its next ones meanwhile (other addresses go on). A stop after
    /// `generation` ([`MailSync::generation`]) cuts it short (`Interrupted`). Returns how many marks the server now
    /// has; what it did not get stays for a later try. Only marks set at `queued_by` (local Unix seconds) or before
    /// go, so none goes right after the user read or deleted. A mark with an id the server could never take (not 32
    /// hex digits) is dropped, so it never holds up the others. Each delete the server confirms is forgotten here and
    /// the deleted mail's content wiped ([`LocalStore::deleted_on_server`]). A server that does not know deletions
    /// (`NotFound` on them) keeps the read marks going: the delete marks stay, and none is sent again until
    /// [`MailSync::ask_deletes_again`].
    pub async fn push_marks(&self, target: &SyncTarget, generation: u64, queued_by: i64) -> Result<usize, MailError> {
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
        let mut deletes = self.pending_deletes(addr_key, queued_by).await?;
        if marks.is_empty() && deletes.is_empty() {
            return Ok(0);
        }
        let opening = self.client.open_session(&target.addr_key, &target.keys.auth_seed);
        let mut session = self.until_stopped(generation, opening).await?;
        let (mut sent, mut requests) = (0, 0);
        while !marks.is_empty() && requests < self.config.max_mark_requests {
            let (read, unread): (Vec<&ReadMark>, Vec<&ReadMark>) = marks.iter().partition(|mark| mark.is_read);
            let ids = |marks: Vec<&ReadMark>| marks.into_iter().map(|mark| mark.server_id.clone()).collect::<Vec<_>>();
            let (read, unread) = (ids(read), ids(unread));
            self.until_stopped(generation, self.client.set_read(&mut session, &read, &unread)).await?;
            (sent, requests) = (sent + marks.len(), requests + 1);
            self.store.with(move |store| store.sent_read_marks(&addr_key, &marks)).await.map_err(|_| MailError::Store)?;
            marks = pending().await?;
        }
        if requests > 0 {
            deletes = self.pending_deletes(addr_key, queued_by).await?;
        }
        while !deletes.is_empty() && requests < self.config.max_mark_requests {
            match self.until_stopped(generation, self.client.delete(&mut session, &deletes)).await {
                Ok(()) => {}
                Err(MailError::NotFound) => {
                    if !self.deletes_refused.swap(true, Ordering::SeqCst) {
                        log::warn!("mail: the server does not take deletions yet; they stay on this device for now");
                    }
                    break;
                }
                Err(error) => return Err(error),
            }
            (sent, requests) = (sent + deletes.len(), requests + 1);
            let confirmed = move |store: &LocalStore| store.deleted_on_server(&addr_key, &deletes);
            self.store.with(confirmed).await.map_err(|_| MailError::Store)?;
            deletes = self.pending_deletes(addr_key, queued_by).await?;
        }
        Ok(sent)
    }

    /// Up to [`MAX_DELETES`] delete marks of `addr_key` set at `queued_by` or before, none while the server does not
    /// take deletions ([`MailSync::ask_deletes_again`]). One with an id the server could never take is forgotten (as
    /// if deleted: the server cannot hold it).
    async fn pending_deletes(&self, addr_key: [u8; 32], queued_by: i64) -> Result<Vec<String>, MailError> {
        if self.deletes_refused.load(Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        let limit = MAX_DELETES as u32;
        let ids = self.store.with(move |store| store.pending_delete_marks(&addr_key, queued_by, limit)).await;
        let (valid, invalid): (Vec<String>, Vec<String>) =
            ids.map_err(|_| MailError::Store)?.into_iter().partition(|id| is_message_id(id));
        if !invalid.is_empty() {
            // What came by private boxes was never in the mailbox: it is only wiped here.
            let unknown = invalid.iter().filter(|id| !crate::store::never_in_mailbox(id)).count();
            if unknown > 0 {
                log::warn!("mail: dropping {unknown} delete marks with an invalid id");
            }
            let dropping = move |store: &LocalStore| store.deleted_on_server(&addr_key, &invalid);
            self.store.with(dropping).await.map_err(|_| MailError::Store)?;
        }
        Ok(valid)
    }

    /// Whether the server answered that it does not take deletions: until [`MailSync::ask_deletes_again`], delete
    /// marks never make a batch of marks due (`LocalStore::has_marks` with read marks only).
    pub fn deletes_refused(&self) -> bool {
        self.deletes_refused.load(Ordering::SeqCst)
    }

    /// The server did not take deletions: they are tried again from now on (an unlock, a new opening).
    pub fn ask_deletes_again(&self) {
        self.deletes_refused.store(false, Ordering::SeqCst);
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
            settled: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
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
        let settled = round.settled.load(Ordering::SeqCst) == targets.len();
        let unfinished = round.finished.load(Ordering::SeqCst) != targets.len();
        Some(Fetched { report, verdicts, sent_restored, settled, unfinished })
    }

    /// Downloads the server's bulletin of news ([`MailboxClient::bulletin_span`]).
    pub async fn bulletin(&self, span: super::bulletin::Span) -> Result<Option<super::bulletin::Bulletin>, MailError> {
        self.client.bulletin_span(span).await
    }

    /// The sender lookups of `target`'s end-to-end mail that are due ([`MailSync::retry_senders`]), without asking
    /// the mailbox server anything: for an address that waits for the bulletin of news, whose rounds only come when
    /// it has mail. `None` if a round of the address is running (it does them itself).
    pub async fn settle_senders(
        &self,
        target: &SyncTarget,
        senders: &dyn SenderDirectory,
        generation: u64,
    ) -> Option<Fetched> {
        let _rounds = self.rounds.try_read().ok()?;
        let _held = self.mailbox(target.addr_key).try_lock_owned().ok()?;
        let round = Round {
            generation,
            deadline: Instant::now() + self.config.round_timeout,
            senders,
            registry_down: AtomicBool::new(false),
            verdicts: AtomicUsize::new(0),
            sent_restored: AtomicUsize::new(0),
            settled: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
        };
        let mut report = SyncReport::default();
        if !self.halted(&round) {
            // A failure here (the store, a stop) is the next try's to find.
            let _ = self.retry_senders(target, &round, &mut report).await;
        }
        let (verdicts, sent_restored) =
            (round.verdicts.load(Ordering::SeqCst), round.sent_restored.load(Ordering::SeqCst));
        Some(Fetched { report, verdicts, sent_restored, settled: false, unfinished: false })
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
            Ok(reached) => {
                lock(&self.backoff).remove(&target.addr_key);
                lock(&self.refusals).remove(&target.addr_key);
                round.settled.fetch_add(usize::from(reached.settled), Ordering::SeqCst);
                round.finished.fetch_add(usize::from(reached.settled && reached.complete), Ordering::SeqCst);
            }
            Err(Halt::Pause) => {}
            Err(Halt::Error(error)) => {
                report.failed += 1;
                self.defer(target.addr_key, error);
                if error == MailError::Unauthorized {
                    self.refused(target.addr_key).await;
                } else {
                    lock(&self.refusals).remove(&target.addr_key);
                }
            }
        }
    }

    /// The server refused this mailbox's signature, with the clock already corrected. Once is nothing:
    /// an address created a moment ago is not in the server's index yet, and a server rebuilding its index knows
    /// nobody for a while. [`REFUSALS_BEFORE_ALARM`] rounds in a row over [`REFUSED_FOR_BEFORE_ALARM`] or longer mean
    /// the server holds another key for this address, or none: whoever holds that key reads its mail. The user is
    /// told (`key_alarms`).
    async fn refused(&self, addr_key: [u8; 32]) {
        let alarm = {
            let mut refusals = lock(&self.refusals);
            let (since, count) = refusals.entry(addr_key).or_insert((Instant::now(), 0));
            *count += 1;
            *count >= REFUSALS_BEFORE_ALARM && since.elapsed() >= REFUSED_FOR_BEFORE_ALARM
        };
        if alarm {
            log::error!("mail: the server keeps refusing the signature of one of our mailboxes");
            let now = self.now();
            let raise = move |store: &LocalStore| store.raise_key_alarm(crate::store::KeyAlarmKind::ServerAuth, &addr_key, now);
            let _ = self.store.with(raise).await;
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

    async fn sync_address(
        &self,
        target: &SyncTarget,
        round: &Round<'_>,
        report: &mut SyncReport,
    ) -> Result<Reached, Halt> {
        let (stored_before, fresh_before) = (report.stored, report.fresh);
        self.retry_senders(target, round, report).await?;
        let opening = self.client.open_session(&target.addr_key, &target.keys.auth_seed);
        let session = self.interruptible(round, opening).await?;
        let fresh = lock(&self.caught_up).contains(&target.addr_key);
        let mut pass =
            Pass { target, session, budget: self.config.round_budget, round, report, fresh, tried: HashMap::new(), drawer: None, from_drawer: false };
        let stored = self.load_cursor(target.addr_key).await?;
        let walked = self.walk(&mut pass, stored, false).await?;
        pass.fresh = false;
        let relist = *lock(&self.relists).entry(target.addr_key).or_insert(Relist::Pending(0));
        if let Relist::Pending(from) = relist {
            self.walk(&mut pass, from, true).await?;
        }
        if walked.end {
            lock(&self.caught_up).insert(target.addr_key);
        }
        let relisted = lock(&self.relists).get(&target.addr_key) == Some(&Relist::Done);
        let emptied = self.empty_drawer(&mut pass).await?;
        let (stored, fresh) = (pass.report.stored - stored_before, pass.report.fresh - fresh_before);
        if stored > 0 {
            // Diagnosis (how long a mail takes, in window.log). Nothing of which mailbox.
            log::info!("sync: a mailbox collected {stored} new message(s), {fresh} of them new mail");
        }
        self.release(target.addr_key).await?;
        Ok(Reached { settled: walked.end && walked.clean, complete: relisted && emptied })
    }

    /// Goes through the tranches of the drawer not seen here yet and confirms the ones stored whole ([`super::drawer`]).
    /// `false`: something is left for another round.
    async fn empty_drawer(&self, pass: &mut Pass<'_>) -> Result<bool, Halt> {
        let addr_key = pass.addr_key();
        if lock(&self.drawers_retried).insert(addr_key) {
            self.store.with(move |store| store.retry_drawer_tranches(&addr_key)).await?;
        }
        let mut seen = self.store.with(move |store| store.drawer_tranches(&addr_key)).await?;
        let Some(newest) = pass.drawer.take() else {
            if !seen.is_empty() {
                self.forget_tranches(addr_key, seen.into_keys().collect()).await?;
            }
            return Ok(true);
        };
        if !seen.contains_key(&newest) {
            if !self.download_drawer(pass, &seen).await? {
                return Ok(false);
            }
            seen = self.store.with(move |store| store.drawer_tranches(&addr_key)).await?;
        }
        let whole: HashSet<String> = seen.into_iter().filter_map(|(id, whole)| whole.then_some(id)).collect();
        if whole.is_empty() || !self.holds().await {
            return Ok(true);
        }
        let Some(rule) = self.rule().await else { return Ok(true) };
        let due = self.store.with(move |store| store.held_due(TRANCHE, Some(&addr_key), &rule, u32::MAX)).await?;
        let due: Vec<Unit> = due.into_iter().map(|(unit, _)| unit).filter(|unit| whole.contains(&unit.name())).collect();
        for units in due.chunks(MAX_TAKEN) {
            let ids: Vec<String> = units.iter().map(Unit::name).collect();
            self.interruptible(pass.round, self.client.drawer_taken(&mut pass.session, &ids)).await?;
            self.forget_tranches(addr_key, ids).await?;
            let gone = units.to_vec();
            self.store.with(move |store| store.held_gone(&gone)).await?;
        }
        Ok(true)
    }

    async fn forget_tranches(&self, addr_key: [u8; 32], ids: Vec<String>) -> Result<(), Halt> {
        Ok(self.store.with(move |store| store.forget_drawer_tranches(&addr_key, &ids)).await?)
    }

    /// Downloads the tranches not `seen` and keeps their messages. What each answer brought is settled before the next
    /// one is asked for. `false`: a tranche went meanwhile, and the drawer is to be looked at again.
    async fn download_drawer(&self, pass: &mut Pass<'_>, seen: &HashMap<String, bool>) -> Result<bool, Halt> {
        let addr_key = pass.addr_key();
        let there = match self.interruptible(pass.round, self.client.drawer_list(&mut pass.session)).await {
            Err(Halt::Error(MailError::NotFound)) => return Ok(true),
            listed => listed?,
        };
        let listed: HashSet<&String> = there.iter().collect();
        let gone: Vec<String> = seen.keys().filter(|id| !listed.contains(id)).cloned().collect();
        drop(listed);
        self.forget_tranches(addr_key, gone).await?;
        // Each one to download, and whether the one before it was gone through whole another time.
        let mut left = VecDeque::new();
        let mut after_whole = false;
        for id in there {
            let before = seen.get(&id);
            if before.is_none() {
                left.push_back((id, after_whole));
            }
            after_whole = before == Some(&true);
        }
        let mut unpacker = Unpacker::default();
        let mut damaged = HashSet::new();
        while let Some((next, _)) = left.front().cloned() {
            if self.halted(pass.round) || !pass.spend((TRANCHES_PER_READ * TRANCHE_LENGTH) as u64) {
                return Err(Halt::Pause);
            }
            let pieces = match self.interruptible(pass.round, self.client.drawer_read(&mut pass.session, &next)).await {
                Err(Halt::Error(MailError::NotFound)) => return Ok(false),
                pieces => pieces?,
            };
            self.progressed(addr_key);
            for (id, sealed) in pieces {
                // One already gone through, between others that are not.
                if left.front().is_none_or(|(expected, _)| *expected != id) {
                    continue;
                }
                let after_whole = left.pop_front().is_some_and(|(_, after_whole)| after_whole);
                let (secret, addr_key) = (Zeroizing::new(*pass.target.keys.kem_seed), pass.addr_key());
                let opened = tokio::task::spawn_blocking(move || open_envelope(&secret, &addr_key, &sealed).ok());
                let plain = opened.await.map_err(|_| Halt::Error(MailError::Store))?;
                if plain.is_none() {
                    log::warn!("mail: a piece of the drawer does not open; it stays on the server");
                }
                let fed = unpacker.feed(&id, after_whole, plain.as_ref().map(|plain| plain.as_slice()));
                self.keep_fed(pass, fed, &mut damaged).await?;
            }
        }
        self.keep_fed(pass, unpacker.finish(), &mut damaged).await?;
        Ok(true)
    }

    /// Keeps the messages a tranche completed, and then that the tranches with nothing left to come are done. The order
    /// matters: a tranche is only ever noted as whole after its mail is stored.
    async fn keep_fed(&self, pass: &mut Pass<'_>, fed: Fed, damaged: &mut HashSet<String>) -> Result<(), Halt> {
        damaged.extend(fed.lost);
        for mail in fed.mails {
            if self.halted(pass.round) {
                return Err(Halt::Pause);
            }
            let tranches = mail.tranches.clone();
            if !self.keep_from_drawer(pass, mail).await? {
                damaged.extend(tranches);
            }
        }
        if fed.closed.is_empty() {
            return Ok(());
        }
        let addr_key = pass.addr_key();
        let done: Vec<(String, bool)> = fed.closed.into_iter().map(|id| (id.clone(), !damaged.contains(&id))).collect();
        // Held from now on: every message of a whole tranche was read back when it was kept.
        let held = self.holds().await;
        let (at, now) = (i64::try_from(pass.session.now()).ok(), self.now());
        let keeping = move |store: &LocalStore| {
            store.keep_drawer_tranches(&addr_key, &done)?;
            for (id, _) in done.iter().filter(|(_, whole)| held && *whole) {
                if let Some(unit) = Unit::named(TRANCHE, addr_key, id) {
                    store.hold(&unit, None, at, now)?;
                }
            }
            Ok(())
        };
        Ok(self.store.with(keeping).await?)
    }

    /// Keeps a message of the drawer like one of the list. `false`: this app could not read it, so the server's copy is
    /// the only one. One found missing from the list before (it was on its way to the drawer) is kept now.
    async fn keep_from_drawer(&self, pass: &mut Pass<'_>, mail: DrawerMail) -> Result<bool, Halt> {
        let (addr_key, id) = (pass.addr_key(), mail.listed.id.clone());
        // With mail leaving the server once held, the tranche is only whole if each message reads back as stored.
        let held = self.holds().await;
        // A copy of «Enviados» reads back once it is recorded with all its mails.
        let read_back = move |store: &LocalStore, id: &String| {
            Ok(!held || store.verify_message(&addr_key, id)? || store.copy_envelope_kept(&addr_key, id)?)
        };
        let known = self.store.with(move |store| {
            let known = store.known_server_ids(&addr_key, std::slice::from_ref(&id))?.contains(&id);
            Ok(known.then_some(read_back(store, &id)?))
        });
        if let Some(whole) = known.await? {
            return Ok(whole);
        }
        let skipped = pass.report.skipped;
        pass.from_drawer = true;
        let kept = self.keep(pass, &mail.listed, mail.envelope, false).await;
        pass.from_drawer = false;
        kept?;
        if pass.report.skipped == skipped {
            let id = mail.listed.id;
            let stored = self.store.with(move |store| read_back(store, &id)).await?;
            if !stored {
                log::warn!("mail: a message of the drawer does not read back as stored; its tranche stays on the server");
            }
            return Ok(stored);
        }
        let id = mail.listed.id;
        let reason = self.store.with(move |store| store.skip_reason(&addr_key, &id)).await?;
        // A forged one is dropped on purpose: there is nothing to keep it for.
        Ok(reason == Some(SkipReason::ForgedSender))
    }

    /// Keeps the tag key a listing of `addr_key` carried, if it is not the one already kept. One that is not a key
    /// is ignored.
    async fn keep_tag_key(&self, addr_key: [u8; 32], carried: &TagKey) -> Result<(), Halt> {
        if lock(&self.tag_keys).get(&addr_key) == Some(carried) {
            return Ok(());
        }
        let Some((id, key)) = carried.decode() else { return Ok(()) };
        self.store.with(move |store| store.set_bulletin_key(&addr_key, &id, &key)).await?;
        lock(&self.tag_keys).insert(addr_key, carried.clone());
        Ok(())
    }

    /// Walks the pages from `since`; says whether it reached the end of the list and whether it left no gaps. The
    /// stored cursor (and relist progress) only advance while the pass has no gaps.
    async fn walk(&self, pass: &mut Pass<'_>, mut since: u64, relisting: bool) -> Result<Walked, Halt> {
        let mut clean = true;
        for _ in 0..self.config.max_pages {
            let page = self.interruptible(pass.round, self.client.list(&mut pass.session, since)).await?;
            self.progressed(pass.addr_key());
            if let Some(carried) = &page.bulletin {
                self.keep_tag_key(pass.addr_key(), carried).await?;
            }
            pass.drawer.clone_from(&page.drawer);
            if page.messages.is_empty() {
                self.finish_listing(pass.addr_key(), since, relisting && clean).await?;
                return Ok(Walked { end: true, clean });
            }
            let (done, result) = self.sync_page(pass, &page, relisting).await;
            if clean {
                self.advance(pass.addr_key(), cursor_after(since, &page, done), relisting).await?;
            }
            clean &= done == page.messages.len();
            result?;
            since = page.next;
        }
        Ok(Walked { end: false, clean })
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
        // Every listed envelope to relink was settled: the rest are no longer on the server.
        let gone = self.store.with(move |store| store.end_relink(&addr_key)).await?;
        if gone > 0 {
            log::debug!("relink: {gone} envelopes no longer on the server");
        }
        if self.load_cursor(addr_key).await? > since {
            // Normal since deletions: the newest mail deleted on the server leaves the list ending below the cursor.
            // The cursor moves back; the next delivery still gets a higher `seq` (never reused), so nothing is missed.
            log::debug!("mail: the mailbox server is behind the saved cursor; restarting");
            self.store.with(move |store| store.reset_sync_cursor(&addr_key)).await?;
            self.save_cursor(addr_key, since).await?;
        }
        Ok(())
    }

    /// The messages of one page, not cut short by a transient failure (unless `max_pending_in_a_row` in a row).
    /// Returns how many from the start finished and, if it had to stop, why. When relisting, an envelope still to
    /// relink is downloaded again ([`relink_envelope`]).
    async fn sync_page(&self, pass: &mut Pass<'_>, page: &MessagePage, relisting: bool) -> (usize, Result<(), Halt>) {
        let ids: Vec<String> = page.messages.iter().map(|m| m.id.clone()).collect();
        let addr_key = pass.addr_key();
        let finding = move |store: &LocalStore| {
            let mut done = done_ids(store, &addr_key, &ids, relisting)?;
            let relink = if relisting { store.relink_ids(&addr_key, &ids)? } else { HashSet::new() };
            done.retain(|id| !relink.contains(id));
            Ok::<_, StoreError>((done, relink))
        };
        let (done, relink) = match self.store.with(finding).await {
            Ok(found) => found,
            Err(error) => return (0, Err(error.into())),
        };
        // What is on the list and stored here from before (the setting was off, or the app was cut between storing
        // and noting) is noted as held now.
        if self.holds().await {
            let stored: Vec<String> = page.messages.iter().map(|m| m.id.clone()).filter(|id| done.contains(id)).collect();
            if let Err(halt) = self.hold_listed(pass, stored).await {
                return (0, Err(halt));
            }
        }
        let (mut prefix, mut gap, mut in_a_row) = (0, false, 0);
        for listed in &page.messages {
            let finished = if done.contains(&listed.id) { Some(true) } else { pass.tried.get(&listed.id).copied() };
            if let Some(finished) = finished {
                prefix += usize::from(!gap && finished);
                gap |= !finished;
                continue;
            }
            match self.sync_message(pass, listed, relink.contains(&listed.id)).await {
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

    /// Downloads a listed message and keeps it; `relink`: an envelope set aside before v12, downloaded again by the
    /// one-time relink.
    async fn sync_message(&self, pass: &mut Pass<'_>, listed: &ListedMessage, relink: bool) -> Result<Outcome, Halt> {
        if self.halted(pass.round) || !pass.spend(listed.envelope_length() as u64) {
            return Err(Halt::Pause);
        }
        let download = self.client.download(&mut pass.session, listed);
        match self.interruptible(pass.round, download).await {
            Ok(envelope) => {
                self.progressed(pass.addr_key());
                self.keep(pass, listed, envelope, relink).await
            }
            Err(Halt::Error(error)) => self.failed_download(pass, listed, error, relink).await,
            Err(Halt::Pause) => Err(Halt::Pause),
        }
    }

    /// A download that failed. For an envelope to relink, one that can never come (gone, too large, or out of
    /// attempts) only ends its relink: it was set aside already, and stays so.
    async fn failed_download(
        &self,
        pass: &mut Pass<'_>,
        listed: &ListedMessage,
        error: MailError,
        relink: bool,
    ) -> Result<Outcome, Halt> {
        let reason = match error {
            MailError::NotFound => SkipReason::NotFound,
            MailError::Transport(TransportError::TooLarge) => SkipReason::TooLarge,
            MailError::Transport(TransportError::Timeout | TransportError::Interrupted) | MailError::Protocol => {
                match self.count_attempt(pass, listed, error).await? {
                    Some(waiting) => return Ok(waiting),
                    None => SkipReason::Failed,
                }
            }
            other => return Err(Halt::Error(other)),
        };
        if relink {
            let (addr_key, id) = (pass.addr_key(), listed.id.clone());
            self.store.with(move |store| store.forget_relink(&addr_key, &id)).await?;
            return Ok(Outcome::Done);
        }
        self.skip(pass, listed, reason).await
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

    /// Counts a transient failure: `None` once the message is out of attempts (`failed`), otherwise it waits.
    async fn count_attempt(
        &self,
        pass: &mut Pass<'_>,
        listed: &ListedMessage,
        error: MailError,
    ) -> Result<Option<Outcome>, Halt> {
        if !self.attempt_counts(pass.addr_key(), &listed.id) {
            return Ok(Some(Outcome::Pending(error)));
        }
        let (addr_key, id) = (pass.addr_key(), listed.id.clone());
        let now = self.now();
        let attempts = self.store.with(move |store| store.bump_message_attempt(&addr_key, &id, now)).await?;
        Ok((attempts < self.config.max_attempts).then_some(Outcome::Pending(error)))
    }

    async fn skip(&self, pass: &mut Pass<'_>, listed: &ListedMessage, reason: SkipReason) -> Result<Outcome, Halt> {
        log::warn!("mail: skipping a message ({})", reason.as_str());
        let (addr_key, id) = (pass.addr_key(), listed.id.clone());
        let now = self.now();
        self.store.with(move |store| store.mark_skipped(&addr_key, &id, reason, now)).await?;
        pass.report.skipped += 1;
        Ok(Outcome::Done)
    }

    async fn keep(
        &self,
        pass: &mut Pass<'_>,
        listed: &ListedMessage,
        envelope: Vec<u8>,
        relink: bool,
    ) -> Result<Outcome, Halt> {
        let (addr_key, entry) = (pass.addr_key(), listed.clone());
        let (secret, auth_public) = (Zeroizing::new(*pass.target.keys.kem_seed), pass.target.keys.auth_public);
        let (domain, now) = (Arc::clone(&self.mail_domain), self.now());
        let timings = self.privacy.timings();
        let copies = CopyMoments {
            mark_delay: copy_mark_delay(timings.copy_mark_delay_max),
            due_if_first: timings.sent_copies.due_at(now),
        };
        let keeping = move |store: &LocalStore| {
            keep_envelope(store, (&secret, &auth_public), (addr_key, &domain), (&entry, now, copies), envelope, relink)
        };
        let mut kept = self.store.with(keeping).await?;
        if let Kept::E2e { plaintext, declared, note } = kept {
            let answer = self.lookup(pass.round, &declared).await?;
            // The note of a wrapper is taken only from the sender the registry vouches for, and only with the
            // private boxes on. A failure here never holds the mail back: every later mail brings the note again.
            if let (Some(note), Some(channels), Ok(SenderRecord::Key(key))) = (&note, &self.channels, &answer)
                && channels.enabled()
                && note.verified(key, &declared.addr_key, &pass.addr_key())
                && channels.apply_note(pass.addr_key(), declared.addr_key, note).await.is_err()
            {
                log::warn!("mail: a conversation's note could not be kept");
            }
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
                // Already read or deleted on another installation of the profile: stored, but not new mail.
                if new && pass.fresh {
                    let (addr_key, id) = (pass.addr_key(), listed.id.clone());
                    let unread = self.store.with(move |store| store.message_unread(&addr_key, &id)).await?;
                    pass.report.fresh += usize::from(unread);
                }
                if !pass.from_drawer && self.holds().await {
                    self.hold_listed(pass, vec![listed.id.clone()]).await?;
                }
                Ok(Outcome::Done)
            }
            Kept::SentCopy { restored } => {
                pass.round.sent_restored.fetch_add(restored, Ordering::SeqCst);
                // Held like received mail: it leaves the server once every installation has it, or after the week.
                if !pass.from_drawer && self.holds().await {
                    let (addr_key, id) = (pass.addr_key(), listed.id.clone());
                    let (at, now) = (i64::try_from(pass.session.now()).ok(), self.now());
                    let held = self.store.with(move |store| store.hold_copy_envelope(&addr_key, &id, at, now)).await?;
                    // Diagnosis (window.log): a copy of «Enviados» downloaded, and whether it may leave the server.
                    log::info!(
                        "sent copies: a copy envelope downloaded ({restored} restored); {}",
                        if held { "held here" } else { "not held (not all of it kept here): it stays on the server" }
                    );
                }
                Ok(Outcome::Done)
            }
            Kept::Pending | Kept::Relinked | Kept::E2e { .. } => Ok(Outcome::Done),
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
            let arrival_id = pending.server_id.clone();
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
            let server_id = arrival_id.clone();
            if let Some(new) = self.store.with(retrying).await? {
                report.stored += usize::from(new);
                if new && fresh {
                    let unread = self.store.with(move |store| store.message_unread(&addr_key, &server_id)).await?;
                    report.fresh += usize::from(unread);
                }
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
#[cfg(test)]
mod drawer_tests;
