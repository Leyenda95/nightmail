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
//!   `[opening_min, opening_max]` (1 s to 3 min), drawn independently of the others: no shared order, and a moment
//!   that comes after the last fetch ended does not wait for its gap. Still one at a time unless one is stuck, as
//!   above: a moment that falls while another fetch runs waits for it to end (or to be stuck) and then for the usual
//!   gap after it, so two mailboxes never go back to back. Then each goes on with its own period. The opening is the
//!   first time the loop finds any address: one that found none (a list not read yet, or a profile with no mailbox
//!   yet) gives the first ones it finds later the same window.
//! - **The app's opening or unlock is a refresh** ([`poll`]): the loop the app runs does
//!   at once what "Refresh" does ([`Schedule::refresh`]), so the mail waiting is asked for as soon as the network is
//!   there instead of within the windows above. Its requests already go at random moments, so the server cannot tell
//!   one from an ordinary one. The opening's own windows stay for a loop that does not ([`poll_with`]).
//! - **A round of all of them** ("Refresh"): every address once, one by one, in a fresh random
//!   order; the first one after a random `[0, start_max]` (0 to 10 s), each next one the gap above after the previous
//!   one. Then each goes on with its own period. An address that appears later (created, restored) joins one the
//!   same way, so its first fetch is within some 10 s. A round never delays anything: an address whose own moment
//!   comes before its turn is fetched then and leaves the round.
//!
//! - **With the server's bulletin of news** ([`super::bulletin`]): polling every address shows the
//!   server when each one's owner is connected, and addresses that come and go together are one person's. So the loop
//!   downloads the bulletin instead ([`Mailboxes::news`]): first thing, then after random waits with no memory
//!   (exponential around `bulletin_mean`, 20 s, within `[bulletin_min, bulletin_max]`, 5 s to a minute), and now
//!   and then the full one again (around `full_mean`, half an hour), so that a full download does not mark an
//!   opening. An address that follows the bulletin is not polled at all: it is fetched only when the bulletin says it
//!   has mail, at a moment of its own, drawn independently of every other address in `[collect_min, collect_max]`
//!   (2 to 15 s) after the bulletin (what was already waiting when the loop started: `[backlog_min, backlog_max]`), with no gap and no turn to wait for (up to
//!   `max_in_flight` at once). The same when it needs a turn for its own reasons (read marks due, a fetch left
//!   unfinished). A refresh asks for the bulletin at once and brings those collections forward (and those of a
//!   first bulletin still on its way: collected in the usual window, not the backlog's); it fetches no address
//!   without news. Addresses that do not follow it (no tag key yet: never fetched from a server with a
//!   bulletin) are polled as above; all of them are while the server has no bulletin (an older one) or after
//!   `bulletin_failures` failed downloads in a row. Nothing is fetched until the first download has answered.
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
/// 3 minutes, not 1, so that the first fetches of a profile's addresses are further apart
/// when they have to be polled (a server without the bulletin of news).
pub const OPENING_WINDOW: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(180));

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
    /// The bulletin of news is downloaded again after a wait drawn with no memory around `bulletin_mean`, never
    /// shorter than `bulletin_min` nor longer than `bulletin_max`.
    pub bulletin_mean: Duration,
    pub bulletin_min: Duration,
    pub bulletin_max: Duration,
    /// The full bulletin is downloaded again after a wait drawn the same way around `full_mean` (a quarter to four
    /// times it).
    pub full_mean: Duration,
    /// After a download that failed, the next one is in `[bulletin_retry_min, bulletin_retry_max]`.
    pub bulletin_retry_min: Duration,
    pub bulletin_retry_max: Duration,
    /// This many failed downloads in a row: the addresses are polled until one works again.
    pub bulletin_failures: u32,
    /// An address with news is fetched `[collect_min, collect_max]` after the bulletin that told.
    pub collect_min: Duration,
    pub collect_max: Duration,
    /// The same for the news found by a loop's first bulletin (what arrived while the app was closed or locked).
    pub backlog_min: Duration,
    pub backlog_max: Duration,
}

impl ScheduleConfig {
    /// Each address every 10 to 30 s; at an opening or
    /// unlock each one first within 1 s to 3 min; a round starts within 10 s; 0 to 10 s between two fetches. One stuck for 30 s no longer holds the next one; 3 at once at most.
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
        bulletin_mean: Duration::from_secs(20),
        bulletin_min: Duration::from_secs(5),
        bulletin_max: Duration::from_secs(60),
        full_mean: Duration::from_secs(30 * 60),
        bulletin_retry_min: Duration::from_secs(15),
        bulletin_retry_max: Duration::from_secs(90),
        bulletin_failures: 5,
        collect_min: Duration::from_secs(2),
        collect_max: Duration::from_secs(15),
        backlog_min: Duration::from_secs(5),
        backlog_max: Duration::from_secs(5 * 60),
    };
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A random duration in `[min, max]`.
pub(crate) type Draw = fn(Duration, Duration) -> Duration;

