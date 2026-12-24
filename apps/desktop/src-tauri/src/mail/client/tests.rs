use super::*;
use crate::mail::fake_mailbox::{FakeMailbox, TestBox};
use crate::mail::test_server::{Reply, TestServer};
use crate::transport::{Isolation, TransportConfig};

/// No pacing: tests that do not measure it do not wait.
const NO_PACE: ClientConfig = ClientConfig {
    busy_retries: 3,
    busy_max_wait: Duration::from_secs(5),
    pace: Duration::ZERO,
    pace_jitter: Duration::ZERO,
};

fn client_with(server: &TestServer, config: ClientConfig) -> MailboxClient {
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    MailboxClient::new(transport, server.base.clone(), config)
}

fn client_for(server: &TestServer) -> MailboxClient {
    client_with(server, NO_PACE)
}

fn signed_targets(server: &TestServer) -> Vec<String> {
    server.requests().into_iter().filter(|r| r.target != TIME_PATH).map(|r| r.target).collect()
}

fn nonces(server: &TestServer) -> Vec<String> {
    server.requests().iter().filter_map(|r| r.header("nightmail-nonce").map(str::to_owned)).collect()
}

async fn open<'a>(client: &MailboxClient, tb: &'a TestBox) -> Session<'a> {
    client.open_session(&tb.addr_key, &tb.auth_seed).await.unwrap()
}

fn listed(id: &str) -> ListedMessage {
    ListedMessage { id: id.to_owned(), size: 4096, received_at: 0, read: None, origin: None }
}

#[tokio::test]
async fn lists_and_downloads_signing_with_server_time() {
    let (fake, server, tb) = FakeMailbox::with_box(3600).await;
    let id = fake.deliver(&tb, b"Subject: hola\r\n\r\nx");
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    let page = client.list(&mut session, 0).await.unwrap();
    assert_eq!((page.next, page.messages[0].id.as_str(), page.messages[0].size), (1, id.as_str(), 4096));
    let envelope = client.download(&mut session, &page.messages[0]).await.unwrap();
    assert_eq!(envelope, fake.envelope(&id));
    assert_eq!(signed_targets(&server), [list_path(&tb.addr_key, 0), message_path(&tb.addr_key, &id)]);
    assert_eq!(server.requests()[0].target, TIME_PATH, "the time is fetched before signing");
    assert_eq!(server.connection_count(), server.requests().len(), "one connection per request");
}

#[tokio::test]
async fn every_session_asks_its_own_server_time() {
    let (fake, server, a) = FakeMailbox::with_box(0).await;
    let b = TestBox::new(2);
    fake.add_box(&b);
    let client = client_for(&server);
    for tb in [&a, &b] {
        let mut session = open(&client, tb).await;
        client.list(&mut session, 0).await.unwrap();
    }
    let targets: Vec<_> = server.requests().into_iter().map(|r| r.target).collect();
    let (la, lb) = (list_path(&a.addr_key, 0), list_path(&b.addr_key, 0));
    assert_eq!(targets, [TIME_PATH, &la, TIME_PATH, &lb]);
}

#[tokio::test]
async fn rejected_request_is_retried_once_with_the_date_of_the_rejection() {
    let (fake, server, tb) = FakeMailbox::with_box(-7200).await;
    fake.set(|s| s.time_lie = -500);
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    assert!(client.list(&mut session, 0).await.unwrap().messages.is_empty());
    let nonces = nonces(&server);
    assert_eq!(signed_targets(&server).len(), 2);
    assert_ne!(nonces[0], nonces[1]);
    client.list(&mut session, 0).await.unwrap();
    assert_eq!(signed_targets(&server).len(), 3, "the session now signs with the corrected time");
}

#[tokio::test]
async fn rejection_without_date_asks_the_time_again() {
    let (fake, server, tb) = FakeMailbox::with_box(0).await;
    fake.set(|s| (s.reject_next, s.omit_date) = (1, true));
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    client.list(&mut session, 0).await.unwrap();
    let targets: Vec<_> = server.requests().into_iter().map(|r| r.target).collect();
    let list = list_path(&tb.addr_key, 0);
    assert_eq!(targets, [TIME_PATH, &list, TIME_PATH, &list]);
}

