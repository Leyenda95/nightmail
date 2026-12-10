//! When each address is fetched: one by one, each at its own random moment, so the server never
//! sees a profile's addresses arrive together.
//!
//! - **Its own period**: after each fetch, an address waits a random time in `[period_min, period_max]` (10 to 30 s),
//!   drawn again every time. Addresses do not share a cycle: each one has its own clock.
//! - **One at a time, unless one is stuck**: a fetch does not start while another runs, and after one
//!   ends the next one (of any address) waits a random gap in `[gap_min, gap_max]` (0 to 10 s). Two addresses due at
//!   the same moment are fetched one after the other, that gap apart. But once every fetch in progress has gone
//!   [`STUCK_AFTER`] without progress (30 s without a listing page or a message: [`Mailboxes::progress`]), the next
//!   one starts at its own moment anyway, so one stalled mailbox (its deadline is 400 s,
//!   [`crate::deadlines::SYNC_ROUND`]) does not hold the others back, while a long download that keeps moving (a big
//!   backlog) still goes alone. Never more than [`MAX_IN_FLIGHT`] at once, and never two of the same address. A fetch
//!   that could not run because its address was busy is not lost: the address keeps its place in the round and is
//!   tried again at the next gap, while the others of the round go on meanwhile.
//! - **At an opening or unlock** ([`OPENING_WINDOW`]): a new loop meets all its
//!   addresses for the first time, and each one's first fetch is at its own random moment in
//!   `[opening_min, opening_max]` (1 s to 1 min), drawn independently of the others: no shared order, and a moment
//!   that comes after the last fetch ended does not wait for its gap. Still one at a time unless one is stuck, as
//!   above: a moment that falls while another fetch runs waits for it to end (or to be stuck) and then for the usual
//!   gap after it, so two mailboxes never go back to back. Then each goes on with its own period. The opening is the
//!   first time the loop finds any address: one that found none (a list not read yet, or a profile with no mailbox
//!   yet) gives the first ones it finds later the same window.
//! - **A round of all of them** ("Refresh"): every address once, one by one, in a fresh random
//!   order; the first one after a random `[0, start_max]` (0 to 10 s), each next one the gap above after the previous
//!   one. Then each goes on with its own period. An address that appears later (created, restored) joins one the
//!   same way, so its first fetch is within some 10 s. A round never delays anything: an address whose own moment
//!   comes before its turn is fetched then and leaves the round.
//!
//! Each address keeps its own Tor circuit ([`crate::transport::Isolation`], one path per mailbox): what is spread here
//! is the time; the paths were already apart.
//!
//! The same timings on every network (the local devnet included): what the server sees does not depend on where it
//! runs. [`poll`] is the loop; it ends when the session stops (a lock), which also cuts the fetches in progress
//! ([`super::sync::MailSync::interrupt`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use super::inbox::BoxFuture;
use super::{random_below, random_between};

/// A fetch that has gone this long without progress counts as stuck, and the next one may start beside it.
pub const STUCK_AFTER: Duration = Duration::from_secs(30);
/// An address found busy is tried again at the next gap, but never sooner than this.
const BUSY_RETRY: Duration = Duration::from_secs(1);
/// Fetches at once, at most (only ever more than one while some are stuck).
pub const MAX_IN_FLIGHT: usize = 3;
/// At an opening or an unlock, each address's first fetch is at its own random moment
/// in this window (from, to) after the loop met it, drawn independently of the others.
pub const OPENING_WINDOW: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(60));

/// Polling timings (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduleConfig {
    /// Wait between two fetches of the same address, drawn again each time.
    pub period_min: Duration,
    pub period_max: Duration,
    /// At an opening or unlock, each address's first fetch is at its own moment in `[opening_min, opening_max]`.
    pub opening_min: Duration,
    pub opening_max: Duration,
    /// The first fetch of a round of all the addresses is somewhere in `[0, start_max]`.
    pub start_max: Duration,
    /// Between the end of one fetch and the start of the next (any address).
    pub gap_min: Duration,
    pub gap_max: Duration,
    /// Once every fetch in progress has gone this long without progress, the next one no longer waits for them.
    pub stuck_after: Duration,
    /// Fetches at once, at most.
    pub max_in_flight: usize,
}

