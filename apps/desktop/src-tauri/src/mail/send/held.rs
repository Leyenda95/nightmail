//! Mail of a conversation that already goes by its channel, while the server does not take it.
//!
//! **Nothing the server answers sends it to the recipient's mailbox.** A mail there names the address it is for, so
//! whoever runs the server could otherwise make every conversation show itself by answering `404` to the boxes, or by
//! refusing one piece of a long mail. It stays `queued` and goes again by the same way, for as long as it takes: no
//! number of tries makes it fail. Only the operator's signed notice ([`crate::mail::detour`]) lets it go another way.
//! What does fail, at once and told to the user: a mail no parcel can carry (`too-large`, a limit of the app's own),
//! the day's quota of stamps spent (`daily-limit`), and what the registry says of the recipient.
//!
//! - **One asks for all.** A try takes a stamp, and stamps are counted by the day: with the server down for hours,
//!   every mail trying by itself would spend them. So each way ([`Lane`]) closes when it fails and one mail goes to see
//!   when its time is over ([`WAITS`], longer each time); the others wait without asking. A mail the server refuses
//!   for what it is (`super::refuses_this_one`: its bytes, or no free box in its conversation) closes nothing, and
//!   waits longer each time by itself.
//! - **Once it answers**, those that waited go at random moments of the next [`SPREAD_BACK`], through the turns of
//!   [`super::paced`] like any mail.
//! - **In memory only.** The moments are in the store; how many tries there were starts again with the session.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use crate::mail::random_between;

/// How long a way stays closed after failing once, twice... and from the fifth time on.
pub const WAITS: [(Duration, Duration); 5] = [
    (Duration::from_secs(60), Duration::from_secs(3 * 60)),
    (Duration::from_secs(2 * 60), Duration::from_secs(5 * 60)),
    (Duration::from_secs(5 * 60), Duration::from_secs(10 * 60)),
    (Duration::from_secs(10 * 60), Duration::from_secs(20 * 60)),
    (Duration::from_secs(15 * 60), Duration::from_secs(30 * 60)),
];
/// The longest wait, whatever the server's `Retry-After`.
const LONGEST: i64 = 30 * 60;
/// What waited goes at random moments within this long.
pub const SPREAD_BACK: Duration = Duration::from_secs(5 * 60);

/// A way through the server that can fail apart from the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    /// The boxes of the conversations.
    Boxes,
    /// The store of the pieces of long mail.
    Parcels,
    /// The recipients' mailboxes, while the operator's notice sends the conversations' mail there.
    Mailbox,
}

#[derive(Debug, Clone, Copy, Default)]
struct Closed {
    /// Times in a row it failed.
    fails: usize,
    /// Local Unix seconds.
    until: i64,
}

#[derive(Default)]
struct State {
    lanes: [Closed; 3],
    /// The recipients waiting (message and position), with the tries of their own that failed.
    waiting: HashMap<(i64, u8), usize>,
}

#[derive(Default)]
pub(super) struct Held(Mutex<State>);

fn seconds(range: (Duration, Duration)) -> i64 {
    i64::try_from(random_between(range.0, range.1).as_secs()).unwrap_or(LONGEST)
}

fn wait_after(fails: usize) -> i64 {
    seconds(WAITS[fails.clamp(1, WAITS.len()) - 1])
}

/// A random moment for something that waited, from `at` on.
pub(super) fn spread_from(at: i64) -> i64 {
    at.saturating_add(seconds((Duration::from_secs(1), SPREAD_BACK)))
}

impl Held {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Until when `lane` is closed. A moment too far ahead comes from a clock that was put back: open.
    pub fn closed(&self, lane: Lane, now: i64) -> Option<i64> {
        let until = self.state().lanes[lane as usize].until;
        (until > now && until <= now.saturating_add(LONGEST)).then_some(until)
    }

    /// The server did not take `key` by `lane`. `all`: the answer is about the way, not about this mail. Returns when
    /// it goes again.
    pub fn failed(&self, lane: Lane, key: (i64, u8), all: bool, retry_after: Option<u64>, now: i64) -> i64 {
        let mut state = self.state();
        let own = state.waiting.entry(key).or_insert(0);
        *own += 1;
        let own = *own;
        let asked = i64::try_from(retry_after.unwrap_or(0)).unwrap_or(LONGEST);
        let mut fails = own;
        if all {
            let closed = &mut state.lanes[lane as usize];
            // Several went at the same time: they failed once, together.
            if closed.until <= now || closed.until > now.saturating_add(LONGEST) {
                closed.fails += 1;
                closed.until = now.saturating_add(wait_after(closed.fails).max(asked).min(LONGEST));
            }
            fails = fails.max(closed.fails);
        }
        now.saturating_add(wait_after(fails).max(asked).min(LONGEST))
    }

