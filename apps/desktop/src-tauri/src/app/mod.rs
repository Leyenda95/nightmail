//! Application layer: what sits behind the Tauri commands, independent of Tauri so it can be tested end to end on
//! the devnet (`e2e.rs`).
//!
//! - Seed: create, unlock, restore and reveal (Argon2id on a blocking thread).
//! - Session (after unlock): encrypted store, the MailSync loop and the orchestrator, which is started the first time
//!   it is needed (mail works without Midnight) and resumed in the background on unlock (`resume`).
//! - Every command using the session enters through a guard ([`Session::enter`]). Locking is instant and never refused
//!   ([`App::lock`]): no operation gets in any more and nothing reaches the UI, background work stops, and what the
//!   user started (a payment, a send) finishes behind the lock screen before the session closes. A closed session is
//!   never reused.
//! - Restore only saves the seed and opens the session; `recover` rebuilds from the chain. Until it finishes, plan and
//!   address commands answer `recoveryPending`, so slots already used on chain are not spent again.
//! - Events reach the UI through a single sink ([`AppEvent`]).

mod backup;
pub mod config;
mod confirm;
mod passkeys;
#[cfg(test)]
mod e2e;
mod kem;
#[cfg(test)]
mod e2e_kem;
#[cfg(test)]
mod e2e_send;
pub mod packs;
pub mod send;
mod stamps;
pub mod views;

use std::sync::{Arc, OnceLock};

use tokio::sync::{Mutex, Notify, mpsc, watch};
use tokio::task::JoinHandle;

use crate::fsutil;
use crate::keys::{self, KeyManager};
use crate::mail::client::{ClientConfig, MailError, MailboxClient, local_now};
use crate::mail::directory::DirectoryError;
use crate::mail::inbox::{BoxFuture, SenderAnswer, SenderDirectory};
use crate::mail::parser::{Breaker, parse_once};
use crate::mail::privacy::{Privacy, PrivacyMode};
use crate::mail::read_marks::{ReadMarksTimer, mark_now};
use crate::mail::schedule;
use crate::mail::send::{BatchDelivery, Outbox, OutboxError};
use crate::mail::sent_copies::{self, CopyClock};
use crate::mail::sync::{MailSync, SyncReport, SyncTarget};
use crate::orchestrator::http::{HttpIssuer, HttpRelayer};
use crate::orchestrator::ports::SystemEnv;
use crate::orchestrator::sidecar::SidecarChain;
use crate::orchestrator::{
    AddressView, BACKGROUND_OP, BonoInfo, BusyKind, Deps, NameCheck, OrchError, OrchEvent, Orchestrator, OrchestratorConfig, PendingSlot,
    Progress, ProgressEvent, ResumeReport, RetryHint, RetryPolicy, ServerParts, SlotId, logged, sync_target,
};
use crate::recovery::RecoveryReport;
use crate::store::{BonoStatus, LocalStore, SlotStatus, StoreScope};
use crate::supervisor::SidecarSupervisor;
use crate::transport::{Isolation, Transport};
pub use config::AppConfig;
use config::TestToken;
use crate::protocol::WalletBalance;
pub use send::{SentDetail, SentQuery, SentView};
pub use views::*;

pub type RealOrchestrator = Orchestrator<SidecarChain, HttpIssuer, HttpRelayer>;

pub type EventSink = Arc<dyn Fn(AppEvent) + Send + Sync>;
pub type Result<T> = std::result::Result<T, AppError>;

/// How the wallet is closed when the session closes for good ([`App::shutdown`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalletClose {
    /// The orchestrator waits (capped, `SHUTDOWN_WAIT`) for the bono operation running and closes the wallet.
    Orderly,
    /// The user chose to close during a wallet operation: nothing waits for it, and the sidecar closes the wallet
    /// (saving its state) when its input ends.
    BySidecar,
}

/// Maximum wait for the orchestrator's orderly shutdown when the session closes. With a payment in flight this is
/// never reached: exit is postponed ([`App::busy_kind`]) unless the user chose to close anyway (then the wait is
/// skipped, [`WalletClose::BySidecar`]), and after a lock the session only closes once the payment has finished.
const SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
/// How often a locked session looks whether what was still running has finished ([`Session::wind_down`]).
const WIND_DOWN_POLL: std::time::Duration = std::time::Duration::from_millis(20);
/// The operations that may leave something to go out when they end: a mail being sent, sent again, or going behind
/// the lock screen ([`App::unsent_pending`]).
const SENDING_OPS: [&str; 3] = ["send_mail", "retry_sent", "deliver"];
/// How long «Enviar ahora y cerrar» waits for a mail pressed a moment before to be stored ([`Session::send_all_now`]).
const SEND_NOW_STORE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
const SEND_NOW_POLL: std::time::Duration = std::time::Duration::from_millis(50);
/// The longest a locked session keeps its keys for the work it was letting finish: then it closes as at
/// exit, and what was left goes to the next opening (it is resumed there, as after closing the app).
const LOCK_CLOSE_CAP: std::time::Duration = std::time::Duration::from_secs(2 * 60);
/// The same with a wallet operation (a payment) in flight: longer, since cutting it leaves it for the next opening,
/// but never open-ended. Then the sidecar closes the wallet, saving its state ([`WalletClose::BySidecar`]).
const LOCK_WALLET_CAP: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// The longest a lock (or a profile switch) gives the round that tells the other installations what is still to be
/// told ([`tell_at_lock`]); it runs behind the lock screen, never in the user's way.
const TELL_AT_LOCK_CAP: std::time::Duration = std::time::Duration::from_secs(20);
/// How long an unlock waits for the profile's channel before letting the user in ([`App::unlock`]): enough for a word
/// that another installation signed this one out to be heard first, short enough not to be a wait.
const UNLOCK_CHECK: std::time::Duration = std::time::Duration::from_millis(3500);
/// The longest deleting the profile waits for the farewell to the other installations ([`App::farewell`]): a short
/// try, so that a deletion without network is not held up.
const FAREWELL_CAP: std::time::Duration = std::time::Duration::from_secs(8);
/// How often [`App::shutdown_released`] looks whether the database was released.
const RELEASE_POLL: std::time::Duration = std::time::Duration::from_millis(10);
/// Maximum wait for sync to release the store when the session closes. It only runs out if the round is inside a
/// blocking thread (parsing or storing a message), which cannot be interrupted: closing goes on, the round task is
/// aborted, and that thread finishes its message alone (an atomic store write; the store stays open while in use)
/// and drops its copy of the key and plaintext when done.
#[cfg(not(test))]
const SYNC_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// Short in tests so the deadline test does not wait 10 real seconds.
#[cfg(test)]
const SYNC_STOP_WAIT: std::time::Duration = std::time::Duration::from_millis(300);
/// Deadline for asking the mail server's time when a profile is restored ([`App::restore_time`]). Through Tor, with
/// room for Tor to finish connecting and for a first contact with the onion service (up to ~20 s seen).
const RESTORE_TIME_WAIT: std::time::Duration = crate::deadlines::RESTORE_TIME_WAIT;
/// After a restore, how long the lists may say «Restaurando…» while not every mailbox has been fetched once
/// ([`Session::restored`]): past it they show what there is, even if a mailbox keeps failing (seconds).
const RESTORING_WINDOW: i64 = 15 * 60;
/// `meta` mark: the seed was restored and `recover` has not yet completed successfully.
const RECOVERY_PENDING: &str = "app.recovery-pending";
/// `meta` key: when the last `recover` finished here (local Unix seconds, decimal text): [`searches_after_restore`].
const RECOVERED_AT: &str = "app.recovered-at";

/// How a session opens ([`App::open`]): unlocking resumes unfinished work (or a pending restore); a restore marks the
/// restore as pending first. All three start the background wallet sync ([`wallet_at_open`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Opening {
    Unlock,
    Create,
    Restore,
}
/// Caps on input coming from the UI.
const MAX_NAME_BYTES: usize = 256;
const MAX_AMOUNT_CHARS: usize = 40;
/// TestToken units each press of the faucet mints: the most the relayer accepts in one mint (`MAX_MINT_AMOUNT` in
/// `apps/server/src/chain/relayable.ts`), several paid plans at the test networks' price.
const FAUCET_AMOUNT: &str = "1000";
/// Messages per `set_flags_many` call: what fits in one list page (`MAX_PAGE`), the most the UI can have selected.
pub const MAX_BULK_IDS: usize = MAX_PAGE as usize;
/// Deadline for each NightMail server check ([`App::server_health`]).
const SERVER_PING_WAIT: std::time::Duration = crate::deadlines::SERVER_PING_WAIT;
/// Paths requested to see whether each part of the server answers (a data-free `GET` to an existing route).
const MAIL_API_PING: &str = "/v1/time";
const RELAYER_PING: &str = "/v1/relay";
const ISSUER_PING: &str = "/v1/bono/status";
/// While our server is not serving, how often (in retry "seconds") to check whether it answers again; matches the
/// sidebar's service status check (`health.ts`, every 30 s).
const SERVER_POLL_S: u32 = 30;
/// At an opening or an unlock the mailboxes are fetched first and the sent copies go
/// after ([`sent_copies_loop`]); they wait at most this long for that (a mailbox stuck on its fetch does not hold them
/// for its whole deadline). Well past the opening's first fetches, each drawn within three minutes
/// ([`schedule::OPENING_WINDOW`]); with the bulletin of news a mailbox without news does not hold them at all.
#[cfg(not(test))]
const COPIES_WAIT_FOR_MAIL_MAX: std::time::Duration = std::time::Duration::from_secs(5 * 60);
#[cfg(test)]
const COPIES_WAIT_FOR_MAIL_MAX: std::time::Duration = std::time::Duration::from_secs(5);

pub struct App {
    config: Arc<AppConfig>,
    sidecar: Arc<SidecarSupervisor>,
    transport: Arc<Transport>,
    sink: EventSink,
    session: Mutex<Option<Arc<Session>>>,
    /// Whether a session has been opened since the app started (taskbar badge: padlock or nothing, `crate::badge`).
    /// Written while holding the `session` lock.
    ever_opened: std::sync::atomic::AtomicBool,
    /// Queues password changes (each reads and replaces the seed file).
    password_change: Mutex<()>,
    /// The profile being created or restored, until it is saved or discarded. Only in memory, wiped when dropped,
    /// discarded, saved, or on [`App::shutdown`] (on exit the process ends without running `Drop`).
    seed_draft: std::sync::Mutex<Option<Drafted>>,
    /// The passkey being asked to the phone, if one is ([`passkeys`]).
    passkeys: crate::passkey::Requests,
    /// Last draft `id` handed out.
    draft_ids: std::sync::atomic::AtomicU32,
    /// Whether the database of the last session opened has its files open ([`LocalStore::files_open`]), to know when they
    /// are closed ([`App::shutdown_released`]).
    last_store: std::sync::Mutex<std::sync::Weak<()>>,
    /// The session locked a moment ago that is still winding down ([`App::lock`]), until it has closed.
    closing: std::sync::Mutex<Option<Closing>>,
    /// The app is exiting or this profile is being closed for good ([`App::close_for_good`]): no session opens or
    /// comes back any more.
    ending: std::sync::atomic::AtomicBool,
    /// Another installation of the profile signed this one out ([`App::signed_out`]).
    signed_out: Arc<std::sync::atomic::AtomicBool>,
}

/// The words of a profile not saved yet, with their `id`.
struct Drafted {
    id: u32,
    origin: Origin,
    draft: keys::Draft,
}

/// Where the words of a draft come from, which decides how they are saved.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// New, shown to the user ([`App::draft_seed`]): saved with [`App::create_seed`].
    Words,
    /// Of a passkey just created, not shown: saved with [`App::create_seed`] too.
    NewPasskey,
    /// They already had a profile: saved with [`App::restore_draft`].
    Existing,
}

/// A locked session still winding down. Only a weak reference: once closed, nothing here keeps its keys in memory.
struct Closing {
    session: std::sync::Weak<Session>,
    done: watch::Receiver<bool>,
}

/// Session usage: locked (`closing`: no operation gets in and the orchestrator is not started; an unlock may still
/// clear it, [`Session::revive`]), closing for good (`closed`: it never comes back), and the operations in flight, by
/// name. [`Session::wind_down`] and [`Session::try_revive`] decide under this lock, so only one of them wins.
#[derive(Debug, Default)]
struct Usage {
    closing: bool,
    closed: bool,
    active: Vec<&'static str>,
}

/// An operation in flight on the session (counted until dropped).
pub struct OpGuard<'a> {
    usage: &'a std::sync::Mutex<Usage>,
    name: &'static str,
}

impl Drop for OpGuard<'_> {
    fn drop(&mut self) {
        let mut usage = lock_usage(self.usage);
        if let Some(i) = usage.active.iter().position(|name| *name == self.name) {
            usage.active.swap_remove(i);
        }
    }
}

/// An operation in flight counted from the moment it is made until dropped, like [`OpGuard`], for a task that outlives
/// its maker.
struct OwnedOp(Arc<Session>, &'static str);

impl OwnedOp {
    fn new(session: &Arc<Session>, name: &'static str) -> Self {
        lock_usage(&session.usage).active.push(name);
        Self(Arc::clone(session), name)
    }
}

impl Drop for OwnedOp {
    fn drop(&mut self) {
        drop(OpGuard { usage: &self.0.usage, name: self.1 });
    }
}

/// A lock's read marks and sent copies still going up, or the look for what the other installations are still to be
/// told ([`Session::behind_lock`]), counted from the moment it is made
/// until dropped (also when its task is aborted). Not an operation: it never makes the session busy (deleting the
/// profile) nor keeps a profile switch or an exit waiting; only a lock that is left alone waits for it before closing.
struct LockMarks(Arc<Session>);

impl LockMarks {
    fn new(session: &Arc<Session>) -> Self {
        session.marks_at_lock.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(Arc::clone(session))
    }
}

impl Drop for LockMarks {
    fn drop(&mut self) {
        self.0.marks_at_lock.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// What a session task does when the user locks ([`Session::start_closing`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnLock {
    /// Aborted at once (repeatable work and reads: it starts again at the next unlock).
    Abort,
    /// Left running until the session closes: the event forwarder (its events go nowhere while `stop` is set, and it
    /// carries the orchestrator's channel, which an unlock that revives the session needs again), the mail loop (told
    /// to stop: the round ends at its next safe point) and the `resume` loop (it ends at its next check of `stop`; a
    /// bono check it is running holds the payment lock, so the session waits for that part).
    Keep,
}

fn lock_usage(usage: &std::sync::Mutex<Usage>) -> std::sync::MutexGuard<'_, Usage> {
    usage.lock().unwrap_or_else(|e| e.into_inner())
}

/// What exists while the app is unlocked.
pub struct Session {
    keys: Arc<KeyManager>,
    store: Arc<LocalStore>,
    sync: Arc<MailSync>,
    /// Sending mail and the sent messages' delivery states ([`send`]).
    outbox: Outbox,
    /// The conversations through private boxes ([`crate::mail::channels`], experimental).
    channels: Arc<crate::mail::channels::Channels>,
    /// The profile's sealed list of conversations ([`crate::mail::conversations`], experimental).
    conversations: Arc<crate::mail::conversations::ConversationList>,
    /// The profile's own channel between its installations ([`crate::mail::devices`], experimental).
    devices: Arc<crate::mail::devices::ProfileSync>,
    /// The copies of the history and the pairing of two devices ([`packs`]).
    copies: packs::Copies,
    /// The cover traffic of the private boxes.
    cover: Arc<crate::mail::cover::Cover>,
    /// The send stamps kept ready for deliveries (`crate::stamp`), made by [`stamps::stamps_loop`] against what
    /// [`stamps::registry_loop`] reads.
    stamps: Arc<crate::stamp::StampReserve>,
    /// The profile's privacy mode, read at every draw of the sent copies and the read marks ([`crate::mail::privacy`]).
    privacy: Arc<Privacy>,
    /// The opening (the count of comebacks, [`Session::opened`]) whose mailboxes have all been fetched once: its sent
    /// copies may go ([`sent_copies_loop`]).
    mail_first: watch::Sender<Option<u64>>,
    /// The same for the private boxes: the opening whose boxes were read once after the places conversations are
    /// learned from had been read (the sealed list, [`Session::list_tried`], and the profile's channel). Only kept
    /// while restoring ([`Session::restored`]).
    boxes_first: watch::Sender<Option<u64>>,
    /// The sealed list of conversations has been asked for once in this session (or is not wanted).
    list_tried: std::sync::atomic::AtomicBool,
    /// Wakes the boxes loop while restoring: conversations may have been learned ([`boxes_loop`]).
    boxes_wake: Notify,
    /// No sent copy goes before this (local Unix seconds): the gap after the last one, kept across the session's loop
    /// and the lock's work.
    copies_not_before: std::sync::atomic::AtomicI64,
    config: Arc<AppConfig>,
    sidecar: Arc<SidecarSupervisor>,
    transport: Arc<Transport>,
    events: mpsc::UnboundedSender<OrchEvent>,
    /// The orchestrator once started; `starting` serialises startup.
    orch: OnceLock<Arc<RealOrchestrator>>,
    starting: Mutex<()>,
    usage: std::sync::Mutex<Usage>,
    /// Set on lock (and on any close): background loops end, and nothing more reaches the UI (`sink`).
    stop: watch::Sender<bool>,
    /// Wakes the mail loop: the addresses changed, or the user asked to refresh (`refresh`, set first).
    wake: Notify,
    /// Wakes the loop that hands in the keys of our addresses ([`kem`]): the addresses changed.
    kem_wake: Notify,
    refresh: std::sync::atomic::AtomicBool,
    /// Tests: mail loops alive ([`MailLoopCount`]).
    #[cfg(test)]
    mail_loops: std::sync::atomic::AtomicUsize,
    /// Tests: readings of the private boxes done by [`boxes_loop`].
    #[cfg(test)]
    box_polls: std::sync::atomic::AtomicUsize,
    tasks: std::sync::Mutex<Vec<(JoinHandle<()>, OnLock)>>,
    /// The UI's events. Silent once `stop` is set: a locked app shows nothing (results are saved and seen on unlock).
    sink: EventSink,
    /// Exit or a profile switch while locked: close now instead of waiting for what is running, closing the wallet
    /// this way ([`Session::wind_down`]).
    hurry: watch::Sender<Option<WalletClose>>,
    /// The session has closed after a lock ([`Session::wind_down`]).
    done: watch::Sender<bool>,
    /// How many times the session came back after a lock ([`Session::revive`]): a mail loop from before ends.
    opened: std::sync::atomic::AtomicU64,
    /// The `resume` loop (automatic retry) and its wake-up signal.
    resuming: std::sync::Mutex<ResumeLoop>,
    resume_wake: Notify,
    /// Tells the `resume` loop that an operation found our server not serving (see `ResumeLoop::server`).
    server_wake: Notify,
    /// A restore has just finished ([`searches_after_restore`]).
    recovered: Notify,
    /// The confirm loop is alive ([`confirm`]).
    confirming: std::sync::atomic::AtomicBool,
    /// Lock read-mark and sent-copy tasks alive ([`LockMarks`]): a lock left alone waits for them before closing.
    marks_at_lock: std::sync::atomic::AtomicUsize,
    /// The server answered that it does not know read marks: none more is sent until an unlock ([`Session::revive`])
    /// or a new session. For every mailbox at once, rightly: they all use the same server, and only one without the
    /// route answers `404` (a mailbox it does not know yet, such as one just created, gets `401`), so the others
    /// would only get the same answer.
    marks_refused: std::sync::atomic::AtomicBool,
    /// A «Subir todo ahora» is running in this session ([`backup`]).
    uploading: std::sync::atomic::AtomicBool,
    /// When the user last locked (local Unix seconds): the lock's work, «Subir todo ahora» included, starts nothing
    /// after the mode's limit from it.
    locked_at: std::sync::atomic::AtomicI64,
}

/// `resume` loop state: whether it is alive, whether someone asked for another turn right now (`resume_now`), and
/// whether an operation left work unfinished while it ran (`resume_later`: the loop will not end without another
/// turn, but does not run it early either).
#[derive(Default)]
struct ResumeLoop {
    running: bool,
    requested: bool,
    later: bool,
    /// Server parts a user operation found not serving while the loop was alive: the loop switches to waiting for
    /// them to answer even if it was on a long step of the backoff ladder.
    server: ServerParts,
}

/// Delays between automatic `resume` retries while something remains that can resolve itself (the last one
/// repeats). Deliberately slow. It does not space out node rejections: when the node rejects a proof, `drive` makes
/// the next one in the same turn after a block, up to `MAX_PROOFS` (10), then pauses. The relayer is what spaces
/// them: after 3 rejections per hour it answers 429 and the turn waits as asked (`not_before_s`). Not used while our
/// server is not serving either: then there are no turns until it answers (`SERVER_POLL_S`), and one turn right
/// after. It covers the rest of what fixes itself (Midnight down, the wallet, a receipt still queued) and a server
/// that answers but does not serve ("busy"). A failed user operation neither advances nor resets the ladder;
/// "Retry now" does.
const RESUME_RETRY_DELAYS_S: [u64; 4] = [120, 300, 900, 1800];

/// One retry "second". 2 ms in tests, so they exercise the loop's ladder without waiting minutes.
#[cfg(not(test))]
const RESUME_SECOND: std::time::Duration = std::time::Duration::from_secs(1);
#[cfg(test)]
const RESUME_SECOND: std::time::Duration = std::time::Duration::from_millis(2);

fn resume_retry_delay_s(attempt: usize) -> u64 {
    let last = RESUME_RETRY_DELAYS_S.len() - 1;
    RESUME_RETRY_DELAYS_S[attempt.min(last)]
}

/// Wait (in seconds) before the next turn: the ladder step, never earlier than what the relayer or a bono asks for,
/// and never later than the deadline to close an expired purchase in the journal. If that deadline already passed
/// (`0`: the turn could not close it), it had its chance and the ladder applies.
fn resume_wait_s(attempt: usize, hint: RetryHint) -> u64 {
    let wait = resume_retry_delay_s(attempt).max(hint.not_before_s);
    hint.due_in_s.filter(|due| *due > 0).map_or(wait, |due| wait.min(due))
}

/// What a `resume` turn leaves behind: whether to come back, when, and whether the UI was left with a failure notice.
#[derive(Debug, Default, Clone, Copy)]
struct Turn {
    retry: bool,
    hint: RetryHint,
    notice: bool,
}

/// What the loop does after a turn.
enum Next {
    Now,
    Wait,
    Done,
}

/// Runs a blocking function (Argon2id, files) off the async thread.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|_| AppError::Core(CoreError::Internal))?
}

