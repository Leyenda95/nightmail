//! Cover traffic and fixed-shape queries for the private boxes (behind the experimental setting
//! «Casilleros privados»; the server's half is `NIGHTMAIL_ROUNDS=on`: `apps/server/src/mailbox/rounds.ts` and
//! `apps/server/src/api/sink.ts`).
//!
//! Without this, what an installation asks of the boxes follows what its user does: a box written a few seconds after
//! a mail is sent or a message marked read, and every conversation's next box asked together once a minute, so
//! that the boxes asked together again and again can be grouped as one person's. With it, every private box
//! request of the session goes through [`Cover`]:
//!
//! - **Writes at a steady pace.** One write moment after another, at random gaps with no memory (exponential around
//!   [`CoverConfig::write_mean`], 20 seconds). A real box write waits for the next moment ([`Cover::write`]); a moment
//!   with nothing waiting sends a fake one instead: the smallest envelope's length of random bytes, to the server's sink
//!   (a reserved name the server drops without a trace), half of them as an envelope delivery and half as a box
//!   write, with a fake stamp header as long as the real ones as often as real writes carry one. On the wire (Tor) a
//!   fake write and a real one look the same: same size, same requests (the proof of work asked first and really done
//!   when there is no stamp, a group of keys asked as often, as late after its moment), same answer, a Tor path of its own. The server tells them apart: this hides activity from whoever watches
//!   the user's connection; from the server, what hides it is the pace (a real write goes at the next moment, not when
//!   the user acted) and that the writes are anonymous.
//! - **Reads of a fixed shape.** Rounds of [`CoverConfig::round`] (5 minutes, while the server has no rounds), each with
//!   exactly [`CoverConfig::reads_per_round`] requests (16) at moments drawn independently in its first nine tenths. A
//!   real read or collect ([`Cover::read`], [`Cover::collect`]) takes one of the round's free moments at random; the
//!   moments nobody took read a decoy: a random box id, asked like any other on its own circuit. A decoy is read once
//!   every round for a while and then dropped, as a real box is asked until it is written: a decoy that was not needed
//!   in a round is dropped then, and any decoy ends at random after [`CoverConfig::decoy_life`] rounds on average.
//!   One id is asked at most once a round (a second request waits for the next one), so a real id is never asked
//!   more often than a decoy. Real requests beyond the round's moments wait for the next round, in order.
//! - **The loops ask once a round.** While this runs, the conversations' and the profile's loops
//!   ([`crate::mail::channels`], [`crate::mail::devices`]) ask at the start of each round ([`Cover::rounds`]) instead
//!   of every 45–90 seconds, and the conversations ask all their channels at once: their requests fall at independent
//!   random moments of the round, with the decoys, instead of one after another.
//! - **A refresh is a round now** (the opening and «Actualizar» ask at once, as for
//!   the mailboxes). The first round of a run is one, and so is a round the user asks for ([`Cover::refresh`], with
//!   the news only: without them the rounds keep their fixed shape). Its list is downloaded at once and its reads take
//!   their moments in [`Cover::with_refresh_spread`] (the mailboxes' 2 to 15 s) instead of what is left of the round.
//!
//! The price, measured by `what_the_cover_costs_in_data` on the requests a server saw and reckoned at the defaults'
//! rates, a day and an installation with the app open (HTTP bytes; in Tor cells, without building circuits, in
//! brackets). A fake write every 20 seconds: some 37 MB up and 0.9 MB down (41 MB; a fake write is 7.7 to 9.6 KB, as
//! often as not with a stamp header). 16 fixed reads every 5 minutes, on a server without the news: 0.7 MB up and 0.9
//! MB down (4.7 MB). The news instead of them, the file of every round of the server's (30 seconds by default) and a
//! list an hour: 0.3 MB up, and down 25 MB on a quiet server (28 MB) to 73 MB on one at its cap of boxes (77 MB). So
//! with the news and the fake writes off, 25 to 73 MB down and next to nothing up; a box received adds nothing to it,
//! unless it is older than the files kept: then its group, 83.5 KB. And what goes through boxes is slower: a real
//! write waits 20 seconds on average for its moment, then for its round to close, and is read a few seconds later
//! (with the server's rounds of 30 seconds, a reply in a conversation is reckoned to arrive some 40 seconds after it
//! was sent, and what Tor takes; with no rounds on the server, 5 to 10 minutes).
//!
//! A server without the sink (an older one, or `NIGHTMAIL_ROUNDS=off`) answers the fake writes 404: they stop for the
//! session, while the pace and the shape of the reads go on. With the setting off nothing of this runs and every box
//! request goes at once, as before. Tombstones would go at once in any case (nothing sends any now).
//!
//! **The rounds and the news** change these things:
//!
//! - **The round is the server's.** `/v1/time` tells how long its rounds are; this one's are as long, within
//!   [`CoverConfig::round_bounds`], and [`CoverConfig::round`] if the server does not say. Asked when the cover starts,
//!   every [`CoverConfig::recheck`] and when the computer slept.
//! - **With the news of the boxes, no fixed reads and no decoys.** Each round begins by downloading the file of the
//!   server's round that has just closed ([`super::box_news`]: its boxes whole, the same bytes for everybody), and any
//!   missed before it. While the server has the news, a round has no moments and no decoy is asked. **What a file holds
//!   is read from it** ([`Cover::kept`]) and asks for nothing: every installation makes the same downloads, with mail
//!   or without, and neither whoever watches the connection nor the server sees that something came. The recent
//!   tranche of the news is downloaded at the opening, at a refresh, once every [`CoverConfig::recheck`] and whenever
//!   the files do not continue what is held.
//! - **An announced box that is in no file kept** (written while this installation was closed, or in a round without a
//!   file) is not asked for by its id either: the news say which group of 20 it is in, in a way only its reader can
//!   tell, and the group is downloaded whole ([`Cover::read_listed`]), once a round however many of its boxes are
//!   wanted, at a moment of its own drawn in what is left of the round, so that the boxes of one person are not asked
//!   together. A group that cannot be had is not replaced by a read by id: it is asked again the next round. Those
//!   reads are not padded: whoever watches the connection sees one more download, of a group's length (83.5 KB). So
//!   are the reads the news cannot answer for, once each. A server without the news (`404`) is asked again every
//!   [`CoverConfig::recheck`], and until then everything above stays as it was.
//! - **A round without its news reads nothing**. If the download fails, or a server that had the news
//!   says it has none ([`Cover::expect_news`]), no box is read that round, announced or not ([`Cover::news_down`]: a
//!   read is refused, not sent), and the round keeps the shape of one with nothing to read. Asking box by box instead
//!   would show the server every conversation's next box, and whoever runs it can make a download fail.
//! - **Nor does a round whose file could not be downloaded** (a timeout, a `5xx`, a circuit cut): with the list in its
//!   place, only who received something would ask for a group. The next round asks for that file again, with its own,
//!   and what came is read from them. Only after [`FILE_TRIES`] rounds in a row, so that one file cannot stop the
//!   mail, or when the files do not continue what is held (a round the server says it has no file of, one of another
//!   run, too many missed), does the list say what came, and it is read by its groups. Whoever runs the server can
//!   still cause that.
//! - **With the news, the rounds begin when the server's close**: 1 to 5 seconds later ([`CoverConfig::after_close`],
//!   drawn each time), by the server's clock ([`super::round_clock`]). The phase of the downloads is the same for every
//!   installation, so it tells none from another; the price is that all of them ask in the same few seconds, and that
//!   whoever watches a connection knows when to expect it. A server that tells one installation another time gives it
//!   a phase of its own until it hears the right one (that module's header). Without the news, or until the server's
//!   time is known, each round lasts between half and one and a half times its length ([`round_length`]), so an
//!   installation is not followed by the phase of its requests.
//! - **The fake writes have a setting of their own**, off unless set ([`Cover::set_fakes`]): the real writes keep
//!   their pace either way. Off, a moment with nothing waiting sends nothing, so whoever watches the connection sees
//!   a write go out only when the user (or the app for them: a receipt, what the profile's installations tell each
//!   other) had something to write, some 20 seconds late, and how many boxes it took. What they cost is measured by
//!   `what_the_cover_costs_in_data`.
//! - **Envelopes to public mailboxes wait for the same moments** ([`Cover::turn`], `super::send::paced`): first
//!   contacts, mail too long for the boxes or to someone without them, and the copies of sent mail. Their size is
//!   still seen: a fake write looks like a box or the smallest envelope, never like a large one. Mail (and its boxes)
//!   takes the moments first; what is not mail (the profile's installations telling each other, the batches of sent
//!   copies, the receipts) waits behind it, but never more than [`BACKGROUND_PASSED_AT_MOST`] moments in a row
//!   ([`Cover::background_turn`]). The moments themselves do not change.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use super::box_news::{Coverage, Followed, News, Place, Refreshed};
use super::client::{BoxAnswer, MailError, MailboxClient};
use super::{random_below, random_between};
use crate::boxes::{Found, Group, ReadCap};
use crate::crypto::{fill_random, random_bytes};
use crate::stamp::Stamp;
use crate::transport::{HttpResponse, OwnPath, TransportError};

