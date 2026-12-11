//! Send stamps: each envelope delivered to a NightMail box may
//! carry, in the [`STAMP_HEADER`] header, a proof that its sender holds a bono and that this is its send number `k` of
//! the day, below its plan's daily quota. The server checks it, keeps its nullifier and, with a valid new one, asks no
//! proof of work. It cannot tell which bono, plan or number it was, nor link two stamps.
//!
//! - Made by the sidecar (`stamp.prove`) on the local proof server only, never by a remote one (it sees the bono
//!   secret): see `orchestrator::stamps`. About 2 s each.
//! - The day is the mail server's (`GET /v1/time`): days since 1970-01-01 UTC.
//! - [`StampReserve`]: [`RESERVE`] stamps of the day kept ready per profile, made in the background one at a time
//!   (`app::stamps`); a delivery takes one or, if one is being made, waits for it a little ([`STAMP_WAIT`]). Stamps of
//!   another day are dropped. In memory only: a number never handed to the server can be proved again after a
//!   restart, as its nullifier was never seen (`store::stamps` keeps the ones that were).
//! - A stamp carries no secret, only public values (the registry's `ctx`, a checkpoint root, the day, the nullifier),
//!   yet it is never logged: logs say that a stamp went, never which.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// The delivery header with the stamp: the proved SendStamp transaction, base64url without padding.
pub const STAMP_HEADER: &str = "NightMail-Stamp";
/// Stamps of the day kept ready per profile.
pub const RESERVE: usize = 2;
/// How long a delivery waits for the stamp being made when none is ready. Longer than a proof takes (about 2 s), short
/// beside a delivery through Tor: never more than that before going without one.
pub const STAMP_WAIT: Duration = Duration::from_secs(5);
/// Seconds in a day.
pub const DAY_S: u64 = 86_400;

/// The day (days since 1970-01-01 UTC) of a server time in Unix seconds.
pub fn day_of(server_time: u64) -> u32 {
    u32::try_from(server_time / DAY_S).unwrap_or(u32::MAX)
}

/// The bono leaf `(n, k)` a stamp is proved with.
pub type BonoLeafKey = (u32, u32);

/// One stamp, for one delivery.
pub struct Stamp {
    bono: BonoLeafKey,
    day: u32,
    index: u32,
    header: String,
}

impl Stamp {
    /// The stamp of the proved transaction `tx`: send number `index` of bono leaf `bono` on `day`.
    pub fn new(bono: BonoLeafKey, day: u32, index: u32, tx: &[u8]) -> Self {
        Self { bono, day, index, header: URL_SAFE_NO_PAD.encode(tx) }
    }

    /// The [`STAMP_HEADER`] value.
    pub fn header(&self) -> &str {
        &self.header
    }

    pub fn bono(&self) -> BonoLeafKey {
        self.bono
    }

    pub fn day(&self) -> u32 {
        self.day
    }

    pub fn index(&self) -> u32 {
        self.index
    }
}

/// Its day, number and nullifier tie it to its bono: never shown.
impl std::fmt::Debug for Stamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Stamp(…)")
    }
}

/// This device's wall clock, Unix seconds.
fn wall_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[derive(Default)]
struct Reserve {
    ready: VecDeque<Stamp>,
    /// The mail server's time, and this device's wall clock (Unix seconds) when it was read. Not the monotonic clock:
    /// that one stops while the device sleeps (Linux, macOS), and a reserve woken up on the next day would take
    /// yesterday's stamps for today's.
    clock: Option<(u64, u64)>,
    /// Per bono leaf and day, the number after the highest one made this session: a stamp taken for a delivery is not
    /// in `ready` any more, and its number must not be made again before the store says it went.
    made: HashMap<(BonoLeafKey, u32), u32>,
    /// A stamp is being made now.
    making: bool,
}

/// The stamps kept ready for a profile's deliveries.
#[derive(Default)]
pub struct StampReserve {
    state: Mutex<Reserve>,
    /// Told when a stamp is taken: the reserve may need another.
    wanted: tokio::sync::Notify,
    /// Told when one is added, or the making of one ends.
    changed: tokio::sync::Notify,
}

impl StampReserve {
    fn lock(&self) -> std::sync::MutexGuard<'_, Reserve> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The mail server's time (Unix seconds), just read.
    pub fn set_server_time(&self, server_time: u64) {
        self.lock().clock = Some((server_time, wall_now()));
    }

    /// The mail server's time now, from the last one read, if one was read less than `fresh` ago.
    pub fn server_now(&self, fresh: Duration) -> Option<u64> {
        let (time, at) = self.lock().clock?;
        // A wall clock set back counts as just read; one set forward as stale.
        let elapsed = wall_now().saturating_sub(at);
        (elapsed < fresh.as_secs()).then(|| time.saturating_add(elapsed))
    }

    /// Today by the mail server's clock, if it was ever read.
    #[cfg(test)]
    pub fn today(&self) -> Option<u32> {
        let (time, at) = self.lock().clock?;
        Some(day_of(time.saturating_add(wall_now().saturating_sub(at))))
    }

    /// How many stamps of `day` the reserve is short of.
    pub fn missing(&self, day: u32) -> usize {
        RESERVE.saturating_sub(self.lock().ready.iter().filter(|s| s.day == day).count())
    }