/// A random wait with no memory around `mean` (exponential), within `[min, max]`.
pub(crate) type Spread = fn(Duration, Duration, Duration) -> Duration;

/// [`Spread`] with the system's randomness. Waits with no memory make the downloads of many apps look like one
/// stream: when one comes says nothing about when that app's last one was.
pub(crate) fn random_spread(mean: Duration, min: Duration, max: Duration) -> Duration {
    // Uniform in (0, 1]: 53 random bits.
    let uniform = ((random_below(1 << 53) + 1) as f64) / ((1u64 << 53) as f64);
    let wait = mean.as_secs_f64() * -uniform.ln();
    Duration::try_from_secs_f64(wait).unwrap_or(max).clamp(min, max.max(min))
}

/// What one address has in the bulletin of news ([`News::Read`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Nothing: it is not fetched.
    Quiet,
    /// Mail to collect, not before `ready_in` from now ([`super::bulletin::Look::News`]).
    News { ready_in: Duration },
    /// No news, but it needs a turn for its own reasons (read marks due, a fetch left unfinished).
    Turn,
}

/// The answer to a download of the bulletin of news ([`Mailboxes::news`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// The server has no bulletin: every address is polled.
    Unsupported,
    /// It could not be downloaded now: tried again soon.
    Failed,
    /// Downloaded. Each address that follows it and what it has; the addresses left out are polled.
    Read(HashMap<[u8; 32], Notice>),
}

