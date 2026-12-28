use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use super::*;
use crate::boxes::{RECORD_LENGTH, WriteCap};
use crate::mail::box_news::{Chain, RoundFile};
use crate::mail::client::ClientConfig;
use crate::mail::test_server::{Reply, Request, TestServer};
use crate::transport::{BaseUrl, Transport, TransportConfig};

const NO_PACE: ClientConfig =
    ClientConfig { busy_retries: 0, busy_max_wait: Duration::ZERO, pace: Duration::ZERO, pace_jitter: Duration::ZERO };

/// The server's default round (`NIGHTMAIL_ROUND_S`, apps/server/src/mailbox/rounds.ts), for the cost of the news.
const SERVER_ROUND_S: u64 = 30;
const SINK: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// A round of 600 ms with 4 moments; writes every 60 ms or so.
const QUICK: CoverConfig = CoverConfig {
    round: Duration::from_millis(600),
    reads_per_round: 4,
    write_mean: Duration::from_millis(60),
    decoy_life: 1000,
    round_bounds: (Duration::from_millis(100), Duration::from_secs(3600)),
    recheck: Duration::from_secs(3600),
    after_close: (Duration::from_millis(50), Duration::from_millis(150)),
    late_file: (Duration::from_millis(100), Duration::from_millis(150)),
};

/// What the server saw, with when.
#[derive(Default)]
struct Seen(Mutex<Vec<(Instant, Request)>>);

impl Seen {
    fn all(&self) -> Vec<(Instant, Request)> {
        self.0.lock().unwrap().clone()
    }

    fn reads(&self) -> Vec<(Instant, String)> {
        self.all()
            .into_iter()
            .filter(|(_, r)| r.method == "GET" && r.target.starts_with("/v1/boxes/") && !r.target.starts_with("/v1/boxes/news"))
            .map(|(at, r)| (at, r.target["/v1/boxes/".len()..].to_owned()))
            .collect()
    }

    fn sink_writes(&self) -> Vec<Request> {
        self.all()
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| r.method == "POST" && (r.target == format!("/v1/boxes/{SINK}") || r.target == format!("/v1/box/{SINK}/deliver")))
            .collect()
    }
}

