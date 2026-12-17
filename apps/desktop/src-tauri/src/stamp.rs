//! Send stamps: each envelope delivered to a NightMail box may
//! carry, in the [`STAMP_HEADER`] header, a proof that its sender holds a bono good in the registry's current period
//! and that this is its send number `k` of the day, below its plan's daily quota. The server checks it, keeps its
//! nullifier and, with a valid new one, asks no proof of work. It cannot tell which bono, plan or number it was, nor
//! link two stamps.
//!
//! - Made by the sidecar (`stamp.prove`) on the local proof server only, never by a remote one (it sees the bono
//!   secret): see `orchestrator::stamps`. About 2 s each, and no network: the registry is read apart
//!   (`stamp.checkpoint`), at moments of its own that say nothing of when mail goes (`app::stamps`).
//! - A stamp is for one envelope and one server: it is proved for the envelope's ephemeral X25519 public key and for
//!   the mail domain. The stamp keeps that key's secret, and the envelope it goes with is sealed with it
//!   ([`Stamp::ephemeral`]); a stamp copied onto another envelope, or sent to another server, is refused.
//! - The day is the mail server's (`GET /v1/time`): days since 1970-01-01 UTC.
//! - [`StampReserve`]: [`RESERVE`] stamps of the day kept ready per profile, made in the background one at a time; a
//!   delivery takes one or, if one is being made, waits for it a little ([`STAMP_WAIT`]). Stamps of another day are
//!   dropped. Stamps proved for another checkpoint or period than the last one read ([`Checkpoint`]) are dropped too,
//!   and their send numbers, never shown to the server, are made again first. In memory only: a number never handed
//!   to the server can be proved again after a restart, as its nullifier was never seen (`store::stamps` keeps the
//!   ones that were).
//! - A stamp's public values (the registry's `ctx`, a checkpoint root, the day, the nullifier) are never logged: logs
//!   say that a stamp went, never which.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use zeroize::Zeroizing;

/// The delivery header with the stamp: the proved SendStamp transaction, base64url without padding.
pub const STAMP_HEADER: &str = "NightMail-Stamp";
/// With a stamp on the write of a private box: the stamp key's signature over the box's id
/// (`crate::boxes::stamp_for`), in hex. The stamp is good for that box only.
pub const STAMP_FOR_HEADER: &str = "NightMail-Stamp-For";
/// Stamps of the day kept ready per profile: a mail to a few recipients, and its copy, find theirs made.
pub const RESERVE: usize = 4;
/// How long a delivery waits for the stamp being made when none is ready. Longer than a proof takes (about 2 s), short
/// beside a delivery through Tor: never more than that before going without one.
pub const STAMP_WAIT: Duration = Duration::from_secs(5);
/// How long a delivery the server refused for want of a stamp waits for one to be made, before it is left for later.
#[cfg(not(test))]
pub const STAMP_NEEDED_WAIT: Duration = Duration::from_secs(30);
#[cfg(test)]
pub const STAMP_NEEDED_WAIT: Duration = Duration::from_millis(400);
/// Seconds in a day.
pub const DAY_S: u64 = 86_400;

/// The day (days since 1970-01-01 UTC) of a server time in Unix seconds.
pub fn day_of(server_time: u64) -> u32 {
    u32::try_from(server_time / DAY_S).unwrap_or(u32::MAX)
}

/// The store's `meta` key of the registry's period as last read (4 bytes, little endian).
pub const PERIOD_KEY: &str = "registry.period";

/// What `stamp.checkpoint` last read of the registry: stamps are proved against it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    /// The root of the tree of the first `leaves` bono leaves (64 hex digits), the same for every bono below it.
    pub root: String,
    /// The registry's period.
    pub period: u32,
    /// How many leaves the checkpoint covers (a multiple of 16): a bono leaf at a position from this on has to wait.
    pub leaves: u32,
}

/// One stamp, for one delivery.
pub struct Stamp {
    n: u32,
    day: u32,
    index: u32,
    root: String,
    period: u32,
    header: String,
    ephemeral: Zeroizing<[u8; 32]>,
}

impl Stamp {
    /// The stamp of the proved transaction `tx`: send number `index` of bono `n` on `day`, proved for the checkpoint
    /// `root` in `period` and for the envelope whose ephemeral secret is `ephemeral`.
    pub fn new(n: u32, day: u32, index: u32, (root, period): (String, u32), tx: &[u8], ephemeral: Zeroizing<[u8; 32]>) -> Self {
        Self { n, day, index, root, period, header: URL_SAFE_NO_PAD.encode(tx), ephemeral }
    }

    /// The [`STAMP_HEADER`] value.
    pub fn header(&self) -> &str {
        &self.header
    }

