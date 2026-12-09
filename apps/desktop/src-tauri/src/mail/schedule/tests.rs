//! The schedule on tokio's paused clock: waits are exact and take no real time.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use super::*;

const C: ScheduleConfig = ScheduleConfig::DEFAULT;
/// How long a fake fetch takes.
const FETCH: Duration = Duration::from_secs(3);

fn key(n: u8) -> [u8; 32] {
    [n; 32]
}

fn lowest(min: Duration, _: Duration) -> Duration {
    min
}

fn highest(_: Duration, max: Duration) -> Duration {
    max
}

/// One fake fetch: which address, when it started and when it ended.
#[derive(Debug, Clone, Copy)]
struct Fetch {
    key: [u8; 32],
    start: Instant,
    end: Instant,
}

/// Addresses that can change, and a log of the fetches (each takes `FETCH`).
struct FakeBoxes {
    addresses: Mutex<Vec<[u8; 32]>>,
    log: Mutex<Vec<Fetch>>,
}

impl FakeBoxes {
    fn new(n: u8) -> Arc<Self> {
        Arc::new(Self { addresses: Mutex::new((1..=n).map(key).collect()), log: Mutex::default() })
    }

    fn log(&self) -> Vec<Fetch> {
        self.log.lock().unwrap().clone()
    }

    fn of(&self, k: [u8; 32]) -> Vec<Fetch> {
        self.log().into_iter().filter(|f| f.key == k).collect()
    }
}

impl Mailboxes for FakeBoxes {
    fn addresses(&self) -> BoxFuture<'_, Option<Vec<[u8; 32]>>> {
        Box::pin(async move { Some(self.addresses.lock().unwrap().clone()) })
    }

    fn fetch(&self, addr_key: [u8; 32]) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let start = Instant::now();
            tokio::time::sleep(FETCH).await;
            self.log.lock().unwrap().push(Fetch { key: addr_key, start, end: Instant::now() });
        })
    }
}

/// A running loop and what drives it.
struct Running {
    boxes: Arc<FakeBoxes>,
    wake: Arc<Notify>,
    refresh: Arc<AtomicBool>,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
    started: Instant,
}

impl Running {
    fn start(boxes: Arc<FakeBoxes>, draw: Option<Draw>) -> Self {
        let (wake, refresh) = (Arc::new(Notify::new()), Arc::new(AtomicBool::new(false)));
        let (stop, stopped) = watch::channel(false);
        let started = Instant::now();
        let mut schedule = Schedule::new(C, started);
        if let Some(draw) = draw {
            schedule = schedule.with_draw(draw);
        }
        let (b, w, r) = (Arc::clone(&boxes), Arc::clone(&wake), Arc::clone(&refresh));
        let task = tokio::spawn(async move {
            let signals = Signals { wake: &w, refresh: &r, stop: stopped };
            poll_with(b.as_ref(), schedule, signals, || true).await;
        });
        Self { boxes, wake, refresh, stop, task, started }
    }

    fn refresh(&self) {
        self.refresh.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }

    async fn stop(self) -> Arc<FakeBoxes> {
        self.stop.send_replace(true);
        self.task.await.unwrap();
        self.boxes
    }
}

async fn run_for(d: Duration) {
    tokio::time::sleep(d).await;
}

/// No two fetches overlap or start together, and the next one never starts before the minimum gap.
fn assert_one_at_a_time(log: &[Fetch]) {
    for pair in log.windows(2) {
        assert!(pair[1].start >= pair[0].end + C.gap_min && pair[1].start > pair[0].start, "together: {pair:?}");
    }
}

/// A round of `keys` addresses from `from` in `log`: the first fetch within `start_max` of `from`; until every
/// address has had its fetch, each next one starts 0-10 s after the end of the previous one. Returns the order in
/// which they had their first fetch.
fn assert_round(log: &[Fetch], from: Instant, keys: usize) -> Vec<[u8; 32]> {
    let mut order: Vec<[u8; 32]> = Vec::new();
    let mut last = 0;
    for (i, fetch) in log.iter().enumerate() {
        if !order.contains(&fetch.key) {
            order.push(fetch.key);
        }
        if order.len() == keys {
            last = i;
            break;
        }
    }
    assert_eq!(order.len(), keys, "every address fetched: {log:?}");
    assert!(log[0].start >= from && log[0].start <= from + C.start_max, "first within 0-10 s: {:?}", log[0]);
    for pair in log[..=last].windows(2) {
        let gap = pair[1].start - pair[0].end;
        assert!((C.gap_min..=C.gap_max).contains(&gap), "gap {gap:?} outside 0-10 s");
    }
    order
}

