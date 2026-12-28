use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::mail::client::ClientConfig;
use crate::mail::test_server::{Reply, Request, TestServer};
use crate::transport::{Transport, TransportConfig};

const NO_PACE: ClientConfig =
    ClientConfig { busy_retries: 0, busy_max_wait: Duration::ZERO, pace: Duration::ZERO, pace_jitter: Duration::ZERO };

/// A tranche that lists `tags`, each with three bytes after it that say nothing here.
fn body(now: u64, from: u64, until: u64, tags: &[u64]) -> Vec<u8> {
    let entries: Vec<(u64, u32)> = tags.iter().map(|&tag| (tag, 0x00ab_cdef)).collect();
    Tranche::body_of(now, from, until, &entries)
}

#[test]
fn the_tag_is_the_one_the_server_lists() {
    // `boxNewsTag(Buffer.alloc(32, 7))` of `apps/server/src/boxes/news.ts`.
    assert_eq!(tag(&[7; 32]), 0xc4c0_9a4f_c557_d374);
    assert_ne!(tag(&[7; 32]), tag(&[8; 32]));
}

#[test]
fn only_a_whole_well_formed_tranche_is_taken() {
    let good = body(7300, 3600, 7300, &[5, 9]);
    let listed = vec![(5, 0x00ab_cdef), (9, 0x00ab_cdef)];
    assert_eq!(Tranche::parse(&good), Some(Tranche { now: 7300, from: 3600, until: 7300, chain: None, tags: listed }));
    assert_eq!(Tranche::parse(&body(7300, 3600, 7200, &[])).unwrap().tags, Vec::new());
    // Cut on the way (a tag short, or half a header), or longer than it says.
    assert!(Tranche::parse(&good[..good.len() - 11]).is_none());
    assert!(Tranche::parse(&good[..good.len() - 3]).is_none(), "a tag without its group");
    assert!(Tranche::parse(&good[..good.len() - 1]).is_none());
    assert!(Tranche::parse(&good[..20]).is_none());
    assert!(Tranche::parse(&[&good[..], &[0; 8]].concat()).is_none());
    // Not a tranche, or times that make no sense: from the middle of an hour, backwards, or past the server's now.
    let mut other = good.clone();
    other[3] = b'1';
    assert!(Tranche::parse(&other).is_none());
    assert!(Tranche::parse(&body(7300, 3601, 7300, &[])).is_none());
    assert!(Tranche::parse(&body(7300, 7200, 3600, &[])).is_none());
    assert!(Tranche::parse(&body(7300, 3600, 7301, &[])).is_none());
}

/// The group of a box is read from the list only with its id; a box readable before its round is in
/// none, and from its round on the later word stands.
#[test]
fn the_group_of_a_box_is_read_with_its_id_alone() {
    let (mine, other) = ([7u8; 32], [8u8; 32]);
    let parsed = |boxes: &[([u8; 32], u32)]| Tranche::parse(&Tranche::body(7300, 3600, 7300, boxes)).unwrap();
    let mut held = Coverage::of(parsed(&[(mine, 0), (other, 41)]));
    assert_eq!(held.place(&mine), Some(Place::Early), "listed before its round: in no group yet");
    assert_eq!(held.place(&other), Some(Place::Group(41)));
    assert_eq!(held.place(&[9; 32]), None, "not listed");
    // What follows a tag says nothing without the id: read with another id's mask it is another number.
    let (_, as_listed) = parsed(&[(other, 41)]).tags[0];
    assert_ne!((as_listed ^ listing(&mine).1) & GROUP_MASK, 41);
    // Its round came: the next tranche lists it in its group, and that is what stands.
    assert!(held.extend(parsed(&[(mine, 0x00ff_ffff), (other, 41)])));
    assert_eq!(held.place(&mine), Some(Place::Group(0x00ff_ffff)), "the last number there is");
    // An older tranche added behind does not take back what a later one said.
    let mut older = parsed(&[(mine, 3)]);
    (older.from, older.until) = (0, 3600);
    assert!(held.extend_back(older));
    assert_eq!(held.place(&mine), Some(Place::Group(0x00ff_ffff)));
    // `boxNewsGroup(Buffer.alloc(32, 7), 5)` of `apps/server/src/boxes/news.ts`, as the server lists it.
    assert_eq!(Tranche::parse(&Tranche::body(7300, 3600, 7300, &[(mine, 5)])).unwrap().tags, vec![(tag(&mine), listing(&mine).1 ^ 5)]);
}