impl ScheduleConfig {
    /// Each address every 10 to 30 s; at an opening or
    /// unlock each one first within 1 s to 1 min; a round starts within 10 s; 0 to 10 s between two fetches. One stuck for 30 s no longer holds the next one; 3 at once at most.
    pub const DEFAULT: Self = Self {
        period_min: Duration::from_secs(10),
        period_max: Duration::from_secs(30),
        opening_min: OPENING_WINDOW.0,
        opening_max: OPENING_WINDOW.1,
        start_max: Duration::from_secs(10),
        gap_min: Duration::ZERO,
        gap_max: Duration::from_secs(10),
        stuck_after: STUCK_AFTER,
        max_in_flight: MAX_IN_FLIGHT,
    };
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A random duration in `[min, max]`.
pub(crate) type Draw = fn(Duration, Duration) -> Duration;

/// When each address is due next.
pub struct Schedule {
    config: ScheduleConfig,
    draw: Draw,
    /// Each address's own next moment; `None` while it only waits for its turn in the round (never fetched yet).
    due: HashMap<[u8; 32], Option<Instant>>,
    /// The round of all the addresses in progress, in its random order (front = next).
    round: VecDeque<[u8; 32]>,
    /// When the round's first fetch starts (`None` once it has). Not held back by the gap of the fetch before: one
    /// in progress ends first anyway, so they never run together.
    round_from: Option<Instant>,
    /// No fetch starts before this (the gap after the last one).
    free_at: Instant,
    /// When the last fetch ended: an opening's moment that fell before it waits for the gap after it.
    last_end: Instant,
    /// The fetches in progress and when each last made progress (or started).
    in_flight: HashMap<[u8; 32], Instant>,
    /// Each address's place in the round's random order (kept while its fetch runs, so a busy one goes back there).
    places: HashMap<[u8; 32], u64>,
    /// The next place given out.
    place: u64,
    /// Fetches in progress that left the round when they started.
    from_round: HashSet<[u8; 32]>,
    /// Addresses found busy, and when they are tried again.
    retry_at: HashMap<[u8; 32], Instant>,
    /// Whether the loop has met its addresses yet: the first time it finds any is the opening (or the unlock).
    met: bool,
    /// The addresses whose first fetch of the opening is still to come: their moment does not wait for the gap after
    /// another's fetch ([`OPENING_WINDOW`]).
    opening: HashSet<[u8; 32]>,
}

/// Fisher-Yates, with the system's randomness.
pub(crate) fn shuffle<T>(keys: &mut [T]) {
    for i in (1..keys.len()).rev() {
        keys.swap(i, random_below(i as u64 + 1) as usize);
    }
}

impl Schedule {
    pub fn new(config: ScheduleConfig, now: Instant) -> Self {
        Self {
            config,
            draw: random_between,
            due: HashMap::new(),
            round: VecDeque::new(),
            round_from: None,
            free_at: now,
            last_end: now,
            in_flight: HashMap::new(),
            places: HashMap::new(),
            place: 0,
            from_round: HashSet::new(),
            retry_at: HashMap::new(),
            met: false,
            opening: HashSet::new(),
        }
    }

    /// Adds `keys` to the round in a random order. A round that starts now begins somewhere in `[0, start_max]`.
    fn join_round(&mut self, mut keys: Vec<[u8; 32]>, now: Instant) {
        keys.retain(|key| !self.round.contains(key));
        if keys.is_empty() {
            return;
        }
        if self.round.is_empty() {
            self.round_from = Some(now + (self.draw)(Duration::ZERO, self.config.start_max));
        }
        shuffle(&mut keys);
        for key in &keys {
            self.places.insert(*key, self.place);
            self.place += 1;
        }
        self.round.extend(keys);
    }

    /// Tests: the loop has already met its addresses, so new ones join a round (as one created later does).
    #[cfg(test)]
    pub(crate) fn already_met(mut self) -> Self {
        self.met = true;
        self
    }

    /// Tests: draws with `draw` instead of at random (e.g. always the minimum, to make addresses collide).
    #[cfg(test)]
    pub(crate) fn with_draw(mut self, draw: Draw) -> Self {
        self.draw = draw;
        self
    }

    /// Follows exactly `addresses`: the first time (the opening or the unlock), each one gets its own random moment
    /// in `[opening_min, opening_max]`, drawn independently; later, new ones join the round; one that is gone is
    /// forgotten.
    pub fn track(&mut self, addresses: &[[u8; 32]], now: Instant) {
        self.due.retain(|key, _| addresses.contains(key));
        self.round.retain(|key| addresses.contains(key));
        self.places.retain(|key, _| addresses.contains(key));
        self.retry_at.retain(|key, _| addresses.contains(key));
        self.opening.retain(|key| addresses.contains(key));
        let new: Vec<[u8; 32]> = addresses.iter().filter(|key| !self.due.contains_key(*key)).copied().collect();
        if !self.met && !new.is_empty() {
            self.met = true;
            for key in new {
                let at = now + (self.draw)(self.config.opening_min, self.config.opening_max);
                self.due.insert(key, Some(at));
                self.opening.insert(key);
            }
            return;
        }
        for key in &new {
            self.due.insert(*key, None);
        }
        self.join_round(new, now);
    }