// ---------- The schedule alone ----------

#[test]
fn each_address_waits_its_own_random_period_of_10_to_30_s() {
    let now = Instant::now();
    let mut schedule = Schedule::new(C, now);
    schedule.track(&[key(1)], now);
    let mut waits = Vec::new();
    for _ in 0..300 {
        schedule.fetched(key(1), now);
        waits.push(schedule.due[&key(1)].unwrap() - now);
    }
    assert!(waits.iter().all(|w| (C.period_min..=C.period_max).contains(w)), "outside 10-30 s");
    let (lo, hi) = (waits.iter().min().unwrap(), waits.iter().max().unwrap());
    assert!(*hi - *lo > Duration::from_secs(10), "drawn again every time, across the range: {lo:?}..{hi:?}");
}

#[test]
fn addresses_do_not_share_a_moment() {
    let now = Instant::now();
    let mut schedule = Schedule::new(C, now);
    let keys: Vec<_> = (1..=8).map(key).collect();
    schedule.track(&keys, now);
    for k in &keys {
        schedule.fetched(*k, now);
    }
    let next: HashSet<_> = schedule.due.values().copied().collect();
    assert!(next.len() > 1, "each its own period");
}

#[test]
fn rounds_go_in_a_fresh_random_order() {
    let keys: Vec<_> = (1..=8).map(key).collect();
    let orders: HashSet<Vec<[u8; 32]>> = (0..10)
        .map(|_| {
            let now = Instant::now();
            let mut schedule = Schedule::new(C, now);
            schedule.track(&keys, now);
            schedule.round.iter().copied().collect()
        })
        .collect();
    assert!(orders.len() > 1, "not always the same order");
    for order in &orders {
        assert_eq!(order.iter().collect::<HashSet<_>>().len(), 8, "each address once");
    }
}

#[test]
fn new_addresses_join_the_round_and_gone_ones_are_forgotten() {
    let now = Instant::now();
    let mut schedule = Schedule::new(C, now).with_draw(highest);
    schedule.track(&[key(1), key(2)], now);
    assert_eq!(schedule.next().unwrap().1, now + C.start_max, "the round starts within 0-10 s");
    let later = now + Duration::from_secs(60);
    schedule.fetched(key(1), later);
    schedule.fetched(key(2), later);
    let kept = schedule.due[&key(1)];
    schedule.free_at = later;
    schedule.track(&[key(1), key(3)], later);
    assert_eq!(schedule.due[&key(1)], kept, "a known address keeps its moment");
    assert!(!schedule.due.contains_key(&key(2)));
    assert_eq!(schedule.next(), Some((key(3), later + C.start_max)), "the new one within 0-10 s");
    schedule.fetched(key(2), later);
    assert!(!schedule.due.contains_key(&key(2)), "a fetch that ends after its address is gone does not bring it back");
}

#[test]
fn addresses_due_together_are_not_fetched_together() {
    let now = Instant::now();
    let mut schedule = Schedule::new(C, now).with_draw(highest);
    schedule.track(&[key(1), key(2)], now);
    schedule.fetched(key(1), now);
    schedule.fetched(key(2), now);
    let (first, at) = schedule.next().unwrap();
    assert_eq!(at, now + C.period_max, "both due at the same moment: one goes");
    let end = at + FETCH;
    schedule.fetched(first, end);
    let (second, at) = schedule.next().unwrap();
    assert_ne!(second, first);
    assert_eq!(at, end + C.gap_max, "the other one waits for the gap");
}