/// Writes the seed with `write` (create or restore) once the profile's network is pinned
/// ([`crate::accounts::pin_network`]): a profile never gets its seed without its network written down. Pinning fails:
/// nothing is written (`insecureFiles` or `storage`). Writing the seed fails: a network pinned here is taken back, so
/// the profile is left as it was.
fn with_pinned_network(
    dir: &std::path::Path,
    network: crate::protocol::Network,
    write: impl FnOnce(&std::path::Path) -> std::result::Result<KeyManager, keys::KeyError>,
) -> Result<KeyManager> {
    let pinned = crate::accounts::pin_network(dir, network).map_err(|e| {
        log::error!("[app] the profile's network could not be written: {}", e.kind());
        CoreError::from(if fsutil::is_insecure(&e) { keys::KeyError::Permissions } else { keys::KeyError::Io })
    })?;
    let saved = write(dir);
    if saved.is_err() && pinned {
        crate::accounts::unpin_network(dir);
    }
    Ok(saved?)
}

/// Moves the phrase without copying it: the `Zeroizing` buffer moves into [`SeedPhrase`] (wiped on drop).
fn take_phrase(phrase: &mut zeroize::Zeroizing<String>) -> SeedPhrase {
    SeedPhrase { phrase: std::mem::take(&mut **phrase) }
}

#[cfg(test)]
impl App {
    /// Both steps of creating at once (draft, then save), for tests: the words that were saved.
    pub async fn create_seed_now(&self, password: Secret) -> Result<SeedPhrase> {
        let draft = self.draft_seed().await?;
        self.create_seed(draft.id, password).await?;
        Ok(SeedPhrase { phrase: draft.phrase.clone() })
    }
}

impl App {
    pub fn new(config: AppConfig, sidecar: Arc<SidecarSupervisor>, transport: Arc<Transport>, sink: EventSink) -> Self {
        Self {
            config: Arc::new(config),
            sidecar,
            transport,
            sink,
            session: Mutex::new(None),
            ever_opened: Default::default(),
            password_change: Mutex::new(()),
            seed_draft: std::sync::Mutex::new(None),
            passkeys: Default::default(),
            draft_ids: Default::default(),
            last_store: Default::default(),
            closing: Default::default(),
            ending: Default::default(),
            signed_out: Arc::default(),
        }
    }

    /// Whether another installation of the profile signed this one out
    /// ([`crate::mail::devices::ProfileSync::signed_out`]): the UI is told (`AppEvent::SignedOut`) and the profile is
    /// removed from this computer (`commands::leave_signed_out`).
    pub fn signed_out(&self) -> bool {
        self.signed_out.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Tests: as if another installation had signed this one out.
    #[cfg(test)]
    pub fn mark_signed_out(&self) {
        self.signed_out.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub async fn status(&self) -> AppStatus {
        let has_seed = self.has_seed_file();
        let network_chosen = has_seed || crate::accounts::network_chosen(self.config.seed_dir());
        AppStatus { has_seed, network_chosen, unlocked: self.session.lock().await.is_some() }
    }

    /// The user's choice (the button of 5.4) to connect this profile without Tor until Tor is ready: only this
    /// profile, in memory only, and through Tor again by itself once Tor is ready
    /// ([`Transport::connect_without_tor_this_time`]). `false` while Tor is ready (nothing changes). Called only by the
    /// `connect_without_tor` command.
    pub fn connect_without_tor_this_time(&self) -> bool {
        self.transport.connect_without_tor_this_time()
    }

    /// Whether this profile goes without Tor now, by the user's choice.
    pub fn without_tor(&self) -> bool {
        self.transport.without_tor()
    }

    /// Do the Mailbox API, relayer and Issuer answer? A data-free `GET` to an existing route on each: it need not
    /// succeed, it only has to answer without a 5xx (relayer and Issuer answer 405 to a `GET`).
    pub async fn server_health(&self) -> ServerHealth {
        let (t, c) = (&self.transport, &self.config);
        let (mailbox, relayer, issuer) = tokio::join!(
            t.answers(&c.mail_api, MAIL_API_PING, SERVER_PING_WAIT),
            t.answers(&c.relayer, RELAYER_PING, SERVER_PING_WAIT),
            t.answers(&c.issuer, ISSUER_PING, SERVER_PING_WAIT),
        );
        ServerHealth { mailbox, relayer, issuer }
    }

    /// The profile is about to be deleted from this computer: its other installations are told it is gone for good
    /// ([`crate::mail::devices::ProfileSync::farewell`]), so they stop waiting for it to delete mail from the server.
    /// Through the open session, or the one still closing after a lock. A short try ([`FAREWELL_CAP`]): never an error,
    /// a deletion goes on whatever happens here.
    pub async fn farewell(&self) {
        let open = self.session.lock().await.clone();
        let Some(session) = open.or_else(|| self.closing_session()) else { return };
        if !session.devices.enabled() {
            return;
        }
        match tokio::time::timeout(FAREWELL_CAP, session.devices.farewell()).await {
            Ok(true) => log::info!("devices: the other installations were told this one is deleted"),
            Ok(false) => log::info!("devices: no farewell written (no other installation known, or the server did not take it)"),
            Err(_) => log::info!("devices: the farewell did not go in time; the others take this one for silent"),
        }
    }

    /// Open session, or `NotUnlocked`.
    pub async fn session(&self) -> Result<Arc<Session>> {
        self.session.lock().await.clone().ok_or(AppError::Core(CoreError::NotUnlocked))
    }

    /// First step of creating a profile: 24 new words to show before the password exists. They stay only in this
    /// process's memory ([`keys::Draft`], wiped on drop) and nothing is written until [`App::create_seed`]. Asked again
    /// before that (or before [`App::discard_seed_draft`]) it answers the same words and `id`, so a screen that asks
    /// twice can never show words other than the ones that will be saved. A draft of any other origin is replaced: its
    /// words are never shown as new ones.
    pub async fn draft_seed(&self) -> Result<SeedDraft> {
        let _slot = self.new_seed_slot(|| self.seed_exists()).await?;
        let mut held = self.draft();
        if held.as_ref().is_some_and(|d| d.origin != Origin::Words) {
            *held = None;
        }
        let Drafted { id, draft, .. } = held.get_or_insert_with(|| self.drafted(Origin::Words, keys::Draft::new()));
        let mut phrase = draft.phrase();
        // Moved without copying: the `Zeroizing` buffer goes into `SeedDraft` (wiped on drop).
        Ok(SeedDraft { id: *id, phrase: std::mem::take(&mut *phrase) })
    }

    /// Second step: saves the words of draft `draft` sealed with the password and opens the session. Another `id`
    /// (discarded, replaced, already saved or to be restored) is `NotFound`. If saving fails (empty password, disk) the
    /// draft stays, so the same words can be saved on the next try. Once saved the draft is dropped: the words live on
    /// only in `seed.v1`, encrypted. The session may fail to open afterwards: the seed is saved and the app stays locked.
    pub async fn create_seed(&self, draft: u32, password: Secret) -> Result<()> {
        let mut slot = self.new_seed_slot(|| self.draft_to_save(draft, false).err()).await?;
        let chosen = self.draft_to_save(draft, false)?;
        let (dir, network) = (self.config.seed_dir().to_path_buf(), self.config.network);
        let keys = blocking(move || with_pinned_network(&dir, network, |dir| keys::create(dir, &chosen, &password.0)))
            .await?;
        self.forget_draft();
        match self.open(keys, Opening::Create).await {
            Ok(session) => self.put(&mut slot, session),
            Err(e) => log::warn!("[app] seed created, but the session did not open: {e:?}"),
        }
        Ok(())
    }

    /// Drops draft `draft` (back from its screen). Another `id` leaves the current one as is.
    pub fn discard_seed_draft(&self, draft: u32) {
        let mut held = self.draft();
        if held.as_ref().is_some_and(|d| d.id == draft) {
            *held = None;
        }
    }

    /// Whether the core may copy `text` as the recovery phrase (`copy_secret`): only a valid 24-word
    /// phrase, and only the one being shown while creating a profile (the draft) or with the session open (the phrase
    /// shown from Settings). Anything else is not copied: a script in the window cannot use the core to put arbitrary
    /// text in the clipboard. Non-blocking: a session lock held right now counts as no session.
    pub fn may_copy_phrase(&self, text: &str) -> bool {
        if keys::validate_phrase(text).is_err() {
            return false;
        }
        if self.draft().as_ref().is_some_and(|d| d.origin == Origin::Words && d.draft.is_phrase(text)) {
            return true;
        }
        self.session.try_lock().is_ok_and(|session| session.is_some())
    }

    fn draft(&self) -> std::sync::MutexGuard<'_, Option<Drafted>> {
        self.seed_draft.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `draft` with an `id` of its own.
    fn drafted(&self, origin: Origin, draft: keys::Draft) -> Drafted {
        let id = self.draft_ids.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1);
        Drafted { id, origin, draft }
    }

    /// A copy of draft `id` to save it, if it is the current one and is saved this way (`restores`: [`App::restore_draft`]).
    fn draft_to_save(&self, id: u32, restores: bool) -> std::result::Result<keys::Draft, CoreError> {
        let held = self.draft();
        let wanted = held.as_ref().filter(|d| d.id == id && (d.origin == Origin::Existing) == restores);
        wanted.map(|d| d.draft.duplicate()).ok_or(CoreError::NotFound)
    }

    fn forget_draft(&self) {
        *self.draft() = None;
    }

    fn has_seed_file(&self) -> bool {
        self.config.seed_dir().join(keys::SEED_FILE_NAME).exists()
    }

    fn seed_exists(&self) -> Option<CoreError> {
        self.has_seed_file().then_some(CoreError::SeedExists)
    }

    /// Opens the seed with the password and resumes unfinished work (or the restore) in the background.
    ///
    /// Right after a lock, while the session is still finishing what the user started (a purchase, a send), it does not
    /// wait: the password is checked exactly as always and, if right, that same session comes back
    /// ([`Session::revive`]) with what it is still doing, which the UI then shows as in progress. If the session had
    /// already begun closing for good, the unlock waits for that and opens a new one.
    pub async fn unlock(&self, password: Secret) -> Result<()> {
        let mut slot = self.empty_slot().await?;
        let dir = self.config.seed_dir().to_path_buf();
        let keys = blocking(move || Ok(keys::unlock(&dir, &password.0)?)).await?;
        if self.is_ending() {
            return Err(AppError::Core(CoreError::NotUnlocked));
        }
        if let Some(session) = self.closing_session()
            && session.try_revive()
        {
            // The keys just read are the same as the session's: they are dropped (wiped) here.
            drop(keys);
            session.revive();
            log::info!("[app] unlocked while still closing: the same session goes on");
            self.forget_draft();
            self.put(&mut slot, session);
            // Only once it is back in the slot: `busy_kind` sees a payment in flight all along.
            *self.closing_slot() = None;
            if self.signed_out() {
                return Err(AppError::Core(CoreError::SignedOut));
            }
            return Ok(());
        }
        if self.closing_session().is_some() {
            drop(slot);
            slot = self.unlocked_slot().await?;
        }
        let session = self.open(keys, Opening::Unlock).await?;
        // Signed out from another installation while this one was locked: told before the mailbox shows, if the
        // channel answers in time (otherwise it is applied once read, as in an open session).
        let signed_out = session.devices.settle_at_unlock(UNLOCK_CHECK).await;
        self.forget_draft();
        self.put(&mut slot, session);
        if signed_out {
            return Err(AppError::Core(CoreError::SignedOut));
        }
        Ok(())
    }

    /// Saves the seed from a phrase and opens the session with the restore pending: the UI then calls
    /// [`App::recover`] (and if the app closes first, the next unlock resumes it).
    ///
    /// While the network has no contract there is no chain to restore from: "no connection with the server", as the
    /// other actions that need the contract, before anything is written. Otherwise the "restore pending" mark would
    /// stay in the database of `networks/<network>/none`, which the profile leaves once the contract is published.
    pub async fn restore_seed(&self, phrase: Secret, password: Secret) -> Result<()> {
        let slot = self.new_seed_slot(|| self.seed_exists()).await?;
        self.restore_in(slot, move |dir| keys::restore(dir, &phrase.0, &password.0)).await
    }

    /// [`App::restore_seed`] from draft `draft` instead of typed words. Another `id` (discarded, replaced, already saved
    /// or of new words) is `NotFound`. If nothing was saved the draft stays, for the next try.
    pub async fn restore_draft(&self, draft: u32, password: Secret) -> Result<()> {
        let refused = || self.seed_exists().or_else(|| self.draft_to_save(draft, true).err());
        let slot = self.new_seed_slot(refused).await?;
        let chosen = self.draft_to_save(draft, true)?;
        self.restore_in(slot, move |dir| keys::create(dir, &chosen, &password.0)).await
    }

    /// Saves the seed with `write` and opens it in `slot` with the restore pending ([`App::restore_seed`]).
    async fn restore_in(
        &self,
        mut slot: tokio::sync::MutexGuard<'_, Option<Arc<Session>>>,
        write: impl FnOnce(&std::path::Path) -> std::result::Result<KeyManager, keys::KeyError> + Send + 'static,
    ) -> Result<()> {
        if self.config.contract.is_none() {
            return Err(AppError::Orch(OrchError::ServerUnreachable));
        }
        let (dir, network) = (self.config.seed_dir().to_path_buf(), self.config.network);
        let keys = blocking(move || with_pinned_network(&dir, network, write)).await?;
        self.forget_draft();
        let session = self.open(keys, Opening::Restore).await?;
        self.put(&mut slot, session);
        Ok(())
    }

    /// Rebuilds bonos, slots and addresses from the chain. Repeatable.
    pub async fn recover(&self, op: u64) -> Result<RecoveryReport> {
        self.session().await?.recover(op).await
    }

    /// Shows the phrase again (asks for the password again).
    pub async fn reveal_seed(&self, password: Secret) -> Result<SeedPhrase> {
        let dir = self.config.seed_dir().to_path_buf();
        let mut phrase = blocking(move || Ok(keys::reveal_phrase(&dir, &password.0)?)).await?;
        Ok(take_phrase(&mut phrase))
    }

    /// Changes the password while the session is open. The current one is checked by opening the seed file (not
    /// against memory); only that file is rewritten ([`keys::change_password`]): the database and the wallet use keys
    /// derived from the phrase, so the session stays open as is. While it runs it counts as an operation in flight
    /// ([`Session::enter`]): a lock lets it finish before the session closes (so create, restore and unlock, which
    /// wait for the session to have closed, cannot interleave). Concurrent changes are queued (`password_change`).
    /// The session lock is not held during Argon2id: [`App::busy_kind`] reads it with `try_lock` and would report
    /// "no payment" while one is running.
    pub async fn change_password(&self, current: Secret, new: Secret) -> Result<()> {
        let session = self.session().await?;
        let _op = session.enter("change_password")?;
        let _one_at_a_time = self.password_change.lock().await;
        let dir = self.config.seed_dir().to_path_buf();
        blocking(move || Ok(keys::change_password(&dir, &current.0, &new.0)?)).await
    }

    /// Locks at once, never refused: the app is locked when this returns. The session stops taking operations and
    /// stops telling the UI anything, its background work stops, and what the user started (a payment, a send, a new
    /// address, a password change) finishes behind the lock screen, its outcome saved as always. Then the session
    /// closes as it always did (sync and orchestrator stopped, wallet closed, keys dropped): [`Session::wind_down`].
    /// Unlocking meanwhile brings the same session back ([`App::unlock`]); anything else that opens a session waits
    /// for the close ([`App::wait_closed`]).
    pub async fn lock(&self) -> Result<()> {
        let mut slot = self.session.lock().await;
        if let Some(session) = slot.as_ref().map(Arc::clone) {
            self.lock_now(&mut slot, session, true);
        }
        Ok(())
    }

    /// [`App::lock`] to delete the profile (`commands::delete_with`). Refused (`sessionBusy`) while something the user
    /// started is running, and then the session stays open as it was: looked at in the same step that stops new
    /// operations, so none gets in between, and the UI is never left in the mailbox with the app locked behind it. A
    /// farewell already said is taken back ([`crate::mail::devices::ProfileSync::stay`]). Nothing is started behind the
    /// lock screen ([`Session::behind_lock`]): the profile closes and its files go right after, and with them the mail
    /// still waiting for its turn, which is not an operation.
    pub async fn lock_to_delete(&self) -> Result<()> {
        let mut slot = self.session.lock().await;
        let Some(session) = slot.as_ref().map(Arc::clone) else {
            // Locked meanwhile by something else (the computer slept): what goes on behind that lock counts, as always.
            return if self.session_busy() { Err(AppError::Core(CoreError::SessionBusy)) } else { Ok(()) };
        };
        if !session.close_if_idle() {
            session.devices.stay();
            return Err(AppError::Core(CoreError::SessionBusy));
        }
        self.lock_now(&mut slot, session, false);
        Ok(())
    }

    /// Locks `session`, taken out of its `slot`; `behind`: with what goes on behind the lock screen.
    fn lock_now(&self, slot: &mut Option<Arc<Session>>, session: Arc<Session>, behind: bool) {
        // Recorded as closing before it leaves the slot: `busy_kind` (the exit check) never misses a payment.
        *self.closing_slot() = Some(Closing { session: Arc::downgrade(&session), done: session.done.subscribe() });
        *slot = None;
        let started = std::time::Instant::now();
        let running = session.start_closing();
        if running.is_empty() {
            log::info!("[app] locked, nothing was running");
        } else {
            let (count, names) = (running.len(), running.join(", "));
            log::info!("[app] locked, {count} still running ({names}): the session closes when they end");
        }
        if behind {
            session.behind_lock();
        }
        let opened = session.opened.load(std::sync::atomic::Ordering::SeqCst);
        tokio::spawn(session.wind_down(started, opened));
    }

    fn closing_slot(&self) -> std::sync::MutexGuard<'_, Option<Closing>> {
        self.closing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The locked session still winding down, if any (and while something else still holds it).
    fn closing_session(&self) -> Option<Arc<Session>> {
        self.closing_slot().as_ref().filter(|c| !*c.done.borrow()).and_then(|c| c.session.upgrade())
    }

    /// Is a session locked a moment ago still finishing what it was doing? Opening another profile then leaves this one
    /// finishing in the background (`commands::Parked`) instead of closing it. A session that only has read marks left
    /// to send ([`LockMarks`]) is not: it closes at once like at exit, its marks stay for the next opening and its keys
    /// leave memory.
    pub fn previous_closing(&self) -> bool {
        self.closing_session().is_some_and(|s| s.user_work_running())
    }

    /// Is the app exiting, or this profile closing for good? Then nothing opens any more.
    pub fn is_ending(&self) -> bool {
        self.ending.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Waits until a session locked a moment ago has closed (nothing to wait for if none is closing).
    pub async fn wait_closed(&self) {
        let pending = {
            let mut closing = self.closing_slot();
            if closing.as_ref().is_some_and(|c| *c.done.borrow()) {
                *closing = None;
            }
            closing.as_ref().map(|c| c.done.clone())
        };
        // A wind-down that ends without saying so (its task dropped) drops the sender: that ends the wait too.
        if let Some(mut done) = pending {
            let _ = done.wait_for(|done| *done).await;
        }
    }

    /// An operation or payment in flight, in the open session or in one still closing after a lock? Then deleting the
    /// open profile answers `sessionBusy` ([`App::lock_to_delete`] looks once more as it locks). Non-blocking: during an
    /// unlock in progress, only the closing one counts.
    pub fn session_busy(&self) -> bool {
        let open = self.session.try_lock().is_ok_and(|slot| slot.as_ref().is_some_and(|s| s.user_work_running()));
        open || self.closing_session().is_some_and(|s| s.user_work_running())
    }

    /// What keeps the wallet busy (a payment or a sync), if anything: in the open session, or in one still closing
    /// after a lock (a payment finishing behind the lock screen). If so the app does not exit without asking.
    /// Non-blocking: if the session lock is held (unlock in progress) there cannot be a payment, except in a session
    /// still closing.
    pub fn busy_kind(&self) -> Option<BusyKind> {
        let open = self.session.try_lock().ok().and_then(|slot| slot.as_ref().and_then(|s| s.busy_kind()));
        open.or_else(|| self.closing_session().and_then(|s| s.busy_kind()))
    }

    /// What has not gone out yet, in the open session or in one locked a moment ago and still finishing: mail
    /// waiting for its turn or put off a little after a failed try, a mail being sent right now, copies of «Enviados»
    /// and what the other installations are still to be told. Closing the window asks first (`lib::ask_before_exit`).
    pub async fn unsent_pending(&self) -> bool {
        let open = self.session.lock().await.as_ref().map(Arc::clone);
        match open.or_else(|| self.closing_session()) {
            Some(session) => session.unsent_pending().await,
            None => false,
        }
    }

    /// «Enviar ahora y cerrar»: the open session locks (`on_locked` is told), which stops the pace, and everything that
    /// has not gone out goes now, without waiting for turns ([`Session::send_all_now`]); returns once done. The same
    /// for a session locked a moment ago and still finishing. Whatever cannot go keeps its place for the next opening.
    pub async fn send_now(&self, on_locked: impl FnOnce()) {
        let open = self.session.lock().await.as_ref().map(Arc::clone);
        let session = match open {
            Some(session) => {
                // Counted before the lock: the session does not close under it.
                let op = OwnedOp::new(&session, "deliver");
                if self.lock().await.is_ok() {
                    on_locked();
                }
                Some((session, op))
            }
            None => self.closing_session().and_then(|session| session.keep_open("deliver").map(|op| (session, op))),
        };
        if let Some((session, _op)) = session {
            session.send_all_now().await;
        }
    }

    /// [`App::shutdown_with`] the usual way (the tests).
    #[cfg(test)]
    pub async fn shutdown(&self) {
        self.shutdown_with(WalletClose::Orderly).await;
    }

    /// Shutdown on app exit: the session, even with operations running (they resume next time), then the sidecar. A
    /// password change in progress is not resumable, so it is awaited (seconds of Argon2id) to avoid dying with the
    /// temp file written and `seed.v1` not replaced. Capped in case the disk hangs; even then the atomic `rename` leaves
    /// either the old or the new file, complete. First of all, the words of a profile being created are wiped (the
    /// process ends without dropping the `App`).
    ///
    /// `wallet`: normally no payment is in flight by now and the orchestrator closes the wallet itself
    /// ([`WalletClose::Orderly`]). If the user chose to close during a wallet operation ([`WalletClose::BySidecar`]),
    /// waiting for it would only delay the exit: the sidecar closes the wallet when its input ends (it cancels what is
    /// running, saves the wallet state and exits), and the journal resumes a payment at the next unlock.
    pub async fn shutdown_with(&self, wallet: WalletClose) {
        self.close_for_good(wallet).await;
        self.sidecar.shutdown().await;
    }

    /// What [`App::shutdown`] does before stopping the sidecar. A session still closing after a lock is closed now,
    /// without waiting any longer for what it was letting finish (as exit does with an open session), and waited for.
    /// From here on no session opens or comes back (`ending`), so an unlock that was waiting for the closing session
    /// does not open a new one while the app exits.
    async fn close_for_good(&self, wallet: WalletClose) {
        self.ending.store(true, std::sync::atomic::Ordering::SeqCst);
        self.passkeys.cancel();
        self.forget_draft();
        let _change = tokio::time::timeout(SHUTDOWN_WAIT, self.password_change.lock()).await;
        let session = self.session.lock().await.take();
        if let Some(session) = session {
            session.close(wallet).await;
        }
        if let Some(session) = self.closing_session() {
            session.hurry.send_replace(Some(wallet));
            drop(session);
            let _ = tokio::time::timeout(SYNC_STOP_WAIT + SHUTDOWN_WAIT, self.wait_closed()).await;
        }
        // Nothing can have opened meanwhile (`ending`); checked anyway, so no session outlives the exit.
        let late = self.session.lock().await.take();
        if let Some(session) = late {
            log::warn!("[app] a session opened while closing for good: closed too");
            session.close(wallet).await;
        }
    }

    /// Like [`App::shutdown`], before another profile opens in this same process (switching profiles, always with the
    /// session already locked): the sidecar is killed at once instead of being given its grace period (session and
    /// wallet are already closed, so nothing of this profile is open in it), and afterwards it waits until nothing
    /// holds the last session's database any more, so its files are really closed before the profile is released or
    /// its files are removed. Closing aborts the session's tasks, and an aborted task drops its copy only when the
    /// runtime gets to it, or, inside a blocking thread, when that thread finishes its message. Capped
    /// (`SHUTDOWN_WAIT`): returns whether it was released in time.
    pub async fn shutdown_released(&self) -> bool {
        self.close_for_good(WalletClose::Orderly).await;
        self.sidecar.kill().await;
        let store = self.last_store.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let deadline = tokio::time::Instant::now() + SHUTDOWN_WAIT;
        while store.strong_count() > 0 {
            if tokio::time::Instant::now() >= deadline {
                log::warn!("[app] the database of the closed profile is still in use");
                return false;
            }
            tokio::time::sleep(RELEASE_POLL).await;
        }
        true
    }

    /// Puts the open session in place.
    fn put(&self, slot: &mut Option<Arc<Session>>, session: Arc<Session>) {
        *self.last_store.lock().unwrap_or_else(|e| e.into_inner()) = session.store.files_open();
        *slot = Some(session);
        self.ever_opened.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// For the taskbar badge: calls `f` with the current session state (open, closed after being open, or never opened
    /// since startup) while holding the session lock until `f` returns. A number read right before locking therefore
    /// cannot reach the window after the padlock: `lock` waits. Waits for an unlock in progress. `f` must not take
    /// another lock or wait on the main thread.
    pub async fn with_session_now<R>(&self, f: impl FnOnce(crate::badge::SessionNow) -> R) -> R {
        use crate::badge::SessionNow;
        let slot = self.session.lock().await;
        let now = if slot.is_some() {
            SessionNow::Open
        } else if self.ever_opened.load(std::sync::atomic::Ordering::Relaxed) {
            SessionNow::Closed
        } else {
            SessionNow::NeverOpened
        };
        f(now)
    }

    /// The empty session slot, to open a session in it. A session locked a moment ago and still closing is waited for
    /// first (without holding the slot, so the exit check can still read it), and checked again once held.
    async fn unlocked_slot(&self) -> Result<tokio::sync::MutexGuard<'_, Option<Arc<Session>>>> {
        loop {
            let slot = self.empty_slot().await?;
            if self.closing_session().is_none() {
                return Ok(slot);
            }
            drop(slot);
            self.wait_closed().await;
        }
    }

    /// [`App::unlocked_slot`] to create or restore a profile, unless `refused` (checked with the slot held, before any
    /// wait) says why not. A session still closing after a lock belongs to a profile that has its seed, so creating or
    /// restoring is refused at once instead of after its lock's read marks and copies have gone, minutes later,
    /// and those are left alone.
    async fn new_seed_slot(
        &self,
        refused: impl Fn() -> Option<CoreError>,
    ) -> Result<tokio::sync::MutexGuard<'_, Option<Arc<Session>>>> {
        loop {
            let slot = self.empty_slot().await?;
            if let Some(error) = refused() {
                return Err(AppError::Core(error));
            }
            if self.closing_session().is_none() {
                return Ok(slot);
            }
            drop(slot);
            self.wait_closed().await;
        }
    }

    /// The empty session slot, held, without waiting for a closing session: `AlreadyUnlocked` if a session is open,
    /// `NotUnlocked` once the app is exiting or the profile closing for good ([`App::close_for_good`]).
    async fn empty_slot(&self) -> Result<tokio::sync::MutexGuard<'_, Option<Arc<Session>>>> {
        let slot = self.session.lock().await;
        if slot.is_some() {
            return Err(AppError::Core(CoreError::AlreadyUnlocked));
        }
        if self.is_ending() {
            return Err(AppError::Core(CoreError::NotUnlocked));
        }
        Ok(slot)
    }