    /// The user asked to refresh: a round of all the addresses (those already in one keep their place).
    pub fn refresh(&mut self, now: Instant) {
        let all: Vec<[u8; 32]> = self.due.keys().copied().collect();
        self.join_round(all, now);
    }

    /// The next fetch and when it may start: the round's next address (the first at the round's start, the others
    /// after the gap), or an address whose own moment (never before the gap, except an opening's first fetch whose
    /// moment came after the last fetch ended) comes sooner. While fetches are in progress, never before all of them
    /// have gone `stuck_after` without progress, and never one of their addresses. An address found busy waits for its
    /// retry, and the round's next ones go before it meanwhile. `None` without addresses, or with `max_in_flight`
    /// fetches in progress.
    pub fn next(&self) -> Option<([u8; 32], Instant)> {
        if self.in_flight.len() >= self.config.max_in_flight {
            return None;
        }
        let stuck = self.in_flight.values().max().map(|moved| *moved + self.config.stuck_after);
        let not_before = |at: Instant| stuck.map_or(at, |stuck| at.max(stuck));
        let idle = |key: &[u8; 32]| !self.in_flight.contains_key(key);
        let retry = |key: &[u8; 32], at: Instant| self.retry_at.get(key).map_or(at, |retry| at.max(*retry));
        let base = self.round_from.unwrap_or(self.free_at);
        let turn = self
            .round
            .iter()
            .enumerate()
            .filter(|(_, key)| idle(key))
            .map(|(order, key)| (retry(key, base), order, *key))
            .min()
            .map(|(at, _, key)| (key, at));
        let own = self
            .due
            .iter()
            .filter(|(key, _)| idle(key))
            .filter_map(|(key, due)| due.map(|due| (retry(key, due), *key)))
            .map(|(due, key)| {
                let own_moment = self.opening.contains(&key) && due >= self.last_end;
                // Those held by the same gap go in the order of their moments.
                (if own_moment { due } else { due.max(self.free_at) }, due, key)
            })
            .min()
            .map(|(at, _, key)| (key, at));
        let next = match (turn, own) {
            (Some(turn), Some(own)) if own.1 < turn.1 => Some(own),
            (Some(turn), _) => Some(turn),
            (None, own) => own,
        };
        next.map(|(key, at)| (key, not_before(at)))
    }

    /// A fetch of `addr_key` starts now: it leaves the round (and the round's start is used up).
    pub fn started(&mut self, addr_key: [u8; 32], now: Instant) {
        if self.round.contains(&addr_key) {
            self.round_from = None;
            self.from_round.insert(addr_key);
        }
        self.round.retain(|key| *key != addr_key);
        self.retry_at.remove(&addr_key);
        self.in_flight.insert(addr_key, now);
    }

    /// The fetch of `addr_key` in progress made progress at `at`.
    pub fn progressed(&mut self, addr_key: [u8; 32], at: Instant) {
        if let Some(moved) = self.in_flight.get_mut(&addr_key) {
            *moved = (*moved).max(at);
        }
    }

    /// The addresses being fetched.
    fn in_flight(&self) -> Vec<[u8; 32]> {
        self.in_flight.keys().copied().collect()
    }

    /// The fetch of `addr_key` could not run (its address was busy, `now`): if it came from the round it goes back to
    /// its place there, so a refresh's turn is not lost, and it is tried again at the next gap (at least
    /// [`BUSY_RETRY`] away). Nothing was sent, so the others do not wait for a gap.
    pub fn busy(&mut self, addr_key: [u8; 32], now: Instant) {
        self.in_flight.remove(&addr_key);
        if self.from_round.remove(&addr_key) && self.due.contains_key(&addr_key) && !self.round.contains(&addr_key) {
            let place = self.places.get(&addr_key).copied().unwrap_or(u64::MAX);
            let at = self.round.iter().position(|key| self.places.get(key).is_some_and(|p| *p > place));
            self.round.insert(at.unwrap_or(self.round.len()), addr_key);
        }
        let gap = (self.draw)(self.config.gap_min, self.config.gap_max).max(BUSY_RETRY);
        self.retry_at.insert(addr_key, now + gap);
    }