#[test]
fn a_refresh_never_delays_an_address_due_sooner_than_its_turn() {
    let now = Instant::now();
    let mut schedule = Schedule::new(C, now).with_draw(highest);
    schedule.track(&[key(1), key(2)], now);
    schedule.fetched(key(1), now);
    schedule.fetched(key(2), now);
    schedule.due.insert(key(2), Some(now + Duration::from_secs(1)));
    schedule.free_at = now;
    schedule.refresh(now);
    assert_eq!(schedule.next(), Some((key(2), now + Duration::from_secs(1))), "its own moment, not its turn");
    schedule.fetched(key(2), now + Duration::from_secs(4));
    assert_eq!(schedule.round.iter().copied().collect::<Vec<_>>(), [key(1)], "it left the round");
}

// ---------- The loop, on the paused clock ----------

#[tokio::test(start_paused = true)]
async fn the_loop_fetches_each_address_on_its_own_random_period() {
    let running = Running::start(FakeBoxes::new(1), None);
    run_for(Duration::from_secs(30 * 60)).await;
    let boxes = running.stop().await;
    let log = boxes.of(key(1));
    assert!(log.len() > 50, "{} fetches in 30 min", log.len());
    let periods: Vec<Duration> = log.windows(2).map(|w| w[1].start - w[0].end).collect();
    // Alone, the gap (0-10 s) is never longer than the period, so the period is what it waits.
    assert!(periods.iter().all(|p| (C.period_min..=C.period_max).contains(p)), "{periods:?}");
    let distinct: HashSet<_> = periods.iter().collect();
    assert!(distinct.len() > periods.len() / 2, "drawn again each cycle");
}

#[tokio::test(start_paused = true)]
async fn several_addresses_are_fetched_one_by_one_never_together() {
    let running = Running::start(FakeBoxes::new(4), None);
    run_for(Duration::from_secs(30 * 60)).await;
    let boxes = running.stop().await;
    assert_one_at_a_time(&boxes.log());
    for n in 1..=4 {
        let own = boxes.of(key(n));
        assert!(own.len() > 20, "address {n}: {} fetches", own.len());
        assert!(own.windows(2).all(|w| w[1].start >= w[0].end + C.period_min), "its own clock");
    }
}

#[tokio::test(start_paused = true)]
async fn addresses_forced_to_the_same_moment_still_go_one_by_one() {
    // Every draw at its minimum: no gap at all, and all addresses due at the same instants.
    let running = Running::start(FakeBoxes::new(3), Some(lowest));
    run_for(Duration::from_secs(5 * 60)).await;
    let boxes = running.stop().await;
    let log = boxes.log();
    assert!(log.len() > 10);
    assert_one_at_a_time(&log);
    let starts: HashSet<_> = log.iter().map(|f| f.start).collect();
    assert_eq!(starts.len(), log.len(), "no two fetches start together");
}

#[tokio::test(start_paused = true)]
async fn opening_fetches_every_address_one_by_one_in_a_random_order() {
    let mut orders = HashSet::new();
    for _ in 0..8 {
        let running = Running::start(FakeBoxes::new(5), None);
        let started = running.started;
        run_for(Duration::from_secs(90)).await;
        let log = running.stop().await.log();
        assert_one_at_a_time(&log);
        orders.insert(assert_round(&log, started, 5));
    }
    assert!(orders.len() > 1, "a fresh order each time");
}

#[tokio::test(start_paused = true)]
async fn the_gaps_of_a_round_are_drawn_at_random_within_0_to_10_s() {
    let running = Running::start(FakeBoxes::new(8), None);
    let started = running.started;
    run_for(Duration::from_secs(150)).await;
    let log = running.stop().await.log();
    assert_round(&log, started, 8);
    let gaps: HashSet<_> = log[..8].windows(2).map(|w| w[1].start - w[0].end).collect();
    assert!(gaps.len() > 1, "not one fixed gap: {gaps:?}");
}

#[tokio::test(start_paused = true)]
async fn at_the_end_of_its_window_the_first_fetch_waits_exactly() {
    // Draws at their maximum: the first fetch at exactly `start_max`, the next one `gap_max` after its end.
    let running = Running::start(FakeBoxes::new(2), Some(highest));
    let started = running.started;
    run_for(C.start_max - Duration::from_secs(1)).await;
    assert!(running.boxes.log().is_empty(), "nothing before its moment");
    run_for(Duration::from_secs(30)).await;
    let log = running.stop().await.log();
    assert_eq!(log[0].start - started, C.start_max);
    assert_eq!(log[1].start - log[0].end, C.gap_max);
}

