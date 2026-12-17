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
//!   [`CoverConfig::write_mean`], a minute). A real box write waits for the next moment ([`Cover::write`]); a moment
//!   with nothing waiting sends a fake one instead: the smallest envelope's length of random bytes, to the server's sink
//!   (a reserved name the server drops without a trace), half of them as an envelope delivery and half as a box
//!   write, with a fake stamp header as long as the real ones as often as real writes carry one. On the wire (Tor) a
//!   fake write and a real one look the same: same size, same requests (the proof of work asked first when there is no
//!   stamp), same answer, a Tor path of its own. The server tells them apart: this hides activity from whoever watches
//!   the user's connection; from the server, what hides it is the pace (a real write goes at the next moment, not when
//!   the user acted) and that the writes are anonymous.
//! - **Reads of a fixed shape.** Rounds of [`CoverConfig::round`] (5 minutes, the server's default round), each with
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
//!
//! The price, measured by `what_the_cover_costs_in_data` on the requests a server saw and reckoned at the defaults'
//! rates, a day and an installation with the app open (HTTP bytes; in Tor cells, without building circuits, in
//! brackets). A fake write a minute: 12.8 MB up and 0.3 MB down (14.4 MB). 16 fixed reads every 5 minutes, on a server
//! without the news: 0.7 MB up and 0.9 MB down (4.7 MB). The news instead of them, a download every 5 minutes: 0.03
//! MB up, and down 0.5 MB on a quiet server (0.7 MB) to 3.3 MB on one at its cap of boxes (3.6 MB). So before the news:
//! 13.5 MB up and 1.2 MB down (19.1 MB); with the news and the fake writes off, 0.5 to 3.3 MB down and next to nothing
//! up. And what goes through boxes is slower: a real write waits a minute on average for its moment, and a read
//! waits for the next round and then its moment in it (with the server's rounds on top, a box is read some 5 to 10
//! minutes after it was written).
//!
//! A server without the sink (an older one, or `NIGHTMAIL_ROUNDS=off`) answers the fake writes 404: they stop for the
//! session, while the pace and the shape of the reads go on. With the setting off nothing of this runs and every box
//! request goes at once, as before. Tombstones would go at once in any case (nothing sends any now).
//!
//! **The rounds and the news** change four things:
//!
//! - **The round is the server's.** `/v1/time` tells how long its rounds are; this one's are as long, within
//!   [`CoverConfig::round_bounds`], and [`CoverConfig::round`] if the server does not say. Asked when the cover starts
//!   and every [`CoverConfig::recheck`].
//! - **With the news of the boxes, no fixed reads and no decoys.** Each round begins by downloading the recent tranche
//!   of the news ([`super::box_news`]: the same bytes for everybody). While the server has them, a round has no
//!   moments and no decoy is asked: the loops ask only for the boxes the news announce (and, once, for the ones the
//!   news cannot answer for), each at a moment of its own drawn in what is left of the round ([`Cover::read`]), so
//!   that the boxes of one person are not asked together. A server without the news (`404`) is asked again every
//!   [`CoverConfig::recheck`], and until then everything above stays as it was.
//! - **The fake writes have a setting of their own**, off unless set ([`Cover::set_fakes`]): the real writes keep
//!   their pace either way. Off, a moment with nothing waiting sends nothing, so whoever watches the connection sees
//!   a write go out only when the user (or the app for them: a receipt, what the profile's installations tell each
//!   other) had something to write, a minute or so late, and how many boxes it took. What they cost is measured by
//!   `what_the_cover_costs_in_data`.
//! - **Envelopes to public mailboxes wait for the same moments** ([`Cover::turn`], `super::send::paced`): first
//!   contacts, mail too long for the boxes or to someone without them, and the copies of sent mail. Their size is
//!   still seen: a fake write looks like a box or the smallest envelope, never like a large one.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use super::box_news::{Coverage, News, Refreshed};
use super::client::{BoxAnswer, MailError, MailboxClient};
use super::{random_below, random_between};
use crate::crypto::{fill_random, random_bytes};
use crate::stamp::Stamp;
use crate::transport::{HttpResponse, TransportError};