    /// `addr_key` was fetched (the fetch ended at `now`): its next one is in a new random period, and a gap before
    /// any other. A refresh asked during the fetch has put it back in the round: it stays there.
    pub fn fetched(&mut self, addr_key: [u8; 32], now: Instant) {
        self.in_flight.remove(&addr_key);
        self.from_round.remove(&addr_key);
        self.opening.remove(&addr_key);
        self.last_end = self.last_end.max(now);
        if let Some(due) = self.due.get_mut(&addr_key) {
            *due = Some(now + (self.draw)(self.config.period_min, self.config.period_max));
        }
        self.free_at = self.free_at.max(now + (self.draw)(self.config.gap_min, self.config.gap_max));
    }
}

/// What [`poll`] fetches.
pub trait Mailboxes: Send + Sync {
    /// The addresses to fetch now; `None` if they could not be read (the schedule stays as it was).
    fn addresses(&self) -> BoxFuture<'_, Option<Vec<[u8; 32]>>>;
    /// Fetches one address (not called once the session has stopped). Fetches of other addresses may run meanwhile,
    /// never another one of the same address. `false` if it could not run because the address was busy (its read
    /// marks going up, or a fetch left over from before a lock): it is tried again soon.
    fn fetch(&self, addr_key: [u8; 32]) -> BoxFuture<'_, bool>;
    /// When the fetch of `addr_key` in progress last received something (a listing page or a message); `None` if it
    /// cannot tell (then only its start counts).
    fn progress(&self, _addr_key: [u8; 32]) -> Option<Instant> {
        None
    }
}

/// How the session talks to [`poll`].
pub struct Signals<'a> {
    /// Re-read the addresses now (one created, abandoned or restored), or a refresh was asked for.
    pub wake: &'a Notify,
    /// Set (before `wake`) when the user asked to refresh.
    pub refresh: &'a AtomicBool,
    /// Ends the loop once it says `true` or `live` says no.
    pub stop: watch::Receiver<bool>,
}

/// Fetches each address at its own moment ([`Schedule`]) until the session stops or `live` says no (checked again right
/// before each fetch, so a lock during a wait starts nothing). The fetches in progress then end first (a stop cuts
/// them short), so the loop never leaves one behind.
pub async fn poll(mailboxes: &dyn Mailboxes, config: ScheduleConfig, signals: Signals<'_>, live: impl Fn() -> bool) {
    poll_with(mailboxes, Schedule::new(config, Instant::now()), signals, live).await;
}

/// [`poll`] with a given schedule (tests choose how it draws).
pub(crate) async fn poll_with(
    mailboxes: &dyn Mailboxes,
    mut schedule: Schedule,
    mut signals: Signals<'_>,
    live: impl Fn() -> bool,
) {
    let running = |stop: &watch::Receiver<bool>| !*stop.borrow() && live();
    let mut fetches = FuturesUnordered::new();
    while running(&signals.stop) {
        if let Some(addresses) = mailboxes.addresses().await {
            schedule.track(&addresses, Instant::now());
        }
        if signals.refresh.swap(false, Ordering::SeqCst) {
            schedule.refresh(Instant::now());
        }
        note_progress(mailboxes, &mut schedule);
        let next = schedule.next();
        let due = tokio::select! {
            () = sleep_until(next.map(|(_, at)| at)) => Some(()),
            Some((key, fetched)) = fetches.next(), if !fetches.is_empty() => {
                if fetched {
                    schedule.fetched(key, Instant::now());
                } else {
                    schedule.busy(key, Instant::now());
                }
                None
            }
            () = signals.wake.notified() => None,
            changed = signals.stop.changed() => {
                if changed.is_err() {
                    break;
                }
                None
            }
        };
        if due.is_none() {
            continue;
        }
        // A fetch in progress may have moved on while this one waited: then it is not stuck yet.
        note_progress(mailboxes, &mut schedule);
        let Some((key, at)) = schedule.next() else { continue };
        if at > Instant::now() {
            continue;
        }
        if !running(&signals.stop) {
            break;
        }
        schedule.started(key, Instant::now());
        fetches.push(async move { (key, mailboxes.fetch(key).await) });
    }
    while fetches.next().await.is_some() {}
}

/// Tells `schedule` how far each fetch in progress has got.
fn note_progress(mailboxes: &dyn Mailboxes, schedule: &mut Schedule) {
    for key in schedule.in_flight() {
        if let Some(at) = mailboxes.progress(key) {
            schedule.progressed(key, at);
        }
    }
}

/// Until `at`, or forever without one.
async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
