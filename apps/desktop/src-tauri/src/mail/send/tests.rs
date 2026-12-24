use std::collections::VecDeque;
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::mail::client::ClientConfig;
use crate::mail::directory::{LocalPart, parse_address};
use crate::mail::e2e::{ReceivedMail, SenderRecord, open_mail_envelope};
use crate::mail::fake_mailbox::TestBox;
use crate::mail::privacy::PrivacyMode;
use crate::mail::test_server::{Length, Reply, Request, TestServer};
use crate::store::{SentFilter, SlotKind, StoreScope};
use crate::transport::{Transport, TransportConfig, USER_AGENT};

const DOMAIN: &str = "nightmail.local";
const ALICE: &str = "alice@nightmail.local";
const BOB: &str = "bob@nightmail.local";
const CAROL: &str = "carol@nightmail.local";
/// Far from the local clock, so a mail dated with the local clock would show.
const SERVER_TIME: u64 = 1_900_000_000;

const NO_PACE: ClientConfig = ClientConfig {
    busy_retries: 0,
    busy_max_wait: Duration::ZERO,
    pace: Duration::ZERO,
    pace_jitter: Duration::ZERO,
};

/// Our keys and a registry with Bob and Carol. `fail` makes every lookup answer that error.
struct Ctx {
    alice: TestBox,
    bob: TestBox,
    carol: TestBox,
    fail: Mutex<Option<DirectoryError>>,
}

impl Ctx {
    fn bob(&self) -> Recipient {
        self.bob.recipient(BOB)
    }

    fn fail_with(&self, error: Option<DirectoryError>) {
        *self.fail.lock().unwrap() = error;
    }
}

impl SendContext for Ctx {
    fn auth_seed(&self, address: &Address) -> Option<Zeroizing<[u8; 32]>> {
        (address.addr_key == self.alice.addr_key).then(|| Zeroizing::new(self.alice.auth_seed))
    }

    async fn resolve_recipient(&self, text: &str) -> std::result::Result<Recipient, DirectoryError> {
        if let Some(error) = *self.fail.lock().unwrap() {
            return Err(error);
        }
        match parse_address(text, DOMAIN)? {
            LocalPart::Mailbox(name) if name == "bob" => Ok(self.bob()),
            LocalPart::Mailbox(name) if name == "carol" => Ok(self.carol.recipient(CAROL)),
            _ => Err(DirectoryError::NotFound),
        }
    }
}

/// What the fake server answers: `/v1/time` (`None`: 500) and the next deliveries (then `200`). It records the stored
/// states it sees while each delivery arrives.
struct Script {
    time: Option<u64>,
    deliveries: VecDeque<Reply>,
    states_seen: Vec<Vec<SentState>>,
    /// How long each delivery takes to be answered.
    delay: Duration,
    /// While the next delivery is under way this many seconds go by on the test's clock (`client::clock_ahead`; the server
    /// answers on the test's own thread).
    meanwhile: i64,
    /// The X-Wing keys the server hands out (`GET /v1/kem`), and what it answers instead to the next requests for them.
    kem: std::collections::HashMap<[u8; 32], Vec<u8>>,
    kem_next: VecDeque<Reply>,
}

struct Fixture {
    _dir: TempDir,
    store: Arc<LocalStore>,
    server: TestServer,
    script: Arc<Mutex<Script>>,
    outbox: Outbox,
    privacy: Arc<Privacy>,
    ctx: Ctx,
}

fn alice_address(alice: &TestBox) -> Address {
    Address {
        addr_key: alice.addr_key,
        kind: SlotKind::Mailbox,
        n: 0,
        j: 0,
        display: ALICE.into(),
        name: Some("alice".into()),
        created_at: 1,
    }
}