    /// The restore moment ([`crate::store::RESTORED_AT`]): the mail server's time, which stamps received mail, or the
    /// local clock if the server does not answer within `RESTORE_TIME_WAIT`. Never fails or holds up the restore.
    async fn restore_time(&self) -> i64 {
        let (transport, base) = (Arc::clone(&self.transport), self.config.mail_api.clone());
        let client = MailboxClient::new(transport, base, ClientConfig::default());
        // A Tor circuit of its own: this moment is not tied to any mailbox.
        match tokio::time::timeout(RESTORE_TIME_WAIT, client.server_time(Isolation::Fresh)).await {
            Ok(Ok(time)) => i64::try_from(time).unwrap_or_else(|_| crate::orchestrator::ports::Env::now(&SystemEnv)),
            _ => crate::orchestrator::ports::Env::now(&SystemEnv),
        }
    }

    /// Opens the database and starts the session's background tasks. A restore writes its "restore pending" mark
    /// before any task starts: if that write fails nothing has started (no session is left without an owner opening
    /// the wallet).
    async fn open(&self, keys: KeyManager, how: Opening) -> Result<Arc<Session>> {
        let config = Arc::clone(&self.config);
        let db_key = keys.db_key();
        let store = blocking(move || {
            fsutil::ensure_private_dir(&config.wallet_dir()).map_err(|_| CoreError::Storage)?;
            let scope =
                StoreScope::new(config.network.id(), config.scope_contract()).map_err(|_| CoreError::BadConfig)?;
            Ok(LocalStore::open(&config.store_path(), &db_key, &scope)?)
        })
        .await?;
        let store = Arc::new(store);
        let mode = store.with(|s| s.privacy_mode()).await?;
        let privacy = Arc::new(Privacy::new(self.config.privacy, mode));
        if how == Opening::Restore {
            let now = self.restore_time().await;
            store.with(move |s| s.set_meta(RECOVERY_PENDING, b"1").and_then(|()| s.mark_restored(now))).await?;
        }
        // The server's time as heard on requests that name no mailbox (the bulletin), for dating sent mail.
        let server_clock = Arc::new(crate::mail::client::ServerClock::default());
        let client =
            MailboxClient::new(Arc::clone(&self.transport), self.config.mail_api.clone(), self.config.mail_client)
                .with_clock(Arc::clone(&server_clock));
        let (events, mut received) = mpsc::unbounded_channel();
        let (stop, stopped) = watch::channel(false);
        let ui = Arc::clone(&self.sink);
        let sink: EventSink = Arc::new(move |event| {
            if !*stopped.borrow() {
                ui(event);
            }
        });
        let stamps = Arc::new(crate::stamp::StampReserve::default());
        // The conversations through private boxes («Casilleros privados»): always on, no longer a setting.
        let boxes_on = true;
        #[cfg(test)]
        let boxes_on = boxes_on && !self.config.boxes_off;
        // Their cover traffic: box writes at a steady pace, padded with fake ones, and box reads
        // in rounds of a fixed number, padded with decoys.
        let cover = Arc::new(crate::mail::cover::Cover::new(
            MailboxClient::new(Arc::clone(&self.transport), self.config.mail_api.clone(), self.config.mail_client),
            self.config.cover,
            boxes_on,
        )
        // A refresh gives the boxes' reads the window it gives the mailboxes' collections.
        .with_refresh_spread((self.config.polling.collect_min, self.config.polling.collect_max)));
        // The fake writes are a setting of their own, off unless set.
        cover.set_fakes(store.with(|s| s.cover_writes()).await?);
        // The server had the news of the boxes in an earlier session: a `404` to them now is not «it has none».
        if store.with(|s| s.get_meta(crate::mail::channels::NEWS_SEEN_KEY)).await?.is_some() {
            cover.expect_news();
        }
        let channels = Arc::new(crate::mail::channels::Channels::new(
            Arc::clone(&store),
            MailboxClient::new(Arc::clone(&self.transport), self.config.mail_api.clone(), self.config.mail_client)
                .with_clock(Arc::clone(&server_clock))
                .with_cover(Arc::clone(&cover)),
            keys.channels_seed(),
            self.config.channels,
            boxes_on,
        ));
        // Which conversations the profile has, sealed on the server: what the 24 words alone do not say.
        let conversations = Arc::new(crate::mail::conversations::ConversationList::new(
            Arc::clone(&store),
            MailboxClient::new(Arc::clone(&self.transport), self.config.mail_api.clone(), self.config.mail_client)
                .with_clock(Arc::clone(&server_clock)),
            &keys.conversations_seed(),
            self.config.conversations,
        ));
        // The profile's own channel: what this installation does, told to the
        // profile's others through boxes only they can find.
        let devices = Arc::new(crate::mail::devices::ProfileSync::new(
            Arc::clone(&store),
            MailboxClient::new(Arc::clone(&self.transport), self.config.mail_api.clone(), self.config.mail_client)
                .with_clock(Arc::clone(&server_clock))
                .with_cover(Arc::clone(&cover)),
            keys.devices_seed(),
            self.config.devices,
            boxes_on,
        )
        .with_signed_out(Arc::clone(&self.signed_out)));
        // Signed out in an earlier session and the app closed before the profile was removed: known before anything.
        devices.heard_signed_out().await;
        let known_devices = Arc::clone(&devices);
        // When mail may leave the server because it is held here (its own setting, off unless set): only
        // the profile's own channel can say.
        let holding: crate::mail::sync::Holding = Arc::new(move || {
            let devices = Arc::clone(&known_devices);
            Box::pin(async move { devices.delete_rule().await })
        });
        channels.set_holding(Arc::clone(&holding));
        // With one installation only, the copies of «Enviados» stay on this computer: nobody else downloads them.
        let lone_device = Arc::clone(&devices);
        let alone: crate::mail::send::Alone = Arc::new(move || {
            let devices = Arc::clone(&lone_device);
            Box::pin(async move { devices.alone().await })
        });
        let dir = self.config.scope_dir();
        let copies = packs::Copies::new(crate::mail::packs::Packs::new(
            Arc::clone(&store),
            MailboxClient::new(Arc::clone(&self.transport), self.config.mail_api.clone(), self.config.mail_client)
                .with_clock(Arc::clone(&server_clock)),
            &self.config.mail_domain,
            keys.packs_seed(),
            dir,
            self.config.packs,
        ));
        // The operator's notice «use the mailboxes for now», which comes with the bulletin.
        let detour = crate::mail::detour::Detour::open(
            self.config.detour_key,
            &self.config.mail_domain,
            Arc::clone(&store),
            Arc::clone(&server_clock),
        )
        .await;
        let session = Arc::new(Session {
            keys: Arc::new(keys),
            sync: Arc::new(
                MailSync::new(client, Arc::clone(&store), self.config.sync, &self.config.mail_domain)
                    .with_privacy(Arc::clone(&privacy))
                    .with_holding(holding)
                    .with_channels(Arc::clone(&channels)),
            ),
            outbox: Outbox::new(
                MailboxClient::new(Arc::clone(&self.transport), self.config.mail_api.clone(), self.config.mail_client)
                    .with_clock(Arc::clone(&server_clock))
                    .with_cover(Arc::clone(&cover)),
                Arc::clone(&store),
            )
            .with_first_delay(self.config.first_send_delay)
            .with_privacy(Arc::clone(&privacy))
            .with_stamps(Arc::clone(&stamps))
            .with_channels(Arc::clone(&channels))
            .with_detour(Arc::new(detour))
            .with_alone(alone),
            channels,
            conversations,
            devices,
            copies,
            cover,
            stamps,
            privacy,
            mail_first: watch::channel(None).0,
            boxes_first: watch::channel(None).0,
            list_tried: Default::default(),
            boxes_wake: Notify::new(),
            copies_not_before: std::sync::atomic::AtomicI64::new(i64::MIN),
            store,
            config: Arc::clone(&self.config),
            sidecar: Arc::clone(&self.sidecar),
            transport: Arc::clone(&self.transport),
            events,
            orch: OnceLock::new(),
            starting: Mutex::new(()),
            usage: Default::default(),
            stop,
            wake: Notify::new(),
            kem_wake: Notify::new(),
            refresh: Default::default(),
            #[cfg(test)]
            mail_loops: Default::default(),
            #[cfg(test)]
            box_polls: Default::default(),
            tasks: Default::default(),
            sink,
            hurry: watch::channel(None).0,
            done: watch::channel(false).0,
            opened: Default::default(),
            resuming: Default::default(),
            resume_wake: Notify::new(),
            server_wake: Notify::new(),
            recovered: Notify::new(),
            confirming: Default::default(),
            marks_at_lock: Default::default(),
            marks_refused: Default::default(),
            uploading: Default::default(),
            locked_at: Default::default(),
        });
        let sink = Arc::clone(&session.sink);
        session.spawn_kept(async move {
            while let Some(event) = received.recv().await {
                if let Some(event) = app_event(event) {
                    sink(event);
                }
            }
        });
        session.tidy_copies().await;
        session.start_background(how == Opening::Unlock);
        Ok(session)
    }
}

