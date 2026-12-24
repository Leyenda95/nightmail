//! When the copies of sent mail go to the sender's own address. Each delivered mail queues a copy (`Outbox`,
//! store `sent_copies`) in its mailbox's batch: all the copies of one mailbox waiting to go share one moment,
//! drawn when the first of them is queued in the privacy mode's window ([`super::privacy`]: 1 to 10 minutes in
//! «Privado», 5 minutes to 6 hours in «Máxima privacidad»); a copy queued later takes that moment and never moves it.
//! At the moment, every copy of that mailbox at least `min_delay` old leaves in one envelope (`Outbox::deliver_batch`,
//! [`first_piece`]); younger ones stay and draw a moment of their own ([`SentCopyConfig::leftover_due`]). So the server
//! sees one envelope per mailbox and moment, never one per mail. The opening and the lock add two more:
//!
//! - **Opening and unlocking**: up to `trigger_max` mailboxes whose oldest copy is already `trigger_min_age` old
//!   ([`SentCopyConfig::trigger_picks`]) each draw a moment in `[0, open_max]` after the session loop starts (once the
//!   mailboxes were fetched), instead of waiting for their own. The rest keep their own moment, and those whose moment
//!   has already passed draw a new one, `[min_delay, max_delay]` from the opening, kept in the store
//!   ([`CopyClock::take_redraws`]), so an opening never sends more than `trigger_max` batches.
//! - **Locking**: the batches already scheduled go behind the lock screen at their own
//!   moment, never earlier (`app`: the lock's work, bounded by the mode); of those already overdue at the lock, at most
//!   `trigger_max` ([`SentCopyConfig::lock_overdue_picks`]). The rest wait for the next opening.
//! - **During the session**: each batch at its own moment, never two in a row closer than `[gap_min, gap_max]`,
//!   whichever mailboxes they are of, so mailboxes never upload in a burst.
//! - **After the computer slept** (the clock moved more than `clock_jump` since the loop last looked): as a new
//!   opening, so the batches whose moment fell while it slept do not all go on waking up. Also when it slept during a
//!   delivery (one that took longer than any real one can).
//! - **The mode switched** ([`CopyClock::follow`]): the opening's draws held in memory are dropped (the store's
//!   moments were drawn again under the new numbers), with no new picks.
//! - A batch that does not go is tried again later, waiting longer each time ([`SentCopyConfig::retry_wait`], up to
//!   `retry_max` between tries, and never before the server's `Retry-After`) for as long as it takes; neither trigger
//!   takes it before its new moment. Only an answer that will not change (a malformed request, the box does not exist)
//!   gives its copies up. A batch too large for the server (`413`) is packed again in pieces half the size; a single
//!   mail too large alone is given up.
//!
//! Each batch is an ordinary anonymous delivery (`MailboxClient::deliver`) on a Tor circuit of its own, never at a
//! mailbox's fetch, so its timing says nothing that an incoming mail's would not. The same timings on every network.
//!
//! **Which copies go, and for how long they stay** (the rule of received mail): with the
//! profile's only installation no copy goes up (`Outbox::with_alone`): the mails here are enough to restore. With
//! several, or while that is not sure (the channel not read yet, a profile restored here in the last 45 days), they
//! go, and each copy envelope leaves the server once every installation has it, or a week after the first download
//! (`crate::store::held`, kind `SENT`). An installation added later sees only what was sent from then on.
//!
//! **A long mail's copy** (the parcels of 2026-12-16): a mail too long for four boxes
//! goes up as a parcel, as it does to its recipients, and its batch carries only the ticket (`e2e::SENT_BATCH_PARCEL`).
//! The batch is still one envelope with one stamp; the pieces bring the proof of work. Another installation fetches
//! the parcel at its next reading of the conversations, and its envelope is not held there until it has
//! (`mail::channels::parcels`). The pieces are erased when the envelope leaves the server. A server without the store
//! for parcels (or with no room) gets the copy whole in the batch, as before, for the rest of the session.

use std::collections::HashMap;
use std::time::Duration;

use super::random_between;
use super::schedule::Draw;
use crate::store::{Bytes32, CopyBatch};

