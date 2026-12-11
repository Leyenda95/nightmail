//! The profile's send stamps kept ready in the background (`crate::stamp`): while the reserve is short
//! of today's [`crate::stamp::RESERVE`], one more is made, one at a time, never while a proof of work is being solved
//! or an address operation runs (`Orchestrator::make_stamp` takes the operations' turn or gives way). Nothing goes to
//! the UI; the log says only what kind of outcome there was, never a day, a number or a bono.

use std::sync::Arc;
use std::time::Duration;

use super::Session;
use crate::mail::client::MailboxClient;
use crate::orchestrator::StampMade;
use crate::stamp::{DAY_S, day_of};
use crate::transport::Isolation;

/// After the session opens, before the first stamp: the unlock's own work (mail, resume) goes first.
const FIRST_WAIT: Duration = Duration::from_secs(20);
/// The mail server's time is read again (on a Tor circuit of its own) when the last reading is older than this.
const TIME_FRESH: Duration = Duration::from_secs(3600);
/// A proof of work or an address operation is running.
const BUSY_WAIT: Duration = Duration::from_secs(15);
/// No bono yet, or the bonos wait for their group of 16 leaves to fill.
const LATER_WAIT: Duration = Duration::from_secs(15 * 60);
/// Waits after failures (Midnight, the proof server, the server's time): doubling from the first, up to the last.
const FAILURE_WAIT: (Duration, Duration) = (Duration::from_secs(60), Duration::from_secs(30 * 60));

/// What the loop does next.
enum Next {
    /// Another stamp right away.
    Now,
    /// Wait this long.
    Wait(Duration),
    /// The reserve is full (or the quota spent): until the day changes, or a stamp is taken.
    Idle(Duration),
}

pub(super) async fn stamps_loop(session: Arc<Session>) {
    let mut stop = session.stop.subscribe();
    let mut failures = 0u32;
    let mut next = Next::Wait(FIRST_WAIT);
    loop {
        match next {
            Next::Now => {}
            Next::Wait(wait) => tokio::select! {
                () = tokio::time::sleep(wait) => {}
                _ = stop.wait_for(|stopped| *stopped) => return,
            },
            Next::Idle(wait) => tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = session.stamps.wanted() => {}
                _ = stop.wait_for(|stopped| *stopped) => return,
            },
        }
        if *stop.borrow() {
            return;
        }
        next = session.fill_stamp(&mut failures).await;
    }
}

/// A stamp is being made while this lives (also when the loop is aborted midway, at a lock).
struct Making<'a>(&'a crate::stamp::StampReserve);

impl<'a> Making<'a> {
    fn start(reserve: &'a crate::stamp::StampReserve) -> Self {
        reserve.making(true);
        Self(reserve)
    }
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        self.0.making(false);
    }
}

/// Wait `failures` failures in a row ask for.
fn failure_wait(failures: &mut u32) -> Next {
    *failures = failures.saturating_add(1);
    let doubling = 1u32 << failures.saturating_sub(1).min(10);
    Next::Wait(FAILURE_WAIT.0.saturating_mul(doubling).min(FAILURE_WAIT.1))
}

/// From the mail server's time `now` to a little after the start of the next day, when today's stamps go stale.
fn until_tomorrow(now: u64) -> Duration {
    Duration::from_secs(DAY_S - now % DAY_S + 5)
}

impl Session {
    /// One step of the loop: one stamp made, or why not and how long to wait.
    async fn fill_stamp(&self, failures: &mut u32) -> Next {
        if crate::pow::solving() {
            return Next::Wait(BUSY_WAIT);
        }
        let now = match self.stamps.server_now(TIME_FRESH) {
            Some(now) => now,
            None => {
                let (transport, base) = (Arc::clone(&self.transport), self.config.mail_api.clone());
                let client = MailboxClient::new(transport, base, self.config.mail_client);
                match client.server_time(Isolation::Fresh).await {
                    Ok(now) => {
                        self.stamps.set_server_time(now);
                        now
                    }
                    Err(_) => return failure_wait(failures),
                }
            }
        };
        let day = day_of(now);
        if self.stamps.missing(day) == 0 {
            return Next::Idle(until_tomorrow(now));
        }
        let Ok(orchestrator) = self.orchestrator().await else { return failure_wait(failures) };
        let made = {
            let _making = Making::start(&self.stamps);
            orchestrator.make_stamp(day, &self.stamps).await
        };
        match made {
            StampMade::Made => {
                *failures = 0;
                log::info!("stamp: one more send stamp is ready");
                Next::Now
            }
            StampMade::Busy => Next::Wait(BUSY_WAIT),
            StampMade::NoBono => Next::Wait(LATER_WAIT),
            StampMade::Pending => {
                log::info!("stamp: the bono's group is not complete yet; deliveries go without a stamp");
                Next::Wait(LATER_WAIT)
            }
            StampMade::Spent => {
                log::info!("stamp: no send stamp left today");
                Next::Idle(until_tomorrow(now))
            }
            StampMade::Unavailable => {
                log::info!("stamp: a send stamp could not be made now; tried again later");
                failure_wait(failures)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_wait_longer_each_time_up_to_the_cap() {
        let mut failures = 0;
        let waits: Vec<u64> = (0..8)
            .map(|_| match failure_wait(&mut failures) {
                Next::Wait(wait) => wait.as_secs(),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(waits, [60, 120, 240, 480, 960, 1800, 1800, 1800]);
        assert_eq!(until_tomorrow(20_000 * DAY_S + DAY_S - 10).as_secs(), 15);
        assert_eq!(until_tomorrow(20_000 * DAY_S).as_secs(), DAY_S + 5);
    }
}