fn delivered() -> Reply {
    Reply::new(200).header("Content-Type", "application/json").body(r#"{"status":"delivered"}"#)
}

fn answer(script: &Mutex<Script>, store: &LocalStore, request: &Request) -> Reply {
    // Before each delivery the client asks whether work is needed: not here (`mail::client` tests the work).
    if request.target == "/v1/pow" {
        return Reply::new(200).body(r#"{"pow":null}"#);
    }
    if request.target.starts_with("/v1/kem") {
        let mut script = script.lock().unwrap();
        if let Some(reply) = script.kem_next.pop_front() {
            return reply;
        }
        return crate::mail::fake_mailbox::kem_reply(&mut script.kem, request).unwrap_or_else(|| Reply::new(404));
    }
    if request.target != "/v1/time" {
        let delay = script.lock().unwrap().delay;
        std::thread::sleep(delay);
        let meanwhile = std::mem::take(&mut script.lock().unwrap().meanwhile);
        crate::mail::client::clock_ahead(meanwhile);
    }
    let mut script = script.lock().unwrap();
    if request.target == "/v1/time" {
        return match script.time {
            // A cookie the client must never send back.
            Some(time) => Reply::new(200).header("Set-Cookie", "seen=1; Path=/").body(format!(r#"{{"time":{time}}}"#)),
            None => Reply::new(500),
        };
    }
    let states = store.list_sent(&SentFilter::default()).unwrap().iter().map(|m| m.state).collect();
    script.states_seen.push(states);
    script.deliveries.pop_front().unwrap_or_else(delivered)
}

async fn fixture_with(transport: TransportConfig) -> Fixture {
    fixture_keys(transport, true).await
}

/// `known`: the recipients' keys are already stored, as after a first mail to each, so nobody is asked for them.
/// Without it the server has them (`Script::kem`) and the store has none.
async fn fixture_keys(transport: TransportConfig, known: bool) -> Fixture {
    let dir = TempDir::new().unwrap();
    let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
    let store = Arc::new(LocalStore::open(&dir.path().join("db"), &[5; 32], &scope).unwrap());
    let ctx =
        Ctx { alice: TestBox::new(0xa1), bob: TestBox::new(0xb0), carol: TestBox::new(0xc0), fail: Mutex::new(None) };
    store.insert_address(&alice_address(&ctx.alice)).unwrap();
    let keys = [(ctx.bob.addr_key, ctx.bob.kem_public()), (ctx.carol.addr_key, ctx.carol.kem_public())];
    if known {
        store.keep_kem_keys(&keys).unwrap();
    }
    let script = Script {
        time: Some(SERVER_TIME),
        deliveries: VecDeque::new(),
        states_seen: Vec::new(),
        delay: Duration::ZERO,
        meanwhile: 0,
        kem: keys.into_iter().collect(),
        kem_next: VecDeque::new(),
    };
    let script = Arc::new(Mutex::new(script));
    let (seen_script, seen_store) = (script.clone(), store.clone());
    let server = TestServer::start(move |request| answer(&seen_script, &seen_store, request)).await;
    let transport = Arc::new(Transport::direct(&transport).unwrap());
    let privacy = Arc::new(Privacy::default());
    let client = MailboxClient::new(transport, server.base.clone(), NO_PACE);
    let outbox = Outbox::new(client, store.clone()).with_privacy(privacy.clone());
    Fixture { _dir: dir, store, server, script, outbox, privacy, ctx }
}

async fn fixture() -> Fixture {
    let config = TransportConfig {
        total_timeout: Duration::from_secs(10),
        connect_timeout: Duration::from_secs(5),
        ..TransportConfig::default()
    };
    fixture_with(config).await
}

impl Fixture {
    async fn send_to(&self, to: &str, subject: &str, body: &str) -> Result<i64> {
        self.outbox.send(&self.ctx, &self.ctx.alice.addr_key, &[to.to_owned()], subject, Zeroizing::new(body.to_owned()), None).await
    }

    async fn send(&self) -> i64 {
        self.send_to(" Bob@NightMail.local ", "Hola", "Hola, Bob.\r\nHasta luego.").await.unwrap()
    }

    fn answer_next(&self, reply: Reply) {
        self.script.lock().unwrap().deliveries.push_back(reply);
    }

    fn state(&self, id: i64) -> SentState {
        self.store.get_sent(id).unwrap().unwrap().summary.state
    }

    fn deliveries(&self) -> Vec<Request> {
        self.server.requests().into_iter().filter(|r| r.method == "POST").collect()
    }

    fn key_requests(&self) -> Vec<String> {
        self.server.requests().into_iter().filter(|r| r.target.starts_with("/v1/kem")).map(|r| r.target).collect()
    }

    fn time_requests(&self) -> usize {
        self.server.requests().iter().filter(|r| r.target == "/v1/time").count()
    }

    /// Opens a delivered envelope as Bob, with the registry's key for Alice.
    fn open_as_bob(&self, envelope: &[u8]) -> ReceivedMail {
        self.open_as(&self.ctx.bob, BOB, envelope)
    }

    fn open_as(&self, who: &TestBox, address: &str, envelope: &[u8]) -> ReceivedMail {
        let me = Party { addr_key: who.addr_key, address };
        let alice = (self.ctx.alice.addr_key, self.ctx.alice.auth_public());
        open_mail_envelope(&who.kem_seed, envelope, &me, |key, address| {
            Ok((*key == alice.0 && address == ALICE).then_some(alice.1).map_or(SenderRecord::Refused, SenderRecord::Key))
        })
        .unwrap()
    }

    fn assert_nothing_went_out(&self) {
        assert!(self.deliveries().is_empty(), "no delivery");
        assert_eq!(self.store.count_sent(None).unwrap(), 0, "nothing stored");
    }
}

#[tokio::test]
async fn sends_a_signed_sealed_mail_dated_by_the_server_and_marks_it_sent_after_200() {
    let f = fixture().await;
    let id = f.send().await;

    assert_eq!(f.state(id), SentState::Sent);
    let requests = f.server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!((requests[0].method.as_str(), requests[0].target.as_str()), ("GET", "/v1/time"));
    assert_eq!((requests[1].method.as_str(), requests[1].target.as_str()), ("GET", "/v1/pow"), "is work needed?");
    assert_eq!(requests[2].target, format!("/v1/box/{}/deliver", hex::encode(f.ctx.bob.addr_key)));
    assert_eq!(f.server.connection_count(), 3, "one connection per request");
    let delivery = &requests[2];
    assert_eq!(delivery.header("content-type"), Some("application/octet-stream"));
    assert_eq!(delivery.header("content-length"), Some(delivery.body.len().to_string().as_str()));

    let mail = f.open_as_bob(&delivery.body);
    assert!(mail.sender_verified(), "signed by Alice's auth key, for Bob");
    assert_eq!(mail.recipients.len(), 1);
    assert_eq!((mail.sender.address.as_str(), mail.recipients[0].address.as_str()), (ALICE, BOB));
    assert_eq!(mail.date, SERVER_TIME, "the server's time, not the local clock");
    assert_eq!((mail.subject.as_str(), mail.body.as_str()), ("Hola", "Hola, Bob.\r\nHasta luego."));

    let stored = f.store.get_sent(id).unwrap().unwrap();
    assert_eq!(stored.summary.message_id, mail.message_id);
    assert_eq!(stored.summary.sent_at, SERVER_TIME as i64);
    assert_eq!((stored.summary.from_addr.as_str(), stored.summary.to_addr.as_str()), (ALICE, BOB));
    assert_eq!(stored.summary.subject, "Hola");
    assert_eq!(stored.body.as_str(), "Hola, Bob.\r\nHasta luego.");
}

#[tokio::test]
async fn it_is_saved_as_queued_before_the_delivery_and_sent_only_after_200() {
    let f = fixture().await;
    let id = f.send().await;
    assert_eq!(f.script.lock().unwrap().states_seen, [vec![SentState::Queued]], "stored before going out");
    assert_eq!(f.state(id), SentState::Sent);

    f.answer_next(Reply::new(202));
    let other = f.send().await;
    assert_eq!(f.state(other), SentState::Failed(SendFailure::Failed), "only a 200 is sent");
}

#[tokio::test]
async fn the_delivery_says_nothing_about_who_sends() {
    let f = fixture().await;
    f.send().await;
    let delivery = f.deliveries().pop().unwrap();
    let names: Vec<&str> = delivery.headers.iter().map(|(name, _)| name.as_str()).collect();
    for name in &names {
        assert!(
            ["host", "user-agent", "accept", "content-type", "content-length"].contains(name),
            "unexpected header {name}"
        );
    }
    assert_eq!(delivery.header("user-agent"), Some(USER_AGENT));
    assert!(delivery.header("cookie").is_none(), "the cookie from /v1/time is not sent back");
    assert!(!names.iter().any(|n| n.starts_with("nightmail-")), "no request signature");
    let target = delivery.target.to_ascii_lowercase();
    assert!(!target.contains(&hex::encode(f.ctx.alice.addr_key)) && !target.contains('?'));
    let body = String::from_utf8_lossy(&delivery.body);
    assert!(!body.contains("alice") && !body.contains("Hola"), "the envelope is sealed");
}

#[tokio::test]
async fn each_refusal_becomes_its_failure() {
    let f = fixture().await;
    let cases = [
        (Reply::new(404), SendFailure::NoRecipient),
        (Reply::new(429).header("Retry-After", "3600"), SendFailure::RateLimited),
        (Reply::new(507), SendFailure::MailboxFull),
        (Reply::new(413), SendFailure::TooLarge),
        (Reply::new(400), SendFailure::Failed),
        (unavailable().header("Retry-After", "30"), SendFailure::ChainUnavailable),
        (Reply::new(500), SendFailure::Failed),
        (Reply::new(502), SendFailure::Network),
        (Reply::new(302).header("Location", "http://127.0.0.1:1/"), SendFailure::Failed),
    ];
    for (reply, reason) in cases {
        let status = reply.status;
        f.answer_next(reply);
        let id = f.send().await;
        assert_eq!(f.state(id), SentState::Failed(reason), "{status}");
    }
    assert_eq!(f.deliveries().len(), 9, "a redirect is not followed");
}

#[tokio::test]
async fn a_retry_after_is_kept_and_no_retry_goes_out_before_it() {
    let f = fixture().await;
    f.answer_next(Reply::new(429).header("Retry-After", "3600"));
    let id = f.send().await;
    let at = f.outbox.retry_at(id).expect("kept");
    assert!((at - local_now() - 3600).abs() <= 5, "{at}");

    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!(f.deliveries().len(), 1, "not retried before the server said");
    assert_eq!(f.state(id), SentState::Failed(SendFailure::RateLimited));

    // A refusal without `Retry-After` does not hold a retry back.
    f.answer_next(unavailable());
    let other = f.send().await;
    assert_eq!(f.outbox.retry_at(other), None);
}

#[tokio::test]
async fn network_failures_leave_it_failed_and_retryable() {
    let quick = TransportConfig {
        total_timeout: Duration::from_millis(800),
        connect_timeout: Duration::from_secs(1),
        ..TransportConfig::default()
    };
    let f = fixture_with(quick).await;
    f.answer_next(Reply::hang());
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Failed(SendFailure::Network), "no answer in time");

    // The server said 200, but the answer was cut short: it may have arrived, it may not.
    f.answer_next(delivered().length(Length::Declared(500)));
    let cut = f.send().await;
    assert_eq!(f.state(cut), SentState::Failed(SendFailure::Network));

    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!(f.state(id), SentState::Sent);
}

#[tokio::test]
async fn without_the_server_time_nothing_is_stored_or_sent() {
    let f = fixture().await;
    f.script.lock().unwrap().time = None;
    let error = f.send_to(BOB, "Hola", "x").await.unwrap_err();
    assert_eq!(error, OutboxError::Send(SendError::ServerTimeUnavailable));
    f.assert_nothing_went_out();

    // A server time past what a mail date can hold is no better.
    f.script.lock().unwrap().time = Some(MAX_DATE + 1);
    let error = f.send_to(BOB, "Hola", "x").await.unwrap_err();
    assert_eq!(error, OutboxError::Send(SendError::ServerTimeUnavailable));
    f.assert_nothing_went_out();
}

#[tokio::test]
async fn recipient_problems_stop_it_before_anything_goes_out() {
    let f = fixture().await;
    let cases = [
        ("nadie@nightmail.local", SendError::RecipientNotFound),
        ("bob@gmail.com", SendError::RecipientForeignDomain),
        ("bob", SendError::RecipientInvalid),
        ("bob @nightmail.local", SendError::RecipientInvalid),
    ];
    for (to, expected) in cases {
        let error = OutboxError::Recipient { position: 0, error: expected };
        assert_eq!(f.send_to(to, "Hola", "x").await.unwrap_err(), error, "{to}");
    }
    for (error, expected) in [
        (DirectoryError::Unusable, SendError::RecipientUnusable),
        (DirectoryError::RegistryUnavailable, SendError::RegistryUnavailable),
        (DirectoryError::RegistryStale, SendError::RegistryStale),
        (DirectoryError::Clock, SendError::RegistryClock),
    ] {
        f.ctx.fail_with(Some(error));
        let error = OutboxError::Recipient { position: 0, error: expected };
        assert_eq!(f.send_to(BOB, "Hola", "x").await.unwrap_err(), error);
    }
    f.assert_nothing_went_out();
    assert!(f.server.requests().is_empty(), "not even the time is asked for");
}

#[tokio::test]
async fn content_outside_the_format_is_refused_before_anything_goes_out() {
    let f = fixture().await;
    let long_subject = "a".repeat(e2e::MAX_SUBJECT_LENGTH + 1);
    let huge_body = "a".repeat(MAX_MAIL_LENGTH);
    let cases = [
        ("Hola\nadiós", "x", SendError::SubjectInvalid),
        (long_subject.as_str(), "x", SendError::SubjectInvalid),
        ("Hola", "factura\u{202e}fdp.exe", SendError::BodyInvalid),
        ("Hola", "\u{7}", SendError::BodyInvalid),
        ("Hola", huge_body.as_str(), SendError::MessageTooLarge),
    ];
    for (subject, body, expected) in cases {
        assert_eq!(f.send_to(BOB, subject, body).await.unwrap_err(), OutboxError::Send(expected));
    }
    f.assert_nothing_went_out();
    assert!(f.server.requests().is_empty());
}

#[tokio::test]
async fn only_our_active_addresses_send() {
    let f = fixture().await;
    let stranger = TestBox::new(0x5a);
    let body = || Zeroizing::new("x".to_owned());
    let error = f.outbox.send(&f.ctx, &stranger.addr_key, &[BOB.into()], "Hola", body(), None).await.unwrap_err();
    assert_eq!(error, OutboxError::Send(SendError::SenderUnavailable));

    f.store.abandon_address(&f.ctx.alice.addr_key, 2).unwrap();
    let error = f.outbox.send(&f.ctx, &f.ctx.alice.addr_key, &[BOB.into()], "Hola", body(), None).await.unwrap_err();
    assert_eq!(error, OutboxError::Send(SendError::SenderUnavailable));
    assert!(f.server.requests().is_empty());
}

#[tokio::test]
async fn a_retry_sends_the_same_mail_again_until_it_is_sent() {
    let f = fixture().await;
    f.answer_next(unavailable());
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Failed(SendFailure::ChainUnavailable));

    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!(f.state(id), SentState::Sent);
    let deliveries = f.deliveries();
    assert_eq!(deliveries.len(), 2);
    assert_ne!(deliveries[0].body, deliveries[1].body, "sealed anew");
    let (first, second) = (f.open_as_bob(&deliveries[0].body), f.open_as_bob(&deliveries[1].body));
    assert!(first == second, "same Message-ID, date, sender, subject and body: Bob keeps one");
    assert!(second.sender_verified());
    assert_eq!(f.time_requests(), 1, "the date is the first one, not a new server time");

    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!(f.deliveries().len(), 2, "a sent message is not delivered again");
}

impl Fixture {
    /// A mail received at our address `at` from `sender`, Message-ID `[id; 16]`: its local id.
    fn received(&self, at: &[u8; 32], sender: &[u8; 32], id: u8) -> i64 {
        let message = crate::store::NewMessage {
            addr_key: *at,
            server_id: format!("recibido-{id}"),
            received_at: 7200,
            size_bucket: 4096,
            raw: b"Subject: Hola\r\n\r\nx".to_vec(),
            parsed: Default::default(),
        };
        let meta = crate::store::E2eMeta {
            sender_addr_key: *sender,
            sender_message_id: [id; 16],
            sender_date: 99,
            sender_problem: None,
            in_reply_to: None,
        };
        match self.store.insert_e2e_message(&message, &meta).unwrap() {
            crate::store::E2eInsert::Stored { id, .. } => id,
            other => panic!("not stored: {other:?}"),
        }
    }

    async fn reply(&self, reply_to: i64) -> i64 {
        let body = Zeroizing::new("Respuesta".to_owned());
        self.outbox.send(&self.ctx, &self.ctx.alice.addr_key, &[BOB.into()], "Re: Hola", body, Some(reply_to)).await.unwrap()
    }
}

#[tokio::test]
async fn a_reply_says_which_mail_it_answers_and_a_retry_and_the_copy_say_it_again() {
    let f = fixture().await;
    let from_bob = f.received(&f.ctx.alice.addr_key, &f.ctx.bob.addr_key, 0x42);
    f.answer_next(Reply::new(404));
    let id = f.reply(from_bob).await;
    let stored = f.store.get_sent(id).unwrap().unwrap();
    assert_eq!(stored.summary.in_reply_to, Some([0x42; 16]));
    f.outbox.retry(&f.ctx, id).await.unwrap();
    let deliveries = f.deliveries();
    assert_eq!(deliveries.len(), 2);
    for delivery in &deliveries {
        assert_eq!(f.open_as_bob(&delivery.body).in_reply_to, Some([0x42; 16]));
    }
    let copy = f.copy(id).expect("its copy waits");
    let list = f.store.sent_recipients(id).unwrap();
    let signed = sign_copy(&f.store.get_sent(id).unwrap().unwrap(), &list, &copy, &f.alice_target()).unwrap();
    assert_eq!(e2e::declared_message(&signed).unwrap().1, stored.summary.message_id);
    assert_eq!(signed[e2e::MAGIC.len()], e2e::VERSION);
    let plain = crate::envelope::open_envelope(&f.ctx.bob.kem_seed, &f.ctx.bob.addr_key, &deliveries[1].body).unwrap();
    assert_eq!(signed.as_slice(), plain.as_slice(), "the copy holds the very mail Bob got");
}

#[tokio::test]
async fn a_reply_names_no_mail_of_another_address_of_ours_nor_of_someone_else() {
    let f = fixture().await;
    // Received at another address of ours: never named from Alice's.
    let other = TestBox::new(0xc3);
    let other_address =
        Address { n: 1, display: "otra@nightmail.local".into(), name: Some("otra".into()), ..alice_address(&other) };
    f.store.insert_address(&other_address).unwrap();
    let elsewhere = f.received(&other.addr_key, &f.ctx.bob.addr_key, 0x51);
    // Received at Alice's, but from someone who is not the recipient.
    let from_carol = f.received(&f.ctx.alice.addr_key, &[0xca; 32], 0x52);
    for (reply_to, why) in [(elsewhere, "another address of ours"), (from_carol, "another sender"), (9999, "gone")] {
        let id = f.reply(reply_to).await;
        assert_eq!(f.store.get_sent(id).unwrap().unwrap().summary.in_reply_to, None, "{why}");
        let delivery = f.deliveries().pop().unwrap();
        assert_eq!(f.open_as_bob(&delivery.body).in_reply_to, None, "{why}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_retries_deliver_once() {
    let f = fixture().await;
    f.answer_next(Reply::new(404));
    let id = f.send().await;
    let (a, b, c) = tokio::join!(f.outbox.retry(&f.ctx, id), f.outbox.retry(&f.ctx, id), f.outbox.retry(&f.ctx, id));
    assert_eq!((a, b, c), (Ok(()), Ok(()), Ok(())));
    assert_eq!(f.deliveries().len(), 2, "the first send and a single retry");
    assert_eq!(f.state(id), SentState::Sent);
    assert!(f.outbox.in_flight.map().is_empty(), "no lock left behind");
}

#[tokio::test]
async fn a_retry_looks_the_recipient_up_again() {
    let f = fixture().await;
    f.answer_next(Reply::new(500));
    let id = f.send().await;
    for (error, reason) in [
        (DirectoryError::RegistryUnavailable, SendFailure::ChainUnavailable),
        (DirectoryError::RegistryStale, SendFailure::ChainUnavailable),
        (DirectoryError::NotFound, SendFailure::NoRecipient),
        (DirectoryError::Unusable, SendFailure::RecipientKey),
    ] {
        f.ctx.fail_with(Some(error));
        f.outbox.retry(&f.ctx, id).await.unwrap();
        assert_eq!(f.state(id), SentState::Failed(reason));
    }
    assert_eq!(f.deliveries().len(), 1, "nothing goes out without the recipient's key");
    f.ctx.fail_with(None);
    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!(f.state(id), SentState::Sent);
}

#[tokio::test]
async fn a_queued_message_left_by_a_closed_app_can_be_retried() {
    let f = fixture().await;
    f.answer_next(Reply::new(500));
    let id = f.send().await;
    f.store.set_sent_state(id, SentState::Queued).unwrap();
    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!(f.state(id), SentState::Sent);
}

#[tokio::test]
async fn deleting_removes_it_for_good() {
    let f = fixture().await;
    f.answer_next(Reply::new(429).header("Retry-After", "60"));
    let id = f.send().await;
    f.outbox.delete(id).await.unwrap();
    assert_eq!(f.store.count_sent(None).unwrap(), 0);
    assert_eq!(f.outbox.retry_at(id), None);
    assert_eq!(f.outbox.retry(&f.ctx, id).await, Err(OutboxError::NotFound));
    assert_eq!(f.outbox.delete(id).await, Err(OutboxError::NotFound));
}

#[test]
fn delivery_answers_map_to_fixed_states() {
    let answer = |status: u16, retry_after: Option<u64>| {
        outcome(Ok(HttpResponse { status, date: None, retry_after, body: b"{\"error\":\"secret\"}".to_vec() }))
    };
    assert_eq!(answer(200, Some(5)), (SentState::Sent, None));
    assert_eq!(answer(429, Some(3600)), (SentState::Failed(SendFailure::RateLimited), Some(3600)));
    assert_eq!(answer(503, Some(30)), (SentState::Failed(SendFailure::CannotStore), Some(30)), "not about checking");
    let with = |status: u16, error: &str| {
        let body = format!(r#"{{"error":"{error}"}}"#).into_bytes();
        outcome(Ok(HttpResponse { status, date: None, retry_after: Some(30), body }))
    };
    assert_eq!(with(503, "unavailable"), (SentState::Failed(SendFailure::ChainUnavailable), Some(30)));
    assert_eq!(with(503, "root_unknown"), (SentState::Failed(SendFailure::ChainUnavailable), Some(30)));
    assert_eq!(with(507, "boxes_full"), (SentState::Failed(SendFailure::CannotStore), Some(30)), "the server's store");
    assert_eq!(answer(404, Some(30)), (SentState::Failed(SendFailure::NoRecipient), None), "only 429 and 503 wait");
    assert_eq!(answer(507, None), (SentState::Failed(SendFailure::MailboxFull), None));
    assert_eq!(answer(413, None), (SentState::Failed(SendFailure::TooLarge), None));
    assert_eq!(answer(400, None), (SentState::Failed(SendFailure::Failed), None));
    assert_eq!(answer(504, None), (SentState::Failed(SendFailure::Network), None));
    let lost = [TransportError::Network, TransportError::Timeout, TransportError::Interrupted, TransportError::TooLarge];
    for error in lost {
        assert_eq!(outcome(Err(error)), (SentState::Failed(SendFailure::Network), None), "{error:?}");
    }
    assert_eq!(outcome(Err(TransportError::BadUrl)), (SentState::Failed(SendFailure::Failed), None));
}

#[test]
fn errors_are_fixed_codes() {
    let codes = serde_json::to_string(&[SendError::RecipientNotFound, SendError::ServerTimeUnavailable]).unwrap();
    assert_eq!(codes, r#"[{"code":"recipientNotFound"},{"code":"serverTimeUnavailable"}]"#);
    assert_eq!(SendError::from(DirectoryError::ForeignDomain), SendError::RecipientForeignDomain);
}

#[tokio::test]
async fn messages_with_the_same_id_wait_for_each_other() {
    let locks = Locks::<[u8; MESSAGE_ID_LENGTH]>::default();
    let first = locks.lock([1; MESSAGE_ID_LENGTH]).await;
    let other = tokio::time::timeout(Duration::from_millis(50), locks.lock([2; MESSAGE_ID_LENGTH])).await;
    assert!(other.is_ok(), "another message does not wait");
    drop(other);
    let same = tokio::time::timeout(Duration::from_millis(50), locks.lock([1; MESSAGE_ID_LENGTH])).await;
    assert!(same.is_err(), "the same message waits");
    drop(first);
    assert!(locks.map().is_empty());
    let _again = locks.lock([1; MESSAGE_ID_LENGTH]).await;
}

/// Kills the server when the test ends, however it ends.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The real Mailbox API (`apps/server/test/serve-mailbox-api.ts`: in memory, with Bob's box only): Alice sends, Bob
/// lists and downloads it with his signed session and opens it with the sender verified; a box the server does not
/// know is `no-recipient`. Needs `node` 24 on the PATH (nvm) and the repo's `node_modules`. Run:
/// `cargo test mail::send -- --ignored`.
#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn delivers_through_the_real_mailbox_api() {
    use std::io::BufRead;

    let ctx =
        Ctx { alice: TestBox::new(0xa1), bob: TestBox::new(0xb0), carol: TestBox::new(0xc0), fail: Mutex::new(None) };
    let boxes = serde_json::json!([{
        "addrKey": hex::encode(ctx.bob.addr_key),
        "encPk": hex::encode(ctx.bob.enc_pk()),
        "authPk": hex::encode(ctx.bob.auth_public()),
    }]);
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/test/serve-mailbox-api.ts");
    let mut child = std::process::Command::new("node")
        .arg(script)
        .arg(boxes.to_string())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("node");
    let stdout = child.stdout.take().unwrap();
    let child = Child(child);
    let line = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        std::io::BufReader::new(stdout).read_line(&mut line).map(|_| line)
    })
    .await
    .unwrap()
    .unwrap();
    let base = crate::transport::BaseUrl::parse(line.trim()).expect("the server's base URL");

    let dir = TempDir::new().unwrap();
    let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
    let store = Arc::new(LocalStore::open(&dir.path().join("db"), &[5; 32], &scope).unwrap());
    store.insert_address(&alice_address(&ctx.alice)).unwrap();
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = || MailboxClient::new(transport.clone(), base.clone(), NO_PACE);
    let outbox = Outbox::new(client(), store.clone());

    // Bob has not handed his key in yet: the mail waits, and nothing reaches his box.
    let body = || Zeroizing::new("Hola, Bob.\r\nEsto va cifrado.".to_owned());
    let early = outbox.send(&ctx, &ctx.alice.addr_key, &[BOB.into()], "Antes", body(), None).await.unwrap();
    assert_eq!(store.get_sent(early).unwrap().unwrap().summary.state, SentState::Queued);
    // The server takes only the key the registry names for the address, and only for an address it knows.
    use crate::mail::client::KemUpload;
    let intruder = TestBox::new(0xee);
    assert_eq!(client().kem_upload(&ctx.bob.addr_key, intruder.kem_public()).await.unwrap(), KemUpload::Mismatch);
    assert!(matches!(
        client().kem_upload(&[0x77; 32], intruder.kem_public()).await.unwrap(),
        KemUpload::UnknownAddress { .. }
    ));
    assert_eq!(client().kem_upload(&ctx.bob.addr_key, ctx.bob.kem_public()).await.unwrap(), KemUpload::Stored);
    assert_eq!(store.kem_key_count().unwrap(), 0);
    // Now it goes: the key is asked for with its group, checked and stored.
    let id = outbox.send(&ctx, &ctx.alice.addr_key, &[BOB.into()], "De Alice", body(), None).await.unwrap();
    assert_eq!(store.get_sent(id).unwrap().unwrap().summary.state, SentState::Sent);
    assert_eq!(store.kem_key(&ctx.bob.addr_key).unwrap(), Some(ctx.bob.kem_public()));

    let bob = client();
    let mut session = bob.open_session(&ctx.bob.addr_key, &ctx.bob.auth_seed).await.unwrap();
    let page = bob.list(&mut session, 0).await.unwrap();
    assert_eq!(page.messages.len(), 1);
    let envelope = bob.download(&mut session, &page.messages[0]).await.unwrap();
    let me = Party { addr_key: ctx.bob.addr_key, address: BOB };
    let alice = (ctx.alice.addr_key, ctx.alice.auth_public());
    let mail = open_mail_envelope(&ctx.bob.kem_seed, &envelope, &me, |key, address| {
        Ok((*key == alice.0 && address == ALICE).then_some(alice.1).map_or(SenderRecord::Refused, SenderRecord::Key))
    })
    .unwrap();
    assert!(mail.sender_verified());
    assert_eq!((mail.subject.as_str(), mail.body.as_str()), ("De Alice", "Hola, Bob.\r\nEsto va cifrado."));
    assert_eq!(i64::try_from(mail.date).unwrap(), store.get_sent(id).unwrap().unwrap().summary.sent_at);

    let stray = ctx.bob.seal(b"x");
    assert_eq!(outcome(client().deliver(&[0x77; 32], stray).await), (SentState::Failed(SendFailure::NoRecipient), None));
    drop(child);
}

// ---------- Sent copies (one batch per mailbox) ----------

impl Fixture {
    /// Alice as the mail loop knows her: her address and keys.
    fn alice_target(&self) -> SyncTarget {
        SyncTarget { addr_key: self.ctx.alice.addr_key, address: ALICE.into(), keys: self.ctx.alice.keys() }
    }

    fn copy(&self, id: i64) -> Option<PendingCopy> {
        self.store.sent_copy(id).unwrap()
    }

    async fn deliver_batch(&self) -> BatchDelivery {
        self.outbox.deliver_batch(&self.alice_target()).await.unwrap()
    }

    /// Every waiting copy `seconds` older.
    fn age(&self, seconds: i64) {
        self.store.age_sent_copies(seconds).unwrap();
    }

    /// The mails of the batch delivered to Alice herself as delivery `index`, opened and checked as hers.
    fn open_batch(&self, index: usize) -> Vec<ReceivedMail> {
        let delivery = &self.deliveries()[index];
        assert_eq!(delivery.target, format!("/v1/box/{}/deliver", hex::encode(self.ctx.alice.addr_key)), "to Alice");
        let plaintext = crate::envelope::open_envelope(&self.ctx.alice.kem_seed, &self.ctx.alice.addr_key, &delivery.body).unwrap();
        let batch = e2e::open_sent_batch(&plaintext, &self.ctx.alice.addr_key, &self.ctx.alice.auth_public()).unwrap();
        assert!(!batch.opaque);
        batch.mails
    }
}

#[tokio::test]
async fn a_delivered_mail_queues_its_copy_in_its_mailboxs_batch_at_one_moment() {
    let f = fixture().await;
    let before = local_now();
    let id = f.send().await;
    let copy = f.copy(id).expect("a copy is queued");
    assert_eq!((copy.addr_key, copy.to_addr_key, copy.attempts), (f.ctx.alice.addr_key, f.ctx.bob.addr_key, 0));
    assert!((before..=local_now()).contains(&copy.queued_at));
    assert!((copy.queued_at + 60..=copy.queued_at + 600).contains(&copy.due_at), "«Privado»: 1 to 10 minutes {copy:?}");
    assert_eq!(f.deliveries().len(), 1, "the copy does not go with the mail");
    let later = f.send().await;
    assert_eq!(f.copy(later).unwrap().due_at, copy.due_at, "a later copy takes the mailbox's moment, unmoved");
    assert_eq!(f.store.copy_batches().unwrap().len(), 1, "one batch");

    f.answer_next(unavailable());
    let failed = f.send().await;
    assert_eq!(f.copy(failed), None, "a mail that did not go has no copy");
    f.outbox.retry(&f.ctx, failed).await.unwrap();
    assert_eq!(f.copy(failed).unwrap().due_at, copy.due_at, "until a retry delivers it, into the same batch");
}

/// Design test 13: several mails of one mailbox leave as one envelope, the very mails their recipient got, signed as
/// a batch and sealed to our own address, anonymously like any delivery.
#[tokio::test]
async fn the_copies_of_a_mailbox_go_as_one_batch_of_the_mails_their_recipients_got() {
    let f = fixture().await;
    let ids = [f.send().await, f.send().await, f.send().await];
    let got: Vec<ReceivedMail> = f.deliveries().iter().map(|d| f.open_as_bob(&d.body)).collect();
    f.age(120);
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    let deliveries = f.deliveries();
    assert_eq!(deliveries.len(), 4, "three mails, one batch");
    let batch = &deliveries[3];
    assert_eq!(batch.header("content-type"), Some("application/octet-stream"));
    for header in ["nightmail-signature", "nightmail-timestamp", "nightmail-nonce", "cookie"] {
        assert_eq!(batch.header(header), None, "anonymous, like any delivery: {header}");
    }
    assert!(f.open_batch(3) == got, "the very mails Bob got, oldest first");
    assert!(ids.iter().all(|&id| f.copy(id).is_none()), "forgotten once delivered");
    assert_eq!(f.store.backup_counts().unwrap().sent, 0, "their mails are on the server");
    assert_eq!(f.deliver_batch().await, BatchDelivery::Gone);
    assert_eq!(f.deliveries().len(), 4, "never twice");
}

/// The mode's floor: a copy younger than `min_delay` (1 minute in «Privado», 5 in «Máxima privacidad») stays out of
/// its mailbox's batch and draws a moment from its own queuing, never before the gap.
#[tokio::test]
async fn copies_too_young_for_the_mode_stay_for_a_moment_of_their_own() {
    let f = fixture().await;
    let old = f.send().await;
    f.age(120);
    let young = f.send().await;
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    assert_eq!(f.open_batch(2).len(), 1, "only the one a minute old");
    assert!(f.copy(old).is_none());
    let left = f.copy(young).expect("the young one waits");
    let now = local_now();
    assert!((left.queued_at + 60..=left.queued_at + 600).contains(&left.due_at), "its own window: {left:?}");
    assert!(left.due_at >= now + 20 - 1, "never before the gap: {}", left.due_at - now);

    f.privacy.set(PrivacyMode::Maximum);
    f.age(120);
    assert_eq!(f.deliver_batch().await, BatchDelivery::Gone, "two minutes old: too young in «Máxima privacidad»");
    assert_eq!(f.deliveries().len(), 3);
    let left = f.copy(young).unwrap();
    assert!(left.due_at >= left.queued_at + 300, "drawn in «Máxima privacidad»'s window: {left:?}");
    f.age(180);
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered, "five minutes old: it goes");
    assert!(f.copy(young).is_none());
}

/// Design test 12: a failure makes the whole batch wait, all its copies sharing the retry moment and the count of
/// tries, and never less than the server's `Retry-After`.
#[tokio::test]
async fn a_batch_refused_for_a_while_waits_together_and_never_before_the_retry_after() {
    let f = fixture().await;
    let ids = [f.send().await, f.send().await];
    f.age(120);
    f.answer_next(Reply::new(429).header("Retry-After", "3000"));
    let before = local_now();
    assert_eq!(f.deliver_batch().await, BatchDelivery::Later);
    for id in ids {
        let copy = f.copy(id).unwrap();
        assert!(copy.due_at >= before + 3000, "the server asked for 50 minutes: {}", copy.due_at - before);
        assert_eq!(copy.attempts, 1);
    }
    assert_eq!(f.copy(ids[0]).unwrap().due_at, f.copy(ids[1]).unwrap().due_at, "one moment for the batch");
    for status in [503, 507, 500, 502] {
        f.answer_next(Reply::new(status));
        let before = local_now();
        assert_eq!(f.deliver_batch().await, BatchDelivery::Later, "{status}");
        assert!(f.copy(ids[0]).unwrap().due_at >= before + 300, "at least the first retry wait");
    }
    assert_eq!(f.copy(ids[1]).unwrap().attempts, 5);
    f.store.with(move |s| (0..40).try_for_each(|_| s.retry_sent_copy(ids[0], 0))).await.unwrap();
    f.answer_next(Reply::new(503));
    assert_eq!(f.deliver_batch().await, BatchDelivery::Later, "no limit of tries");
    assert!(f.copy(ids[0]).unwrap().due_at <= local_now() + 6 * 3600, "never more than 6 hours away");
    assert!(f.store.given_up_sent_copies().unwrap().is_empty());
}

/// Design test 13: a `413` packs the batch again in pieces half the size, sent one by one; a single mail refused as
/// too large is given up, and the rest still goes.
#[tokio::test]
async fn a_batch_too_large_goes_in_smaller_pieces_and_a_single_mail_too_large_is_given_up() {
    let f = fixture().await;
    let ids = [f.send().await, f.send().await, f.send().await];
    f.age(120);
    f.answer_next(Reply::new(413));
    assert_eq!(f.deliver_batch().await, BatchDelivery::Split);
    assert!(ids.iter().all(|&id| f.copy(id).is_some_and(|c| c.attempts == 0)), "nothing lost, not a failure");
    assert!(f.copy(ids[0]).unwrap().due_at <= local_now(), "packed again after the gap only");
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    assert_eq!(f.open_batch(4).len(), 1, "half the size: one mail per piece here");
    assert!(f.copy(ids[0]).is_none());
    f.answer_next(Reply::new(413));
    assert_eq!(f.deliver_batch().await, BatchDelivery::GaveUp, "alone and still too large");
    assert_eq!(f.store.given_up_sent_copies().unwrap(), [ids[1]], "kept as a trace");
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered, "the rest goes");
    assert_eq!(f.open_batch(6).len(), 1);
    assert!(f.store.copy_batches().unwrap().is_empty());
    for status in [400, 404] {
        let id = f.send().await;
        f.age(120);
        f.answer_next(Reply::new(status));
        assert_eq!(f.deliver_batch().await, BatchDelivery::GaveUp, "{status}");
        assert!(f.copy(id).is_none(), "never tried again");
    }
}

#[tokio::test]
async fn a_message_deleted_before_its_copy_left_sends_nothing() {
    let f = fixture().await;
    let id = f.send().await;
    f.outbox.delete(id).await.unwrap();
    f.age(120);
    assert_eq!(f.deliver_batch().await, BatchDelivery::Gone);
    assert_eq!(f.deliveries().len(), 1, "only the mail itself went");
}

/// A sent mail deleted from a copy envelope already on the server makes the envelope's other mails go up
/// again in the mailbox's next batch; only once that batch is on the server does the old envelope get its delete mark.
#[tokio::test]
async fn a_deletion_repacks_the_rest_of_its_envelope_into_the_next_batch_then_marks_it() {
    let f = fixture().await;
    let ids = [f.send().await, f.send().await];
    f.age(120);
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    // The batch comes back with the mailbox's fetch, as server id "e1".
    let entries = f.fetched_back(&ids, "e1");
    let alice = f.ctx.alice.addr_key;

    f.outbox.delete(ids[0]).await.unwrap();
    let repack = f.copy(ids[1]).expect("the live mail waits to go up again");
    assert!(repack.due_at > local_now(), "at the mailbox's next moment, not at once");
    assert!(f.store.pending_delete_marks(&alice, i64::MAX, 60).unwrap().is_empty(), "not before the new batch");
    f.age(120);
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    let mails = f.open_batch(3);
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].message_id, entries[1].mail.message_id, "the live one only");
    assert_eq!(f.store.pending_delete_marks(&alice, i64::MAX, 60).unwrap(), ["e1"], "then the old envelope goes");
}