/// The pace of the writes and the shape of the reads. Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverConfig {
    /// A round of reads while the server does not say how long its own are (a server with `NIGHTMAIL_ROUNDS=off`,
    /// so without the news either): 5 minutes, since every round asks 16 fixed reads.
    pub round: Duration,
    /// The shortest and the longest round taken from the server's word: a server cannot make this app ask every few
    /// seconds, nor stop it from asking.
    pub round_bounds: (Duration, Duration),
    /// How often the server is asked again how long its rounds are and what time it is, and for the news of the boxes
    /// it did not have; and at least how often the recent tranche is downloaded besides the files of the rounds. No
    /// more than an hour: the tranche always goes back that far, so nothing of what the files left out is missed.
    pub recheck: Duration,
    /// How long after a round of the server closes its file is downloaded, drawn each time.
    pub after_close: (Duration, Duration),
    /// The wait before asking again for the file of the round just closed, when it was not there yet.
    pub late_file: (Duration, Duration),
    /// Requests in every round, real ones and decoys.
    pub reads_per_round: usize,
    /// Mean gap between two write moments.
    pub write_mean: Duration,
    /// Mean number of rounds a decoy is asked for.
    pub decoy_life: u32,
}

impl Default for CoverConfig {
    fn default() -> Self {
        Self {
            round: Duration::from_secs(300),
            round_bounds: (Duration::from_secs(30), Duration::from_secs(3600)),
            recheck: Duration::from_secs(3600),
            after_close: (Duration::from_secs(1), Duration::from_secs(5)),
            late_file: (Duration::from_secs(2), Duration::from_secs(3)),
            reads_per_round: 16,
            write_mean: Duration::from_secs(20),
            decoy_life: 24,
        }
    }
}

/// The moments of a round fall in this part of it (nine tenths): the rest leaves the loops time to ask again before
/// the next round begins.
const SPAN: (u32, u32) = (9, 10);
/// A write gap is kept within this many times (a twentieth, five) the mean: no burst, no long silence (1 to 100 s with
/// the default 20 s).
const GAP_BOUNDS: (u32, u32) = (20, 5);
/// The length of a stamp header before a real one was seen (a proved stamp is about this long).
const DEFAULT_STAMP_HEADER: usize = 7_900;

/// A real request waiting for its moment.
enum Op {
    Read { id: [u8; 32], reply: oneshot::Sender<Result<BoxAnswer, MailError>> },
    Collect { id: [u8; 32], secret: [u8; 32], reply: oneshot::Sender<Result<bool, MailError>> },
}

impl Op {
    fn id(&self) -> [u8; 32] {
        match self {
            Self::Read { id, .. } | Self::Collect { id, .. } => *id,
        }
    }

    /// Whoever asked has given up (its session closed): nothing to do.
    fn abandoned(&self) -> bool {
        match self {
            Self::Read { reply, .. } => reply.is_closed(),
            Self::Collect { reply, .. } => reply.is_closed(),
        }
    }
}

/// A write moment given by the pace ([`Cover::turn`]), for one request. Kept too long before it is used (the writer
/// waited for another one's boxes), it is no longer a moment of the pace and another is asked for, with the same
/// priority ([`Turn::background`]).
#[derive(Debug, Default)]
pub struct Turn {
    at: Option<Instant>,
    /// How long it waited for its moment.
    waited: Duration,
    /// Not mail: it lets mail go first ([`Cover::background_turn`]).
    background: bool,
}

/// See [`Turn`]. Longer than what comes between a moment and its request: looking the recipient up, a stamp.
const TURN_LASTS: Duration = Duration::from_secs(30);

impl Turn {
    /// None yet, for something that is not mail: the moment it asks for lets mail go first.
    pub fn background() -> Self {
        Self { background: true, ..Self::default() }
    }

    /// The pace gave it. `false`: it was not running, or stopped meanwhile.
    pub fn granted(&self) -> bool {
        self.at.is_some()
    }

    /// Whether it can still be used.
    pub fn fresh(&self) -> bool {
        self.at.is_some_and(|at| at.elapsed() < TURN_LASTS)
    }

    /// Whether it lets mail go first ([`Cover::background_turn`]).
    pub fn is_background(&self) -> bool {
        self.background
    }

    /// How long it waited for its moment (for the log).
    pub fn waited(&self) -> Duration {
        self.waited
    }

    /// How long ago its moment was: how late the request it goes with is ([`Cover::seen`]).
    pub fn late(&self) -> Duration {
        self.at.map_or(Duration::ZERO, |at| at.elapsed())
    }
}

/// How many moments in a row mail may take while something that is not mail waits ([`Cover::background_turn`]):
/// then the latter goes, so it never waits for ever behind a long queue of mail.
pub const BACKGROUND_PASSED_AT_MOST: u32 = 2;

