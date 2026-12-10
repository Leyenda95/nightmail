//! When a mailbox's read marks go up to the server: in batches at random moments and when the
//! app opens, never as the user reads, so the server cannot tell when someone reads. The lock adds one more: what
//! is still waiting goes up behind the lock screen, the mailboxes a few random minutes apart.
//!
//! The numbers depend on the privacy mode ([`super::privacy`]): [`ReadMarksConfig::PRIVATE`] or
//! [`ReadMarksConfig::MAXIMUM`], read at every draw ([`ReadMarksTimer::follow`]).
//!
//! - **Never fresh**: only marks set at least `min_age` ago (30 seconds in «Privado», 5 minutes in «Máxima
//!   privacidad») ever go, at a lock and an opening too, so a read followed by a lock or an unlock does
//!   not reach the server at once.
//! - **Opening and unlocking**: marks left from before go up at a random moment in `[0, open_max]` after the mailbox's
//!   first fetch of the session, each mailbox drawing its own, so they do not arrive together.
//! - **During the session**: a mailbox whose marks change waits a random time in `[later_min, later_max]`; whatever
//!   changes meanwhile goes in the same batch if old enough by then, otherwise in the next one.
//! - **Locking**: the mailboxes with marks waiting, in a random order, the first after `[0, lock_first_max]` and each
//!   next one `[lock_gap_min, lock_gap_max]` after the previous one ([`ReadMarksConfig::lock_pause`]).
//! - A batch that fails is tried again after `[retry_min, retry_max]`. A server that does not know read marks (an older one:
//!   `NotFound`) is not asked again for that mailbox until the next opening or unlock.
//!
//! Each batch goes at the mailbox's own turn ([`super::schedule`]) on its own Tor circuit, like its reads. The same
//! timings on every network.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use super::random_between;
use super::schedule::Draw;

/// Read-mark timings (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadMarksConfig {
    pub min_age: Duration,
    pub open_max: Duration,
    pub later_min: Duration,
    pub later_max: Duration,
    pub retry_min: Duration,
    pub retry_max: Duration,
    pub lock_first_max: Duration,
    pub lock_gap_min: Duration,
    pub lock_gap_max: Duration,
}

const MINUTE: Duration = Duration::from_secs(60);

impl ReadMarksConfig {
    /// «Máxima privacidad», the timings of before the modes: never a mark less than 5 minutes old; within 5 minutes of
    /// opening; 5 to 60 minutes after a change; at a lock, the first mailbox within a minute and 1 to 3 minutes between
    /// mailboxes; a failure tried again in 1 to 5 minutes.
    pub const MAXIMUM: Self = Self {
        min_age: Duration::from_secs(5 * 60),
        open_max: Duration::from_secs(5 * 60),
        later_min: Duration::from_secs(5 * 60),
        later_max: Duration::from_secs(60 * 60),
        retry_min: MINUTE,
        retry_max: Duration::from_secs(5 * 60),
        lock_first_max: MINUTE,
        lock_gap_min: MINUTE,
        lock_gap_max: Duration::from_secs(3 * 60),
    };

    /// «Privado»: 30 seconds to 3 minutes after a change, and never a mark less than
    /// 30 seconds old; within 2 minutes of opening; at a lock, the first mailbox within 20 seconds and 10 to 30 seconds
    /// between mailboxes. Retries as in «Máxima privacidad».
    pub const PRIVATE: Self = Self {
        min_age: Duration::from_secs(30),
        open_max: Duration::from_secs(2 * 60),
        later_min: Duration::from_secs(30),
        later_max: Duration::from_secs(3 * 60),
        lock_first_max: Duration::from_secs(20),
        lock_gap_min: Duration::from_secs(10),
        lock_gap_max: Duration::from_secs(30),
        ..Self::MAXIMUM
    };

    /// The latest moment (local Unix seconds) a mark may have been set to go at `now`: `min_age` before.
    pub fn queued_by(&self, now: i64) -> i64 {
        now.saturating_sub(i64::try_from(self.min_age.as_secs()).unwrap_or(i64::MAX))
    }