#[test]
fn a_stretch_grows_only_without_holes() {
    let tranche = |from, until, tags: &[u64]| Tranche { now: until, from, until, chain: None, tags: tags.iter().map(|&tag| (tag, 0)).collect() };
    let mut held = Coverage::of(tranche(7200, 9000, &[1]));
    assert!(held.covers(7200) && held.covers(9000));
    assert!(!held.covers(0) && !held.covers(7199) && !held.covers(9001), "never set, before it, or after its end");
    // The next recent tranche holds the hour of the last moment again: it continues.
    assert!(held.extend(tranche(7200, 9300, &[1, 2])));
    assert_eq!((held.from, held.until, held.len()), (7200, 9300, 2));
    // One that starts after that moment leaves a hole; one that ends before it is no later one.
    assert!(!held.clone().extend(tranche(10_800, 12_000, &[3])));
    assert!(!held.clone().extend(tranche(7200, 9000, &[])));
    // Backwards: a day that ends where the stretch begins, or later.
    assert!(held.extend_back(tranche(0, 7200, &[4])));
    assert_eq!((held.from, held.until, held.len()), (0, 9300, 3));
    let mut later = Coverage::of(tranche(14_400, 15_000, &[]));
    assert!(!later.extend_back(tranche(7200, 10_800, &[])), "a hole between them");
    assert!(!later.extend_back(tranche(14_400, 15_000, &[])), "no further back");
    // A week that begins an hour after the stretch does is all in it.
    assert!(later.began_before(18_000, 3600) && !later.began_before(17_999, 3600));
}

/// A server whose news are what `tranches` says for each path's end (`""`: the recent one; `"/<day>"`).
async fn server(tranches: impl Fn(&str) -> Reply + Send + Sync + 'static) -> (TestServer, MailboxClient) {
    let server = TestServer::start(move |request: &Request| match request.target.strip_prefix("/v1/boxes/news") {
        Some(rest) => tranches(rest),
        None => Reply::new(404),
    })
    .await;
    let transport = std::sync::Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = MailboxClient::new(transport, server.base.clone(), NO_PACE);
    (server, client)
}

const DAY: u64 = 86_400;

/// A mark later than the stretch's end is no mark: the news answer only if they reach where the chain could begin.
#[test]
fn a_mark_later_than_the_news_counts_as_none() {
    let held = Coverage::of(Tranche::parse(&body(9000, 7200, 9000, &[])).unwrap());
    assert!(held.answers(Some(8000), 0, 0) && !held.answers(Some(7000), 8000, 0), "a mark of theirs decides alone");
    for clean in [None, Some(9001)] {
        assert!(held.answers(clean, 7300, 100) && !held.answers(clean, 7299, 100), "{clean:?}");
    }
    assert!(held.ends_before(9001) && !held.ends_before(9000));
}

