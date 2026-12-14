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
//! The price: with the defaults every installation with the setting on sends a write a minute and 16 reads every 5
//! minutes, busy or not (about 13 MB up and 1 MB down a day over HTTP, measured by `what_the_cover_costs_in_data`),
//! and what goes through boxes is slower: a real write waits a minute on average for its moment, and a read waits for
//! the next round and then its moment in it (with the server's rounds on top, a box is read some 5 to 10 minutes
//! after it was written).
//!
//! A server without the sink (an older one, or `NIGHTMAIL_ROUNDS=off`) answers the fake writes 404: they stop for the
//! session, while the pace and the shape of the reads go on. With the setting off nothing of this runs and every box
//! request goes at once, as before. Tombstones go at once in any case (rare: a mail sent again after 48 hours).

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use super::client::{BoxAnswer, MailError, MailboxClient};
use super::{random_below, random_between};
use crate::crypto::{fill_random, random_bytes};
use crate::stamp::Stamp;
use crate::transport::{HttpResponse, TransportError};

/// The pace of the writes and the shape of the reads. Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverConfig {
    /// A round of reads: the same as the server's round (`NIGHTMAIL_ROUND_S`), so a box written in one is asked in
    /// the next.
    pub round: Duration,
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
    }
}

impl Cover {
    pub fn new(raw: MailboxClient, config: CoverConfig, enabled: bool) -> Self {
        Self {
            raw,
            config,
            enabled: AtomicBool::new(enabled),
            running: AtomicBool::new(false),
            sink_missing: AtomicBool::new(false),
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
        let (reply, answer) = oneshot::channel();
        self.submit(Op::Read { id: *id, reply });
        match answer.await {
            Ok(answer) => answer,
            Err(_) => self.raw.box_read_now(id).await,
        }
    }

    /// `POST /v1/boxes/<id>/collect` at a moment of the round ([`MailboxClient::box_collect`] while this runs).
    pub async fn collect(&self, id: &[u8; 32], secret: &[u8; 32]) -> Result<bool, MailError> {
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
        {
            let mut shape = self.shape.lock().unwrap_or_else(|e| e.into_inner());
            match stamp {
                Some(stamp) => {
                    shape.stamped += 1;
                    shape.stamp_header = stamp.header().len();
                }
                None => shape.plain += 1,
            }
        }
        let (go, moment) = oneshot::channel();
        {
            let mut writers = self.writers.lock().unwrap_or_else(|e| e.into_inner());
            if self.running.load(Ordering::SeqCst) {
                writers.push_back(go);
            }
        }
        // Dropped unsent when nothing runs: the write goes at once.
        let _ = moment.await;
        self.raw.box_write_now(id, record, stamp).await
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
    fn open_round(&self, start: Instant) {
        let mut reads = self.reads.lock().unwrap_or_else(|e| e.into_inner());
        let life = u64::from(self.config.decoy_life.max(1));
        reads.decoys.retain(|decoy| decoy.read && random_below(life) != 0);
        for decoy in &mut reads.decoys {
            decoy.read = false;
        }
        let span = self.config.round * SPAN.0 / SPAN.1;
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

    async fn read_rounds(self: &Arc<Self>) {
        loop {
            let start = Instant::now();
            self.open_round(start);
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
            tokio::time::sleep_until(start + self.config.round).await;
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
            } else if !self.sink_missing() {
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