/// The pace of the writes and the shape of the reads. Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverConfig {
    /// A round of reads while the server does not say how long its own are (`NIGHTMAIL_ROUND_S`, 5 minutes unless
    /// set): the same, so a box written in one is asked in the next.
    pub round: Duration,
    /// The shortest and the longest round taken from the server's word: a server cannot make this app ask every few
    /// seconds, nor stop it from asking.
    pub round_bounds: (Duration, Duration),
    /// How often the server is asked again how long its rounds are, and for the news of the boxes it did not have.
    pub recheck: Duration,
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
            reads_per_round: 16,
            write_mean: Duration::from_secs(60),
            decoy_life: 24,
        }
    }
}

/// The moments of a round fall in this part of it (nine tenths): the rest leaves the loops time to ask again before
/// the next round begins.
const SPAN: (u32, u32) = (9, 10);
/// A write gap is kept within this many times (a twentieth, five) the mean: no burst, no hour of silence.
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
/// waited for another one's boxes), it is no longer a moment of the pace and another is asked for.
#[derive(Debug, Default)]
pub struct Turn(Option<Instant>);

/// See [`Turn`]. Longer than what comes between a moment and its request: looking the recipient up, a stamp.
const TURN_LASTS: Duration = Duration::from_secs(30);

impl Turn {
    /// The pace gave it. `false`: it was not running, or stopped meanwhile.
    pub fn granted(&self) -> bool {
        self.0.is_some()
    }

    /// Whether it can still be used.
    pub fn fresh(&self) -> bool {
        self.0.is_some_and(|at| at.elapsed() < TURN_LASTS)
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
}

/// What went out, for tests and measures.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CoverCounts {
    pub real_reads: u64,
    pub decoy_reads: u64,
    pub real_writes: u64,
    pub fake_writes: u64,
}

