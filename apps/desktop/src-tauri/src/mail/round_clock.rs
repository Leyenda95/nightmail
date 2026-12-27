//! The mail server's rounds as this session counts them: how long one lasts, and which one closed last by the
//! server's own clock. The app downloads the boxes of each round a few seconds after it closes ([`super::cover`]), so
//! it needs that clock and not this computer's.
//!
//! The server tells whole seconds, late by what the answer took: every time heard is one the server's clock had
//! already passed. The latest of them is kept, counted on from the monotonic clock, and what is worked out here is
//! never ahead of the server but for the drift of an hour. A time that says the clock heard before was well ahead
//! replaces it (the server's was set back).
//!
//! **A computer that slept**: on some systems the monotonic clock stops meanwhile, and the server's time would be
//! hours behind. This computer's own clock, which goes on, tells it ([`RoundClock::slept`]); it decides nothing else.
//!
//! **What this gives away.** The moments of the downloads follow the server's clock, the same for every installation.
//! Whoever runs the server can tell one of them another time, and see its downloads fall apart from the rest until it
//! hears the right one: each request goes on a Tor circuit of its own, so to go on lying to the same installation it
//! must know it by those very moments.

use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use tokio::time::Instant;

use super::random_between;

/// A time heard this much earlier than the clock held is a slow answer, not a clock set back.
const SLOW: Duration = Duration::from_secs(5);
/// This computer's clock went this much further than the monotonic one: it slept.
const SLEPT: Duration = Duration::from_secs(10);
/// Times past this one are no server's (the largest a signed request takes, `super::client`).
const MAX_TIME: u64 = (1 << 53) - 1;

#[derive(Clone, Copy)]
struct Heard {
    /// Unix time, as the server told it.
    told: Duration,
    at: Instant,
    wall: SystemTime,
}

impl Heard {
    fn now(&self) -> Duration {
        self.told + self.at.elapsed()
    }

    fn slept(&self) -> bool {
        self.wall.elapsed().is_ok_and(|wall| wall > self.at.elapsed() + SLEPT)
    }
}

#[derive(Default, Clone, Copy)]
struct State {
    /// Seconds in one of the server's rounds, if it has them and their files are to be followed.
    length: Option<u64>,
    heard: Option<Heard>,
}

#[derive(Default)]
pub struct RoundClock(Mutex<State>);

impl RoundClock {
    fn state(&self) -> State {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How long the server says its rounds are, in seconds (`None`: it has none to follow).
    pub fn set_length(&self, length: Option<u64>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).length = length.filter(|&length| length > 0);
    }

    /// The server said it is `told` (Unix seconds) now, on a request that says nothing of who asks.
    pub fn heard(&self, told: u64) {
        if told > MAX_TIME {
            return;
        }
        let told = Duration::from_secs(told);
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let better = |held: &Heard| !held.slept() && held.now() >= told && held.now() - told <= SLOW;
        if !state.heard.as_ref().is_some_and(better) {
            state.heard = Some(Heard { told, at: Instant::now(), wall: SystemTime::now() });
        }
    }

    /// Whether the computer slept since the time held was heard.
    pub fn slept(&self) -> bool {
        self.state().heard.is_some_and(|heard| heard.slept())
    }

    pub fn length(&self) -> Option<u64> {
        self.state().length
    }

    /// The round that closed last. `None` until the server has told both things.
    pub fn closed(&self) -> Option<u64> {
        let state = self.state();
        Some(state.heard?.now().as_secs() / state.length?)
    }

    /// Whether a list made at `now` (the server's time) may say that `round` was its last: the one closed then, or the
    /// one before while that is being published. Any other number could be a mark for whoever got it, since the next
    /// ones are asked for by theirs.
    pub fn fits(&self, round: u64, now: u64) -> bool {
        self.state().length.is_some_and(|length| (now / length).checked_sub(round).is_some_and(|behind| behind <= 1))
    }