#[tokio::test]
async fn the_recent_tranche_continues_the_stretch_or_starts_it_again() {
    let now = std::sync::Arc::new(Mutex::new(100 * DAY + 5000));
    let clock = now.clone();
    let (_server, client) = server(move |rest| {
        let now = *clock.lock().unwrap();
        assert_eq!(rest, "");
        Reply::new(200).body(body(now, now - now % 3600 - 3600, now, &[now]))
    })
    .await;
    let news = News::default();
    assert!(news.coverage(&client, 0).await.unwrap().is_none(), "nothing before the first download");
    assert_eq!(news.refresh(&client).await, Refreshed::Here);
    let first = news.coverage(&client, 0).await.unwrap().unwrap();
    // Five minutes later: the same hours again, and the stretch goes on from where it began.
    *now.lock().unwrap() += 300;
    assert_eq!(news.refresh(&client).await, Refreshed::Here);
    let second = news.coverage(&client, 0).await.unwrap().unwrap();
    assert_eq!((second.from, second.until, second.len()), (first.from, first.until + 300, 2));
    // Five hours later (the computer slept): a hole, and the stretch is the new tranche alone.
    *now.lock().unwrap() += 5 * 3600;
    assert_eq!(news.refresh(&client).await, Refreshed::Here);
    let third = news.coverage(&client, 0).await.unwrap().unwrap();
    assert!(third.from > second.until && third.len() == 1 && !third.covers(second.until));
}

#[tokio::test]
async fn days_take_the_stretch_back_until_one_is_missing_or_cut() {
    // Now: day 100 at 05:00. Day 97 is cut (it begins at 12:00), and nothing is held of the days before.
    let now = 100 * DAY + 5 * 3600;
    let (server, client) = server(move |rest| match rest {
        "" => Reply::new(200).body(body(now, now - 3600, now, &[1])),
        "/100" => Reply::new(200).body(body(now, 100 * DAY, now, &[1, 2])),
        "/99" => Reply::new(200).body(body(now, 99 * DAY, 100 * DAY, &[3])),
        "/98" => Reply::new(200).body(body(now, 98 * DAY, 99 * DAY, &[4])),
        "/97" => Reply::new(200).body(body(now, 97 * DAY + 12 * 3600, 98 * DAY, &[5])),
        _ => Reply::new(404),
    })
    .await;
    let news = News::default();
    assert_eq!(news.refresh(&client).await, Refreshed::Here);
    let asked = || server.requests().len();
    // A mark inside the recent tranche: nothing more is downloaded.
    assert!(news.coverage(&client, now - 60).await.unwrap().unwrap().covers(now - 60));
    assert_eq!(asked(), 1);
    // One of the day before yesterday: three days, and no more.
    let mark = 98 * DAY + 7000;
    let held = news.coverage(&client, mark).await.unwrap().unwrap();
    assert!(held.covers(mark) && held.from == 98 * DAY && held.len() == 4);
    assert_eq!(asked(), 4);
    // Kept: asked again, nothing is downloaded.
    assert!(news.coverage(&client, mark).await.unwrap().unwrap().covers(mark));
    assert_eq!(asked(), 4);
    // One of day 96: day 97 is taken from where it begins, and there the stretch ends.
    let old = 96 * DAY + 10;
    let held = news.coverage(&client, old).await.unwrap().unwrap();
    assert!(!held.covers(old) && held.from == 97 * DAY + 12 * 3600 && held.covers(97 * DAY + 13 * 3600));
    // A mark later than the server's now is no time of this server's: nothing is downloaded for it.
    let before = asked();
    assert!(!news.coverage(&client, now + DAY).await.unwrap().unwrap().covers(now + DAY));
    assert_eq!(asked(), before);
}