/// Who waits for a write moment: mail (with its boxes) first, then the rest, which mail passes at most
/// [`BACKGROUND_PASSED_AT_MOST`] times in a row.
#[derive(Default)]
struct Writers {
    mail: VecDeque<oneshot::Sender<()>>,
    background: VecDeque<oneshot::Sender<()>>,
    /// Moments taken by mail since something that is not mail began to wait at the head of its queue.
    passed: u32,
}

impl Writers {
    fn clear(&mut self) {
        *self = Self::default();
    }

    /// Who takes this moment (`None`: nobody waits).
    fn next(&mut self) -> Option<oneshot::Sender<()>> {
        self.mail.retain(|go| !go.is_closed());
        self.background.retain(|go| !go.is_closed());
        if self.background.is_empty() {
            self.passed = 0;
            return self.mail.pop_front();
        }
        if self.mail.is_empty() || self.passed >= BACKGROUND_PASSED_AT_MOST {
            self.passed = 0;
            return self.background.pop_front();
        }
        self.passed += 1;
        self.mail.pop_front()
    }
}

struct Slot {
    at: Instant,
    op: Option<Op>,
    done: bool,
}

struct Decoy {
    id: [u8; 32],
    /// Asked in the current round.
    read: bool,
}

#[derive(Default)]
struct Reads {
    slots: Vec<Slot>,
    /// Ids with a real request in the current round.
    used: HashSet<[u8; 32]>,
    /// Real requests for a later round, in order.
    waiting: VecDeque<Op>,
    decoys: Vec<Decoy>,
}

/// How real writes look, so the fake ones look the same.
#[derive(Default)]
struct Shape {
    stamped: u64,
    plain: u64,
    stamp_header: usize,
    /// How long after their moments the last real writes went: what is made when the moment comes
    /// (the recipient looked up, the stamp, the sealing) takes a while, and a fake write waits as long as one of them.
    late: VecDeque<Duration>,
    /// Real writes that asked for a recipient's key first, and the last such request (`bits=<n>&prefix=<hex>`).
    lookups: u64,
    lookup: Option<String>,
}

/// How many of the last real writes a fake one is shaped after ([`Shape::late`], [`Pauses`]).
const REMEMBERED: usize = 8;

/// One of `kept` at random; nothing kept, no time at all.
fn one_of(kept: &VecDeque<Duration>) -> Duration {
    if kept.is_empty() {
        return Duration::ZERO;
    }
    kept[usize::try_from(random_below(kept.len() as u64)).unwrap_or(0)]
}

fn remember(kept: &mut VecDeque<Duration>, one: Duration) {
    if kept.len() == REMEMBERED {
        kept.pop_front();
    }
    kept.push_back(one);
}

/// A request for a group of keys like `real` (`bits=<n>&prefix=<hex>`), for another group: a prefix of as many bits,
/// at random. `None` if `real` is not such a request.
fn like_lookup(real: &str) -> Option<String> {
    let (bits, prefix) = real.strip_prefix("bits=")?.split_once("&prefix=")?;
    let bits: usize = bits.parse().ok()?;
    let mut bytes = vec![0u8; prefix.len() / 2];
    if bits > bytes.len() * 8 {
        return None;
    }
    fill_random(&mut bytes);
    for (at, byte) in bytes.iter_mut().enumerate() {
        let kept = bits.saturating_sub(at * 8).min(8);
        *byte = if kept == 0 { 0 } else { *byte & (0xff << (8 - kept)) };
    }
    Some(format!("bits={bits}&prefix={}", hex::encode(bytes)))
}

/// What went out, for tests and measures.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CoverCounts {
    pub real_reads: u64,
    pub decoy_reads: u64,
    pub real_writes: u64,
    pub fake_writes: u64,
    /// Of `real_reads`, the downloads of groups of boxes.
    pub group_reads: u64,
    /// Boxes found in the files of the rounds: no request.
    pub kept_reads: u64,
}

#[derive(Default)]
struct Counters {
    kept_reads: AtomicU64,
    group_reads: AtomicU64,
    real_reads: AtomicU64,
    decoy_reads: AtomicU64,
    real_writes: AtomicU64,
    fake_writes: AtomicU64,
}

/// The cover traffic of an open profile.
pub struct Cover {
    /// A client without cover: what the requests go through once their moment comes.
    raw: MailboxClient,
    config: CoverConfig,
    enabled: AtomicBool,
    /// [`Self::run`] is running: only then are requests held for a moment.
    running: AtomicBool,
    /// The server answered a fake write 404: it has no sink.
    sink_missing: AtomicBool,
    /// The setting of the fake writes (off unless set).
    fakes: AtomicBool,
    /// The length of a round now, in milliseconds: the server's, or the configured one.
    round_ms: AtomicU64,
    /// The news of the boxes, and whether the server has them (then the rounds have no moments and no decoys).
    news: News,
    with_news: AtomicBool,
    /// This server had the news of the boxes once: in this session, or as an earlier one kept ([`Self::expect_news`]).
    had_news: AtomicBool,
    /// The news could not be had this round (or the server says it has none where it had them): no box is read
    /// until they are back ([`Self::news_down`]).
    news_down: AtomicBool,
    /// See [`Pauses`].
    /// The groups of boxes asked for since the news were last downloaded, each downloaded once ([`Self::group`]).
    groups: Mutex<HashMap<u32, Arc<Asked>>>,
    /// Until when the reads of this round are spread.
    span_end: Mutex<Option<Instant>>,
    reads: Mutex<Reads>,
    writers: Mutex<Writers>,
    shape: Mutex<Shape>,
    rounds: watch::Sender<u64>,
    /// Each time the user asks to refresh ([`Self::refresh`]), running or not: the loops that do not wait for the
    /// rounds go at once.
    asked: watch::Sender<u64>,
    /// A refresh asked while this runs and not yet started as a round of its own ([`Self::read_rounds`]).
    refresh_asked: AtomicBool,
    refresh_wake: tokio::sync::Notify,
    /// Each round that is a refresh (the first of a run, as an opening is one, or one the user asked for): the loops
    /// that wait for the rounds go at once, and so do the reads already waiting for their moment.
    hurried: watch::Sender<u64>,
    /// The current round is a refresh: with the news, its reads go within [`Self::refresh_spread`].
    hurrying: AtomicBool,
    /// The window a read takes its moment in during a refresh: the one a refresh gives the mailboxes
    /// (`ScheduleConfig::collect_min`/`collect_max`, 2 to 15 s), never longer than the round's own.
    refresh_spread: (Duration, Duration),
    counters: Counters,
}

/// A group of boxes asked for this round: what its one download came to, once it has.
type Asked = tokio::sync::OnceCell<Result<Arc<Group>, MailError>>;

/// [`Cover::refresh_spread`] unless the session gives the mailboxes' own ([`Cover::with_refresh_spread`]).
pub const REFRESH_SPREAD: (Duration, Duration) = (Duration::from_secs(2), Duration::from_secs(15));

/// A wait that ends this long after its moment was not waited through: the computer slept (on some
/// systems the clock the moments are counted on goes on while it does). Everything that waited would then go at
/// once; instead it is taken as an opening, and each request draws a new moment.
const OVERSLEPT: Duration = Duration::from_secs(10);