impl Fixture {
    /// The batch of these sent mails comes back with the mailbox's fetch, as `server_id`: recorded as a copy envelope.
    fn fetched_back(&self, ids: &[i64], server_id: &str) -> Vec<crate::store::CopyEntry> {
        let mut entries = Vec::new();
        for &id in ids {
            let sent = self.store.get_sent(id).unwrap().unwrap();
            let s = &sent.summary;
            let mail = NewSentMessage {
                message_id: s.message_id,
                addr_key: s.addr_key,
                from_addr: s.from_addr.clone(),
                to_addr: s.to_addr.clone(),
                subject: s.subject.clone(),
                body: sent.body.clone(),
                sent_at: s.sent_at,
                in_reply_to: None,
            };
            entries.push(crate::store::CopyEntry { mail, to_addr_key: self.ctx.bob.addr_key, others: vec![] });
        }
        let addr_key = self.ctx.alice.addr_key;
        let seen = crate::store::SeenEnvelope { addr_key, server_id, entries: &entries, opaque: false, relink: false };
        self.store.record_copy_envelope(&seen, None, local_now(), local_now() + 600).unwrap();
        entries
    }

    fn delete_marks(&self) -> Vec<String> {
        self.store.pending_delete_marks(&self.ctx.alice.addr_key, i64::MAX, 60).unwrap()
    }
}

