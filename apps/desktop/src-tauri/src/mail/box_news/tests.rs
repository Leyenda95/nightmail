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
    assert_eq!(Tranche::parse(&good), Some(Tranche { from: 3600, until: 7300, tags: listed }));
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
    let tranche = |from, until, tags: &[u64]| Tranche { from, until, tags: tags.iter().map(|&tag| (tag, 0)).collect() };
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
        _ => Reply::new(200).body(body(now, now - now % 3600 - 3600, now, &[1, 2])[..40].to_vec()),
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