    /// The bono it was proved with (its number in the seed).
    pub fn bono(&self) -> u32 {
        self.n
    }

    pub fn day(&self) -> u32 {
        self.day
    }

    pub fn index(&self) -> u32 {
        self.index
    }

    /// The ephemeral X25519 secret the envelope this stamp goes with must be sealed with
    /// (`envelope::seal_envelope_stamped`): the stamp was proved for its public key. For one envelope only.
    pub fn ephemeral(&self) -> &[u8; 32] {
        &self.ephemeral
    }

    fn is_for(&self, checkpoint: &Checkpoint) -> bool {
        self.root == checkpoint.root && self.period == checkpoint.period
    }
}

/// Its day, number and nullifier tie it to its bono, and it holds a secret: never shown.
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
    /// What the registry was last read as: only stamps proved for it are kept.
    checkpoint: Option<Checkpoint>,
    /// Per bono and day, the number after the highest one made this session: a stamp taken for a delivery is not in
    /// `ready` any more, and its number must not be made again before the store says it went.
    made: HashMap<(u32, u32), u32>,
    /// Per bono and day, the numbers of stamps made and dropped before any delivery took them (another checkpoint or
    /// period): the server never saw them, so they are made again first.
    spare: HashMap<(u32, u32), BTreeSet<u32>>,
    /// A stamp is being made now.
    making: bool,
    /// The day on which the last try found that no stamp can be made for now (no bono, the day's quota spent, no
    /// checkpoint, or a bono past it).
    none_on: Option<u32>,
}

impl Reserve {
    fn today(&self) -> Option<u32> {
        self.clock.map(|(time, at)| day_of(time.saturating_add(wall_now().saturating_sub(at))))
    }

    /// The stamp is dropped unsent: its number can be made again.
    fn spare(&mut self, stamp: Stamp) {
        self.spare.entry((stamp.n, stamp.day)).or_default().insert(stamp.index);
    }

    /// Only stamps for `checkpoint` (all of them, with none) stay.
    fn keep_only(&mut self, checkpoint: Option<&Checkpoint>) {
        let (keep, drop): (VecDeque<Stamp>, VecDeque<Stamp>) =
            std::mem::take(&mut self.ready).into_iter().partition(|s| checkpoint.is_some_and(|c| s.is_for(c)));
        self.ready = keep;
        drop.into_iter().for_each(|stamp| self.spare(stamp));
    }

    /// Only today's and yesterday's numbers matter.
    fn forget_old_days(&mut self) {
        let floor = self.today().unwrap_or(0).saturating_sub(1);
        self.made.retain(|(_, d), _| *d >= floor);
        self.spare.retain(|(_, d), numbers| *d >= floor && !numbers.is_empty());
    }
}