/// How long a round lasts when the server's are `round` long: between half and one and a half times that, drawn for
/// each. The mean is the server's; no installation keeps a phase.
pub fn round_length(round: Duration) -> Duration {
    random_between(round / 2, round * 3 / 2)
}

/// How many times more the file of the round just closed is asked for when it is not there yet.
const LATE_TRIES: usize = 2;

/// Turns in a row whose file could not be downloaded before the list is taken instead: the mail waits two rounds more
/// at most. Each one leaves another file to catch up on, and the turn after two of them needs three: of the
/// [`super::box_news::MAX_FILES`] (5) one turn asks for, that leaves two for turns longer than a round (the server
/// keeps 20).
const FILE_TRIES: u32 = 3;

/// What a read is answered while the news of the boxes cannot be had ([`Cover::news_down`]): nothing was asked, and
/// it is for the next round.
fn news_down_answer(round: Duration) -> MailError {
    MailError::Busy { retry_after: round.as_secs().max(1) }
}

/// Diagnosis: when a written box was first read here (a box is written once). Nothing of its id.
fn read_something(found: &Found) {
    if let Found::Record(record) = found {
        log::info!("boxes: read a box with something in it ({} bytes)", record.len());
    }
}

/// A uniform number in (0, 1].
fn unit() -> f64 {
    const SCALE: u64 = 1 << 53;
    #[allow(clippy::cast_precision_loss)]
    let drawn = (random_below(SCALE) + 1) as f64 / SCALE as f64;
    drawn
}

/// An exponential gap around `mean`, kept within [`GAP_BOUNDS`].
fn gap(mean: Duration) -> Duration {
    let drawn = mean.mul_f64(-unit().ln());
    drawn.clamp(mean / GAP_BOUNDS.0, mean * GAP_BOUNDS.1)
}

/// `length` characters of base64url, as a stamp header is written.
fn fake_header(length: usize) -> String {
    let mut bytes = vec![0u8; length.div_ceil(4) * 3];
    fill_random(&mut bytes);
    let mut text = URL_SAFE_NO_PAD.encode(bytes);
    text.truncate(length);
    text
}

/// Sets `running` back and lets every held request go (its caller then sends it at once) when [`Cover::run`] ends.
struct Stopped<'a>(&'a Cover);