    /// The first send number of bono leaf `bono` on `day` to make: past `stored` (the store's: those already handed
    /// to the server) and past every one made this session.
    pub fn next_index(&self, bono: BonoLeafKey, day: u32, stored: u32) -> u32 {
        self.lock().made.get(&(bono, day)).copied().unwrap_or(0).max(stored)
    }

    /// The making of a stamp starts (`true`) or ends.
    pub fn making(&self, now: bool) {
        self.lock().making = now;
        if !now {
            self.changed.notify_waiters();
        }
    }

    /// A stamp is ready.
    pub fn put(&self, stamp: Stamp) {
        let mut state = self.lock();
        let next = stamp.index.saturating_add(1);
        let made = state.made.entry((stamp.bono, stamp.day)).or_default();
        *made = (*made).max(next);
        state.ready.push_back(stamp);
        // Only today's and yesterday's numbers matter.
        let day = stamp_day_floor(&state);
        state.made.retain(|(_, d), _| *d >= day);
        drop(state);
        self.changed.notify_waiters();
    }

    /// A stamp of today for a delivery, the oldest first; those of another day are dropped.
    pub fn take(&self) -> Option<Stamp> {
        let mut state = self.lock();
        let today = state.clock.map(|(time, at)| day_of(time.saturating_add(wall_now().saturating_sub(at))))?;
        state.ready.retain(|s| s.day == today);
        let stamp = state.ready.pop_front();
        drop(state);
        if stamp.is_some() {
            self.wanted.notify_one();
        }
        stamp
    }

    /// [`Self::take`], and if none is ready but one is being made, waits for it up to `wait`.
    pub async fn take_within(&self, wait: Duration) -> Option<Stamp> {
        let until = tokio::time::Instant::now() + wait;
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(stamp) = self.take() {
                return Some(stamp);
            }
            if !self.lock().making {
                // None is coming soon: the reserve is told one is wanted, for the next delivery.
                self.wanted.notify_one();
                return None;
            }
            if tokio::time::timeout_at(until, changed).await.is_err() {
                return None;
            }
        }
    }

    /// Resolves once a stamp has been taken (or asked for) since the last call.
    pub async fn wanted(&self) {
        self.wanted.notified().await;
    }
}

/// Yesterday by the reserve's clock (0 without one).
fn stamp_day_floor(state: &Reserve) -> u32 {
    state.clock.map_or(0, |(time, at)| day_of(time.saturating_add(wall_now().saturating_sub(at))).saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOON: u64 = 20_000 * DAY_S + 43_200;

    fn stamp(day: u32, index: u32) -> Stamp {
        Stamp::new((0, 1), day, index, &[0xfb, 0xff, index as u8])
    }

    #[test]
    fn the_header_is_base64url_without_padding_and_debug_shows_nothing() {
        let s = stamp(20_000, 3);
        assert_eq!(s.header(), "-_8D");
        assert_eq!(format!("{s:?}"), "Stamp(…)");
        assert_eq!(day_of(NOON), 20_000);
        assert_eq!(day_of(20_001 * DAY_S - 1), 20_000);
    }

    #[test]
    fn stamps_of_today_go_oldest_first_and_others_are_dropped() {
        let reserve = StampReserve::default();
        reserve.put(stamp(20_000, 0));
        assert!(reserve.take().is_none(), "without the server's time, no day is known");
        reserve.set_server_time(NOON);
        assert_eq!(reserve.today(), Some(20_000));
        reserve.put(stamp(19_999, 9));
        reserve.put(stamp(20_000, 1));
        assert_eq!(reserve.missing(20_000), 0);
        assert_eq!(reserve.take().map(|s| s.index()), Some(0));
        assert_eq!(reserve.take().map(|s| s.index()), Some(1));
        assert!(reserve.take().is_none(), "yesterday's is not used");
        assert_eq!(reserve.missing(20_000), RESERVE);
    }

    #[test]
    fn a_number_made_is_not_made_again_even_once_taken() {
        let reserve = StampReserve::default();
        reserve.set_server_time(NOON);
        assert_eq!(reserve.next_index((0, 1), 20_000, 0), 0);
        reserve.put(stamp(20_000, 0));
        reserve.put(stamp(20_000, 1));
        assert_eq!(reserve.next_index((0, 1), 20_000, 0), 2);
        let _taken = reserve.take();
        assert_eq!(reserve.next_index((0, 1), 20_000, 0), 2);
        assert_eq!(reserve.next_index((0, 1), 20_000, 7), 7, "the store's count wins when higher");
        assert_eq!(reserve.next_index((0, 0), 20_000, 0), 0, "another bono leaf");
        assert_eq!(reserve.next_index((0, 1), 20_001, 0), 0, "another day");
    }

    #[tokio::test]
    async fn a_delivery_waits_for_the_stamp_being_made_but_not_longer() {
        let reserve = std::sync::Arc::new(StampReserve::default());
        reserve.set_server_time(NOON);
        assert!(reserve.take_within(STAMP_WAIT).await.is_none(), "nothing being made: no wait");
        reserve.making(true);
        let maker = std::sync::Arc::clone(&reserve);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            maker.put(stamp(20_000, 0));
            maker.making(false);
        });
        assert_eq!(reserve.take_within(STAMP_WAIT).await.map(|s| s.index()), Some(0));
        reserve.making(true);
        let started = std::time::Instant::now();
        assert!(reserve.take_within(Duration::from_millis(100)).await.is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