/// The stamps kept ready for a profile's deliveries.
#[derive(Default)]
pub struct StampReserve {
    state: Mutex<Reserve>,
    /// Told when a stamp is taken or dropped, or the checkpoint changes: the reserve may need another.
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
        self.wanted.notify_one();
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
        self.lock().today()
    }

    /// The registry was just read as `checkpoint`: stamps proved for another root or period are dropped, their
    /// numbers kept to be made again.
    pub fn set_checkpoint(&self, checkpoint: Checkpoint) {
        let mut state = self.lock();
        state.keep_only(Some(&checkpoint));
        state.checkpoint = Some(checkpoint);
        drop(state);
        self.wanted.notify_one();
    }

    /// What the registry was last read as, if it was.
    pub fn checkpoint(&self) -> Option<Checkpoint> {
        self.lock().checkpoint.clone()
    }

    /// The server found a stamp out of date: what was read of the registry is too old. Every stamp is dropped (their
    /// numbers kept) and none is made until the registry is read again, at its own moment.
    pub fn forget_checkpoint(&self) {
        let mut state = self.lock();
        state.keep_only(None);
        state.checkpoint = None;
    }

    /// How many stamps of `day` the reserve is short of.
    pub fn missing(&self, day: u32) -> usize {
        RESERVE.saturating_sub(self.lock().ready.iter().filter(|s| s.day == day).count())
    }

    /// The send number of bono `n` on `day` to make next: one of a stamp dropped unsent if there is one (the lowest),
    /// otherwise the first past `stored` (the store's: those already handed to the server) and past every one made
    /// this session.
    pub fn next_index(&self, n: u32, day: u32, stored: u32) -> u32 {
        let state = self.lock();
        let spare = state.spare.get(&(n, day)).and_then(|numbers| numbers.first().copied());
        spare.unwrap_or_else(|| state.made.get(&(n, day)).copied().unwrap_or(0).max(stored))
    }

    /// The making of a stamp starts (`true`) or ends.
    pub fn making(&self, now: bool) {
        self.lock().making = now;
        if !now {
            self.changed.notify_waiters();
        }
    }

    /// No stamp can be made for now, on `day` (no bono that can be used, the day's quota spent, no checkpoint, or a
    /// bono past it): a delivery does not wait for one. Until one is made.
    pub fn none_on(&self, day: u32) {
        self.lock().none_on = Some(day);
        self.changed.notify_waiters();
    }

    /// Could a stamp come soon? Not when the last try, today, found that none can be made.
    pub fn may_come(&self) -> bool {
        let state = self.lock();
        state.none_on.is_none() || state.none_on != state.today()
    }

    /// A stamp was made. It is kept (`true`) if it was proved for the checkpoint and period last read; otherwise it
    /// is dropped, and its number made again.
    pub fn put(&self, stamp: Stamp) -> bool {
        let mut state = self.lock();
        let key = (stamp.n, stamp.day);
        let made = state.made.entry(key).or_default();
        *made = (*made).max(stamp.index.saturating_add(1));
        let kept = state.checkpoint.as_ref().is_some_and(|c| stamp.is_for(c));
        if kept {
            if let Some(numbers) = state.spare.get_mut(&key) {
                numbers.remove(&stamp.index);
            }
            state.ready.push_back(stamp);
            state.none_on = None;
        } else {
            state.spare(stamp);
        }
        state.forget_old_days();
        drop(state);
        self.changed.notify_waiters();
        kept
    }

    /// A stamp of today for a delivery, the oldest first; those of another day are dropped.
    pub fn take(&self) -> Option<Stamp> {
        let mut state = self.lock();
        let today = state.today()?;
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
        self.take_waiting(wait, false).await
    }

    /// [`Self::take`], and if none is ready, asks for one and waits for it up to `wait` even if none is being made
    /// yet; not when none can be made today ([`Self::may_come`]).
    pub async fn take_needed(&self, wait: Duration) -> Option<Stamp> {
        self.take_waiting(wait, true).await
    }

    async fn take_waiting(&self, wait: Duration, needed: bool) -> Option<Stamp> {
        let until = tokio::time::Instant::now() + wait;
        let mut asked = false;
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(stamp) = self.take() {
                return Some(stamp);
            }
            // The reserve is told (once) that one is wanted: for this delivery if it waits, for the next if not.
            if !std::mem::replace(&mut asked, true) {
                self.wanted.notify_one();
            }
            let coming = if needed { self.may_come() } else { self.lock().making };
            if !coming || tokio::time::timeout_at(until, changed).await.is_err() {
                return None;
            }
        }
    }

    /// Resolves once a stamp has been taken (or asked for) or the checkpoint has changed since the last call.
    pub async fn wanted(&self) {
        self.wanted.notified().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOON: u64 = 20_000 * DAY_S + 43_200;

    fn checkpoint(root: &str, period: u32) -> Checkpoint {
        Checkpoint { root: root.into(), period, leaves: 16 }
    }

    fn stamp_for(root: &str, period: u32, day: u32, index: u32) -> Stamp {
        Stamp::new(0, day, index, (root.into(), period), &[0xfb, 0xff, index as u8], Zeroizing::new([index as u8; 32]))
    }

    fn stamp(day: u32, index: u32) -> Stamp {
        stamp_for("aa", 3, day, index)
    }

    fn reserve() -> StampReserve {
        let reserve = StampReserve::default();
        reserve.set_server_time(NOON);
        reserve.set_checkpoint(checkpoint("aa", 3));
        reserve
    }

    #[test]
    fn the_header_is_base64url_without_padding_and_debug_shows_nothing() {
        let s = stamp(20_000, 3);
        assert_eq!(s.header(), "-_8D");
        assert_eq!(s.ephemeral(), &[3; 32]);
        assert_eq!(format!("{s:?}"), "Stamp(…)");
        assert_eq!(day_of(NOON), 20_000);
        assert_eq!(day_of(20_001 * DAY_S - 1), 20_000);
    }

    #[test]
    fn stamps_of_today_go_oldest_first_and_others_are_dropped() {
        let reserve = StampReserve::default();
        reserve.set_checkpoint(checkpoint("aa", 3));
        assert!(reserve.put(stamp(20_000, 0)));
        assert!(reserve.take().is_none(), "without the server's time, no day is known");
        reserve.set_server_time(NOON);
        assert_eq!(reserve.today(), Some(20_000));
        reserve.put(stamp(19_999, 9));
        reserve.put(stamp(20_000, 1));
        assert_eq!(reserve.missing(20_000), RESERVE - 2);
        assert_eq!(reserve.take().map(|s| s.index()), Some(0));
        assert_eq!(reserve.take().map(|s| s.index()), Some(1));
        assert!(reserve.take().is_none(), "yesterday's is not used");
        assert_eq!(reserve.missing(20_000), RESERVE);
    }

    #[test]
    fn a_number_made_is_not_made_again_even_once_taken() {
        let reserve = reserve();
        assert_eq!(reserve.next_index(0, 20_000, 0), 0);
        reserve.put(stamp(20_000, 0));
        reserve.put(stamp(20_000, 1));
        assert_eq!(reserve.next_index(0, 20_000, 0), 2);
        let _taken = reserve.take();
        assert_eq!(reserve.next_index(0, 20_000, 0), 2);
        assert_eq!(reserve.next_index(0, 20_000, 7), 7, "the store's count wins when higher");
        assert_eq!(reserve.next_index(1, 20_000, 0), 0, "another bono");
        assert_eq!(reserve.next_index(0, 20_001, 0), 0, "another day");
    }

    #[test]
    fn stamps_of_another_checkpoint_or_period_are_dropped_and_their_numbers_made_again_first() {
        let reserve = reserve();
        for index in 0..4 {
            assert!(reserve.put(stamp(20_000, index)));
        }
        assert_eq!(reserve.take().map(|s| s.index()), Some(0), "number 0 went to the server");
        // The same checkpoint read again changes nothing.
        reserve.set_checkpoint(checkpoint("aa", 3));
        assert_eq!(reserve.missing(20_000), RESERVE - 3);
        // A new root: the three left are dropped, and their numbers come back, the lowest first.
        reserve.set_checkpoint(checkpoint("bb", 3));
        assert_eq!(reserve.missing(20_000), RESERVE);
        assert!(reserve.take().is_none());
        assert_eq!(reserve.next_index(0, 20_000, 1), 1);
        assert!(!reserve.put(stamp_for("aa", 3, 20_000, 1)), "one still proved for the old root is not kept");
        assert_eq!(reserve.next_index(0, 20_000, 1), 1, "and its number is still to make");
        assert!(reserve.put(stamp_for("bb", 3, 20_000, 1)));
        assert_eq!(reserve.next_index(0, 20_000, 1), 2);
        assert!(reserve.put(stamp_for("bb", 3, 20_000, 2)));
        assert!(reserve.put(stamp_for("bb", 3, 20_000, 3)));
        assert_eq!(reserve.next_index(0, 20_000, 1), 4, "then the numbers never made");
        // The same root in another period: dropped as well.
        reserve.set_checkpoint(checkpoint("bb", 4));
        assert!(reserve.take().is_none());
        assert_eq!(reserve.next_index(0, 20_000, 1), 1);
    }

    #[test]
    fn a_checkpoint_forgotten_drops_every_stamp_until_the_next_one_is_read() {
        let reserve = reserve();
        reserve.put(stamp(20_000, 0));
        reserve.forget_checkpoint();
        assert!(reserve.take().is_none());
        assert_eq!(reserve.checkpoint(), None);
        assert!(!reserve.put(stamp(20_000, 0)), "none is kept without a checkpoint");
        reserve.set_checkpoint(checkpoint("aa", 3));
        assert_eq!(reserve.next_index(0, 20_000, 0), 0);
        assert!(reserve.put(stamp(20_000, 0)));
    }

    #[tokio::test]
    async fn a_delivery_waits_for_the_stamp_being_made_but_not_longer() {
        let reserve = std::sync::Arc::new(reserve());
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

    #[tokio::test]
    async fn a_delivery_that_needs_a_stamp_waits_for_one_even_if_none_is_being_made_yet() {
        let reserve = std::sync::Arc::new(reserve());
        let maker = std::sync::Arc::clone(&reserve);
        tokio::spawn(async move {
            // The background loop, told that one is wanted.
            maker.wanted().await;
            maker.making(true);
            tokio::time::sleep(Duration::from_millis(50)).await;
            maker.making(false);
            tokio::time::sleep(Duration::from_millis(50)).await;
            maker.put(stamp(20_000, 0));
        });
        assert_eq!(reserve.take_needed(Duration::from_secs(5)).await.map(|s| s.index()), Some(0));
        // Nothing comes: it waits its time, no longer.
        let started = std::time::Instant::now();
        assert!(reserve.take_needed(Duration::from_millis(100)).await.is_none());
        assert!(started.elapsed() >= Duration::from_millis(100));
        // No stamp can be made today (no bono, or the quota spent): no wait at all.
        reserve.none_on(20_000);
        assert!(!reserve.may_come());
        let started = std::time::Instant::now();
        assert!(reserve.take_needed(Duration::from_secs(5)).await.is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
        reserve.none_on(19_999);
        assert!(reserve.may_come(), "yesterday's verdict says nothing of today");
        reserve.none_on(20_000);
        reserve.put(stamp(20_000, 1));
        assert!(reserve.may_come(), "one was made after all");
    }
}