/// Review M1: a copy too young at the start of an upload that ripens while it is under way is not sent right after it
/// as a second envelope: it draws its own moment, after the gap.
#[tokio::test]
async fn a_copy_that_ripens_during_the_upload_waits_for_a_moment_of_its_own() {
    let f = fixture().await;
    let old = f.send().await;
    f.age(120);
    let young = f.send().await;
    // Half a minute short of ripe when the upload starts, half a minute past it when it ends: the minute goes by on
    // this test's own clock while the server holds the delivery. Not in a real wait measured against the system
    // clock: that clock is set back by seconds now and then on some machines, and a wait of 5 s that had to count
    // as 4 then failed.
    f.age(30);
    let _clock = crate::mail::client::ClockBack;
    f.script.lock().unwrap().meanwhile = 60;
    let started = local_now();
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    assert!(local_now() >= started + 60, "the minute went by during the upload");
    assert_eq!(f.open_batch(2).len(), 1, "only the one ripe at the start");
    assert!(f.copy(old).is_none());
    let left = f.copy(young).unwrap();
    let now = local_now();
    assert!(left.queued_at <= now - 60, "it is ripe now");
    assert!(left.due_at >= now + 19, "but not sent at once: after the gap at least ({})", left.due_at - now);
}

/// Review L3: once a piece is on the server, what is left of the batch starts its count of failed tries again.
#[tokio::test]
async fn after_a_piece_goes_the_rest_starts_its_count_of_failed_tries_again() {
    let f = fixture().await;
    let ids = [f.send().await, f.send().await, f.send().await];
    f.age(120);
    f.answer_next(Reply::new(413));
    assert_eq!(f.deliver_batch().await, BatchDelivery::Split);
    for _ in 0..2 {
        f.answer_next(Reply::new(503));
        assert_eq!(f.deliver_batch().await, BatchDelivery::Later);
    }
    assert!(ids.iter().all(|&id| f.copy(id).unwrap().attempts == 2));
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    assert!(f.copy(ids[0]).is_none());
    for id in &ids[1..] {
        let copy = f.copy(*id).unwrap();
        assert_eq!(copy.attempts, 0, "a fresh count: {copy:?}");
        assert!(copy.due_at <= local_now(), "the next piece, after the gap only");
    }
}

/// Review L7: two pieces of one mailbox go apart by the byte spacing (20 MiB an hour): about 3 minutes after a piece
/// of 1 MiB.
#[tokio::test]
async fn two_pieces_of_one_mailbox_go_apart_by_the_byte_spacing() {
    let f = fixture().await;
    let body = "a".repeat(1 << 20);
    let mut ids = Vec::new();
    for _ in 0..2 {
        ids.push(f.send_to(BOB, "Grande", &body).await.unwrap());
    }
    f.age(120);
    f.answer_next(Reply::new(413));
    assert_eq!(f.deliver_batch().await, BatchDelivery::Split);
    let before = local_now();
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    assert_eq!(f.open_batch(3).len(), 1, "one mail per piece now");
    let left = f.copy(ids[1]).unwrap();
    let spacing = left.due_at - before;
    assert!((175..=185).contains(&spacing), "about 3 minutes after the first piece: {spacing}");
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered, "then the second piece");
    assert_eq!(f.open_batch(4).len(), 1);
    assert!(f.store.copy_batches().unwrap().is_empty());
}