    /// The wait before the `index`-th mailbox (from 0) of a lock's batches.
    pub fn lock_pause(&self, index: usize) -> Duration {
        if index == 0 {
            random_between(Duration::ZERO, self.lock_first_max)
        } else {
            random_between(self.lock_gap_min, self.lock_gap_max)
        }
    }
}

impl Default for ReadMarksConfig {
    fn default() -> Self {
        Self::PRIVATE
    }
}

/// The clock read marks are set and aged by, in local Unix seconds. The system time is read once,
/// at the first use in this process, and from there this clock moves with the monotonic clock only: changing the system
/// time while the app runs (a time sync after sleep, the user setting the clock) never makes a mark look older than it
/// is, so a mark just set never passes for 5 minutes old, nor does a mark wait longer because the time went back. A
/// mark is set at the later of this clock and the system time ([`MarkClock::set_at`]): a monotonic clock that stood
/// still while the computer slept does not make it look old after a restart either (each start reads the system time
/// again). What is left: the system time moved ahead only makes the marks set after it wait longer, until the next
/// start; a change between two runs of the app cannot be seen.
#[derive(Debug, Clone, Copy)]
struct MarkClock {
    /// The system time (since the Unix epoch) at `at`.
    wall: Duration,
    at: std::time::Instant,
}

impl MarkClock {
    fn now(&self, at: std::time::Instant) -> i64 {
        unix_seconds(self.wall + at.saturating_duration_since(self.at))
    }

    /// When a mark set at `at` is set, `wall` being the system time then: never before either.
    fn set_at(&self, wall: Duration, at: std::time::Instant) -> i64 {
        self.now(at).max(unix_seconds(wall))
    }
}

fn unix_seconds(time: Duration) -> i64 {
    i64::try_from(time.as_secs()).unwrap_or(i64::MAX)
}

fn system_time() -> Duration {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default()
}

fn mark_clock() -> MarkClock {
    static CLOCK: std::sync::OnceLock<MarkClock> = std::sync::OnceLock::new();
    *CLOCK.get_or_init(|| MarkClock { wall: system_time(), at: std::time::Instant::now() })
}

/// Now by the read marks' clock ([`MarkClock`]): what a mark's age is measured against ([`ReadMarksConfig::queued_by`],
/// "set by now").
pub fn mark_now() -> i64 {
    mark_clock().now(std::time::Instant::now())
}

/// When a mark set now is set ([`MarkClock::set_at`]).
pub fn mark_set_now() -> i64 {
    mark_clock().set_at(system_time(), std::time::Instant::now())
}