/// What the loop knows of the server's bulletin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BulletinState {
    /// The first download has not answered yet: nothing is fetched.
    Unknown,
    /// There is none (or it keeps failing): every address is polled.
    Off,
    On,
}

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
    spread: Spread,
    bulletin: BulletinState,
    /// The addresses that follow the bulletin: not polled, fetched only on a notice.
    following: HashSet<[u8; 32]>,
    /// Of those, the ones with a fetch to come (its moment in `due`): independent of every other fetch.
    collecting: HashSet<[u8; 32]>,
    /// When the bulletin is downloaded next; `None` while a download is in progress.
    bulletin_at: Option<Instant>,
    /// From when on the next download is the full one.
    full_at: Instant,
    /// Whether the download in progress is the full one.
    asked_full: bool,
    /// The addresses whose fetch ended since the last download of the bulletin started: what that download says of
    /// them may be from before the fetch.
    fetched_since_asked: HashSet<[u8; 32]>,
    /// Downloads failed in a row.
    failures: u32,
    /// No bulletin read yet in this loop: the news of the first one are backlog (unless a refresh came first).
    first_read: bool,
    /// The opening (the first time the loop meets addresses) is a refresh ([`Self::refreshing_at_opening`]).
    refresh_at_opening: bool,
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
            spread: random_spread,
            bulletin: BulletinState::Unknown,
            following: HashSet::new(),
            collecting: HashSet::new(),
            bulletin_at: Some(now),
            full_at: now,
            asked_full: false,
            fetched_since_asked: HashSet::new(),
            failures: 0,
            first_read: true,
            refresh_at_opening: false,
        }
    }

    /// The opening (or the unlock) is a refresh, exactly as if the user had asked for one
    /// the moment the loop met its addresses ([`Self::refresh`]).
    pub fn refreshing_at_opening(mut self) -> Self {
        self.refresh_at_opening = true;
        self
    }

    /// When the bulletin of news is to be downloaded next, and whether the full one; `None` while a download is in
    /// progress, or without addresses.
    pub fn bulletin_due(&self) -> Option<(Instant, bool)> {
        // Without addresses there is nothing to look for in it.
        if self.due.is_empty() {
            return None;
        }
        self.bulletin_at.map(|at| (at, self.bulletin != BulletinState::On || at >= self.full_at))
    }

    /// A download of the bulletin starts (`full`: the full one).
    pub fn asking(&mut self, full: bool) {
        self.bulletin_at = None;
        self.asked_full = full;
        self.fetched_since_asked.clear();
    }

    /// Back to polling `key`, from a moment of its own in the opening's window.
    fn poll_again(&mut self, key: [u8; 32], now: Instant) {
        self.collecting.remove(&key);
        if let Some(due) = self.due.get_mut(&key) {
            *due = Some(now + (self.draw)(self.config.opening_min, self.config.opening_max));
            self.opening.insert(key);
        }
    }

    /// No bulletin to follow: every address is polled.
    fn bulletin_off(&mut self, now: Instant) {
        self.bulletin = BulletinState::Off;
        for key in std::mem::take(&mut self.following) {
            self.poll_again(key, now);
        }
        self.collecting.clear();
    }

    /// The download in progress answered `news` (at `now`).
    pub fn told(&mut self, news: News, now: Instant) {
        let config = self.config;
        let notices = match news {
            News::Unsupported => {
                self.failures = 0;
                self.bulletin_off(now);
                // Asked again much later, in case the server gets one meanwhile.
                self.bulletin_at = Some(now + (self.spread)(config.full_mean, config.full_mean / 4, config.full_mean * 4));
                return;
            }
            News::Failed => {
                self.failures = self.failures.saturating_add(1);
                if self.failures >= config.bulletin_failures && self.bulletin != BulletinState::Off {
                    self.bulletin_off(now);
                }
                self.bulletin_at = Some(now + (self.draw)(config.bulletin_retry_min, config.bulletin_retry_max));
                return;
            }
            News::Read(notices) => notices,
        };
        self.failures = 0;
        self.bulletin = BulletinState::On;
        self.bulletin_at = Some(now + (self.spread)(config.bulletin_mean, config.bulletin_min, config.bulletin_max));
        if self.asked_full {
            self.full_at = now + (self.spread)(config.full_mean, config.full_mean / 4, config.full_mean * 4);
        }
        let (min, max) = if std::mem::take(&mut self.first_read) {
            (config.backlog_min, config.backlog_max)
        } else {
            (config.collect_min, config.collect_max)
        };
        let keys: Vec<[u8; 32]> = self.due.keys().copied().collect();
        let fetched_meanwhile = std::mem::take(&mut self.fetched_since_asked);
        for key in keys {
            let Some(notice) = notices.get(&key) else {
                if self.following.remove(&key) {
                    self.poll_again(key, now);
                }
                continue;
            };
            let joined = self.following.insert(key);
            if joined {
                // Its turn in a round and its opening moment were polling's.
                self.round.retain(|k| *k != key);
                self.opening.remove(&key);
            }
            // Being fetched, or fetched while this bulletin was on its way: the bulletin was looked at before that
            // fetch settled the mailbox's news, so its notice may be of news already fetched, and would have the
            // server asked a second time for them. News still there are in the next bulletin too.
            if self.in_flight.contains_key(&key) || fetched_meanwhile.contains(&key) {
                continue;
            }
            let wait = match notice {
                Notice::Quiet => None,
                Notice::News { ready_in } => Some((self.draw)(min, max).max(*ready_in)),
                Notice::Turn => Some((self.draw)(config.gap_min, config.gap_max)),
            };
            match wait {
                Some(wait) if !self.collecting.contains(&key) => {
                    self.due.insert(key, Some(now + wait));
                    self.collecting.insert(key);
                }
                Some(_) => {}
                None if joined || !self.collecting.contains(&key) => {
                    self.due.insert(key, None);
                    self.collecting.remove(&key);
                }
                // A collection already drawn stays: the fetch it waits for has not run.
                None => {}
            }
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

    /// Tests: the waits with no memory are `spread`'s instead of random.
    #[cfg(test)]
    pub(crate) fn with_spread(mut self, spread: Spread) -> Self {
        self.spread = spread;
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
        self.following.retain(|key| addresses.contains(key));
        self.collecting.retain(|key| addresses.contains(key));
        let new: Vec<[u8; 32]> = addresses.iter().filter(|key| !self.due.contains_key(*key)).copied().collect();
        if !self.met && !new.is_empty() {
            self.met = true;
            for key in new {
                let at = now + (self.draw)(self.config.opening_min, self.config.opening_max);
                self.due.insert(key, Some(at));
                self.opening.insert(key);
            }
            if std::mem::take(&mut self.refresh_at_opening) {
                self.refresh(now);
            }
            return;
        }
        for key in &new {
            self.due.insert(*key, None);
        }
        self.join_round(new, now);
    }

    /// The user asked to refresh: a round of all the polled addresses (those already in one keep their place). With
    /// the bulletin, it is downloaded now (unless a download is in progress) and the collections already drawn come
    /// forward into the usual window; an address without news is not fetched. Before the first bulletin has been
    /// read, what it brings is collected in the usual window too, not the backlog's: the user is waiting for it.
    pub fn refresh(&mut self, now: Instant) {
        let polled: Vec<[u8; 32]> = self.due.keys().filter(|key| !self.following.contains(*key)).copied().collect();
        self.join_round(polled, now);
        self.first_read = false;
        if self.bulletin != BulletinState::On {
            return;
        }
        if self.bulletin_at.is_some() {
            self.bulletin_at = Some(now);
        }
        for key in &self.collecting {
            let soon = now + (self.draw)(self.config.collect_min, self.config.collect_max);
            if let Some(Some(due)) = self.due.get_mut(key) {
                *due = (*due).min(soon);
            }
        }
    }

    /// The next fetch and when it may start: the round's next address (the first at the round's start, the others
    /// after the gap), or an address whose own moment (never before the gap, except an opening's first fetch whose
    /// moment came after the last fetch ended) comes sooner. While fetches are in progress, never before all of them
    /// have gone `stuck_after` without progress, and never one of their addresses. An address found busy waits for its
    /// retry, and the round's next ones go before it meanwhile. An address the bulletin sent to collect goes at its
    /// own moment whatever the others do. `None` without addresses, with `max_in_flight` fetches in progress, or
    /// while the first download of the bulletin has not answered.
    pub fn next(&self) -> Option<([u8; 32], Instant)> {
        if self.in_flight.len() >= self.config.max_in_flight || self.bulletin == BulletinState::Unknown {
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
            .map(|(at, _, key)| (key, not_before(at), at));
        let own = self
            .due
            .iter()
            .filter(|(key, _)| idle(key))
            .filter_map(|(key, due)| due.map(|due| (retry(key, due), *key)))
            .map(|(due, key)| {
                if self.collecting.contains(&key) {
                    return (due, due, due, key);
                }
                let own_moment = self.opening.contains(&key) && due >= self.last_end;
                // Those held by the same gap go in the order of their moments.
                let at = if own_moment { due } else { due.max(self.free_at) };
                (not_before(at), at, due, key)
            })
            .min()
            .map(|(start, at, _, key)| (key, start, at));
        // By when each may really start; those held alike, in the order of their moments, the round's turn first.
        let next = match (turn, own) {
            (Some(turn), Some(own)) if (own.1, own.2) < (turn.1, turn.2) => Some(own),
            (Some(turn), _) => Some(turn),
            (None, own) => own,
        };
        next.map(|(key, start, _)| (key, start))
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
    /// An address that follows the bulletin waits for its next notice instead, and holds nobody back.
    pub fn fetched(&mut self, addr_key: [u8; 32], now: Instant) {
        self.in_flight.remove(&addr_key);
        if self.bulletin_at.is_none() {
            self.fetched_since_asked.insert(addr_key);
        }
        self.from_round.remove(&addr_key);
        self.opening.remove(&addr_key);
        if self.following.contains(&addr_key) {
            self.collecting.remove(&addr_key);
            if let Some(due) = self.due.get_mut(&addr_key) {
                *due = None;
            }
            return;
        }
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
    /// Downloads the server's bulletin of news (`full`: the one that goes furthest back) and reads it for the
    /// addresses. Without one (the default), every address is polled.
    fn news(&self, _full: bool) -> BoxFuture<'_, News> {
        Box::pin(async { News::Unsupported })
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
/// them short), so the loop never leaves one behind. The loop starts with a refresh, as soon as it meets its
/// addresses ([`Schedule::refreshing_at_opening`]).
pub async fn poll(mailboxes: &dyn Mailboxes, config: ScheduleConfig, signals: Signals<'_>, live: impl Fn() -> bool) {
    poll_with(mailboxes, Schedule::new(config, Instant::now()).refreshing_at_opening(), signals, live).await;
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
    // The download of the bulletin in progress, if any. Dropped (cut short) when the loop ends.
    let mut asks = FuturesUnordered::new();
    while running(&signals.stop) {
        if let Some(addresses) = mailboxes.addresses().await {
            schedule.track(&addresses, Instant::now());
        }
        if signals.refresh.swap(false, Ordering::SeqCst) {
            schedule.refresh(Instant::now());
        }
        note_progress(mailboxes, &mut schedule);
        let next = schedule.next();
        let ask = schedule.bulletin_due();
        let due = tokio::select! {
            () = sleep_until(next.map(|(_, at)| at)) => Some(()),
            () = sleep_until(ask.map(|(at, _)| at)) => {
                if let Some((_, full)) = ask {
                    schedule.asking(full);
                    asks.push(mailboxes.news(full));
                }
                None
            }
            Some(news) = asks.next(), if !asks.is_empty() => {
                schedule.told(news, Instant::now());
                None
            }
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