/// Where MailSync looks up the sender of a received end-to-end mail: the registry, through the orchestrator (started
/// if it was not). Without Midnight the answer is "unavailable", and the mail waits to be looked up again.
struct SessionSenders<'s>(&'s Session);

impl SenderDirectory for SessionSenders<'_> {
    fn resolve_sender<'a>(&'a self, addr_key: &'a [u8; 32], address: &'a str) -> BoxFuture<'a, SenderAnswer> {
        Box::pin(async move {
            let orch = self.0.orchestrator().await.map_err(|_| DirectoryError::RegistryUnavailable)?;
            orch.look_up_sender(addr_key, address).await
        })
    }
}

/// The mail loop: each address fetched at its own random moment, one by one unless one is stuck ([`schedule::poll`]),
/// until a lock. The loop starts with the session and again at each unlock, so both spread the first fetches
/// ([`schedule`]). A lock ends it and cuts the fetches in progress ([`Session::start_closing`]).
async fn sync_loop(session: Arc<Session>) {
    // A loop left over from before a lock ends once the session comes back with a loop of its own.
    let opened = session.opened.load(std::sync::atomic::Ordering::SeqCst);
    #[cfg(test)]
    let _counted = MailLoopCount::new(&session);
    let mailboxes = SessionMailboxes::new(&session, opened);
    let signals = schedule::Signals { wake: &session.wake, refresh: &session.refresh, stop: session.stop.subscribe() };
    schedule::poll(&mailboxes, session.config.polling, signals, || mailboxes.live()).await;
}

/// Tests: counts the mail loops alive in a session (a quick lock and unlock must leave exactly one).
#[cfg(test)]
struct MailLoopCount<'s>(&'s Session);

#[cfg(test)]
impl<'s> MailLoopCount<'s> {
    fn new(session: &'s Session) -> Self {
        session.mail_loops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(session)
    }
}

#[cfg(test)]
impl Drop for MailLoopCount<'_> {
    fn drop(&mut self) {
        self.0.mail_loops.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The session's addresses, for the mail loop.
struct SessionMailboxes<'s> {
    session: &'s Session,
    /// The session's count of comebacks when the loop started (see [`sync_loop`]).
    opened: u64,
    /// When each mailbox's read marks go up, for this loop: a new one at each opening and unlock.
    marks: ReadMarksTimer,
    /// The addresses fetched at least once in this loop (or found without news in the bulletin).
    fetched: std::sync::Mutex<std::collections::HashSet<[u8; 32]>>,
    /// What this loop has read in the server's bulletins of news.
    watch: crate::mail::bulletin::Watch,
    /// The addresses whose last fetch left work for another one ([`crate::mail::sync::Fetched::unfinished`]).
    unfinished: std::sync::Mutex<std::collections::HashSet<[u8; 32]>>,
    /// The last download of the bulletin failed (said once).
    bulletin_failed: std::sync::atomic::AtomicBool,
}

/// A mailbox without news has the minute its bulletin is settled up to kept again once it has moved this far.
const BULLETIN_CHECKED_STEP: u64 = 5;

impl<'s> SessionMailboxes<'s> {
    fn new(session: &'s Session, opened: u64) -> Self {
        let marks = ReadMarksTimer::new(session.privacy.read_marks());
        Self {
            session,
            opened,
            marks,
            fetched: Default::default(),
            watch: Default::default(),
            unfinished: Default::default(),
            bulletin_failed: Default::default(),
        }
    }

    /// The fetch of `addr_key` in this loop has run: once every address has had one, the sent copies of this opening
    /// may go ([`Session::mail_first`]).
    async fn fetched(&self, addr_key: [u8; 32]) {
        let all = {
            let mut fetched = self.fetched.lock().unwrap_or_else(|e| e.into_inner());
            if !fetched.insert(addr_key) {
                return;
            }
            fetched.clone()
        };
        let Ok(targets) = self.session.targets().await else { return };
        if targets.iter().all(|t| all.contains(&t.addr_key)) {
            self.mail_done();
        }
    }

    /// Every address of this opening has been fetched once (or there is none).
    fn mail_done(&self) {
        if self.live() {
            self.session.mail_first.send_if_modified(|done| {
                let changed = *done != Some(self.opened);
                *done = Some(self.opened);
                changed
            });
        }
    }

    fn live(&self) -> bool {
        !*self.session.stop.borrow() && self.session.opened.load(std::sync::atomic::Ordering::SeqCst) == self.opened
    }

    /// Right after a fetch of `target`: its read marks go up too if their moment has come ([`ReadMarksTimer`]), in the
    /// same turn and on the same circuit, never as the user reads: only those set `min_age` ago or before. A server
    /// that does not know read marks (`NotFound`) is not asked again until the next unlock or start, said once.
    async fn push_read_marks(&self, target: &SyncTarget, generation: u64) {
        let addr_key = target.addr_key;
        let Some(queued_by) = self.marks_due(addr_key).await else { return };
        match self.session.sync.push_marks(target, generation, queued_by).await {
            Ok(_) => self.marks.sent(addr_key),
            Err(MailError::NotFound) => {
                self.session.marks_refused.store(true, std::sync::atomic::Ordering::SeqCst);
                if self.marks.refused(addr_key) {
                    log::warn!("mail: the server does not take read marks yet; not asked again until the next unlock");
                }
            }
            Err(error) => {
                log::warn!("mail: read marks not sent ({error}); trying again later");
                self.marks.failed(addr_key, tokio::time::Instant::now());
            }
        }
    }

    /// Whether the moment of `addr_key`'s marks has come ([`ReadMarksTimer`]): then, the latest a mark may have been
    /// set to go now. An address that follows the bulletin of news gets a turn for them ([`schedule::Notice::Turn`]).
    async fn marks_due(&self, addr_key: [u8; 32]) -> Option<i64> {
        // Those of a «Subir todo ahora» under way go in its turn ([`backup`]).
        if self.session.uploading_mailboxes().await.contains(&addr_key) {
            return None;
        }
        let now = mark_now();
        let config = self.session.privacy.read_marks();
        self.marks.follow(config);
        let queued_by = config.queued_by(now);
        // Waiting: set by now. A sent copy's mark set ahead does not count yet, so it never draws the moment.
        // Delete marks wait and go with the read marks, at the same moments (the privacy mode's marks windows),
        // unless the server does not take them: then they never make a batch due.
        let deletes = !self.session.sync.deletes_refused();
        let waiting = move |s: &LocalStore| {
            Ok((s.has_marks(&addr_key, now, deletes)?, s.has_marks(&addr_key, queued_by, deletes)?))
        };
        let (any, old) = self.session.store.with(waiting).await.ok()?;
        (self.marks.is_due(addr_key, any, old, tokio::time::Instant::now()) && self.live()).then_some(queued_by)
    }

    /// What `bulletin` says of each address that follows it (those with a tag key of its secret). `None`: it is the
    /// short one and does not reach back far enough for some address, so the full one is needed. An address without
    /// news counts as fetched for this opening, and has its sender lookups that are due done here, since no fetch of
    /// it is coming to do them.
    async fn read_bulletin(
        &self,
        bulletin: &crate::mail::bulletin::Bulletin,
        full: bool,
        generation: u64,
    ) -> Option<std::collections::HashMap<[u8; 32], schedule::Notice>> {
        use crate::mail::bulletin::Look;
        let mut notices = std::collections::HashMap::new();
        let Ok(targets) = self.session.targets().await else { return Some(notices) };
        for target in targets.iter() {
            let addr_key = target.addr_key;
            let kept = self.session.store.with(move |s| s.bulletin_key(&addr_key)).await.ok().flatten();
            let Some(kept) = kept.filter(|kept| kept.id == bulletin.id) else {
                self.watch.forget(&addr_key);
                continue;
            };
            let notice = match self.watch.look(addr_key, &kept.key, kept.checked, bulletin, full) {
                Look::NeedsFull => return None,
                Look::News { ready_in } => schedule::Notice::News { ready_in },
                Look::Quiet { checked } => {
                    if kept.checked.is_none_or(|before| checked >= before.saturating_add(BULLETIN_CHECKED_STEP)) {
                        let id = bulletin.id;
                        let _ = self.session.store.with(move |s| s.set_bulletin_checked(&addr_key, &id, checked)).await;
                    }
                    let unfinished = self.unfinished.lock().unwrap_or_else(|e| e.into_inner()).contains(&addr_key);
                    if !unfinished {
                        // Settled up to here and nothing since: what comes later is new mail (with its sound).
                        self.session.sync.quiet(addr_key);
                    }
                    if unfinished || self.marks_due(addr_key).await.is_some() {
                        schedule::Notice::Turn
                    } else {
                        schedule::Notice::Quiet
                    }
                }
            };
            if notice == schedule::Notice::Quiet {
                self.fetched(addr_key).await;
                let senders = SessionSenders(self.session);
                if let Some(settled) = self.session.sync.settle_senders(target, &senders, generation).await
                    && settled.changed_anything()
                    && self.live()
                {
                    (self.session.sink)(AppEvent::Synced { report: settled.report.into() });
                }
            }
            notices.insert(addr_key, notice);
        }
        let news = notices.values().filter(|notice| matches!(notice, schedule::Notice::News { .. })).count();
        if news > 0 {
            log::info!("bulletin: {news} of {} mailbox(es) with news", notices.len());
        }
        Some(notices)
    }
}

impl schedule::Mailboxes for SessionMailboxes<'_> {
    fn addresses(&self) -> BoxFuture<'_, Option<Vec<[u8; 32]>>> {
        Box::pin(async move {
            let addresses: Vec<[u8; 32]> = self.session.targets().await.ok()?.iter().map(|t| t.addr_key).collect();
            if addresses.is_empty() {
                self.mail_done();
            }
            Some(addresses)
        })
    }

    fn fetch(&self, addr_key: [u8; 32]) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            let Ok(targets) = self.session.targets().await else { return true };
            let Some(target) = targets.iter().find(|t| t.addr_key == addr_key) else { return true };
            // The stop generation first, then the check: a lock between the two bumps the generation
            // (`start_closing`: `stop`, then `interrupt`), so the round stops before sending anything.
            let generation = self.session.sync.generation();
            if !self.live() {
                return true;
            }
            let senders = SessionSenders(self.session);
            // The server minute this fetch starts at, by the last bulletin read: what it settles if it gets everything.
            let (anchor, started) = (self.watch.anchor(), tokio::time::Instant::now());
            // `None`: the address is busy (its read marks going up, or a round left over from before a lock).
            let Some(fetched) = self.session.sync.sync_one_since(target, &senders, generation).await else {
                return false;
            };
            {
                let mut unfinished = self.unfinished.lock().unwrap_or_else(|e| e.into_inner());
                if fetched.unfinished {
                    unfinished.insert(addr_key);
                } else {
                    unfinished.remove(&addr_key);
                }
            }
            if let Some(anchor) = anchor.filter(|_| fetched.settled) {
                let minute = self.watch.settled(addr_key, anchor, started);
                let _ = self.session.store.with(move |s| s.set_bulletin_checked(&addr_key, &anchor.id, minute)).await;
            }
            if fetched.changed_anything() {
                (self.session.sink)(AppEvent::Synced { report: fetched.report.into() });
            }
            self.fetched(addr_key).await;
            self.push_read_marks(target, generation).await;
            true
        })
    }

    fn progress(&self, addr_key: [u8; 32]) -> Option<tokio::time::Instant> {
        self.session.sync.progress(&addr_key).map(tokio::time::Instant::from_std)
    }

    fn news(&self, full: bool) -> BoxFuture<'_, schedule::News> {
        Box::pin(async move {
            use std::sync::atomic::Ordering;
            // Not before the network is there (Tor ready, or not needed), and right then: a download that waited for
            // Tor in vain would only be tried again a while later (the loop's retry wait), long after Tor came.
            self.session.transport.until_reachable(&self.session.config.mail_api).await;
            let generation = self.session.sync.generation();
            if !self.live() {
                return schedule::News::Failed;
            }
            // Only what is new since the last one read, when the loop has read one a moment ago; else the short one;
            // the next one up when it does not reach back far enough for some address.
            use crate::mail::bulletin::Span;
            let spans = match self.watch.fresh_from(tokio::time::Instant::now()) {
                _ if full => vec![Span::Full],
                Some(from) => vec![Span::From(from), Span::Recent, Span::Full],
                None => vec![Span::Recent, Span::Full],
            };
            for span in spans {
                let full = span == Span::Full;
                let bulletin = match self.session.sync.bulletin(span).await {
                    Ok(Some(bulletin)) => bulletin,
                    // A server that serves no «only from»: the short one says whether it has a bulletin at all.
                    Ok(None) if matches!(span, Span::From(_)) => continue,
                    Ok(None) => {
                        if !self.bulletin_failed.swap(true, Ordering::SeqCst) {
                            log::warn!("mail: the server has no bulletin of news; asking each mailbox instead");
                        }
                        return schedule::News::Unsupported;
                    }
                    Err(error) => {
                        if !self.bulletin_failed.swap(true, Ordering::SeqCst) {
                            log::warn!("mail: the bulletin of news could not be read ({error}); trying again");
                        }
                        return schedule::News::Failed;
                    }
                };
                self.bulletin_failed.store(false, Ordering::SeqCst);
                self.watch.read(&bulletin, tokio::time::Instant::now());
                self.session.outbox.detour_heard(bulletin.detour.as_ref()).await;
                if let Some(notices) = self.read_bulletin(&bulletin, full, generation).await {
                    return schedule::News::Read(notices);
                }
            }
            schedule::News::Failed
        })
    }
}

fn orch_error(e: AppError) -> OrchError {
    match e {
        AppError::Orch(error) => error,
        AppError::Core(_) | AppError::Link(_) | AppError::Send(_) | AppError::Recipient(_) | AppError::Copy(_) => OrchError::Internal,
    }
}

