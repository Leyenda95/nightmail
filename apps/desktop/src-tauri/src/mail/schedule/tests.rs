//! The schedule on tokio's paused clock: waits are exact and take no real time.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use super::*;

/// The polling tests keep an opening window of a minute (the app's is longer: [`OPENING_WINDOW`]).
const C: ScheduleConfig = ScheduleConfig { opening_max: Duration::from_secs(60), ..ScheduleConfig::DEFAULT };
/// How long a fake fetch takes.
const FETCH: Duration = Duration::from_secs(3);

/// A schedule for a server without a bulletin of news (as the loop finds out with its first download).
fn polled(now: Instant) -> Schedule {
    let mut schedule = Schedule::new(C, now);
    schedule.asking(true);
    schedule.told(News::Unsupported, now);
    schedule
}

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

/// Addresses that can change, and a log of the fetches (each takes `FETCH`, or its address's own time in `slow`).
struct FakeBoxes {
    addresses: Mutex<Vec<[u8; 32]>>,
    log: Mutex<Vec<Fetch>>,
    slow: Mutex<HashMap<[u8; 32], Duration>>,
    /// Slow addresses whose fetches make progress every `STEP` for this long from their start (a long download that
    /// keeps moving, or one that stops midway).
    moving: Mutex<HashMap<[u8; 32], Duration>>,
    /// When each fetch in progress last made progress.
    progress: Mutex<HashMap<[u8; 32], Instant>>,
    /// How many more fetches of each address find it busy (and do not run).
    busy: Mutex<HashMap<[u8; 32], u32>>,
    /// What a download of the bulletin answers (given whether it is the full one); without it, the server has none.
    news: Mutex<Option<Bulletins>>,
    /// The downloads of the bulletin: when, and whether the full one.
    asks: Mutex<Vec<(Instant, bool)>>,
}

type Bulletins = Box<dyn FnMut(bool) -> News + Send>;

/// How often a moving fetch makes progress.
const STEP: Duration = Duration::from_secs(5);

impl FakeBoxes {
    fn new(n: u8) -> Arc<Self> {
        Arc::new(Self {
            addresses: Mutex::new((1..=n).map(key).collect()),
            log: Mutex::default(),
            slow: Mutex::default(),
            moving: Mutex::default(),
            progress: Mutex::default(),
            busy: Mutex::default(),
            news: Mutex::default(),
            asks: Mutex::default(),
        })
    }

    /// Every fetch of `k` takes `takes` (a stuck mailbox).
    fn slow(self: Arc<Self>, k: [u8; 32], takes: Duration) -> Arc<Self> {
        self.slow.lock().unwrap().insert(k, takes);
        self
    }

    /// Every fetch of `k` takes `takes`, making progress all along.
    fn long(self: Arc<Self>, k: [u8; 32], takes: Duration) -> Arc<Self> {
        self.stalls(k, takes, takes)
    }

    /// Every fetch of `k` takes `takes`, making progress for its first `moving` only.
    fn stalls(self: Arc<Self>, k: [u8; 32], takes: Duration, moving: Duration) -> Arc<Self> {
        self.moving.lock().unwrap().insert(k, moving);
        self.slow(k, takes)
    }

    /// The next `times` fetches of `k` find it busy.
    fn busy(self: Arc<Self>, k: [u8; 32], times: u32) -> Arc<Self> {
        self.busy.lock().unwrap().insert(k, times);
        self
    }

    /// The server has a bulletin, and each download answers what `news` says.
    fn bulletin(self: Arc<Self>, news: impl FnMut(bool) -> News + Send + 'static) -> Arc<Self> {
        *self.news.lock().unwrap() = Some(Box::new(news));
        self
    }

    fn asks(&self) -> Vec<(Instant, bool)> {
        self.asks.lock().unwrap().clone()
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

    fn fetch(&self, addr_key: [u8; 32]) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            if let Some(left) = self.busy.lock().unwrap().get_mut(&addr_key).filter(|left| **left > 0) {
                *left -= 1;
                return false;
            }
            let start = Instant::now();
            let takes = self.slow.lock().unwrap().get(&addr_key).copied().unwrap_or(FETCH);
            let moving = self.moving.lock().unwrap().get(&addr_key).copied().unwrap_or_default().min(takes);
            while Instant::now() < start + moving {
                tokio::time::sleep(STEP.min(start + moving - Instant::now())).await;
                self.progress.lock().unwrap().insert(addr_key, Instant::now());
            }
            tokio::time::sleep_until(start + takes).await;
            self.log.lock().unwrap().push(Fetch { key: addr_key, start, end: Instant::now() });
            true
        })
    }

    fn progress(&self, addr_key: [u8; 32]) -> Option<Instant> {
        self.progress.lock().unwrap().get(&addr_key).copied()
    }

    fn news(&self, full: bool) -> BoxFuture<'_, News> {
        Box::pin(async move {
            let mut news = self.news.lock().unwrap();
            let Some(news) = news.as_mut() else { return News::Unsupported };
            self.asks.lock().unwrap().push((Instant::now(), full));
            news(full)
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
        Self::start_with(boxes, draw, false)
    }

    fn start_with(boxes: Arc<FakeBoxes>, draw: Option<Draw>, met: bool) -> Self {
        let (wake, refresh) = (Arc::new(Notify::new()), Arc::new(AtomicBool::new(false)));
        let (stop, stopped) = watch::channel(false);
        let started = Instant::now();
        let mut schedule = Schedule::new(C, started);
        if let Some(draw) = draw {
            schedule = schedule.with_draw(draw);
        }
        if met {
            schedule = schedule.already_met();
        }
        let (b, w, r) = (Arc::clone(&boxes), Arc::clone(&wake), Arc::clone(&refresh));
        let task = tokio::spawn(async move {
            let signals = Signals { wake: &w, refresh: &r, stop: stopped };
            poll_with(b.as_ref(), schedule, signals, || true).await;
        });
        Self { boxes, wake, refresh, stop, task, started }
    }

    /// A loop whose addresses join a round (as ones created or restored later do), not the opening's moments.
    fn start_round(boxes: Arc<FakeBoxes>, draw: Option<Draw>) -> Self {
        Self::start_with(boxes, draw, true)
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

/// The opening of `keys` addresses from `from` in `log`: each one's first fetch at its own moment within
/// `[opening_min, opening_max]` of `from` or, if another fetch was running then, the usual gap after that one's end
/// (one at a time). Returns the order in which they had their first fetch.
fn assert_opening(log: &[Fetch], from: Instant, keys: usize) -> Vec<[u8; 32]> {
    let mut order: Vec<[u8; 32]> = Vec::new();
    for fetch in log {
        if order.contains(&fetch.key) {
            continue;
        }
        order.push(fetch.key);
        assert!(fetch.start >= from + C.opening_min, "not before 1 s: {fetch:?}");
        let waited = log.iter().any(|o| (o.end + C.gap_min..=o.end + C.gap_max).contains(&fetch.start));
        assert!(fetch.start <= from + C.opening_max || waited, "within 1 min, or after one in progress: {fetch:?}");
    }
    assert_eq!(order.len(), keys, "every address fetched: {log:?}");
    order
}

/// The fetches in progress when `fetch` started.
fn running_at<'a>(log: &'a [Fetch], fetch: &Fetch) -> Vec<&'a Fetch> {
    log.iter().filter(|other| other.start < fetch.start && other.end > fetch.start).collect()
}