#[tokio::test]
async fn second_rejection_is_not_retried() {
    let (fake, server, tb) = FakeMailbox::with_box(0).await;
    fake.set(|s| s.reject_next = 5);
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    let result = client.list(&mut session, 0).await;
    assert_eq!((result, signed_targets(&server).len()), (Err(MailError::Unauthorized), 2));
}

#[tokio::test]
async fn requests_of_a_session_keep_the_pace() {
    let (_fake, server, tb) = FakeMailbox::with_box(0).await;
    let pace = Duration::from_millis(150);
    let client = client_with(&server, ClientConfig { pace, pace_jitter: Duration::from_millis(50), ..NO_PACE });
    let mut session = open(&client, &tb).await;
    let started = Instant::now();
    for _ in 0..4 {
        client.list(&mut session, 0).await.unwrap();
    }
    assert!(started.elapsed() >= pace * 3);
}

#[tokio::test]
async fn short_busy_is_waited_for_and_retried() {
    let (fake, server, tb) = FakeMailbox::with_box(0).await;
    let id = fake.deliver(&tb, b"x");
    fake.set(|s| s.busy_next = 1);
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    let started = Instant::now();
    assert!(client.download(&mut session, &listed(&id)).await.is_ok());
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(signed_targets(&server).len(), 2);
}

#[tokio::test]
async fn busy_beyond_the_policy_is_returned() {
    let (fake, server, tb) = FakeMailbox::with_box(0).await;
    fake.set(|s| (s.busy_next, s.retry_after) = (1, 60));
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    assert_eq!(client.list(&mut session, 0).await, Err(MailError::Busy { retry_after: 60 }));
    fake.set(|s| (s.busy_next, s.retry_after) = (2, 1));
    let client = client_with(&server, ClientConfig { busy_retries: 1, ..NO_PACE });
    assert_eq!(client.list(&mut session, 0).await, Err(MailError::Busy { retry_after: 1 }));
}

#[tokio::test]
async fn download_limit_is_the_listed_bucket() {
    let (fake, server, tb) = FakeMailbox::with_box(0).await;
    let id = fake.deliver(&tb, &[b'x'; 5000]);
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    let too_large = Err(MailError::Transport(TransportError::TooLarge));
    assert_eq!(client.download(&mut session, &listed(&id)).await, too_large);
    let bucket = ListedMessage { size: 8192, ..listed(&id) };
    assert_eq!(client.download(&mut session, &bucket).await.unwrap().len(), 8192 + 62);
}

#[tokio::test]
async fn statuses_without_retry() {
    let (fake, server, tb) = FakeMailbox::with_box(0).await;
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    assert_eq!(client.download(&mut session, &listed(&"0".repeat(32))).await, Err(MailError::NotFound));
    fake.set(|s| s.fail_next = 1);
    assert_eq!(client.list(&mut session, 0).await, Err(MailError::Protocol));
}

#[tokio::test]
async fn invalid_inputs_never_reach_the_network() {
    let (_fake, server, tb) = FakeMailbox::with_box(0).await;
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    assert_eq!(client.download(&mut session, &listed("../../time")).await, Err(MailError::Protocol));
    assert_eq!(client.list(&mut session, MAX_CURSOR + 1).await, Err(MailError::Protocol));
    assert_eq!(server.requests().len(), 1, "only the time");
}

#[tokio::test]
async fn bad_time_replies_are_protocol_errors() {
    for reply in [
        Reply::new(200).body("{\"time\":\"ayer\"}"),
        Reply::new(200).body(format!("{{\"time\":{}}}", MAX_TIMESTAMP + 1)),
        Reply::new(503),
    ] {
        let server = TestServer::start(move |_| reply.clone()).await;
        assert_eq!(client_for(&server).server_time(Isolation::Fresh).await, Err(MailError::Protocol));
    }
}