/// Review L7: a repack whose copy is given up (refused for good, or alone and too large) never lets the old envelope
/// be deleted: it still holds that mail.
#[tokio::test]
async fn a_repack_given_up_leaves_the_old_envelope_on_the_server() {
    for refusal in [400, 413] {
        let f = fixture().await;
        let ids = [f.send().await, f.send().await];
        f.age(120);
        assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
        f.fetched_back(&ids, "e1");
        f.outbox.delete(ids[0]).await.unwrap();
        f.age(120);
        f.answer_next(Reply::new(refusal));
        assert_eq!(f.deliver_batch().await, BatchDelivery::GaveUp, "{refusal}");
        assert_eq!(f.store.given_up_sent_copies().unwrap(), [ids[1]]);
        assert!(f.delete_marks().is_empty(), "the old envelope stays: {refusal}");
        assert_eq!(f.deliver_batch().await, BatchDelivery::Gone);
        assert!(f.delete_marks().is_empty());
    }
}

/// Review L4: a piece is packed by the stored sizes before anything is signed, so the stored size must be exactly
/// what is signed.
#[tokio::test]
async fn the_stored_size_of_a_mail_is_what_is_signed() {
    let f = fixture().await;
    for body in ["", "Hola", &"x".repeat(5000)] {
        let id = f.send_to(BOB, "Asunto con tildes: ñandú", body).await.unwrap();
        let sent = f.store.get_sent(id).unwrap().unwrap();
        let list = f.store.sent_recipients(id).unwrap();
        let signed = sign_copy(&sent, &list, &f.copy(id).unwrap(), &f.alice_target()).unwrap();
        assert_eq!(signed_length(&sent, &list), signed.len());
    }
}

/// A server that answers `413` from the request's headers and closes without reading the body, as the real one does
/// (`apps/server/src/api/deliver.ts`).
async fn refusing_server() -> crate::transport::BaseUrl {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buffer = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buffer[..n]),
                    }
                }
                let answer = b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(answer).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    crate::transport::BaseUrl::parse(&format!("http://127.0.0.1:{port}")).unwrap()
}

/// The server answers `413` from the headers and closes without reading a large body. With
/// the real transport the app sees the status, or, when the close comes first, a cut connection with no status (both
/// happen here, at random): never another status. The cut case is what `CUT_SPLIT_MIN` handles.
#[tokio::test]
async fn a_413_answered_before_a_large_body_is_read_is_a_413_or_a_cut_connection() {
    let config = TransportConfig {
        total_timeout: Duration::from_secs(20),
        connect_timeout: Duration::from_secs(5),
        ..TransportConfig::default()
    };
    let transport = Arc::new(Transport::direct(&config).unwrap());
    let client = MailboxClient::new(transport, refusing_server().await, NO_PACE);
    for size in [4096, 1 << 20, 32 << 20] {
        if let Ok(response) = client.deliver(&[1; 32], vec![0; size]).await {
            assert_eq!(response.status, 413, "{size} bytes");
        }
    }
}

/// Review M2: a piece of several mails that goes unanswered twice in a row (a `413` the transport may see as a cut
/// connection) is packed again half the size; a single mail is never given up for that.
#[tokio::test]
async fn a_piece_unanswered_twice_goes_in_smaller_pieces_and_a_single_mail_is_never_given_up() {
    let f = fixture().await;
    let body = "b".repeat(3000);
    for _ in 0..3 {
        f.send_to(BOB, "Largo", &body).await.unwrap();
    }
    f.age(120);
    let cut = || Reply::new(200).length(Length::Declared(1000));
    f.answer_next(cut());
    assert_eq!(f.deliver_batch().await, BatchDelivery::Later, "once: only a retry");
    assert_eq!(f.outbox.piece_limit(&f.ctx.alice.addr_key), e2e::MAX_SENT_BATCH_LENGTH);
    f.answer_next(Reply::new(503));
    assert_eq!(f.deliver_batch().await, BatchDelivery::Later, "an answer breaks the run");
    f.answer_next(cut());
    assert_eq!(f.deliver_batch().await, BatchDelivery::Later);
    f.answer_next(cut());
    assert_eq!(f.deliver_batch().await, BatchDelivery::Later, "twice in a row");
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    assert!(f.open_batch(f.deliveries().len() - 1).len() < 3, "packed again in smaller pieces");
    assert!(f.store.given_up_sent_copies().unwrap().is_empty());

    let g = fixture().await;
    let alone = g.send_to(BOB, "Largo", &"c".repeat(20_000)).await.unwrap();
    g.age(120);
    for _ in 0..4 {
        g.answer_next(cut());
        assert_eq!(g.deliver_batch().await, BatchDelivery::Later);
    }
    assert!(g.copy(alone).is_some(), "a single mail is never given up on a cut");
    assert!(g.store.given_up_sent_copies().unwrap().is_empty());
}

// ---------- Several recipients (e2e `0x05`) ----------

impl Fixture {
    async fn send_many(&self, to: &[&str]) -> Result<i64> {
        let to: Vec<String> = to.iter().map(|&t| t.to_owned()).collect();
        let body = Zeroizing::new("Hola a los dos.".to_owned());
        self.outbox.send(&self.ctx, &self.ctx.alice.addr_key, &to, "Hola", body, None).await
    }

    fn states(&self, id: i64) -> Vec<SentState> {
        self.store.sent_recipients(id).unwrap().iter().map(|r| r.state).collect()
    }
}

impl Fixture {
    /// A mail from Bob, Message-ID `[id; 16]`, received at Alice's address and stored with `to` as its `To`.
    fn received_to(&self, id: u8, to: &[&str]) -> i64 {
        let to: Vec<String> = to.iter().map(|a| format!("<{a}>")).collect();
        let raw = format!("From: <{BOB}>\r\nTo: {}\r\nSubject: Hola\r\n\r\nx", to.join(",\r\n "));
        let message = crate::store::NewMessage {
            addr_key: self.ctx.alice.addr_key,
            server_id: format!("recibido-{id}"),
            received_at: 7200,
            size_bucket: 4096,
            raw: raw.into_bytes(),
            parsed: Default::default(),
        };
        let meta = crate::store::E2eMeta {
            sender_addr_key: self.ctx.bob.addr_key,
            sender_message_id: [id; 16],
            sender_date: 99,
            sender_problem: None,
            in_reply_to: None,
        };
        match self.store.insert_e2e_message(&message, &meta).unwrap() {
            crate::store::E2eInsert::Stored { id, .. } => id,
            other => panic!("not stored: {other:?}"),
        }
    }

    async fn reply_many(&self, to: &[&str], reply_to: i64) -> i64 {
        let to: Vec<String> = to.iter().map(|&t| t.to_owned()).collect();
        let body = Zeroizing::new("Respuesta".to_owned());
        self.outbox.send(&self.ctx, &self.ctx.alice.addr_key, &to, "Re: Hola", body, Some(reply_to)).await.unwrap()
    }
}

#[tokio::test]
async fn someone_added_by_hand_to_a_reply_gets_it_without_the_id_of_the_mail_it_answers() {
    let f = fixture().await;
    // Bob wrote to Alice alone: Carol never had his mail.
    let from_bob = f.received_to(0x61, &[ALICE]);
    f.script.lock().unwrap().deliveries.extend([delivered(), Reply::new(500)]);
    let id = f.reply_many(&[BOB, CAROL], from_bob).await;
    assert_eq!(f.store.get_sent(id).unwrap().unwrap().summary.in_reply_to, Some([0x61; 16]), "Alice's own threads");
    let hidden: Vec<bool> = f.store.sent_recipients(id).unwrap().iter().map(|r| r.reply_hidden).collect();
    assert_eq!(hidden, [false, true]);
    f.store.set_recipient_due(id, 1, 0).unwrap();
    f.outbox.deliver_due(&f.ctx, id, 1).await.unwrap();
    // And when a retry signs it again.
    f.outbox.retry(&f.ctx, id).await.unwrap();
    let deliveries = f.deliveries();
    assert_eq!(deliveries.len(), 3);
    assert_eq!(f.open_as_bob(&deliveries[0].body).in_reply_to, Some([0x61; 16]), "Bob wrote it");
    for delivery in &deliveries[1..] {
        let to_carol = f.open_as(&f.ctx.carol, CAROL, &delivery.body);
        assert!(to_carol.sender_verified());
        assert_eq!(to_carol.in_reply_to, None, "a new mail to Carol");
    }

    // Carol first: the first envelope is signed for her too.
    let id = f.reply_many(&[CAROL, BOB], from_bob).await;
    let to_carol = f.open_as(&f.ctx.carol, CAROL, &f.deliveries().pop().unwrap().body);
    assert_eq!(to_carol.in_reply_to, None);
    f.store.set_recipient_due(id, 1, 0).unwrap();
    f.outbox.deliver_due(&f.ctx, id, 1).await.unwrap();
    assert_eq!(f.open_as_bob(&f.deliveries().pop().unwrap().body).in_reply_to, Some([0x61; 16]));
}

#[tokio::test]
async fn whoever_was_on_the_list_of_the_mail_answered_gets_its_id_even_without_its_sender() {
    let f = fixture().await;
    let to_both = f.received_to(0x62, &[ALICE, CAROL]);
    let id = f.reply_many(&[CAROL], to_both).await;
    assert_eq!(f.store.get_sent(id).unwrap().unwrap().summary.in_reply_to, Some([0x62; 16]));
    let to_carol = f.open_as(&f.ctx.carol, CAROL, &f.deliveries().pop().unwrap().body);
    assert_eq!(to_carol.in_reply_to, Some([0x62; 16]), "Carol had it too");
    assert!(!f.store.sent_recipients(id).unwrap()[0].reply_hidden);
}

#[tokio::test]
async fn a_mail_to_several_goes_to_the_first_now_and_to_each_other_at_its_moment() {
    let f = fixture().await;
    let before = local_now();
    let id = f.send_many(&[BOB, CAROL]).await.unwrap();
    let list = f.store.sent_recipients(id).unwrap();
    assert_eq!(f.states(id), [SentState::Sent, SentState::Queued]);
    let due = list[1].due_at.unwrap();
    assert!((before + 5..=local_now() + 60).contains(&due), "{due}");
    assert_eq!(f.store.get_sent(id).unwrap().unwrap().summary.state, SentState::Queued);
    assert!(f.copy(id).is_some(), "its copy waits once one has it");
    let deliveries = f.deliveries();
    assert_eq!(deliveries.len(), 1);
    let to_bob = f.open_as_bob(&deliveries[0].body);
    let listed: Vec<_> = to_bob.recipients.iter().map(|r| r.address.as_str()).collect();
    assert_eq!(listed, [BOB, CAROL], "each sees the whole list");
    assert!(to_bob.sender_verified());

    // Not yet: nothing is due before its moment.
    assert_eq!(f.outbox.due(due - 1).await.unwrap(), (vec![], Some(due)));
    let (now_due, _) = f.outbox.due(due).await.unwrap();
    assert_eq!(now_due.iter().map(|d| (d.sent_id, d.position)).collect::<Vec<_>>(), [(id, 1)]);
    // Its moment comes (the loop calls it then).
    f.store.set_recipient_due(id, 1, 0).unwrap();
    f.outbox.deliver_due(&f.ctx, id, 1).await.unwrap();
    let deliveries = f.deliveries();
    assert_eq!(deliveries.len(), 2);
    let to_carol = f.open_as(&f.ctx.carol, CAROL, &deliveries[1].body);
    assert!(to_carol.sender_verified());
    assert!(to_carol == to_bob, "the very same mail");
    assert_ne!(deliveries[0].body, deliveries[1].body, "an envelope of its own");
    assert_eq!(f.store.get_sent(id).unwrap().unwrap().summary.state, SentState::Sent);
    // Once delivered it is not due any more: a second call sends nothing.
    f.outbox.deliver_due(&f.ctx, id, 1).await.unwrap();
    assert_eq!((f.deliveries().len(), f.outbox.due(i64::MAX).await.unwrap()), (2, (vec![], None)));
}