    /// `key` waits without a try (its way is closed, or nothing could begin).
    pub fn waits(&self, key: (i64, u8)) {
        self.state().waiting.entry(key).or_insert(0);
    }

    /// The server took `key` by `lane`: the way is open. Returns who waited for it.
    pub fn taken(&self, lane: Lane, key: (i64, u8)) -> Vec<(i64, u8)> {
        let mut state = self.state();
        state.waiting.remove(&key);
        let fails = std::mem::take(&mut state.lanes[lane as usize]).fails;
        if fails == 0 {
            return Vec::new();
        }
        // One that failed more times than the way itself is refused for what it is: it keeps its own wait.
        state.waiting.iter().filter(|(_, own)| **own <= fails).map(|(key, _)| *key).collect()
    }

    /// The next one of each way goes without waiting. Returns everyone who waited.
    pub fn reopen(&self) -> Vec<(i64, u8)> {
        let mut state = self.state();
        state.lanes = Default::default();
        state.waiting.keys().copied().collect()
    }

    /// Tests: the wait of every way is over.
    #[cfg(test)]
    pub fn time_goes_by(&self) {
        self.state().lanes.iter_mut().for_each(|lane| lane.until = 0);
    }

    /// `key` no longer waits here (it failed for good, or goes some other way).
    pub fn forget(&self, key: (i64, u8)) {
        self.state().waiting.remove(&key);
    }

    /// The message was deleted.
    pub fn forget_message(&self, id: i64) {
        self.state().waiting.retain(|(message, _), _| *message != id);
    }

    /// Whether some recipient of message `id` waits for the server.
    pub fn holds(&self, id: i64) -> bool {
        self.state().waiting.keys().any(|(message, _)| *message == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn a_way_that_fails_closes_for_longer_each_time_and_never_over_half_an_hour() {
        let held = Held::default();
        let mut now = NOW;
        for time in 1..=40usize {
            assert_eq!(held.closed(Lane::Boxes, now), None);
            let due = held.failed(Lane::Boxes, (1, 0), true, None, now);
            let until = held.closed(Lane::Boxes, now).expect("closed");
            let (min, max) = WAITS[time.min(WAITS.len()) - 1];
            for at in [due, until] {
                assert!((min.as_secs() as i64..=max.as_secs() as i64).contains(&(at - now)), "try {time}: {}", at - now);
            }
            now = until.max(due);
        }
        assert_eq!(held.closed(Lane::Parcels, now), None, "each way by itself");
        let due = held.failed(Lane::Parcels, (2, 0), true, Some(24 * 3600), now);
        assert_eq!(due - now, LONGEST, "a Retry-After of a day does not hold it a day");
        assert!(held.closed(Lane::Parcels, now).is_some());
        assert_eq!(held.closed(Lane::Parcels, now - 7200), None, "a clock put back does not keep it closed");
    }

    #[test]
    fn once_the_server_answers_those_that_waited_are_told_but_not_one_it_refuses_by_itself() {
        let held = Held::default();
        held.failed(Lane::Boxes, (1, 0), true, None, NOW);
        // At the same time: the way failed once, not twice.
        held.failed(Lane::Boxes, (2, 0), true, None, NOW);
        assert_eq!(held.state().lanes[Lane::Boxes as usize].fails, 1);
        held.waits((3, 1));
        held.state().waiting.insert((4, 0), 9);
        assert!(held.holds(3) && !held.holds(5));
        let mut told = held.taken(Lane::Boxes, (1, 0));
        told.sort_unstable();
        assert_eq!(told, [(2, 0), (3, 1)]);
        assert_eq!(held.closed(Lane::Boxes, NOW), None);
        assert!(!held.holds(1) && held.taken(Lane::Boxes, (2, 0)).is_empty(), "nothing had failed since");
        held.forget_message(4);
        assert!(!held.holds(4));
    }

    #[test]
    fn what_is_wrong_with_one_mailbox_closes_nothing() {
        let held = Held::default();
        assert!(held.failed(Lane::Mailbox, (1, 0), false, None, NOW) > NOW);
        assert_eq!(held.closed(Lane::Mailbox, NOW), None);
    }
}