#[derive(Default)]
struct Counters {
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
    /// Until when the reads of this round are spread.
    span_end: Mutex<Option<Instant>>,
    reads: Mutex<Reads>,
    writers: Mutex<VecDeque<oneshot::Sender<()>>>,
    shape: Mutex<Shape>,
    rounds: watch::Sender<u64>,
    counters: Counters,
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
        // What the news said is not kept for a later run: it starts at the tranche it downloads then.
        cover.with_news.store(false, Ordering::SeqCst);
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
            span_end: Mutex::default(),
            reads: Mutex::default(),
            writers: Mutex::default(),
            shape: Mutex::default(),
            rounds: watch::channel(0).0,
            counters: Counters::default(),
        }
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

    /// The news of the boxes this session holds, back to `need` if the server's days allow
    /// ([`News::coverage`]). `None`: the server has none, or they could not be had this round.
    pub async fn coverage(&self, need: u64) -> Option<Arc<Coverage>> {
        if !self.active() || !self.with_news() {
            return None;
        }
        self.news.coverage(&self.raw, need).await
    }

    /// With the news, a request waits for a moment of its own in what is left of the round's span (a tenth of a
    /// round at least): the boxes of one reader are not asked together, nor right after the list is downloaded.
    /// `false`: there are no news, and the request takes one of the round's fixed moments.
    async fn spread(&self) -> bool {
        if !self.with_news() || !self.running.load(Ordering::SeqCst) {
            return false;
        }
        let end = *self.span_end.lock().unwrap_or_else(|e| e.into_inner());
        let left = end.map_or(Duration::ZERO, |end| end.saturating_duration_since(Instant::now()));
        tokio::time::sleep(random_between(Duration::ZERO, left.max(self.round() / SPAN.1))).await;
        self.counters.real_reads.fetch_add(1, Ordering::SeqCst);
        true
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
    pub async fn read(&self, id: &[u8; 32]) -> Result<BoxAnswer, MailError> {
        if self.spread().await {
            return self.raw.box_read_now(id).await;
        }
        let (reply, answer) = oneshot::channel();
        self.submit(Op::Read { id: *id, reply });
        match answer.await {
            Ok(answer) => answer,
            Err(_) => self.raw.box_read_now(id).await,
        }
    }

    /// `POST /v1/boxes/<id>/collect` at a moment of the round ([`MailboxClient::box_collect`] while this runs).
    pub async fn collect(&self, id: &[u8; 32], secret: &[u8; 32]) -> Result<bool, MailError> {
        if self.spread().await {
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
        self.seen(stamp);
        // Not granted when nothing runs: the write goes at once.
        self.turn().await;
        self.raw.box_write_now(id, record, stamp).await
    }

    /// A real write (a box's or an envelope's) goes with `stamp` or without one: the fake ones do the same.
    pub fn seen(&self, stamp: Option<&Stamp>) {
        let mut shape = self.shape.lock().unwrap_or_else(|e| e.into_inner());
        match stamp {
            Some(stamp) => {
                shape.stamped += 1;
                shape.stamp_header = stamp.header().len();
            }
            None => shape.plain += 1,
        }
    }

    /// The next write moment, in the order asked, for a box's write or an envelope to a public mailbox.
    /// It says when a request begins, not how long it takes: a large envelope still going up stops no moment. Not
    /// granted, at once, when nothing runs or when it stops.
    pub async fn turn(&self) -> Turn {
        let (go, moment) = oneshot::channel();
        {
            let mut writers = self.writers.lock().unwrap_or_else(|e| e.into_inner());
            if self.running.load(Ordering::SeqCst) {
                writers.push_back(go);
            }
        }
        Turn(moment.await.is_ok().then(Instant::now))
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

    /// Asks the server how long its rounds are; what it says is taken within the bounds, and the configured length
    /// if it says nothing. An answer that did not come changes nothing.
    async fn learn_round(&self) {
        let (shortest, longest) = self.config.round_bounds;
        let round = match self.raw.server_round().await {
            Ok(Some(told)) => told.clamp(shortest, longest.max(shortest)),
            Ok(None) => self.config.round,
            Err(_) => return,
        };
        self.round_ms.store(millis(round), Ordering::SeqCst);
    }

    /// Downloads the recent tranche of the news. `true`: the server has none (as far as this run knows).
    async fn learn_news(&self) -> bool {
        match self.news.refresh(&self.raw).await {
            Refreshed::Here => self.with_news.store(true, Ordering::SeqCst),
            Refreshed::Missing => {
                self.with_news.store(false, Ordering::SeqCst);
                return true;
            }
            // Nothing is held this round ([`Self::coverage`] gives none): the loops ask box by box. The shape of
            // the rounds stays what it was.
            Refreshed::Failed => {}
        }
        false
    }

    /// With the news the round has no moments: what still waited for one (asked before the server was known to have
    /// them) goes at once, and the decoys end.
    fn close_shape(&self) {
        let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
        *reads = Reads::default();
    }

    async fn read_rounds(self: &Arc<Self>) {
        // The first round asks both; then again every `recheck`.
        let mut asked: Option<Instant> = None;
        let mut missing = false;
        loop {
            let again = asked.is_none_or(|at| at.elapsed() >= self.config.recheck);
            if again {
                self.learn_round().await;
                asked = Some(Instant::now());
            }
            if again || !missing {
                missing = self.learn_news().await;
            }
            let start = Instant::now();
            let round = self.round();
            *self.span_end.lock().unwrap_or_else(|e| e.into_inner()) = Some(start + round * SPAN.0 / SPAN.1);
            if self.with_news() {
                self.close_shape();
            } else {
                self.open_round(start, round);
            }
            self.rounds.send_modify(|round| *round += 1);
            loop {
                let next = {
                    let reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
                    reads.slots.iter().position(|slot| !slot.done).map(|i| (i, reads.slots[i].at))
                };
                let Some((index, at)) = next else { break };
                tokio::time::sleep_until(at).await;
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
            tokio::time::sleep_until(start + round).await;
        }
    }

    async fn write_pace(self: &Arc<Self>) {
        loop {
            tokio::time::sleep(gap(self.config.write_mean)).await;
            let waiting = {
                let mut writers = self.writers.lock().unwrap_or_else(|e| e.into_inner());
                let mut found = None;
                while let Some(go) = writers.pop_front() {
                    if !go.is_closed() {
                        found = Some(go);
                        break;
                    }
                }
                found
            };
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
        let (stamped, length) = {
            let shape = self.shape.lock().unwrap_or_else(|e| e.into_inner());
            // As often as real writes carried a stamp (half and half before any was seen).
            let stamped = random_below(shape.stamped + shape.plain + 2) < shape.stamped + 1;
            let length = if shape.stamp_header == 0 { DEFAULT_STAMP_HEADER } else { shape.stamp_header };
            (stamped, length)
        };
        let header = stamped.then(|| fake_header(length));
        let signature = (stamped && !envelope).then(|| hex::encode(random_bytes::<64>()));
        let stamp = header.as_deref().map(|header| (header, signature.as_deref()));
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