#[test]
fn page_validation() {
    let id = "ab".repeat(16);
    let page = |messages: &str, next: u64| format!("{{\"messages\":[{messages}],\"next\":{next}}}");
    let entry = |id: &str, size: u64, at: i64| format!("{{\"id\":\"{id}\",\"size\":{size},\"receivedAt\":{at}}}");
    let good = entry(&id, 4096, 3600);
    assert!(parse_page(page(&good, 6).as_bytes(), 5).is_ok());
    assert!(parse_page(page(&entry(&id, 1 << 25, 0), 6).as_bytes(), 5).is_ok());
    assert!(parse_page(page("", 5).as_bytes(), 5).is_ok());
    let full = vec![good.clone(); MAX_PAGE_ENTRIES].join(",");
    assert!(parse_page(page(&full, 1005).as_bytes(), 5).is_ok());
    for (body, since) in [
        (page(&good, 5), 5),
        (page("", 6), 5),
        (page("", 4), 5),
        (page(&entry("AB", 4096, 0), 6), 5),
        (page(&entry(&id.to_uppercase(), 4096, 0), 6), 5),
        (page(&good, MAX_CURSOR + 1), 5),
        (page(&entry(&id, 4097, 0), 6), 5),
        (page(&entry(&id, 2048, 0), 6), 5),
        (page(&entry(&id, 1 << 26, 0), 6), 5),
        (page(&entry(&id, 4096, -1), 6), 5),
        (page(&entry(&id, 4096, 1 << 53), 6), 5),
        (page(&format!("{full},{good}"), 2000), 5),
        ("no es json".to_owned(), 0),
    ] {
        assert_eq!(
            parse_page(body.as_bytes(), since),
            Err(MailError::Protocol),
            "{since} {}",
            &body[..80.min(body.len())]
        );
    }
}

/// Against the real server (devnet): `NIGHTMAIL_MAILBOX_URL=http://127.0.0.1:8787 cargo test -- --ignored real_server`.
/// Server time and the signature of a nonexistent address: the server cannot tell it from a bad signature, so it
/// must answer 401 twice (with the `Date` retry) and nothing more.
#[tokio::test]
#[ignore = "needs the devnet server running"]
async fn real_server_time_and_rejection_of_an_unknown_address() {
    let url = std::env::var("NIGHTMAIL_MAILBOX_URL").unwrap_or_else(|_| "http://127.0.0.1:8787".into());
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = MailboxClient::new(transport, BaseUrl::parse(&url).unwrap(), ClientConfig::default());
    let tb = TestBox::new(0xee);
    let mut session = open(&client, &tb).await;
    assert!(session.clock.server_time.abs_diff(local_now() as u64) < 24 * 3600);
    assert_eq!(client.list(&mut session, 0).await, Err(MailError::Unauthorized));
}

#[test]
fn message_ids() {
    assert!(is_message_id(&"0123456789abcdef".repeat(2)));
    assert!(!is_message_id(&"0".repeat(31)));
    assert!(!is_message_id(&format!("{}g", "0".repeat(31))));
}

#[test]
fn errors_have_fixed_messages() {
    let all = [
        (MailError::Transport(TransportError::Timeout), "the server did not answer in time"),
        (MailError::Unauthorized, "the mailbox server rejected the request"),
        (MailError::Busy { retry_after: 3 }, "the mailbox server is busy"),
        (MailError::NotFound, "message not found"),
        (MailError::Protocol, "invalid mailbox server response"),
        (MailError::Store, "local store error"),
    ];
    for (error, text) in all {
        assert_eq!(error.to_string(), text);
    }
}

#[tokio::test]
async fn read_marks_go_signed_as_a_post_and_the_list_then_carries_them() {
    let (fake, server, tb) = FakeMailbox::with_box(0).await;
    let ids: Vec<String> = (0..3).map(|i| fake.deliver(&tb, format!("Subject: {i}\r\n\r\nx").as_bytes())).collect();
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    let before = client.list(&mut session, 0).await.unwrap();
    assert!(before.messages.iter().all(|m| m.read.is_none()), "never marked: nothing said");
    client.set_read(&mut session, &ids[..2], &ids[2..]).await.unwrap();
    let path = read_marks_path(&tb.addr_key, &ids[..2], &ids[2..]);
    assert_eq!(path, format!("/v1/box/{}/flags?read={}{}&unread={}", hex::encode(tb.addr_key), ids[0], ids[1], ids[2]));
    let post = server.requests().into_iter().find(|r| r.target == path).unwrap();
    assert_eq!(post.method, "POST");
    let after = client.list(&mut session, 0).await.unwrap();
    assert_eq!(after.messages.iter().map(|m| m.read).collect::<Vec<_>>(), [Some(true), Some(true), Some(false)]);
    client.set_read(&mut session, &[], &ids[..1]).await.unwrap();
    assert_eq!(fake.read_requests().last().unwrap(), &format!("/v1/box/{}/flags?unread={}", hex::encode(tb.addr_key), ids[0]));
}