#[tokio::test]
async fn a_recipient_that_fails_is_retried_alone() {
    let f = fixture().await;
    f.script.lock().unwrap().deliveries.extend([delivered(), Reply::new(507)]);
    let id = f.send_many(&[BOB, CAROL]).await.unwrap();
    f.store.set_recipient_due(id, 1, 0).unwrap();
    f.outbox.deliver_due(&f.ctx, id, 1).await.unwrap();
    assert_eq!(f.states(id), [SentState::Sent, SentState::Failed(SendFailure::MailboxFull)]);
    let state = f.store.get_sent(id).unwrap().unwrap().summary.state;
    assert_eq!(state, SentState::Failed(SendFailure::MailboxFull));
    f.outbox.retry(&f.ctx, id).await.unwrap();
    let deliveries = f.deliveries();
    assert_eq!(deliveries.len(), 3, "only Carol's goes again");
    let to_carol = f.open_as(&f.ctx.carol, CAROL, &deliveries[2].body);
    assert_eq!(to_carol.recipients.len(), 2);
    assert_eq!(f.states(id), [SentState::Sent; 2]);
    assert_eq!(f.store.get_sent(id).unwrap().unwrap().summary.state, SentState::Sent);
}

#[tokio::test]
async fn a_retry_leaves_a_recipient_waiting_for_its_moment_alone() {
    let f = fixture().await;
    f.script.lock().unwrap().deliveries.push_back(Reply::new(507));
    let id = f.send_many(&[BOB, CAROL]).await.unwrap();
    assert_eq!(f.states(id), [SentState::Failed(SendFailure::MailboxFull), SentState::Queued]);
    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!(f.deliveries().len(), 2, "Bob's again, not Carol's before her moment");
    assert_eq!(f.states(id), [SentState::Sent, SentState::Queued]);
    assert!(f.store.sent_recipients(id).unwrap()[1].due_at.is_some());
}

#[tokio::test]
async fn a_recipient_whose_moment_was_drawn_again_does_not_go_before_it() {
    // The loop may find it due while the first delivery holds the lock; the send draws its moment again from when
    // the first one went, and the loop, once it gets the lock, leaves it for then.
    let f = fixture().await;
    let id = f.send_many(&[BOB, CAROL]).await.unwrap();
    f.outbox.deliver_due(&f.ctx, id, 1).await.unwrap();
    assert_eq!(f.deliveries().len(), 1, "not before its moment");
    assert_eq!(f.states(id), [SentState::Sent, SentState::Queued]);
}

#[tokio::test]
async fn a_retry_after_holds_back_only_the_recipient_it_was_for() {
    let f = fixture().await;
    f.script.lock().unwrap().deliveries.extend([Reply::new(429).header("Retry-After", "3600"), delivered()]);
    let id = f.send_many(&[BOB, CAROL]).await.unwrap();
    let wait = f.outbox.retry_at(id).expect("Bob was asked to wait");
    f.store.set_recipient_due(id, 1, 0).unwrap();
    f.outbox.deliver_due(&f.ctx, id, 1).await.unwrap();
    assert_eq!(f.states(id), [SentState::Failed(SendFailure::RateLimited), SentState::Sent]);
    assert_eq!(f.outbox.retry_at(id), Some(wait), "Carol's delivery does not end Bob's wait");
    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!(f.deliveries().len(), 2, "Bob's does not go again before the server said");
}

#[tokio::test]
async fn a_bad_list_stops_it_and_says_which() {
    let f = fixture().await;
    let cases: [(&[&str], OutboxError); 5] = [
        (&[], OutboxError::Send(SendError::RecipientInvalid)),
        (&[BOB; 11], OutboxError::Send(SendError::TooManyRecipients)),
        (&[BOB, " Bob@NightMail.local "], OutboxError::Recipient { position: 1, error: SendError::RecipientRepeated }),
        (&[BOB, CAROL, "nadie@nightmail.local"], OutboxError::Recipient { position: 2, error: SendError::RecipientNotFound }),
        (&["bob@gmail.com", BOB], OutboxError::Recipient { position: 0, error: SendError::RecipientForeignDomain }),
    ];
    for (to, expected) in cases {
        assert_eq!(f.send_many(to).await.unwrap_err(), expected, "{to:?}");
    }
    f.assert_nothing_went_out();
}

#[tokio::test]
async fn moments_missed_while_closed_are_drawn_again_ahead() {
    let f = fixture().await;
    let id = f.send_many(&[BOB, CAROL]).await.unwrap();
    let due = f.store.sent_recipients(id).unwrap()[1].due_at.unwrap();
    let later = due + 3600;
    f.outbox.spread_overdue(later).await.unwrap();
    let drawn = f.store.sent_recipients(id).unwrap()[1].due_at.unwrap();
    assert!((later + 5..=later + 60).contains(&drawn), "{drawn}");
    // One just come is left as it is.
    f.outbox.spread_overdue(drawn).await.unwrap();
    assert_eq!(f.store.sent_recipients(id).unwrap()[1].due_at, Some(drawn));
}

#[tokio::test]
async fn a_deleted_message_is_never_delivered_at_its_moment() {
    let f = fixture().await;
    let id = f.send_many(&[BOB, CAROL]).await.unwrap();
    f.outbox.delete(id).await.unwrap();
    f.outbox.deliver_due(&f.ctx, id, 1).await.unwrap();
    assert_eq!(f.deliveries().len(), 1);
}

// ---------- Send stamps ----------

/// The checkpoint the test stamps are proved for.
fn stamp_checkpoint() -> crate::stamp::Checkpoint {
    crate::stamp::Checkpoint { root: "ab".repeat(32), period: 3, leaves: 16 }
}

/// The ephemeral secret of test stamp `index`, and the public key its envelope must carry.
fn stamp_key(index: u32) -> ([u8; 32], [u8; 32]) {
    let secret = [0x40 + u8::try_from(index).unwrap(); 32];
    let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(secret)).to_bytes();
    (secret, public)
}

fn test_stamp(day: u32, index: u32) -> Stamp {
    let checkpoint = stamp_checkpoint();
    Stamp::new(0, day, index, (checkpoint.root, checkpoint.period), &stamp_tx(index), Zeroizing::new(stamp_key(index).0))
}

impl Fixture {
    /// The outbox with a reserve of `count` stamps of the server's day (send numbers 0, 1…), and that day.
    fn with_stamps(&mut self, count: u32) -> (Arc<StampReserve>, u32) {
        let reserve = Arc::new(StampReserve::default());
        reserve.set_server_time(SERVER_TIME);
        reserve.set_checkpoint(stamp_checkpoint());
        let day = crate::stamp::day_of(SERVER_TIME);
        for index in 0..count {
            assert!(reserve.put(test_stamp(day, index)));
        }
        self.outbox.stamps = Some(Arc::clone(&reserve));
        (reserve, day)
    }

    /// The stamp header of each delivery so far.
    fn stamps_sent(&self) -> Vec<Option<String>> {
        self.deliveries().iter().map(|d| d.header("nightmail-stamp").map(str::to_owned)).collect()
    }

    /// The ephemeral public key of each delivery's envelope: the one a stamp is proved for.
    fn envelope_keys(&self) -> Vec<[u8; 32]> {
        self.deliveries().iter().map(|d| crate::envelope::stamp_key(&d.body).unwrap()).collect()
    }

    fn pow_queries(&self) -> usize {
        self.server.requests().iter().filter(|r| r.target == "/v1/pow").count()
    }
}

fn stamp_tx(index: u32) -> Vec<u8> {
    vec![0xfb, 0xff, u8::try_from(index).unwrap()]
}

fn stamp_header(index: u32) -> Option<String> {
    use base64::Engine as _;
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(stamp_tx(index)))
}

fn stamp_error(status: u16, error: &str) -> Reply {
    Reply::new(status).header("Content-Type", "application/json").body(format!(r#"{{"error":"{error}"}}"#))
}

/// The server cannot check the address now (its index is behind): `chain-unavailable`.
fn unavailable() -> Reply {
    stamp_error(503, "unavailable")
}

#[tokio::test]
async fn each_envelope_carries_a_stamp_noted_before_it_goes_and_without_asking_for_work() {
    let mut f = fixture().await;
    let (_reserve, day) = f.with_stamps(2);
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Sent);
    assert_eq!(f.stamps_sent(), [stamp_header(0)]);
    assert_eq!(f.pow_queries(), 0, "a stamp spares the proof of work: it is not even asked for");
    assert_eq!(f.store.stamp_next(0, day).unwrap(), 1, "its number is never proved again");
    // Another recipient, another envelope, another stamp; then none left: as before, with the query for work.
    let two = f.outbox.send(&f.ctx, &f.ctx.alice.addr_key, &[BOB.into()], "x", Zeroizing::new("y".into()), None).await;
    two.unwrap();
    let three = f.send().await;
    assert_eq!(f.state(three), SentState::Sent);
    assert_eq!(f.stamps_sent(), [stamp_header(0), stamp_header(1), None]);
    assert_eq!(f.pow_queries(), 1);
    assert_eq!(f.store.stamp_next(0, day).unwrap(), 2);
}

#[tokio::test]
async fn an_envelope_is_sealed_with_the_key_its_stamp_was_proved_for() {
    let mut f = fixture().await;
    f.with_stamps(2);
    f.send().await;
    f.send().await;
    f.send().await;
    let keys = f.envelope_keys();
    assert_eq!(keys[..2], [stamp_key(0).1, stamp_key(1).1], "each stamp's own key, in the envelope it goes with");
    assert!(keys[2] != stamp_key(0).1 && keys[2] != stamp_key(1).1, "without a stamp, a fresh key");
    for delivery in f.deliveries() {
        assert_eq!(f.open_as_bob(&delivery.body).subject.as_str(), "Hola", "sealed with a stamp's key or not, Bob opens it");
    }
}

#[tokio::test]
async fn a_stamp_already_used_gives_way_to_the_next_and_one_not_taken_to_none() {
    let mut f = fixture().await;
    let (_reserve, day) = f.with_stamps(6);
    f.answer_next(stamp_error(409, "stamp_used"));
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Sent);
    assert_eq!(f.stamps_sent(), [stamp_header(0), stamp_header(1)], "the same mail with the next stamp");
    assert_eq!(f.envelope_keys(), [stamp_key(0).1, stamp_key(1).1], "sealed again, for the stamp it goes with");
    let mails: Vec<ReceivedMail> = f.deliveries().iter().map(|d| f.open_as_bob(&d.body)).collect();
    assert_eq!(mails[0].message_id, mails[1].message_id);

    f.answer_next(stamp_error(400, "stamp_invalid"));
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Sent);
    assert_eq!(f.stamps_sent()[2..], [stamp_header(2), None], "then without one, not with another");
    assert_ne!(f.envelope_keys()[3], stamp_key(2).1, "and not sealed with the refused stamp's key");
    assert_eq!(f.store.stamp_next(0, day).unwrap(), 3);

    // Used again and again (another device spends the same numbers): a few stamps, then without.
    for _ in 0..MAX_STAMPS_PER_ENVELOPE {
        f.answer_next(stamp_error(409, "stamp_used"));
    }
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Sent);
    assert_eq!(f.stamps_sent()[4..], [stamp_header(3), stamp_header(4), stamp_header(5), None]);
}

#[tokio::test]
async fn a_checkpoint_the_server_does_not_know_yet_gets_the_same_stamp_and_envelope_again() {
    let mut f = fixture().await;
    let (_reserve, day) = f.with_stamps(3);
    f.answer_next(stamp_error(503, "root_unknown").header("Retry-After", "0"));
    f.answer_next(stamp_error(503, "root_unknown").header("Retry-After", "0"));
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Sent);
    assert_eq!(f.stamps_sent(), [stamp_header(0), stamp_header(0), stamp_header(0)], "the same stamp, three times");
    let bodies: Vec<Vec<u8>> = f.deliveries().iter().map(|d| d.body.clone()).collect();
    assert!(bodies[0] == bodies[1] && bodies[1] == bodies[2], "and the very same envelope: nothing sealed twice");
    assert_eq!(f.store.stamp_next(0, day).unwrap(), 1, "one number spent");

    // Still unknown after the retries: the recipient waits like for any `503`, with the stamp gone.
    for _ in 0..=ROOT_UNKNOWN_RETRIES {
        f.answer_next(stamp_error(503, "root_unknown").header("Retry-After", "0"));
    }
    let id = f.send().await;
    assert_eq!(f.store.sent_recipients(id).unwrap()[0].state, SentState::Failed(SendFailure::ChainUnavailable));
    assert_eq!(f.stamps_sent()[3..], [stamp_header(1), stamp_header(1), stamp_header(1)]);
    // A `503` that is not about the stamp is not sent again here.
    f.answer_next(unavailable().header("Retry-After", "0"));
    let id = f.send().await;
    assert_eq!(f.store.sent_recipients(id).unwrap()[0].state, SentState::Failed(SendFailure::ChainUnavailable));
    assert_eq!(f.stamps_sent()[6..], [stamp_header(2)]);
}