/// A fetch starts beside others only once the latest of them has run `stuck_after`, and never beside one of its own
/// address.
fn assert_beside_only_stuck(log: &[Fetch]) {
    for fetch in log {
        let running = running_at(log, fetch);
        assert!(running.iter().all(|other| other.key != fetch.key), "the same address twice: {fetch:?}");
        if let Some(latest) = running.iter().map(|other| other.start).max() {
            assert!(fetch.start >= latest + C.stuck_after, "beside one not stuck: {fetch:?} {running:?}");
        }
    }
}

/// The most fetches in progress at once.
fn most_at_once(log: &[Fetch]) -> usize {
    log.iter().map(|fetch| running_at(log, fetch).len() + 1).max().unwrap_or(0)
}

/// A schedule whose loop already met its addresses, so `keys` join a round (as addresses created later do).
fn round_of(keys: &[[u8; 32]], now: Instant, draw: Draw) -> Schedule {
    let mut schedule = polled(now).with_draw(draw).already_met();
    schedule.track(keys, now);
    schedule
}

/// `k` fetched at `at`, as the loop tells the schedule (its start, then its end).
fn done(schedule: &mut Schedule, k: [u8; 32], at: Instant) {
    schedule.started(k, at);
    schedule.fetched(k, at);
}

// ---------- The schedule alone ----------

#[test]
fn each_address_waits_its_own_random_period_of_10_to_30_s() {
    let now = Instant::now();
    let mut schedule = polled(now);
    schedule.track(&[key(1)], now);
    let mut waits = Vec::new();
    for _ in 0..300 {
        done(&mut schedule, key(1), now);
        waits.push(schedule.due[&key(1)].unwrap() - now);
    }
    assert!(waits.iter().all(|w| (C.period_min..=C.period_max).contains(w)), "outside 10-30 s");
    let (lo, hi) = (waits.iter().min().unwrap(), waits.iter().max().unwrap());
    assert!(*hi - *lo > Duration::from_secs(10), "drawn again every time, across the range: {lo:?}..{hi:?}");
}

#[test]
fn addresses_do_not_share_a_moment() {
    let now = Instant::now();
    let mut schedule = polled(now);
    let keys: Vec<_> = (1..=8).map(key).collect();
    schedule.track(&keys, now);
    for k in &keys {
        done(&mut schedule, *k, now);
    }
    let next: HashSet<_> = schedule.due.values().copied().collect();
    assert!(next.len() > 1, "each its own period");
}

#[test]
fn at_an_opening_each_address_draws_its_own_moment_within_1_s_to_1_min() {
    let keys = [key(1), key(2)];
    let mut moments = Vec::new();
    for _ in 0..400 {
        let now = Instant::now();
        let mut schedule = polled(now);
        schedule.track(&keys, now);
        assert!(schedule.round.is_empty(), "no round at an opening");
        let at = |k: [u8; 32]| schedule.due[&k].unwrap() - now;
        moments.push((at(key(1)), at(key(2))));
    }
    let all: Vec<Duration> = moments.iter().flat_map(|(a, b)| [*a, *b]).collect();
    assert!(all.iter().all(|m| (C.opening_min..=C.opening_max).contains(m)), "outside 1 s to 1 min");
    let (lo, hi) = (all.iter().min().unwrap(), all.iter().max().unwrap());
    assert!(*lo < Duration::from_secs(5) && *hi > Duration::from_secs(55), "across the window: {lo:?}..{hi:?}");
    // Independent: neither goes first more often, and they fall close together as well as far apart.
    let first = moments.iter().filter(|(a, b)| a < b).count();
    assert!((100..300).contains(&first), "address 1 first {first} times in 400");
    let apart: Vec<Duration> = moments.iter().map(|(a, b)| if a > b { *a - *b } else { *b - *a }).collect();
    assert!(apart.iter().any(|d| *d < Duration::from_secs(5)), "never close together");
    assert!(apart.iter().any(|d| *d > Duration::from_secs(40)), "never far apart");
}

