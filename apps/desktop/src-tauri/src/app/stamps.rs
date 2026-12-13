//! The profile's send stamps kept ready in the background (`crate::stamp`). Two loops:
//!
//! - [`registry_loop`] reads what stamps are proved against, on a calendar of its own: after the session opens and
//!   then every [`READ_EVERY`] (a random moment in that range), whether stamps are missing or not. So the indexer
//!   (the registry's checkpoint, `stamp.checkpoint`) and the mail server (its time, `GET /v1/time` on a Tor circuit
//!   of its own) see reads that say nothing of when mail goes. Nothing else about stamps touches the network.
//! - [`stamps_loop`] makes the stamps: while the reserve is short of today's [`crate::stamp::RESERVE`], one more, one
//!   at a time, on the local proof server only (`stamp.prove`), never while a proof of work is being solved or an
//!   address operation runs (`Orchestrator::make_stamp` takes the operations' turn or gives way). It may follow a
//!   delivery at once: nobody outside this device sees it.
//!
//! Nothing goes to the UI; the log says only what kind of outcome there was, never a day, a number or a bono.

use std::sync::Arc;
use std::time::Duration;

use super::Session;
use crate::mail::client::MailboxClient;
use crate::orchestrator::StampMade;
use crate::stamp::{DAY_S, day_of};
use crate::transport::Isolation;

/// After the session opens, before the first read and the first stamp: the unlock's own work (mail, resume) goes
/// first.
const FIRST_WAIT: Duration = Duration::from_secs(20);
/// Between two reads of the registry's checkpoint: a random moment in this range.
/// The sidecar takes a checkpoint as too old after 20 min, so one missed read is no harm.
const READ_EVERY: (Duration, Duration) = (Duration::from_secs(5 * 60), Duration::from_secs(10 * 60));
/// The mail server's time is read again, at a read's moment, when the last reading is older than this.
const TIME_FRESH: Duration = Duration::from_secs(3600);
/// Stamps are made with a server time read at most this long ago ([`TIME_FRESH`] and a few missed reads).
const TIME_USABLE: Duration = Duration::from_secs(3 * 3600);
/// A proof of work or an address operation is running.
const BUSY_WAIT: Duration = Duration::from_secs(15);
/// No bono yet, no checkpoint, or the bonos wait for their group of 16 leaves to fill: looked at again after this, or
/// sooner if the registry is read or a delivery wants a stamp.
const LATER_WAIT: Duration = Duration::from_secs(15 * 60);
/// Waits after failures (the proof server; and, until the first read of a session works, Midnight or the server's
/// time): doubling from the first, up to the last.
const FAILURE_WAIT: (Duration, Duration) = (Duration::from_secs(60), Duration::from_secs(30 * 60));

/// What the stamps loop does next.
enum Next {
    /// Another stamp right away.
    Now,
    /// Wait this long.
    Wait(Duration),
    /// Nothing to make for now: until this long passes, a stamp is taken or the registry is read.
    Idle(Duration),
}

/// Reads the registry's checkpoint and the server's time at moments of its own.
pub(super) async fn registry_loop(session: Arc<Session>) {
    let mut stop = session.stop.subscribe();
    let mut wait = FIRST_WAIT;
    // Until the first read of the session works (Midnight still starting), it is tried again sooner than the calendar
    // says: still at moments that only the opening sets.
    let (mut read_once, mut failures) = (false, 0u32);
    loop {
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            _ = stop.wait_for(|stopped| *stopped) => return,
        }
        read_once |= session.read_registry().await;
        wait = if read_once { crate::mail::random_between(READ_EVERY.0, READ_EVERY.1) } else { failure_wait(&mut failures) };
    }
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

/// How long to wait after `failures` failures in a row, this one counted.
fn failure_wait(failures: &mut u32) -> Duration {
    *failures = failures.saturating_add(1);
    let doubling = 1u32 << failures.saturating_sub(1).min(10);
    FAILURE_WAIT.0.saturating_mul(doubling).min(FAILURE_WAIT.1)
}