/// Sent-copy timings (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SentCopyConfig {
    /// The window of a mailbox's batch moment, from its oldest waiting copy. `min_delay` is also the age a copy must
    /// have to leave in its mailbox's batch.
    pub min_delay: Duration,
    pub max_delay: Duration,
    pub open_max: Duration,
    pub gap_min: Duration,
    pub gap_max: Duration,
    /// The first retry waits between this and twice this; each next one twice as long, up to `retry_max`.
    pub retry_base: Duration,
    pub retry_max: Duration,
    /// How old a mailbox's oldest copy must be (since it was queued) for its batch to go at an opening instead of at
    /// its own moment.
    pub trigger_min_age: Duration,
    /// At most this many mailboxes' batches go at one opening.
    pub trigger_max: usize,
    /// Longest sleep of the session loop before it looks at the queue again (a copy queued meanwhile).
    pub poll: Duration,
    /// More than this between two looks of the loop means the computer slept (or the clock jumped ahead): the next
    /// look is a new opening.
    pub clock_jump: Duration,
}

const MINUTE: Duration = Duration::from_secs(60);

/// A delivery that took longer than this means the computer slept during it: well above the longest a real one can
/// take (the server's time and the delivery, each within [`crate::deadlines::TOR_TOTAL`], 200 s), so a slow Tor is
/// never taken for a sleep. Mistaking one costs little: the next look is an opening.
const SLEPT_DURING_DELIVERY: Duration = Duration::from_secs(15 * 60);

/// Two pieces of one mailbox's batch (more than one envelope's worth waiting) go at least this many bytes per hour
/// apart: half the 40 MiB an hour the server takes for a box, so a large batch never uses up the hour's room for its
/// incoming mail.
pub const PIECE_BYTES_PER_HOUR: u64 = 20 * 1024 * 1024;

impl SentCopyConfig {
    /// «Máxima privacidad», the timings of before the modes. 5 minutes to 6 hours. At an opening only
    /// mailboxes whose oldest copy is 30 minutes old, at most 3, those of an opening within its first 5 minutes; at
    /// least 30 seconds to 2 minutes between two batches; retries from 5 minutes doubling up to 6 hours, with no limit
    /// of tries. The loop looks every minute, so 6 minutes without a look means the computer slept.
    pub const MAXIMUM: Self = Self {
        min_delay: Duration::from_secs(5 * 60),
        max_delay: Duration::from_secs(6 * 3600),
        open_max: Duration::from_secs(5 * 60),
        gap_min: Duration::from_secs(30),
        gap_max: Duration::from_secs(2 * 60),
        retry_base: Duration::from_secs(5 * 60),
        retry_max: Duration::from_secs(6 * 3600),
        trigger_min_age: Duration::from_secs(30 * 60),
        trigger_max: 3,
        poll: MINUTE,
        clock_jump: Duration::from_secs(6 * 60),
    };

    /// «Privado»: 1 to 10 minutes. Every floor at or below the 1-minute minimum, so a
    /// batch can go after 1 minute: at an opening the mailboxes whose oldest copy is 1 minute old, within its first 2
    /// minutes; 20 seconds to 1 minute between two batches. Retries, the cap of 3, the loop's look and the sleep rule
    /// as in «Máxima privacidad» (the same in both modes on purpose).
    pub const PRIVATE: Self = Self {
        min_delay: MINUTE,
        max_delay: Duration::from_secs(10 * 60),
        open_max: Duration::from_secs(2 * 60),
        gap_min: Duration::from_secs(20),
        gap_max: MINUTE,
        trigger_min_age: MINUTE,
        ..Self::MAXIMUM
    };

    /// When the batch of a mailbox whose first copy is queued `now` (local Unix seconds) goes: a random moment in
    /// `[min_delay, max_delay]`.
    pub fn due_at(&self, now: i64) -> i64 {
        now.saturating_add(seconds(random_between(self.min_delay, self.max_delay)))
    }

    /// The copies queued at this moment or before are old enough to leave in their mailbox's batch at `now`.
    pub fn ripe_by(&self, now: i64) -> i64 {
        now.saturating_sub(seconds(self.min_delay))
    }

    /// The new moment of the copies left behind by a batch at `now` (too young to go in it): their oldest's queuing
    /// plus a moment in the window, as if it were the first, and never before the gap after this batch.
    pub fn leftover_due(&self, oldest_queued_at: i64, now: i64) -> i64 {
        let gap = now.saturating_add(seconds(random_between(self.gap_min, self.gap_max)));
        self.due_at(oldest_queued_at).max(gap)
    }

    /// The mailboxes' batches (any order) that go at an opening at `now` (local Unix seconds): their oldest copy queued
    /// at least `trigger_min_age` ago, not waiting after a failure for a moment still to come, the oldest first, at
    /// most `trigger_max`.
    pub fn trigger_picks(&self, batches: &[CopyBatch], now: i64) -> Vec<CopyBatch> {
        let queued_by = now.saturating_sub(seconds(self.trigger_min_age));
        let mut picks: Vec<CopyBatch> = batches
            .iter()
            .filter(|batch| batch.oldest_queued_at <= queued_by && (batch.attempts == 0 || batch.due_at <= now))
            .copied()
            .collect();
        picks.sort_by_key(|batch| (batch.oldest_queued_at, batch.addr_key));
        picks.truncate(self.trigger_max);
        picks
    }