#[tokio::test]
async fn bad_read_marks_never_reach_the_network() {
    let (_fake, server, tb) = FakeMailbox::with_box(0).await;
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    let id = "ab".repeat(16);
    let many: Vec<String> = (0..=MAX_READ_MARKS).map(|i| format!("{i:032x}")).collect();
    for (read, unread) in [
        (vec![], vec![]),
        (vec![id.clone()], vec![id.clone()]),
        (vec![id.to_uppercase()], vec![]),
        (many.clone(), vec![]),
    ] {
        assert_eq!(client.set_read(&mut session, &read, &unread).await, Err(MailError::Protocol));
    }
    assert!(signed_targets(&server).is_empty());
    assert_eq!(MAX_READ_MARKS, 60);
    let longest = read_marks_path(&tb.addr_key, &many[..30], &many[30..60]);
    assert!(longest.len() <= 2048, "the longest path can still be signed");
}

#[tokio::test]
async fn deletes_go_signed_as_a_post_and_bad_ones_never_reach_the_network() {
    let (fake, server, tb) = FakeMailbox::with_box(0).await;
    let ids: Vec<String> = (0..3).map(|i| fake.deliver(&tb, format!("Subject: {i}\r\n\r\nx").as_bytes())).collect();
    let client = client_for(&server);
    let mut session = open(&client, &tb).await;
    let id = "ab".repeat(16);
    let many: Vec<String> = (0..=MAX_DELETES).map(|i| format!("{i:032x}")).collect();
    for bad in [vec![], vec![id.clone(), id.clone()], vec![id.to_uppercase()], many.clone()] {
        assert_eq!(client.delete(&mut session, &bad).await, Err(MailError::Protocol));
    }
    assert!(signed_targets(&server).is_empty());
    assert_eq!(MAX_DELETES, 60);
    assert!(delete_path(&tb.addr_key, &many[..60]).len() <= 2048, "the longest path can still be signed");
    client.delete(&mut session, &[ids[0].clone(), id]).await.unwrap();
    let path = format!("/v1/box/{}/delete?ids={}{}", hex::encode(tb.addr_key), ids[0], "ab".repeat(16));
    let post = server.requests().into_iter().find(|r| r.target == path).unwrap();
    assert_eq!(post.method, "POST");
    let listed = client.list(&mut session, 0).await.unwrap();
    assert_eq!(listed.messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), [&ids[1], &ids[2]]);
    assert_eq!(listed.next, 3, "a deleted position is never used again");
    fake.set(|s| s.no_deletes = true);
    assert_eq!(client.delete(&mut session, &ids[1..2]).await, Err(MailError::NotFound), "a server without deletes");
}

// --- Proof of work on delivery ---

mod pow {
    use super::*;
    use crate::pow::header_pays;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SEED: &str = "5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a";

    fn challenge(effort: u32) -> String {
        serde_json::json!({ "v": 1, "seed": SEED, "effort": effort, "ttlS": 600 }).to_string()
    }