/// From the mail server's time `now` to a little after the start of the next day, when today's stamps go stale.
fn until_tomorrow(now: u64) -> Duration {
    Duration::from_secs(DAY_S - now % DAY_S + 5)
}

impl Session {
    /// One read of the calendar: the mail server's time if the last reading is old, and the registry's checkpoint,
    /// kept in the reserve (which drops the stamps proved for another). `true` if the checkpoint was read.
    async fn read_registry(&self) -> bool {
        if self.stamps.server_now(TIME_FRESH).is_none() {
            let (transport, base) = (Arc::clone(&self.transport), self.config.mail_api.clone());
            let client = MailboxClient::new(transport, base, self.config.mail_client);
            if let Ok(now) = client.server_time(Isolation::Fresh).await {
                self.stamps.set_server_time(now);
            }
        }
        let Ok(orchestrator) = self.orchestrator().await else { return false };
        match orchestrator.read_checkpoint().await {
            Some(checkpoint) => {
                // Kept for the next opening: the plan's view says which bonos have expired before the first read.
                let period = checkpoint.period.to_le_bytes();
                let _ = self.store.with(move |s| s.set_meta(crate::stamp::PERIOD_KEY, &period)).await;
                self.stamps.set_checkpoint(checkpoint);
                true
            }
            None => {
                log::info!("stamp: the registry could not be read for send stamps now; read again later");
                false
            }
        }
    }

    /// One step of the stamps loop: one stamp made, or why not and how long to wait. No network: the server's time
    /// and the registry are what [`Self::read_registry`] last read.
    async fn fill_stamp(&self, failures: &mut u32) -> Next {
        if crate::pow::solving() {
            return Next::Wait(BUSY_WAIT);
        }
        let Some(now) = self.stamps.server_now(TIME_USABLE) else { return Next::Idle(LATER_WAIT) };
        let day = day_of(now);
        if self.stamps.missing(day) == 0 {
            return Next::Idle(until_tomorrow(now));
        }
        let Ok(orchestrator) = self.orchestrator().await else { return Next::Wait(failure_wait(failures)) };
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
            StampMade::NoBono => {
                self.stamps.none_on(day);
                Next::Idle(LATER_WAIT)
            }
            StampMade::NoCheckpoint => {
                self.stamps.none_on(day);
                Next::Idle(LATER_WAIT)
            }
            StampMade::Pending => {
                self.stamps.none_on(day);
                log::info!("stamp: the bono's group is not complete yet; deliveries go without a stamp");
                Next::Idle(LATER_WAIT)
            }
            StampMade::Spent => {
                self.stamps.none_on(day);
                log::info!("stamp: no send stamp left today");
                Next::Idle(until_tomorrow(now))
            }
            StampMade::Unavailable => {
                log::info!("stamp: a send stamp could not be made now; tried again later");
                Next::Wait(failure_wait(failures))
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
        let waits: Vec<u64> = (0..8).map(|_| failure_wait(&mut failures).as_secs()).collect();
        assert_eq!(waits, [60, 120, 240, 480, 960, 1800, 1800, 1800]);
        assert_eq!(until_tomorrow(20_000 * DAY_S + DAY_S - 10).as_secs(), 15);
        assert_eq!(until_tomorrow(20_000 * DAY_S).as_secs(), DAY_S + 5);
    }

    #[test]
    fn the_registry_is_read_every_five_to_ten_minutes_and_the_sidecar_keeps_a_checkpoint_longer() {
        assert_eq!((READ_EVERY.0.as_secs(), READ_EVERY.1.as_secs()), (300, 600));
        for _ in 0..200 {
            let wait = crate::mail::random_between(READ_EVERY.0, READ_EVERY.1);
            assert!((READ_EVERY.0..=READ_EVERY.1).contains(&wait));
        }
        // `CHECKPOINT_MAX_AGE_MS` in `apps/midnight-sidecar/src/stamp.ts`.
        assert!(READ_EVERY.1 * 2 <= Duration::from_secs(20 * 60));
    }
}
