//! When each address is fetched: one by one, each at its own random moment, so the server never
//! sees a profile's addresses arrive together.
//!
//! - **Its own period**: after each fetch, an address waits a random time in `[period_min, period_max]` (10 to 30 s),
//!   drawn again every time. Addresses do not share a cycle: each one has its own clock.
//! - **One at a time**: a fetch never starts while another runs, and after one ends the next one (of any address)
//!   waits a random gap in `[gap_min, gap_max]` (0 to 10 s). Two addresses due at the same moment are fetched one
//!   after the other, that gap apart.
//! - **A round of all of them** (opening, unlocking and "Refresh"): every address once, one by
//!   one, in a fresh random order; the first one after a random `[0, start_max]` (0 to 10 s), each next one the gap
//!   above after the previous one. Then each goes on with its own period. Opening and unlocking start one (a new loop
//!   meets all its addresses for the first time); an address that appears later (created, restored) joins it the same
//!   way, so its first fetch is within some 10 s. A round never delays anything: an address whose own moment comes
//!   before its turn is fetched then and leaves the round.
//!
//! Each address keeps its own Tor circuit ([`crate::transport::Isolation`], one path per mailbox): what is spread here
//! is the time; the paths were already apart.
//!
//! The same timings on every network (the local devnet included): what the server sees does not depend on where it
//! runs. [`poll`] is the loop; it ends when the session stops (a lock), which also cuts a fetch in progress
//! ([`super::sync::MailSync::interrupt`]).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use super::inbox::BoxFuture;
use super::{random_below, random_between};

/// Polling timings (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduleConfig {
    /// Wait between two fetches of the same address, drawn again each time.
    pub period_min: Duration,
    pub period_max: Duration,
    /// The first fetch of a round of all the addresses is somewhere in `[0, start_max]`.
    pub start_max: Duration,
    /// Between the end of one fetch and the start of the next (any address).
    pub gap_min: Duration,
    pub gap_max: Duration,
}

impl ScheduleConfig {
    /// Each address every 10 to 30 s; a round starts within 10 s; 0 to
    /// 10 s between two fetches.
    pub const DEFAULT: Self = Self {
        period_min: Duration::from_secs(10),
        period_max: Duration::from_secs(30),
        start_max: Duration::from_secs(10),
        gap_min: Duration::ZERO,
        gap_max: Duration::from_secs(10),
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
}

/// Fisher-Yates, with the system's randomness.
fn shuffle(keys: &mut [[u8; 32]]) {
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
        self.round.extend(keys);
    }

    /// Tests: draws with `draw` instead of at random (e.g. always the minimum, to make addresses collide).
    #[cfg(test)]
    pub(crate) fn with_draw(mut self, draw: Draw) -> Self {
        self.draw = draw;
        self
    }

    /// Follows exactly `addresses`: new ones join the round (so at opening, all of them), one that is gone is
    /// forgotten.
    pub fn track(&mut self, addresses: &[[u8; 32]], now: Instant) {
        self.due.retain(|key, _| addresses.contains(key));
        self.round.retain(|key| addresses.contains(key));
        let new: Vec<[u8; 32]> = addresses.iter().filter(|key| !self.due.contains_key(*key)).copied().collect();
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
    /// after the gap), or an address whose own moment (never before the gap) comes sooner. `None` without addresses.
    pub fn next(&self) -> Option<([u8; 32], Instant)> {
        let turn = self.round.front().map(|key| (*key, self.round_from.unwrap_or(self.free_at)));
        let own = self
            .due
            .iter()
            .filter_map(|(key, due)| due.map(|due| (due, *key)))
            .min()
            .map(|(due, key)| (key, due.max(self.free_at)));
        match (turn, own) {
            (Some(turn), Some(own)) if own.1 < turn.1 => Some(own),
            (Some(turn), _) => Some(turn),
            (None, own) => own,
        }
    }

    /// `addr_key` was fetched (the fetch ended at `now`): it leaves the round, its next one is in a new random period,
    /// and a gap before any other.
    pub fn fetched(&mut self, addr_key: [u8; 32], now: Instant) {
        if self.round.contains(&addr_key) {
            self.round_from = None;
        }
        self.round.retain(|key| *key != addr_key);
        if let Some(due) = self.due.get_mut(&addr_key) {
            *due = Some(now + (self.draw)(self.config.period_min, self.config.period_max));
        }
        self.free_at = now + (self.draw)(self.config.gap_min, self.config.gap_max);
    }
}

/// What [`poll`] fetches.
pub trait Mailboxes: Send + Sync {
    /// The addresses to fetch now; `None` if they could not be read (the schedule stays as it was).
    fn addresses(&self) -> BoxFuture<'_, Option<Vec<[u8; 32]>>>;
    /// Fetches one address (not called once the session has stopped).
    fn fetch(&self, addr_key: [u8; 32]) -> BoxFuture<'_, ()>;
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
/// before each fetch, so a lock during a wait starts nothing).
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
    while running(&signals.stop) {
        if let Some(addresses) = mailboxes.addresses().await {
            schedule.track(&addresses, Instant::now());
        }
        if signals.refresh.swap(false, Ordering::SeqCst) {
            schedule.refresh(Instant::now());
        }
        let next = schedule.next();
        let due = tokio::select! {
            () = sleep_until(next.map(|(_, at)| at)) => next.map(|(key, _)| key),
            () = signals.wake.notified() => None,
            changed = signals.stop.changed() => {
                if changed.is_err() {
                    return;
                }
                None
            }
        };
        let Some(key) = due else { continue };
        if !running(&signals.stop) {
            return;
        }
        mailboxes.fetch(key).await;
        schedule.fetched(key, Instant::now());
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