/// What a server with rounds and news adds: the length of its rounds in `/v1/time`, and the news of the boxes with this many tags.
#[derive(Default, Clone, Copy)]
struct Newer {
    round: Option<u64>,
    news: Option<usize>,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

/// The recent tranche of a server that listed `tags` boxes in the last hours.
fn tranche(tags: usize) -> Vec<u8> {
    let now = unix_now();
    let entries: Vec<(u64, u32)> = (0..tags).map(|_| (u64::from_be_bytes(crate::crypto::random_bytes()), 0x0012_3456)).collect();
    crate::mail::box_news::Tranche::body_of(now, now - now % 3600 - 3600, now, &entries)
}

/// A server with private boxes, the sink (unless `sink` is false) and no proof of work.
const POW_SEED: &str = "6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b";

async fn server(sink: bool) -> (TestServer, Arc<Seen>, Arc<Mutex<HashMap<String, Vec<u8>>>>) {
    server_with(sink, Newer::default()).await
}

async fn server_with(sink: bool, newer: Newer) -> (TestServer, Arc<Seen>, Arc<Mutex<HashMap<String, Vec<u8>>>>) {
    let seen = Arc::new(Seen::default());
    let boxes: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::default();
    let (log, stored) = (Arc::clone(&seen), Arc::clone(&boxes));
    let server = TestServer::start(move |request: &Request| {
        log.0.lock().unwrap().push((Instant::now(), request.clone()));
        let target = request.target.as_str();
        if target == "/v1/pow" {
            return Reply::new(200).body(r#"{"pow":null}"#);
        }
        if target == "/v1/boxes/pow" {
            // As the real server: a box written without a stamp always needs work.
            return Reply::new(200).body(format!(r#"{{"pow":{{"v":1,"seed":"{POW_SEED}","effort":1,"ttlS":600}}}}"#));
        }
        if target == "/v1/time" {
            let round = newer.round.map_or(String::new(), |round| format!(r#","round":{round}"#));
            return Reply::new(200).body(format!(r#"{{"time":{}{round}}}"#, unix_now()));
        }
        if let (Some(tags), true) = (newer.news, target == "/v1/boxes/news") {
            return Reply::new(200).body(tranche(tags));
        }
        if target == format!("/v1/box/{SINK}/deliver") && sink {
            // As the real sink (apps/server/src/api/sink.ts): an envelope that does not begin as one is refused.
            return if request.body.starts_with(&crate::envelope::ENVELOPE_HEADER) {
                Reply::new(200).body(r#"{"status":"delivered"}"#)
            } else {
                Reply::new(400).body(r#"{"error":"bad_request"}"#)
            };
        }
        if target == format!("/v1/boxes/{SINK}") && request.method == "POST" {
            // Without the sink: a write whose signature does not verify against the id, as the real server says.
            return if sink { Reply::new(200).body(r#"{"status":"stored"}"#) } else { Reply::new(400).body(r#"{"error":"bad_request"}"#) };
        }
        if let Some(rest) = target.strip_prefix("/v1/boxes/") {
            if let Some(id) = rest.strip_suffix("/collect") {
                let gone = stored.lock().unwrap().remove(id).is_some();
                return if gone { Reply::new(200).body(r#"{"status":"gone"}"#) } else { Reply::new(404) };
            }
            if request.method == "POST" {
                stored.lock().unwrap().insert(rest.to_owned(), request.body.clone());
                return Reply::new(200).body(r#"{"status":"stored"}"#);
            }
            return match stored.lock().unwrap().get(rest) {
                Some(record) => Reply::new(200).body(record.clone()),
                None => Reply::new(404).body(r#"{"error":"not_found"}"#),
            };
        }
        Reply::new(404).body(r#"{"error":"not_found"}"#)
    })
    .await;
    (server, seen, boxes)
}

fn client(base: &BaseUrl) -> MailboxClient {
    MailboxClient::new(Arc::new(Transport::direct(&TransportConfig::default()).unwrap()), base.clone(), NO_PACE)
}

/// A cover running against `base`, and the shaped client the loops would use.
fn running(base: &BaseUrl, config: CoverConfig) -> (Arc<Cover>, MailboxClient, watch::Sender<bool>) {
    let cover = Arc::new(Cover::new(client(base), config, true));
    cover.set_fakes(true);
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(Arc::clone(&cover).run(stopped));
    (cover.clone(), client(base).with_cover(cover), stop)
}

async fn next_round(cover: &Cover) {
    let mut rounds = cover.rounds();
    rounds.borrow_and_update();
    rounds.changed().await.unwrap();
}

/// The reads the server saw in each whole round after the first `from` (by the round's start as the cover tells it).
fn per_round(reads: &[(Instant, String)], starts: &[Instant]) -> Vec<Vec<String>> {
    starts
        .windows(2)
        .map(|w| reads.iter().filter(|(at, _)| *at >= w[0] && *at < w[1]).map(|(_, id)| id.clone()).collect())
        .collect()
}

#[tokio::test]
async fn every_round_has_the_same_number_of_reads_real_ones_hidden_among_decoys() {
    let (server, seen, boxes) = server(true).await;
    let config = CoverConfig { write_mean: Duration::from_secs(3600), ..QUICK };
    let (cover, shaped, stop) = running(&server.base, config);
    let written = [7u8; 32];
    boxes.lock().unwrap().insert(hex::encode(written), vec![1; RECORD_LENGTH]);

    let mut starts = Vec::new();
    next_round(&cover).await;
    starts.push(Instant::now());
    // Two real boxes asked at the start of each of three rounds, as the loops do: one written, one not yet.
    let absent = [8u8; 32];
    for _ in 0..3 {
        let (a, b) = tokio::join!(shaped.box_read(&written), shaped.box_read(&absent));
        assert_eq!(a.unwrap(), BoxAnswer::Record(vec![1; RECORD_LENGTH]));
        assert_eq!(b.unwrap(), BoxAnswer::Absent);
        next_round(&cover).await;
        starts.push(Instant::now());
    }
    stop.send(true).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let rounds = per_round(&seen.reads(), &starts);
    assert_eq!(rounds.len(), 3);
    let (real_a, real_b) = (hex::encode(written), hex::encode(absent));
    let mut decoys_by_round = Vec::new();
    for round in &rounds {
        assert_eq!(round.len(), config.reads_per_round, "always the same number of reads: {round:?}");
        let distinct: HashSet<&String> = round.iter().collect();
        assert_eq!(distinct.len(), round.len(), "no id asked twice in a round");
        assert!(round.contains(&real_a) && round.contains(&real_b));
        decoys_by_round.push(round.iter().filter(|id| **id != real_a && **id != real_b).cloned().collect::<HashSet<_>>());
    }
    // The decoys are asked round after round, as a real box is until it is written.
    assert_eq!(decoys_by_round[0], decoys_by_round[1]);
    assert_eq!(decoys_by_round[1], decoys_by_round[2]);
    let counts = cover.counts();
    assert_eq!(counts.real_reads, 6);
    assert!(counts.decoy_reads >= 6);
}

#[tokio::test]
async fn an_id_asked_twice_in_a_round_waits_for_the_next_one_and_requests_past_the_round_wait_their_turn() {
    let (server, seen, _) = server(true).await;
    let config = CoverConfig { write_mean: Duration::from_secs(3600), ..QUICK };
    let (cover, shaped, stop) = running(&server.base, config);
    next_round(&cover).await;
    let started = Instant::now();
    let id = [9u8; 32];
    shaped.box_read(&id).await.unwrap();
    let first = Instant::now();
    shaped.box_read(&id).await.unwrap();
    // A round lasts between half and one and a half times the configured one ([`round_length`]).
    assert!(first < started + config.round * 3 / 2, "the first within its round");
    assert!(Instant::now() >= started + config.round / 2, "the second in the next one");

    // More than a round holds: they all get through, a round's worth at a time.
    let many: Vec<[u8; 32]> = (0..6u8).map(|i| [0x40 + i; 32]).collect();
    next_round(&cover).await;
    let started = Instant::now();
    let answers = futures::future::join_all(many.iter().map(|id| shaped.box_read(id))).await;
    assert!(answers.iter().all(|a| a == &Ok(BoxAnswer::Absent)));
    assert!(Instant::now() >= started + config.round / 2, "6 requests do not fit in 4 moments");
    stop.send(true).unwrap();
    assert!(seen.reads().len() >= 8);
}

#[tokio::test]
async fn collects_take_a_moment_of_the_round_too() {
    let (server, seen, boxes) = server(true).await;
    let (cover, shaped, stop) = running(&server.base, CoverConfig { write_mean: Duration::from_secs(3600), ..QUICK });
    boxes.lock().unwrap().insert(hex::encode([5u8; 32]), vec![1; RECORD_LENGTH]);
    next_round(&cover).await;
    assert!(shaped.box_collect(&[5; 32], &[6; 32]).await.unwrap());
    assert!(boxes.lock().unwrap().is_empty());
    assert_eq!(cover.counts().real_reads, 1);
    stop.send(true).unwrap();
    assert!(seen.all().iter().any(|(_, r)| r.target.ends_with("/collect")));
}

#[tokio::test]
async fn writes_keep_a_steady_pace_real_ones_take_a_moment_and_fakes_look_like_them() {
    let (server, seen, boxes) = server(true).await;
    let config = CoverConfig { reads_per_round: 0, ..QUICK };
    let (cover, shaped, stop) = running(&server.base, config);
    let started = Instant::now();
    tokio::time::sleep(Duration::from_millis(600)).await;

    // A real write, with a stamp: it waits for a moment of the pace, and the fakes take its stamp's look.
    let cap = WriteCap::generate();
    let sealed = cap.seal(&[3; 32], &crate::boxes::split(b"hola")[0]).unwrap();
    let ephemeral = zeroize::Zeroizing::new([4u8; 32]);
    let stamp = Stamp::new(0, 1, 0, ("aa".repeat(32), 1), &[0x5a; 6000], ephemeral);
    let answer = shaped.box_write(&sealed.id, bytes::Bytes::from(sealed.record.clone()), Some(&stamp)).await.unwrap();
    assert_eq!(answer.status, 200);
    assert_eq!(boxes.lock().unwrap().get(&hex::encode(sealed.id)), Some(&sealed.record));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    stop.send(true).unwrap();
    let elapsed = started.elapsed();
    tokio::time::sleep(Duration::from_millis(150)).await; // the fakes on their way arrive

    let counts = cover.counts();
    assert_eq!(counts.real_writes, 1);
    let moments = counts.real_writes + counts.fake_writes;
    #[allow(clippy::cast_precision_loss)]
    let expected = elapsed.as_secs_f64() / config.write_mean.as_secs_f64();
    assert!((moments as f64) > expected * 0.4 && (moments as f64) < expected * 2.0, "{moments} moments in {elapsed:?}");

    let fakes = seen.sink_writes();
    assert!(!fakes.is_empty());
    let real = seen.all().into_iter().map(|(_, r)| r).find(|r| r.target == format!("/v1/boxes/{}", hex::encode(sealed.id))).unwrap();
    let real_stamp = real.header("nightmail-stamp").unwrap().len();
    for fake in &fakes {
        assert_eq!(fake.body.len(), RECORD_LENGTH, "the same size as a real box");
        assert_eq!(fake.header("content-type"), Some("application/octet-stream"));
        if fake.target.ends_with("/deliver") {
            assert_eq!(&fake.body[..2], &crate::envelope::ENVELOPE_HEADER, "an envelope's version and suite");
            assert!(fake.header("nightmail-stamp-for").is_none());
        }
        if let Some(header) = fake.header("nightmail-stamp") {
            assert!(header.len() == real_stamp || header.len() == DEFAULT_STAMP_HEADER);
        }
    }
    let after: Vec<&Request> = fakes.iter().filter(|r| r.header("nightmail-stamp").is_some_and(|h| h.len() == real_stamp)).collect();
    assert!(!after.is_empty() || fakes.len() < 4, "after a stamped real write, fakes carry a stamp as long as its");
    // A fake without a stamp asks for the proof of work first, where a real one of its kind asks it, and brings the
    // work a box is asked (the sink does not check it: without it the request would be shorter, and sooner).
    for (ask, kind) in [("/v1/pow", "/deliver"), ("/v1/boxes/pow", SINK)] {
        let asks = seen.all().iter().filter(|(_, r)| r.target == ask).count();
        let plain: Vec<_> = fakes.iter().filter(|r| r.target.ends_with(kind) && r.header("nightmail-stamp").is_none()).collect();
        // One may have asked and not written yet when the cover stopped.
        assert!(asks == plain.len() || asks == plain.len() + 1, "{ask}: {asks} asked, {} written", plain.len());
        let paid = |r: &Request| r.header("nightmail-pow").is_some_and(|h| crate::pow::header_pays(h, POW_SEED, 1));
        assert_eq!(plain.iter().filter(|r| paid(r)).count(), if kind == SINK { plain.len() } else { 0 });
    }
    assert!(fakes.iter().all(|r| r.header("nightmail-stamp").is_none() || r.header("nightmail-pow").is_none()));
}

#[tokio::test]
async fn without_a_sink_the_fake_writes_stop_but_the_pace_goes_on() {
    let (server, seen, boxes) = server(false).await;
    let (cover, shaped, stop) = running(&server.base, CoverConfig { reads_per_round: 0, ..QUICK });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(cover.sink_missing());
    let fakes = seen.sink_writes().len();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(seen.sink_writes().len() <= fakes + 1, "at most one already on its way");
    let sealed = WriteCap::generate().seal(&[3; 32], &crate::boxes::split(b"x")[0]).unwrap();
    assert_eq!(shaped.box_write(&sealed.id, bytes::Bytes::from(sealed.record), None).await.unwrap().status, 200);
    assert_eq!(boxes.lock().unwrap().len(), 1);
    stop.send(true).unwrap();
}

#[tokio::test]
async fn with_the_setting_off_or_the_cover_stopped_every_request_goes_at_once() {
    let (server, seen, _) = server(true).await;
    let cover = Arc::new(Cover::new(client(&server.base), QUICK, false));
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(Arc::clone(&cover).run(stopped));
    let shaped = client(&server.base).with_cover(Arc::clone(&cover));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let started = Instant::now();
    assert_eq!(shaped.box_read(&[1; 32]).await.unwrap(), BoxAnswer::Absent);
    assert!(started.elapsed() < Duration::from_millis(300));
    // Off: the pace and the rounds run but send nothing of their own.
    cover.set_enabled(false);
    stop.send(true).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // On, but stopped (the session locked) while a request waited: it goes at once.
    let cover = Arc::new(Cover::new(client(&server.base), CoverConfig { round: Duration::from_secs(60), ..QUICK }, true));
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(Arc::clone(&cover).run(stopped));
    let shaped = client(&server.base).with_cover(Arc::clone(&cover));
    next_round(&cover).await;
    let held = tokio::spawn(async move { shaped.box_read(&[2; 32]).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    stop.send(true).unwrap();
    assert_eq!(held.await.unwrap().unwrap(), BoxAnswer::Absent);
    assert!(!cover.active());
    assert!(seen.reads().iter().any(|(_, id)| id == &hex::encode([2u8; 32])));
}

/// Bytes of a request as HTTP/1.1 sends it (request line, headers, body); `reqwest` adds a few more of its own.
fn request_bytes(r: &Request) -> usize {
    let line = r.method.len() + r.target.len() + "  HTTP/1.1\r\n".len();
    let headers: usize = r.headers.iter().map(|(n, v)| n.len() + v.len() + 4).sum();
    line + headers + 2 + r.body.len()
}

/// Tor carries 498 bytes of a stream in each 514-byte cell.
fn cells(bytes: usize) -> usize {
    bytes.div_ceil(498) * 514
}

#[tokio::test]
async fn the_round_is_the_one_the_server_tells_within_bounds() {
    let bounds = (Duration::from_millis(300), Duration::from_secs(2));
    let quiet = CoverConfig { round_bounds: bounds, reads_per_round: 0, write_mean: Duration::from_secs(3600), ..QUICK };
    for (told, expected) in [(Some(1), Duration::from_secs(1)), (Some(3600), bounds.1), (Some(0), bounds.0), (None, QUICK.round)] {
        let (server, seen, _) = server_with(true, Newer { round: told, news: None }).await;
        let (cover, _, stop) = running(&server.base, quiet);
        assert_eq!(cover.round(), QUICK.round, "until the server says");
        next_round(&cover).await;
        assert_eq!(cover.round(), expected, "{told:?}");
        // Asked once, not every round.
        next_round(&cover).await;
        assert_eq!(seen.all().iter().filter(|(_, r)| r.target == "/v1/time").count(), 1);
        stop.send(true).unwrap();
    }
    // A server that does not answer leaves the round as it was.
    let (server, _, _) = server(true).await;
    let (cover, _, stop) = running(&server.base, quiet);
    next_round(&cover).await;
    assert_eq!(cover.round(), QUICK.round);
    stop.send(true).unwrap();
}

#[tokio::test]
async fn with_the_news_a_round_has_no_fixed_reads_and_no_decoys_and_a_read_takes_a_moment_of_its_own() {
    let (server, seen, boxes) = server_with(true, Newer { round: None, news: Some(16) }).await;
    let (cover, shaped, stop) = running(&server.base, CoverConfig { write_mean: Duration::from_secs(3600), ..QUICK });
    let mut starts = Vec::new();
    for _ in 0..4 {
        next_round(&cover).await;
        starts.push(Instant::now());
    }
    assert!(cover.with_news());
    assert_eq!(seen.reads().len(), 0, "nothing is asked that nobody needs");
    assert_eq!(cover.counts().decoy_reads, 0);
    let downloads = seen.all().iter().filter(|(_, r)| r.target == "/v1/boxes/news").count();
    assert!((4..=5).contains(&downloads), "one each round: {downloads}");
    assert!(cover.coverage(0).await.is_some_and(|news| news.len() >= 16));

    // Eight reads asked together: each waits by itself for a moment of what is left of the round.
    boxes.lock().unwrap().insert(hex::encode([9u8; 32]), vec![7; RECORD_LENGTH]);
    let ids: Vec<[u8; 32]> = (1..=8).map(|n| [n; 32]).chain([[9; 32]]).collect();
    let answers = futures::future::join_all(ids.iter().map(|id| shaped.box_read(id))).await;
    assert_eq!(answers.last().unwrap().as_ref().unwrap(), &BoxAnswer::Record(vec![7; RECORD_LENGTH]));
    assert!(answers[..8].iter().all(|answer| answer.as_ref().unwrap() == &BoxAnswer::Absent));
    let reads = seen.reads();
    assert_eq!((reads.len(), cover.counts().real_reads), (9, 9));
    let (first, last) = (reads.iter().map(|(at, _)| *at).min().unwrap(), reads.iter().map(|(at, _)| *at).max().unwrap());
    assert!(last - first > Duration::from_millis(30), "not all at once: {:?}", last - first);
    assert!(last - *starts.last().unwrap() < QUICK.round * 3 / 2, "and within the round");
    stop.send(true).unwrap();
}

#[tokio::test]
async fn the_fake_writes_go_only_with_their_setting_and_the_real_ones_keep_their_pace_without_it() {
    let (server, seen, boxes) = server(true).await;
    let cover = Arc::new(Cover::new(client(&server.base), CoverConfig { reads_per_round: 0, write_mean: Duration::from_millis(150), ..QUICK }, true));
    let (stop, stopped) = watch::channel(false);
    // Measured from before the pace starts: its first gap (never under a twentieth of the mean, 7.5 ms) begins after
    // this, so the write cannot get its moment sooner. A write queued later could land at the end of a gap already
    // running, as short as luck makes it.
    let started = Instant::now();
    tokio::spawn(Arc::clone(&cover).run(stopped));
    let shaped = client(&server.base).with_cover(Arc::clone(&cover));
    while !cover.active() {
        tokio::task::yield_now().await;
    }
    // A real write still waits for a moment of the pace.
    let sealed = WriteCap::generate().seal(&[3; 32], &crate::boxes::split(b"x")[0]).unwrap();
    assert_eq!(shaped.box_write(&sealed.id, bytes::Bytes::from(sealed.record), None).await.unwrap().status, 200);
    assert!(started.elapsed() >= Duration::from_millis(5), "{:?}", started.elapsed());
    assert_eq!((boxes.lock().unwrap().len(), cover.counts().real_writes), (1, 1));
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!cover.fakes());
    assert_eq!((seen.sink_writes().len(), cover.counts().fake_writes), (0, 0), "off unless set");
    // Turned on, the moments nobody takes send a fake one (a moment every 150 ms or so; waited for, not timed).
    cover.set_fakes(true);
    let deadline = Instant::now() + Duration::from_secs(10);
    while seen.sink_writes().is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!seen.sink_writes().is_empty());
    stop.send(true).unwrap();
}

/// The data it costs, measured on the requests the server saw and reckoned at the defaults' rates, for the three ways
/// an installation with «Casilleros privados» on may run. Run with `--nocapture` to read the numbers (they are in the
/// module's header and in the text of the setting).
#[tokio::test]
async fn what_the_cover_costs_in_data() {
    let defaults = CoverConfig::default();
    // Without the news the rounds are this app's own (the server has no rounds); with them, the server's default ones.
    let rounds_a_day = 86_400 / defaults.round.as_secs() as usize;
    let server_rounds_a_day = 86_400 / SERVER_ROUND_S as usize;
    let writes_a_day = 86_400 / defaults.write_mean.as_secs() as usize;
    // Answers: about 150 bytes of head and a short JSON body (a 404 read or a write's answer), 1 cell each way.
    let answer = 200;
    let quick = CoverConfig { round: Duration::from_millis(300), reads_per_round: 6, write_mean: Duration::from_millis(30), ..QUICK };

    // A server without the news (as before them), with the fake writes on: fixed reads, decoys and fakes.
    let (server, seen, _) = server(true).await;
    let (cover, _, stop) = running(&server.base, quick);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    stop.send(true).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let all: Vec<Request> = seen.all().into_iter().map(|(_, r)| r).collect();
    let fakes = seen.sink_writes();
    let reads: Vec<&Request> =
        all.iter().filter(|r| r.method == "GET" && r.target.starts_with("/v1/boxes/") && !r.target.starts_with("/v1/boxes/news")).collect();
    let pows: Vec<&Request> = all.iter().filter(|r| r.target == "/v1/pow").collect();
    assert!(!fakes.is_empty() && !reads.is_empty());
    let per_fake = (fakes.iter().map(request_bytes).sum::<usize>() + pows.iter().map(|r| request_bytes(r)).sum::<usize>()) / fakes.len();
    let per_fake_tor = (fakes.iter().map(|r| cells(request_bytes(r))).sum::<usize>()
        + pows.iter().map(|r| cells(request_bytes(r))).sum::<usize>())
        / fakes.len();
    let per_read = reads.iter().map(|r| request_bytes(r)).sum::<usize>() / reads.len();
    // A fake write is the box (4158 bytes) and its headers, plus a stamp header now and then.
    assert!(per_fake > RECORD_LENGTH && per_fake < RECORD_LENGTH + DEFAULT_STAMP_HEADER + 1000);
    assert!(per_read < 300);
    assert!(cover.counts().decoy_reads > 0);
    let reads_a_day = rounds_a_day * defaults.reads_per_round;
    // (up, down, in Tor cells) a day.
    let fake_writes = (writes_a_day * per_fake, writes_a_day * answer, writes_a_day * (per_fake_tor + 514));
    let fixed_reads = (reads_a_day * per_read, reads_a_day * answer, reads_a_day * (cells(per_read) + 514));

    // A server with the news in its default rounds of 30 s, with the fake writes off: the file of each round, the list
    // once an hour, and nothing else. Quiet: the 2 made-up entries of a round, 360 tags in a list of an hour and a half.
    // At its cap (14,700 boxes a day): 5 boxes a round, so 6 entries, and 1,080 tags.
    let (server, rounds) = rounds_server().await;
    let (cover, _, stop) = running(&server.base, CoverConfig { write_mean: Duration::from_secs(3600), ..QUICK });
    tokio::time::sleep(Duration::from_millis(3500)).await;
    stop.send(true).unwrap();
    let (files, lists, others) = rounds.lock().unwrap().counts();
    assert!(files >= 2 && (lists, others) == (1, 0), "nothing else goes out");
    assert_eq!((cover.counts().decoy_reads, cover.counts().real_reads), (0, 0));
    let requests = server.requests();
    let size = |path: &str| request_bytes(requests.iter().find(|r| r.target.starts_with(path)).unwrap());
    let (per_file, per_list) = (size("/v1/boxes/round/"), size("/v1/boxes/news"));
    let mut listed = Vec::new();
    for (entries, tags) in [(2, 360), (6, 1080)] {
        let held: Vec<([u8; 32], u32, Found)> = (0..entries).map(|n| ([n; 32], 1, Found::Gone(Vec::new()))).collect();
        let (file, list) = (150 + RoundFile::body(Chain { run: 1, round: 1 }, 30, &held).len(), 150 + tranche(tags).len());
        let (n, hours) = (server_rounds_a_day, 24);
        listed.push((
            n * per_file + hours * per_list,
            n * file + hours * list,
            n * (cells(per_file) + cells(file)) + hours * (cells(per_list) + cells(list)),
        ));
    }
    let kb = |(up, down, tor): (usize, usize, usize)| format!("{} KB up, {} KB down, {} KB in Tor cells", up / 1000, down / 1000, tor / 1000);
    let sum = |a: (usize, usize, usize), b: (usize, usize, usize)| (a.0 + b.0, a.1 + b.1, a.2 + b.2);
    eprintln!("cover, a day with the defaults (HTTP bytes; Tor cells without circuit building):");
    eprintln!("  a fake write {per_fake} B ({per_fake_tor} B in Tor cells), {writes_a_day} a day: {}", kb(fake_writes));
    eprintln!("  a fixed read {per_read} B, {reads_a_day} a day: {}", kb(fixed_reads));
    eprintln!("  the news, {server_rounds_a_day} files a day and a list an hour: quiet server {}; server at its cap {}", kb(listed[0]), kb(listed[1]));
    eprintln!("  before the news (fixed reads + fake writes): {}", kb(sum(fixed_reads, fake_writes)));
    eprintln!("  news, fake writes OFF: quiet {}; at the cap {}", kb(listed[0]), kb(listed[1]));
    eprintln!("  news, fake writes ON:  quiet {}; at the cap {}", kb(sum(listed[0], fake_writes)), kb(sum(listed[1], fake_writes)));
    eprintln!("  no news, fake writes OFF: {}; ON: {}", kb(fixed_reads), kb(sum(fixed_reads, fake_writes)));
}

struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The real mail server's API (`apps/server/test/serve-mailbox-api.ts`) with boxes, rounds of 10 seconds and the
/// sink: a box written through the cover waits for the round, and the fakes are taken and dropped.
#[tokio::test]
#[ignore = "needs node: the real mail server's rounds and sink"]
async fn against_the_real_server_a_box_waits_for_the_round_and_the_sink_takes_the_fakes() {
    use std::io::BufRead;

    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/test/serve-mailbox-api.ts");
    let mut child = std::process::Command::new("node")
        .arg(script)
        .arg("[]")
        .env("NIGHTMAIL_BOXES", "on")
        .env("NIGHTMAIL_ROUNDS", "on")
        .env("NIGHTMAIL_ROUND_S", "10")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("node");
    let stdout = child.stdout.take().unwrap();
    let _child = Child(child);
    let line = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        std::io::BufReader::new(stdout).read_line(&mut line).map(|_| line)
    })
    .await
    .unwrap()
    .unwrap();
    let base = BaseUrl::parse(line.trim()).expect("the server's base URL");

    let config = CoverConfig { round: Duration::from_secs(2), reads_per_round: 3, write_mean: Duration::from_millis(300), decoy_life: 1000, ..QUICK };
    let (cover, shaped, stop) = running(&base, config);
    let raw = client(&base);
    let sealed = WriteCap::generate().seal(&[3; 32], &crate::boxes::split(b"hola")[0]).unwrap();
    let answer = shaped.box_write(&sealed.id, bytes::Bytes::from(sealed.record.clone()), None).await.unwrap();
    assert_eq!(answer.status, 200);
    assert_eq!(raw.box_read_now(&sealed.id).await.unwrap(), BoxAnswer::Absent, "held until the round");
    let mut published = false;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if raw.box_read_now(&sealed.id).await.unwrap() == BoxAnswer::Record(sealed.record.clone()) {
            published = true;
            break;
        }
    }
    assert!(published, "published at the round");
    // Through the cover the read takes a moment of a round, and finds it.
    next_round(&cover).await;
    assert_eq!(shaped.box_read(&sealed.id).await.unwrap(), BoxAnswer::Record(sealed.record.clone()));
    stop.send(true).unwrap();
    let counts = cover.counts();
    assert!(counts.fake_writes > 3, "{counts:?}");
    assert!(!cover.sink_missing(), "the real sink answers the fakes like stored writes");
}

/// Who takes each write moment: mail first, in its order; what is not mail goes when no mail waits, or after mail has
/// passed it [`BACKGROUND_PASSED_AT_MOST`] times in a row. Whoever stopped waiting is skipped.
#[test]
fn mail_takes_the_moments_first_but_the_rest_never_waits_for_ever() {
    let mut writers = Writers::default();
    let ask = |background: bool, writers: &mut Writers| {
        let (go, moment) = oneshot::channel::<()>();
        if background { writers.background.push_back(go) } else { writers.mail.push_back(go) }
        moment
    };
    // A copy of sent mail and an installation's notice asked first, then five mails.
    let mut copy = ask(true, &mut writers);
    let mut notice = ask(true, &mut writers);
    let mut mails: Vec<_> = (0..5).map(|_| ask(false, &mut writers)).collect();
    let mut order = Vec::new();
    while let Some(go) = writers.next() {
        go.send(()).unwrap();
        let who = if copy.try_recv().is_ok() {
            "copia".to_string()
        } else if notice.try_recv().is_ok() {
            "aviso".to_string()
        } else {
            let i = mails.iter_mut().position(|m| m.try_recv().is_ok()).unwrap();
            format!("correo {i}")
        };
        order.push(who);
    }
    assert_eq!(
        order,
        ["correo 0", "correo 1", "copia", "correo 2", "correo 3", "aviso", "correo 4"],
        "mail first, the rest after at most {BACKGROUND_PASSED_AT_MOST} moments"
    );

    // With no mail waiting, the rest goes at once; one that stopped waiting is skipped.
    let gone = ask(true, &mut writers);
    drop(gone);
    let mut alone = ask(true, &mut writers);
    writers.next().unwrap().send(()).unwrap();
    assert!(alone.try_recv().is_ok());
    assert!(writers.next().is_none());
}

/// Seen from outside nothing changes: what is not mail takes the moments of the pace like mail, one request each.
#[tokio::test]
async fn what_is_not_mail_waits_for_the_same_moments_of_the_pace() {
    let (server, _, _) = server(true).await;
    let (cover, _, stop) = running(&server.base, CoverConfig { reads_per_round: 0, ..QUICK });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = cover.counts().real_writes;
    let both = async { tokio::join!(cover.background_turn(), cover.turn()) };
    let (copy, mail) = tokio::time::timeout(Duration::from_secs(5), both).await.expect("both granted");
    assert!(copy.granted() && mail.granted());
    assert!(copy.is_background() && !mail.is_background());
    assert_eq!(cover.counts().real_writes, before + 2, "a moment each");
    stop.send(true).unwrap();
    // Stopped: not granted, at once, with its priority kept for the next ask.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let late = tokio::time::timeout(Duration::from_secs(5), cover.background_turn()).await.expect("at once");
    assert!(!late.granted() && late.is_background());
}

/// What the news answer in [`news_server`].
const NEWS_HERE: u8 = 0;
const NEWS_FAIL: u8 = 1;
const NEWS_GONE: u8 = 2;

/// A server with the news of the boxes, which `state` makes fail (500) or vanish (404), and no box written.
async fn news_server(state: Arc<std::sync::atomic::AtomicU8>) -> (TestServer, Arc<Seen>) {
    let seen = Arc::new(Seen::default());
    let log = Arc::clone(&seen);
    let server = TestServer::start(move |request: &Request| {
        log.0.lock().unwrap().push((Instant::now(), request.clone()));
        match request.target.as_str() {
            "/v1/time" => Reply::new(200).body(format!(r#"{{"time":{}}}"#, unix_now())),
            "/v1/boxes/news" => match state.load(Ordering::SeqCst) {
                NEWS_HERE => Reply::new(200).body(tranche(4)),
                NEWS_FAIL => Reply::new(500),
                _ => Reply::new(404).body(r#"{"error":"not_found"}"#),
            },
            _ => Reply::new(404).body(r#"{"error":"not_found"}"#),
        }
    })
    .await;
    (server, seen)
}

/// Whoever runs the server can make the download of the news fail, or answer that it has none. If the
/// app then asked box by box, it would show the next box of every conversation. It reads nothing instead: a read is
/// refused without a request, the round keeps the shape of one with nothing to read (no fixed moments, no decoys),
/// and the next round asks for the news again.
#[tokio::test]
async fn a_round_whose_news_fail_or_vanish_reads_nothing_and_keeps_its_shape() {
    let state = Arc::new(std::sync::atomic::AtomicU8::new(NEWS_HERE));
    let (server, seen) = news_server(Arc::clone(&state)).await;
    let (cover, shaped, stop) = running(&server.base, CoverConfig { write_mean: Duration::from_secs(3600), ..QUICK });
    next_round(&cover).await;
    assert!(cover.with_news() && cover.had_news() && !cover.news_down());
    assert_eq!(shaped.box_read(&[1; 32]).await, Ok(BoxAnswer::Absent));
    assert_eq!(seen.reads().len(), 1);

    for gone in [NEWS_FAIL, NEWS_GONE] {
        state.store(gone, Ordering::SeqCst);
        // The round under way had its news; the one after it is the first without them.
        next_round(&cover).await;
        next_round(&cover).await;
        assert!(cover.news_down(), "state {gone}");
        assert!(shaped.box_coverage(0).await.is_none() && shaped.box_news_down());
        let ids: Vec<[u8; 32]> = (2..6u8).map(|n| [n; 32]).collect();
        let refused = futures::future::join_all(ids.iter().map(|id| shaped.box_read(id))).await;
        assert!(refused.iter().all(|answer| matches!(answer, Err(MailError::Busy { .. }))), "{refused:?}");
        next_round(&cover).await;
        assert_eq!(seen.reads().len(), 1, "no box is asked for, state {gone}");
        assert_eq!(cover.counts().decoy_reads, 0, "and no decoy: the shape of a round of the news");
        // Back: the same stretch goes on, and the boxes are read again.
        state.store(NEWS_HERE, Ordering::SeqCst);
        next_round(&cover).await;
        next_round(&cover).await;
        assert!(!cover.news_down() && shaped.box_coverage(0).await.is_some());
    }
    assert_eq!(shaped.box_read(&[9; 32]).await, Ok(BoxAnswer::Absent));
    assert_eq!(seen.reads().len(), 2);
    stop.send(true).unwrap();
}

/// A server known to have had the news (an earlier session kept it: [`Cover::expect_news`]) that answers `404` to
/// them from the first round on is not taken for one without them: no fixed rounds, no box asked for.
#[tokio::test]
async fn a_404_to_the_news_from_a_server_that_had_them_does_not_bring_the_fixed_rounds_back() {
    let state = Arc::new(std::sync::atomic::AtomicU8::new(NEWS_GONE));
    let (server, seen) = news_server(Arc::clone(&state)).await;
    let cover = Arc::new(Cover::new(client(&server.base), CoverConfig { write_mean: Duration::from_secs(3600), ..QUICK }, true));
    cover.expect_news();
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(Arc::clone(&cover).run(stopped));
    let shaped = client(&server.base).with_cover(Arc::clone(&cover));
    for _ in 0..3 {
        next_round(&cover).await;
    }
    assert!(cover.news_down() && !cover.with_news());
    assert!(matches!(shaped.box_read(&[1; 32]).await, Err(MailError::Busy { .. })));
    assert_eq!((seen.reads().len(), cover.counts().decoy_reads), (0, 0));
    // Asked again every round, not once an hour.
    assert!(seen.all().iter().filter(|(_, r)| r.target == "/v1/boxes/news").count() >= 3);
    stop.send(true).unwrap();

    // The same server, for an installation that never saw its news: the fixed rounds, as before.
    let (cover, _shaped, stop) = running(&server.base, CoverConfig { write_mean: Duration::from_secs(3600), ..QUICK });
    next_round(&cover).await;
    next_round(&cover).await;
    assert!(!cover.news_down() && !cover.with_news());
    assert!(cover.counts().decoy_reads > 0);
    stop.send(true).unwrap();
}

/// No fixed period. Each round lasts between half and one and a half times the server's, drawn anew.
#[test]
fn a_round_has_no_fixed_length() {
    let round = Duration::from_secs(30);
    let drawn: Vec<Duration> = (0..200).map(|_| round_length(round)).collect();
    assert!(drawn.iter().all(|length| (round / 2..=round * 3 / 2).contains(length)));
    let distinct: HashSet<u128> = drawn.iter().map(Duration::as_millis).collect();
    assert!(distinct.len() > 100, "drawn, not fixed: {}", distinct.len());
    let mean = drawn.iter().sum::<Duration>() / 200;
    assert!(mean > round * 9 / 10 && mean < round * 11 / 10, "the server's on average: {mean:?}");
}

/// The computer sleeps, and on waking every moment that passed meanwhile is due at once. A read whose
/// moment was slept through does not go then, with all the others: it draws a new one in the window of a refresh.
#[tokio::test(start_paused = true)]
async fn a_read_whose_moment_was_slept_through_draws_a_new_one() {
    let server = BaseUrl::parse("http://127.0.0.1:9").unwrap();
    let cover = Arc::new(Cover::new(client(&server), CoverConfig::default(), true));
    cover.running.store(true, Ordering::SeqCst);
    cover.with_news.store(true, Ordering::SeqCst);
    *cover.span_end.lock().unwrap() = Some(Instant::now() + Duration::from_secs(27));
    let waiting = Arc::clone(&cover);
    let asked = Instant::now();
    let read = tokio::spawn(async move {
        assert!(waiting.spread().await);
        Instant::now()
    });
    tokio::task::yield_now().await;
    // Ten minutes asleep: the clock jumps, and the moment (within 27 s) is long past.
    tokio::time::advance(Duration::from_secs(600)).await;
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!read.is_finished(), "not at once on waking");
    let woke = asked + Duration::from_secs(600);
    let went = read.await.unwrap();
    let (min, max) = REFRESH_SPREAD;
    assert!(went >= woke + min && went <= woke + max, "at a moment of its own after waking: {:?}", went - woke);
}

/// The same for the fixed rounds: the moments slept through are left, and their requests wait for the next round.
#[tokio::test]
async fn the_moments_of_a_round_slept_through_are_left_for_the_next() {
    let server = BaseUrl::parse("http://127.0.0.1:9").unwrap();
    let cover = Arc::new(Cover::new(client(&server), QUICK, true));
    cover.running.store(true, Ordering::SeqCst);
    cover.open_round(Instant::now(), Duration::from_secs(60));
    let (reply, _answer) = oneshot::channel();
    cover.submit(Op::Read { id: [3; 32], reply });
    assert_eq!(cover.reads.lock().unwrap().slots.iter().filter(|slot| slot.op.is_some()).count(), 1);
    cover.abandon_round();
    {
        let reads = cover.reads.lock().unwrap();
        assert!(reads.slots.is_empty() && reads.waiting.len() == 1);
    }
    cover.open_round(Instant::now(), Duration::from_secs(60));
    let reads = cover.reads.lock().unwrap();
    assert!(reads.waiting.is_empty());
    assert_eq!(reads.slots.iter().filter(|slot| slot.op.is_some()).count(), 1, "it has a moment of the new round");
}

/// What a real write makes when its moment comes takes a while, so it goes late; and without a stamp it
/// asks for the proof of work, does it and sends once with it. A fake write is as late as one of the last real ones,
/// does the same work, and asks for a group of keys as often as they did.
#[tokio::test(flavor = "multi_thread")]
async fn a_fake_write_is_as_late_as_the_real_ones_and_does_their_work() {
    let (server, seen, _) = server(true).await;
    let cover = Arc::new(Cover::new(client(&server.base), QUICK, true));
    // Nothing seen yet: at once.
    let started = Instant::now();
    cover.fake_write().await;
    assert!(started.elapsed() < Duration::from_millis(250), "{:?}", started.elapsed());
    // Real writes went 300 ms after their moments.
    for _ in 0..REMEMBERED {
        cover.seen(None, Duration::from_millis(300));
    }
    let before = seen.all().len();
    let started = Instant::now();
    cover.fake_write().await;
    let mine: Vec<(Instant, Request)> = seen.all().split_off(before);
    let write = mine.iter().find(|(_, r)| r.method == "POST").expect("the fake write");
    assert!(write.0 - started >= Duration::from_millis(300), "late as a real one: {:?}", write.0 - started);
    assert_eq!(mine.iter().filter(|(_, r)| r.method == "POST").count(), 1, "one write, never the body twice");
    // No real write carried a stamp, so most fakes do not: then the work is asked for first, where a real write of
    // its kind asks it, and done; the one write brings it.
    let (envelope, stamped) = (write.1.target.ends_with("/deliver"), write.1.header("nightmail-stamp").is_some());
    let ask = mine.iter().find(|(_, r)| r.target.ends_with("/pow"));
    assert_eq!(ask.is_some(), !stamped);
    if let Some(ask) = ask {
        assert!(ask.0 - started >= Duration::from_millis(300), "the question too is asked late");
        assert!(ask.0 < write.0);
        assert_eq!(ask.1.target, if envelope { "/v1/pow" } else { "/v1/boxes/pow" });
        let paid = write.1.header("nightmail-pow").is_some_and(|header| crate::pow::header_pays(header, POW_SEED, 1));
        assert_eq!(paid, !envelope, "the work asked for a box is done; none is asked for an envelope here");
    }
    assert!(!mine.iter().any(|(_, r)| r.target.starts_with("/v1/kem")), "no real write asked for a key");

    // Every real write asked for a group of keys first: the fakes ask for one like it, of another prefix.
    for _ in 0..40 {
        cover.looked_up("bits=12&prefix=abc0");
    }
    let before = seen.all().len();
    cover.fake_write().await;
    let mine: Vec<(Instant, Request)> = seen.all().split_off(before);
    let lookup = mine.iter().find(|(_, r)| r.target.starts_with("/v1/kem?")).expect("a group asked for");
    let query = lookup.1.target.strip_prefix("/v1/kem?bits=12&prefix=").expect("the same bits");
    assert_eq!(query.len(), 4);
    assert_eq!(u16::from_str_radix(query, 16).unwrap() & 0x000f, 0, "nothing past the 12 bits: {query}");
    let write = mine.iter().position(|(_, r)| r.method == "POST").unwrap();
    assert!(mine.iter().position(|(_, r)| r.target.starts_with("/v1/kem?")).unwrap() < write, "before the write");
}

#[test]
fn a_fake_lookup_keeps_the_bits_and_draws_the_prefix() {
    assert_eq!(like_lookup("bits=0&prefix="), Some("bits=0&prefix=".to_owned()));
    assert_eq!(like_lookup("nothing"), None);
    assert_eq!(like_lookup("bits=40&prefix=abcd"), None, "more bits than the prefix has");
    let drawn: HashSet<String> = (0..50).filter_map(|_| like_lookup("bits=9&prefix=ff80")).collect();
    assert!(drawn.len() > 10, "drawn: {}", drawn.len());
    for query in drawn {
        let prefix = u16::from_str_radix(query.strip_prefix("bits=9&prefix=").unwrap(), 16).unwrap();
        assert_eq!(prefix & 0x007f, 0, "{query}");
    }
}

// ---------- The files of the rounds ----------

/// A server with rounds of one second, their files and the list, by this computer's clock.
#[derive(Default)]
struct Rounds {
    run: u64,
    /// The boxes it published: the round of each, its id, its group and what it has of it.
    published: Vec<(u64, [u8; 32], u32, Found)>,
    /// Rounds without a file.
    without: HashSet<u64>,
    /// How many times each file is said not to be there before it is given.
    late: usize,
    asked: HashMap<u64, usize>,
    /// How many more times the download of each file fails.
    failing: HashMap<u64, u32>,
    /// Every download of the news fails.
    down: bool,
    seen: Vec<String>,
}

impl Rounds {
    fn answer(&mut self, target: &str) -> Reply {
        self.seen.push(target.to_owned());
        let now = unix_now();
        let ok = |body: Vec<u8>| Reply::new(200).body(body);
        if target == "/v1/time" {
            return Reply::new(200).body(format!(r#"{{"time":{now},"round":1}}"#));
        }
        if self.down {
            return Reply::new(500);
        }
        if target == "/v1/boxes/news" {
            let boxes: Vec<([u8; 32], u32)> =
                self.published.iter().filter(|(round, ..)| *round <= now).map(|(_, id, group, _)| (*id, *group)).collect();
            let list = crate::mail::box_news::Tranche::body(now, now - now % 3600 - 3600, now, &boxes);
            return ok(crate::mail::box_news::Tranche::told(list, Chain { run: self.run, round: now }));
        }
        if let Some(round) = target.strip_prefix("/v1/boxes/round/") {
            let round: u64 = round.parse().unwrap();
            let asked = self.asked.entry(round).or_default();
            *asked += 1;
            if let Some(left) = self.failing.get_mut(&round).filter(|left| **left > 0) {
                *left -= 1;
                return Reply::new(500);
            }
            if round > now || *asked <= self.late || self.without.contains(&round) {
                return Reply::new(404);
            }
            let boxes: Vec<([u8; 32], u32, Found)> =
                self.published.iter().filter(|(of, ..)| *of == round).map(|(_, id, group, held)| (*id, *group, held.clone())).collect();
            return ok(RoundFile::body(Chain { run: self.run, round }, round, &boxes));
        }
        if let Some(group) = target.strip_prefix("/v1/boxes/group/") {
            let group: u32 = group.parse().unwrap();
            let boxes: Vec<([u8; 32], Found)> =
                self.published.iter().filter(|(_, _, of, _)| *of == group).map(|(_, id, _, held)| (*id, held.clone())).collect();
            return ok(Group::answer(&boxes));
        }
        Reply::new(404)
    }

    /// The requests of each kind seen so far: files, lists, and anything that says what is wanted.
    fn counts(&self) -> (usize, usize, usize) {
        let files = self.seen.iter().filter(|t| t.starts_with("/v1/boxes/round/")).count();
        let lists = self.seen.iter().filter(|t| t.starts_with("/v1/boxes/news")).count();
        let boxes = self.seen.iter().filter(|t| t.starts_with("/v1/boxes/")).count();
        (files, lists, boxes - files - lists)
    }
}

async fn rounds_server() -> (TestServer, Arc<Mutex<Rounds>>) {
    let rounds = Arc::new(Mutex::new(Rounds { run: 1, ..Rounds::default() }));
    let answering = Arc::clone(&rounds);
    let server = TestServer::start(move |request: &Request| answering.lock().unwrap().answer(&request.target)).await;
    (server, rounds)
}

const QUIET: CoverConfig = CoverConfig { write_mean: Duration::from_secs(3600), ..QUICK };

/// A box published in the round that closes next but one: nobody can have asked for it yet.
fn publish(rounds: &Arc<Mutex<Rounds>>, seed: u8) -> (ReadCap, BoxAnswer, u64) {
    let writer = WriteCap::from_seed(&[seed; 32]);
    let sealed = writer.seal(&[0; 32], &crate::boxes::split(b"hola")[0]).unwrap();
    let round = unix_now() + 2;
    let group = 100 + u32::from(seed);
    rounds.lock().unwrap().published.push((round, sealed.id, group, Found::Record(sealed.record.clone())));
    (writer.read_cap(), BoxAnswer::Record(sealed.record), round)
}

/// Until the news held list the box of `cap`.
async fn listed(cover: &Cover, cap: &ReadCap) -> Arc<Coverage> {
    for _ in 0..12 {
        next_round(cover).await;
        if let Some(news) = cover.coverage(0).await.filter(|news| news.has(&cap.box_id())) {
            return news;
        }
    }
    panic!("the box was never listed");
}

/// Everybody downloads the file of each round, with mail or without; what came is read from it, with no request that
/// says something did.
#[tokio::test]
async fn a_box_is_read_from_the_file_of_its_round_and_nothing_more_is_asked() {
    let (server, rounds) = rounds_server().await;
    let (cover, shaped, stop) = running(&server.base, QUIET);
    next_round(&cover).await;
    assert_eq!(cover.round(), Duration::from_secs(1));
    let (cap, record, _) = publish(&rounds, 1);
    let news = listed(&cover, &cap).await;
    assert_eq!(shaped.box_read_listed(&news, &cap, false).await.unwrap(), record);
    assert_eq!(shaped.box_read_listed_now(&news, &cap).await.unwrap(), record, "nor while the user looks at their devices");
    next_round(&cover).await;
    let (files, lists, boxes) = rounds.lock().unwrap().counts();
    assert!(files >= 2, "one a round: {files}");
    assert_eq!((lists, boxes), (1, 0), "the list at the opening, and no box nor group");
    assert_eq!((cover.counts().kept_reads, cover.counts().real_reads), (2, 0));

    // Refreshed: the files first, then the list too.
    cover.refresh();
    next_round(&cover).await;
    assert_eq!(rounds.lock().unwrap().counts().1, 2);
    // While the news cannot be had nothing is read, what is kept neither.
    rounds.lock().unwrap().down = true;
    while !cover.news_down() {
        next_round(&cover).await;
    }
    assert!(matches!(shaped.box_read_listed(&news, &cap, false).await, Err(MailError::Busy { .. })));
    assert_eq!(rounds.lock().unwrap().counts().2, 0);
    stop.send(true).unwrap();
    // Nothing of the files outlives the run (the session locks).
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(cover.news.find(&cap), None);
}

/// A round without its file (too large, or the server was stopped then) and one of a server that started again: the
/// list says what came, and it is read by its group, never by its id. From there on the files are followed again.
#[tokio::test]
async fn what_a_missing_file_held_is_read_by_the_list_and_its_group() {
    let (server, rounds) = rounds_server().await;
    let (cover, shaped, stop) = running(&server.base, QUIET);
    next_round(&cover).await;
    for (seed, restart) in [(1, false), (2, true)] {
        let lists = rounds.lock().unwrap().counts().1;
        let (cap, record, round) = publish(&rounds, seed);
        {
            let mut rounds = rounds.lock().unwrap();
            rounds.without.insert(round);
            rounds.run += u64::from(restart);
        }
        let news = listed(&cover, &cap).await;
        assert!(rounds.lock().unwrap().counts().1 > lists, "the list was asked for");
        assert_eq!(shaped.box_read_listed(&news, &cap, false).await.unwrap(), record);
        let (id, group) = (hex::encode(cap.box_id()), format!("/v1/boxes/group/{}", 100 + u32::from(seed)));
        let seen = rounds.lock().unwrap().seen.clone();
        assert!(seen.contains(&group) && !seen.iter().any(|target| target.contains(&id)));

        let (cap, record, _) = publish(&rounds, seed + 10);
        let before = cover.counts().kept_reads;
        let news = listed(&cover, &cap).await;
        assert_eq!(shaped.box_read_listed(&news, &cap, false).await.unwrap(), record);
        assert_eq!(cover.counts().kept_reads, before + 1, "from its file again");
    }
    stop.send(true).unwrap();
}

/// A file that could not be downloaded: nothing is read that round, by the list neither, which would have this
/// installation alone ask for a group; the next round downloads it, and the box is read from it.
#[tokio::test]
async fn a_file_that_fails_once_leaves_its_round_unread_and_the_next_one_reads_it() {
    let (server, rounds) = rounds_server().await;
    let (cover, shaped, stop) = running(&server.base, QUIET);
    next_round(&cover).await;
    let (cap, record, round) = publish(&rounds, 1);
    rounds.lock().unwrap().failing.insert(round, 1);
    while !cover.news_down() {
        next_round(&cover).await;
    }
    assert_eq!(rounds.lock().unwrap().asked.get(&round), Some(&1));
    assert!(cover.coverage(0).await.is_none() && cover.listed().is_none() && cover.kept(&cap).is_none());
    assert!(matches!(shaped.box_read(&cap.box_id()).await, Err(MailError::Busy { .. })));

    next_round(&cover).await;
    assert!(!cover.news_down());
    let news = cover.coverage(0).await.expect("the news are back");
    assert_eq!(shaped.box_read_listed(&news, &cap, false).await.unwrap(), record);
    assert_eq!((cover.counts().kept_reads, cover.counts().real_reads), (1, 0));
    {
        let rounds = rounds.lock().unwrap();
        assert_eq!(rounds.asked.get(&round), Some(&2));
        assert!(rounds.asked.contains_key(&(round + 1)), "with the one that closed meanwhile");
        assert_eq!((rounds.counts().1, rounds.counts().2), (1, 0), "the list at the opening, and no box nor group");
    }
    stop.send(true).unwrap();
}

/// A file that never comes does not stop the mail: after [`FILE_TRIES`] rounds the list says what came, it is read by
/// its group, and the files go on from there.
#[tokio::test]
async fn a_file_that_keeps_failing_is_left_for_the_list_after_a_few_rounds() {
    let (server, rounds) = rounds_server().await;
    let (cover, shaped, stop) = running(&server.base, QUIET);
    next_round(&cover).await;
    let (cap, record, round) = publish(&rounds, 1);
    rounds.lock().unwrap().failing.insert(round, u32::MAX);
    let mut unread = 0;
    let news = loop {
        next_round(&cover).await;
        unread += u32::from(cover.news_down());
        if let Some(news) = cover.coverage(0).await.filter(|news| news.has(&cap.box_id())) {
            break news;
        }
        assert!(unread < FILE_TRIES, "the list was never taken");
    };
    assert_eq!(unread, FILE_TRIES - 1);
    assert_eq!(rounds.lock().unwrap().asked.get(&round), Some(&(FILE_TRIES as usize)));
    assert_eq!(shaped.box_read_listed(&news, &cap, false).await.unwrap(), record);
    assert_eq!((cover.counts().kept_reads, cover.counts().group_reads), (0, 1));

    let (cap, record, _) = publish(&rounds, 2);
    let news = listed(&cover, &cap).await;
    assert_eq!(shaped.box_read_listed(&news, &cap, false).await.unwrap(), record);
    assert_eq!((cover.counts().kept_reads, cover.counts().group_reads), (1, 1), "from its file again");
    let rounds = rounds.lock().unwrap();
    assert_eq!(rounds.asked.get(&round), Some(&(FILE_TRIES as usize)), "the one that fails is not asked for any more");
    assert_eq!(rounds.counts().1, 2, "one list at the opening and one instead of that file");
    stop.send(true).unwrap();
}

/// The server may be a moment late with a file: it is asked for again before the list is.
#[tokio::test]
async fn a_file_that_is_late_is_asked_for_again() {
    let (server, rounds) = rounds_server().await;
    let (cover, shaped, stop) = running(&server.base, QUIET);
    next_round(&cover).await;
    let (cap, record, _) = publish(&rounds, 1);
    rounds.lock().unwrap().late = 1;
    let news = listed(&cover, &cap).await;
    assert_eq!(shaped.box_read_listed(&news, &cap, false).await.unwrap(), record);
    assert!(rounds.lock().unwrap().asked.values().any(|&times| times > 1));
    stop.send(true).unwrap();
}

/// A box listed long ago, whose file is no longer kept, is read by its group.
#[tokio::test]
async fn a_box_whose_file_is_no_longer_kept_is_read_by_its_group() {
    let (server, rounds) = rounds_server().await;
    let (cover, shaped, stop) = running(&server.base, QUIET);
    next_round(&cover).await;
    let (cap, record, _) = publish(&rounds, 1);
    let news = listed(&cover, &cap).await;
    cover.news.forget_files();
    assert_eq!(shaped.box_read_listed(&news, &cap, false).await.unwrap(), record);
    assert_eq!((cover.counts().kept_reads, cover.counts().group_reads), (0, 1));
    stop.send(true).unwrap();
}

/// The recent tranche once in every `recheck` too, whatever the files say, and the time with it; and a computer that
/// slept begins again as an opening, with both.
#[tokio::test]
async fn the_list_is_downloaded_once_an_hour_and_after_the_computer_slept() {
    let (server, rounds) = rounds_server().await;
    let (cover, _, stop) = running(&server.base, CoverConfig { recheck: Duration::from_secs(6), ..QUIET });
    next_round(&cover).await;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        next_round(&cover).await;
    }
    let (files, lists, _) = rounds.lock().unwrap().counts();
    assert!((2..=4).contains(&lists) && files > lists, "{lists} lists, {files} files");
    stop.send(true).unwrap();

    let (cover, _, stop) = running(&server.base, QUIET);
    next_round(&cover).await;
    next_round(&cover).await;
    let asked = |what: &str| rounds.lock().unwrap().seen.iter().filter(|target| *target == what).count();
    let (times, lists) = (asked("/v1/time"), asked("/v1/boxes/news"));
    let opened = *cover.hurried().borrow();
    cover.news.clock.sleep(Duration::from_secs(8 * 3600));
    next_round(&cover).await;
    assert_eq!((asked("/v1/time"), asked("/v1/boxes/news")), (times + 1, lists + 1));
    assert_eq!(*cover.hurried().borrow(), opened + 1);
    assert!(!cover.news.clock.slept());
    stop.send(true).unwrap();
}
