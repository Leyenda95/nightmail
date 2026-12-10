//! When the copies of sent mail go to the sender's own address. Each delivered mail queues a copy
//! (`Outbox`, store `sent_copies`) that goes at a random moment between 5 minutes and 6 hours later,
//! so the server does not see «Y receives» and «X receives» together. The opening and the lock add two more:
//!
//! - **Opening and unlocking**: up to `trigger_max` copies already `trigger_min_age` old (queued before, still
//!   waiting; [`SentCopyConfig::trigger_picks`]) each draw a moment in `[0, open_max]` after the session loop starts,
//!   instead of waiting for their own. The rest keep their own moment, and those whose moment has already passed draw a
//!   new one, `[min_delay, max_delay]` from the opening, so an opening never sends more than `trigger_max`.
//! - **Locking**: up to `trigger_max` such copies go behind the lock screen, a few random minutes apart, with the read
//!   marks (`app`: the lock's work). The rest wait for their moment in a later session, or the next trigger.
//! - **During the session**: each at its own moment, never two in a row closer than `[gap_min, gap_max]`.
//! - **After the computer slept** (the clock moved more than `clock_jump` since the loop last looked): as a new
//!   opening, so the copies whose moment fell while it slept do not all go on waking up.
//! - A copy that does not go is tried again later, waiting longer each time ([`SentCopyConfig::retry_wait`], up to
//!   `max_delay` between tries) for as long as it takes; neither trigger takes it before its new moment. Only an answer
//!   that will not change (a malformed request, the box does not exist, too large) gives it up.
//!
//! Each copy is an ordinary anonymous delivery (`MailboxClient::deliver`) on a Tor circuit of its own, never at a
//! mailbox's fetch, so its timing says nothing that an incoming mail's would not. The same timings on every network.

use std::collections::HashMap;
use std::time::Duration;

use super::random_between;
use super::schedule::Draw;
use crate::store::PendingCopy;

/// Sent-copy timings (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SentCopyConfig {
    pub min_delay: Duration,
    pub max_delay: Duration,
    pub open_max: Duration,
    pub gap_min: Duration,
    pub gap_max: Duration,
    /// The first retry waits between this and twice this; each next one twice as long, up to `max_delay`.
    pub retry_base: Duration,
    /// How old a copy must be (since it was queued) to go at an opening or a lock instead of at its own moment.
    pub trigger_min_age: Duration,
    /// At most this many copies go at one opening or one lock.
    pub trigger_max: usize,
    /// Longest sleep of the session loop before it looks at the queue again (a copy queued meanwhile).
    pub poll: Duration,
    /// More than this between two looks of the loop means the computer slept (or the clock jumped ahead): the next
    /// look is a new opening.
    pub clock_jump: Duration,
}

const MINUTE: Duration = Duration::from_secs(60);

impl SentCopyConfig {
    /// 5 minutes to 6 hours. Provisional: at an opening or a lock only copies
    /// 30 minutes old, at most 3, those of an opening within its first 5 minutes; at least 30 seconds to 2 minutes
    /// between two copies; retries from 5 minutes doubling up to 6 hours, with no limit of tries. The loop looks every
    /// minute, so 6 minutes without a look means the computer slept.
    pub const DEFAULT: Self = Self {
        min_delay: Duration::from_secs(5 * 60),
        max_delay: Duration::from_secs(6 * 3600),
        open_max: Duration::from_secs(5 * 60),
        gap_min: Duration::from_secs(30),
        gap_max: Duration::from_secs(2 * 60),
        retry_base: Duration::from_secs(5 * 60),
        trigger_min_age: Duration::from_secs(30 * 60),
        trigger_max: 3,
        poll: MINUTE,
        clock_jump: Duration::from_secs(6 * 60),
    };

    /// When a copy queued `now` (local Unix seconds) goes: a random moment in `[min_delay, max_delay]`.
    pub fn due_at(&self, now: i64) -> i64 {
        now.saturating_add(seconds(random_between(self.min_delay, self.max_delay)))
    }