#[test]
fn rounds_go_in_a_fresh_random_order() {
    let keys: Vec<_> = (1..=8).map(key).collect();
    let orders: HashSet<Vec<[u8; 32]>> = (0..10)
        .map(|_| {
            round_of(&keys, Instant::now(), random_between).round.iter().copied().collect()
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
    let mut schedule = polled(now).with_draw(highest);
    schedule.track(&[key(1), key(2)], now);
    assert_eq!(schedule.next().unwrap().1, now + C.opening_max, "the opening: within 1 s to 1 min");
    let later = now + Duration::from_secs(60);
    done(&mut schedule, key(1), later);
    done(&mut schedule, key(2), later);
    let kept = schedule.due[&key(1)];
    schedule.free_at = later;
    schedule.track(&[key(1), key(3)], later);
    assert_eq!(schedule.due[&key(1)], kept, "a known address keeps its moment");
    assert!(!schedule.due.contains_key(&key(2)));
    assert_eq!(schedule.next(), Some((key(3), later + C.start_max)), "the new one within 0-10 s");
    done(&mut schedule, key(2), later);
    assert!(!schedule.due.contains_key(&key(2)), "a fetch that ends after its address is gone does not bring it back");
}

#[test]
fn addresses_due_together_are_not_fetched_together() {
    let now = Instant::now();
    let mut schedule = polled(now).with_draw(highest);
    schedule.track(&[key(1), key(2)], now);
    done(&mut schedule, key(1), now);
    done(&mut schedule, key(2), now);
    let (first, at) = schedule.next().unwrap();
    assert_eq!(at, now + C.period_max, "both due at the same moment: one goes");
    let end = at + FETCH;
    done(&mut schedule, first, end);
    let (second, at) = schedule.next().unwrap();
    assert_ne!(second, first);
    assert_eq!(at, end + C.gap_max, "the other one waits for the gap");
}

#[test]
fn a_refresh_never_delays_an_address_due_sooner_than_its_turn() {
    let now = Instant::now();
    let mut schedule = polled(now).with_draw(highest);
    schedule.track(&[key(1), key(2)], now);
    done(&mut schedule, key(1), now);
    done(&mut schedule, key(2), now);
    schedule.due.insert(key(2), Some(now + Duration::from_secs(1)));
    schedule.free_at = now;
    schedule.refresh(now);
    assert_eq!(schedule.next(), Some((key(2), now + Duration::from_secs(1))), "its own moment, not its turn");
    done(&mut schedule, key(2), now + Duration::from_secs(4));
    assert_eq!(schedule.round.iter().copied().collect::<Vec<_>>(), [key(1)], "it left the round");
}

#[test]
fn an_empty_first_read_does_not_use_up_the_opening() {
    let now = Instant::now();
    let mut schedule = polled(now).with_draw(highest);
    schedule.track(&[], now);
    let later = now + Duration::from_secs(2);
    schedule.track(&[key(1), key(2)], later);
    assert!(schedule.round.is_empty(), "no round: the opening's moments");
    assert_eq!(schedule.opening.len(), 2);
    assert_eq!(schedule.next().unwrap().1, later + C.opening_max, "within 1 s to 1 min of finding them");
}

#[test]
fn a_second_look_at_the_same_addresses_does_not_draw_again() {
    let now = Instant::now();
    let mut schedule = polled(now);
    let keys: Vec<_> = (1..=4).map(key).collect();
    schedule.track(&keys, now);
    let drawn = schedule.due.clone();
    schedule.track(&keys, now + Duration::from_secs(5));
    assert_eq!(schedule.due, drawn, "the same moments");
    assert!(schedule.round.is_empty(), "and no round");
    assert_eq!(schedule.opening.len(), 4);
}

#[test]
fn an_opening_address_found_busy_is_tried_again_keeps_its_rule_and_never_joins_a_round() {
    let now = Instant::now();
    let mut schedule = polled(now).with_draw(highest);
    schedule.track(&[key(1)], now);
    let at = now + C.opening_max;
    assert_eq!(schedule.next(), Some((key(1), at)));
    schedule.started(key(1), at);
    schedule.busy(key(1), at);
    assert!(schedule.round.is_empty(), "not put in a round");
    assert!(schedule.opening.contains(&key(1)), "still the opening's first fetch");
    assert_eq!(schedule.next(), Some((key(1), at + C.gap_max)), "tried again at the next gap");
    schedule.started(key(1), at + C.gap_max);
    schedule.fetched(key(1), at + C.gap_max + FETCH);
    assert!(schedule.round.is_empty() && schedule.opening.is_empty());
    assert_eq!(schedule.next(), Some((key(1), at + C.gap_max + FETCH + C.period_max)), "then its own period");
}

#[test]
fn a_refresh_during_the_opening_minute_fetches_nothing_twice() {
    let now = Instant::now();
    let mut schedule = polled(now).with_draw(highest);
    schedule.track(&[key(1), key(2)], now);
    schedule.refresh(now);
    // The round goes first (within 10 s); the opening's moments (at 1 min) are used up by it.
    let mut ends: Vec<([u8; 32], Instant)> = Vec::new();
    for _ in 0..2 {
        let (k, at) = schedule.next().unwrap();
        assert!(at < now + C.opening_max, "the round, not the opening's moment: {at:?}");
        assert!(!ends.iter().any(|(done, _)| *done == k), "fetched twice");
        schedule.started(k, at);
        schedule.fetched(k, at + FETCH);
        ends.push((k, at + FETCH));
    }
    assert!(schedule.round.is_empty() && schedule.opening.is_empty());
    // Next: each one's own period after its fetch, not a second fetch at the opening's moment.
    assert_eq!(schedule.next(), Some((ends[0].0, ends[0].1 + C.period_max)));
    for (k, end) in &ends {
        assert_eq!(schedule.due[k], Some(*end + C.period_max), "no fetch left at the opening's moment");
    }
}

#[test]
fn a_mailbox_added_during_the_opening_joins_a_round_and_leaves_the_moments_alone() {
    let now = Instant::now();
    let mut schedule = polled(now).with_draw(highest);
    schedule.track(&[key(1), key(2)], now);
    let drawn = schedule.due.clone();
    let added = now + Duration::from_secs(5);
    schedule.track(&[key(1), key(2), key(3)], added);
    assert_eq!(schedule.round.iter().copied().collect::<Vec<_>>(), [key(3)], "only the new one in a round");
    assert_eq!((schedule.due[&key(1)], schedule.due[&key(2)]), (drawn[&key(1)], drawn[&key(2)]), "moments kept");
    assert_eq!(schedule.opening.len(), 2);
    assert_eq!(schedule.next(), Some((key(3), added + C.start_max)), "within 10 s");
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
async fn opening_fetches_each_address_at_its_own_moment_within_1_s_to_1_min_one_by_one() {
    let mut orders = HashSet::new();
    for _ in 0..8 {
        let running = Running::start(FakeBoxes::new(5), None);
        let started = running.started;
        run_for(Duration::from_secs(90)).await;
        let log = running.stop().await.log();
        assert_one_at_a_time(&log);
        orders.insert(assert_opening(&log, started, 5));
    }
    assert!(orders.len() > 1, "a fresh order each time");
}

#[tokio::test(start_paused = true)]
async fn a_round_fetches_every_address_one_by_one_in_a_random_order() {
    let mut orders = HashSet::new();
    for _ in 0..8 {
        let running = Running::start_round(FakeBoxes::new(5), None);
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
    let running = Running::start_round(FakeBoxes::new(8), None);
    let started = running.started;
    run_for(Duration::from_secs(150)).await;
    let log = running.stop().await.log();
    assert_round(&log, started, 8);
    let gaps: HashSet<_> = log[..8].windows(2).map(|w| w[1].start - w[0].end).collect();
    assert!(gaps.len() > 1, "not one fixed gap: {gaps:?}");
}

#[tokio::test(start_paused = true)]
async fn at_the_end_of_the_opening_window_the_first_fetches_wait_exactly() {
    // Draws at their maximum: both at exactly `opening_max`; one goes, the other the usual gap after its end.
    let running = Running::start(FakeBoxes::new(2), Some(highest));
    let started = running.started;
    run_for(C.opening_max - Duration::from_secs(1)).await;
    assert!(running.boxes.log().is_empty(), "nothing before its moment");
    run_for(Duration::from_secs(30)).await;
    let log = running.stop().await.log();
    assert_eq!(log[0].start - started, C.opening_max);
    assert!(log[1].start >= log[0].end + C.gap_min, "not back to back: {log:?}");
    assert!(log[1].start <= log[0].end + C.gap_max, "within the gap: {log:?}");
    assert_ne!(log[1].key, log[0].key);
}

#[tokio::test(start_paused = true)]
async fn at_the_end_of_its_window_a_rounds_first_fetch_waits_exactly() {
    // Draws at their maximum: the first fetch at exactly `start_max`, the next one `gap_max` after its end.
    let running = Running::start_round(FakeBoxes::new(2), Some(highest));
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
    run_for(C.opening_max + FETCH + Duration::from_secs(1)).await;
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
    // Lowest draws: fetches at 1-4, 4-7, 14-17, 17-20 ... 53-56, 56-59 s; at 60 s it waits for 66 s.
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
        tokio::time::sleep(C.opening_max - Duration::from_secs(1)).await;
        live.store(false, Ordering::SeqCst);
    };
    tokio::join!(looping, ending);
    assert!(boxes.log().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_opening_address_found_busy_is_fetched_once_soon_after() {
    // Draws at their maximum: at 60 s it is busy, at 70 s busy again, at 80 s fetched; its period then is 30 s.
    let boxes = FakeBoxes::new(1).busy(key(1), 2);
    let running = Running::start(boxes, Some(highest));
    let started = running.started;
    run_for(C.opening_max + 2 * C.gap_max + FETCH + Duration::from_secs(20)).await;
    let boxes = running.stop().await;
    let log = boxes.of(key(1));
    assert_eq!(log.len(), 1, "once: {log:?}");
    assert_eq!(log[0].start - started, C.opening_max + 2 * C.gap_max);
}

// ---------- A stuck fetch ----------

#[test]
fn an_address_in_flight_is_never_next_even_after_a_refresh() {
    let now = Instant::now();
    let mut schedule = polled(now).with_draw(lowest);
    schedule.track(&[key(1)], now);
    schedule.started(key(1), now);
    schedule.refresh(now);
    assert_eq!(schedule.next(), None, "its fetch is still running");
    schedule.fetched(key(1), now + Duration::from_secs(400));
    assert_eq!(schedule.next().unwrap().0, key(1), "the refresh fetches it again once it ended");
}

#[test]
fn the_next_fetch_waits_for_the_one_in_flight_until_it_is_stuck() {
    let now = Instant::now();
    let mut schedule = polled(now).with_draw(lowest);
    schedule.track(&[key(1), key(2)], now);
    let (first, _) = schedule.next().unwrap();
    schedule.started(first, now);
    let (second, at) = schedule.next().unwrap();
    assert_ne!(second, first);
    assert_eq!(at, now + C.stuck_after, "due at once, but it waits until the first has run 30 s");
}

#[tokio::test(start_paused = true)]
async fn a_stuck_mailbox_no_longer_holds_the_others_after_30_s() {
    let boxes = FakeBoxes::new(3).slow(key(1), Duration::from_secs(400));
    let running = Running::start(boxes, None);
    run_for(Duration::from_secs(20 * 60)).await;
    let boxes = running.stop().await;
    let log = boxes.log();
    assert_beside_only_stuck(&log);
    let others: Vec<Fetch> = log.iter().filter(|f| f.key != key(1)).copied().collect();
    assert_one_at_a_time(&others);
    let stuck = boxes.of(key(1));
    assert!(stuck.len() >= 2, "{stuck:?}");
    for fetch in &stuck {
        let beside = others.iter().filter(|o| o.start < fetch.end && o.end > fetch.start).count();
        assert!(beside > 10, "the others go on meanwhile: {beside}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_opening_goes_on_30_s_after_a_stuck_fetch_started() {
    // Draws at their maximum: both due at 60 s; the first one hangs, so the other goes at 90 s.
    let boxes = FakeBoxes::new(2).slow(key(1), Duration::from_secs(400)).slow(key(2), Duration::from_secs(400));
    let running = Running::start(boxes, Some(highest));
    let started = running.started;
    run_for(Duration::from_secs(100)).await;
    let log = running.stop().await.log();
    let mut starts: Vec<Duration> = log.iter().map(|f| f.start - started).collect();
    starts.sort();
    assert_eq!(starts, [C.opening_max, C.opening_max + C.stuck_after]);
}

#[tokio::test(start_paused = true)]
async fn the_round_goes_on_30_s_after_a_stuck_fetch_started() {
    // Draws at their maximum: the first fetch at 10 s; it hangs, so the next one of the round goes at 40 s.
    let boxes = FakeBoxes::new(2).slow(key(1), Duration::from_secs(400)).slow(key(2), Duration::from_secs(400));
    let running = Running::start_round(boxes, Some(highest));
    let started = running.started;
    run_for(Duration::from_secs(60)).await;
    let log = running.stop().await.log();
    let mut starts: Vec<Duration> = log.iter().map(|f| f.start - started).collect();
    starts.sort();
    assert_eq!(starts, [C.start_max, C.start_max + C.stuck_after]);
}

#[tokio::test(start_paused = true)]
async fn never_more_than_3_fetches_at_once() {
    let mut boxes = FakeBoxes::new(6);
    for n in 1..=6 {
        boxes = boxes.slow(key(n), Duration::from_secs(300));
    }
    let running = Running::start(boxes, None);
    run_for(Duration::from_secs(30 * 60)).await;
    let log = running.stop().await.log();
    assert!(log.len() > 12, "{} fetches", log.len());
    assert_beside_only_stuck(&log);
    assert_eq!(most_at_once(&log), C.max_in_flight);
}

#[tokio::test(start_paused = true)]
async fn a_stuck_address_is_never_fetched_twice_at_once() {
    let boxes = FakeBoxes::new(2).slow(key(1), Duration::from_secs(200));
    let running = Running::start(boxes, None);
    // Refreshes while it hangs put it back in the round: it still waits for its own fetch to end.
    for _ in 0..12 {
        run_for(Duration::from_secs(45)).await;
        running.refresh();
    }
    run_for(Duration::from_secs(5 * 60)).await;
    let boxes = running.stop().await;
    assert_beside_only_stuck(&boxes.log());
    for n in 1..=2 {
        let mut own = boxes.of(key(n));
        own.sort_by_key(|f| f.start);
        assert!(own.len() >= 3, "address {n}: {own:?}");
        assert!(own.windows(2).all(|w| w[1].start >= w[0].end), "address {n} twice at once: {own:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn fetches_under_30_s_keep_the_opening_one_by_one() {
    // Just under the threshold: nothing ever starts beside another one.
    let mut orders = HashSet::new();
    for _ in 0..5 {
        let mut boxes = FakeBoxes::new(5);
        for n in 1..=5 {
            boxes = boxes.slow(key(n), C.stuck_after - Duration::from_secs(1));
        }
        let running = Running::start(boxes, None);
        let started = running.started;
        run_for(Duration::from_secs(10 * 60)).await;
        let log = running.stop().await.log();
        assert_one_at_a_time(&log);
        orders.insert(assert_opening(&log, started, 5));
    }
    assert!(orders.len() > 1, "a fresh order each time");
}

#[test]
fn a_fetch_that_makes_progress_is_not_stuck() {
    let now = Instant::now();
    let mut schedule = polled(now).with_draw(lowest);
    schedule.track(&[key(1), key(2)], now);
    let (first, _) = schedule.next().unwrap();
    schedule.started(first, now);
    schedule.progressed(first, now + Duration::from_secs(20));
    assert_eq!(schedule.next().unwrap().1, now + Duration::from_secs(20) + C.stuck_after, "30 s after its progress");
}

#[test]
fn an_address_found_busy_keeps_its_turn() {
    let now = Instant::now();
    let mut schedule = round_of(&[key(1), key(2)], now, lowest);
    let (first, _) = schedule.next().unwrap();
    schedule.started(first, now);
    schedule.busy(first, now);
    assert_eq!(schedule.round.front(), Some(&first), "back in its place in the round");
    let (second, at) = schedule.next().unwrap();
    assert_eq!((second == first, at), (false, now), "the other one does not wait for it");
    schedule.started(second, now);
    schedule.fetched(second, now);
    assert_eq!(schedule.next(), Some((first, now + BUSY_RETRY)), "then it, at its retry");
}

#[test]
fn a_busy_address_keeps_its_place_in_the_random_order_of_the_round() {
    let now = Instant::now();
    let keys: Vec<_> = (1..=5).map(key).collect();
    let mut schedule = round_of(&keys, now, lowest);
    let order: Vec<_> = schedule.round.iter().copied().collect();
    schedule.started(order[0], now);
    schedule.fetched(order[0], now);
    schedule.started(order[1], now);
    schedule.busy(order[1], now);
    assert_eq!(schedule.round.iter().copied().collect::<Vec<_>>(), order[1..], "same order, not moved to the front");
    assert_eq!(schedule.next(), Some((order[2], now)), "the next one goes on");
}

#[tokio::test(start_paused = true)]
async fn an_address_that_stays_busy_does_not_hold_up_the_round() {
    // Mailbox 1 stays busy (its read marks going up slowly, say): the others' opening round goes on as usual.
    for _ in 0..5 {
        let boxes = FakeBoxes::new(4).busy(key(1), 1000);
        let running = Running::start_round(boxes, None);
        let started = running.started;
        run_for(Duration::from_secs(90)).await;
        let boxes = running.stop().await;
        assert!(boxes.of(key(1)).is_empty());
        assert_round(&boxes.log(), started, 3);
        assert!(boxes.busy.lock().unwrap()[&key(1)] < 1000 - 1, "tried again meanwhile");
    }
}

#[tokio::test(start_paused = true)]
async fn a_fetch_that_stops_moving_is_stuck_30_s_after_its_last_progress() {
    // Mailbox 1 moves for its first 60 s, then hangs until 400 s.
    let moving = Duration::from_secs(60);
    let boxes = FakeBoxes::new(3).stalls(key(1), Duration::from_secs(400), moving);
    let running = Running::start(boxes, None);
    run_for(Duration::from_secs(10 * 60)).await;
    let boxes = running.stop().await;
    let log = boxes.log();
    let others: Vec<Fetch> = log.iter().filter(|f| f.key != key(1)).copied().collect();
    for stuck in boxes.of(key(1)) {
        let beside: Vec<&Fetch> = others.iter().filter(|o| o.start < stuck.end && o.end > stuck.start).collect();
        assert!(!beside.is_empty(), "the others go on once it hangs");
        let first = beside.iter().map(|o| o.start).min().unwrap();
        assert!(first >= stuck.start + moving + C.stuck_after, "not while it moved: {:?}", first - stuck.start);
        assert!(first <= stuck.start + moving + C.stuck_after + C.period_max, "{:?}", first - stuck.start);
    }
}

#[tokio::test(start_paused = true)]
async fn a_long_download_that_keeps_moving_still_goes_alone() {
    // A big backlog: 400 s of steady progress. Nothing starts beside it.
    let boxes = FakeBoxes::new(3).long(key(1), Duration::from_secs(400));
    let running = Running::start(boxes, None);
    run_for(Duration::from_secs(20 * 60)).await;
    let boxes = running.stop().await;
    assert!(boxes.of(key(1)).len() >= 2);
    assert_one_at_a_time(&boxes.log());
}

#[tokio::test(start_paused = true)]
async fn an_address_found_busy_is_fetched_soon_after() {
    let boxes = FakeBoxes::new(2).busy(key(1), 3);
    let running = Running::start_round(boxes, None);
    run_for(Duration::from_secs(90)).await;
    let boxes = running.stop().await;
    assert_eq!(boxes.busy.lock().unwrap()[&key(1)], 0, "tried again each time");
    let first = boxes.of(key(1))[0].start - boxes.log()[0].start;
    assert!(first < Duration::from_secs(60), "not left for its own period: {first:?}");
}

#[tokio::test(start_paused = true)]
async fn a_stop_waits_for_the_fetches_in_progress_stuck_or_not() {
    // At 100 s mailbox 1 hangs (started within the opening's minute) and the others go on beside it.
    let boxes = FakeBoxes::new(3).slow(key(1), Duration::from_secs(400));
    let running = Running::start(boxes, None);
    run_for(Duration::from_secs(100)).await;
    assert!(!running.boxes.log().is_empty(), "the others went on");
    let boxes = running.stop().await;
    let log = boxes.log();
    assert_eq!(boxes.of(key(1)).len(), 1, "the stuck fetch was waited for, not dropped");
    assert_eq!(Some(Instant::now()), log.iter().map(|f| f.end).max(), "the loop ended with its last fetch");
    assert_beside_only_stuck(&log);
}

// ---------- With the server's bulletin of news ----------

fn read(notices: &[([u8; 32], Notice)]) -> News {
    News::Read(notices.iter().copied().collect())
}

const NEWS: Notice = Notice::News { ready_in: Duration::ZERO };

/// The mean itself: a bulletin every 20 s, the full one every half hour.
fn mean(mean: Duration, min: Duration, max: Duration) -> Duration {
    mean.clamp(min, max)
}

fn start_spread(boxes: Arc<FakeBoxes>, draw: Draw) -> Running {
    let (wake, refresh) = (Arc::new(Notify::new()), Arc::new(AtomicBool::new(false)));
    let (stop, stopped) = watch::channel(false);
    let started = Instant::now();
    let schedule = Schedule::new(ScheduleConfig::DEFAULT, started).with_draw(draw).with_spread(mean);
    let (b, w, r) = (Arc::clone(&boxes), Arc::clone(&wake), Arc::clone(&refresh));
    let task = tokio::spawn(async move {
        let signals = Signals { wake: &w, refresh: &r, stop: stopped };
        poll_with(b.as_ref(), schedule, signals, || true).await;
    });
    Running { boxes, wake, refresh, stop, task, started }
}

#[test]
fn nothing_is_fetched_until_the_first_bulletin_has_answered() {
    let now = Instant::now();
    let mut schedule = Schedule::new(C, now).with_draw(lowest);
    schedule.track(&[key(1), key(2)], now);
    assert_eq!(schedule.bulletin_due(), Some((now, true)), "the full one, first thing");
    assert_eq!(schedule.next(), None);
    schedule.asking(true);
    assert_eq!(schedule.bulletin_due(), None, "one download at a time");
    assert_eq!(schedule.next(), None);
    // A server without it: the opening's moments stand.
    schedule.told(News::Unsupported, now);
    assert_eq!(schedule.next().map(|(_, at)| at), Some(now + C.opening_min));
}

#[test]
fn the_waits_with_no_memory_stay_within_their_bounds_and_around_their_mean() {
    let (mean, min, max) = (Duration::from_secs(60), Duration::from_secs(5), Duration::from_secs(180));
    let waits: Vec<Duration> = (0..4000).map(|_| random_spread(mean, min, max)).collect();
    assert!(waits.iter().all(|w| (min..=max).contains(w)));
    let average = waits.iter().sum::<Duration>() / 4000;
    assert!((Duration::from_secs(50)..Duration::from_secs(66)).contains(&average), "{average:?}");
    assert!(waits.iter().filter(|w| **w < Duration::from_secs(20)).count() > 600, "many short ones");
    assert_eq!(random_spread(mean, max, min), max, "bounds the wrong way round");
}

#[tokio::test(start_paused = true)]
async fn addresses_that_follow_the_bulletin_are_not_fetched_while_it_has_nothing_for_them() {
    let quiet = read(&[(key(1), Notice::Quiet), (key(2), Notice::Quiet), (key(3), Notice::Quiet)]);
    let boxes = FakeBoxes::new(3).bulletin(move |_| quiet.clone());
    let running = start_spread(boxes, highest);
    let started = running.started;
    run_for(Duration::from_secs(2 * 3600 + 1)).await;
    let boxes = running.stop().await;
    assert!(boxes.log().is_empty(), "no address is asked: {:?}", boxes.log());
    let asks = boxes.asks();
    assert_eq!(asks[0], (started, true), "the full bulletin at once");
    // One every 20 s, and the full one again every half hour.
    assert_eq!(asks.len(), 361);
    assert!(asks.windows(2).all(|w| w[1].0 - w[0].0 == Duration::from_secs(20)));
    let full: Vec<Duration> = asks.iter().filter(|(_, full)| *full).map(|(at, _)| *at - started).collect();
    assert_eq!(full, [0, 30, 60, 90, 120].map(|m| Duration::from_secs(m * 60)));
}

#[tokio::test(start_paused = true)]
async fn the_bulletins_come_at_random_moments_never_closer_than_5_s_nor_further_than_a_minute() {
    let boxes = FakeBoxes::new(1).bulletin(|_| read(&[(key(1), Notice::Quiet)]));
    let running = Running::start(boxes, None);
    run_for(Duration::from_secs(4 * 3600)).await;
    let asks = running.stop().await.asks();
    let waits: Vec<Duration> = asks.windows(2).map(|w| w[1].0 - w[0].0).collect();
    let d = ScheduleConfig::DEFAULT;
    assert!(waits.iter().all(|w| (d.bulletin_min..=d.bulletin_max).contains(w)), "{waits:?}");
    // Some 19.6 s on average once the wait is held within 5 s and a minute: about 735 in four hours.
    assert!((550..950).contains(&waits.len()), "about three a minute: {}", waits.len());
    let distinct: HashSet<_> = waits.iter().collect();
    assert!(distinct.len() > waits.len() / 2);
    let full = asks.iter().filter(|(_, full)| *full).count();
    assert!((2..40).contains(&full), "the full one now and then: {full}");
}

#[tokio::test(start_paused = true)]
async fn what_waited_at_the_opening_is_collected_once_each_address_at_its_own_moment_within_5_min() {
    let mut first = true;
    let boxes = FakeBoxes::new(4).bulletin(move |_| {
        let was_first = std::mem::take(&mut first);
        let of = |k: u8| (key(k), if was_first && k <= 3 { NEWS } else { Notice::Quiet });
        read(&[of(1), of(2), of(3), of(4)])
    });
    let running = Running::start(boxes, None);
    let started = running.started;
    run_for(Duration::from_secs(3600)).await;
    let boxes = running.stop().await;
    let d = ScheduleConfig::DEFAULT;
    for k in 1..=3 {
        let own = boxes.of(key(k));
        assert_eq!(own.len(), 1, "address {k} collected once");
        assert!((started + d.backlog_min..=started + d.backlog_max).contains(&own[0].start), "{:?}", own[0]);
    }
    assert!(boxes.of(key(4)).is_empty(), "the one without news is not asked");
    let starts: HashSet<_> = boxes.log().iter().map(|f| f.start).collect();
    assert_eq!(starts.len(), 3, "each at its own moment");
}

#[tokio::test(start_paused = true)]
async fn collections_are_independent_they_do_not_wait_for_each_other_nor_for_a_gap() {
    // Every draw at its minimum: the three would go at the very same moment, and they do.
    let mut first = true;
    let boxes = FakeBoxes::new(3).bulletin(move |_| {
        let notice = if std::mem::take(&mut first) { NEWS } else { Notice::Quiet };
        read(&[(key(1), notice), (key(2), notice), (key(3), notice)])
    });
    let running = start_spread(boxes, lowest);
    let started = running.started;
    run_for(Duration::from_secs(600)).await;
    let log = running.stop().await.log();
    assert_eq!(log.len(), 3);
    assert!(log.iter().all(|f| f.start == started + ScheduleConfig::DEFAULT.backlog_min), "{log:?}");
}

#[tokio::test(start_paused = true)]
async fn never_more_than_3_collections_at_once() {
    let mut first = true;
    let boxes = FakeBoxes::new(6).bulletin(move |_| {
        let notice = if std::mem::take(&mut first) { NEWS } else { Notice::Quiet };
        read(&(1..=6).map(|k| (key(k), notice)).collect::<Vec<_>>())
    });
    let running = start_spread(boxes, lowest);
    run_for(Duration::from_secs(600)).await;
    let log = running.stop().await.log();
    assert_eq!(log.len(), 6);
    let first = log.iter().map(|f| f.start).min().unwrap();
    assert_eq!(log.iter().filter(|f| f.start == first).count(), 3, "three at once: {log:?}");
    assert_eq!(log.iter().filter(|f| f.start == first + FETCH).count(), 3, "the rest as those end: {log:?}");
}

#[tokio::test(start_paused = true)]
async fn news_seen_later_are_collected_within_15_s_and_not_before_their_minute_is_over() {
    // The 3rd bulletin (at 40 s) has news for 1 (ready at once) and for 2 (its minute ends in 70 s).
    let mut count = 0;
    let boxes = FakeBoxes::new(2).bulletin(move |_| {
        count += 1;
        let (one, two) = match count {
            3 => (NEWS, Notice::News { ready_in: Duration::from_secs(70) }),
            // Still there at the next one: its fetch has not run. It is not drawn again.
            4 => (Notice::Quiet, Notice::News { ready_in: Duration::ZERO }),
            _ => (Notice::Quiet, Notice::Quiet),
        };
        read(&[(key(1), one), (key(2), two)])
    });
    let running = start_spread(boxes, highest);
    let started = running.started;
    run_for(Duration::from_secs(3600)).await;
    let boxes = running.stop().await;
    let told = started + Duration::from_secs(40);
    let d = ScheduleConfig::DEFAULT;
    assert_eq!(boxes.of(key(1)).iter().map(|f| f.start).collect::<Vec<_>>(), [told + d.collect_max]);
    assert_eq!(boxes.of(key(2)).iter().map(|f| f.start).collect::<Vec<_>>(), [told + Duration::from_secs(70)]);
}

#[tokio::test(start_paused = true)]
async fn news_still_there_after_its_fetch_are_collected_again() {
    // The fetch did not get everything (or more came): the bulletin's reader says news again, and it goes again.
    let boxes = FakeBoxes::new(1).bulletin(|_| read(&[(key(1), NEWS)]));
    let running = start_spread(boxes, lowest);
    run_for(Duration::from_secs(10 * 60)).await;
    let log = running.stop().await.log();
    assert!((28..=30).contains(&log.len()), "once per bulletin: {}", log.len());
}

#[tokio::test(start_paused = true)]
async fn an_address_that_needs_a_turn_gets_it_within_10_s_of_the_bulletin() {
    let mut count = 0;
    let boxes = FakeBoxes::new(2).bulletin(move |_| {
        count += 1;
        read(&[(key(1), if count == 2 { Notice::Turn } else { Notice::Quiet }), (key(2), Notice::Quiet)])
    });
    let running = start_spread(boxes, highest);
    let started = running.started;
    run_for(Duration::from_secs(600)).await;
    let log = running.stop().await.log();
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].key, log[0].start), (key(1), started + Duration::from_secs(20) + C.gap_max));
}

#[tokio::test(start_paused = true)]
async fn an_address_without_a_tag_key_is_polled_until_it_has_one_while_the_others_stay_quiet() {
    // Address 2 gets its key with its first fetch: from the next bulletin on it follows it.
    let fetched = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&fetched);
    let boxes = FakeBoxes::new(2).bulletin(move |_| {
        if seen.load(Ordering::SeqCst) {
            read(&[(key(1), Notice::Quiet), (key(2), Notice::Quiet)])
        } else {
            read(&[(key(1), Notice::Quiet)])
        }
    });
    let running = start_spread(boxes, highest);
    let started = running.started;
    run_for(ScheduleConfig::DEFAULT.opening_max + FETCH + Duration::from_secs(1)).await;
    assert_eq!(running.boxes.of(key(2)).len(), 1, "its first fetch, in the opening's window");
    assert_eq!(running.boxes.of(key(2))[0].start, started + ScheduleConfig::DEFAULT.opening_max);
    fetched.store(true, Ordering::SeqCst);
    run_for(Duration::from_secs(3600)).await;
    let boxes = running.stop().await;
    assert!(boxes.of(key(1)).is_empty());
    // At most the one its period drew before the next bulletin came.
    assert!(boxes.of(key(2)).len() <= 2, "{:?}", boxes.of(key(2)));
}

#[tokio::test(start_paused = true)]
async fn a_server_without_a_bulletin_has_every_address_polled_as_before() {
    let running = Running::start(FakeBoxes::new(3), None);
    let started = running.started;
    run_for(Duration::from_secs(20 * 60)).await;
    let boxes = running.stop().await;
    assert_opening(&boxes.log(), started, 3);
    assert_one_at_a_time(&boxes.log());
    assert!((1..=3).all(|k| boxes.of(key(k)).len() > 15));
}

#[tokio::test(start_paused = true)]
async fn after_5_failed_downloads_the_addresses_are_polled_until_the_bulletin_is_back() {
    // Fails for the first 10 minutes, then works.
    let begun = Instant::now();
    let boxes = FakeBoxes::new(2).bulletin(move |_| {
        if Instant::now() < begun + Duration::from_secs(600) {
            News::Failed
        } else {
            read(&[(key(1), Notice::Quiet), (key(2), Notice::Quiet)])
        }
    });
    let running = start_spread(boxes, highest);
    let started = running.started;
    // Retries every 90 s (the draws' maximum): the 5th failure is at 6 min. Until then, nothing.
    run_for(Duration::from_secs(359)).await;
    assert!(running.boxes.log().is_empty(), "held while the bulletin may still come");
    assert_eq!(running.boxes.asks().len(), 4);
    run_for(Duration::from_secs(600 - 359)).await;
    let polled = running.boxes.log().len();
    assert!(polled >= 2, "polled meanwhile: {polled}");
    assert!(running.boxes.log().iter().all(|f| f.start >= started + Duration::from_secs(360)));
    // Back at 10.5 min (the retry after the failure at 9 min): quiet again.
    run_for(Duration::from_secs(120)).await;
    let then = running.boxes.log().len();
    run_for(Duration::from_secs(3600)).await;
    let boxes = running.stop().await;
    assert_eq!(boxes.log().len(), then, "not polled once the bulletin is read again");
    let back = boxes.asks().into_iter().find(|(at, _)| *at >= started + Duration::from_secs(600)).unwrap();
    assert!(back.1, "the full one");
}

#[tokio::test(start_paused = true)]
async fn a_bulletin_that_goes_away_puts_its_addresses_back_to_polling() {
    let begun = Instant::now();
    let boxes = FakeBoxes::new(2).bulletin(move |_| {
        if Instant::now() < begun + Duration::from_secs(300) {
            read(&[(key(1), Notice::Quiet), (key(2), Notice::Quiet)])
        } else {
            News::Unsupported
        }
    });
    let running = start_spread(boxes, highest);
    let started = running.started;
    run_for(Duration::from_secs(299)).await;
    assert!(running.boxes.log().is_empty());
    run_for(Duration::from_secs(20 * 60)).await;
    let boxes = running.stop().await;
    let d = ScheduleConfig::DEFAULT;
    for k in 1..=2 {
        let own = boxes.of(key(k));
        assert!(own.len() > 5, "polled again: {}", own.len());
        assert!(own[0].start >= started + Duration::from_secs(300) + d.opening_min);
    }
    assert_one_at_a_time(&boxes.log());
}

#[tokio::test(start_paused = true)]
async fn a_refresh_downloads_the_bulletin_now_and_fetches_no_address_without_news() {
    let boxes = FakeBoxes::new(3).bulletin(|_| read(&[(key(1), Notice::Quiet), (key(2), Notice::Quiet), (key(3), Notice::Quiet)]));
    let running = start_spread(boxes, highest);
    run_for(Duration::from_secs(30)).await;
    assert_eq!(running.boxes.asks().len(), 2);
    let asked = Instant::now();
    running.refresh();
    run_for(Duration::from_secs(1)).await;
    assert_eq!(running.boxes.asks().last(), Some(&(asked, false)), "the short bulletin, at once");
    run_for(Duration::from_secs(600)).await;
    assert!(running.stop().await.log().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_refresh_brings_the_collections_already_drawn_forward() {
    let mut first = true;
    let boxes = FakeBoxes::new(2).bulletin(move |_| {
        let notice = if std::mem::take(&mut first) { NEWS } else { Notice::Quiet };
        read(&[(key(1), notice), (key(2), Notice::Quiet)])
    });
    // The backlog's collection is drawn at 5 min; a refresh at 10 s brings it to 15 s later at most.
    let running = start_spread(boxes, highest);
    let started = running.started;
    run_for(Duration::from_secs(10)).await;
    running.refresh();
    run_for(Duration::from_secs(600)).await;
    let log = running.stop().await.log();
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].key, log[0].start), (key(1), started + Duration::from_secs(10) + ScheduleConfig::DEFAULT.collect_max));
}

/// The app's opening (or unlock) is a refresh. With every draw at its maximum, what
/// waited is collected within the usual 15 s of the first bulletin, not the backlog's 5 min, and an address without a
/// tag key is polled within the round's 10 s, not the opening's window.
#[tokio::test(start_paused = true)]
async fn an_opening_that_refreshes_asks_for_the_mail_at_once() {
    let mut first = true;
    let boxes = FakeBoxes::new(3).bulletin(move |_| {
        let notice = if std::mem::take(&mut first) { NEWS } else { Notice::Quiet };
        read(&[(key(1), notice), (key(2), Notice::Quiet)])
    });
    let (wake, refresh) = (Arc::new(Notify::new()), Arc::new(AtomicBool::new(false)));
    let (stop, stopped) = watch::channel(false);
    let started = Instant::now();
    let schedule = Schedule::new(ScheduleConfig::DEFAULT, started).with_draw(highest).with_spread(mean);
    let schedule = schedule.refreshing_at_opening();
    let (b, w, r) = (Arc::clone(&boxes), Arc::clone(&wake), Arc::clone(&refresh));
    let task = tokio::spawn(async move {
        let signals = Signals { wake: &w, refresh: &r, stop: stopped };
        poll_with(b.as_ref(), schedule, signals, || true).await;
    });
    let running = Running { boxes, wake, refresh, stop, task, started };
    run_for(Duration::from_secs(60)).await;
    let boxes = running.stop().await;
    let d = ScheduleConfig::DEFAULT;
    assert_eq!(boxes.asks()[0], (started, true), "the bulletin at once");
    assert_eq!(boxes.of(key(1)).iter().map(|f| f.start).collect::<Vec<_>>(), [started + d.collect_max]);
    assert!(boxes.of(key(2)).is_empty(), "no news, not asked");
    assert_eq!(boxes.of(key(3))[0].start, started + d.start_max, "polled in the round, not the opening's window");
}

#[test]
fn a_refresh_before_the_first_bulletin_collects_its_news_in_the_usual_window() {
    let now = Instant::now();
    let mut schedule = Schedule::new(C, now).with_draw(highest);
    schedule.track(&[key(1)], now);
    schedule.refresh(now);
    schedule.asking(true);
    schedule.told(read(&[(key(1), NEWS)]), now);
    assert_eq!(schedule.next(), Some((key(1), now + C.collect_max)));
}

#[tokio::test(start_paused = true)]
async fn a_stop_cuts_the_download_of_the_bulletin_short() {
    struct Hanging;
    impl Mailboxes for Hanging {
        fn addresses(&self) -> BoxFuture<'_, Option<Vec<[u8; 32]>>> {
            Box::pin(async { Some(vec![key(1)]) })
        }
        fn fetch(&self, _: [u8; 32]) -> BoxFuture<'_, bool> {
            Box::pin(async { panic!("nothing is fetched before the bulletin answers") })
        }
        fn news(&self, _: bool) -> BoxFuture<'_, News> {
            Box::pin(std::future::pending())
        }
    }
    let (wake, refresh) = (Notify::new(), AtomicBool::new(false));
    let (stop, stopped) = watch::channel(false);
    let signals = Signals { wake: &wake, refresh: &refresh, stop: stopped };
    let looping = poll_with(&Hanging, Schedule::new(C, Instant::now()), signals, || true);
    let ending = async {
        tokio::time::sleep(Duration::from_secs(600)).await;
        stop.send_replace(true);
    };
    let begun = Instant::now();
    tokio::join!(looping, ending);
    assert_eq!(Instant::now(), begun + Duration::from_secs(600));
}

/// A bulletin downloaded while a mailbox is being fetched was looked at before that fetch settled its news: what it
/// says of that mailbox is old. Told after the fetch ended, it must not have the mailbox fetched again (the server
/// would be asked twice for one piece of news); the next bulletin, read after the fetch, decides.
#[test]
fn a_bulletin_read_while_a_mailbox_was_fetched_does_not_have_it_fetched_again() {
    let start = Instant::now();
    let at = |seconds: u64| start + Duration::from_secs(seconds);
    let mut schedule = Schedule::new(ScheduleConfig::DEFAULT, start).with_draw(lowest).with_spread(mean);
    schedule.track(&[key(1)], start);
    schedule.asking(true);
    schedule.told(read(&[(key(1), Notice::Quiet)]), at(1));
    assert_eq!(schedule.next(), None, "it follows the bulletin: nothing to fetch");
    schedule.asking(false);
    schedule.told(read(&[(key(1), NEWS)]), at(60));
    let (first, due) = schedule.next().unwrap();
    assert_eq!(first, key(1));
    schedule.started(key(1), due);
    // The next download starts, and looks at the news before the fetch has settled them...
    schedule.asking(false);
    schedule.fetched(key(1), due + Duration::from_secs(1));
    // ...and its answer comes after the fetch ended.
    schedule.told(read(&[(key(1), NEWS)]), due + Duration::from_secs(2));
    assert_eq!(schedule.next(), None, "not fetched again for the same news");
    // News a bulletin read after the fetch still has are news.
    schedule.asking(false);
    schedule.told(read(&[(key(1), NEWS)]), at(180));
    assert_eq!(schedule.next().map(|(key, _)| key), Some(key(1)));
    // And one read while the mailbox was busy (nothing was fetched) is not old.
    let (_, due) = schedule.next().unwrap();
    schedule.started(key(1), due);
    schedule.fetched(key(1), due);
    schedule.asking(false);
    schedule.told(read(&[(key(1), NEWS)]), at(240));
    let (_, due) = schedule.next().unwrap();
    schedule.started(key(1), due);
    schedule.asking(false);
    schedule.busy(key(1), due);
    schedule.told(read(&[(key(1), NEWS)]), at(300));
    assert_eq!(schedule.next().map(|(key, _)| key), Some(key(1)), "its news are still to be fetched");
}