impl Drop for Stopped<'_> {
    fn drop(&mut self) {
        let cover = self.0;
        let mut reads = cover.reads.lock().unwrap_or_else(|e| e.into_inner());
        let mut writers = cover.writers.lock().unwrap_or_else(|e| e.into_inner());
        cover.running.store(false, Ordering::SeqCst);
        *reads = Reads { decoys: std::mem::take(&mut reads.decoys), ..Reads::default() };
        writers.clear();
        // What the news said is not kept for a later run: it starts at the tranche it downloads then. That the server
        // had them is ([`Cover::had_news`]).
        cover.with_news.store(false, Ordering::SeqCst);
        cover.news_down.store(false, Ordering::SeqCst);
        cover.groups.lock().unwrap_or_else(|e| e.into_inner()).clear();
        cover.news.forget_files();
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl Cover {
    pub fn new(raw: MailboxClient, config: CoverConfig, enabled: bool) -> Self {
        Self {
            raw,
            config,
            enabled: AtomicBool::new(enabled),
            running: AtomicBool::new(false),
            sink_missing: AtomicBool::new(false),
            fakes: AtomicBool::new(false),
            round_ms: AtomicU64::new(millis(config.round)),
            news: News::default(),
            with_news: AtomicBool::new(false),
            had_news: AtomicBool::new(false),
            news_down: AtomicBool::new(false),
            groups: Mutex::default(),
            span_end: Mutex::default(),
            reads: Mutex::default(),
            writers: Mutex::default(),
            shape: Mutex::default(),
            rounds: watch::channel(0).0,
            asked: watch::channel(0).0,
            refresh_asked: AtomicBool::new(false),
            refresh_wake: tokio::sync::Notify::new(),
            hurried: watch::channel(0).0,
            hurrying: AtomicBool::new(false),
            refresh_spread: REFRESH_SPREAD,
            counters: Counters::default(),
        }
    }

    /// The window of a refresh's reads ([`Self::refresh_spread`]): the session gives the one of the mailboxes.
    #[must_use]
    pub fn with_refresh_spread(mut self, spread: (Duration, Duration)) -> Self {
        self.refresh_spread = spread;
        self
    }

    /// The user asked to refresh (or the profile was opened): with the news of the boxes, a round starts now, its
    /// list downloaded at once (unless a download is in progress, which then counts as this one) and its reads within
    /// [`Self::refresh_spread`] instead of what is left of the round; the reads already waiting come forward into that
    /// window too. Without the news the round keeps its fixed shape and nothing moves. Asked again before the round
    /// starts, it is still one round: never a burst.
    pub fn refresh(&self) {
        self.asked.send_modify(|asked| *asked += 1);
        self.refresh_asked.store(true, Ordering::SeqCst);
        self.refresh_wake.notify_waiters();
    }

    /// Changes at each refresh the user asks for ([`Self::refresh`]), running or not.
    pub fn refreshes(&self) -> watch::Receiver<u64> {
        self.asked.subscribe()
    }

    /// Changes as each round that is a refresh begins: the first of a run, and those the user asked for.
    pub fn hurried(&self) -> watch::Receiver<u64> {
        self.hurried.subscribe()
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::SeqCst);
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// Whether box requests are shaped now: the setting on and [`Self::run`] running.
    pub fn active(&self) -> bool {
        self.enabled() && self.running.load(Ordering::SeqCst)
    }

    pub fn config(&self) -> &CoverConfig {
        &self.config
    }

    /// Turns the fake writes on or off (their own setting; the real writes keep their pace either way).
    pub fn set_fakes(&self, on: bool) {
        self.fakes.store(on, Ordering::SeqCst);
    }

    pub fn fakes(&self) -> bool {
        self.fakes.load(Ordering::SeqCst)
    }

    /// How long a round is now: the server's if it said so, within the bounds.
    pub fn round(&self) -> Duration {
        Duration::from_millis(self.round_ms.load(Ordering::SeqCst))
    }

    /// Whether the server has the news of the boxes, as last asked: the rounds then have no moments and no decoys.
    pub fn with_news(&self) -> bool {
        self.with_news.load(Ordering::SeqCst)
    }

    /// This server had the news of the boxes in an earlier session (the session kept it): from the first round on,
    /// a `404` to them is not «it has none» but a round without them ([`Self::news_down`]).
    pub fn expect_news(&self) {
        self.had_news.store(true, Ordering::SeqCst);
    }

    /// Whether this server has had the news of the boxes, now or before ([`Self::expect_news`]): for the session to
    /// keep.
    pub fn had_news(&self) -> bool {
        self.had_news.load(Ordering::SeqCst)
    }

    /// Whether the news of the boxes cannot be had now, while this runs: the last download failed (the list's, or a
    /// round's file), a day needed to go back failed, or a server that had them answers that it has none. No box is
    /// read meanwhile
    /// ([`Self::read`] refuses), neither the announced ones nor box by box: whoever runs the server could otherwise
    /// make an installation ask for the next box of every conversation by failing one download.
    pub fn news_down(&self) -> bool {
        self.news_down.load(Ordering::SeqCst) && self.running.load(Ordering::SeqCst)
    }

    /// The rounds have the shape of the news': no fixed moments and no decoys.
    fn newsy(&self) -> bool {
        self.with_news() || self.news_down()
    }

    /// The news of the boxes this session holds, back to `need` if the server's days allow
    /// ([`News::coverage`]). `None`: the server has none, or they could not be had this round ([`Self::news_down`]
    /// tells which: then nothing is to be read).
    pub async fn coverage(&self, need: u64) -> Option<Arc<Coverage>> {
        if !self.active() || !self.with_news() || self.news_down() {
            return None;
        }
        match self.news.coverage(&self.raw, need).await {
            Ok(held) => held,
            // A day that failed: until the next round nothing is read, as when the recent tranche fails.
            Err(_) => {
                self.news_down.store(true, Ordering::SeqCst);
                None
            }
        }
    }

    /// The news of the boxes as this session holds them now, for whoever writes ([`News::held`]): nothing is asked of
    /// the server and no download is waited for. `None` as [`Self::coverage`].
    pub fn listed(&self) -> Option<Arc<Coverage>> {
        if !self.active() || !self.with_news() || self.news_down() {
            return None;
        }
        self.news.held()
    }

    /// [`Self::coverage`] with the recent tranche downloaded now, on the circuit `on`, instead of at the next round:
    /// for the profile's channel while the user looks at their devices, which would otherwise ask for
    /// the channel's next box every two seconds. The download is the same bytes for everybody and names no box; what
    /// the server sees is that somebody takes the list every few seconds for a while. `None` as [`Self::coverage`]: a
    /// download that failed leaves the news down until the next one, and nothing is read meanwhile.
    pub async fn coverage_now(&self, need: u64, on: &OwnPath) -> Option<Arc<Coverage>> {
        if !self.active() || !self.with_news() {
            return None;
        }
        self.learn_news_on(on).await;
        self.coverage(need).await
    }

    /// With the news, a request waits for a moment of its own in what is left of the round's span (a tenth of a
    /// round at least): the boxes of one reader are not asked together, nor right after the list is downloaded.
    /// `false`: there are no news, and the request takes one of the round's fixed moments.
    /// During a refresh the window is [`Self::refresh_spread`] (never longer than the round's own), and a refresh that
    /// begins while a read waits brings its moment forward into that window: still a moment of its own for each read.
    async fn spread(&self) -> bool {
        if !self.newsy() || !self.running.load(Ordering::SeqCst) {
            return false;
        }
        let mut hurried = self.hurried.subscribe();
        hurried.borrow_and_update();
        let end = *self.span_end.lock().unwrap_or_else(|e| e.into_inner());
        let left = end.map_or(Duration::ZERO, |end| end.saturating_duration_since(Instant::now()));
        let longest = left.max(self.round() / SPAN.1);
        let hurrying = self.hurrying.load(Ordering::SeqCst);
        let window = if hurrying { self.hurried_window(longest) } else { (Duration::ZERO, longest) };
        let mut at = Instant::now() + random_between(window.0, window.1);
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(at) => {
                    if at.elapsed() < OVERSLEPT {
                        break;
                    }
                    // The computer slept through the moment, and through everybody else's: a new one, as at an
                    // opening, instead of all of them going now.
                    let (min, max) = self.hurried_window(longest);
                    at = Instant::now() + random_between(min, max);
                }
                Ok(()) = hurried.changed() => {
                    let (min, max) = self.hurried_window(longest);
                    at = at.min(Instant::now() + random_between(min, max));
                }
            }
        }
        true
    }

    /// [`Self::refresh_spread`], no longer than `longest` (the round's own window).
    fn hurried_window(&self, longest: Duration) -> (Duration, Duration) {
        let (min, max) = self.refresh_spread;
        (min.min(longest), max.min(longest))
    }

    /// The number of the current round, changed as each one begins.
    pub fn rounds(&self) -> watch::Receiver<u64> {
        self.rounds.subscribe()
    }

    pub fn counts(&self) -> CoverCounts {
        let c = &self.counters;
        CoverCounts {
            real_reads: c.real_reads.load(Ordering::SeqCst),
            decoy_reads: c.decoy_reads.load(Ordering::SeqCst),
            real_writes: c.real_writes.load(Ordering::SeqCst),
            fake_writes: c.fake_writes.load(Ordering::SeqCst),
            group_reads: c.group_reads.load(Ordering::SeqCst),
            kept_reads: c.kept_reads.load(Ordering::SeqCst),
        }
    }

    /// Whether the server turned out to have no sink.
    pub fn sink_missing(&self) -> bool {
        self.sink_missing.load(Ordering::SeqCst)
    }

    /// Puts a real request in a free moment of this round, or in the queue for the next ones. Dropped (its caller
    /// then goes at once) when nothing runs.
    fn submit(&self, op: Op) {
        let now = Instant::now();
        let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
        if !self.running.load(Ordering::SeqCst) {
            return;
        }
        let id = op.id();
        if !reads.used.contains(&id) {
            let free: Vec<usize> = (0..reads.slots.len())
                .filter(|&i| {
                    let slot = &reads.slots[i];
                    slot.op.is_none() && !slot.done && slot.at > now
                })
                .collect();
            if !free.is_empty() {
                let at = free[usize::try_from(random_below(free.len() as u64)).unwrap_or(0)];
                reads.used.insert(id);
                reads.slots[at].op = Some(op);
                return;
            }
        }
        reads.waiting.push_back(op);
    }

    /// `GET /v1/boxes/<id>` at a moment of the round ([`MailboxClient::box_read`] while this runs).
    ///
    /// Refused, with nothing asked of the server, while the news of the boxes cannot be had ([`Self::news_down`]).
    pub async fn read(&self, id: &[u8; 32]) -> Result<BoxAnswer, MailError> {
        if self.news_down() {
            return Err(news_down_answer(self.round()));
        }
        if self.spread().await {
            // The news may have failed while it waited for its moment.
            if self.news_down() {
                return Err(news_down_answer(self.round()));
            }
            self.counters.real_reads.fetch_add(1, Ordering::SeqCst);
            return self.raw.box_read_now(id).await;
        }
        let (reply, answer) = oneshot::channel();
        self.submit(Op::Read { id: *id, reply });
        match answer.await {
            Ok(answer) => answer,
            Err(_) if self.news_down() => Err(news_down_answer(self.round())),
            Err(_) => self.raw.box_read_now(id).await,
        }
    }

    /// The box at `cap`'s position as the file of its round has it, if that file is one of the last
    /// ([`News::find`]): nothing is asked of the server, so nothing shows that something came.
    pub fn kept(&self, cap: &ReadCap) -> Option<Found> {
        let found = self.news.find(cap).filter(|_| !self.news_down())?;
        self.counters.kept_reads.fetch_add(1, Ordering::SeqCst);
        read_something(&found);
        Some(found)
    }

    /// The box at `cap`'s position, which `news` list: at once from the file of its round ([`Self::kept`]), or by its
    /// group ([`MailboxClient::box_read_listed`]). The whole group is asked for, at a moment of its own, and what it
    /// holds for this box is taken out of it here: the request names the group, never the box. Whatever fails, nothing
    /// is asked by id: the error stands until the next round. A box whose tag is listed and that its group does not
    /// hold has expired meanwhile.
    ///
    /// `early`: a box listed before its round is in no group yet ([`Place::Early`]); `true` reads it by its id (a
    /// step of a pairing), `false` leaves it for its round, as one not listed.
    pub async fn read_listed(&self, news: &Coverage, cap: &ReadCap, early: bool) -> Result<BoxAnswer, MailError> {
        let id = cap.box_id();
        let place = news.place(&id);
        if let (Some(_), Some(found)) = (place, self.kept(cap)) {
            return Ok(found.into());
        }
        let group = match place {
            None => return Ok(BoxAnswer::Absent),
            Some(Place::Early) if early => return self.read(&id).await,
            Some(Place::Early) => return Ok(BoxAnswer::Absent),
            Some(Place::Group(group)) => group,
        };
        let found = cap.find_in(&*self.group(group).await?);
        read_something(&found);
        Ok(found.into())
    }

    /// The group `group` of boxes, downloaded once however many of its boxes are wanted this round: whoever asks
    /// while it is on its way, or after, shares the one download. What it came to stands until the round's news
    /// are downloaded ([`Self::learn_news_on`]): an error too, so that a group that failed is asked again next
    /// round and not at once, and never box by box.
    async fn group(&self, group: u32) -> Result<Arc<Group>, MailError> {
        let asked = {
            let mut groups = self.groups.lock().unwrap_or_else(|e| e.into_inner());
            Arc::clone(groups.entry(group).or_default())
        };
        let download = || async {
            if self.news_down() {
                return Err(news_down_answer(self.round()));
            }
            // A moment of its own, as for a box: the groups one reader wants are not asked together.
            if !self.spread().await || self.news_down() {
                return Err(news_down_answer(self.round()));
            }
            self.counters.real_reads.fetch_add(1, Ordering::SeqCst);
            self.counters.group_reads.fetch_add(1, Ordering::SeqCst);
            self.raw.box_group_now(group).await.map(Arc::new)
        };
        asked.get_or_init(download).await.clone()
    }

    /// `POST /v1/boxes/<id>/collect` at a moment of the round ([`MailboxClient::box_collect`] while this runs).
    pub async fn collect(&self, id: &[u8; 32], secret: &[u8; 32]) -> Result<bool, MailError> {
        if self.spread().await {
            self.counters.real_reads.fetch_add(1, Ordering::SeqCst);
            return self.raw.box_collect_now(id, secret).await;
        }
        let (reply, answer) = oneshot::channel();
        self.submit(Op::Collect { id: *id, secret: *secret, reply });
        match answer.await {
            Ok(answer) => answer,
            Err(_) => self.raw.box_collect_now(id, secret).await,
        }
    }

    /// `POST /v1/boxes/<id>` at the next write moment ([`MailboxClient::box_write`] while this runs).
    pub async fn write(
        &self,
        id: &[u8; 32],
        record: bytes::Bytes,
        stamp: Option<&Stamp>,
    ) -> Result<HttpResponse, TransportError> {
        // Only the profile's own channel writes this way (mail takes its moments in the outbox): it lets mail go
        // first. Not granted when nothing runs: the write goes at once.
        let turn = self.background_turn().await;
        self.seen(stamp, turn.late());
        self.raw.box_write_now(id, record, stamp).await
    }

    /// A real write (a box's or an envelope's) goes with `stamp` or without one, `late` after its moment: the fake
    /// ones do the same.
    pub fn seen(&self, stamp: Option<&Stamp>, late: Duration) {
        let mut shape = self.shape.lock().unwrap_or_else(|e| e.into_inner());
        match stamp {
            Some(stamp) => {
                shape.stamped += 1;
                shape.stamp_header = stamp.header().len();
            }
            None => shape.plain += 1,
        }
        remember(&mut shape.late, late);
    }

    /// A real write asked the server for a recipient's key first (`query`: `bits=<n>&prefix=<hex>`, a first
    /// contact): as often, a fake one asks for a group like it.
    pub fn looked_up(&self, query: &str) {
        let mut shape = self.shape.lock().unwrap_or_else(|e| e.into_inner());
        shape.lookups += 1;
        shape.lookup = Some(query.to_owned());
    }

    /// The next write moment for mail: a box's write or an envelope to a public mailbox, in the order
    /// asked, ahead of what is not mail ([`Self::background_turn`]). It says when a request begins, not how long it
    /// takes: a large envelope still going up stops no moment. Not granted, at once, when nothing runs or when it
    /// stops.
    pub async fn turn(&self) -> Turn {
        self.turn_as(false).await
    }

    /// The next write moment for what is not mail: what the profile's installations tell each other, the batches of
    /// sent copies, the receipts. Mail asked for later still goes first, but at most [`BACKGROUND_PASSED_AT_MOST`]
    /// times in a row. Seen from outside nothing changes: the same moments, one request each.
    pub async fn background_turn(&self) -> Turn {
        self.turn_as(true).await
    }

    async fn turn_as(&self, background: bool) -> Turn {
        let (go, moment) = oneshot::channel();
        {
            let mut writers = self.writers.lock().unwrap_or_else(|e| e.into_inner());
            // Nothing runs: `go` goes now, so the moment is not granted, at once (kept alive here it would never come).
            match (self.running.load(Ordering::SeqCst), background) {
                (true, true) => writers.background.push_back(go),
                (true, false) => writers.mail.push_back(go),
                (false, _) => drop(go),
            }
        }
        let asked = Instant::now();
        let at = moment.await.is_ok().then(Instant::now);
        Turn { at, waited: asked.elapsed(), background }
    }

    /// Runs the rounds of reads and the pace of writes until `stop` says so (the session locks or closes). Held
    /// requests then go at once.
    pub async fn run(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        {
            let _reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
            self.running.store(true, Ordering::SeqCst);
        }
        let _stopped = Stopped(&self);
        tokio::select! {
            () = self.read_rounds() => {}
            () = self.write_pace() => {}
            _ = stop.wait_for(|stopped| *stopped) => {}
        }
    }

    /// Draws a round's moments, ends the decoys that are done and gives the waiting requests their moments.
    fn open_round(&self, start: Instant, round: Duration) {
        let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
        let life = u64::from(self.config.decoy_life.max(1));
        reads.decoys.retain(|decoy| decoy.read && random_below(life) != 0);
        for decoy in &mut reads.decoys {
            decoy.read = false;
        }
        let span = round * SPAN.0 / SPAN.1;
        let mut slots: Vec<Slot> = (0..self.config.reads_per_round)
            .map(|_| Slot { at: start + random_between(Duration::ZERO, span), op: None, done: false })
            .collect();
        slots.sort_by_key(|slot| slot.at);
        reads.slots = slots;
        reads.used.clear();
        let mut later = VecDeque::new();
        while let Some(op) = reads.waiting.pop_front() {
            if op.abandoned() {
                continue;
            }
            let id = op.id();
            let free: Vec<usize> = (0..reads.slots.len()).filter(|&i| reads.slots[i].op.is_none()).collect();
            if reads.used.contains(&id) || free.is_empty() {
                later.push_back(op);
                continue;
            }
            let at = free[usize::try_from(random_below(free.len() as u64)).unwrap_or(0)];
            reads.used.insert(id);
            reads.slots[at].op = Some(op);
        }
        reads.waiting = later;
    }

    /// A decoy for a moment nobody took: one not yet asked this round, or a new one.
    fn decoy(&self) -> [u8; 32] {
        let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
        let unread: Vec<usize> = (0..reads.decoys.len()).filter(|&i| !reads.decoys[i].read).collect();
        let at = if unread.is_empty() {
            reads.decoys.push(Decoy { id: random_bytes(), read: false });
            reads.decoys.len() - 1
        } else {
            unread[usize::try_from(random_below(unread.len() as u64)).unwrap_or(0)]
        };
        reads.decoys[at].read = true;
        reads.decoys[at].id
    }

    /// Asks the server how long its rounds are and what time it is; what it says is taken within the bounds, and the
    /// configured length if it says nothing. Rounds shorter than the bounds are looked at several together, so that
    /// this app's still end with one of the server's; longer ones are not followed by their files. An answer that did
    /// not come changes nothing (`false`: it is asked again next round).
    async fn learn_round(&self) -> bool {
        let (shortest, longest) = self.config.round_bounds;
        let Ok((time, told)) = self.raw.server_rounds().await else { return false };
        let followed = told.filter(|told| !told.is_zero() && *told <= longest);
        let round = match (followed, told) {
            (Some(told), _) => millis(told) * millis(shortest).div_ceil(millis(told)).max(1),
            (None, Some(told)) => millis(told.clamp(shortest, longest.max(shortest))),
            (None, None) => millis(self.config.round),
        };
        self.news.clock.set_length(followed.map(|told| told.as_secs()));
        self.news.clock.heard(time);
        self.round_ms.store(round, Ordering::SeqCst);
        true
    }

    /// Downloads the files of the rounds closed since the last one had ([`News::follow`]). `wait`: the one that has
    /// just closed is asked for again if it is not there yet, and one that never comes ends the chain.
    async fn follow(&self, wait: bool) -> Followed {
        for tried in 0..=LATE_TRIES {
            match self.news.follow(&self.raw).await {
                Followed::Late if wait && tried < LATE_TRIES => {
                    let (min, max) = self.config.late_file;
                    tokio::time::sleep(random_between(min, max)).await;
                }
                Followed::Late if wait => {}
                came => return came,
            }
        }
        self.news.unfollow();
        Followed::Cut
    }

    /// A turn of the news: the files of the rounds, and the recent tranche too when they do not say it all, when it is
    /// a refresh (`hurry`) or when none was downloaded for nearly [`CoverConfig::recheck`] (`listed`: the last one).
    /// The tranche repeats whole hours, so it brings whatever the files may have left out.
    ///
    /// A file that could not be downloaded leaves the turn without news, a refresh too, and the next one asks for it
    /// again: read by the list, what it held would be asked for by whoever received something and by nobody else.
    /// After [`FILE_TRIES`] in a row (`failed`: how many so far) the list is taken, and the files go on from it.
    async fn turn_of_news(&self, hurry: bool, listed: &mut Option<Instant>, failed: &mut u32) -> bool {
        let came = self.follow(!hurry).await;
        *failed = if came == Followed::Failed { *failed + 1 } else { 0 };
        if *failed >= FILE_TRIES {
            self.news.unfollow();
            *failed = 0;
        } else if came == Followed::Failed {
            return self.took_news(Refreshed::Failed);
        }
        let followed = came == Followed::Here;
        // As many rounds early as turns may go by without it: the next one, and those whose file fails.
        let due = listed.is_none_or(|at| at.elapsed() + (FILE_TRIES + 1) * self.round() >= self.config.recheck);
        if followed && !hurry && !due {
            return self.took_news(Refreshed::Here);
        }
        let refreshed = self.news.refresh(&self.raw).await;
        if refreshed == Refreshed::Here {
            *listed = Some(Instant::now());
        }
        // The files said what came: a tranche that failed besides is asked for again the next round.
        self.took_news(if followed && refreshed == Refreshed::Failed { Refreshed::Here } else { refreshed })
    }

    /// Downloads the recent tranche of the news, on the circuit `on`. `true`: the server has none, and never had (as
    /// far as this installation knows): the rounds keep their fixed shape, and it is asked again every [`CoverConfig::recheck`].
    ///
    /// A download that failed, or a `404` from a server that had them, is neither: this round nothing is read
    /// ([`Self::news_down`]), and the next one asks again. A server that had the news and has dropped them for good
    /// is one this app no longer reads boxes from: it is said in the log, and not worked around, since a `404` is as
    /// easy to send as any other answer.
    async fn learn_news_on(&self, on: &OwnPath) -> bool {
        let refreshed = self.news.refresh_on(&self.raw, Some(on)).await;
        self.took_news(refreshed)
    }

    /// What a download of the news came to ([`Self::learn_news_on`]).
    fn took_news(&self, refreshed: Refreshed) -> bool {
        // What the groups held was read before these news: a box they announce may have come since.
        self.groups.lock().unwrap_or_else(|e| e.into_inner()).clear();
        match refreshed {
            Refreshed::Here => {
                self.with_news.store(true, Ordering::SeqCst);
                self.had_news.store(true, Ordering::SeqCst);
                self.news_down.store(false, Ordering::SeqCst);
            }
            Refreshed::Missing if !self.had_news() => {
                self.with_news.store(false, Ordering::SeqCst);
                self.news_down.store(false, Ordering::SeqCst);
                return true;
            }
            Refreshed::Missing => {
                if !self.news_down.swap(true, Ordering::SeqCst) {
                    log::warn!("cover: the mail server had the news of the private boxes and now says it has none; no box is read until they are back");
                }
            }
            Refreshed::Failed => self.news_down.store(true, Ordering::SeqCst),
        }
        false
    }

    /// With the news the round has no moments: what still waited for one (asked before the server was known to have
    /// them) goes at once (a read, only if the news are there: [`Self::read`]), and the decoys end.
    fn close_shape(&self) {
        let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
        *reads = Reads::default();
    }

    async fn read_rounds(self: &Arc<Self>) {
        // The first round asks both; then again every `recheck` (and the round's length next round, until the server
        // answered: one that did not, Tor not ready yet, would leave the configured 5 minutes for an hour).
        let mut asked: Option<Instant> = None;
        let mut missing = false;
        // When the recent tranche was last downloaded.
        let mut listed: Option<Instant> = None;
        // Turns in a row whose file could not be downloaded.
        let mut failed = 0;
        // The first round of a run is a refresh, as the opening is for the mailboxes
        // (`schedule::Schedule::refreshing_at_opening`).
        let mut hurry = true;
        self.refresh_asked.store(false, Ordering::SeqCst);
        loop {
            // Not before the network is there, and right then: a round that asked in vain would wait a whole round.
            self.raw.until_reachable().await;
            let again = asked.is_none_or(|at| at.elapsed() >= self.config.recheck);
            if again && self.learn_round().await {
                asked = Some(Instant::now());
            }
            if again || !missing {
                missing = self.turn_of_news(hurry, &mut listed, &mut failed).await;
            }
            // A list that does not say its round, or not one of these: their length may be another now.
            if self.news.clock.length().is_some() && self.with_news() && !self.news_down() && !self.news.follows() {
                asked = None;
            }
            // A refresh asked while the list was being downloaded is this round: the list is as fresh as it gets.
            hurry |= self.refresh_asked.swap(false, Ordering::SeqCst);
            let start = Instant::now();
            // With the news, the next turn is right after the server's next round; a time never heard, or no news, and
            // the rounds are of no fixed length.
            let next = if self.newsy() { self.news.clock.next_turn(self.round(), self.config.after_close) } else { None };
            let round = next.map_or_else(|| round_length(self.round()), |next| next.saturating_duration_since(start));
            // A turn close to the next one gives its reads as long as the shortest round, or they would go together.
            let span = round.max(self.round() / 2) * SPAN.0 / SPAN.1;
            *self.span_end.lock().unwrap_or_else(|e| e.into_inner()) = Some(start + span);
            if self.newsy() {
                self.close_shape();
            } else {
                self.open_round(start, round);
            }
            self.hurrying.store(hurry, Ordering::SeqCst);
            self.rounds.send_modify(|round| *round += 1);
            if hurry {
                self.hurried.send_modify(|hurried| *hurried += 1);
            }
            loop {
                let next = {
                    let reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
                    reads.slots.iter().position(|slot| !slot.done).map(|i| (i, reads.slots[i].at))
                };
                let Some((index, at)) = next else { break };
                tokio::time::sleep_until(at).await;
                if at.elapsed() >= OVERSLEPT {
                    // The computer slept through this moment and the ones after it: none goes now, all together.
                    self.abandon_round();
                    break;
                }
                let op = {
                    let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
                    let slot = &mut reads.slots[index];
                    slot.done = true;
                    slot.op.take()
                };
                // Each request on a task of its own: a slow one does not move the next moments.
                let cover = Arc::clone(self);
                match op {
                    Some(op) if !op.abandoned() => {
                        cover.counters.real_reads.fetch_add(1, Ordering::SeqCst);
                        tokio::spawn(async move {
                            match op {
                                Op::Read { id, reply } => {
                                    let _ = reply.send(cover.raw.box_read_now(&id).await);
                                }
                                Op::Collect { id, secret, reply } => {
                                    let _ = reply.send(cover.raw.box_collect_now(&id, &secret).await);
                                }
                            }
                        });
                    }
                    _ => {
                        let id = self.decoy();
                        cover.counters.decoy_reads.fetch_add(1, Ordering::SeqCst);
                        tokio::spawn(async move {
                            let _ = cover.raw.box_read_now(&id).await;
                        });
                    }
                }
            }
            let end = start + round;
            hurry = self.round_ends(end).await;
            // The computer slept: the next round is an opening's, with its own window for the reads.
            if end.elapsed() >= OVERSLEPT || self.news.clock.slept() {
                hurry = true;
                asked = None;
            }
        }
    }

    /// Leaves the moments of the round that are still to come: their requests wait for the next round's.
    fn abandon_round(&self) {
        let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
        let left: Vec<Op> = reads.slots.iter_mut().filter(|slot| !slot.done).filter_map(|slot| slot.op.take()).collect();
        reads.slots.clear();
        for op in left.into_iter().rev() {
            reads.waiting.push_front(op);
        }
    }

    /// Waits for the end of the round. `true`: the user asked to refresh first, and the server has the news of the
    /// boxes (without them the round keeps its fixed shape, and a refresh moves nothing).
    async fn round_ends(&self, end: Instant) -> bool {
        let woken = self.refresh_wake.notified();
        tokio::pin!(woken);
        loop {
            // Listening before looking, so a refresh right after the look still wakes the wait below.
            woken.as_mut().enable();
            if self.newsy() && self.refresh_asked.swap(false, Ordering::SeqCst) {
                return true;
            }
            tokio::select! {
                () = tokio::time::sleep_until(end) => return false,
                () = &mut woken => woken.set(self.refresh_wake.notified()),
            }
        }
    }

    async fn write_pace(self: &Arc<Self>) {
        loop {
            tokio::time::sleep(gap(self.config.write_mean)).await;
            let waiting = self.writers.lock().unwrap_or_else(|e| e.into_inner()).next();
            if waiting.is_some_and(|go| go.send(()).is_ok()) {
                self.counters.real_writes.fetch_add(1, Ordering::SeqCst);
            } else if self.fakes() && !self.sink_missing() {
                self.counters.fake_writes.fetch_add(1, Ordering::SeqCst);
                let cover = Arc::clone(self);
                tokio::spawn(async move { cover.fake_write().await });
            }
        }
    }

    /// One fake write, shaped like the real ones seen so far.
    async fn fake_write(&self) {
        let envelope = random_below(2) == 0;
        let (stamped, length, late, lookup) = {
            let shape = self.shape.lock().unwrap_or_else(|e| e.into_inner());
            // As often as real writes carried a stamp (half and half before any was seen).
            let writes = shape.stamped + shape.plain;
            let stamped = random_below(writes + 2) < shape.stamped + 1;
            let length = if shape.stamp_header == 0 { DEFAULT_STAMP_HEADER } else { shape.stamp_header };
            // As often as real writes asked for a key first, and as late after its moment as one of them.
            let lookup = (random_below(writes + 2) < shape.lookups).then(|| shape.lookup.as_deref().and_then(like_lookup));
            (stamped, length, one_of(&shape.late), lookup.flatten())
        };
        let header = stamped.then(|| fake_header(length));
        let signature = (stamped && !envelope).then(|| hex::encode(random_bytes::<64>()));
        let stamp = header.as_deref().map(|header| (header, signature.as_deref()));
        if let Some(query) = lookup {
            // The answer is dropped: nothing in it is checked or kept.
            let _ = self.raw.kem_group(&query).await;
        }
        tokio::time::sleep(late).await;
        // Without a stamp it asks for the proof of work and does it, as a real write does (`cover_write`).
        // Without the sink, the reserved name is an unknown mailbox (404) or a box whose signature fails (400).
        if let Ok(answer) = self.raw.cover_write(envelope, stamp).await
            && (answer.status == 404 || (answer.status == 400 && !envelope))
            && !self.sink_missing.swap(true, Ordering::SeqCst)
        {
            log::warn!("cover: the mail server has no sink for cover traffic; fake writes stop for this session");
        }
    }
}

#[cfg(test)]
mod tests;