    /// The copies (any order) that go at an opening or a lock at `now` (local Unix seconds): queued at least
    /// `trigger_min_age` ago, not waiting after a failure for a moment still to come, the oldest first, at most
    /// `trigger_max`.
    pub fn trigger_picks(&self, copies: &[PendingCopy], now: i64) -> Vec<PendingCopy> {
        let queued_by = now.saturating_sub(seconds(self.trigger_min_age));
        let mut picks: Vec<PendingCopy> = copies
            .iter()
            .filter(|copy| copy.queued_at <= queued_by && (copy.attempts == 0 || copy.due_at <= now))
            .copied()
            .collect();
        picks.sort_by_key(|copy| (copy.queued_at, copy.sent_id));
        picks.truncate(self.trigger_max);
        picks
    }

    /// The wait before trying again a copy that has failed `attempts` times before this one.
    pub fn retry_wait(&self, attempts: u32) -> Duration {
        let base = self.retry_base.saturating_mul(1 << attempts.min(16)).min(self.max_delay);
        random_between(base, base.saturating_mul(2).min(self.max_delay))
    }
}

impl Default for SentCopyConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The longest a copy's read mark waits, set ahead, after the copy is downloaded.
pub const COPY_MARK_DELAY_MAX: Duration = Duration::from_secs(3 * 3600);

/// How far ahead (seconds) a downloaded copy's read mark is set: a random moment in `[0, COPY_MARK_DELAY_MAX]`. With
/// the read marks' own wait on top, the server does not see every copy read within the hour of its arrival.
pub fn copy_mark_delay() -> i64 {
    seconds(random_between(Duration::ZERO, COPY_MARK_DELAY_MAX))
}

fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// What the session loop does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Deliver this copy now.
    Deliver(PendingCopy),
    /// Nothing due: look again after this long.
    Wait(Duration),
}

/// When each waiting copy goes, for one session loop (a new one at each opening and unlock).
pub struct CopyClock {
    config: SentCopyConfig,
    draw: Draw,
    /// The opening's draw has been made.
    opened: bool,
    /// Copies that were old enough at the opening: their moment in its window (local Unix seconds).
    opening: HashMap<i64, i64>,
    /// No copy goes before this (the gap after the last one).
    not_before: i64,
    /// When the loop last looked or finished a delivery (local Unix seconds), to tell that the computer slept.
    last_seen: Option<i64>,
}

impl CopyClock {
    pub fn new(config: SentCopyConfig) -> Self {
        let opening = HashMap::new();
        Self { config, draw: random_between, opened: false, opening, not_before: i64::MIN, last_seen: None }
    }

    /// Tests: draws with `draw` instead of at random.
    #[cfg(test)]
    pub(crate) fn with_draw(mut self, draw: Draw) -> Self {
        self.draw = draw;
        self
    }

    /// With the copies waiting (any order) at `now` (local Unix seconds): the one to deliver now, or how long to wait.
    pub fn next(&mut self, copies: &[PendingCopy], now: i64) -> Next {
        if self.last_seen.is_some_and(|seen| now.saturating_sub(seen) > seconds(self.config.clock_jump)) {
            // The computer slept: a new opening, so at most `trigger_max` of the copies whose moment passed meanwhile
            // go now, and the rest draw a new moment.
            self.opened = false;
            self.opening.clear();
        }
        self.last_seen = Some(now);
        if !self.opened {
            self.opened = true;
            let picks = self.config.trigger_picks(copies, now);
            for copy in &picks {
                let at = now.saturating_add(seconds((self.draw)(Duration::ZERO, self.config.open_max)));
                self.opening.insert(copy.sent_id, at);
            }
            // Overdue and not a pick: a new moment of its own, so the opening never sends more than the picks.
            for copy in copies.iter().filter(|copy| copy.due_at <= now && !picks.contains(copy)) {
                let at = now.saturating_add(seconds((self.draw)(self.config.min_delay, self.config.max_delay)));
                self.opening.insert(copy.sent_id, at);
            }
        }
        let at = |copy: &PendingCopy| self.opening.get(&copy.sent_id).copied().unwrap_or(copy.due_at);
        let Some(first) = copies.iter().min_by_key(|copy| (at(copy), copy.sent_id)) else {
            return Next::Wait(self.config.poll);
        };
        let when = at(first).max(self.not_before);
        if when <= now {
            return Next::Deliver(*first);
        }
        let wait = Duration::from_secs(u64::try_from(when - now).unwrap_or(u64::MAX));
        Next::Wait(wait.min(self.config.poll))
    }