/// [`Session::behind_lock`]: the work already allowed goes on behind the
/// lock screen, the same in both privacy modes, with the mode's numbers at the lock, one item at a time:
///
/// - the read marks: the mailboxes with marks old enough ([`ReadMarksConfig::queued_by`] at the lock), in a random
///   order, each batch after its pause ([`ReadMarksConfig::lock_pause`]);
/// - between them, the mailboxes' batches of sent copies already scheduled, each at its own moment and never earlier,
///   the gap apart ([`CopyClock::lock_next`]), as long as that moment is within the mode's horizon
///   ([`ModeTimings::lock_horizon`]).
///
/// Of the batches already overdue at the lock, at most `trigger_max` go ([`SentCopyConfig::lock_overdue_picks`]), and
/// the gap after the session's last copy counts. In «Máxima privacidad» nothing starts later than
/// [`MAXIMUM_LOCK_WORK_MAX`] after the lock (a request in flight then finishes); the rest waits for the next opening or
/// unlock. An unlock meanwhile ends the copies here: the session's loop sends them after the mail is fetched. Nothing
/// such: ends at once. Ends at the first stop after `generation` too. A server that does not know read marks
/// (`NotFound`, now or already in this session) gets no more marks, but the copies still go. `_running` keeps a lock
/// left alone from closing until then.
///
/// [`ReadMarksConfig::queued_by`]: crate::mail::read_marks::ReadMarksConfig::queued_by
/// [`ReadMarksConfig::lock_pause`]: crate::mail::read_marks::ReadMarksConfig::lock_pause
/// [`ModeTimings::lock_horizon`]: crate::mail::privacy::ModeTimings::lock_horizon
/// [`SentCopyConfig::lock_overdue_picks`]: crate::mail::sent_copies::SentCopyConfig::lock_overdue_picks
/// [`MAXIMUM_LOCK_WORK_MAX`]: crate::mail::privacy::MAXIMUM_LOCK_WORK_MAX
async fn lock_work(session: Arc<Session>, generation: u64, _running: LockMarks) {
    let timings = session.privacy.timings();
    let opened = session.opened.load(std::sync::atomic::Ordering::SeqCst);
    let deadline = timings.lock_work_max.map(|max| tokio::time::Instant::now() + max);
    let start = local_now();
    let horizon = start.saturating_add(seconds(timings.lock_horizon()));
    let marks_config = timings.read_marks;
    let Ok(targets) = session.targets().await else { return };
    let mut marks_refused = session.marks_refused.load(std::sync::atomic::Ordering::SeqCst);
    let queued_by = marks_config.queued_by(mark_now());
    let mut marks = Vec::new();
    // Those of a «Subir todo ahora» under way go in its turn ([`backup`]).
    let uploading = session.uploading_mailboxes().await;
    for target in targets.into_iter().filter(|t| !uploading.contains(&t.addr_key)) {
        let addr_key = target.addr_key;
        // Read and delete marks together, at the mode's marks moments (read marks only while deletes are refused).
        let deletes = !session.sync.deletes_refused();
        let waiting = move |s: &LocalStore| s.has_marks(&addr_key, queued_by, deletes);
        if !marks_refused && session.store.with(waiting).await.unwrap_or(false) {
            marks.push(target);
        }
    }
    schedule::shuffle(&mut marks);
    let mut marks = marks.into_iter();
    let mut mark_at = tokio::time::Instant::now() + marks_config.lock_pause(0);
    let mut marks_sent = 0;
    // Of the batches already overdue at the lock, at most `trigger_max` go, as the opening would take them.
    let at_lock = session.store.with(|s| s.copy_batches()).await.unwrap_or_default();
    let picks = timings.sent_copies.lock_overdue_picks(&at_lock, start);
    let held: std::collections::HashSet<[u8; 32]> =
        at_lock.iter().filter(|b| b.due_at <= start && !picks.contains(&b.addr_key)).map(|b| b.addr_key).collect();
    // The gap after the session's last copy counts here too.
    let mut copies_after = session.copies_not_before.load(std::sync::atomic::Ordering::SeqCst);
    let mut copies_done = false;
    let gap = || seconds(crate::mail::random_between(timings.sent_copies.gap_min, timings.sent_copies.gap_max));
    loop {
        let mut copy = None;
        // The gap after a batch «Subir todo ahora» sent counts too.
        copies_after = copies_after.max(session.copies_not_before.load(std::sync::atomic::Ordering::SeqCst));
        if !copies_done {
            // Neither the ones held for the next opening nor those of a «Subir todo ahora» under way ([`backup`]).
            let mut batches = session.batches_outside_plan().await.unwrap_or_default();
            batches.retain(|b| !held.contains(&b.addr_key));
            copy = CopyClock::lock_next(&batches, copies_after, horizon).map(|(copy, at)| {
                let wait = u64::try_from(at.saturating_sub(local_now())).unwrap_or(0);
                (copy, tokio::time::Instant::now() + std::time::Duration::from_secs(wait))
            });
        }
        let mark = marks.as_slice().first().filter(|_| !marks_refused).map(|_| mark_at);
        let (when, copy) = match (mark, copy) {
            (Some(mark), Some((copy, at))) if at < mark => (at, Some(copy)),
            (Some(mark), _) => (mark, None),
            (None, Some((copy, at))) => (at, Some(copy)),
            (None, None) => return,
        };
        if deadline.is_some_and(|deadline| when > deadline) {
            log::info!("mail: the lock's work stops here; the rest goes at the next opening");
            return;
        }
        let waited = session.sync.until_stopped(generation, async move {
            tokio::time::sleep_until(when).await;
            Ok(())
        });
        if waited.await.is_err() {
            return;
        }
        if let Some(copy) = copy {
            // Open again (an unlock): from here the session's own loop sends the copies, after the mail is fetched.
            if !session.locked() || session.opened.load(std::sync::atomic::Ordering::SeqCst) != opened {
                copies_done = true;
                continue;
            }
            let targets = session.targets().await.unwrap_or_default();
            let done = match targets.iter().find(|t| t.addr_key == copy.addr_key) {
                Some(target) => {
                    let delivering = async { Ok::<_, MailError>(session.outbox.deliver_batch(target).await) };
                    match session.sync.until_stopped(generation, delivering).await {
                        Ok(done) => done,
                        Err(_) => return,
                    }
                }
                None => Err(OutboxError::NotFound),
            };
            if done.is_err() {
                let _ = session.outbox.postpone_batch(copy.addr_key, copy.attempts).await;
            }
            log_copy(done);
            copies_after = local_now().saturating_add(gap());
            session.copies_not_before.store(copies_after, std::sync::atomic::Ordering::SeqCst);
        } else {
            let Some(target) = marks.next() else { continue };
            match session.sync.push_marks(&target, generation, queued_by).await {
                Ok(_) => {}
                Err(_) if session.sync.generation() != generation => return,
                Err(MailError::NotFound) => {
                    log::warn!("mail: the server does not take read marks yet; they stay on this device");
                    marks_refused = true;
                }
                Err(error) => {
                    log::warn!("mail: read marks not sent at the lock ({error}); they go at the next opening")
                }
            }
            marks_sent += 1;
            copies_after = copies_after.max(local_now().saturating_add(gap()));
        }
        // Whatever went, the next batch of marks waits its pause after it: a copy and a batch of marks (of different
        // mailboxes) never go seconds apart.
        mark_at = mark_at.max(tokio::time::Instant::now() + marks_config.lock_pause(marks_sent));
    }
}

/// Whole seconds of `duration`, for local Unix seconds.
fn seconds(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// The session's sent copies: each mailbox's copies go to its own address together, one batch at the mailbox's
/// moment ([`CopyClock`], `Outbox::deliver_batch`), never at a mailbox's fetch, with the privacy mode's numbers read
/// at every look ([`CopyClock::follow`]). It starts with the session and again at each unlock (the opening's
/// draw), once the mailboxes were fetched ([`Session::mail_first`]: mail first, then the
/// copies), or [`COPIES_WAIT_FOR_MAIL_MAX`] after it started; a lock aborts it, and [`lock_work`] sends what
/// was scheduled behind the lock screen.
async fn sent_copies_loop(session: Arc<Session>) {
    let opened = session.opened.load(std::sync::atomic::Ordering::SeqCst);
    let mut stop = session.stop.subscribe();
    let mut fetched = session.mail_first.subscribe();
    tokio::select! {
        _ = tokio::time::timeout(COPIES_WAIT_FOR_MAIL_MAX, fetched.wait_for(|done| *done == Some(opened))) => {}
        _ = stop.wait_for(|stopped| *stopped) => return,
    }
    let after = session.copies_not_before.load(std::sync::atomic::Ordering::SeqCst);
    let mut clock = CopyClock::new(session.privacy.sent_copies()).starting_after(after);
    loop {
        if *stop.borrow() {
            return;
        }
        let config = session.privacy.sent_copies();
        clock.follow(config);
        // The gap after a batch sent elsewhere («Subir todo ahora», [`backup`]) counts too.
        clock.hold_until(session.copies_not_before.load(std::sync::atomic::Ordering::SeqCst));
        // The mailboxes of a «Subir todo ahora» under way are its own ([`backup`]).
        let next = match session.batches_outside_plan().await {
            Ok(batches) => clock.next(&batches, local_now()),
            Err(_) => sent_copies::Next::Wait(config.poll),
        };
        // The opening's new moments go to the store at once, one per mailbox: it always holds when each batch really
        // goes.
        let redraws = clock.take_redraws();
        if !redraws.is_empty() {
            let keeping = move |s: &LocalStore| redraws.iter().try_for_each(|(key, at)| s.set_batch_due(key, *at));
            if session.store.with(keeping).await.is_err() {
                log::warn!("mail: the new moments of some sent copies were not stored; they are drawn again later");
            }
        }
        match next {
            sent_copies::Next::Deliver(batch) => {
                let targets = session.targets().await.unwrap_or_default();
                let done = match targets.iter().find(|t| t.addr_key == batch.addr_key) {
                    Some(target) => session.outbox.deliver_batch(target).await,
                    None => Err(OutboxError::NotFound),
                };
                if done.is_err() {
                    // Its moment moves on, so it does not hold the other batches back nor come again at every gap.
                    let _ = session.outbox.postpone_batch(batch.addr_key, batch.attempts).await;
                }
                log_copy(done);
                clock.delivered(batch.addr_key, local_now());
                session.copies_not_before.store(clock.not_before(), std::sync::atomic::Ordering::SeqCst);
            }
            sent_copies::Next::Wait(wait) => {
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    _ = stop.wait_for(|stopped| *stopped) => return,
                }
            }
        }
    }
}

/// How long the recipients' loop sleeps at most between two looks ([`deliveries_loop`]).
const DELIVERIES_POLL: std::time::Duration = std::time::Duration::from_secs(60);

/// The recipients of a mail to several wait for their moment (`mail::send`: each 5-60 s after the first) and go when
/// it comes, one at a time. It starts with the session and again at each unlock (a lock stops it, and they wait);
/// moments missed meanwhile are drawn again ahead first ([`Outbox::spread_overdue`]), so they never all go at once.
///
/// Every mail waits here, also one to a single recipient, and goes at the pace of the
/// cover traffic ([`paced_delivery`]). Turned off with some still waiting, they go as the moments missed do.
async fn deliveries_loop(session: Arc<Session>) {
    let mut stop = session.stop.subscribe();
    let mut spread = false;
    loop {
        if *stop.borrow() {
            return;
        }
        if session.outbox.paced() {
            spread = false;
            tokio::select! {
                () = paced_delivery(&session) => {}
                _ = stop.wait_for(|stopped| *stopped) => return,
            }
            continue;
        }
        if !std::mem::replace(&mut spread, true) && session.outbox.spread_overdue(local_now()).await.is_err() {
            log::warn!("mail: the moments of recipients still waiting could not be drawn again");
        }
        let now = local_now();
        let wait = match session.outbox.due(now).await {
            Ok((due, _)) if !due.is_empty() => {
                for d in due {
                    if *stop.borrow() {
                        return;
                    }
                    if session.outbox.deliver_due(session.as_ref(), d.sent_id, d.position).await.is_err() {
                        log::warn!("mail: a recipient's envelope did not go at its moment; it goes a little later");
                        let later = crate::mail::send::spread_due(local_now());
                        let _ = session.store.with(move |s| s.set_recipient_due(d.sent_id, d.position, later)).await;
                    }
                }
                continue;
            }
            Ok((_, next)) => next.map_or(DELIVERIES_POLL, |at| {
                std::time::Duration::from_secs(u64::try_from(at.saturating_sub(now)).unwrap_or(0)).min(DELIVERIES_POLL)
            }),
            Err(_) => DELIVERIES_POLL,
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = session.outbox.deliveries_changed() => {}
            _ = stop.wait_for(|stopped| *stopped) => return,
        }
    }
}

/// How often the paced deliveries look again while the pace does not run yet or Tor is not ready.
const PACE_POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// One step of the deliveries at the pace of the cover traffic (`mail::send::paced`): waits until there is somebody to
/// deliver to and a moment for it, and starts that delivery on a task of its own, so a large envelope going up holds
/// back neither the next moment nor the lock. A lock drops the wait (whoever waited keeps its place) and lets the
/// deliveries under way finish: they are the user's sends ([`Session::enter`]).
async fn paced_delivery(session: &Arc<Session>) {
    use crate::mail::send::paced::Waiting;
    let outbox = &session.outbox;
    let now = local_now();
    let wait = match outbox.waiting(now).await {
        Ok(Waiting::Now) if outbox.can_go().await => {
            let turn = outbox.turn().await;
            // The pace stopped while it waited (the setting was turned off): look again at how mail goes now.
            if !turn.granted() {
                return;
            }
            log::info!("send: write moment for mail granted after {} ms", turn.waited().as_millis());
            if let Ok(Some(claim)) = outbox.claim(turn).await {
                let sending = Arc::clone(session);
                session.spawn_kept(async move {
                    // Locked just now: the claim is dropped, and it goes behind the lock screen or at the next opening.
                    let Ok(_op) = sending.enter("deliver") else { return };
                    sending.outbox.deliver_claimed(&*sending, claim).await;
                    // Nothing new arrived: the lists only need drawing again.
                    let report = SyncReport { stored: 1, ..SyncReport::default() };
                    (sending.sink)(AppEvent::Synced { report: report.into() });
                });
            }
            return;
        }
        Ok(Waiting::Now) => {
            tokio::time::sleep(PACE_POLL).await;
            return;
        }
        Ok(Waiting::Later(Some(at))) => {
            std::time::Duration::from_secs(u64::try_from(at.saturating_sub(now)).unwrap_or(0)).min(DELIVERIES_POLL)
        }
        Ok(Waiting::Later(None)) | Err(_) => DELIVERIES_POLL,
    };
    let _ = tokio::time::timeout(wait, outbox.deliveries_changed()).await;
}

/// About how long the mail still waiting for its turn takes to go once the user locks ([`paced_at_lock`]): well within
/// [`LOCK_CLOSE_CAP`].
#[cfg(not(test))]
const PACED_AT_LOCK: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(test)]
const PACED_AT_LOCK: std::time::Duration = std::time::Duration::from_secs(1);

/// A lock with mail waiting for its turn: it goes behind the lock screen, spread over about [`PACED_AT_LOCK`] (faster
/// than the pace, which would keep the keys in memory for as long as the queue is). Counted as the user's work: the
/// session waits for it up to [`LOCK_CLOSE_CAP`], and a profile switch leaves it finishing. What is left, or cut by an
/// exit, keeps its place for the next opening.
async fn paced_at_lock(session: Arc<Session>, opened: u64, _op: OwnedOp) {
    let locked = || session.locked() && session.opened.load(std::sync::atomic::Ordering::SeqCst) == opened;
    session.outbox.deliver_behind_lock(&*session, PACED_AT_LOCK, locked).await;
    if !locked() {
        // Unlocked meanwhile: the lists, and what could not go, may have been read before this ended.
        let report = SyncReport { stored: 1, ..SyncReport::default() };
        (session.sink)(AppEvent::Synced { report: report.into() });
    }
}

/// The conversations through private boxes ([`crate::mail::channels`], experimental): reads the boxes of every
/// conversation at a random moment of the configured window and tells the UI when mail came that way. Also with the
/// setting off, since the correspondents of the conversations already open go on writing there; a profile that never
/// had any asks nothing of the server.
async fn boxes_loop(session: Arc<Session>) {
    let mut stop = session.stop.subscribe();
    let window = session.config.channels.poll;
    let mut turns = BoxTurns::new(&session.cover);
    loop {
        // Just restored: the conversations are learned after the opening's turn (from the sealed list and the
        // profile's channel), and their boxes are read as soon as they are, as at an opening, not at the next turn.
        let restoring = session.boxes_restoring().await;
        tokio::select! {
            () = next_box_turn(&session, window, &mut turns) => {}
            () = session.boxes_wake.notified(), if restoring => {}
            _ = stop.wait_for(|stopped| *stopped) => return,
        }
        // Whether this reading comes after every place conversations are learned from was read.
        let whole = restoring && session.box_sources_read();
        let opened = session.opened.load(std::sync::atomic::Ordering::SeqCst);
        let stored = session.channels.poll(&SessionSenders(&session)).await;
        if whole {
            session.boxes_first.send_replace(Some(opened));
        }
        #[cfg(test)]
        session.box_polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // A sent mail whose state changed: nothing new arrived, the lists only need drawing again.
        let changed = session.channels.take_changed();
        if stored + changed > 0 {
            let report = SyncReport { stored: stored + changed, fresh: stored, ..SyncReport::default() };
            (session.sink)(AppEvent::Synced { report: report.into() });
        }
        tokio::select! {
            () = session.outbox.deliver_receipts(&*session) => {}
            _ = stop.wait_for(|stopped| *stopped) => return,
        }
    }
}

/// The profile's sealed list of conversations ([`crate::mail::conversations`], experimental). An installation that
/// never had it asks for it at once (a profile restored from its 24 words may have mail waiting in private boxes); a
/// profile with no conversations asks for it once in its life. One that knows it does not ask at the opening: it
/// keeps the list (read, and written whether or not anything changed) at moments of a calendar of its own that no
/// conversation moves (its name is the same for the whole profile, so a write that followed each new
/// conversation tied the profile's addresses together, and a read at each opening told its hours).
async fn conversations_loop(session: Arc<Session>) {
    let mut stop = session.stop.subscribe();
    let list = Arc::clone(&session.conversations);
    let config = *list.config();
    let tried = |asked: bool| {
        if !session.list_tried.swap(true, std::sync::atomic::Ordering::SeqCst) || asked {
            session.boxes_wake.notify_one();
        }
    };
    let run = async {
        if list.known().await {
            // Nothing to wait for: what it says was taken in when it was first read.
            tried(false);
        } else {
            // Just restored: at once, as the mailboxes at an opening, so that mail waiting in private boxes comes now.
            let mut wait = match session.restored_recently().await {
                true => (std::time::Duration::ZERO, std::time::Duration::ZERO),
                false => config.never,
            };
            loop {
                tokio::time::sleep(crate::mail::random_between(wait.0, wait.1)).await;
                let wanted = list.wanted().await;
                let asked = wanted && list.sync().await.is_ok();
                if wanted && !asked {
                    log::info!("mail: the list of conversations could not be brought up to date; tried again later");
                }
                tried(asked);
                if asked || !list.wanted().await {
                    break;
                }
                wait = config.retry;
            }
        }
        // A moment that passed with the app closed is not made up for right at the opening.
        let mut least = crate::mail::random_between(config.first.0, config.first.1);
        loop {
            let due = list.due_in().await;
            tokio::time::sleep(due.max(least)).await;
            least = std::time::Duration::ZERO;
            if !list.wanted().await {
                // No conversation yet: nothing to keep. Looked at again at the next moment, without the server.
                least = crate::mail::random_between(config.retry.0, config.retry.1);
                continue;
            }
            match list.keep().await {
                Ok(learned) if learned > 0 => session.boxes_wake.notify_one(),
                Ok(_) => {}
                Err(_) => {
                    log::info!("mail: the list of conversations could not be kept; tried again later");
                    least = crate::mail::random_between(config.retry.0, config.retry.1);
                }
            }
        }
    };
    tokio::select! {
        () = run => {}
        _ = stop.wait_for(|stopped| *stopped) => {}
    }
}

/// The profile's own channel ([`crate::mail::devices`], experimental): while the profile has the private boxes on,
/// a round at a random moment of the configured window, and the UI told when something another installation did was
/// applied here. While two devices are being paired the rounds go one after the other, and what the pairing needs is
/// started ([`Session::pair_turn`]). With the setting off it only waits: nothing is asked of the server.
async fn devices_loop(session: Arc<Session>) {
    let mut stop = session.stop.subscribe();
    if session.devices.signed_out() {
        (session.sink)(AppEvent::SignedOut);
        return;
    }
    let window = session.config.devices.poll;
    let mut turns = BoxTurns::new(&session.cover);
    // Which installations mail waits for before it leaves the server, as the last round left it.
    let mut everyone = None;
    let mut read_once = false;
    loop {
        let next = async {
            match session.devices.pair_poll() {
                Some(wait) => tokio::time::sleep(wait).await,
                None => next_box_turn(&session, window, &mut turns).await,
            }
        };
        tokio::select! {
            () = next => {}
            () = session.copies.wake.notified() => {}
            _ = stop.wait_for(|stopped| *stopped) => return,
        }
        session.pair_turn();
        if !session.devices.enabled() {
            continue;
        }
        let before = session.devices.pairing();
        let round = session.devices.round().await;
        if session.devices.signed_out() {
            // Another installation signed this one out: the UI removes the profile at once (`leave_signed_out`).
            (session.sink)(AppEvent::SignedOut);
            return;
        }
        session.pair_turn();
        if session.devices.pairing() != before {
            (session.sink)(AppEvent::Pairing);
        }
        // Which installations are waited for, too: one taken off the list (forgotten, or deleted with its farewell)
        // lets what only it lacked leave the server now.
        let now = session.devices.delete_rule().await.map(|rule| rule.everyone);
        if round.held > 0 || (now != everyone && now.is_some()) {
            release_held(&session).await;
        }
        everyone = now;
        // The conversations it told of, and the end of its first whole reading, are news for the boxes while
        // restoring ([`boxes_loop`]).
        let read_now = session.devices.first_read();
        if round.applied > 0 || (read_now && !read_once) {
            session.boxes_wake.notify_one();
        }
        read_once = read_now;
        if round.applied > 0 {
            // Nothing new arrived: the lists only need drawing again.
            let report = SyncReport { stored: round.applied, ..SyncReport::default() };
            (session.sink)(AppEvent::Synced { report: report.into() });
        }
    }
}