/// A server without the news holds nothing. A download that fails ends nothing: the stretch held stays
/// for the next download to go on from (whoever reads does not read by it meanwhile: `cover::Cover::coverage`).
#[tokio::test]
async fn a_server_without_news_holds_nothing_and_a_download_that_fails_keeps_the_stretch() {
    let state = std::sync::Arc::new(Mutex::new(0));
    let kind = state.clone();
    let now = 100 * DAY + 5000;
    let (_server, client) = server(move |_| match *kind.lock().unwrap() {
        0 => Reply::new(200).body(body(now, now - now % 3600 - 3600, now, &[1])),
        1 => Reply::new(404),
        2 => Reply::new(500),
        3 => Reply::new(429),
        5 => Reply::new(200).body(body(now + 300, now - now % 3600 - 3600, now + 300, &[1, 7])),
        // Cut on the way.
        _ => Reply::new(200).body(body(now, now - now % 3600 - 3600, now, &[1, 2])[..60].to_vec()),
    })
    .await;
    let news = News::default();
    *state.lock().unwrap() = 0;
    assert_eq!(news.refresh(&client).await, Refreshed::Here);
    let first = news.coverage(&client, 0).await.unwrap().unwrap();
    for answer in [2, 3, 4] {
        *state.lock().unwrap() = answer;
        assert_eq!(news.refresh(&client).await, Refreshed::Failed);
        let kept = news.coverage(&client, 0).await.unwrap().unwrap();
        assert_eq!((kept.from, kept.until, kept.len()), (first.from, first.until, first.len()), "as it was");
    }
    // The next download goes on from it: no hole, nothing to go back for.
    *state.lock().unwrap() = 5;
    assert_eq!(news.refresh(&client).await, Refreshed::Here);
    let longer = news.coverage(&client, 0).await.unwrap().unwrap();
    assert_eq!((longer.from, longer.until, longer.len()), (first.from, first.until + 300, 2));
    assert!(longer.covers(first.until));
    *state.lock().unwrap() = 1;
    assert_eq!(news.refresh(&client).await, Refreshed::Missing);
    assert!(news.coverage(&client, 0).await.unwrap().is_none());
}

/// A day that cannot be downloaded is not a day the server does not have: how far back the stretch goes is not known,
/// and whoever asked is told so (it then reads nothing, instead of asking box by box). What was had is kept.
#[tokio::test]
async fn a_day_that_fails_is_told_apart_from_a_day_the_server_does_not_have() {
    let now = 100 * DAY + 5 * 3600;
    let failing = std::sync::Arc::new(Mutex::new(true));
    let fails = failing.clone();
    let (server, client) = server(move |rest| match rest {
        "" => Reply::new(200).body(body(now, now - 3600, now, &[1])),
        "/100" => Reply::new(200).body(body(now, 100 * DAY, now, &[1, 2])),
        "/99" if *fails.lock().unwrap() => Reply::new(500),
        "/99" => Reply::new(200).body(body(now, 99 * DAY, 100 * DAY, &[3])),
        _ => Reply::new(404),
    })
    .await;
    let news = News::default();
    assert_eq!(news.refresh(&client).await, Refreshed::Here);
    let mark = 99 * DAY + 7000;
    assert_eq!(news.coverage(&client, mark).await.err(), Some(DayFailed));
    // Day 100 was had and is kept: the next try asks only for the day that failed.
    let before = server.requests().len();
    *failing.lock().unwrap() = false;
    let held = news.coverage(&client, mark).await.unwrap().unwrap();
    assert!(held.covers(mark) && held.len() == 3);
    assert_eq!(server.requests().len(), before + 1);
    // A day the server does not have ends the stretch, and that is an answer.
    let held = news.coverage(&client, 98 * DAY + 10).await.unwrap().unwrap();
    assert!(!held.covers(98 * DAY + 10) && held.from == 99 * DAY);
}

// ---------- The files of the rounds ----------

use crate::boxes::WriteCap;

const RUN: u64 = 0x1122_3344_5566_7788;

fn chain(round: u64) -> Chain {
    Chain { run: RUN, round }
}

/// The box a channel of its own begins with: its reader, and what the server has of it.
fn a_box(seed: u8) -> (ReadCap, Found) {
    let writer = WriteCap::from_seed(&[seed; 32]);
    let sealed = writer.seal(&[0; 32], &crate::boxes::split(b"hola")[0]).unwrap();
    (writer.read_cap(), Found::Record(sealed.record))
}