    /// A delivery of `sent_id` was made at `now` (whatever came of it: a failure has its new moment in the store).
    pub fn delivered(&mut self, sent_id: i64, now: i64) {
        self.opening.remove(&sent_id);
        // A slow delivery (Tor) is not the computer sleeping.
        self.last_seen = Some(now);
        let gap = (self.draw)(self.config.gap_min, self.config.gap_max);
        self.not_before = now.saturating_add(seconds(gap));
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

    fn copy(sent_id: i64, queued_at: i64, due_at: i64) -> PendingCopy {
        PendingCopy { sent_id, addr_key: [7; 32], to_addr_key: [9; 32], queued_at, due_at, attempts: 0 }
    }

    const NOW: i64 = 1_000_000;

    #[test]
    fn a_copy_is_due_between_five_minutes_and_six_hours_later() {
        let config = SentCopyConfig::DEFAULT;
        for _ in 0..200 {
            let due = config.due_at(NOW);
            assert!((NOW + 300..=NOW + 6 * 3600).contains(&due), "{due}");
        }
    }

    #[test]
    fn a_trigger_takes_the_three_oldest_copies_half_an_hour_old_and_none_waiting_after_a_failure() {
        let config = SentCopyConfig::DEFAULT;
        let old = |id, age| copy(id, NOW - age, NOW + 3600);
        let copies = [old(1, 1800), old(2, 1799), old(3, 7200), old(4, 3600), old(5, 2000)];
        let picks: Vec<i64> = config.trigger_picks(&copies, NOW).iter().map(|c| c.sent_id).collect();
        assert_eq!(picks, [3, 4, 5], "the oldest three; the fourth waits, the one queued 29:59 ago too");
        let failed = PendingCopy { attempts: 1, ..old(6, 9000) };
        let retry_due = PendingCopy { attempts: 4, due_at: NOW, ..old(7, 9000) };
        let picks: Vec<i64> = config.trigger_picks(&[failed, retry_due], NOW).iter().map(|c| c.sent_id).collect();
        assert_eq!(picks, [7], "one that failed waits for its own new moment, unless that has come");
    }

    #[test]
    fn during_the_session_each_copy_waits_for_its_own_moment() {
        let mut clock = CopyClock::new(SentCopyConfig::DEFAULT).with_draw(least);
        let fresh = copy(1, NOW, NOW + 1000);
        assert_eq!(clock.next(&[fresh], NOW), Next::Wait(MINUTE), "not due: the loop looks again within a minute");
        assert_eq!(clock.next(&[fresh], NOW + 999), Next::Wait(Duration::from_secs(1)));
        assert_eq!(clock.next(&[fresh], NOW + 1000), Next::Deliver(fresh));
        assert_eq!(clock.next(&[], NOW), Next::Wait(MINUTE), "nothing waiting");
    }

    #[test]
    fn at_the_opening_old_copies_draw_a_moment_in_its_window_and_fresh_ones_do_not() {
        let mut clock = CopyClock::new(SentCopyConfig::DEFAULT).with_draw(most);
        let old = copy(1, NOW - 1800, NOW + 5 * 3600);
        let fresh = copy(2, NOW - 1799, NOW + 1);
        assert_eq!(clock.next(&[old, fresh], NOW), Next::Wait(Duration::from_secs(1)));
        assert_eq!(clock.next(&[old, fresh], NOW + 1), Next::Deliver(fresh), "the fresh one keeps its own moment");
        clock.delivered(2, NOW + 1);
        assert_eq!(clock.next(&[old], NOW + 299), Next::Wait(Duration::from_secs(1)), "the old one: 5 minutes at most");
        assert_eq!(clock.next(&[old], NOW + 300), Next::Deliver(old), "not 5 hours");
        let overdue = copy(3, NOW - 7 * 3600, NOW - 3600);
        let mut soon = CopyClock::new(SentCopyConfig::DEFAULT).with_draw(least);
        assert_eq!(soon.next(&[overdue], NOW), Next::Deliver(overdue), "drawn at 0: at once");
    }

    #[test]
    fn at_the_opening_overdue_copies_beyond_the_three_picks_draw_a_moment_of_their_own() {
        let mut clock = CopyClock::new(SentCopyConfig::DEFAULT).with_draw(least);
        let overdue: Vec<PendingCopy> = (1..=5).map(|id| copy(id, NOW - 7200 - id, NOW - 60)).collect();
        let young = copy(6, NOW - 600, NOW - 60);
        let mut all = overdue.clone();
        all.push(young);
        let mut sent = Vec::new();
        let mut now = NOW;
        while let Next::Deliver(copy) = clock.next(&all, now) {
            sent.push(copy.sent_id);
            all.retain(|c| c.sent_id != copy.sent_id);
            clock.delivered(copy.sent_id, now);
            now += 30;
        }
        assert_eq!(sent, [3, 4, 5], "only the three oldest, never all the overdue ones");
        assert_eq!(clock.next(&all, NOW + 299), Next::Wait(Duration::from_secs(1)), "the rest: 5 minutes at least");
    }

    #[test]
    fn after_a_jump_of_the_clock_only_three_go() {
        let mut clock = CopyClock::new(SentCopyConfig::DEFAULT).with_draw(least);
        assert_eq!(clock.next(&[], NOW), Next::Wait(MINUTE), "the opening, with nothing waiting yet");
        // Five copies whose moments all fall while the computer sleeps for three hours.
        let mut all: Vec<PendingCopy> = (1..=5).map(|id| copy(id, NOW - id, NOW + 600 * id)).collect();
        let woke = NOW + 3 * 3600;
        let mut sent = Vec::new();
        let mut now = woke;
        while let Next::Deliver(copy) = clock.next(&all, now) {
            sent.push(copy.sent_id);
            all.retain(|c| c.sent_id != copy.sent_id);
            clock.delivered(copy.sent_id, now);
            now += 30;
        }
        assert_eq!(sent, [3, 4, 5], "only the three oldest, as at an opening");
        assert_eq!(clock.next(&all, woke + 299), Next::Wait(Duration::from_secs(1)), "the rest: a new moment");
    }

    #[test]
    fn a_normal_minute_step_or_a_slow_delivery_is_not_a_jump() {
        // Drawn at the most: a new opening would hold the fifth copy back for six hours.
        let mut clock = CopyClock::new(SentCopyConfig::DEFAULT).with_draw(most);
        assert_eq!(clock.next(&[], NOW), Next::Wait(MINUTE), "the opening, with nothing waiting yet");
        // Queued after the opening, all due within the hour. The loop looks every minute, and each delivery takes ten
        // minutes.
        let mut all: Vec<PendingCopy> = (1..=5).map(|id| copy(id, NOW + id, NOW + 1800 + id)).collect();
        let mut sent = Vec::new();
        let mut now = NOW;
        while now < NOW + 6 * 3600 && !all.is_empty() {
            match clock.next(&all, now) {
                Next::Deliver(copy) => {
                    sent.push(copy.sent_id);
                    all.retain(|c| c.sent_id != copy.sent_id);
                    now += 600;
                    clock.delivered(copy.sent_id, now);
                }
                Next::Wait(wait) => now += i64::try_from(wait.as_secs()).unwrap(),
            }
        }
        assert_eq!(sent, [1, 2, 3, 4, 5], "each at its own moment, none held back as at an opening");
    }

    #[test]
    fn two_copies_never_go_one_right_after_the_other() {
        let mut clock = CopyClock::new(SentCopyConfig::DEFAULT).with_draw(least);
        let (a, b) = (copy(1, NOW, NOW), copy(2, NOW, NOW));
        assert_eq!(clock.next(&[], NOW - 1), Next::Wait(MINUTE), "the opening, with nothing waiting yet");
        assert_eq!(clock.next(&[a, b], NOW), Next::Deliver(a));
        clock.delivered(1, NOW);
        assert_eq!(clock.next(&[b], NOW), Next::Wait(Duration::from_secs(30)), "the gap after the last one");
        assert_eq!(clock.next(&[b], NOW + 30), Next::Deliver(b));
    }

    #[test]
    fn a_failure_waits_longer_each_time_up_to_six_hours() {
        let config = SentCopyConfig::DEFAULT;
        for _ in 0..50 {
            assert!((Duration::from_secs(300)..=Duration::from_secs(600)).contains(&config.retry_wait(0)));
            assert!((Duration::from_secs(1200)..=Duration::from_secs(2400)).contains(&config.retry_wait(2)));
            assert_eq!(config.retry_wait(30), config.max_delay);
        }
    }
}