/// Another installation said what it holds, or the rule changed: what may leave the server now is asked of it with
/// each mailbox's next marks ([`MailSync::release`]), without waiting for a mailbox with nothing new to be downloaded
/// again. The boxes of the conversations go at their next reading (`mail::channels`).
async fn release_held(session: &Session) {
    let Ok(targets) = session.targets().await else { return };
    for target in targets {
        if session.sync.release(target.addr_key).await.is_err() {
            log::warn!("held: what may leave the server could not be queued; tried again later");
        }
    }
}

/// At a lock (or before a profile switch, which locks first): what the other installations of the profile are still
/// to be told goes in a round of the channel now, behind the lock screen, instead of waiting for the next opening. So
/// does the first word of an installation locked before it was said ([`crate::mail::devices::ProfileSync::unannounced`]).
/// Never holds the user up: a switch leaves the session finishing it in the background (`commands::Parked`), and a
/// round that does not end in [`TELL_AT_LOCK_CAP`] is left for the next opening. Exit aborts it (the question when the
/// window is closed already counts it).
async fn tell_at_lock(session: Arc<Session>, _looking: LockMarks) {
    if !session.devices.waiting_to_tell().await && !session.devices.unannounced().await {
        return;
    }
    // Work of the user's from here on: a profile switch leaves the session finishing it in the background instead of
    // closing it. Only once there is something to tell, so a lock with nothing to tell never makes the session busy.
    let _op = OwnedOp::new(&session, "tell_devices");
    let started = std::time::Instant::now();
    match tokio::time::timeout(TELL_AT_LOCK_CAP, session.devices.round()).await {
        Ok(round) => log::info!("devices: told at the lock in {} ms ({} box(es) written)", started.elapsed().as_millis(), round.written),
        Err(_) => log::info!("devices: not told at the lock in time; it goes at the next opening"),
    }
}

/// What a boxes loop has seen of the refreshes ([`next_box_turn`]).
struct BoxTurns {
    /// The user's refreshes ([`crate::mail::cover::Cover::refreshes`]).
    asked: watch::Receiver<u64>,
    /// The cover's rounds that are a refresh ([`crate::mail::cover::Cover::hurried`]).
    hurried: watch::Receiver<u64>,
    /// The first turn, at the opening (or unlock), is still to come.
    opening: bool,
}

impl BoxTurns {
    fn new(cover: &crate::mail::cover::Cover) -> Self {
        Self { asked: cover.refreshes(), hurried: cover.hurried(), opening: true }
    }
}

/// When the boxes' loops ask again: at the start of the cover traffic's next round while it runs
/// (every box asked once a round, at moments of the round drawn for it; with the news of the boxes, only
/// the boxes they announce), otherwise at a random moment of `window`. The opening and the user's «Refresh» are a
/// refresh here too (as for the mailboxes): at once, or with the cover at its round that
/// is one (its first, or the one the refresh starts: [`crate::mail::cover::Cover::refresh`]), also when the refresh
/// came while the loop was reading.
async fn next_box_turn(session: &Session, window: (std::time::Duration, std::time::Duration), turns: &mut BoxTurns) {
    let (min, max) = window;
    let cover = &session.cover;
    if std::mem::take(&mut turns.opening) {
        // The cover may not run yet (its loop starts with this one): with the setting on, its first round is awaited,
        // which downloads the news first. Bounded: a cover that never starts sends no rounds.
        if cover.enabled() {
            let _ = tokio::time::timeout(cover.round() * 2, turns.hurried.wait_for(|hurried| *hurried > 0)).await;
        }
        turns.asked.borrow_and_update();
        turns.hurried.borrow_and_update();
        return;
    }
    if cover.active() {
        turns.asked.borrow_and_update();
        if turns.hurried.has_changed().unwrap_or(false) {
            turns.hurried.borrow_and_update();
            return;
        }
        let mut rounds = cover.rounds();
        rounds.borrow_and_update();
        // Bounded: a cover that stops meanwhile sends no more rounds.
        let next = async {
            tokio::select! {
                _ = rounds.changed() => {}
                _ = turns.hurried.changed() => {}
            }
        };
        let _ = tokio::time::timeout(cover.round() * 2, next).await;
        turns.hurried.borrow_and_update();
    } else {
        if !turns.asked.has_changed().unwrap_or(false) {
            tokio::select! {
                () = tokio::time::sleep(crate::mail::random_between(min, max)) => {}
                _ = turns.asked.changed() => {}
            }
        }
        turns.asked.borrow_and_update();
    }
}

/// The cover traffic of the private boxes ([`crate::mail::cover`], experimental): runs its rounds and its pace while
/// the profile has the boxes on, and waits while they are off.
async fn cover_loop(session: Arc<Session>) {
    let mut stop = session.stop.subscribe();
    loop {
        if session.cover.enabled() {
            let (running, stopped) = watch::channel(false);
            let cover = Arc::clone(&session.cover);
            let mut run = std::pin::pin!(cover.run(stopped));
            loop {
                tokio::select! {
                    () = &mut run => break,
                    () = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
                        if !session.cover.enabled() {
                            let _ = running.send(true);
                        }
                    }
                    _ = stop.wait_for(|stopped| *stopped) => return,
                }
            }
        }
        tokio::select! {
            () = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
            _ = stop.wait_for(|stopped| *stopped) => return,
        }
    }
}

/// Logs what came of a batch's delivery, without saying which.
fn log_copy(done: std::result::Result<BatchDelivery, OutboxError>) {
    match done {
        Ok(BatchDelivery::Delivered | BatchDelivery::Gone) => {}
        Ok(BatchDelivery::Later) => log::warn!("mail: a batch of sent copies did not go; it is tried again later"),
        Ok(BatchDelivery::Split) => log::warn!("mail: a batch of sent copies was too large; it goes in smaller pieces"),
        Ok(BatchDelivery::GaveUp) => {
            log::warn!("mail: sent copies were given up; a restore will not bring those messages back")
        }
        Err(_) => log::warn!("mail: a batch of sent copies did not go (store, or no address); it waits"),
    }
}

/// On unlock: the pending restore if there is one; otherwise unfinished work (with automatic retry). Addresses still
/// waiting to be seen in the finalized state are checked again either way ([`confirm`]).
async fn resume_in_background(session: Arc<Session>) {
    session.confirm_if_waiting().await;
    if session.recovery_pending().await.unwrap_or(false) {
        let event = match session.recover(0).await {
            Ok(report) => AppEvent::Recovered { report },
            Err(e) => AppEvent::RecoverFailed { error: orch_error(e) },
        };
        (session.sink)(event);
    } else {
        session.resume_now();
        session.rediscover().await;
    }
}

/// After a finished restore, searches the chain again at the times of [`crate::recovery::SEARCH_AGAIN`]. One task per
/// opening, so never two series at once: a lock drops it, and the next opening runs the searches still ahead.
async fn searches_after_restore(session: Arc<Session>) {
    loop {
        if let Some(ago) = session.since_recovered().await {
            crate::recovery::search_again(&session.config.search_again, ago, || session.rediscover()).await;
        }
        session.recovered.notified().await;
    }
}

/// What the UI is told of an orchestrator event (`None`: nothing). The wallet sync at session open ([`wallet_at_open`],
/// under the reserved operation id `BACKGROUND_OP`, which the UI never uses) has its own events,
/// apart from the operations the UI starts: its percentage, then its end. Its other stages (a retry) are only logged.
fn app_event(event: OrchEvent) -> Option<AppEvent> {
    Some(match event {
        OrchEvent::Progress(ProgressEvent { op: BACKGROUND_OP, progress }) => match progress {
            Progress::WalletSyncing { percent } => AppEvent::WalletBackgroundSync { percent },
            _ => return None,
        },
        OrchEvent::Progress(event) => AppEvent::Progress { event },
        OrchEvent::PendingChanged => AppEvent::PendingChanged,
        OrchEvent::KeyAlarm => AppEvent::KeyAlarm,
        OrchEvent::Ended(BACKGROUND_OP) => AppEvent::WalletBackgroundSyncEnded,
        OrchEvent::Ended(_) => return None,
    })
}

/// When a session opens (unlock, a new profile or a restored one), the wallet (shielded only) syncs in the
/// background, so it is ready by the time the user pays; the UI shows its percentage. The wallet is closed afterwards.
/// Once per session: without Midnight (no contract or issuer key yet, or no sidecar) it does nothing and says nothing,
/// and it is not repeated until the next session or a wallet view.
async fn wallet_at_open(session: Arc<Session>) {
    let Ok(orch) = session.orchestrator().await else { return };
    // Shown from the start: opening the wallet is part of the wait.
    let syncing = Progress::WalletSyncing { percent: None };
    let _ = session.events.send(OrchEvent::Progress(ProgressEvent { op: BACKGROUND_OP, progress: syncing }));
    let ended = BackgroundSyncEnd(Arc::clone(&session));
    let synced = logged("wallet_at_open", BACKGROUND_OP, orch.sync_at_open()).await;
    if let Some(event) = background_wallet(&synced, session.config.test_token.as_ref())
        && !*session.stop.borrow()
    {
        (session.sink)(event);
    }
    drop(ended);
}

/// What the UI is told of a finished background sync: the balance it synced to (as the wallet view shows it), so the
/// wallet card fills in by itself. Nothing if it failed: the card keeps its button to read the wallet.
fn background_wallet(synced: &std::result::Result<WalletBalance, OrchError>, token: Option<&TestToken>) -> Option<AppEvent> {
    let balance = synced.as_ref().ok()?;
    Some(AppEvent::WalletBackgroundSynced { wallet: WalletView::build(balance, token) })
}

/// Tells the UI that the background wallet sync ended (`Ended(BACKGROUND_OP)`) when dropped: at its normal end, and
/// also if it panics, so its percentage does not stay on screen. Not when the session is closing (the task is
/// aborted then, and the UI forgets the sync on lock).
struct BackgroundSyncEnd(Arc<Session>);

impl Drop for BackgroundSyncEnd {
    fn drop(&mut self) {
        if !*self.0.stop.borrow() {
            let _ = self.0.events.send(OrchEvent::Ended(BACKGROUND_OP));
        }
    }
}

/// Marks the `resume` loop as alive while it exists: if the task is aborted (shutdown) or panics, the mark clears
/// itself. On normal exit it is cleared under the lock and disarmed.
/// `in_turn`: a turn is in progress. If a panic cuts it, its start notice (`ResumeStarted`) would be left without a
/// result and the UI would stay on "Retrying…", so one is sent (`Internal`). Not needed when the session closes (the
/// UI forgets the notice on lock), so none is sent then.
struct ResumeRunning {
    session: Arc<Session>,
    armed: bool,
    in_turn: bool,
}

impl Drop for ResumeRunning {
    fn drop(&mut self) {
        if self.armed {
            self.session.resume_state().running = false;
        }
        if self.in_turn && !*self.session.stop.borrow() {
            (self.session.sink)(AppEvent::ResumeFailed { error: OrchError::Internal });
        }
    }
}

/// `resume` loop: one turn and, if something that can resolve itself remains, another after the wait (or sooner if
/// asked via `resume_now`). With `wait_first` (started by `resume_later`) it begins with the `first` wait (the first
/// ladder step or, with our server not serving, until it answers). Ends when nothing retryable or pending remains, or
/// when the session closes.
async fn resume_loop(mut running: ResumeRunning, wait_first: bool, first: RetryHint) {
    let session = Arc::clone(&running.session);
    let mut stop = session.stop.subscribe();
    let (mut attempt, mut asked, mut skip) = (0, !wait_first, wait_first);
    let mut turn = Turn { retry: true, hint: first, ..Turn::default() };
    // Waiting for our server to answer (the previous turn found it not serving).
    let mut server_wait = false;
    // End of the current ladder step. Kept even if the loop wakes without a turn, so an operation that found the
    // server not serving while it does answer cannot postpone the turn over and over.
    let mut ladder_end: Option<tokio::time::Instant> = None;
    loop {
        if !std::mem::take(&mut skip) {
            if *stop.borrow() {
                return;
            }
            ladder_end = None;
            // A request arriving just as the wait expired counts as requested.
            if session.clear_resume_marks() {
                (attempt, asked) = (0, true);
            }
            // A requested turn, or one after a failure notice, reports even if nothing remains.
            running.in_turn = true;
            turn = session.resume_turn(asked || turn.notice, asked).await;
            running.in_turn = false;
            // The turn may have finished addresses: they wait to be seen in the finalized state.
            session.confirm_if_waiting().await;
        }
        // Prepare the wake-up before checking `requested`, so a request in between is not lost.
        let wake = session.resume_wake.notified();
        tokio::pin!(wake);
        wake.as_mut().enable();
        match session.after_turn(turn.retry, *stop.borrow()) {
            Next::Now => {
                (attempt, asked) = (0, true);
                continue;
            }
            Next::Done => {
                running.armed = false;
                return;
            }
            Next::Wait => {}
        }
        // Our server not serving: no turn (and no proof) until it answers, and as soon as it does, one turn right
        // away with the ladder reset. If it was already answering (serving badly or "busy"), the ladder applies.
        // Whatever a user operation found meanwhile counts too.
        let server_wake = session.server_wake.notified();
        tokio::pin!(server_wake);
        server_wake.as_mut().enable();
        turn.hint.server = session.take_server_marks(turn.hint.server);
        let down = turn.hint.server.any() && !session.server_answers(turn.hint.server).await;
        if std::mem::replace(&mut server_wait, down) && !down {
            (attempt, asked) = (0, false);
            continue;
        }
        let until = if down {
            tokio::time::Instant::now() + RESUME_SECOND.saturating_mul(SERVER_POLL_S)
        } else {
            let wait_s = u32::try_from(resume_wait_s(attempt, turn.hint)).unwrap_or(u32::MAX);
            *ladder_end.get_or_insert_with(|| tokio::time::Instant::now() + RESUME_SECOND.saturating_mul(wait_s))
        };
        tokio::select! {
            () = tokio::time::sleep_until(until) => {
                if down {
                    skip = true;
                } else {
                    (attempt, asked) = (attempt + 1, false);
                }
            }
            // Asking for another turn resets the ladder and stops waiting for the server.
            () = &mut wake => (attempt, asked, server_wait) = (0, true, false),
            // An operation found the server not serving: check again now (without a turn).
            () = &mut server_wake => skip = true,
            // Locked: end. Back after a lock (a revive cleared `stop`): the change is marked seen (otherwise the next
            // wait would wake at once and end the loop) and a turn runs now, as on unlock.
            _ = stop.changed() => {
                if *stop.borrow_and_update() {
                    return;
                }
                (attempt, asked, server_wait) = (0, true, false);
            }
        }
    }
}

fn check_len(text: &str, max: usize) -> Result<()> {
    if text.len() > max { Err(AppError::Core(CoreError::InvalidInput)) } else { Ok(()) }
}

impl Session {
    /// Spawns a session task. If the session is already closing nothing is spawned: `close` sets `stop` before taking
    /// `tasks` to abort them, and `stop` is checked here while holding `tasks`, so no task escapes. Finished tasks are
    /// dropped.
    /// Aborted at once on lock ([`OnLock::Abort`]).
    fn spawn(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        self.spawn_as(future, OnLock::Abort);
    }

    /// Not aborted on lock, only when the session closes ([`OnLock::Keep`]).
    fn spawn_kept(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        self.spawn_as(future, OnLock::Keep);
    }

    fn spawn_as(&self, future: impl std::future::Future<Output = ()> + Send + 'static, on_lock: OnLock) {
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if *self.stop.borrow() {
            return;
        }
        tasks.retain(|(t, _)| !t.is_finished());
        tasks.push((tokio::spawn(future), on_lock));
    }

    /// Guard for an operation named `name` (for the lock's log line): `NotUnlocked` once the session is locked.
    fn enter(&self, name: &'static str) -> Result<OpGuard<'_>> {
        let mut usage = lock_usage(&self.usage);
        if usage.closing || usage.closed {
            return Err(AppError::Core(CoreError::NotUnlocked));
        }
        usage.active.push(name);
        Ok(OpGuard { usage: &self.usage, name })
    }

    /// Has the user locked (or the session closed)? Nothing new starts then.
    fn locked(&self) -> bool {
        let usage = lock_usage(&self.usage);
        usage.closing || usage.closed
    }

    fn busy_kind(&self) -> Option<BusyKind> {
        self.orch.get().and_then(|orch| orch.busy_kind())
    }

    fn wallet_busy(&self) -> bool {
        self.orch.get().is_some_and(|orch| orch.wallet_busy())
    }

    /// What the user started still running: an operation in flight or a busy wallet. A lock's read marks
    /// ([`LockMarks`]) are not that.
    /// An operation counted for a task of a session that may be closing ([`OwnedOp`]): `None` once its close has
    /// begun.
    fn keep_open(self: &Arc<Self>, name: &'static str) -> Option<OwnedOp> {
        let mut usage = lock_usage(&self.usage);
        if usage.closed {
            return None;
        }
        usage.active.push(name);
        Some(OwnedOp(Arc::clone(self), name))
    }

    /// See [`App::unsent_pending`].
    async fn unsent_pending(&self) -> bool {
        let sending = lock_usage(&self.usage).active.iter().any(|name| SENDING_OPS.contains(name));
        if sending || self.devices.waiting_to_tell().await {
            return true;
        }
        // The copies of «Enviados» do not go up with one installation only: they are not waiting for anything.
        let copies = !self.outbox.only_installation().await;
        let waiting = move |s: &LocalStore| Ok(s.next_delivery_due()?.is_some() || (copies && !s.copy_batches()?.is_empty()));
        self.store.with(waiting).await.unwrap_or(false)
    }

    /// See [`App::send_now`]: first a mail being sent right now is stored (it was pressed a moment before closing),
    /// then the mail waits for no turn, then the copies of «Enviados» go up (also those of the mail just sent) and
    /// the other installations are told. Behind the lock screen, where the pace does not run.
    async fn send_all_now(self: &Arc<Self>) {
        let stored_by = tokio::time::Instant::now() + SEND_NOW_STORE_WAIT;
        while lock_usage(&self.usage).active.iter().any(|name| *name == "send_mail" || *name == "retry_sent")
            && tokio::time::Instant::now() < stored_by
        {
            tokio::time::sleep(SEND_NOW_POLL).await;
        }
        self.outbox.deliver_all_now(&**self).await;
        let turn = local_now();
        let batches = self.store.with(|s| s.copy_batches()).await.unwrap_or_default();
        if !batches.is_empty() {
            let targets = self.targets().await.unwrap_or_default();
            for batch in batches {
                if let Some(target) = targets.iter().find(|t| t.addr_key == batch.addr_key) {
                    backup::upload_copies(self, target, turn).await;
                }
            }
        }
        if self.devices.waiting_to_tell().await {
            self.devices.round().await;
        }
    }

    fn user_work_running(&self) -> bool {
        !lock_usage(&self.usage).active.is_empty() || self.wallet_busy()
    }

    /// Stops taking operations, unless one is in flight or the wallet is busy: then `false`, and nothing changes. Both
    /// under the usage lock, as [`Session::enter`] is.
    fn close_if_idle(&self) -> bool {
        let mut usage = lock_usage(&self.usage);
        if !usage.active.is_empty() || self.wallet_busy() {
            return false;
        }
        usage.closing = true;
        true
    }

    /// Runs `work` (a read, or work that is repeated at the next unlock) unless the user locks first: then it is
    /// dropped and answers `NotUnlocked`, so the session does not wait for it to close.
    async fn unless_locked<T>(&self, work: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        let mut stop = self.stop.subscribe();
        tokio::select! {
            result = work => result,
            _ = stop.wait_for(|stopped| *stopped) => Err(AppError::Core(CoreError::NotUnlocked)),
        }
    }

    /// The first step of a lock ([`App::lock`]), all at once: no operation gets in any more, nothing more reaches the
    /// UI, the mail round is told to stop, and the background tasks are aborted except those kept until the close
    /// ([`OnLock::Keep`]). Returns what is still running, for the log: the operations in flight and the wallet.
    fn start_closing(&self) -> Vec<&'static str> {
        let mut running = {
            let mut usage = lock_usage(&self.usage);
            usage.closing = true;
            usage.active.clone()
        };
        self.locked_at.store(local_now(), std::sync::atomic::Ordering::SeqCst);
        self.stop.send_replace(true);
        self.stop_copies();
        self.sync.interrupt();
        self.tasks.lock().unwrap_or_else(|e| e.into_inner()).retain(|(task, on_lock)| {
            if *on_lock == OnLock::Abort {
                task.abort();
            }
            *on_lock == OnLock::Keep && !task.is_finished()
        });
        match self.busy_kind() {
            Some(BusyKind::Payment) => running.push("wallet payment"),
            Some(BusyKind::WalletSync) => running.push("wallet sync"),
            Some(BusyKind::Sending) | None => {}
        }
        running.sort_unstable();
        running
    }