#[tokio::test(start_paused = true)]
async fn a_refresh_fetches_every_address_soon_one_by_one() {
    let mut orders = HashSet::new();
    for _ in 0..5 {
        let running = Running::start(FakeBoxes::new(4), None);
        // After the opening round each address is on its own clock; then a refresh.
        run_for(Duration::from_secs(120)).await;
        let before = running.boxes.log().len();
        let asked = Instant::now();
        running.refresh();
        run_for(Duration::from_secs(90)).await;
        let log = running.stop().await.log();
        assert_one_at_a_time(&log);
        // From the refresh on. A fetch in progress then ends first: the loop sees the refresh when it ends.
        let in_progress = log[before..].iter().find(|f| f.start < asked).map(|f| f.end);
        let seen = in_progress.unwrap_or(asked).max(asked);
        let after: Vec<Fetch> = log[before..].iter().filter(|f| f.start >= asked).copied().collect();
        let after = &after[..];
        // Each address soon: in the round (first within 10 s, 0-10 s gaps), or at its own moment if that came first.
        assert_round(after, seen, 4);
        let mut order = Vec::new();
        for f in after {
            if !order.contains(&f.key) {
                order.push(f.key);
            }
        }
        orders.insert(order);
    }
    assert!(orders.len() > 1, "not always the same order");
}

#[tokio::test(start_paused = true)]
async fn a_new_address_is_fetched_within_10_s_and_a_gone_one_is_not_fetched_again() {
    let running = Running::start(FakeBoxes::new(1), Some(highest));
    run_for(C.start_max + FETCH + Duration::from_secs(1)).await;
    assert_eq!(running.boxes.log().len(), 1);
    *running.boxes.addresses.lock().unwrap() = vec![key(2)];
    let changed = Instant::now();
    running.wake.notify_one();
    run_for(C.start_max + FETCH + Duration::from_secs(1)).await;
    let boxes = running.stop().await;
    assert_eq!(boxes.of(key(1)).len(), 1, "gone: not fetched again");
    assert_eq!(boxes.of(key(2))[0].start, changed + C.start_max, "new: within 0-10 s");
}

#[tokio::test(start_paused = true)]
async fn stopping_ends_the_loop_and_nothing_more_is_fetched() {
    let running = Running::start(FakeBoxes::new(2), Some(lowest));
    // Lowest draws: fetches at 0-3, 3-6, 13-16, 16-19 ... 52-55, 55-58 s; at 60 s it waits for 65 s.
    run_for(Duration::from_secs(60)).await;
    let boxes = Arc::clone(&running.boxes);
    let before = boxes.log().len();
    assert!(before > 0);
    let stopped = Instant::now();
    running.stop().await;
    assert_eq!(Instant::now(), stopped, "the loop ends at once, without waiting for its next moment");
    run_for(Duration::from_secs(10 * 60)).await;
    assert_eq!(boxes.log().len(), before, "nothing after the stop");
}

#[tokio::test(start_paused = true)]
async fn a_loop_that_is_no_longer_live_does_not_start_its_fetch() {
    let boxes = FakeBoxes::new(1);
    let (wake, refresh) = (Notify::new(), AtomicBool::new(false));
    let (_stop, stopped) = watch::channel(false);
    let live = AtomicBool::new(true);
    let schedule = Schedule::new(C, Instant::now()).with_draw(highest);
    let signals = Signals { wake: &wake, refresh: &refresh, stop: stopped };
    let looping = poll_with(boxes.as_ref(), schedule, signals, || live.load(Ordering::SeqCst));
    let ending = async {
        // The session comes back with a loop of its own while this one waits (`Session::revive`).
        tokio::time::sleep(C.start_max - Duration::from_secs(1)).await;
        live.store(false, Ordering::SeqCst);
    };
    tokio::join!(looping, ending);
    assert!(boxes.log().is_empty());
}