#[tokio::test]
async fn a_stale_stamp_goes_without_one_and_the_reserve_is_emptied_until_the_registry_is_read_again() {
    let mut f = fixture().await;
    let (reserve, day) = f.with_stamps(3);
    f.answer_next(stamp_error(400, "stamp_stale"));
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Sent);
    assert_eq!(f.stamps_sent(), [stamp_header(0), None]);
    assert_eq!(reserve.checkpoint(), None);
    assert_eq!(reserve.missing(day), crate::stamp::RESERVE, "the others were proved for the same checkpoint");
    assert_eq!(reserve.next_index(0, day, 1), 1, "their numbers, never shown, are made again");
    f.send().await;
    assert_eq!(f.stamps_sent()[2..], [None]);
}

#[tokio::test]
async fn a_server_that_wants_a_stamp_leaves_the_recipient_failed_with_the_daily_limit() {
    let f = fixture().await;
    f.answer_next(stamp_error(429, "stamp_required").header("Retry-After", "3600"));
    let id = f.send().await;
    let recipients = f.store.sent_recipients(id).unwrap();
    assert_eq!(recipients[0].state, SentState::Failed(SendFailure::DailyLimit));
    assert_eq!(f.state(id), SentState::Failed(SendFailure::RateLimited), "the message's own column cannot say it");
    assert!(f.outbox.retry_at(id).is_some_and(|at| at > local_now() + 3000), "it waits as asked");
    // A plain 429 is still «rate-limited».
    f.answer_next(Reply::new(429).header("Retry-After", "60"));
    let id = f.send().await;
    assert_eq!(f.store.sent_recipients(id).unwrap()[0].state, SentState::Failed(SendFailure::RateLimited));
}

#[tokio::test]
async fn a_server_that_wants_a_stamp_gets_the_envelope_again_once_one_is_made() {
    let mut f = fixture().await;
    let (reserve, day) = f.with_stamps(0);
    // The background loop: told that a stamp is wanted, it makes one a moment later.
    let _ = tokio::time::timeout(Duration::from_millis(10), reserve.wanted()).await;
    let maker = Arc::clone(&reserve);
    let made = tokio::spawn(async move {
        maker.wanted().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        maker.put(test_stamp(day, 0));
    });
    f.answer_next(stamp_error(429, "stamp_required").header("Retry-After", "3600"));
    let id = f.send().await;
    made.await.unwrap();
    assert_eq!(f.state(id), SentState::Sent);
    assert_eq!(f.stamps_sent(), [None, stamp_header(0)]);
    assert_eq!(f.envelope_keys()[1], stamp_key(0).1);
    assert_eq!(f.store.stamp_next(0, day).unwrap(), 1);

    // None comes in time: the daily limit, after one wait and no second try.
    f.answer_next(stamp_error(429, "stamp_required").header("Retry-After", "3600"));
    let started = std::time::Instant::now();
    let id = f.send().await;
    assert!(started.elapsed() >= crate::stamp::STAMP_NEEDED_WAIT);
    assert_eq!(f.store.sent_recipients(id).unwrap()[0].state, SentState::Failed(SendFailure::DailyLimit));
    assert_eq!(f.stamps_sent()[2..], [None]);

    // The day's quota is spent (or there is no bono): no wait at all.
    reserve.none_on(day);
    f.answer_next(stamp_error(429, "stamp_required").header("Retry-After", "3600"));
    let started = std::time::Instant::now();
    let id = f.send().await;
    assert!(started.elapsed() < crate::stamp::STAMP_NEEDED_WAIT);
    assert_eq!(f.store.sent_recipients(id).unwrap()[0].state, SentState::Failed(SendFailure::DailyLimit));

    // The stamp that came was refused as required again (it should not happen): the answer stands, no loop.
    reserve.put(test_stamp(day, 1));
    reserve.put(test_stamp(day, 2));
    f.answer_next(stamp_error(400, "stamp_invalid"));
    f.answer_next(stamp_error(429, "stamp_required").header("Retry-After", "3600"));
    let id = f.send().await;
    assert_eq!(f.store.sent_recipients(id).unwrap()[0].state, SentState::Failed(SendFailure::DailyLimit));
    let sent = f.stamps_sent();
    assert_eq!(sent[sent.len() - 2..], [stamp_header(1), None], "a refused stamp is not followed by another");
}

#[tokio::test]
async fn copies_of_sent_mail_to_our_own_box_carry_a_stamp_like_any_envelope() {
    let mut f = fixture().await;
    let (_reserve, day) = f.with_stamps(4);
    f.send().await;
    f.age(120);
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    assert_eq!(f.stamps_sent(), [stamp_header(0), stamp_header(1)], "the mail with one, and its copy with the next");
    assert_eq!(f.envelope_keys(), [stamp_key(0).1, stamp_key(1).1]);
    assert_eq!(f.store.stamp_next(0, day).unwrap(), 2, "the copy spends a number of the day too");
    assert_eq!(f.pow_queries(), 0);
    // The batch opens as before with our own key.
    let batch = f.deliveries().pop().unwrap();
    let plain = crate::envelope::open_envelope(&f.ctx.alice.kem_seed, &f.ctx.alice.addr_key, &batch.body).unwrap();
    assert!(crate::mail::e2e::is_sent_batch(&plain));
    // A stamp the server says was used gives way to the next for a batch as well.
    f.send().await;
    f.age(120);
    f.answer_next(stamp_error(409, "stamp_used"));
    assert_eq!(f.deliver_batch().await, BatchDelivery::Delivered);
    assert_eq!(f.stamps_sent()[2..], [stamp_header(2), stamp_header(3), None], "mail, batch refused, batch again");
}

#[tokio::test]
async fn a_server_from_before_stamps_that_refuses_the_long_head_gets_the_envelope_without_one() {
    let mut f = fixture().await;
    let (_reserve, day) = f.with_stamps(2);
    // An older server: its request head is at most 8 KiB, and a stamp alone is about 7.9 KB.
    f.answer_next(Reply::new(431));
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Sent);
    assert_eq!(f.stamps_sent(), [stamp_header(0), None], "the same mail again, without the stamp");
    assert_eq!(f.store.stamp_next(0, day).unwrap(), 1);
}

// --- Sending says nothing of who sends by its timing ---------------------------------------------------

#[tokio::test]
async fn the_date_comes_from_the_time_last_heard_and_sending_asks_the_server_nothing() {
    let f = fixture().await;
    // The session heard the server's time on a request that names no mailbox (a bulletin download).
    f.outbox.client.clock.heard(SERVER_TIME + 500);
    let id = f.send().await;
    assert_eq!(f.time_requests(), 0, "no /v1/time at the moment of sending");
    let sent_at = f.store.get_sent(id).unwrap().unwrap().summary.sent_at;
    assert!((SERVER_TIME as i64 + 500..=SERVER_TIME as i64 + 505).contains(&sent_at), "dated by the server's clock");
    // With nothing heard, it is asked once (on a circuit of its own, `Isolation::Fresh`) and kept.
    f.outbox.client.clock.forget();
    f.send().await;
    f.send().await;
    assert_eq!(f.time_requests(), 1, "asked once, then reused");
    // A time that cannot be signed is not kept.
    f.outbox.client.clock.forget();
    f.outbox.client.clock.heard(u64::MAX);
    assert_eq!(f.outbox.client.clock.now(), None);
}

#[tokio::test]
async fn the_first_envelope_waits_a_little_already_stored_as_queued() {
    let mut f = fixture().await;
    let wait = Duration::from_millis(300);
    f.outbox = Outbox::new(
        MailboxClient::new(Arc::new(Transport::direct(&TransportConfig::default()).unwrap()), f.server.base.clone(), NO_PACE),
        f.store.clone(),
    )
    .with_first_delay((wait, wait));
    f.outbox.client.clock.heard(SERVER_TIME);
    let started = std::time::Instant::now();
    let sending = f.send();
    tokio::pin!(sending);
    // Half way through the wait: stored as queued, nothing has gone out.
    tokio::select! {
        _ = &mut sending => panic!("it went at once"),
        () = tokio::time::sleep(wait / 2) => {}
    }
    let stored = f.store.list_sent(&SentFilter::default()).unwrap();
    assert_eq!((stored.len(), stored[0].state), (1, SentState::Queued));
    assert!(f.deliveries().is_empty());
    let id = sending.await;
    assert!(started.elapsed() >= wait);
    assert_eq!((f.state(id), f.deliveries().len()), (SentState::Sent, 1));
}

#[tokio::test]
async fn a_copys_moment_is_its_mailboxs_slot_not_a_count_from_the_delivery() {
    let f = fixture().await;
    let (alice, bob) = (f.ctx.alice.addr_key, f.ctx.bob.addr_key);
    // «Privado»: 1 to 10 minutes, so one slot in every stretch of 270 s.
    let now = 1_000_000 * 270;
    for at in [now, now + 1, now + 100, now + 269, now + 12_345] {
        let slot = f.outbox.copy_slot(&alice, at);
        assert!((at + 60..=at + 600).contains(&slot), "within the mode's window: {}", slot - at);
    }
    // Deliveries at different moments land on the same slot: the copy's moment does not follow the delivery's.
    let slots: std::collections::HashSet<i64> = (0..60).map(|i| f.outbox.copy_slot(&alice, now + i)).collect();
    assert!(slots.len() <= 2, "one slot, or two when a slot boundary is crossed: {slots:?}");
    // Each mailbox has its own slots, and each session its own grid.
    let differ = (0..20).filter(|i| f.outbox.copy_slot(&alice, now + i * 270) != f.outbox.copy_slot(&bob, now + i * 270)).count();
    assert!(differ >= 15, "two mailboxes of a profile do not send their copies together");
    let other = fixture().await;
    let differ = (0..20).filter(|i| f.outbox.copy_slot(&alice, now + i * 270) != other.outbox.copy_slot(&alice, now + i * 270)).count();
    assert!(differ >= 15);
}


// ---------- The recipient's key (`mail::kem`) ----------

/// A fixture whose store has nobody's key: the server hands them out.
async fn asking() -> Fixture {
    let config = TransportConfig {
        total_timeout: Duration::from_secs(10),
        connect_timeout: Duration::from_secs(5),
        ..TransportConfig::default()
    };
    fixture_keys(config, false).await
}

impl Fixture {
    fn recipient_states(&self, id: i64) -> Vec<SentState> {
        self.store.sent_recipients(id).unwrap().iter().map(|r| r.state).collect()
    }

    /// Recipient `position`'s moment comes and its envelope is tried.
    async fn again(&self, id: i64, position: u8) {
        self.store.set_recipient_due(id, position, 0).unwrap();
        self.outbox.deliver_due(&self.ctx, id, position).await.unwrap();
    }

    /// Every envelope that went out opens with one of the keys the registry names, and only with it.
    fn assert_all_sealed_for(&self, who: &TestBox) {
        for delivery in self.deliveries() {
            assert_eq!(delivery.body[..2], crate::envelope::ENVELOPE_HEADER, "the only envelope there is");
            assert!(crate::envelope::open_envelope(&who.kem_seed, &who.addr_key, &delivery.body).is_ok());
        }
    }
}

#[tokio::test]
async fn the_first_mail_asks_for_the_key_with_its_group_and_no_later_one_asks_again() {
    let f = asking().await;
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Sent);
    assert_eq!(f.key_requests(), ["/v1/kem?bits=0&prefix="], "asked when the mail goes, by group");
    let mail = f.open_as_bob(&f.deliveries()[0].body);
    assert!(mail.sender_verified());
    assert_eq!(f.store.kem_key(&f.ctx.bob.addr_key).unwrap(), Some(f.ctx.bob.kem_public()));
    // The request for the key and the delivery never share a connection.
    let before = f.server.connection_count();
    let again = f.send().await;
    assert_eq!(f.state(again), SentState::Sent);
    assert_eq!(f.key_requests().len(), 1, "never asked for again");
    assert!(f.server.connection_count() > before);
    f.assert_all_sealed_for(&f.ctx.bob);
}