    /// Of the batches already overdue at the lock (`now`), the ones the lock's work may still send (their mailboxes):
    /// the oldest, at most `trigger_max`, as an opening would take them. The others wait for the next opening.
    pub fn lock_overdue_picks(&self, batches: &[CopyBatch], now: i64) -> Vec<Bytes32> {
        let mut overdue: Vec<&CopyBatch> = batches.iter().filter(|batch| batch.due_at <= now).collect();
        overdue.sort_by_key(|batch| (batch.oldest_queued_at, batch.addr_key));
        overdue.iter().take(self.trigger_max).map(|batch| batch.addr_key).collect()
    }

    /// The wait before trying again a batch that has failed `attempts` times before this one.
    pub fn retry_wait(&self, attempts: u32) -> Duration {
        let base = self.retry_base.saturating_mul(1 << attempts.min(16)).min(self.retry_max);
        random_between(base, base.saturating_mul(2).min(self.retry_max))
    }

    /// The batch that failed `attempts` times before this one, refused at `now` with this `Retry-After` (seconds) if
    /// any: when it goes again. Never before the server said.
    pub fn retry_due(&self, attempts: u32, retry_after: Option<u64>, now: i64) -> i64 {
        let wait = seconds(self.retry_wait(attempts));
        let asked = retry_after.map_or(0, |after| i64::try_from(after).unwrap_or(i64::MAX));
        now.saturating_add(wait.max(asked))
    }
}

impl Default for SentCopyConfig {
    fn default() -> Self {
        Self::PRIVATE
    }
}

/// The wait after a piece of `bytes` before the next piece of the same mailbox ([`PIECE_BYTES_PER_HOUR`]). Under 1 MiB
/// it is under 3 minutes, and the gap between batches is usually the longer wait.
pub fn piece_spacing(bytes: usize) -> Duration {
    let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
    Duration::from_secs(bytes.saturating_mul(3600) / PIECE_BYTES_PER_HOUR)
}

/// The first piece of a mailbox's batch: of mails of these sizes (in age order, each as it was signed for its
/// recipient), the ones that go now, first-fit in age order into one envelope of at most `limit` bytes
/// ([`super::e2e::sent_batch_length`]) and [`super::e2e::MAX_SENT_BATCH_ENTRIES`] entries. The oldest always goes,
/// alone if it is larger than `limit` (it is the server that decides: a single mail refused as too large is given up).
/// The rest wait for the next piece. Their positions, in age order.
pub fn first_piece(lengths: &[usize], limit: usize) -> Vec<usize> {
    use super::e2e::{MAX_SENT_BATCH_ENTRIES, SENT_BATCH_ENTRY_OVERHEAD, sent_batch_length};
    let mut piece = Vec::new();
    let mut total = sent_batch_length([]);
    for (index, &length) in lengths.iter().enumerate() {
        if piece.len() == MAX_SENT_BATCH_ENTRIES {
            break;
        }
        let with = total.saturating_add(SENT_BATCH_ENTRY_OVERHEAD).saturating_add(length);
        if piece.is_empty() || with <= limit {
            piece.push(index);
            total = with;
        }
    }
    piece
}

/// In «Máxima privacidad», the longest a copy's read mark waits, set ahead, after the copy is downloaded.
pub const COPY_MARK_DELAY_MAX: Duration = Duration::from_secs(3 * 3600);

/// How far ahead (seconds) a downloaded copy's read mark is set: a random moment in `[0, max]` (the privacy mode's
/// `copy_mark_delay_max`). With the read marks' own wait on top, the server does not see every copy read as it
/// arrives.
pub fn copy_mark_delay(max: Duration) -> i64 {
    seconds(random_between(Duration::ZERO, max))
}

fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// What the session loop does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Deliver this mailbox's batch now.
    Deliver(CopyBatch),
    /// Nothing due: look again after this long.
    Wait(Duration),
}

/// When each mailbox's batch goes, for one session loop (a new one at each opening and unlock).
pub struct CopyClock {
    config: SentCopyConfig,
    draw: Draw,
    /// The opening's draw has been made.
    opened: bool,
    /// Mailboxes whose batch was old enough at the opening: their moment in its window (local Unix seconds).
    opening: HashMap<Bytes32, i64>,
    /// No batch goes before this (the gap after the last one, of any mailbox).
    not_before: i64,
    /// When the loop last looked or finished a delivery (local Unix seconds), to tell that the computer slept.
    last_seen: Option<i64>,
    /// Moments the opening drew again (mailbox, local Unix seconds), for the loop to keep in the store.
    redraws: Vec<(Bytes32, i64)>,
}

