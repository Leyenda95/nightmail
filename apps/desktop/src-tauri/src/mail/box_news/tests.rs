use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::mail::client::ClientConfig;
use crate::mail::test_server::{Reply, Request, TestServer};
use crate::transport::{Transport, TransportConfig};

const NO_PACE: ClientConfig =
    ClientConfig { busy_retries: 0, busy_max_wait: Duration::ZERO, pace: Duration::ZERO, pace_jitter: Duration::ZERO };

fn body(now: u64, from: u64, until: u64, tags: &[u64]) -> Vec<u8> {
    let mut body = b"NMC1".to_vec();
    for number in [now, from, until] {
        body.extend_from_slice(&number.to_be_bytes());
    }
    body.extend_from_slice(&u32::try_from(tags.len()).unwrap().to_be_bytes());
    tags.iter().for_each(|tag| body.extend_from_slice(&tag.to_be_bytes()));
    body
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
    assert_eq!(Tranche::parse(&good), Some(Tranche { from: 3600, until: 7300, tags: vec![5, 9] }));
    assert_eq!(Tranche::parse(&body(7300, 3600, 7200, &[])).unwrap().tags, Vec::<u64>::new());
    // Cut on the way (a tag short, or half a header), or longer than it says.
    assert!(Tranche::parse(&good[..good.len() - 8]).is_none());
    assert!(Tranche::parse(&good[..good.len() - 1]).is_none());
    assert!(Tranche::parse(&good[..20]).is_none());
    assert!(Tranche::parse(&[&good[..], &[0; 8]].concat()).is_none());
    // Not a tranche, or times that make no sense: from the middle of an hour, backwards, or past the server's now.
    let mut other = good.clone();
    other[3] = b'2';
    assert!(Tranche::parse(&other).is_none());
    assert!(Tranche::parse(&body(7300, 3601, 7300, &[])).is_none());
    assert!(Tranche::parse(&body(7300, 7200, 3600, &[])).is_none());
    assert!(Tranche::parse(&body(7300, 3600, 7301, &[])).is_none());
}

#[test]
fn a_stretch_grows_only_without_holes() {
    let tranche = |from, until, tags: &[u64]| Tranche { from, until, tags: tags.to_vec() };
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
    assert!(news.coverage(&client, 0).await.is_none(), "nothing before the first download");
    assert_eq!(news.refresh(&client).await, Refreshed::Here);
    let first = news.coverage(&client, 0).await.unwrap();
    // Five minutes later: the same hours again, and the stretch goes on from where it began.
    *now.lock().unwrap() += 300;
    assert_eq!(news.refresh(&client).await, Refreshed::Here);
    let second = news.coverage(&client, 0).await.unwrap();
    assert_eq!((second.from, second.until, second.len()), (first.from, first.until + 300, 2));
    // Five hours later (the computer slept): a hole, and the stretch is the new tranche alone.
    *now.lock().unwrap() += 5 * 3600;
    assert_eq!(news.refresh(&client).await, Refreshed::Here);
    let third = news.coverage(&client, 0).await.unwrap();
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
    assert!(news.coverage(&client, now - 60).await.unwrap().covers(now - 60));
    assert_eq!(asked(), 1);
    // One of the day before yesterday: three days, and no more.
    let mark = 98 * DAY + 7000;
    let held = news.coverage(&client, mark).await.unwrap();
    assert!(held.covers(mark) && held.from == 98 * DAY && held.len() == 4);
    assert_eq!(asked(), 4);
    // Kept: asked again, nothing is downloaded.
    assert!(news.coverage(&client, mark).await.unwrap().covers(mark));
    assert_eq!(asked(), 4);
    // One of day 96: day 97 is taken from where it begins, and there the stretch ends.
    let old = 96 * DAY + 10;
    let held = news.coverage(&client, old).await.unwrap();
    assert!(!held.covers(old) && held.from == 97 * DAY + 12 * 3600 && held.covers(97 * DAY + 13 * 3600));
    // A mark later than the server's now is no time of this server's: nothing is downloaded for it.
    let before = asked();
    assert!(!news.coverage(&client, now + DAY).await.unwrap().covers(now + DAY));
    assert_eq!(asked(), before);
}

#[tokio::test]
async fn a_server_without_news_or_a_download_that_fails_holds_nothing() {
    let state = std::sync::Arc::new(Mutex::new(0));
    let kind = state.clone();
    let now = 100 * DAY + 5000;
    let (_server, client) = server(move |_| match *kind.lock().unwrap() {
        0 => Reply::new(200).body(body(now, now - now % 3600 - 3600, now, &[1])),
        1 => Reply::new(404),
        2 => Reply::new(500),
        3 => Reply::new(429),
        // Cut on the way.
        _ => Reply::new(200).body(body(now, now - now % 3600 - 3600, now, &[1, 2])[..40].to_vec()),
    })
    .await;
    let news = News::default();
    for (answer, outcome) in [(1, Refreshed::Missing), (2, Refreshed::Failed), (3, Refreshed::Failed), (4, Refreshed::Failed)] {
        *state.lock().unwrap() = 0;
        assert_eq!(news.refresh(&client).await, Refreshed::Here);
        assert!(news.coverage(&client, 0).await.is_some());
        *state.lock().unwrap() = answer;
        assert_eq!(news.refresh(&client).await, outcome);
        assert!(news.coverage(&client, 0).await.is_none(), "what was held is not used past a round that failed");
    }
}
