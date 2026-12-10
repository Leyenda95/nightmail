//! Whether connections through Tor still get anywhere once Tor is ready.
//!
//! arti keeps saying "ready" when the network goes away (Wi-Fi off, airplane mode, a short suspend): only a directory
//! gone out of date makes it say otherwise. Every connection through it simply fails meanwhile. So the bridge notes how
//! each one ends, and when every one has failed for want of network for longer than [`NO_INTERNET_AFTER`], with none
//! opened in between, the UI says there is no internet ([`super::TorView::no_internet`]). The next connection that
//! opens clears it.
//!
//! - Only failures of Tor itself count ([`ConnectFailure::NoNetwork`]). A destination that refuses, a name that does
//!   not exist or an exit that does not answer in time say nothing about this machine's network, and an HTTP error is
//!   an opened connection: the server was reached.
//! - A request given up before Tor answers (the caller went away, the app is closing) is not noted at all.
//! - Nothing is sent to find out: with no requests, nothing changes. It is only what the UI shows: Tor stays ready for
//!   everything else (routes, the choice to go without Tor, «Reintentar ahora»).

use std::time::Duration;

use tokio::time::Instant;

use super::engine::ConnectFailure;

/// How long every connection through Tor must have failed for want of network, with none opened, before the UI says
/// there is no internet.
pub const NO_INTERNET_AFTER: Duration = Duration::from_secs(30);

/// What the connections through Tor have shown lately.
#[derive(Debug, Default)]
pub struct Reach {
    /// Since when every connection has failed for want of network: when the first of them started, but never before
    /// [`Self::fresh_from`].
    failing_since: Option<Instant>,
    /// When the last connection opened, or the count started afresh ([`Self::clear`]): a failure of a connection that
    /// started earlier only counts from then.
    fresh_from: Option<Instant>,
    /// Every connection has failed for want of network for longer than the limit, with none opened.
    lost: bool,
}

impl Reach {
    /// Notes a connection that started at `started` and ended at `now` with `outcome`, given the limit `after`
    /// ([`NO_INTERNET_AFTER`]). Whether [`Self::lost`] changed.
    pub fn note(
        &mut self,
        outcome: Result<(), ConnectFailure>,
        started: Instant,
        now: Instant,
        after: Duration,
    ) -> bool {
        let was = self.lost;
        match outcome {
            Ok(()) => (self.failing_since, self.fresh_from, self.lost) = (None, Some(now), false),
            Err(ConnectFailure::NoNetwork) => {
                let started = self.fresh_from.map_or(started, |fresh| started.max(fresh));
                let since = self.failing_since.map_or(started, |since| since.min(started));
                self.failing_since = Some(since);
                self.lost = now.saturating_duration_since(since) > after;
            }
            Err(_) => {}
        }
        self.lost != was
    }

    /// Whether every connection has failed for want of network for longer than the limit, with none opened since.
    pub fn lost(&self) -> bool {
        self.lost
    }

    /// Starts afresh at `now` (Tor has just become ready: what came before says nothing of now).
    pub fn clear(&mut self, now: Instant) {
        *self = Self { fresh_from: Some(now), ..Self::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn failures_for_more_than_the_limit_mean_no_internet_and_one_opened_connection_clears_it() {
        let t0 = Instant::now();
        let mut reach = Reach::default();
        assert!(!reach.note(Err(ConnectFailure::NoNetwork), t0, t0 + 10 * S, NO_INTERNET_AFTER));
        let at_the_limit = reach.note(Err(ConnectFailure::NoNetwork), t0 + 20 * S, t0 + 30 * S, NO_INTERNET_AFTER);
        assert!(!at_the_limit, "30 s, not more");
        assert!(!reach.lost());
        assert!(reach.note(Err(ConnectFailure::NoNetwork), t0 + 25 * S, t0 + 31 * S, NO_INTERNET_AFTER));
        assert!(reach.lost());
        assert!(!reach.note(Err(ConnectFailure::NoNetwork), t0 + 40 * S, t0 + 41 * S, NO_INTERNET_AFTER), "still lost");
        assert!(reach.note(Ok(()), t0 + 50 * S, t0 + 51 * S, NO_INTERNET_AFTER));
        assert!(!reach.lost());
        // The count starts again from the next failure.
        reach.note(Err(ConnectFailure::NoNetwork), t0 + 60 * S, t0 + 61 * S, NO_INTERNET_AFTER);
        reach.note(Err(ConnectFailure::NoNetwork), t0 + 80 * S, t0 + 81 * S, NO_INTERNET_AFTER);
        assert!(!reach.lost());
    }

    /// A slow failure counts from when it started.
    #[test]
    fn one_failure_that_took_longer_than_the_limit_is_enough() {
        let t0 = Instant::now();
        let mut reach = Reach::default();
        assert!(reach.note(Err(ConnectFailure::NoNetwork), t0, t0 + 31 * S, NO_INTERNET_AFTER));
    }

    /// Answers from the far side mean the network works: they neither start the count nor make it run out.
    #[test]
    fn failures_beyond_tor_do_not_count() {
        let t0 = Instant::now();
        let mut reach = Reach::default();
        let beyond =
            [ConnectFailure::Refused, ConnectFailure::NotFound, ConnectFailure::TimedOut, ConnectFailure::Unreachable];
        for failure in beyond {
            assert!(!reach.note(Err(failure), t0, t0 + 60 * S, NO_INTERNET_AFTER), "{failure:?}");
        }
        assert!(!reach.lost());
        reach.note(Err(ConnectFailure::NoNetwork), t0 + 60 * S, t0 + 61 * S, NO_INTERNET_AFTER);
        reach.note(Err(ConnectFailure::Refused), t0 + 62 * S, t0 + 95 * S, NO_INTERNET_AFTER);
        assert!(!reach.lost(), "the count starts with the first failure of Tor itself");
    }

    #[test]
    fn clearing_starts_afresh() {
        let t0 = Instant::now();
        let mut reach = Reach::default();
        reach.note(Err(ConnectFailure::NoNetwork), t0, t0 + 31 * S, NO_INTERNET_AFTER);
        reach.clear(t0 + 32 * S);
        assert!(!reach.lost());
        reach.note(Err(ConnectFailure::NoNetwork), t0 + 40 * S, t0 + 41 * S, NO_INTERNET_AFTER);
        assert!(!reach.lost());
    }

    /// A slow failure that started before a connection opened only counts from that opening.
    #[test]
    fn a_slow_failure_that_straddles_an_opened_connection_counts_from_it() {
        let t0 = Instant::now();
        let mut reach = Reach::default();
        reach.note(Ok(()), t0 + S, t0 + 10 * S, NO_INTERNET_AFTER);
        assert!(!reach.note(Err(ConnectFailure::NoNetwork), t0, t0 + 35 * S, NO_INTERNET_AFTER), "25 s");
        assert!(reach.note(Err(ConnectFailure::NoNetwork), t0 + 36 * S, t0 + 41 * S, NO_INTERNET_AFTER), "31 s");
    }

    /// The same for a failure of a connection that started before the count started afresh.
    #[test]
    fn a_failure_that_straddles_a_clear_counts_from_it() {
        let t0 = Instant::now();
        let mut reach = Reach::default();
        reach.clear(t0 + 20 * S);
        assert!(!reach.note(Err(ConnectFailure::NoNetwork), t0, t0 + 45 * S, NO_INTERNET_AFTER), "25 s");
        assert!(!reach.lost());
        assert!(reach.note(Err(ConnectFailure::NoNetwork), t0 + 46 * S, t0 + 51 * S, NO_INTERNET_AFTER), "31 s");
    }
}