    /// When to look at the rounds next: `after` (drawn within it) past the next whole multiple of `period`.
    pub fn next_turn(&self, period: Duration, after: (Duration, Duration)) -> Option<Instant> {
        let state = self.state();
        state.length?;
        let (now, period) = (state.heard?.now().as_millis(), period.as_millis().max(1));
        let left = u64::try_from(period - now % period).ok()?;
        Some(Instant::now() + Duration::from_millis(left) + random_between(after.0, after.1))
    }

    /// Tests: as if the computer had slept for `long`, with its monotonic clock stopped.
    #[cfg(test)]
    pub(crate) fn sleep(&self, long: Duration) {
        if let Some(heard) = self.0.lock().unwrap().heard.as_mut() {
            heard.wall -= long;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUND: Duration = Duration::from_secs(30);
    const AFTER: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(5));

    #[tokio::test(start_paused = true)]
    async fn a_turn_falls_one_to_five_seconds_after_a_round_closes_drawn_each_time() {
        let clock = RoundClock::default();
        clock.set_length(Some(30));
        assert_eq!((clock.closed(), clock.next_turn(ROUND, AFTER)), (None, None), "until the server tells its time");
        clock.heard(3_000_007);
        assert_eq!(clock.closed(), Some(100_000));
        let start = Instant::now();
        let mut offsets = std::collections::HashSet::new();
        for turn in 1..=100u64 {
            let at = clock.next_turn(ROUND, AFTER).unwrap();
            // From 3,000,007 the rounds close 23 s later and every 30 s from then on.
            let closes = start + Duration::from_secs(23 + 30 * (turn - 1));
            assert!(at >= closes + AFTER.0 && at <= closes + AFTER.1, "turn {turn}");
            offsets.insert((at - closes).as_millis());
            tokio::time::sleep_until(at).await;
            assert_eq!(clock.closed(), Some(100_000 + turn));
        }
        assert!(offsets.len() > 50, "drawn, not fixed: {}", offsets.len());
    }

    #[tokio::test(start_paused = true)]
    async fn the_latest_time_heard_stands_unless_the_server_was_set_back() {
        let clock = RoundClock::default();
        clock.set_length(Some(1));
        clock.heard(1000);
        tokio::time::advance(Duration::from_secs(10)).await;
        clock.heard(1007);
        assert_eq!(clock.closed(), Some(1010), "a slow answer");
        clock.heard(1012);
        assert_eq!(clock.closed(), Some(1012));
        clock.heard(900);
        assert_eq!(clock.closed(), Some(900), "a clock put right");
        clock.heard(u64::MAX);
        assert_eq!(clock.closed(), Some(900));
        clock.set_length(Some(0));
        assert_eq!(clock.closed(), None, "no such round");
    }

    #[tokio::test]
    async fn a_computer_that_slept_is_told_by_its_own_clock_and_hears_the_time_anew() {
        let clock = RoundClock::default();
        clock.set_length(Some(30));
        assert!(!clock.slept());
        clock.heard(3000);
        clock.sleep(Duration::from_secs(5));
        assert!(!clock.slept(), "a small correction of the clock is no sleep");
        clock.sleep(Duration::from_secs(3600));
        assert!(clock.slept());
        clock.heard(2999);
        assert!(!clock.slept());
        assert_eq!(clock.closed(), Some(99), "what is heard after waking stands, whatever was held");
    }

    #[test]
    fn a_list_may_only_name_the_round_closed_when_it_was_made_or_the_one_before() {
        let clock = RoundClock::default();
        assert!(!clock.fits(100, 3000), "a server that has not told its rounds");
        clock.set_length(Some(30));
        for (round, fits) in [(98, false), (99, true), (100, true), (101, false), (u64::MAX, false)] {
            assert_eq!(clock.fits(round, 3010), fits, "{round}");
        }
    }
}