/// When each mailbox's marks are due, for one mail loop (a new loop at each opening and unlock starts afresh).
pub struct ReadMarksTimer {
    config: Mutex<ReadMarksConfig>,
    draw: Draw,
    /// Mailboxes already met in this loop: marks found at the first meeting are from before it opened.
    met: Mutex<HashSet<[u8; 32]>>,
    /// When each mailbox with marks waiting sends them.
    due: Mutex<HashMap<[u8; 32], Instant>>,
    /// Mailboxes whose server does not know read marks: not asked again in this loop.
    refused: Mutex<HashSet<[u8; 32]>>,
    /// Mailboxes whose moment in `due` is a retry after a failure: a mode switch keeps it (retries are the same in
    /// both modes).
    retrying: Mutex<HashSet<[u8; 32]>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl ReadMarksTimer {
    pub fn new(config: ReadMarksConfig) -> Self {
        let config = Mutex::new(config);
        let (met, due, refused, retrying) = Default::default();
        Self { config, draw: random_between, met, due, refused, retrying }
    }

    /// The privacy mode's timings now (read before every draw). Changed (the mode switched): the moments drawn under
    /// the old numbers are dropped, and each mailbox draws again with the new ones at its next turn, from the session's
    /// own window (it was met before), so nothing goes because of the switch itself. A retry after a failure keeps
    /// its moment.
    pub fn follow(&self, config: ReadMarksConfig) {
        let mut current = lock(&self.config);
        if *current != config {
            *current = config;
            let retrying = lock(&self.retrying);
            lock(&self.due).retain(|addr_key, _| retrying.contains(addr_key));
        }
    }

    /// Tests: draws with `draw` instead of at random.
    #[cfg(test)]
    pub(crate) fn with_draw(mut self, draw: Draw) -> Self {
        self.draw = draw;
        self
    }

    /// At a turn of `addr_key` (`now`), with `waiting`: whether it has marks waiting, and `old`: whether some are at
    /// least `min_age` old. Whether to send those now. Old marks found at the first meeting (from before the opening)
    /// take the opening window; anything else the session's own window.
    pub fn is_due(&self, addr_key: [u8; 32], waiting: bool, old: bool, now: Instant) -> bool {
        // Read first: `follow` takes `config`, then `due`.
        let config = *lock(&self.config);
        let first = lock(&self.met).insert(addr_key);
        let mut due = lock(&self.due);
        if !waiting || lock(&self.refused).contains(&addr_key) {
            due.remove(&addr_key);
            // Not under `due`: `follow` takes `retrying`, then `due`.
            drop(due);
            lock(&self.retrying).remove(&addr_key);
            return false;
        }
        let (min, max) = if first && old {
            (Duration::ZERO, config.open_max)
        } else {
            (config.later_min, config.later_max)
        };
        let at = *due.entry(addr_key).or_insert_with(|| now + (self.draw)(min, max));
        old && now >= at
    }

    /// The server of `addr_key` does not know read marks: not asked again in this loop. Whether it is the first
    /// mailbox to say so (to log it once).
    pub fn refused(&self, addr_key: [u8; 32]) -> bool {
        let mut refused = lock(&self.refused);
        let first = refused.is_empty();
        refused.insert(addr_key);
        first
    }

    /// The batch went up: the next marks of this mailbox wait for their own moment.
    pub fn sent(&self, addr_key: [u8; 32]) {
        lock(&self.due).remove(&addr_key);
        lock(&self.retrying).remove(&addr_key);
    }

    /// The batch did not go up: tried again later.
    pub fn failed(&self, addr_key: [u8; 32], now: Instant) {
        let config = *lock(&self.config);
        let wait = (self.draw)(config.retry_min, config.retry_max);
        lock(&self.due).insert(addr_key, now + wait);
        lock(&self.retrying).insert(addr_key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn least(min: Duration, _max: Duration) -> Duration {
        min
    }

    fn most(_min: Duration, max: Duration) -> Duration {
        max
    }

    const A: [u8; 32] = [1; 32];
    const B: [u8; 32] = [2; 32];

    #[test]
    fn in_private_a_change_waits_thirty_seconds_to_three_minutes_and_marks_half_a_minute_old() {
        let t0 = Instant::now();
        let soon = ReadMarksTimer::new(ReadMarksConfig::PRIVATE).with_draw(least);
        assert!(!soon.is_due(A, false, false, t0));
        assert!(!soon.is_due(A, true, true, t0 + Duration::from_secs(10)), "a change: its moment is drawn");
        assert!(!soon.is_due(A, true, true, t0 + Duration::from_secs(10 + 29)));
        assert!(soon.is_due(A, true, true, t0 + Duration::from_secs(10 + 30)), "30 seconds at least");
        let late = ReadMarksTimer::new(ReadMarksConfig::PRIVATE).with_draw(most);
        assert!(!late.is_due(A, false, false, t0));
        assert!(!late.is_due(A, true, true, t0 + Duration::from_secs(10)));
        assert!(!late.is_due(A, true, true, t0 + Duration::from_secs(10 + 179)));
        assert!(late.is_due(A, true, true, t0 + Duration::from_secs(10 + 180)), "3 minutes at most");
        assert_eq!(ReadMarksConfig::PRIVATE.queued_by(1_000), 970, "30 seconds old");
        assert_eq!(ReadMarksConfig::default(), ReadMarksConfig::PRIVATE);
        for _ in 0..50 {
            assert!(ReadMarksConfig::PRIVATE.lock_pause(0) <= Duration::from_secs(20));
            let gap = ReadMarksConfig::PRIVATE.lock_pause(1);
            assert!((Duration::from_secs(10)..=Duration::from_secs(30)).contains(&gap));
        }
    }

    #[test]
    fn a_mode_switch_draws_the_waiting_moments_again_under_the_new_numbers() {
        let t0 = Instant::now();
        let timer = ReadMarksTimer::new(ReadMarksConfig::MAXIMUM).with_draw(most);
        assert!(!timer.is_due(A, false, false, t0));
        assert!(!timer.is_due(A, true, true, t0), "drawn: an hour away");
        timer.follow(ReadMarksConfig::MAXIMUM);
        assert!(!timer.is_due(A, true, true, t0 + Duration::from_secs(180)), "the same mode: still an hour away");
        timer.follow(ReadMarksConfig::PRIVATE);
        assert!(!timer.is_due(A, true, true, t0 + Duration::from_secs(200)), "drawn again now, not sent at once");
        assert!(timer.is_due(A, true, true, t0 + Duration::from_secs(200 + 180)), "within the new 3 minutes");
    }

    /// A mode switch keeps a retry's moment (retries are the same in both modes).
    #[test]
    fn a_mode_switch_keeps_a_retry_wait() {
        let t0 = Instant::now();
        let timer = ReadMarksTimer::new(ReadMarksConfig::PRIVATE).with_draw(most);
        assert!(!timer.is_due(A, false, false, t0));
        timer.failed(A, t0);
        timer.follow(ReadMarksConfig::MAXIMUM);
        assert!(!timer.is_due(A, true, true, t0 + Duration::from_secs(299)));
        assert!(timer.is_due(A, true, true, t0 + Duration::from_secs(300)), "the retry's 5 minutes, not an hour");
    }

    #[test]
    fn marks_from_before_the_opening_go_within_its_window_never_at_once_if_drawn_late() {
        let timer = ReadMarksTimer::new(ReadMarksConfig::MAXIMUM).with_draw(most);
        let t0 = Instant::now();
        assert!(!timer.is_due(A, true, true, t0), "the first meeting draws a moment in the opening window");
        assert!(!timer.is_due(A, true, true, t0 + Duration::from_secs(299)));
        assert!(timer.is_due(A, true, true, t0 + Duration::from_secs(300)));
        let soon = ReadMarksTimer::new(ReadMarksConfig::MAXIMUM).with_draw(least);
        assert!(soon.is_due(A, true, true, t0), "drawn at 0: at the first turn");
    }

    #[test]
    fn a_change_during_the_session_waits_its_own_random_time() {
        let timer = ReadMarksTimer::new(ReadMarksConfig::MAXIMUM).with_draw(least);
        let t0 = Instant::now();
        assert!(!timer.is_due(A, false, false, t0), "nothing waiting: nothing to send");
        assert!(!timer.is_due(A, true, true, t0 + Duration::from_secs(10)), "a change after the first meeting waits");
        assert!(!timer.is_due(A, true, true, t0 + Duration::from_secs(10 + 299)));
        assert!(timer.is_due(A, true, true, t0 + Duration::from_secs(10 + 300)), "5 minutes at least");
        timer.sent(A);
        assert!(!timer.is_due(A, true, true, t0 + Duration::from_secs(400)), "the next batch waits again");
    }

    #[test]
    fn each_mailbox_draws_its_own_moment_and_a_failure_waits_to_retry() {
        let timer = ReadMarksTimer::new(ReadMarksConfig::MAXIMUM).with_draw(least);
        let t0 = Instant::now();
        assert!(timer.is_due(A, true, true, t0));
        assert!(!timer.is_due(B, false, false, t0));
        assert!(!timer.is_due(B, true, true, t0 + Duration::from_secs(1)), "B met before with nothing: a later change");
        timer.failed(A, t0);
        assert!(!timer.is_due(A, true, true, t0 + Duration::from_secs(59)));
        assert!(timer.is_due(A, true, true, t0 + Duration::from_secs(60)), "retried after a minute at least");
    }

    #[test]
    fn fresh_marks_never_go_not_even_at_the_first_meeting() {
        let timer = ReadMarksTimer::new(ReadMarksConfig::MAXIMUM).with_draw(least);
        let t0 = Instant::now();
        assert!(!timer.is_due(A, true, false, t0), "only fresh marks at the opening: the session's own window");
        assert!(!timer.is_due(A, true, false, t0 + Duration::from_secs(300)), "due, but still none old enough");
        assert!(timer.is_due(A, true, true, t0 + Duration::from_secs(301)), "once old enough");
        assert_eq!(ReadMarksConfig::MAXIMUM.queued_by(1_000), 700, "5 minutes");
    }

    #[test]
    fn a_server_without_read_marks_is_not_asked_again_in_the_loop() {
        let timer = ReadMarksTimer::new(ReadMarksConfig::MAXIMUM).with_draw(least);
        let t0 = Instant::now();
        assert!(timer.is_due(A, true, true, t0));
        assert!(timer.refused(A), "the first one is logged");
        assert!(!timer.refused(B), "the next ones are not");
        assert!(!timer.is_due(A, true, true, t0 + Duration::from_secs(3600)));
        let next_loop = ReadMarksTimer::new(ReadMarksConfig::MAXIMUM).with_draw(least);
        assert!(next_loop.is_due(A, true, true, t0), "a new loop (unlock, start) asks again");
    }

    const T0: Duration = Duration::from_secs(1_900_000_000);
    const HOURS: Duration = Duration::from_secs(2 * 3600);

    fn seconds(time: Duration) -> i64 {
        i64::try_from(time.as_secs()).unwrap()
    }

    /// The system time jumping ahead (a time sync after sleep) right after a read does not make
    /// that mark look old, and a mark set after the jump waits longer, never less.
    #[test]
    fn a_system_time_moved_ahead_never_makes_a_fresh_mark_old() {
        let config = ReadMarksConfig::MAXIMUM;
        let start = std::time::Instant::now();
        let clock = MarkClock { wall: T0, at: start };
        let read = clock.set_at(T0, start);
        let (later, jumped) = (start + MINUTE, T0 + MINUTE + HOURS);
        assert!(config.queued_by(clock.now(later)) < read, "a minute old, not two hours");
        let after = clock.set_at(jumped, later);
        assert!(config.queued_by(clock.now(later + 4 * MINUTE)) < after);
        assert!(config.queued_by(clock.now(later + 3 * MINUTE)) < read, "still under 5 minutes old");
        assert!(config.queued_by(clock.now(start + 5 * MINUTE)) >= read, "goes once really 5 minutes old");
    }

    /// R2: the system time moved back does not hold a mark back either.
    #[test]
    fn a_system_time_moved_back_never_holds_a_mark() {
        let config = ReadMarksConfig::MAXIMUM;
        let start = std::time::Instant::now();
        let clock = MarkClock { wall: T0, at: start };
        let read = clock.set_at(T0, start);
        let after = clock.set_at(T0 + MINUTE - HOURS, start + MINUTE);
        assert_eq!(after, seconds(T0 + MINUTE), "set by the clock, not by the system time moved back");
        assert!(config.queued_by(clock.now(start + 5 * MINUTE)) >= read);
        assert!(config.queued_by(clock.now(start + 6 * MINUTE)) >= after);
    }

    /// A monotonic clock that stood still while the computer slept leaves this clock behind the system time: a mark is
    /// still set at the system time, so after a restart (which starts again from the system time) it does not look
    /// older than it is.
    #[test]
    fn a_mark_is_never_set_before_the_system_time() {
        let start = std::time::Instant::now();
        let clock = MarkClock { wall: T0, at: start };
        assert_eq!(clock.set_at(T0 + MINUTE + HOURS, start + MINUTE), seconds(T0 + MINUTE + HOURS));
        assert_eq!(clock.now(start + MINUTE), seconds(T0 + MINUTE));
    }

    #[test]
    fn the_lock_spreads_the_mailboxes_minutes_apart() {
        let config = ReadMarksConfig::MAXIMUM;
        for _ in 0..50 {
            assert!(config.lock_pause(0) <= MINUTE);
            let gap = config.lock_pause(1);
            assert!((MINUTE..=Duration::from_secs(180)).contains(&gap));
        }
    }
}