impl CopyClock {
    pub fn new(config: SentCopyConfig) -> Self {
        let opening = HashMap::new();
        let (not_before, redraws) = (i64::MIN, Vec::new());
        Self { config, draw: random_between, opened: false, opening, not_before, last_seen: None, redraws }
    }

    /// The moments the opening drew again since the last call (mailbox, local Unix seconds): the caller keeps them in
    /// the store (`LocalStore::set_batch_due`), so a mode switch or the lock's work goes by the moment really drawn.
    pub fn take_redraws(&mut self) -> Vec<(Bytes32, i64)> {
        std::mem::take(&mut self.redraws)
    }

    /// No batch goes before this (local Unix seconds): the gap after the last delivery.
    pub fn not_before(&self) -> i64 {
        self.not_before
    }

    /// Starting with no batch before `at` (the gap after one the lock's work sent).
    pub fn starting_after(mut self, at: i64) -> Self {
        self.not_before = at;
        self
    }

    /// No batch before `at` either (the gap after one sent elsewhere, such as by «Subir todo ahora»).
    pub fn hold_until(&mut self, at: i64) {
        self.not_before = self.not_before.max(at);
    }

    /// Tests: draws with `draw` instead of at random.
    #[cfg(test)]
    pub(crate) fn with_draw(mut self, draw: Draw) -> Self {
        self.draw = draw;
        self
    }

    /// The batch the lock's work sends next, and when (local Unix seconds): the one due
    /// soonest, at its own moment and never before `not_before` (the gap after the last one), never earlier. `None`
    /// once none is due by `horizon`: those wait for the next opening.
    pub fn lock_next(batches: &[CopyBatch], not_before: i64, horizon: i64) -> Option<(CopyBatch, i64)> {
        let first = batches.iter().min_by_key(|batch| (batch.due_at, batch.addr_key))?;
        let at = first.due_at.max(not_before);
        (at <= horizon).then_some((*first, at))
    }

    /// The privacy mode's timings now (read at every look of the loop). Changed (the mode switched): the opening's
    /// draws held in memory are dropped, with no new picks, so each batch goes at its moment in the store, drawn again
    /// under the new numbers by the switch.
    pub fn follow(&mut self, config: SentCopyConfig) {
        if config != self.config {
            self.config = config;
            self.opening.clear();
        }
    }

    /// With the mailboxes' batches waiting (any order) at `now` (local Unix seconds): the one to deliver now, or how
    /// long to wait.
    pub fn next(&mut self, batches: &[CopyBatch], now: i64) -> Next {
        if self.last_seen.is_some_and(|seen| now.saturating_sub(seen) > seconds(self.config.clock_jump)) {
            // The computer slept: a new opening, so at most `trigger_max` of the batches whose moment passed meanwhile
            // go now, and the rest draw a new moment.
            self.opened = false;
            self.opening.clear();
        }
        self.last_seen = Some(now);
        if !self.opened {
            self.opened = true;
            let picks = self.config.trigger_picks(batches, now);
            for batch in &picks {
                let at = now.saturating_add(seconds((self.draw)(Duration::ZERO, self.config.open_max)));
                self.opening.insert(batch.addr_key, at);
            }
            // Overdue and not a pick: a new moment of its own, so the opening never sends more than the picks.
            for batch in batches.iter().filter(|batch| batch.due_at <= now && !picks.contains(batch)) {
                let at = now.saturating_add(seconds((self.draw)(self.config.min_delay, self.config.max_delay)));
                self.opening.insert(batch.addr_key, at);
                self.redraws.push((batch.addr_key, at));
            }
        }
        let at = |batch: &CopyBatch| self.opening.get(&batch.addr_key).copied().unwrap_or(batch.due_at);
        let Some(first) = batches.iter().min_by_key(|batch| (at(batch), batch.addr_key)) else {
            return Next::Wait(self.config.poll);
        };
        let when = at(first).max(self.not_before);
        if when <= now {
            return Next::Deliver(*first);
        }
        let wait = Duration::from_secs(u64::try_from(when - now).unwrap_or(u64::MAX));
        Next::Wait(wait.min(self.config.poll))
    }