#[tokio::test]
async fn writing_a_mail_asks_nobody_for_a_key() {
    let f = asking().await;
    // Refused before anything is stored: the key is asked for only when a mail really goes.
    let error = f.send_to(BOB, "a\nb", "x").await.unwrap_err();
    assert_eq!(error, OutboxError::Send(SendError::SubjectInvalid));
    assert!(f.key_requests().is_empty());
}

#[tokio::test]
async fn a_recipient_whose_key_is_not_there_yet_is_waited_for_and_then_written_to() {
    let f = asking().await;
    // Bob created his address a moment ago: the registry has it, the server does not have his key yet.
    f.script.lock().unwrap().kem.remove(&f.ctx.bob.addr_key);
    let before = local_now();
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Queued, "no warning yet");
    assert!(f.deliveries().is_empty(), "nothing goes without the key");
    let due = f.store.sent_recipients(id).unwrap()[0].due_at.unwrap();
    assert!((before + KEY_WAIT.0.as_secs() as i64..=before + KEY_WAIT.1.as_secs() as i64 + 2).contains(&due), "{}", due - before);
    // Not before its moment.
    f.outbox.deliver_due(&f.ctx, id, 0).await.unwrap();
    assert_eq!(f.key_requests().len(), 1);
    // Still not there, then there.
    f.again(id, 0).await;
    assert_eq!((f.state(id), f.deliveries().len(), f.key_requests().len()), (SentState::Queued, 0, 2));
    f.script.lock().unwrap().kem.insert(f.ctx.bob.addr_key, f.ctx.bob.kem_public());
    f.again(id, 0).await;
    assert_eq!(f.state(id), SentState::Sent);
    assert_eq!(f.open_as_bob(&f.deliveries()[0].body).subject.as_str(), "Hola");
    assert_eq!(f.key_requests().len(), 3);
}

#[tokio::test]
async fn a_key_the_server_never_hands_out_fails_as_unavailable_after_the_waits_and_can_be_retried() {
    let f = asking().await;
    f.script.lock().unwrap().kem.remove(&f.ctx.bob.addr_key);
    let id = f.send().await;
    for tried in 1..KEY_MISSING_TRIES {
        assert_eq!(f.state(id), SentState::Queued, "after {tried}");
        f.again(id, 0).await;
    }
    assert_eq!(f.state(id), SentState::Failed(SendFailure::RecipientKey), "the message's own column");
    assert_eq!(f.recipient_states(id), [SentState::Failed(SendFailure::KeyUnavailable)]);
    assert_eq!(f.key_requests().len(), usize::from(KEY_MISSING_TRIES));
    assert!(f.deliveries().is_empty(), "never sealed to anything else");
    // A server from before the keys is the same case: the address exists and its key is not handed out.
    f.script.lock().unwrap().kem_next.push_back(Reply::new(404).body(r#"{"error":"not_found"}"#));
    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!((f.state(id), f.deliveries().len()), (SentState::Queued, 0));
    // The key arrives: the retry's next moment sends it.
    f.script.lock().unwrap().kem.insert(f.ctx.bob.addr_key, f.ctx.bob.kem_public());
    f.again(id, 0).await;
    assert_eq!(f.state(id), SentState::Sent);
    f.assert_all_sealed_for(&f.ctx.bob);
}

#[tokio::test]
async fn a_key_that_is_not_the_registrys_fails_at_once_and_nothing_goes() {
    let f = asking().await;
    // The server gives a key of its own under Bob's address.
    let intruder = TestBox::new(0xee);
    f.script.lock().unwrap().kem.insert(f.ctx.bob.addr_key, intruder.kem_public());
    let id = f.send().await;
    assert_eq!(f.recipient_states(id), [SentState::Failed(SendFailure::KeyMismatch)]);
    assert_eq!(f.state(id), SentState::Failed(SendFailure::RecipientKey));
    assert!(f.deliveries().is_empty());
    assert_eq!(f.store.kem_key(&f.ctx.bob.addr_key).unwrap(), None);
    assert_eq!(f.key_requests().len(), 1, "no waiting: it would not get better by itself");
    // Retried while the server still lies: the same, and still nothing out.
    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!(f.recipient_states(id), [SentState::Failed(SendFailure::KeyMismatch)]);
    assert!(f.deliveries().is_empty());
}

#[tokio::test]
async fn a_key_that_cannot_be_asked_for_is_a_network_failure_only_after_several_tries() {
    let f = asking().await;
    let down = || Reply::new(503);
    f.script.lock().unwrap().kem_next.extend((0..KEY_NETWORK_TRIES).map(|_| down()));
    let id = f.send().await;
    for _ in 1..KEY_NETWORK_TRIES {
        assert_eq!(f.state(id), SentState::Queued);
        f.again(id, 0).await;
    }
    assert_eq!(f.recipient_states(id), [SentState::Failed(SendFailure::Network)]);
    assert_eq!(f.state(id), SentState::Failed(SendFailure::Network));
    assert!(f.deliveries().is_empty());
    // One answer in between is enough: the count is of tries in a row.
    f.script.lock().unwrap().kem_next.extend([down(), down()]);
    f.outbox.retry(&f.ctx, id).await.unwrap();
    f.again(id, 0).await;
    f.again(id, 0).await;
    assert_eq!(f.state(id), SentState::Sent);
}

#[tokio::test]
async fn an_address_that_does_not_exist_is_refused_before_anything_is_asked_or_stored() {
    let f = asking().await;
    let error = f.send_to("nadie@nightmail.local", "Hola", "x").await.unwrap_err();
    assert!(matches!(error, OutboxError::Recipient { error: SendError::RecipientNotFound, .. }), "{error:?}");
    assert!(f.key_requests().is_empty());
    f.assert_nothing_went_out();
}

#[tokio::test]
async fn one_recipient_without_a_key_does_not_hold_the_others_back() {
    let f = asking().await;
    // Bob's key is missing, Carol's is there; then the other way round, with a key that does not match.
    f.script.lock().unwrap().kem.remove(&f.ctx.bob.addr_key);
    let to = [BOB.to_owned(), CAROL.to_owned()];
    let body = || Zeroizing::new("Hola a los dos.".to_owned());
    let id = f.outbox.send(&f.ctx, &f.ctx.alice.addr_key, &to, "Hola", body(), None).await.unwrap();
    assert_eq!(f.recipient_states(id), [SentState::Queued, SentState::Queued]);
    f.again(id, 1).await;
    assert_eq!(f.recipient_states(id), [SentState::Queued, SentState::Sent], "Carol has hers");
    let to_carol = f.open_as(&f.ctx.carol, CAROL, &f.deliveries()[0].body);
    assert!(to_carol.sender_verified());
    for _ in 1..KEY_MISSING_TRIES {
        f.again(id, 0).await;
    }
    assert_eq!(f.recipient_states(id), [SentState::Failed(SendFailure::KeyUnavailable), SentState::Sent]);
    assert_eq!(f.deliveries().len(), 1);

    let intruder = TestBox::new(0xee);
    f.script.lock().unwrap().kem.insert(f.ctx.carol.addr_key, intruder.kem_public());
    f.script.lock().unwrap().kem.insert(f.ctx.bob.addr_key, f.ctx.bob.kem_public());
    let g = asking().await;
    g.script.lock().unwrap().kem.insert(g.ctx.carol.addr_key, intruder.kem_public());
    let to = [CAROL.to_owned(), BOB.to_owned()];
    let id = g.outbox.send(&g.ctx, &g.ctx.alice.addr_key, &to, "Hola", body(), None).await.unwrap();
    assert_eq!(g.recipient_states(id), [SentState::Failed(SendFailure::KeyMismatch), SentState::Queued]);
    g.again(id, 1).await;
    assert_eq!(g.recipient_states(id), [SentState::Failed(SendFailure::KeyMismatch), SentState::Sent]);
    assert_eq!(g.deliveries().len(), 1);
    g.assert_all_sealed_for(&g.ctx.bob);
}

#[tokio::test]
async fn nothing_is_sent_from_an_address_of_the_encryption_before() {
    let f = asking().await;
    f.store.mark_addresses_outdated().unwrap();
    let error = f.send_to(BOB, "Hola", "x").await.unwrap_err();
    assert_eq!(error, OutboxError::Send(SendError::SenderOutdated));
    assert!(f.key_requests().is_empty());
    f.assert_nothing_went_out();
}

/// The largest mail that can be written goes, and one byte more is refused when it is written, never later.
#[tokio::test]
async fn a_mail_exactly_at_the_limit_goes_and_one_byte_more_is_refused_when_written() {
    use crate::mail::e2e::{MAX_MAIL_LENGTH, mail_length};
    let f = fixture().await;
    let empty = mail_length(ALICE.len(), &[BOB.len()], 4, 0);
    let at_limit = "a".repeat(MAX_MAIL_LENGTH - empty);
    let id = f.send_to(BOB, "Hola", &at_limit).await.unwrap();
    assert_eq!(f.state(id), SentState::Sent);
    let delivery = f.deliveries().pop().unwrap();
    assert_eq!(delivery.body.len(), crate::envelope::MAX_ENVELOPE_LENGTH, "the largest envelope the server takes");
    let mail = f.open_as_bob(&delivery.body);
    assert_eq!(mail.body.len(), at_limit.len());
    // Its copy fits too, alone in a batch.
    const { assert!(MAX_MAIL_LENGTH + 86 <= crate::mail::e2e::MAX_SENT_BATCH_LENGTH) };
    let over = format!("{at_limit}a");
    let error = f.send_to(BOB, "Hola", &over).await.unwrap_err();
    assert_eq!(error, OutboxError::Send(SendError::MessageTooLarge));
    assert_eq!(f.deliveries().len(), 1, "refused when written: nothing queued that would fail later");
    assert_eq!(f.store.count_sent(None).unwrap(), 1);
}

/// «The server cannot keep the mail now» is a reason of its own, apart from «the address could not be
/// checked». The mail waits for its turn again by itself, after a few minutes or the server's `Retry-After`, and only
/// after [`STORE_TRIES`] tries is the user told; a retry by hand sends it again.
#[tokio::test]
async fn a_mail_the_server_cannot_keep_now_goes_again_by_itself_before_the_user_is_told() {
    assert_eq!(STORE_TRIES, 3, "the tries this test walks through");
    let f = fixture().await;
    f.answer_next(Reply::new(503));
    let before = local_now();
    let id = f.send().await;
    assert_eq!(f.state(id), SentState::Queued, "«En cola», not failed");
    let due = f.store.sent_recipients(id).unwrap()[0].due_at.expect("a moment of its own");
    let (low, high) = (STORE_WAIT.0.as_secs() as i64, STORE_WAIT.1.as_secs() as i64);
    assert!((before + low..=before + high + 2).contains(&due), "{}", due - before);
    // A longer `Retry-After` is waited for, up to its ceiling.
    f.answer_next(Reply::new(507).header("Retry-After", "1200").body(r#"{"error":"boxes_full"}"#));
    let before = local_now();
    f.again(id, 0).await;
    assert_eq!(f.state(id), SentState::Queued);
    let due = f.store.sent_recipients(id).unwrap()[0].due_at.unwrap();
    assert!((before + 1200..=before + 1202).contains(&due), "{}", due - before);
    // The tries spent: now the user is told, with its own reason (the message's own column knows only the old one).
    f.answer_next(Reply::new(503));
    f.again(id, 0).await;
    assert_eq!(f.recipient_states(id), [SentState::Failed(SendFailure::CannotStore)]);
    assert_eq!(f.state(id), SentState::Failed(SendFailure::ChainUnavailable));
    assert_eq!(f.deliveries().len(), usize::from(STORE_TRIES));
    // Retried by hand, it goes.
    f.outbox.retry(&f.ctx, id).await.unwrap();
    assert_eq!(f.state(id), SentState::Sent);
    // A `503` about checking the address is told at once, as before.
    f.answer_next(unavailable());
    let other = f.send().await;
    assert_eq!(f.recipient_states(other), [SentState::Failed(SendFailure::ChainUnavailable)]);
}