    /// After [`Session::start_closing`]: the read marks old enough ([`ReadMarksConfig::min_age`]) and the
    /// sent copies already scheduled, at their own moment, go up behind the lock screen ([`lock_work`], bounded by the
    /// privacy mode), and a lock left alone waits for them before it closes. With none such the task ends at once.
    /// Never an operation ([`LockMarks`]): deleting the profile, a profile switch or exit closes the session at once,
    /// abort this task, and the marks and copies wait for the next opening. They outlive that lock's stop; the close,
    /// or another lock after an unlock, stops them.
    ///
    /// [`ReadMarksConfig::min_age`]: crate::mail::read_marks::ReadMarksConfig::min_age
    fn behind_lock(self: &Arc<Self>) {
        let generation = self.sync.generation();
        let held = LockMarks::new(self);
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        // `close` marks the session closed before it takes the tasks to abort them: checked while holding them, so
        // this task is either aborted with the rest or not started at all.
        if lock_usage(&self.usage).closed {
            return;
        }
        tasks.retain(|(t, _)| !t.is_finished());
        tasks.push((tokio::spawn(lock_work(Arc::clone(self), generation, held)), OnLock::Keep));
        if self.devices.enabled() {
            let looking = LockMarks::new(self);
            tasks.push((tokio::spawn(tell_at_lock(Arc::clone(self), looking)), OnLock::Keep));
        }
        if self.outbox.paced() {
            let opened = self.opened.load(std::sync::atomic::Ordering::SeqCst);
            let op = OwnedOp::new(self, "deliver");
            tasks.push((tokio::spawn(paced_at_lock(Arc::clone(self), opened, op)), OnLock::Keep));
        }
    }

    /// The rest of a lock, in the background: once no operation is in flight and the wallet is not busy (what the user
    /// started has finished; background work was stopped by [`Session::start_closing`]), or right away if exit or a
    /// profile switch asks for it (`hurry`), the session closes as it always did ([`Session::close`]). If an unlock
    /// brought the session back first ([`Session::try_revive`]), it stops here and closes nothing. Which one wins is
    /// decided under the usage lock: the close begins (`closed`) only while the session is still locked.
    /// `opened`: the session's count of comebacks when it was locked. Locked again after coming back, that lock has a
    /// wind-down of its own, and this one ends.
    async fn wind_down(self: Arc<Self>, started: std::time::Instant, opened: u64) {
        let wallet = loop {
            let hurried = tokio::select! {
                () = tokio::time::sleep(WIND_DOWN_POLL) => None,
                wallet = self.hurried() => Some(wallet),
            };
            let mut usage = lock_usage(&self.usage);
            if !usage.closing || self.opened.load(std::sync::atomic::Ordering::SeqCst) != opened {
                log::info!("[app] unlocked again {} ms after locking: nothing closed", started.elapsed().as_millis());
                return;
            }
            let marks_left = self.marks_at_lock.load(std::sync::atomic::Ordering::SeqCst) > 0;
            let wallet_busy = self.wallet_busy();
            let capped = started.elapsed() >= if wallet_busy { LOCK_WALLET_CAP } else { LOCK_CLOSE_CAP };
            if hurried.is_some() || capped || (usage.active.is_empty() && !wallet_busy && !marks_left) {
                usage.closed = true;
                if capped && hurried.is_none() {
                    let names = usage.active.join(", ");
                    log::warn!("[app] locked {} s ago: closing now, the rest waits for the next opening ({names})", started.elapsed().as_secs());
                    break if wallet_busy { WalletClose::BySidecar } else { WalletClose::Orderly };
                }
                break hurried.unwrap_or(WalletClose::Orderly);
            }
        };
        self.close(wallet).await;
        log::info!("[app] session closed {} ms after locking", started.elapsed().as_millis());
        self.done.send_replace(true);
    }

    /// An unlock while the session winds down: brings it back unless its close has already begun. Atomic against
    /// [`Session::wind_down`] (same lock), so the session either comes back or closes, never both.
    fn try_revive(&self) -> bool {
        let mut usage = lock_usage(&self.usage);
        if usage.closed {
            return false;
        }
        usage.closing = false;
        true
    }

    /// After [`Session::try_revive`]: the session is open again, as after an unlock. What was still running goes on
    /// untouched; the UI hears from it again (`stop` cleared) and what a lock stopped starts again: the mail loop, the
    /// wallet sync of an opening, and unfinished work (or the pending restore).
    fn revive(self: &Arc<Self>) {
        self.opened.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.marks_refused.store(false, std::sync::atomic::Ordering::SeqCst);
        self.sync.ask_deletes_again();
        self.stop.send_replace(false);
        self.start_background(true);
    }

    /// What an opening starts in the background (besides the event forwarder): the mail loop, the wallet sync and, on
    /// an unlock (`resume`), unfinished work.
    fn start_background(self: &Arc<Self>, resume: bool) {
        self.spawn_kept(sync_loop(Arc::clone(self)));
        self.spawn(sent_copies_loop(Arc::clone(self)));
        self.spawn(deliveries_loop(Arc::clone(self)));
        self.spawn(boxes_loop(Arc::clone(self)));
        self.spawn(conversations_loop(Arc::clone(self)));
        self.spawn(devices_loop(Arc::clone(self)));
        self.spawn(cover_loop(Arc::clone(self)));
        self.spawn(stamps::registry_loop(Arc::clone(self)));
        self.spawn(stamps::stamps_loop(Arc::clone(self)));
        self.spawn(kem::kem_loop(Arc::clone(self)));
        if resume {
            self.spawn(resume_in_background(Arc::clone(self)));
        }
        self.spawn(searches_after_restore(Arc::clone(self)));
        self.spawn(wallet_at_open(Arc::clone(self)));
        self.spawn(Arc::clone(self).resume_upload());
    }

    /// Returns once exit or a profile switch asks to close now, with how to close the wallet.
    async fn hurried(&self) -> WalletClose {
        let mut hurry = self.hurry.subscribe();
        let asked = hurry.wait_for(Option::is_some).await;
        asked.map_or(WalletClose::Orderly, |wallet| (*wallet).unwrap_or(WalletClose::Orderly))
    }

    /// The orchestrator, started on first use (checks the sidecar). Without Midnight, `MidnightUnavailable`.
    async fn orchestrator(&self) -> Result<Arc<RealOrchestrator>> {
        if let Some(orch) = self.orch.get() {
            return Ok(Arc::clone(orch));
        }
        let _starting = self.starting.lock().await;
        if let Some(orch) = self.orch.get() {
            return Ok(Arc::clone(orch));
        }
        // Not started for a locked session (a mail round or an operation still finishing): it closes soon.
        if self.locked() {
            return Err(AppError::Core(CoreError::NotUnlocked));
        }
        let orch = Arc::new(Orchestrator::start(self.deps()?).await?);
        Ok(Arc::clone(self.orch.get_or_init(|| orch)))
    }

    /// What the orchestrator works with. A network whose contract or issuer key is not published yet (`config`) has
    /// nothing for it to work on: "no connection with the server", as with a server that is down, and Midnight is not
    /// even asked.
    fn deps(&self) -> Result<Deps<SidecarChain, HttpIssuer, HttpRelayer>> {
        let c = &self.config;
        let (Some(contract), Some(issuer_key)) = (&c.contract, c.issuer_key) else {
            return Err(AppError::Orch(OrchError::ServerUnreachable));
        };
        let wallet_dir = c.wallet_dir().to_str().ok_or(AppError::Core(CoreError::BadConfig))?.to_owned();
        Ok(Deps {
            chain: SidecarChain::new(Arc::clone(&self.sidecar)),
            issuer: HttpIssuer::new(Arc::clone(&self.transport), c.issuer.clone()),
            relayer: HttpRelayer::new(Arc::clone(&self.transport), c.relayer.clone()),
            env: Arc::new(SystemEnv),
            store: Arc::clone(&self.store),
            keys: Arc::clone(&self.keys),
            config: OrchestratorConfig {
                network: c.network.id().into(),
                contract_address: contract.clone(),
                mail_domain: c.mail_domain.clone(),
                captcha_token: c.captcha_token.clone(),
                card_token: c.card_token.clone(),
                issuer_key,
                wallet_state_dir: wallet_dir,
                retry: RetryPolicy::default(),
                pacing: c.pacing,
            },
            events: Some(self.events.clone()),
        })
    }

    /// Our addresses that mail can reach. One created with the encryption used before (`outdated`) is not among
    /// them: nothing can be sealed to it any more, and what the server may still hold for it does not open.
    async fn targets(&self) -> Result<Vec<SyncTarget>> {
        let (addresses, outdated) = self.store.with(|s| Ok((s.list_addresses()?, s.outdated_addresses()?))).await?;
        let usable = addresses.iter().filter(|a| !outdated.contains(&a.addr_key));
        Ok(usable.filter_map(|a| sync_target(&self.keys, a).ok()).collect())
    }

    /// Whether this profile was restored here with its 24 words (not created here): its sent mail from other devices
    /// is not here. Within [`RESTORING_WINDOW`] of the restore, until every mailbox of this opening has been fetched
    /// once ([`Session::mail_first`]), it is still being restored.
    pub async fn restored(&self) -> Result<views::ProfileRestore> {
        let _op = self.enter("restored")?;
        if self.store.with(|s| s.restored_at()).await?.is_none() {
            return Ok(views::ProfileRestore::NotRestored);
        }
        let opened = self.opened.load(std::sync::atomic::Ordering::SeqCst);
        let fetched = *self.mail_first.borrow() == Some(opened) && *self.boxes_first.borrow() == Some(opened);
        let recent = self.restored_recently().await;
        Ok(if recent && !fetched { views::ProfileRestore::Restoring } else { views::ProfileRestore::Restored })
    }

    /// Restored here with the 24 words less than [`RESTORING_WINDOW`] ago.
    async fn restored_recently(&self) -> bool {
        let Ok(Some(at)) = self.store.with(|s| s.restored_at()).await else { return false };
        crate::orchestrator::ports::Env::now(&SystemEnv).saturating_sub(at) < RESTORING_WINDOW
    }

    /// Restored lately and the private boxes not read whole yet in this opening ([`Session::boxes_first`]).
    async fn boxes_restoring(&self) -> bool {
        let opened = self.opened.load(std::sync::atomic::Ordering::SeqCst);
        *self.boxes_first.borrow() != Some(opened) && self.restored_recently().await
    }

    /// Every place conversations are learned from has been read in this session: the sealed list, and the profile's
    /// channel (if it is on).
    fn box_sources_read(&self) -> bool {
        self.list_tried.load(std::sync::atomic::Ordering::SeqCst)
            && (!self.devices.enabled() || self.devices.first_read())
    }

    /// The profile's privacy mode ([`crate::mail::privacy`]).
    pub fn privacy_mode(&self) -> Result<PrivacyMode> {
        let _op = self.enter("privacy_mode")?;
        Ok(self.privacy.mode())
    }

    /// Switches the profile's privacy mode, in one store transaction: the mode is kept, what waits is drawn again under
    /// the new numbers (`LocalStore::switch_privacy_mode`), and the session's draws follow ([`Privacy::set`]). All of
    /// it under the mode's guard ([`Privacy::guard`]): two switches at once, or a copy's moment drawn meanwhile, never
    /// leave the store and the session apart. Nothing is sent because of the switch. Already in `mode`: nothing
    /// changes.
    pub async fn set_privacy_mode(&self, mode: PrivacyMode) -> Result<()> {
        use crate::mail::privacy::{pulled_mark_at, switched_copy_due};
        use crate::mail::random_between;
        let _op = self.enter("set_privacy_mode")?;
        let _switching = self.privacy.guard().await;
        let timings = self.privacy.timings_of(mode);
        let (now, marks_now) = (local_now(), mark_now());
        let switch = move |s: &LocalStore| {
            let mut copy_due = |due| switched_copy_due(mode, &timings.sent_copies, due, now, random_between);
            let mut pull = |at| pulled_mark_at(timings.copy_mark_delay_max, at, marks_now, random_between);
            let mark_at: Option<&mut dyn FnMut(i64) -> i64> = (mode == PrivacyMode::Private).then_some(&mut pull);
            let redraw = crate::store::Redraw { copy_due: &mut copy_due, now, mark_at, marks_now };
            s.switch_privacy_mode(mode, redraw)
        };
        self.store.with(switch).await?;
        self.privacy.set(mode);
        Ok(())
    }

    /// The tests only: the boxes off (or on again) in this session, to see the mail as it went without them. The app
    /// keeps them always on.
    #[cfg(test)]
    pub fn set_private_boxes(&self, on: bool) {
        self.channels.set_enabled(on);
        self.devices.set_enabled(on);
        self.cover.set_enabled(on);
        self.copies.wake.notify_one();
    }

    /// Whether the fake writes of the cover traffic are on for this profile (experimental;
    /// [`crate::mail::cover`]).
    pub async fn cover_writes(&self) -> Result<bool> {
        let _op = self.enter("cover_writes")?;
        Ok(self.store.with(|s| s.cover_writes()).await?)
    }

    /// Turns them on or off. The real writes keep their pace either way.
    pub async fn set_cover_writes(&self, on: bool) -> Result<()> {
        let _op = self.enter("set_cover_writes")?;
        self.store.with(move |s| s.set_cover_writes(on)).await?;
        self.cover.set_fakes(on);
        Ok(())
    }

    async fn recovery_pending(&self) -> Result<bool> {
        Ok(self.store.with(|s| s.get_meta(RECOVERY_PENDING)).await?.is_some_and(|v| !v.is_empty()))
    }

    /// Plan and addresses wait for the restore to finish.
    async fn require_recovered(&self) -> Result<()> {
        if self.recovery_pending().await? { Err(AppError::Core(CoreError::RecoveryPending)) } else { Ok(()) }
    }

    /// The user's "Refresh": every address is fetched soon, each at its own moment of the next few seconds and one by
    /// one ([`crate::mail::schedule`]), never all at once.
    pub fn sync_now(&self) {
        self.refresh.store(true, std::sync::atomic::Ordering::SeqCst);
        self.wake.notify_one();
        // The private boxes too: their news at once, and the boxes they announce soon
        // ([`crate::mail::cover::Cover::refresh`]).
        self.cover.refresh();
    }

    /// The addresses changed (one created, named, resumed or restored): the mail loop reads them again, and a new one
    /// gets its own first moment. Nothing is brought forward.
    fn addresses_changed(&self) {
        self.wake.notify_one();
        self.kem_wake.notify_one();
    }

    /// Closes the session for good: sync stopped (capped), every task aborted, and the orchestrator shut down (the
    /// wallet closed) unless the sidecar closes it ([`WalletClose::BySidecar`]). The keys go with the last reference.
    async fn close(&self, wallet: WalletClose) {
        {
            let mut usage = lock_usage(&self.usage);
            (usage.closing, usage.closed) = (true, true);
        }
        self.stop.send_replace(true);
        self.stop_copies();
        let _ = tokio::time::timeout(SYNC_STOP_WAIT, self.sync.stop()).await;
        let tasks: Vec<_> = std::mem::take(&mut *self.tasks.lock().unwrap_or_else(|e| e.into_inner()));
        // Anything unfinished was saved before each external call and resumes on unlock.
        tasks.iter().for_each(|(task, _)| task.abort());
        if let Some(orch) = self.orch.get()
            && wallet == WalletClose::Orderly
        {
            let _ = tokio::time::timeout(SHUTDOWN_WAIT, orch.shutdown()).await;
        }
    }

    // ---------- Restore ----------

    /// Rebuilds from the chain. A lock drops it (`NotUnlocked`): the "restore pending" mark stays until a scan
    /// completes, so the next unlock starts it again. Once done, the UI reads plan and addresses again, and the chain
    /// is searched again a little later ([`searches_after_restore`]).
    pub async fn recover(&self, op: u64) -> Result<RecoveryReport> {
        let _op = self.enter("recover")?;
        let report = self
            .unless_locked(async {
                let orch = self.orchestrator().await?;
                let report = logged("recover", op, orch.recover()).await?;
                let now = local_now().to_string();
                self.store
                    .with(move |s| {
                        s.set_meta(RECOVERED_AT, now.as_bytes()).and_then(|()| s.set_meta(RECOVERY_PENDING, b""))
                    })
                    .await?;
                Ok(report)
            })
            .await?;
        self.addresses_changed();
        self.recovered.notify_one();
        (self.sink)(AppEvent::AddressesChanged);
        Ok(report)
    }

    /// How long ago the last restore here finished ([`RECOVERED_AT`]; a clock set back since then counts as just now).
    async fn since_recovered(&self) -> Option<std::time::Duration> {
        let at = self.store.with(|s| s.get_meta(RECOVERED_AT)).await.ok()??;
        let at: i64 = std::str::from_utf8(&at).ok()?.parse().ok()?;
        Some(std::time::Duration::from_secs(u64::try_from(local_now().saturating_sub(at)).unwrap_or(0)))
    }