#[test]
fn only_the_whole_file_of_the_round_asked_for_is_taken() {
    let ((mine, record), (other, _)) = (a_box(1), a_box(2));
    let gone = Found::Gone(other.collect_secret().to_vec());
    let boxes = [(mine.box_id(), 7, record.clone()), (other.box_id(), 9, gone.clone())];
    let good = RoundFile::body(chain(100), 3000, &boxes);
    assert_eq!(good.len(), ROUND_HEADER + 2 * ROUND_ENTRY);
    let file = RoundFile::parse(&good, 100, 30).unwrap();
    assert_eq!((file.find(&mine), file.find(&other), file.find(&a_box(3).0)), (Some(record), Some(gone), None));
    // Each with its group, as the list gives it.
    let mut held = Coverage::of(Tranche { now: 2980, from: 0, until: 2980, chain: Some(chain(99)), tags: Vec::new() });
    assert!(held.extend_by(&file));
    assert_eq!((held.place(&mine.box_id()), held.place(&other.box_id())), (Some(Place::Group(7)), Some(Place::Group(9))));
    assert_eq!((held.until, held.chain), (3000, Some(chain(100))));

    for cut in [1, ROUND_ENTRY, good.len() - 20] {
        assert!(RoundFile::parse(&good[..good.len() - cut], 100, 30).is_none(), "{cut} bytes short");
    }
    assert!(RoundFile::parse(&[&good[..], &[0]].concat(), 100, 30).is_none());
    assert!(RoundFile::parse(&good, 101, 30).is_none(), "of another round");
    assert!(RoundFile::parse(&RoundFile::body(chain(100), 3030, &[]), 100, 30).is_none(), "published at another's time");
    assert!(RoundFile::parse(&good, 100, 0).is_none());
    let mut renamed = good.clone();
    renamed[3] = b'2';
    assert!(RoundFile::parse(&renamed, 100, 30).is_none());
    // One changed on the way: its box is not found in it, and is read by its group.
    let mut touched = good;
    for i in 0..2 {
        touched[ROUND_HEADER + i * ROUND_ENTRY + 200] ^= 1;
    }
    assert_eq!(RoundFile::parse(&touched, 100, 30).unwrap().find(&mine), None);
}

#[test]
fn only_the_next_round_of_the_same_run_continues_the_stretch() {
    let file = |chain: Chain| RoundFile::parse(&RoundFile::body(chain, chain.round * 30, &[]), chain.round, 30).unwrap();
    let tranche = |until: u64, chain| Tranche { now: until, from: 0, until, chain, tags: Vec::new() };
    let mut held = Coverage::of(tranche(3010, Some(chain(100))));
    for other in [chain(100), chain(102), Chain { run: 1, round: 101 }] {
        assert!(!held.extend_by(&file(other)), "{other:?}");
    }
    assert_eq!((held.until, held.chain), (3010, Some(chain(100))));
    // A tranche downloaded between two turns lists the next rounds: their files are still taken, in order.
    assert!(held.extend(tranche(3070, Some(chain(102)))));
    assert!(held.extend_by(&file(chain(101))));
    assert_eq!((held.until, held.chain), (3070, Some(chain(101))), "the stretch does not go back");
    // One of another run, too far ahead or that does not say, begins the chain again.
    for told in [Some(Chain { run: 1, round: 103 }), Some(chain(101 + MAX_FILES + 1)), None] {
        let mut held = held.clone();
        assert!(held.extend(tranche(3100, told)));
        assert_eq!(held.chain, told);
    }
    assert!(!Coverage::of(tranche(3000, None)).extend_by(&file(chain(1))));
}

/// The rounds of a server, 30 s each, that begin at round 1000: what it answers to each path.
type Answers = std::sync::Arc<Mutex<HashMap<String, Vec<Answer>>>>;
/// A status and a body.
type Answer = (u16, Vec<u8>);

/// A server that gives each path its answers in order, the last one for good; nothing said, 404.
async fn rounds_server() -> (TestServer, MailboxClient, Answers) {
    let answers = Answers::default();
    let said = answers.clone();
    let server = TestServer::start(move |request: &Request| {
        let mut said = said.lock().unwrap();
        match said.get_mut(&request.target) {
            Some(answers) => {
                let (status, body) = if answers.len() > 1 { answers.remove(0) } else { answers[0].clone() };
                Reply::new(status).body(body)
            }
            None => Reply::new(404),
        }
    })
    .await;
    let transport = std::sync::Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = MailboxClient::new(transport, server.base.clone(), NO_PACE);
    (server, client, answers)
}