    fn required(effort: u32) -> Reply {
        Reply::new(428).body(format!(r#"{{"error":"pow_required","pow":{}}}"#, challenge(effort)))
    }

    /// A server whose `GET /v1/pow` answers `query` and whose delivery takes only a header that pays `effort`
    /// (none needed at 0); every delivery answers 428 the first `refuse` times whatever it brings.
    fn handler(query: Reply, effort: u32, refuse: usize) -> impl Fn(&crate::mail::test_server::Request) -> Reply {
        let seen = AtomicUsize::new(0);
        move |r| {
            if r.target == POW_PATH {
                return query.clone();
            }
            if seen.fetch_add(1, Ordering::SeqCst) < refuse {
                return required(effort.max(1));
            }
            let paid = effort == 0 || r.header("nightmail-pow").is_some_and(|h| header_pays(h, SEED, effort));
            if paid { Reply::new(200).body(r#"{"status":"delivered"}"#) } else { required(effort) }
        }
    }

    fn deliveries(server: &TestServer) -> Vec<crate::mail::test_server::Request> {
        server.requests().into_iter().filter(|r| r.target != POW_PATH).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_asked_one_query_then_the_delivery_without_a_header() {
        let server = TestServer::start(handler(Reply::new(200).body(r#"{"pow":null}"#), 0, 0)).await;
        let answer = client_for(&server).deliver(&[1; 32], vec![7; 10]).await.unwrap();
        assert_eq!(answer.status, 200);
        let requests = server.requests();
        assert_eq!(requests.iter().map(|r| (r.method.as_str(), r.target == POW_PATH)).collect::<Vec<_>>(), [
            ("GET", true),
            ("POST", false)
        ]);
        assert_eq!(requests[1].header("nightmail-pow"), None);
        assert_eq!(requests[0].header("nightmail-pow"), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_older_server_without_the_query_is_delivered_to_as_before() {
        let server = TestServer::start(handler(Reply::new(404).body(r#"{"error":"not_found"}"#), 0, 0)).await;
        assert_eq!(client_for(&server).deliver(&[1; 32], vec![7; 10]).await.unwrap().status, 200);
        assert_eq!(deliveries(&server).len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn work_asked_by_the_query_is_done_before_sending_once() {
        let server = TestServer::start(handler(Reply::new(200).body(format!(r#"{{"pow":{}}}"#, challenge(4))), 4, 0)).await;
        assert_eq!(client_for(&server).deliver(&[1; 32], vec![7; 10]).await.unwrap().status, 200);
        let sent = deliveries(&server);
        assert_eq!(sent.len(), 1, "no 428 needed");
        assert!(header_pays(sent[0].header("nightmail-pow").unwrap(), SEED, 4));
        assert_eq!(sent[0].body, vec![7; 10]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_428_all_the_same_is_paid_and_the_same_envelope_sent_again() {
        let server = TestServer::start(handler(Reply::new(200).body(r#"{"pow":null}"#), 2, 1)).await;
        assert_eq!(client_for(&server).deliver(&[1; 32], vec![9; 20]).await.unwrap().status, 200);
        let sent = deliveries(&server);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].header("nightmail-pow"), None);
        assert!(header_pays(sent[1].header("nightmail-pow").unwrap(), SEED, 2));
        assert_eq!(sent[0].body, sent[1].body);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn more_challenges_than_the_budget_or_too_much_work_is_busy_for_later() {
        // Every delivery gets a 428: two are paid, the third is not.
        let server = TestServer::start(handler(Reply::new(200).body(r#"{"pow":null}"#), 1, usize::MAX)).await;
        let answer = client_for(&server).deliver(&[1; 32], vec![7; 10]).await.unwrap();
        assert_eq!((answer.status, answer.retry_after), (429, Some(crate::pow::BUSY_RETRY_S)));
        assert_eq!(deliveries(&server).len(), 3);
        let state = crate::mail::send::outcome(Ok(answer)).0;
        assert_eq!(state, crate::store::SentState::Failed(crate::store::SendFailure::RateLimited));

        let too_much = format!(r#"{{"pow":{}}}"#, challenge(crate::pow::MAX_EFFORT + 1));
        let server = TestServer::start(handler(Reply::new(200).body(too_much), 0, 0)).await;
        let answer = client_for(&server).deliver(&[1; 32], vec![7; 10]).await.unwrap();
        assert_eq!((answer.status, answer.retry_after), (429, Some(crate::pow::BUSY_RETRY_S)), "more than the app does");
        assert!(deliveries(&server).is_empty(), "nothing sent");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn with_a_stamp_no_work_is_asked_for_first_and_the_stamp_goes_in_its_header() {
        let query = Reply::new(200).body(format!(r#"{{"pow":{}}}"#, challenge(4)));
        let server = TestServer::start(handler(query.clone(), 0, 0)).await;
        let stamp = crate::stamp::Stamp::new(0, 20_000, 0, ("aa".into(), 1), &[1, 2, 3], zeroize::Zeroizing::new([9; 32]));
        let answer = client_for(&server).deliver_stamped(&[1; 32], vec![7; 10].into(), Some(&stamp)).await.unwrap();
        assert_eq!(answer.status, 200);
        let requests = server.requests();
        assert_eq!(requests.len(), 1, "no GET /v1/pow");
        assert_eq!(requests[0].header("nightmail-stamp"), Some("AQID"));
        assert_eq!(requests[0].header("nightmail-pow"), None);

        // A server that ignores it and wants the work all the same gets it, with the stamp still there.
        let server = TestServer::start(handler(query, 2, 1)).await;
        let answer = client_for(&server).deliver_stamped(&[1; 32], vec![7; 10].into(), Some(&stamp)).await.unwrap();
        assert_eq!(answer.status, 200);
        let sent = deliveries(&server);
        assert_eq!(sent.len(), 2);
        assert!(sent.iter().all(|r| r.header("nightmail-stamp") == Some("AQID")));
        assert!(header_pays(sent[1].header("nightmail-pow").unwrap(), SEED, 2));
        // Without one, nothing of the kind.
        let server = TestServer::start(handler(Reply::new(200).body(r#"{"pow":null}"#), 0, 0)).await;
        client_for(&server).deliver(&[1; 32], vec![7; 10]).await.unwrap();
        assert!(server.requests().iter().all(|r| r.header("nightmail-stamp").is_none()));
    }
}

// --- Proof of work on reads past the server's free cap ---

mod read_pow {
    use super::*;
    use crate::mail::test_server::Request;
    use crate::pow::{MAX_EFFORT, header_pays};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SEED: &str = "6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b6b";

    fn required(effort: u32, ttl: u64) -> Reply {
        let pow = serde_json::json!({ "v": 1, "seed": SEED, "effort": effort, "ttlS": ttl });
        Reply::new(428).body(serde_json::json!({ "error": "pow_required", "pow": pow }).to_string())
    }

    /// Answers `/v1/time`; anything else answers 428 (`effort`, `ttl`) until a request brings a header that pays it,
    /// then `ok`. Every request but the time is counted.
    fn handler(effort: u32, ttl: u64, ok: Reply) -> impl Fn(&Request) -> Reply {
        move |r| {
            if r.target == TIME_PATH {
                return Reply::new(200).body(r#"{"time":1700000000}"#);
            }
            match r.header("nightmail-pow") {
                Some(header) if header_pays(header, SEED, effort) => ok.clone(),
                _ => required(effort, ttl),
            }
        }
    }

    /// Solves are one at a time in the whole test process, and other tests hold the turn for seconds (a long solve,
    /// the time limit below): a read that must be paid waits for it within a budget that cannot run out here.
    const ROOMY: Duration = Duration::from_secs(120);

    /// A read's budget for the time limit: short, so it holds the turn of the others only briefly.
    const SHORT: Duration = Duration::from_secs(1);

    fn paying(server: &TestServer) -> MailboxClient {
        client_for(server).with_read_budget(ROOMY)
    }

    fn reads(server: &TestServer) -> Vec<Request> {
        server.requests().into_iter().filter(|r| r.target != TIME_PATH).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_428_on_an_unsigned_read_is_paid_and_the_read_sent_again() {
        let record = vec![5u8; crate::boxes::RECORD_LENGTH];
        let server = TestServer::start(handler(2, 600, Reply::new(200).body(record.clone()))).await;
        let client = paying(&server);
        assert_eq!(client.box_read_now(&[3; 32]).await, Ok(BoxAnswer::Record(record)));
        let sent = reads(&server);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].header("nightmail-pow"), None, "nothing asked first: the read is free while it can be");
        assert!(header_pays(sent[1].header("nightmail-pow").unwrap(), SEED, 2));
        assert_eq!(sent[0].target, sent[1].target);

        // The same for the reads on a circuit of their own: the bulletin (404 here: a server without it), the news,
        // a group of keys, the conversation list and a piece of a parcel.
        let server = TestServer::start(handler(1, 600, Reply::new(404))).await;
        let client = paying(&server);
        assert_eq!(client.bulletin(false).await, Ok(None));
        assert_eq!(client.box_news(None).await, Ok(None));
        assert_eq!(client.kem_group("bits=1&prefix=00").await, Ok(KemGroupAnswer::NoService));
        assert_eq!(client.list_read(&[4; 32]).await, Ok(None));
        assert_eq!(client.parcel_get(&[5; 32], 4096).await, Ok(PieceAnswer::Absent));
        // And for a removal.
        assert_eq!(client.box_collect_now(&[6; 32], &[7; 32]).await, Ok(true));
        let sent = reads(&server);
        assert_eq!(sent.len(), 12, "each one twice: {:?}", sent.iter().map(|r| &r.target).collect::<Vec<_>>());
        let repeated = |pair: &[Request]| pair[0].target == pair[1].target && pair[1].header("nightmail-pow").is_some();
        assert!(sent.chunks(2).all(repeated));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_428_on_a_signed_request_is_paid_and_signed_again_with_a_fresh_nonce() {
        let page = Reply::new(200).body(r#"{"messages":[],"next":0}"#);
        let server = TestServer::start(handler(2, 600, page)).await;
        let client = paying(&server);
        let tb = TestBox::new(1);
        let mut session = open(&client, &tb).await;
        let page = client.list(&mut session, 0).await.unwrap();
        assert!(page.messages.is_empty());
        let sent = reads(&server);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].target, list_path(&tb.addr_key, 0));
        assert_eq!(sent[0].target, sent[1].target);
        assert!(header_pays(sent[1].header("nightmail-pow").unwrap(), SEED, 2));
        let nonces = nonces(&server);
        assert_eq!(nonces.len(), 2);
        assert_ne!(nonces[0], nonces[1], "a signed request is never repeated as it was");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_429_on_a_read_is_still_busy() {
        let busy = Reply::new(429).header("Retry-After", "60").body(r#"{"error":"rate_limited"}"#);
        let seen = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&seen);
        let server = TestServer::start(move |r: &Request| {
            if r.target == TIME_PATH {
                return Reply::new(200).body(r#"{"time":1700000000}"#);
            }
            count.fetch_add(1, Ordering::SeqCst);
            busy.clone()
        })
        .await;
        let client = client_for(&server);
        assert_eq!(client.box_read_now(&[3; 32]).await, Err(MailError::Busy { retry_after: 60 }));
        assert_eq!(client.bulletin(true).await.unwrap_err(), MailError::Busy { retry_after: 60 });
        let tb = TestBox::new(1);
        let mut session = open(&client, &tb).await;
        assert_eq!(client.list(&mut session, 0).await, Err(MailError::Busy { retry_after: 60 }));
        assert_eq!(seen.load(Ordering::SeqCst), 3, "asked once each, no work done");
        assert!(server.requests().iter().all(|r| r.header("nightmail-pow").is_none()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_read_whose_work_is_not_done_in_time_is_skipped_as_before() {
        // A challenge that expires before it could be solved (less than the margin): skipped at once.
        let server = TestServer::start(handler(1, 5, Reply::new(200))).await;
        let client = client_for(&server);
        assert_eq!(client.box_read_now(&[3; 32]).await, Err(MailError::Protocol));
        assert_eq!(reads(&server).len(), 1, "not asked again without the work");

        // Work far longer than a read may spend: given up within its budget, never sent again.
        let server = TestServer::start(handler(MAX_EFFORT, 600, Reply::new(200))).await;
        let client = client_for(&server).with_read_budget(SHORT);
        let started = Instant::now();
        assert_eq!(client.list_read(&[4; 32]).await, Err(MailError::Protocol));
        let took = started.elapsed();
        let within = SHORT - Duration::from_millis(100)..SHORT + Duration::from_secs(3);
        assert!(within.contains(&took), "{took:?}");
        assert_eq!(reads(&server).len(), 1);
    }

    /// A server that asks each read another effort could tell them apart by it, and time this computer:
    /// within a round of the last effort asked for a kind of read, only that same effort is paid.
    #[test]
    fn another_effort_than_a_moment_ago_is_not_paid_for_the_same_kind_of_read() {
        let asked = AskedWork::default();
        assert!(asked.takes("box", 64));
        assert!(asked.takes("box", 64));
        assert!(!asked.takes("box", 256), "another one, right after");
        assert!(asked.takes("box", 64), "the one held to is still paid");
        assert!(asked.takes("box news", 256), "each kind of read has its own level on the server");
        // Long enough after, the level may have changed.
        let before = Instant::now().checked_sub(SAME_WORK_FOR + Duration::from_secs(1)).unwrap();
        asked.0.lock().unwrap().insert("box", (64, before));
        assert!(asked.takes("box", 256));
        assert!(!asked.takes("box", 64));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_read_asked_another_effort_is_skipped_and_a_paid_one_waits_before_it_goes_again() {
        let record = vec![5u8; crate::boxes::RECORD_LENGTH];
        let (odd, body) = (hex::encode([2u8; 32]), record.clone());
        // The box `odd` is asked more work than the others.
        let server = TestServer::start(move |r: &Request| {
            let effort = if r.target.ends_with(&odd) { 2 } else { 1 };
            match r.header("nightmail-pow") {
                Some(header) if header_pays(header, SEED, effort) => Reply::new(200).body(body.clone()),
                _ => required(effort, 600),
            }
        })
        .await;
        let client = paying(&server);
        assert_eq!(client.box_read_now(&[1; 32]).await, Ok(BoxAnswer::Record(record.clone())));
        assert_eq!(client.box_read_now(&[2; 32]).await, Err(MailError::Protocol), "its 428 stands");
        assert_eq!(client.box_read_now(&[3; 32]).await, Ok(BoxAnswer::Record(record.clone())));
        let sent = reads(&server);
        let of = |id: u8| sent.iter().filter(|r| r.target.ends_with(&hex::encode([id; 32]))).count();
        assert_eq!((of(1), of(2), of(3)), (2, 1, 2), "the odd one is asked once and never paid");

        // Each paid read waits a moment of its own before it goes again: not right when its solve ends.
        let slow = client_for(&server).with_read_budget(ROOMY).with_read_paid_wait(Duration::from_millis(500));
        let started = Instant::now();
        for id in 10..16u8 {
            assert_eq!(slow.box_read_now(&[id; 32]).await, Ok(BoxAnswer::Record(record.clone())));
        }
        // Six waits drawn in 0 to 500 ms: all of them next to nothing is one chance in many millions.
        assert!(started.elapsed() >= Duration::from_millis(100), "{:?}", started.elapsed());
    }

    /// The server asks work of every box written without a stamp, every list and every start of a pack: it is asked
    /// for first (`GET /v1/boxes/pow`) and the body goes once, with it. A chunk of a pack pays a `428` if one comes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_write_without_a_stamp_asks_for_its_work_first_and_goes_once() {
        let server = TestServer::start(move |r: &Request| {
            if r.target == "/v1/boxes/pow" {
                let pow = serde_json::json!({ "v": 1, "seed": SEED, "effort": 1, "ttlS": 600 });
                return Reply::new(200).body(serde_json::json!({ "pow": pow }).to_string());
            }
            match r.header("nightmail-pow") {
                Some(header) if header_pays(header, SEED, 1) => Reply::new(200).body(r#"{"status":"stored"}"#),
                _ => required(1, 600),
            }
        })
        .await;
        let client = paying(&server);
        let record = bytes::Bytes::from(vec![5u8; crate::boxes::RECORD_LENGTH]);
        assert_eq!(client.box_write_now(&[1; 32], record.clone(), None).await.unwrap().status, 200);
        assert_eq!(client.box_write_readable_now(&[2; 32], record.clone()).await.unwrap().status, 200);
        assert_eq!(client.list_write(&[3; 32], vec![7; 64]).await.unwrap().status, 200);
        assert_eq!(client.pack_op(&[4; 32], PackOp::Begin, vec![8; 64]).await.unwrap().status, 200);
        let sent = server.requests();
        assert_eq!(sent.len(), 8, "{:?}", sent.iter().map(|r| &r.target).collect::<Vec<_>>());
        for pair in sent.chunks(2) {
            assert_eq!((pair[0].method.as_str(), pair[0].target.as_str()), ("GET", "/v1/boxes/pow"));
            assert_eq!(pair[1].method, "POST");
            assert!(header_pays(pair[1].header("nightmail-pow").unwrap(), SEED, 1));
        }
        // A chunk: nothing asked first, and a 428 paid.
        let circuit = client.pack_circuit();
        let put = client.pack_put(&circuit, &[4; 32], "00ff", 0, record).await.unwrap();
        assert_eq!(put.status, 200);
        let sent = server.requests().split_off(8);
        assert_eq!(sent.len(), 2);
        assert!(sent[0].header("nightmail-pow").is_none() && sent[1].header("nightmail-pow").is_some());
    }
}