    /// A delivery of mailbox `addr_key`'s batch was made at `now` (whatever came of it: its next moment, a failure's
    /// or the next piece's, is in the store).
    pub fn delivered(&mut self, addr_key: Bytes32, now: i64) {
        self.opening.remove(&addr_key);
        // A slow delivery (Tor) is not the computer sleeping, but one longer than any real delivery can be is: the
        // computer slept during it, so the last look stays the one before it and the next look is an opening.
        let slept = self.last_seen.is_some_and(|seen| now.saturating_sub(seen) > seconds(SLEPT_DURING_DELIVERY));
        if !slept {
            self.last_seen = Some(now);
        }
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

    /// The batch of mailbox `key`, its oldest copy queued at `oldest`, due at `due_at`.
    fn batch(key: u8, oldest: i64, due_at: i64) -> CopyBatch {
        CopyBatch { addr_key: [key; 32], oldest_queued_at: oldest, due_at, attempts: 0, copies: 1 }
    }

    const NOW: i64 = 1_000_000;

    #[test]
    fn a_batch_is_due_between_five_minutes_and_six_hours_later() {
        let config = SentCopyConfig::MAXIMUM;
        for _ in 0..200 {
            let due = config.due_at(NOW);
            assert!((NOW + 300..=NOW + 6 * 3600).contains(&due), "{due}");
        }
    }

    #[test]
    fn copies_too_young_stay_behind_and_draw_from_their_own_oldest_never_before_the_gap() {
        for (config, floor) in [(SentCopyConfig::PRIVATE, 60), (SentCopyConfig::MAXIMUM, 300)] {
            assert_eq!(config.ripe_by(NOW), NOW - floor, "the mode's floor: {floor} seconds");
            for _ in 0..100 {
                let due = config.leftover_due(NOW - 10, NOW);
                let window = NOW - 10 + floor..=NOW - 10 + seconds(config.max_delay);
                assert!(window.contains(&due), "from its own oldest, in the window: {}", due - NOW);
                let due = config.leftover_due(NOW - 9 * 3600, NOW);
                let gap = NOW + seconds(config.gap_min)..=NOW + seconds(config.gap_max);
                assert!(gap.contains(&due), "long overdue: after the gap, not at once: {}", due - NOW);
            }
        }
    }

    #[test]
    fn a_trigger_takes_the_three_mailboxes_with_the_oldest_copies_and_none_waiting_after_a_failure() {
        let config = SentCopyConfig::MAXIMUM;
        let old = |key, age| batch(key, NOW - age, NOW + 3600);
        let batches = [old(1, 1800), old(2, 1799), old(3, 7200), old(4, 3600), old(5, 2000)];
        let picks: Vec<u8> = config.trigger_picks(&batches, NOW).iter().map(|b| b.addr_key[0]).collect();
        assert_eq!(picks, [3, 4, 5], "the oldest three; the fourth waits, the one queued 29:59 ago too");
        let failed = CopyBatch { attempts: 1, ..old(6, 9000) };
        let retry_due = CopyBatch { attempts: 4, due_at: NOW, ..old(7, 9000) };
        let picks: Vec<u8> = config.trigger_picks(&[failed, retry_due], NOW).iter().map(|b| b.addr_key[0]).collect();
        assert_eq!(picks, [7], "one that failed waits for its own new moment, unless that has come");
    }

    #[test]
    fn during_the_session_each_batch_waits_for_its_own_moment() {
        let mut clock = CopyClock::new(SentCopyConfig::MAXIMUM).with_draw(least);
        let fresh = batch(1, NOW, NOW + 1000);
        assert_eq!(clock.next(&[fresh], NOW), Next::Wait(MINUTE), "not due: the loop looks again within a minute");
        assert_eq!(clock.next(&[fresh], NOW + 999), Next::Wait(Duration::from_secs(1)));
        assert_eq!(clock.next(&[fresh], NOW + 1000), Next::Deliver(fresh));
        assert_eq!(clock.next(&[], NOW), Next::Wait(MINUTE), "nothing waiting");
    }

    #[test]
    fn at_the_opening_old_batches_draw_a_moment_in_its_window_and_fresh_ones_do_not() {
        let mut clock = CopyClock::new(SentCopyConfig::MAXIMUM).with_draw(most);
        let old = batch(1, NOW - 1800, NOW + 5 * 3600);
        let fresh = batch(2, NOW - 1799, NOW + 1);
        assert_eq!(clock.next(&[old, fresh], NOW), Next::Wait(Duration::from_secs(1)));
        assert_eq!(clock.next(&[old, fresh], NOW + 1), Next::Deliver(fresh), "the fresh one keeps its own moment");
        clock.delivered([2; 32], NOW + 1);
        assert_eq!(clock.next(&[old], NOW + 299), Next::Wait(Duration::from_secs(1)), "the old one: 5 minutes at most");
        assert_eq!(clock.next(&[old], NOW + 300), Next::Deliver(old), "not 5 hours");
        let overdue = batch(3, NOW - 7 * 3600, NOW - 3600);
        let mut soon = CopyClock::new(SentCopyConfig::MAXIMUM).with_draw(least);
        assert_eq!(soon.next(&[overdue], NOW), Next::Deliver(overdue), "drawn at 0: at once");
    }

    #[test]
    fn at_the_opening_overdue_batches_beyond_the_three_picks_draw_a_moment_of_their_own() {
        let mut clock = CopyClock::new(SentCopyConfig::MAXIMUM).with_draw(least);
        let overdue: Vec<CopyBatch> = (1..=5).map(|key| batch(key, NOW - 7200 - i64::from(key), NOW - 60)).collect();
        let young = batch(6, NOW - 600, NOW - 60);
        let mut all = overdue.clone();
        all.push(young);
        let mut sent = Vec::new();
        let mut now = NOW;
        while let Next::Deliver(batch) = clock.next(&all, now) {
            sent.push(batch.addr_key[0]);
            all.retain(|b| b.addr_key != batch.addr_key);
            clock.delivered(batch.addr_key, now);
            now += 30;
        }
        assert_eq!(sent, [3, 4, 5], "only the three oldest, never all the overdue ones");
        let mut redrawn: Vec<(u8, i64)> = clock.take_redraws().iter().map(|&(key, at)| (key[0], at)).collect();
        redrawn.sort_unstable();
        assert_eq!(redrawn, [(1, NOW + 300), (2, NOW + 300), (6, NOW + 300)], "the others' new moments, to store");
        assert!(clock.take_redraws().is_empty(), "taken once");
        assert_eq!(clock.next(&all, NOW + 299), Next::Wait(Duration::from_secs(1)), "the rest: 5 minutes at least");
    }

    #[test]
    fn after_a_jump_of_the_clock_only_three_go() {
        let mut clock = CopyClock::new(SentCopyConfig::MAXIMUM).with_draw(least);
        assert_eq!(clock.next(&[], NOW), Next::Wait(MINUTE), "the opening, with nothing waiting yet");
        // Five mailboxes whose moments all fall while the computer sleeps for three hours.
        let mut all: Vec<CopyBatch> =
            (1..=5).map(|key| batch(key, NOW - i64::from(key), NOW + 600 * i64::from(key))).collect();
        let woke = NOW + 3 * 3600;
        let mut sent = Vec::new();
        let mut now = woke;
        while let Next::Deliver(batch) = clock.next(&all, now) {
            sent.push(batch.addr_key[0]);
            all.retain(|b| b.addr_key != batch.addr_key);
            clock.delivered(batch.addr_key, now);
            now += 30;
        }
        assert_eq!(sent, [3, 4, 5], "only the three oldest, as at an opening");
        assert_eq!(clock.next(&all, woke + 299), Next::Wait(Duration::from_secs(1)), "the rest: a new moment");
    }

    #[test]
    fn a_sleep_during_a_delivery_is_a_jump_too() {
        let mut clock = CopyClock::new(SentCopyConfig::MAXIMUM).with_draw(least);
        assert_eq!(clock.next(&[], NOW), Next::Wait(MINUTE), "the opening, with nothing waiting yet");
        // Six mailboxes: the first goes at its moment, and the computer sleeps three hours during its delivery, while
        // the other five's moments fall.
        let mut all: Vec<CopyBatch> =
            (1..=6).map(|key| batch(key, NOW - i64::from(key), NOW + 60 * i64::from(key))).collect();
        let Next::Deliver(first) = clock.next(&all, NOW + 60) else { panic!("the first is due") };
        assert_eq!(first.addr_key[0], 1);
        all.retain(|b| b.addr_key != first.addr_key);
        let woke = NOW + 60 + 3 * 3600;
        clock.delivered(first.addr_key, woke);
        let mut sent = Vec::new();
        let mut now = woke + 30;
        while let Next::Deliver(batch) = clock.next(&all, now) {
            sent.push(batch.addr_key[0]);
            all.retain(|b| b.addr_key != batch.addr_key);
            clock.delivered(batch.addr_key, now);
            now += 30;
        }
        assert_eq!(sent, [4, 5, 6], "only the three oldest, as at an opening");
        assert!(!clock.take_redraws().is_empty(), "the rest drew a new moment");
    }

    #[test]
    fn a_normal_minute_step_or_a_slow_delivery_is_not_a_jump() {
        // Drawn at the most: a new opening would hold the fifth batch back for six hours.
        let mut clock = CopyClock::new(SentCopyConfig::MAXIMUM).with_draw(most);
        assert_eq!(clock.next(&[], NOW), Next::Wait(MINUTE), "the opening, with nothing waiting yet");
        // Queued after the opening, all due within the hour. The loop looks every minute, and each delivery takes ten
        // minutes.
        let mut all: Vec<CopyBatch> =
            (1..=5).map(|key| batch(key, NOW + i64::from(key), NOW + 1800 + i64::from(key))).collect();
        let mut sent = Vec::new();
        let mut now = NOW;
        while now < NOW + 6 * 3600 && !all.is_empty() {
            match clock.next(&all, now) {
                Next::Deliver(batch) => {
                    sent.push(batch.addr_key[0]);
                    all.retain(|b| b.addr_key != batch.addr_key);
                    now += 600;
                    clock.delivered(batch.addr_key, now);
                }
                Next::Wait(wait) => now += i64::try_from(wait.as_secs()).unwrap(),
            }
        }
        assert_eq!(sent, [1, 2, 3, 4, 5], "each at its own moment, none held back as at an opening");
    }

    /// No burst across mailboxes: batches of different mailboxes due at the same moment go one by one, the gap apart.
    #[test]
    fn two_mailboxes_batches_never_go_one_right_after_the_other() {
        for (config, gap) in [(SentCopyConfig::PRIVATE, 20), (SentCopyConfig::MAXIMUM, 30)] {
            let mut clock = CopyClock::new(config).with_draw(least);
            let mut all: Vec<CopyBatch> = (1..=3).map(|key| batch(key, NOW, NOW)).collect();
            assert_eq!(clock.next(&[], NOW - 1), Next::Wait(MINUTE), "the opening, with nothing waiting yet");
            let mut times = Vec::new();
            let mut now = NOW;
            while !all.is_empty() {
                match clock.next(&all, now) {
                    Next::Deliver(batch) => {
                        times.push(now);
                        all.retain(|b| b.addr_key != batch.addr_key);
                        clock.delivered(batch.addr_key, now);
                    }
                    Next::Wait(wait) => now += i64::try_from(wait.as_secs()).unwrap(),
                }
            }
            assert_eq!(times, [NOW, NOW + gap, NOW + 2 * gap], "the gap after each, whatever the mailbox");
        }
    }

    #[test]
    fn a_failure_waits_longer_each_time_up_to_six_hours_and_never_before_the_retry_after() {
        let config = SentCopyConfig::MAXIMUM;
        for _ in 0..50 {
            assert!((Duration::from_secs(300)..=Duration::from_secs(600)).contains(&config.retry_wait(0)));
            assert!((Duration::from_secs(1200)..=Duration::from_secs(2400)).contains(&config.retry_wait(2)));
            assert_eq!(config.retry_wait(30), config.retry_max);
            assert!((NOW + 300..=NOW + 600).contains(&config.retry_due(0, None, NOW)));
            assert!((NOW + 300..=NOW + 600).contains(&config.retry_due(0, Some(60), NOW)), "a shorter one: ours");
            assert_eq!(config.retry_due(0, Some(3600), NOW), NOW + 3600, "the server's, when longer");
        }
    }

    #[test]
    fn in_private_a_batch_is_due_between_one_and_ten_minutes_later_and_retries_still_reach_six_hours() {
        let config = SentCopyConfig::PRIVATE;
        for _ in 0..200 {
            let due = config.due_at(NOW);
            assert!((NOW + 60..=NOW + 600).contains(&due), "{due}");
        }
        assert!((Duration::from_secs(300)..=Duration::from_secs(600)).contains(&config.retry_wait(0)));
        assert_eq!(config.retry_wait(30), Duration::from_secs(6 * 3600), "not capped by the 10-minute window");
        assert_eq!(SentCopyConfig::default(), SentCopyConfig::PRIVATE);
    }

    #[test]
    fn in_private_the_opening_takes_mailboxes_whose_oldest_copy_is_one_minute_old_within_two_minutes() {
        let config = SentCopyConfig::PRIVATE;
        let batches = [batch(1, NOW - 60, NOW + 500), batch(2, NOW - 59, NOW + 500)];
        let picks: Vec<u8> = config.trigger_picks(&batches, NOW).iter().map(|b| b.addr_key[0]).collect();
        assert_eq!(picks, [1], "a minute old, not 59 seconds");
        let mut clock = CopyClock::new(config).with_draw(most);
        assert_eq!(clock.next(&batches, NOW), Next::Wait(MINUTE));
        assert_eq!(clock.next(&batches, NOW + 119), Next::Wait(Duration::from_secs(1)));
        assert_eq!(clock.next(&batches, NOW + 120), Next::Deliver(batches[0]), "2 minutes at most");
    }

    #[test]
    fn a_mode_switch_drops_the_opening_draws_without_new_picks() {
        let mut clock = CopyClock::new(SentCopyConfig::MAXIMUM).with_draw(most);
        let old = batch(1, NOW - 3600, NOW + 5 * 3600);
        assert_eq!(clock.next(&[old], NOW), Next::Wait(MINUTE), "picked: due in the opening's 5 minutes");
        clock.follow(SentCopyConfig::MAXIMUM);
        assert_eq!(clock.next(&[old], NOW + 300), Next::Deliver(old), "the same mode: nothing changes");
        let mut clock = CopyClock::new(SentCopyConfig::MAXIMUM).with_draw(most);
        assert_eq!(clock.next(&[old], NOW), Next::Wait(MINUTE));
        clock.follow(SentCopyConfig::PRIVATE);
        // The switch redrew the store's moment (here 10 minutes from now): that is the one that counts now.
        let redrawn = CopyBatch { due_at: NOW + 600, ..old };
        assert_eq!(clock.next(&[redrawn], NOW + 300), Next::Wait(MINUTE), "the opening's moment is gone");
        assert_eq!(clock.next(&[redrawn], NOW + 600), Next::Deliver(redrawn), "no new pick either");
    }

    #[test]
    fn the_lock_takes_at_most_three_mailboxes_already_overdue_the_oldest() {
        let config = SentCopyConfig::PRIVATE;
        let batches: Vec<CopyBatch> = (1..=5).map(|key| batch(key, NOW - 100 * i64::from(key), NOW - 10)).collect();
        let mut picks: Vec<u8> = config.lock_overdue_picks(&batches, NOW).iter().map(|key| key[0]).collect();
        picks.sort_unstable();
        assert_eq!(picks, [3, 4, 5]);
        let later = batch(6, NOW - 9000, NOW + 10);
        assert!(config.lock_overdue_picks(&[later], NOW).is_empty(), "not overdue: at its moment");
    }

    #[test]
    fn the_lock_sends_each_batch_at_its_own_moment_never_earlier_and_only_within_its_horizon() {
        let (a, b) = (batch(1, NOW - 10, NOW + 120), batch(2, NOW - 5, NOW + 3600));
        assert_eq!(CopyClock::lock_next(&[b, a], NOW, NOW + 900), Some((a, NOW + 120)), "at its moment, not now");
        assert_eq!(CopyClock::lock_next(&[a], NOW + 200, NOW + 900), Some((a, NOW + 200)), "after the gap");
        assert_eq!(CopyClock::lock_next(&[b], NOW, NOW + 900), None, "due after the horizon: the next opening");
        assert_eq!(CopyClock::lock_next(&[a], NOW + 901, NOW + 900), None, "the gap would pass the horizon");
        assert_eq!(CopyClock::lock_next(&[], NOW, NOW + 900), None);
    }

    #[test]
    fn packing_takes_the_mails_in_age_order_first_fit_and_the_oldest_always() {
        use crate::mail::e2e::{MAX_SENT_BATCH_LENGTH, sent_batch_length};
        assert_eq!(first_piece(&[300; 5], MAX_SENT_BATCH_LENGTH), [0, 1, 2, 3, 4], "5 small mails: one piece");
        let mib = 1024 * 1024;
        let two_big = [20 * mib, 20 * mib];
        assert_eq!(first_piece(&two_big, MAX_SENT_BATCH_LENGTH), [0], "2 × 20 MiB: two pieces");
        let limit = sent_batch_length([1000, 1000]);
        assert_eq!(first_piece(&[1000, 5000, 1000, 1000], limit), [0, 2], "first fit: a large one waits, a later fits");
        assert_eq!(first_piece(&[5000, 100], 4096), [0], "the oldest goes even alone above the limit");
        assert!(first_piece(&[], 4096).is_empty());
        let many = vec![1; 70_000];
        assert_eq!(first_piece(&many, MAX_SENT_BATCH_LENGTH).len(), 65_535, "at most 65 535 entries");
        assert_eq!(piece_spacing(20 * mib), Duration::from_secs(3600), "20 MiB an hour");
        assert_eq!(piece_spacing(mib), Duration::from_secs(180));
        assert_eq!(piece_spacing(4096), Duration::ZERO, "small: the gap is the longer wait");
    }
}