    /// On unlock, and a little after a restore, looks on the chain for what this computer does not know of this
    /// profile: the plan and the addresses created on another computer with the same 24 words. The same scan as a
    /// restore (idempotent, and searched locally on the whole contract state: no lookup leaves the app), quiet: only
    /// logged, under [`BACKGROUND_OP`] (the UI shows none of its progress). What is new is announced, also if the scan
    /// failed halfway; if there is a new mailbox without a readable name, the UI also asks for it as after a restore.
    async fn rediscover(&self) {
        let count = |s: &crate::store::LocalStore| {
            let leaves = s.list_bonos()?.iter().filter(|b| b.status == BonoStatus::Included).count();
            Ok((s.list_addresses()?.len(), leaves))
        };
        let Ok(before) = self.store.with(count).await else { return };
        let found = self
            .unless_locked(async {
                let orch = self.orchestrator().await?;
                Ok(logged("rediscover", BACKGROUND_OP, orch.recover()).await?)
            })
            .await;
        let Ok(after) = self.store.with(count).await else { return };
        if after == before || *self.stop.borrow() {
            return;
        }
        let (addresses, leaves) = (after.0.saturating_sub(before.0), after.1.saturating_sub(before.1));
        log::info!("[accounts] found on the chain: {addresses} address(es) and {leaves} plan(s) of this profile");
        self.addresses_changed();
        (self.sink)(AppEvent::AddressesChanged);
        if let Ok(report) = found
            && addresses > 0
            && !report.needs_name.is_empty()
        {
            (self.sink)(AppEvent::Recovered { report });
        }
    }

    // ---------- Plan and addresses ----------

    pub async fn plan(&self) -> Result<PlanView> {
        let _op = self.enter("plan")?;
        let (bonos, addresses, abandoned) =
            self.store.with(|s| Ok((s.list_bonos()?, s.list_addresses()?, s.list_abandoned_addresses()?))).await?;
        // The registry's period as last read for the send stamps (kept in the store for the next opening).
        let read = self.stamps.checkpoint().map(|c| c.period);
        let kept = self.store.with(|s| s.get_meta(crate::stamp::PERIOD_KEY)).await?;
        let kept = kept.and_then(|v| <[u8; 4]>::try_from(v.as_slice()).ok()).map(u32::from_le_bytes);
        let period = read.or(kept).unwrap_or(0);
        Ok(PlanView::build(&bonos, &addresses, &abandoned, period))
    }

    pub async fn price(&self) -> Result<String> {
        let _op = self.enter("price")?;
        self.unless_locked(async { Ok(self.orchestrator().await?.current_price().await?) }).await
    }

    pub async fn free_plan(&self, op: u64) -> Result<BonoInfo> {
        let _op = self.enter("free_plan")?;
        self.require_recovered().await?;
        let orch = self.orchestrator().await?;
        Ok(logged("free_plan", op, orch.request_free_plan()).await?)
    }

    pub async fn pay_fiat(&self, op: u64) -> Result<BonoInfo> {
        let _op = self.enter("pay_fiat")?;
        self.require_recovered().await?;
        let orch = self.orchestrator().await?;
        Ok(logged("pay_fiat", op, orch.pay_fiat()).await?)
    }

    pub async fn pay_shielded(&self, amount: String, op: u64) -> Result<BonoInfo> {
        check_len(&amount, MAX_AMOUNT_CHARS)?;
        let _op = self.enter("pay_shielded")?;
        self.require_recovered().await?;
        let orch = self.orchestrator().await?;
        Ok(logged("pay_shielded", op, orch.pay_shielded(&amount)).await?)
    }

    /// The payment wallet (opens, syncs and closes; may be slow the first time): the shielded token it holds. A
    /// read: a lock drops it.
    pub async fn wallet(&self, op: u64) -> Result<WalletView> {
        let _op = self.enter("wallet")?;
        let balance = self
            .unless_locked(async { Ok(logged("wallet", op, self.orchestrator().await?.wallet_balance()).await?) })
            .await?;
        Ok(WalletView::build(&balance, self.config.test_token.as_ref()))
    }

    /// TestToken faucet (test networks only): mints `FAUCET_AMOUNT` per press, whatever the price. The mint is sealed
    /// by the wallet and its fee paid by the relayer's payer, like the purchase.
    pub async fn faucet(&self, op: u64) -> Result<()> {
        let _op = self.enter("faucet")?;
        let token = self.config.test_token.clone().ok_or(AppError::Core(CoreError::NoTestToken))?;
        let orch = self.orchestrator().await?;
        Ok(logged("faucet", op, orch.faucet(&token.address, FAUCET_AMOUNT)).await?)
    }

    pub async fn addresses(&self) -> Result<Vec<AddressView>> {
        let _op = self.enter("addresses")?;
        let (addresses, outdated) = self.store.with(|s| Ok((s.list_addresses()?, s.outdated_addresses()?))).await?;
        let view = |a: &crate::store::Address| AddressView { outdated: outdated.contains(&a.addr_key), ..AddressView::from(a) };
        Ok(addresses.iter().map(view).collect())
    }

    /// Abandons one of our addresses (`addr_key` in hex, as in [`AddressView`]): only a local mark, the chain and
    /// server are untouched. Irreversible from the app. Already abandoned: no-op. Malformed: `InvalidInput`; not one
    /// of ours: `NotFound`. Notifies the UI only if something changed.
    pub async fn abandon_address(&self, addr_key: String) -> Result<()> {
        check_len(&addr_key, 2 * 32)?;
        let _op = self.enter("abandon_address")?;
        let mut key = [0u8; 32];
        hex::decode_to_slice(&addr_key, &mut key).map_err(|_| CoreError::InvalidInput)?;
        let now = crate::orchestrator::ports::Env::now(&SystemEnv);
        let changed = match self.store.with(move |s| s.abandon_address(&key, now)).await {
            Err(crate::store::StoreError::NotFound) => return Err(AppError::Core(CoreError::NotFound)),
            other => other?,
        };
        if changed {
            (self.sink)(AppEvent::AddressesChanged);
        }
        Ok(())
    }

    pub async fn check_name(&self, name: String) -> Result<NameCheck> {
        check_len(&name, MAX_NAME_BYTES)?;
        let _op = self.enter("check_name")?;
        self.unless_locked(async { Ok(self.orchestrator().await?.check_name(&name).await?) }).await
    }

    pub async fn create_mailbox(&self, name: String, op: u64) -> Result<AddressView> {
        check_len(&name, MAX_NAME_BYTES)?;
        let _op = self.enter("create_mailbox")?;
        self.require_recovered().await?;
        let orch = self.orchestrator().await?;
        let view = logged("create_mailbox", op, orch.create_mailbox(&name)).await?;
        self.addresses_changed();
        Ok(view)
    }

    pub async fn create_alias(&self, op: u64) -> Result<AddressView> {
        let _op = self.enter("create_alias")?;
        self.require_recovered().await?;
        let orch = self.orchestrator().await?;
        let view = logged("create_alias", op, orch.create_alias()).await?;
        self.addresses_changed();
        Ok(view)
    }

    /// Name for a restored mailbox without a readable name (`needsName`). For an abandoned address: `NotFound` (the
    /// app no longer tracks it).
    pub async fn provide_name(&self, slot: SlotId, name: String, op: u64) -> Result<AddressView> {
        check_len(&name, MAX_NAME_BYTES)?;
        let _op = self.enter("provide_name")?;
        let key = crate::store::SlotKey::from(slot);
        // If the slot's address is marked abandoned in the store, answer `NotFound` without reaching the
        // orchestrator: nothing is requested from the network, nothing is written, and the given name is dropped. A
        // slot without `addr_key` (no name yet) is not abandoned and goes ahead. The check and `orch.provide_name`
        // are separate steps, so an abandon arriving in between is not stopped by this guard.
        let abandoned = self
            .store
            .with(move |s| match s.get_slot(key)?.and_then(|slot| slot.addr_key) {
                Some(addr_key) => s.is_address_abandoned(&addr_key),
                None => Ok(false),
            })
            .await?;
        if abandoned {
            return Err(AppError::Core(CoreError::NotFound));
        }
        let orch = self.orchestrator().await?;
        let view = logged("provide_name", op, orch.provide_name(slot, &name)).await?;
        self.addresses_changed();
        Ok(view)
    }

    // ---------- User actions after an error ----------

    fn resume_state(&self) -> std::sync::MutexGuard<'_, ResumeLoop> {
        self.resuming.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// At the start of a turn, earlier requests and notices are handled by it. Returns whether there was a request.
    fn clear_resume_marks(&self) -> bool {
        let mut state = self.resume_state();
        state.later = false;
        std::mem::take(&mut state.requested)
    }

    /// After a turn, with the loop mark held: another one now (requested), wait, or finish (clearing the mark).
    fn after_turn(&self, retry: bool, stopped: bool) -> Next {
        let mut state = self.resume_state();
        if state.requested && !stopped {
            return Next::Now;
        }
        if retry || state.later {
            return Next::Wait;
        }
        state.running = false;
        Next::Done
    }

    /// One loop turn. With nothing unfinished (or the restore pending) Midnight is not started; with `announce`, an
    /// empty report clears the UI notice. With `asked` (user request or fresh unlock) stopped slots are handled too.
    /// Every turn with a result first sends `ResumeStarted`, so "Retry now" stays busy until then.
    async fn resume_turn(&self, announce: bool, asked: bool) -> Turn {
        if self.has_pending_work().await {
            (self.sink)(AppEvent::ResumeStarted);
            return self.resume_once(asked).await;
        }
        if announce {
            (self.sink)(AppEvent::ResumeStarted);
            (self.sink)(AppEvent::Resumed { report: ResumeReport::default() });
        }
        Turn::default()
    }

    /// One `resume` turn, with its event.
    async fn resume_once(&self, asked: bool) -> Turn {
        let result = match self.orchestrator().await {
            Ok(orch) if asked => orch.resume().await.map_err(AppError::from),
            Ok(orch) => orch.resume_background().await.map_err(AppError::from),
            Err(e) => Err(e),
        };
        match result {
            Ok(report) => {
                self.addresses_changed();
                let notice = report.bonos_error.is_some() || !report.failed.is_empty();
                let turn = Turn { retry: report.needs_retry(), hint: report.retry, notice };
                (self.sink)(AppEvent::Resumed { report });
                turn
            }
            Err(e) => {
                let error = orch_error(e);
                (self.sink)(AppEvent::ResumeFailed { error });
                Turn { retry: error.may_clear_by_itself(), hint: RetryHint::default(), notice: true }
            }
        }
    }

    /// Resumes unfinished work now ("Retry now" button; also on unlock). If the retry loop is alive it is advanced and
    /// its ladder reset; otherwise it is started. The result arrives as an event (`resumed`/`resumeFailed`; with
    /// nothing pending, an empty `resumed`).
    pub fn resume_now(self: &Arc<Self>) {
        self.start_resume_loop(false, RetryHint::default(), |state| state.requested = true);
        // With no loop waiting this wakes nobody; if there is one, it has seen `requested` or will on waking.
        self.resume_wake.notify_waiters();
    }

    /// A user operation left something unfinished: let the automatic retry look at it in due course. If the loop is
    /// not alive it is started in waiting mode (first ladder step); if it is, it is neither advanced nor reset, but it
    /// will not end without another turn.
    pub fn resume_later(self: &Arc<Self>) {
        self.start_resume_loop(true, RetryHint::default(), |state| state.later = true);
    }

    /// Like [`Session::resume_later`], after a failure because our server was not serving: if the loop is not alive,
    /// it starts by waiting for the relayer to answer instead of the first ladder step.
    fn resume_when_server_answers(self: &Arc<Self>) {
        let relayer = ServerParts { relayer: true, issuer: false };
        let first = RetryHint { server: relayer, ..RetryHint::default() };
        self.start_resume_loop(true, first, |state| {
            state.later = true;
            state.server = relayer;
        });
        // If the loop is alive and waiting on its ladder step, make it check the server now.
        self.server_wake.notify_waiters();
    }

    /// The turn's server parts plus those flagged by a user operation (clearing the flags).
    fn take_server_marks(&self, parts: ServerParts) -> ServerParts {
        let marked = std::mem::take(&mut self.resume_state().server);
        ServerParts { relayer: parts.relayer || marked.relayer, issuer: parts.issuer || marked.issuer }
    }

    /// Do the parts of our server in `parts` answer? Same check as [`App::server_health`].
    async fn server_answers(&self, parts: ServerParts) -> bool {
        let (t, c) = (&self.transport, &self.config);
        let (relayer, issuer) = tokio::join!(
            async { !parts.relayer || t.answers(&c.relayer, RELAYER_PING, SERVER_PING_WAIT).await },
            async { !parts.issuer || t.answers(&c.issuer, ISSUER_PING, SERVER_PING_WAIT).await },
        );
        relayer && issuer
    }

    /// Starts the loop if it is not alive; if it is, `if_running` updates its state (under the lock, so the loop
    /// cannot end in between without seeing it). With the session locked, nothing.
    fn start_resume_loop(self: &Arc<Self>, wait_first: bool, first: RetryHint, if_running: impl FnOnce(&mut ResumeLoop)) {
        if self.locked() {
            return;
        }
        let mut state = self.resume_state();
        if state.running {
            return if_running(&mut state);
        }
        state.running = true;
        drop(state);
        // If `spawn` does not start it (session closing), the guard is dropped here and clears the mark. A lock does
        // not abort it: it ends at its next check of `stop`. Only a bono check it is running (it holds the payment
        // lock) is waited for. The rest of a turn (driving addresses) is aborted when the session closes.
        let running = ResumeRunning { session: Arc::clone(self), armed: true, in_turn: false };
        self.spawn_kept(resume_loop(running, wait_first, first));
    }

    /// After a user address operation: if it ended with a failure that may resolve itself and may leave the slot
    /// unfinished, schedule a waiting retry ([`Session::resume_later`]). `busy` leaves nothing. If it
    /// created an address, check in the background that it reaches the finalized state ([`confirm`]).
    pub fn retry_later_if_needed<T>(self: &Arc<Self>, result: &Result<T>) {
        if result.is_ok() {
            self.confirm_later();
        }
        if let Err(AppError::Orch(error)) = result
            && error.may_clear_by_itself()
            && !matches!(error, OrchError::Busy)
        {
            if error.server_down() { self.resume_when_server_answers() } else { self.resume_later() }
        }
    }

    /// After a payment that did not finish: if a purchase remains in the journal or a leaf has an unexpired receipt,
    /// schedule a waiting retry. A 429 or an Issuer `busy` leaves nothing like that.
    pub async fn retry_later_if_payment_pending<T>(self: &Arc<Self>, result: &Result<T>) {
        if result.is_err()
            && let Some(orch) = self.orch.get()
            && orch.payment_pending().await.unwrap_or(false)
        {
            self.resume_later();
        }
    }

    /// Is there anything `resume` can pick up? Unfinished slots, requested leaves or purchases in the journal. Not
    /// while the restore is pending (`recover` handles that).
    async fn has_pending_work(&self) -> bool {
        if self.recovery_pending().await.unwrap_or(true) {
            return false;
        }
        let work = self
            .store
            .with(|s| {
                let slots = !s.slots_by_status(SlotStatus::Reserving)?.is_empty();
                let bonos = s.list_bonos()?.iter().any(|b| b.status == BonoStatus::Requested);
                Ok(slots || bonos || !s.list_journal()?.is_empty())
            })
            .await;
        // If the store cannot be read, let `resume` report it.
        work.unwrap_or(true)
    }

    /// Unfinished mailboxes and aliases, to resume or abandon them.
    pub async fn pending_slots(&self) -> Result<Vec<PendingSlot>> {
        let _op = self.enter("pending_slots")?;
        self.unless_locked(async { Ok(self.orchestrator().await?.pending_slots().await?) }).await
    }

    /// After a persistent `staleState`.
    pub async fn retry_stale(&self) -> Result<()> {
        let _op = self.enter("retry_stale")?;
        Ok(self.orchestrator().await?.retry_stale().await?)
    }

    /// After `attemptsExhausted`: resumes the paused slot.
    pub async fn resume_paused_slot(&self, slot: SlotId, op: u64) -> Result<AddressView> {
        let _op = self.enter("resume_paused_slot")?;
        self.require_recovered().await?;
        let orch = self.orchestrator().await?;
        let view = logged("resume_paused_slot", op, orch.resume_paused_slot(slot)).await?;
        self.addresses_changed();
        Ok(view)
    }

    /// Abandons a half-reserved mailbox or alias (e.g. to pick another name).
    pub async fn abandon_slot(&self, slot: SlotId) -> Result<()> {
        let _op = self.enter("abandon_slot")?;
        Ok(self.orchestrator().await?.abandon_slot(slot).await?)
    }

    /// Abandons a requested leaf that was never issued (to pay another way).
    pub async fn forget_pending_bono(&self, n: u32, k: u32) -> Result<()> {
        let _op = self.enter("forget_pending_bono")?;
        Ok(self.orchestrator().await?.forget_pending_bono(n, k).await?)
    }

    // ---------- Mail ----------

    pub async fn messages(&self, query: MessageQuery) -> Result<Vec<MessageView>> {
        let filter = query.filter()?;
        let _op = self.enter("messages")?;
        let list = self.store.with(move |s| s.list_messages(&filter)).await?;
        Ok(list.iter().map(MessageView::from).collect())
    }

    /// Opens a message: parses it with the read circuit breaker and, if it had been stored without fields and now
    /// parses fine, saves them (see the `mail::parser` contract).
    pub async fn message(&self, id: i64) -> Result<MessageDetail> {
        let _op = self.enter("message")?;
        let detail = self
            .store
            .with(move |s| {
                let Some(message) = s.get_message(id)? else { return Ok(None) };
                let parsed = parse_once(s, Breaker::Read, &id.to_be_bytes(), &message.raw)?;
                if let Some(p) = &parsed
                    && message.summary.parsed == Default::default()
                {
                    s.set_parsed(id, &p.fields())?;
                }
                Ok(Some(MessageDetail::build(&message.summary, parsed)))
            })
            .await?;
        detail.ok_or(AppError::Core(CoreError::NotFound))
    }

    pub async fn set_flags(&self, id: i64, flags: FlagsInput) -> Result<()> {
        let _op = self.enter("set_flags")?;
        let exists = self.store.with(move |s| s.get_message(id).map(|m| m.is_some())).await?;
        if !exists {
            return Err(AppError::Core(CoreError::NotFound));
        }
        self.store.with(move |s| s.set_flags(id, &flags.into())).await?;
        self.devices.record_flags(vec![id], flags.is_read, flags.deleted, (flags.starred, flags.archived)).await;
        Ok(())
    }

    /// Applies the same flags to several messages (Inbox or Archive selection), all or none. More than
    /// [`MAX_BULK_IDS`]: `InvalidInput`; any missing: `NotFound` (and nothing changes).
    pub async fn set_flags_many(&self, ids: Vec<i64>, flags: FlagsInput) -> Result<()> {
        let _op = self.enter("set_flags_many")?;
        if ids.len() > MAX_BULK_IDS {
            return Err(AppError::Core(CoreError::InvalidInput));
        }
        let marked = ids.clone();
        match self.store.with(move |s| s.set_flags_many(&ids, &flags.into())).await {
            Err(crate::store::StoreError::NotFound) => Err(AppError::Core(CoreError::NotFound)),
            other => {
                other?;
                self.devices.record_flags(marked, flags.is_read, flags.deleted, (flags.starred, flags.archived)).await;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