const ROUND_ONE: u64 = 1000;

fn say(answers: &Answers, path: String, all: Vec<Answer>) {
    answers.lock().unwrap().insert(path, all);
}

fn say_list(answers: &Answers, round: u64) {
    let now = round * 30 + 5;
    say(answers, "/v1/boxes/news".into(), vec![(200, Tranche::told(body(now, 0, now, &[]), chain(round)))]);
}

fn file_of(round: u64, boxes: &[([u8; 32], u32, Found)]) -> Answer {
    (200, RoundFile::body(chain(round), round * 30, boxes))
}

fn say_round(answers: &Answers, round: u64, boxes: &[([u8; 32], u32, Found)]) {
    say(answers, format!("/v1/boxes/round/{round}"), vec![file_of(round, boxes)]);
}

/// News that hold the list up to [`ROUND_ONE`], with the server's clock at the end of round `ROUND_ONE + closed`.
async fn news_at(client: &MailboxClient, answers: &Answers, closed: u64) -> News {
    let news = News::default();
    news.clock.set_length(Some(30));
    say_list(answers, ROUND_ONE);
    assert_eq!(news.refresh(client).await, Refreshed::Here);
    assert!(news.follows());
    news.clock.heard((ROUND_ONE + closed) * 30 + 3);
    news
}

#[tokio::test]
async fn the_files_missed_are_taken_in_order_and_their_boxes_kept_for_a_while() {
    let (server, client, answers) = rounds_server().await;
    let news = news_at(&client, &answers, 3).await;
    let (mine, record) = a_box(1);
    say_round(&answers, ROUND_ONE + 1, &[(mine.box_id(), 4, record.clone())]);
    say_round(&answers, ROUND_ONE + 2, &[]);
    say_round(&answers, ROUND_ONE + 3, &[]);
    let from = server.requests().len();
    assert_eq!(news.follow(&client).await, Followed::Here);
    let asked: Vec<String> = server.requests()[from..].iter().map(|r| r.target.clone()).collect();
    assert_eq!(asked, (1..=3).map(|n| format!("/v1/boxes/round/{}", ROUND_ONE + n)).collect::<Vec<_>>());
    let held = news.held().unwrap();
    assert_eq!((held.until, held.place(&mine.box_id())), ((ROUND_ONE + 3) * 30, Some(Place::Group(4))));
    assert_eq!(news.find(&mine), Some(record));
    // Nothing closed since: nothing is asked.
    assert_eq!(news.follow(&client).await, Followed::Here);
    assert_eq!(server.requests().len(), from + 3);
    // Listed for good, kept for the last rounds only.
    for n in 4..=20 {
        say_round(&answers, ROUND_ONE + n, &[]);
        news.clock.heard((ROUND_ONE + n) * 30 + 3);
        assert_eq!(news.follow(&client).await, Followed::Here);
    }
    assert!(news.find(&mine).is_some());
    say_round(&answers, ROUND_ONE + 21, &[]);
    news.clock.heard((ROUND_ONE + 21) * 30 + 3);
    assert_eq!(news.follow(&client).await, Followed::Here);
    assert_eq!(news.find(&mine), None);
    assert_eq!(news.held().unwrap().place(&mine.box_id()), Some(Place::Group(4)));
}

#[tokio::test]
async fn a_file_that_does_not_come_leaves_the_stretch_where_it_was_and_says_why() {
    let (server, client, answers) = rounds_server().await;
    let run = |run: u64, round: u64| (200, RoundFile::body(Chain { run, round }, round * 30, &[]));
    let (one, two) = (ROUND_ONE + 1, ROUND_ONE + 2);
    let cases: Vec<(&str, Answer, Followed)> = vec![
        ("no file of a round already past", (404, Vec::new()), Followed::Cut),
        ("the server started again", run(1, one), Followed::Cut),
        ("the file of another round", file_of(two, &[]), Followed::Cut),
        ("cut on the way", (200, file_of(one, &[]).1[..40].to_vec()), Followed::Cut),
        ("busy", (429, Vec::new()), Followed::Failed),
        ("the server failed", (500, Vec::new()), Followed::Failed),
    ];
    for (what, answer, came) in cases {
        let news = news_at(&client, &answers, 2).await;
        say(&answers, format!("/v1/boxes/round/{one}"), vec![answer]);
        say_round(&answers, two, &[]);
        let from = server.requests().len();
        assert_eq!(news.follow(&client).await, came, "{what}");
        assert_eq!(server.requests().len(), from + 1, "{what}: nothing after it is asked for");
        assert_eq!(news.held().unwrap().until, ROUND_ONE * 30 + 5, "{what}");
        assert_eq!(news.follows(), came == Followed::Failed, "{what}");
        // The recent tranche says where to go on from, or the next turn asks for the same one.
        if came == Followed::Cut {
            say_list(&answers, two);
            assert_eq!(news.refresh(&client).await, Refreshed::Here);
        } else {
            say_round(&answers, one, &[]);
        }
        assert_eq!(news.follow(&client).await, Followed::Here, "{what}");
        assert_eq!(news.held().unwrap().chain, Some(chain(two)), "{what}");
    }
    // The one just closed may be a moment late; the ones before it are had meanwhile.
    let news = news_at(&client, &answers, 2).await;
    say_round(&answers, one, &[]);
    say(&answers, format!("/v1/boxes/round/{two}"), vec![(404, Vec::new()), file_of(two, &[])]);
    assert_eq!(news.follow(&client).await, Followed::Late);
    assert_eq!(news.held().unwrap().chain, Some(chain(one)));
    assert_eq!(news.follow(&client).await, Followed::Here);
}

/// Far behind, the list is one request instead of many; and with the server's clock set back, its rounds say nothing
/// until it is past them again.
#[tokio::test]
async fn too_many_rounds_behind_or_ahead_of_the_servers_clock_no_file_is_asked_for() {
    let (server, client, answers) = rounds_server().await;
    let news = news_at(&client, &answers, MAX_FILES + 1).await;
    let from = server.requests().len();
    assert_eq!(news.follow(&client).await, Followed::Cut);
    assert!(!news.follows());
    let news = news_at(&client, &answers, 0).await;
    news.clock.heard((ROUND_ONE - 4) * 30);
    assert_eq!(news.follow(&client).await, Followed::Cut);
    assert_eq!(server.requests().len(), from + 1, "the list of the second one, and no file");
    // Nor after the computer slept, until the time is heard again: the one held would say that nothing has closed.
    let news = news_at(&client, &answers, 0).await;
    news.clock.sleep(std::time::Duration::from_secs(3600));
    assert_eq!(news.follow(&client).await, Followed::Cut);
    assert_eq!(server.requests().len(), from + 2);
}

/// The round a list names is asked for by its number the next time: only the one closed at the list's own time, or the
/// one before, is taken, so that nobody is given a number of their own.
#[tokio::test]
async fn a_list_that_names_another_round_is_followed_by_no_file() {
    let (_server, client, answers) = rounds_server().await;
    for (told, followed) in [(ROUND_ONE, true), (ROUND_ONE - 1, true), (ROUND_ONE - 2, false), (ROUND_ONE + 1, false)] {
        let news = News::default();
        news.clock.set_length(Some(30));
        let now = ROUND_ONE * 30 + 5;
        say(&answers, "/v1/boxes/news".into(), vec![(200, Tranche::told(body(now, 0, now, &[3]), chain(told)))]);
        assert_eq!(news.refresh(&client).await, Refreshed::Here);
        assert_eq!((news.follows(), news.held().unwrap().len()), (followed, 1), "{told}");
    }
}
