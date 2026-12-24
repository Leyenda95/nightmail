use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::crypto::random_bytes;
use crate::mail::client::ClientConfig;
use crate::mail::fake_mailbox::{FakeMailbox, TestBox};
use crate::mail::inbox::tests::NoRegistry;
use crate::mail::parser::tests::{MULTIPART, plain};
use crate::mail::test_server::Reply;
use crate::mail::test_server::TestServer;
use crate::store::{Address, MessageFilter, ParsedFields, SlotKind, StoreScope};
use crate::transport::{BaseUrl, Transport, TransportConfig};

pub(super) const QUICK: SyncConfig = SyncConfig {
    max_pages: 20,
    backoff_base: Duration::from_secs(60),
    backoff_cap: Duration::from_secs(600),
    max_attempts: 5,
    attempt_spacing: Duration::ZERO,
    max_pending_in_a_row: 3,
    round_budget: 256 << 20,
    round_timeout: Duration::from_secs(60),
    sender_retry_base: Duration::ZERO,
    sender_retry_cap: Duration::ZERO,
    sender_max_attempts: 3,
    sender_check_base: Duration::ZERO,
    sender_checks: 3,
    sender_checks_per_round: 10,
    max_mark_requests: 20,
};

pub(super) const NO_PACE: ClientConfig = ClientConfig {
    busy_retries: 3,
    busy_max_wait: Duration::from_secs(5),
    pace: Duration::ZERO,
    pace_jitter: Duration::ZERO,
};

pub(super) struct Fixture {
    _dir: TempDir,
    pub(super) store: Arc<LocalStore>,
    pub(super) fake: Arc<FakeMailbox>,
    pub(super) server: TestServer,
    sync: MailSync,
    pub(super) boxes: Vec<TestBox>,
}

fn address(tb: &TestBox) -> Address {
    Address {
        addr_key: tb.addr_key,
        kind: SlotKind::Alias,
        n: 0,
        j: u32::from(tb.addr_key[0]),
        display: format!("a{}@nightmail.local", tb.addr_key[0]),
        name: None,
        created_at: 1,
    }
}

/// Fake mailbox with `count` addresses (registered on the server and in the store).
async fn fixture_with(count: u8, config: SyncConfig, client: ClientConfig) -> Fixture {
    let dir = TempDir::new().unwrap();
    let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
    let store = Arc::new(LocalStore::open(&dir.path().join("db"), &[3; 32], &scope).unwrap());
    // The read marks go to the server, as these tests see them (the app keeps them between its devices).
    store.set_marks_local(false).unwrap();
    let (fake, server) = FakeMailbox::serve(0).await;
    let boxes: Vec<_> = (1..=count).map(TestBox::new).collect();
    for tb in &boxes {
        fake.add_box(tb);
        store.insert_address(&address(tb)).unwrap();
    }
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = MailboxClient::new(transport, server.base.clone(), client);
    let sync = MailSync::new(client, store.clone(), config, "nightmail.local");
    Fixture { _dir: dir, store, fake, server, sync, boxes }
}

pub(super) async fn fixture(count: u8, config: SyncConfig) -> Fixture {
    fixture_with(count, config, NO_PACE).await
}

impl Fixture {
    pub(super) fn targets(&self) -> Vec<SyncTarget> {
        let target = |tb: &TestBox| SyncTarget { addr_key: tb.addr_key, address: address(tb).display, keys: tb.keys() };
        self.boxes.iter().map(target).collect()
    }

    async fn run(&self) -> SyncReport {
        self.sync.sync_all(&self.targets(), &NoRegistry).await.unwrap()
    }

    fn cursor(&self, tb: &TestBox) -> Option<String> {
        self.store.get_sync_cursor(&tb.addr_key).unwrap()
    }

    pub(super) fn subjects(&self, tb: &TestBox) -> Vec<String> {
        let filter = MessageFilter { addr_key: Some(tb.addr_key), ..MessageFilter::default() };
        let mut subjects: Vec<_> =
            self.store.list_messages(&filter).unwrap().into_iter().filter_map(|m| m.parsed.subject).collect();
        subjects.sort();
        subjects
    }

    fn downloads(&self) -> usize {
        self.server.requests().iter().filter(|r| r.target.contains("/messages/")).count()
    }

    pub(super) fn skip_reason(&self, tb: &TestBox, id: &str) -> Option<SkipReason> {
        self.store.skip_reason(&tb.addr_key, id).unwrap()
    }

    /// Another app session (another `MailSync`) on the same store, against `base`.
    pub(super) fn sync_for(&self, base: &BaseUrl, config: SyncConfig) -> MailSync {
        let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
        let client = MailboxClient::new(transport, base.clone(), NO_PACE);
        MailSync::new(client, self.store.clone(), config, "nightmail.local")
    }

    pub(super) fn break_message(&self, id: &str, status: u16) {
        self.fake.set(|s| {
            s.broken.insert(id.to_owned(), status);
        });
    }

    /// `count` messages `m0`, `m1`… for the first address.
    pub(super) fn deliver_many(&self, count: usize) -> Vec<String> {
        (0..count).map(|i| self.fake.deliver(&self.boxes[0], plain(&format!("m{i:02}"), "x").as_bytes())).collect()
    }
}

fn report(stored: usize, skipped: usize, failed: usize, deferred: usize) -> SyncReport {
    SyncReport { stored, skipped, failed, deferred, ..SyncReport::default() }
}

#[tokio::test]
async fn stores_parsed_messages_of_each_address_and_advances_the_cursor() {
    let f = fixture(2, QUICK).await;
    let (a, b) = (&f.boxes[0], &f.boxes[1]);
    f.fake.deliver(a, MULTIPART.as_bytes());
    f.fake.deliver(a, plain("segundo", "hola").as_bytes());
    f.fake.deliver(b, plain("para b", "adiós").as_bytes());
    assert_eq!(f.run().await, report(3, 0, 0, 0));
    assert_eq!(f.subjects(a), ["Reunión del miércoles", "segundo"]);
    assert_eq!(f.subjects(b), ["para b"]);
    assert_eq!((f.cursor(a).as_deref(), f.cursor(b).as_deref()), (Some("2"), Some("1")));
    let stored = f.store.list_messages(&MessageFilter::default()).unwrap();
    let full = f.store.get_message(stored.iter().find(|m| m.addr_key == b.addr_key).unwrap().id).unwrap().unwrap();
    assert_eq!(full.raw, plain("para b", "adiós").as_bytes());
    assert_eq!((full.summary.size_bucket, full.summary.received_at), (4096, 0));
    assert_eq!(full.summary.parsed.preview.as_deref(), Some("adiós"));
}

#[tokio::test]
async fn every_request_has_its_own_connection_and_every_address_its_own_time() {
    let f = fixture(2, QUICK).await;
    f.fake.deliver(&f.boxes[0], b"Subject: x\r\n\r\ny");
    f.run().await;
    assert_eq!(f.server.connection_count(), f.server.requests().len());
    assert_eq!(f.server.requests().iter().filter(|r| r.target == "/v1/time").count(), 2);
}

#[tokio::test]
async fn stored_messages_are_never_downloaded_again() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    f.deliver_many(3);
    assert_eq!(f.run().await.stored, 3);
    assert_eq!(f.run().await, report(0, 0, 0, 0));
    f.store.reset_sync_cursor(&a.addr_key).unwrap();
    assert_eq!(f.run().await, report(0, 0, 0, 0));
    assert_eq!(f.downloads(), 3, "neither through the cursor nor when relisting");
    assert_eq!(f.cursor(a).as_deref(), Some("3"));
}

#[tokio::test]
async fn the_client_keeps_under_the_server_rate_limit() {
    let pace = ClientConfig { pace: Duration::from_millis(150), ..NO_PACE };
    let f = fixture_with(1, QUICK, pace).await;
    f.fake.set(|s| (s.rate_limit, s.retry_after) = (Some((10, Duration::from_secs(1))), 60));
    f.deliver_many(12);
    assert_eq!(f.run().await, report(12, 0, 0, 0));
    assert_eq!(f.downloads(), 12);
}

#[tokio::test]
async fn long_429_defers_the_address_keeping_its_progress() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    f.fake.set(|s| (s.rate_limit, s.retry_after) = (Some((5, Duration::from_secs(60))), 60));
    f.deliver_many(12);
    assert_eq!(f.run().await, report(4, 0, 1, 0));
    assert_eq!(f.cursor(a).as_deref(), Some("4"));
    assert_eq!(f.run().await, report(0, 0, 0, 1));
    f.fake.set(|s| s.rate_limit = None);
    lock(&f.sync.backoff).clear();
    assert_eq!(f.run().await, report(8, 0, 0, 0));
    assert_eq!(f.downloads(), 13, "4 + the rejected one + 8");
}

#[tokio::test]
async fn corrupt_envelopes_are_recorded_as_skipped() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let mut corrupt = f.fake.envelope(&f.fake.deliver(a, b"Subject: roto\r\n\r\nx"));
    corrupt[70] ^= 1;
    let bad = [f.fake.deliver_envelope(a, corrupt), f.fake.deliver_envelope(a, vec![1, 1, 0])];
    f.fake.deliver(a, plain("bueno", "x").as_bytes());
    assert_eq!(f.run().await, report(2, 2, 0, 0));
    assert_eq!(f.subjects(a), ["bueno", "roto"]);
    assert_eq!(f.cursor(a).as_deref(), Some("4"));
    assert!(bad.iter().all(|id| f.skip_reason(a, id) == Some(SkipReason::Undecryptable)));
    f.store.reset_sync_cursor(&a.addr_key).unwrap();
    f.run().await;
    assert_eq!(f.downloads(), 4, "skipped ones are not requested again");
}

#[tokio::test]
async fn missing_and_oversized_messages_are_skipped_with_their_reason() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let ids = f.deliver_many(3);
    let big = f.fake.deliver(a, &[b'x'; 5000]);
    f.fake.set(|s| {
        s.broken.insert(ids[1].clone(), 404);
        s.listed_size.insert(big.clone(), 4096);
    });
    assert_eq!(f.run().await, report(2, 2, 0, 0));
    assert_eq!(
        (f.skip_reason(a, &ids[1]), f.skip_reason(a, &big)),
        (Some(SkipReason::NotFound), Some(SkipReason::TooLarge))
    );
    assert_eq!(f.cursor(a).as_deref(), Some("4"));
}

#[tokio::test]
async fn unparseable_message_is_stored_without_fields() {
    let f = fixture(1, QUICK).await;
    f.fake.deliver(&f.boxes[0], b"");
    assert_eq!(f.run().await.stored, 1);
    let stored = f.store.list_messages(&MessageFilter::default()).unwrap();
    assert_eq!(stored[0].parsed, ParsedFields::default());
}

#[tokio::test]
async fn pages_are_followed_up_to_the_limit() {
    let f = fixture(1, SyncConfig { max_pages: 2, ..QUICK }).await;
    let a = &f.boxes[0];
    f.fake.set(|s| s.page_size = 2);
    f.deliver_many(5);
    assert_eq!(f.run().await.stored, 4);
    assert_eq!(f.cursor(a).as_deref(), Some("4"));
    assert_eq!(f.run().await.stored, 1);
    assert_eq!(f.cursor(a).as_deref(), Some("5"));
}

#[tokio::test]
async fn the_round_budget_pauses_without_failing() {
    let f = fixture(1, SyncConfig { round_budget: 2 * (4096 + 62), ..QUICK }).await;
    let a = &f.boxes[0];
    f.deliver_many(3);
    assert_eq!(f.run().await, report(2, 0, 0, 0));
    assert_eq!(f.cursor(a).as_deref(), Some("2"));
    assert_eq!(f.run().await, report(1, 0, 0, 0));
}

#[tokio::test]
async fn cursor_ahead_of_the_server_is_brought_back_once_per_session() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    f.store.set_sync_cursor(&a.addr_key, "50").unwrap();
    f.deliver_many(2);
    assert_eq!(f.run().await.stored, 2);
    assert_eq!(f.cursor(a).as_deref(), Some("2"));
    f.deliver_many(1);
    assert_eq!(f.run().await.stored, 1);
    let lists: Vec<_> =
        f.server.requests().into_iter().filter(|r| r.target.contains("since=")).map(|r| r.target).collect();
    assert!(lists.last().unwrap().ends_with("since=3") && lists[lists.len() - 2].ends_with("since=2"));
}

#[tokio::test]
async fn unreadable_cursor_is_reset() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    f.store.reset_sync_cursor(&a.addr_key).unwrap();
    f.store.set_sync_cursor(&a.addr_key, "no es un número").unwrap();
    f.deliver_many(1);
    assert_eq!(f.run().await, report(1, 0, 0, 0));
    assert_eq!(f.cursor(a).as_deref(), Some("1"));
}

#[tokio::test]
async fn failure_keeps_the_cursor_and_defers_only_that_address() {
    let f = fixture(2, QUICK).await;
    let (a, b) = (&f.boxes[0], &f.boxes[1]);
    f.fake.deliver(a, plain("a1", "x").as_bytes());
    f.fake.deliver(b, plain("b1", "x").as_bytes());
    f.fake.set(|s| s.reject_next = 2);
    assert_eq!(f.run().await, report(1, 0, 1, 0));
    let (failed, ok) = if f.cursor(a).is_none() { (a, b) } else { (b, a) };
    assert_eq!((f.cursor(failed), f.cursor(ok).as_deref()), (None, Some("1")));
    f.fake.deliver(ok, plain("otro", "x").as_bytes());
    assert_eq!(f.run().await, SyncReport { fresh: 1, ..report(1, 0, 0, 1) });
}

#[tokio::test]
async fn deferral_ends_and_success_clears_it() {
    let f = fixture(1, SyncConfig { backoff_base: Duration::from_millis(50), ..QUICK }).await;
    f.fake.set(|s| s.fail_next = 1);
    assert_eq!(f.run().await.failed, 1);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(f.run().await, report(0, 0, 0, 0));
    assert!(lock(&f.sync.backoff).is_empty());
}

#[tokio::test]
async fn backoff_doubles_up_to_the_cap_or_what_the_server_asks() {
    let config = SyncConfig { backoff_base: Duration::from_secs(10), backoff_cap: Duration::from_secs(25), ..QUICK };
    let f = fixture(0, config).await;
    let key = [9; 32];
    let wait = |f: &Fixture| lock(&f.sync.backoff)[&key].not_before.duration_since(Instant::now()).as_secs_f64();
    let waits: Vec<f64> = (0..3)
        .map(|_| {
            f.sync.defer(key, MailError::Protocol);
            wait(&f)
        })
        .collect();
    assert!((9.0..=10.0).contains(&waits[0]) && (19.0..=20.0).contains(&waits[1]) && (24.0..=25.0).contains(&waits[2]));
    f.sync.defer(key, MailError::Busy { retry_after: 100 });
    assert!((99.0..=100.0).contains(&wait(&f)));
    f.sync.defer(key, MailError::Busy { retry_after: u64::MAX });
    assert!(wait(&f) <= 25.0, "an impossible wait does not overflow");
    assert_eq!(lock(&f.sync.backoff)[&key].failures, 5);
}

#[tokio::test]
async fn address_missing_from_the_store_fails() {
    let f = fixture(0, QUICK).await;
    let stranger = TestBox::new(77);
    f.fake.add_box(&stranger);
    f.fake.deliver(&stranger, b"Subject: x\r\n\r\ny");
    let target = SyncTarget { addr_key: stranger.addr_key, address: address(&stranger).display, keys: stranger.keys() };
    assert_eq!(f.sync.sync_all(&[target], &NoRegistry).await.unwrap().failed, 1);
}

#[tokio::test]
async fn rounds_do_not_overlap() {
    let f = fixture(2, QUICK).await;
    let targets = f.targets();
    let running = f.sync.hold_round().await;
    assert!(f.sync.sync_one(&targets[0], &NoRegistry).await.is_none(), "another address waits for its own moment");
    drop(running);
    assert!(f.sync.sync_one(&targets[1], &NoRegistry).await.is_some());
}

/// A round stuck on one address holds only that address.
#[tokio::test]
async fn a_round_stuck_on_one_address_holds_only_that_address() {
    let f = fixture(2, QUICK).await;
    f.fake.deliver(&f.boxes[0], b"Subject: a\r\n\r\nx");
    f.fake.deliver(&f.boxes[1], b"Subject: b\r\n\r\ny");
    let targets = f.targets();
    let stuck = f.sync.hold_mailbox(targets[0].addr_key).await;
    assert!(f.sync.sync_one(&targets[0], &NoRegistry).await.is_none(), "never two rounds of the same address");
    assert_eq!(f.sync.sync_one(&targets[1], &NoRegistry).await.unwrap().report.stored, 1, "the other goes on");
    drop(stuck);
    assert_eq!(f.sync.sync_one(&targets[0], &NoRegistry).await.unwrap().report.stored, 1);
}

/// A round tells when it last received something (a listing page, a message), per address.
#[tokio::test]
async fn a_round_records_its_progress_per_address() {
    let f = fixture(2, QUICK).await;
    f.deliver_many(2);
    let targets = f.targets();
    assert_eq!(f.sync.progress(&targets[0].addr_key), None, "nothing yet");
    let before = Instant::now();
    f.sync.sync_one(&targets[0], &NoRegistry).await.unwrap();
    let after = Instant::now();
    let moved = f.sync.progress(&targets[0].addr_key).expect("pages and messages received");
    assert!(moved >= before && moved <= after);
    assert_eq!(f.sync.progress(&targets[1].addr_key), None, "the other address did not move");
}

/// Rounds of two addresses at the same time share the store: each stores all its mail and keeps its own cursor.
#[tokio::test(flavor = "multi_thread")]
async fn rounds_of_two_addresses_at_once_store_all_their_mail() {
    let f = fixture(2, QUICK).await;
    for i in 0..15 {
        f.fake.deliver(&f.boxes[0], plain(&format!("a{i:02}"), "x").as_bytes());
        f.fake.deliver(&f.boxes[1], plain(&format!("b{i:02}"), "y").as_bytes());
    }
    let targets = f.targets();
    let (a, b) = tokio::join!(f.sync.sync_one(&targets[0], &NoRegistry), f.sync.sync_one(&targets[1], &NoRegistry));
    assert_eq!((a.unwrap().report.stored, b.unwrap().report.stored), (15, 15));
    assert_eq!(f.subjects(&f.boxes[0]), (0..15).map(|i| format!("a{i:02}")).collect::<Vec<_>>());
    assert_eq!(f.subjects(&f.boxes[1]), (0..15).map(|i| format!("b{i:02}")).collect::<Vec<_>>());
    assert_eq!(f.cursor(&f.boxes[0]).as_deref(), Some("15"));
    assert_eq!(f.cursor(&f.boxes[1]).as_deref(), Some("15"));
}

/// An address's read marks wait for a round of that address only.
#[tokio::test]
async fn read_marks_wait_only_for_a_round_of_their_own_address() {
    let f = fixture(2, QUICK).await;
    let targets = f.targets();
    let stuck = f.sync.hold_mailbox(targets[0].addr_key).await;
    let pushing = |target| f.sync.push_marks(target, f.sync.generation(), i64::MAX);
    let other = tokio::time::timeout(Duration::from_secs(5), pushing(&targets[1])).await;
    assert_eq!(other, Ok(Ok(0)), "not held by the other address's round");
    let own = tokio::time::timeout(Duration::from_millis(300), pushing(&targets[0])).await;
    assert!(own.is_err(), "it waits for its own address's round");
    drop(stuck);
    assert_eq!(pushing(&targets[0]).await, Ok(0));
}

#[tokio::test]
async fn stop_waits_for_every_round_in_progress() {
    let f = fixture(2, QUICK).await;
    let stuck = f.sync.hold_mailbox(f.boxes[1].addr_key).await;
    let waiting = tokio::time::timeout(Duration::from_millis(300), f.sync.stop()).await;
    assert!(waiting.is_err(), "a round still uses the store");
    drop(stuck);
    tokio::time::timeout(Duration::from_secs(5), f.sync.stop()).await.unwrap();
}

#[tokio::test]
async fn a_round_fetches_only_its_own_address() {
    let f = fixture(2, QUICK).await;
    f.fake.deliver(&f.boxes[0], b"Subject: a\r\n\r\nx");
    f.fake.deliver(&f.boxes[1], b"Subject: b\r\n\r\ny");
    let targets = f.targets();
    let report = f.sync.sync_one(&targets[0], &NoRegistry).await.unwrap().report;
    assert_eq!(report.stored, 1);
    assert_eq!(f.server.requests().iter().filter(|r| r.target.contains(&hex::encode(f.boxes[1].addr_key))).count(), 0);
}

#[tokio::test]
async fn a_round_says_whether_it_changed_anything() {
    let f = fixture(1, QUICK).await;
    f.deliver_many(1);
    let target = &f.targets()[0];
    assert!(f.sync.sync_one(target, &NoRegistry).await.unwrap().changed_anything(), "new mail stored");
    let nothing = f.sync.sync_one(target, &NoRegistry).await.unwrap();
    assert!(!nothing.changed_anything(), "nothing new: {nothing:?}");
    let verdict = Fetched { verdicts: 1, ..Fetched::default() };
    assert!(verdict.changed_anything(), "a sender verdict is news for the reader");
}

/// The bulletin of news: a listing's tag key is kept for the mailbox, and a round says whether it got
/// everything the mailbox had (what the bulletin's reader counts as collected) and whether it left work behind.
#[tokio::test]
async fn a_round_keeps_the_mailboxs_tag_key_and_says_whether_it_got_everything() {
    let f = fixture(1, QUICK).await;
    let target = &f.targets()[0];
    let addr_key = target.addr_key;
    let kept = || async { f.store.with(move |s| s.bulletin_key(&addr_key)).await.unwrap() };
    // A server without the bulletin: no key, and the round is settled all the same.
    f.deliver_many(1);
    let fetched = f.sync.sync_one(target, &NoRegistry).await.unwrap();
    assert!(fetched.settled && !fetched.unfinished, "{fetched:?}");
    assert_eq!(kept().await, None);
    // With it: the key of the listing, whatever the round then does.
    f.fake.set(|s| s.tag_key = Some(("0a".repeat(8), "0b".repeat(32))));
    let id = f.fake.deliver(&f.boxes[0], b"Subject: x\r\n\r\ny");
    f.fake.set(|s| {
        s.broken.insert(id.clone(), 500);
    });
    let fetched = f.sync.sync_one(target, &NoRegistry).await.unwrap();
    assert!(!fetched.settled && fetched.unfinished, "a message that did not come: {fetched:?}");
    assert_eq!(kept().await.map(|k| (k.id, k.key, k.checked)), Some(([0x0a; 8], [0x0b; 32], None)));
    // Once it comes, the round is settled again.
    f.fake.set(|s| s.broken.clear());
    let fetched = f.sync.sync_one(target, &NoRegistry).await.unwrap();
    assert!(fetched.settled && !fetched.unfinished, "{fetched:?}");
    // Something that is not a key is ignored; a new key replaces the old one.
    f.fake.set(|s| s.tag_key = Some(("zz".into(), "0c".repeat(32))));
    f.sync.sync_one(target, &NoRegistry).await.unwrap();
    assert_eq!(kept().await.map(|k| k.key), Some([0x0b; 32]));
    f.fake.set(|s| s.tag_key = Some(("0d".repeat(8), "0c".repeat(32))));
    f.sync.sync_one(target, &NoRegistry).await.unwrap();
    assert_eq!(kept().await.map(|k| (k.id, k.key)), Some(([0x0d; 8], [0x0c; 32])));
}

/// A stop that comes after the caller read the generation (and then found itself still unlocked) stops the round
/// before it sends anything: the lock race of the mail loop.
#[tokio::test]
async fn a_stop_after_the_generation_was_read_sends_nothing() {
    let f = fixture(1, QUICK).await;
    f.deliver_many(1);
    let target = &f.targets()[0];
    let generation = f.sync.generation();
    f.sync.interrupt();
    let fetched = f.sync.sync_one_since(target, &NoRegistry, generation).await.unwrap();
    assert_eq!(fetched.report, report_zero());
    assert!(f.server.requests().is_empty(), "not even the server time");
}

#[tokio::test]
async fn the_round_deadline_is_respected() {
    let f = fixture(1, SyncConfig { round_timeout: Duration::ZERO, ..QUICK }).await;
    f.deliver_many(1);
    assert_eq!(f.run().await, report(0, 0, 0, 0));
    assert!(f.server.requests().is_empty());
}

#[test]
fn cursor_after_a_partial_page() {
    let entry = |i: u8| ListedMessage { id: format!("{i:032}"), size: 4096, received_at: 0, read: None, origin: None };
    let page = |next| MessagePage { messages: (0..3).map(entry).collect(), next, bulletin: None, drawer: None };
    assert_eq!(cursor_after(10, &page(13), 3), 13);
    assert_eq!(cursor_after(10, &page(13), 1), 11);
    assert_eq!(cursor_after(10, &page(20), 3), 20);
    assert_eq!(cursor_after(10, &page(20), 2), 10, "without contiguity the sequence is unknown");
}

// ---------- Failing messages ----------

#[tokio::test]
async fn a_failing_message_does_not_block_the_rest_and_ends_as_failed() {
    let f = fixture(1, SyncConfig { max_attempts: 4, ..QUICK }).await;
    let a = &f.boxes[0];
    let ids = f.deliver_many(3);
    f.break_message(&ids[1], 500);
    assert_eq!(f.run().await, report(2, 0, 0, 0));
    assert_eq!(f.cursor(a).as_deref(), Some("1"), "the cursor stops at the gap");
    for _ in 0..2 {
        assert_eq!(f.run().await, report(0, 0, 0, 0));
    }
    assert_eq!(f.run().await, report(0, 1, 0, 0));
    assert_eq!(f.skip_reason(a, &ids[1]), Some(SkipReason::Failed));
    assert_eq!(f.cursor(a).as_deref(), Some("3"));
    assert_eq!(f.run().await, report(0, 0, 0, 0));
    assert_eq!(f.downloads(), 3 + 3, "one download per round; neither stored nor `failed` ones repeat in the session");
}

#[tokio::test]
async fn failed_messages_are_retried_by_the_relisting_of_the_next_session() {
    let f = fixture(1, SyncConfig { max_attempts: 1, ..QUICK }).await;
    let a = &f.boxes[0];
    let ids = f.deliver_many(2);
    f.break_message(&ids[0], 503);
    f.run().await;
    assert_eq!(f.skip_reason(a, &ids[0]), Some(SkipReason::Failed));
    f.fake.set(|s| s.broken.clear());
    let next_session = f.sync_for(&f.server.base, QUICK);
    assert_eq!(next_session.sync_all(&f.targets(), &NoRegistry).await.unwrap().stored, 1);
    assert_eq!(f.skip_reason(a, &ids[0]), None, "stored: its attempts row is deleted");
}

#[tokio::test]
async fn definitive_skips_are_not_retried_by_the_relisting() {
    let f = fixture(1, QUICK).await;
    let ids = f.deliver_many(1);
    f.break_message(&ids[0], 404);
    f.run().await;
    f.fake.set(|s| s.broken.clear());
    f.sync_for(&f.server.base, QUICK).sync_all(&f.targets(), &NoRegistry).await.unwrap();
    assert_eq!(f.downloads(), 1);
}

#[tokio::test]
async fn the_cursor_never_jumps_over_a_pending_message() {
    let f = fixture(1, SyncConfig { max_pages: 2, max_attempts: 100, ..QUICK }).await;
    let a = &f.boxes[0];
    f.fake.set(|s| s.page_size = 2);
    let ids = f.deliver_many(5);
    f.break_message(&ids[1], 500);
    assert_eq!((f.run().await.stored, f.cursor(a)), (3, Some("1".into())));
    assert_eq!((f.run().await.stored, f.cursor(a)), (1, Some("1".into())));
    f.fake.set(|s| s.broken.clear());
    assert_eq!((f.run().await.stored, f.cursor(a)), (1, Some("5".into())));
}

#[tokio::test]
async fn several_transient_failures_in_a_row_stop_the_address() {
    let f = fixture(1, QUICK).await;
    for id in f.deliver_many(5) {
        f.break_message(&id, 500);
    }
    assert_eq!(f.run().await, report(0, 0, 1, 0));
    assert_eq!(f.downloads(), 3);
}

#[tokio::test]
async fn an_attempt_counts_only_if_the_previous_one_is_old_enough() {
    for (spacing, skipped) in [(Duration::ZERO, 1), (Duration::from_secs(600), 0)] {
        let f = fixture(1, SyncConfig { max_attempts: 2, attempt_spacing: spacing, ..QUICK }).await;
        let ids = f.deliver_many(1);
        f.break_message(&ids[0], 500);
        let skipped_in_two_rounds = f.run().await.skipped + f.run().await.skipped;
        assert_eq!(skipped_in_two_rounds, skipped, "{spacing:?}");
    }
}

#[tokio::test]
async fn a_message_that_killed_the_analyzer_is_stored_unparsed() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let id = f.fake.deliver(a, MULTIPART.as_bytes());
    f.store.set_meta("mail.parsing.sync", &[&a.addr_key[..], id.as_bytes()].concat()).unwrap();
    assert_eq!(f.run().await.stored, 1);
    let stored = f.store.list_messages(&MessageFilter::default()).unwrap();
    assert_eq!(stored[0].parsed, ParsedFields::default());
}

// ---------- Stop and deadline ----------

/// A server that gives the time and then never answers.
async fn hanging_server() -> TestServer {
    TestServer::start(|r| {
        if r.target == "/v1/time" { Reply::new(200).body("{\"time\":1800000000}") } else { Reply::hang() }
    })
    .await
}

#[tokio::test]
async fn stop_interrupts_a_request_in_flight() {
    let f = fixture(1, QUICK).await;
    let server = hanging_server().await;
    let sync = f.sync_for(&server.base, QUICK);
    let targets = f.targets();
    let started = Instant::now();
    let stopper = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        sync.stop().await;
    };
    let (report, ()) = tokio::join!(sync.sync_one(&targets[0], &NoRegistry), stopper);
    assert_eq!(report.unwrap().report, report_zero());
    assert!(started.elapsed() < Duration::from_secs(8));
}

fn report_zero() -> SyncReport {
    SyncReport::default()
}

#[tokio::test]
async fn the_round_deadline_cuts_a_request_in_flight() {
    let f = fixture(1, QUICK).await;
    let server = hanging_server().await;
    let sync = f.sync_for(&server.base, SyncConfig { round_timeout: Duration::from_millis(300), ..QUICK });
    let started = Instant::now();
    assert_eq!(sync.sync_all(&f.targets(), &NoRegistry).await.unwrap(), report_zero());
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[tokio::test]
async fn stop_without_a_round_does_not_affect_the_next_one() {
    let f = fixture(1, QUICK).await;
    f.deliver_many(1);
    f.sync.stop().await;
    assert_eq!(f.run().await.stored, 1);
}

#[tokio::test]
async fn a_pending_message_is_downloaded_once_per_round() {
    let f = fixture(1, SyncConfig { max_attempts: 100, ..QUICK }).await;
    let ids = f.deliver_many(2);
    f.break_message(&ids[0], 500);
    f.run().await;
    assert_eq!(f.downloads(), 2, "the cursor pass and the relisting do not request it twice");
}

/// An address that always fails (three messages the server will not give) does not hide new mail of the others.
#[tokio::test]
async fn new_mail_counts_for_an_address_even_while_another_keeps_failing() {
    let f = fixture(2, SyncConfig { max_attempts: 100, ..QUICK }).await;
    let (a, b) = (&f.boxes[0], &f.boxes[1]);
    f.fake.deliver(a, plain("atrasado", "x").as_bytes());
    for i in 0..3 {
        let id = f.fake.deliver(b, plain(&format!("roto {i}"), "x").as_bytes());
        f.break_message(&id, 500);
    }
    let first = f.run().await;
    assert_eq!((first.stored, first.failed, first.fresh), (1, 1, 0), "the backlog is not new");
    f.fake.deliver(a, plain("nuevo", "x").as_bytes());
    let second = f.run().await;
    assert_eq!((second.stored, second.deferred, second.fresh), (1, 1, 1));
}

/// An address added mid-session (restored or created) brings older mail, which is not new. After its first clean pass,
/// what arrives is.
#[tokio::test]
async fn an_address_added_mid_session_counts_only_after_its_first_clean_pass() {
    let f = fixture(2, QUICK).await;
    let (a, b) = (&f.boxes[0], &f.boxes[1]);
    let targets = f.targets();
    f.sync.sync_all(&targets[..1], &NoRegistry).await.unwrap();
    f.fake.deliver(b, plain("viejo 1", "x").as_bytes());
    f.fake.deliver(b, plain("viejo 2", "x").as_bytes());
    f.fake.deliver(a, plain("nuevo para a", "x").as_bytes());
    let joined = f.run().await;
    assert_eq!((joined.stored, joined.fresh), (3, 1));
    f.fake.deliver(b, plain("nuevo para b", "x").as_bytes());
    let next = f.run().await;
    assert_eq!((next.stored, next.fresh), (1, 1));
}

/// A pass that stops at `max_pages` has not reached the end: the rest is backlog.
#[tokio::test]
async fn an_address_is_not_caught_up_until_its_pass_reaches_the_end() {
    let f = fixture(1, SyncConfig { max_pages: 1, ..QUICK }).await;
    f.fake.set(|s| s.page_size = 1);
    f.deliver_many(2);
    assert_eq!(f.run().await.stored, 1);
    let rest = f.run().await;
    assert_eq!((rest.stored, rest.fresh), (1, 0));
}

/// Unlocking creates another `MailSync`: what arrived meanwhile is backlog, even if it was caught up before.
#[tokio::test]
async fn a_new_session_starts_without_fresh_mail() {
    let f = fixture(1, QUICK).await;
    f.run().await;
    f.deliver_many(1);
    let again = f.sync_for(&f.server.base, QUICK);
    let report = again.sync_all(&f.targets(), &NoRegistry).await.unwrap();
    assert_eq!((report.stored, report.fresh), (1, 0));
}

/// An address that the bulletin of news gives without news in a new session is never fetched, so its pass never
/// reaches the end: it counts as caught up all the same, and the first mail that comes after is new (with its sound).
/// Mail that came while the app was closed is not given as quiet by the bulletin, and stays backlog.
#[tokio::test]
async fn an_address_the_bulletin_gives_as_quiet_counts_its_next_mail_as_new() {
    let f = fixture(2, QUICK).await;
    let (a, b) = (&f.boxes[0], &f.boxes[1]);
    f.run().await;
    f.fake.deliver(b, plain("mientras estaba cerrada", "x").as_bytes());
    let again = f.sync_for(&f.server.base, QUICK);
    again.quiet(a.addr_key);
    f.fake.deliver(a, plain("nuevo", "x").as_bytes());
    let report = again.sync_all(&f.targets(), &NoRegistry).await.unwrap();
    assert_eq!((report.stored, report.fresh), (2, 1), "only the one after the quiet bulletin is new");
}

// ---------- forged senders (not end-to-end, yet from our mail domain) ----------

fn from(header: &str, subject: &str) -> String {
    format!("{header}\r\nSubject: {subject}\r\n\r\nx\r\n")
}

#[tokio::test]
async fn mail_that_claims_our_domain_without_being_end_to_end_is_dropped_unseen() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let forged: Vec<String> = [
        "From: luis@nightmail.local",
        "From: Luis <luis@nightmail.local>",
        "From: Banco <ana@mail.nightmail.local>",
        "From: Ana <ANA@NightMail.Local>",
        "From: ana@nightmail.local.",
        "From: a@example.org\r\nFrom: Ana <ana@nightmail.local>",
        "From: a@example.org\r\nSender: ana@nightmail.local",
        "From: a@example.org\r\nReply-To: Ana <ana@nightmail.local>",
        "From: a@example.org\r\nResent-From: ana@nightmail.local",
        "From: Lista: a@example.org, ana@nightmail.local;",
        "From: Ana <ana@nightmail\u{200B}.local>",
    ]
    .iter()
    .enumerate()
    .map(|(i, header)| f.fake.deliver(a, from(header, &format!("falso {i}")).as_bytes()))
    .collect();
    let kept = [
        "From: a@example.org",
        "From: \"luis@nightmail.local\" <luis@example.org>",
        "From: luis@nightmail.local.example.org",
        "From: luis@notnightmail.local",
        "From: luis@nightmail.localhost",
    ];
    for (i, header) in kept.iter().enumerate() {
        f.fake.deliver(a, from(header, &format!("bueno {i}")).as_bytes());
    }
    assert_eq!(f.run().await, report(kept.len(), forged.len(), 0, 0));
    assert_eq!(f.subjects(a), (0..kept.len()).map(|i| format!("bueno {i}")).collect::<Vec<_>>());
    assert!(forged.iter().all(|id| f.skip_reason(a, id) == Some(SkipReason::ForgedSender)));
    assert_eq!(f.cursor(a).as_deref(), Some("16"), "they do not hold the cursor back");
    // Definitive: neither the cursor nor a new session's relisting downloads them again.
    let downloads = f.downloads();
    f.store.reset_sync_cursor(&a.addr_key).unwrap();
    f.sync_for(&f.server.base, QUICK).sync_all(&f.targets(), &NoRegistry).await.unwrap();
    assert_eq!(f.downloads(), downloads);
    assert!(f.server.requests().iter().all(|r| r.method != "DELETE"), "no reply, bounce or deletion");
}

#[tokio::test]
async fn our_domain_is_the_one_sync_was_given() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    f.fake.deliver(a, from("From: ana@nightmail-test.com", "otra red").as_bytes());
    assert_eq!(f.run().await, report(1, 0, 0, 0));
    let other = f.sync_for(&f.server.base, QUICK);
    let other = MailSync { mail_domain: Arc::from("nightmail-test.com"), ..other };
    f.fake.deliver(a, from("From: ana@nightmail-test.com", "falso").as_bytes());
    assert_eq!(other.sync_all(&f.targets(), &NoRegistry).await.unwrap().skipped, 1);
    assert_eq!(f.subjects(a), ["otra red"]);
}

/// Read state of each message of the first address, by server id.
fn read_states(f: &Fixture) -> Vec<(String, bool)> {
    let filter = MessageFilter { addr_key: Some(f.boxes[0].addr_key), ..MessageFilter::default() };
    let mut states: Vec<_> = f.store.list_messages(&filter).unwrap().into_iter().map(|m| (m.server_id, m.is_read)).collect();
    states.sort();
    states
}

/// A restore takes the read state the server keeps for each message; where it keeps none, mail from before the
/// restore is read (L1).
#[tokio::test]
async fn a_restore_takes_the_servers_read_marks_and_falls_back_to_the_restore_moment() {
    let f = fixture(1, QUICK).await;
    let ids = f.deliver_many(3); // received at 0, 7200 and 14400
    f.fake.set(|s| {
        s.read.insert(ids[0].clone(), false);
        s.read.insert(ids[1].clone(), true);
    });
    f.store.mark_restored(20_000).unwrap();
    f.run().await;
    let mut expected = vec![(ids[0].clone(), false), (ids[1].clone(), true), (ids[2].clone(), true)];
    expected.sort();
    assert_eq!(read_states(&f), expected);
    assert!(!f.store.has_read_marks(&f.boxes[0].addr_key, i64::MAX).unwrap(), "what the server said is not sent back");
}

/// The marks waiting go up in one session, signed, and are forgotten; with none, not one request.
#[tokio::test]
async fn waiting_read_marks_go_up_and_are_forgotten() {
    let f = fixture(1, QUICK).await;
    let ids = f.deliver_many(2);
    f.run().await;
    let target = &f.targets()[0];
    let before = f.server.requests().len();
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(0));
    assert_eq!(f.server.requests().len(), before, "nothing waiting: nothing sent");
    let filter = MessageFilter { addr_key: Some(target.addr_key), ..MessageFilter::default() };
    let local: Vec<i64> = f.store.list_messages(&filter).unwrap().iter().map(|m| m.id).collect();
    f.store.set_flags_many(&local, &crate::store::MessageFlags { is_read: Some(true), ..Default::default() }).unwrap();
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(2));
    assert_eq!((f.fake.read_mark(&ids[0]), f.fake.read_mark(&ids[1])), (Some(true), Some(true)));
    assert_eq!(f.fake.read_requests().len(), 1, "one request for both");
    assert!(!f.store.has_read_marks(&target.addr_key, i64::MAX).unwrap());
}

/// Marks that do not go up (a stop, a failure) stay for a later try.
#[tokio::test]
async fn read_marks_that_do_not_go_up_stay() {
    let f = fixture(1, QUICK).await;
    f.deliver_many(1);
    f.run().await;
    let target = &f.targets()[0];
    let filter = MessageFilter { addr_key: Some(target.addr_key), ..MessageFilter::default() };
    let id = f.store.list_messages(&filter).unwrap()[0].id;
    f.store.set_flags(id, &crate::store::MessageFlags { is_read: Some(true), ..Default::default() }).unwrap();
    let generation = f.sync.generation();
    f.sync.interrupt();
    assert_eq!(
        f.sync.push_marks(target, generation, i64::MAX).await,
        Err(MailError::Transport(TransportError::Interrupted))
    );
    f.fake.set(|s| s.fail_next = 1);
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Err(MailError::Protocol));
    assert!(f.fake.read_requests().is_empty());
    assert!(f.store.has_read_marks(&target.addr_key, i64::MAX).unwrap());
}

/// Only marks old enough go; a mark whose id the server could never take is dropped and does not hold the rest.
#[tokio::test]
async fn only_old_enough_marks_go_and_a_bad_id_does_not_block_the_queue() {
    let f = fixture(1, QUICK).await;
    let ids = f.deliver_many(2);
    f.run().await;
    let target = &f.targets()[0];
    let filter = MessageFilter { addr_key: Some(target.addr_key), ..MessageFilter::default() };
    let local: Vec<i64> = f.store.list_messages(&filter).unwrap().iter().map(|m| m.id).collect();
    f.store.set_flags_many(&local, &crate::store::MessageFlags { is_read: Some(true), ..Default::default() }).unwrap();
    let five_minutes_ago = local_now() - 300;
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), five_minutes_ago).await, Ok(0), "too young");
    assert!(f.fake.read_requests().is_empty());
    f.store.rename_server_id(&target.addr_key, &ids[0], "no-hex").unwrap();
    // Well past the five minutes: the system clock may step back a few seconds meanwhile (it does under WSL).
    f.store.age_read_marks(360).unwrap();
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), five_minutes_ago).await, Ok(1));
    assert_eq!(f.fake.read_mark(&ids[1]), Some(true));
    assert!(!f.store.has_read_marks(&target.addr_key, i64::MAX).unwrap(), "the bad one is gone too");
}

// ---------- Deletions on the wire ----------

/// The local id of the first address's message with that server id.
fn local_id(f: &Fixture, server_id: &str) -> i64 {
    let addr_key = Some(f.boxes[0].addr_key);
    let filter = MessageFilter { addr_key, include_deleted: true, ..MessageFilter::default() };
    f.store.list_messages(&filter).unwrap().into_iter().find(|m| m.server_id == server_id).unwrap().id
}

fn delete_here(f: &Fixture, server_ids: &[String]) {
    let ids: Vec<i64> = server_ids.iter().map(|id| local_id(f, id)).collect();
    f.store.set_flags_many(&ids, &crate::store::MessageFlags { deleted: Some(true), ..Default::default() }).unwrap();
}

fn time_requests(f: &Fixture) -> usize {
    f.server.requests().iter().filter(|r| r.target == "/v1/time").count()
}

/// Design test 22: read and delete marks go up in one session; the server deletes the mail, and here its content is
/// wiped once it confirms.
#[tokio::test]
async fn read_and_delete_marks_go_in_one_session_and_a_confirmed_delete_wipes_the_mail() {
    let f = fixture(1, QUICK).await;
    let ids = f.deliver_many(3);
    f.run().await;
    let target = &f.targets()[0];
    let read = crate::store::MessageFlags { is_read: Some(true), ..Default::default() };
    f.store.set_flags(local_id(&f, &ids[0]), &read).unwrap();
    delete_here(&f, &ids[1..]);
    let sessions = time_requests(&f);
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(3));
    assert_eq!(time_requests(&f), sessions + 1, "one session for both kinds");
    assert_eq!(f.fake.read_mark(&ids[0]), Some(true));
    assert!(f.fake.is_deleted(&ids[1]) && f.fake.is_deleted(&ids[2]) && !f.fake.is_deleted(&ids[0]));
    let mut asked = ids[1..].to_vec();
    asked.sort();
    let path = format!("/v1/box/{}/delete?ids={}", hex::encode(target.addr_key), asked.concat());
    assert_eq!(f.fake.delete_requests(), [path], "one request for both, in server-id order");
    assert!(!f.store.has_marks(&target.addr_key, i64::MAX, true).unwrap(), "nothing left to send");
    for id in &ids[1..] {
        let mail = f.store.get_message(local_id(&f, id)).unwrap().unwrap();
        assert!(mail.raw.is_empty() && mail.summary.parsed.subject.is_none(), "wiped once the server confirmed");
    }
    assert_eq!(f.subjects(&f.boxes[0]), ["m00"]);
    assert_eq!(f.run().await, report(0, 0, 0, 0), "the server no longer lists them, nothing comes back");
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(0));
}

/// Design test 22: a server without deletions (`404`) still takes the read marks; the deletes stay here, are not asked
/// again in this session, and go once asked again (an unlock).
#[tokio::test]
async fn a_server_without_deletions_still_takes_read_marks_and_the_deletes_wait() {
    let f = fixture(1, QUICK).await;
    let ids = f.deliver_many(3);
    f.run().await;
    let target = &f.targets()[0];
    f.fake.set(|s| s.no_deletes = true);
    let read = crate::store::MessageFlags { is_read: Some(true), ..Default::default() };
    f.store.set_flags(local_id(&f, &ids[0]), &read).unwrap();
    delete_here(&f, &ids[1..2]);
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(1), "the read mark only");
    assert_eq!(f.fake.read_mark(&ids[0]), Some(true));
    assert!(!f.fake.is_deleted(&ids[1]));
    assert!(f.store.has_delete_marks(&target.addr_key, i64::MAX).unwrap(), "kept for later");
    assert!(!f.store.get_message(local_id(&f, &ids[1])).unwrap().unwrap().raw.is_empty(), "not wiped");
    let before = f.server.requests().len();
    f.store.set_flags(local_id(&f, &ids[2]), &read).unwrap();
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(1));
    let asked: Vec<String> = f.server.requests()[before..].iter().map(|r| r.target.clone()).collect();
    assert!(asked.iter().all(|path| !path.contains("/delete?")), "not asked again in this session: {asked:?}");
    let before = f.server.requests().len();
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(0));
    assert_eq!(f.server.requests().len(), before, "deletes alone, refused: not one request");
    f.fake.set(|s| s.no_deletes = false);
    f.sync.ask_deletes_again();
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(1));
    assert!(f.fake.is_deleted(&ids[1]));
    assert!(!f.store.has_marks(&target.addr_key, i64::MAX, true).unwrap());
}

/// A delete that fails (a server error, a stop) stays for a later try and wipes nothing; only marks old enough go, at
/// most 60 ids per request.
#[tokio::test]
async fn deletes_that_do_not_go_stay_and_the_rest_go_sixty_at_a_time() {
    let f = fixture(1, QUICK).await;
    let ids = f.deliver_many(61);
    f.run().await;
    let target = &f.targets()[0];
    delete_here(&f, &ids);
    let five_minutes_ago = local_now() - 300;
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), five_minutes_ago).await, Ok(0), "too young");
    // Well past the five minutes: the system clock may step back a few seconds meanwhile (it does under WSL).
    f.store.age_delete_marks(360).unwrap();
    f.fake.set(|s| s.fail_next = 1);
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), five_minutes_ago).await, Err(MailError::Protocol));
    let generation = f.sync.generation();
    f.sync.interrupt();
    assert_eq!(
        f.sync.push_marks(target, generation, five_minutes_ago).await,
        Err(MailError::Transport(TransportError::Interrupted))
    );
    assert!(f.fake.delete_requests().is_empty());
    assert_eq!(f.store.pending_delete_marks(&target.addr_key, i64::MAX, 100).unwrap().len(), 61, "all kept");
    assert!(!f.store.get_message(local_id(&f, &ids[0])).unwrap().unwrap().raw.is_empty(), "nothing wiped");
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), five_minutes_ago).await, Ok(61));
    let sizes: Vec<usize> =
        f.fake.delete_requests().iter().map(|path| path.split_once("ids=").unwrap().1.len() / 32).collect();
    assert_eq!(sizes, [60, 1]);
    assert!(ids.iter().all(|id| f.fake.is_deleted(id)));
}

/// Design test 24 (F13): the newest mail deleted on the server leaves the next session's relist ending below the
/// saved cursor. The cursor moves back quietly and the next delivery, with a higher `seq`, is fetched.
#[tokio::test]
async fn deleting_the_newest_mail_moves_the_cursor_back_and_the_next_mail_still_comes() {
    let f = fixture(1, QUICK).await;
    let ids = f.deliver_many(3);
    f.run().await;
    let (tb, target) = (&f.boxes[0], &f.targets()[0]);
    assert_eq!(f.cursor(tb).as_deref(), Some("3"));
    delete_here(&f, &ids[2..]);
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(1));
    let next_session = f.sync_for(&f.server.base, QUICK);
    assert_eq!(next_session.sync_all(&f.targets(), &NoRegistry).await.unwrap(), report(0, 0, 0, 0));
    assert_eq!(f.cursor(tb).as_deref(), Some("2"), "back to the last mail the server still has");
    f.fake.deliver(tb, plain("nuevo", "x").as_bytes());
    assert_eq!(next_session.sync_all(&f.targets(), &NoRegistry).await.unwrap().stored, 1);
    assert_eq!(f.subjects(tb), ["m00", "m01", "nuevo"]);
    assert_eq!(f.cursor(tb).as_deref(), Some("4"), "its `seq` is new, never the deleted one's");
}

/// The server lets everything in a mailbox go 60 days after it came (`NIGHTMAIL_DRAWER=on`): what is stored here,
/// received or sent, stays whole, in the same session and in a new one, with the setting that empties the server or
/// without it, and new mail still comes.
#[tokio::test]
async fn mail_that_expires_on_the_server_stays_whole_on_this_device() {
    for holding in [false, true] {
        let f = fixture(1, QUICK).await;
        f.store.set_holding_enabled(holding).unwrap();
        let session = || f.sync_for(&f.server.base, QUICK).with_holding(drawer_tests::sole(Some(false)));
        let tb = &f.boxes[0];
        let mut ids = f.deliver_many(3);
        ids.push(f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 1, "Enviado")));
        let first = session();
        first.sync_all(&f.targets(), &NoRegistry).await.unwrap();
        let bodies = || -> Vec<_> {
            ids[..3].iter().map(|id| f.store.get_message(local_id(&f, id)).unwrap().unwrap().raw).collect()
        };
        let before = bodies();
        assert!(before.iter().all(|raw| !raw.is_empty()));
        f.fake.expire(&ids);
        first.sync_all(&f.targets(), &NoRegistry).await.unwrap();
        let next = session();
        next.sync_all(&f.targets(), &NoRegistry).await.unwrap();
        next.push_marks(&f.targets()[0], next.generation(), i64::MAX).await.unwrap();
        assert_eq!(f.subjects(tb), ["m00", "m01", "m02"]);
        assert!(bodies() == before);
        assert_eq!(sent_subjects(&f).len(), 1);
        f.fake.deliver(tb, plain("nuevo", "x").as_bytes());
        next.sync_all(&f.targets(), &NoRegistry).await.unwrap();
        assert_eq!(f.subjects(tb), ["m00", "m01", "m02", "nuevo"]);
    }
}

/// A delete mark whose id the server could never take is dropped, and the others still go.
#[tokio::test]
async fn a_delete_mark_with_an_invalid_id_is_dropped_and_the_rest_go() {
    let f = fixture(1, QUICK).await;
    let ids = f.deliver_many(2);
    f.run().await;
    let target = &f.targets()[0];
    f.store.rename_server_id(&target.addr_key, &ids[0], "no-hex").unwrap();
    delete_here(&f, &["no-hex".to_owned(), ids[1].clone()]);
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(1));
    let path = format!("/v1/box/{}/delete?ids={}", hex::encode(target.addr_key), ids[1]);
    assert_eq!(f.fake.delete_requests(), [path], "only the good one is asked");
    assert!(f.store.pending_delete_marks(&target.addr_key, i64::MAX, 10).unwrap().is_empty(), "the bad one is gone");
}

/// Read marks that use up the requests of one go leave the deletes for the next moment.
#[tokio::test]
async fn read_marks_that_use_the_budget_leave_the_deletes_for_the_next_moment() {
    let f = fixture(1, SyncConfig { max_mark_requests: 1, ..QUICK }).await;
    let ids = f.deliver_many(2);
    f.run().await;
    let target = &f.targets()[0];
    let read = crate::store::MessageFlags { is_read: Some(true), ..Default::default() };
    f.store.set_flags(local_id(&f, &ids[0]), &read).unwrap();
    delete_here(&f, &ids[1..]);
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(1), "the read mark only");
    assert_eq!(f.fake.read_mark(&ids[0]), Some(true));
    assert!(f.fake.delete_requests().is_empty());
    assert!(f.store.has_delete_marks(&target.addr_key, i64::MAX).unwrap(), "kept for the next moment");
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(1), "then the delete");
    assert!(f.fake.is_deleted(&ids[1]));
}

/// A deleted sent mail's copy envelope goes from the server through `push_marks`, and what was kept about it here
/// (the envelope, its members, its read mark) goes with it.
#[tokio::test]
async fn a_deleted_sent_mails_copy_envelope_goes_from_the_server_and_is_forgotten() {
    let f = fixture(1, QUICK).await;
    let (tb, target) = (&f.boxes[0], &f.targets()[0]);
    let mail = NewSentMessage {
        message_id: [1; 16],
        addr_key: tb.addr_key,
        from_addr: address(tb).display,
        to_addr: "bob@nightmail.local".into(),
        subject: "Enviado 1".into(),
        body: Zeroizing::new("Hola, Bob.".into()),
        sent_at: 1_900_000_000,
        in_reply_to: None,
    };
    let sent_id = f.store.insert_sent(&mail).unwrap().id();
    f.store.mark_sent_with_batch_copy(sent_id, &[0xb0; 32], 100, 500).unwrap();
    f.store.copies_delivered(&[sent_id], 600).unwrap();
    let copy = f.fake.deliver_envelope(tb, sent_batch((tb, tb, tb), &[1]));
    f.sync.sync_one(target, &NoRegistry).await.unwrap();
    assert_eq!(f.store.copy_envelope_rows(&tb.addr_key).unwrap(), (1, 1, 1), "recorded, its read mark set ahead");
    f.store.delete_sent_with(sent_id, 700, 900).unwrap();
    assert_eq!(f.store.pending_delete_marks(&tb.addr_key, i64::MAX, 10).unwrap(), std::slice::from_ref(&copy));
    assert_eq!(f.sync.push_marks(target, f.sync.generation(), i64::MAX).await, Ok(1));
    assert!(f.fake.is_deleted(&copy));
    assert_eq!(f.store.copy_envelope_rows(&tb.addr_key).unwrap(), (0, 0, 0), "nothing kept about it");
    assert!(f.store.pending_delete_marks(&tb.addr_key, i64::MAX, 10).unwrap().is_empty());
}

// ---------- Sent copies ----------

/// Mail `id` from `tb` (written `sender`) to Bob.
fn to_bob<'a>(tb: &TestBox, sender: &'a str, id: u8, subject: &'a str) -> crate::mail::e2e::OutgoingMail<'a> {
    crate::mail::e2e::OutgoingMail {
        message_id: [id; 16],
        date: 1_900_000_000,
        sender: Party { addr_key: tb.addr_key, address: sender },
        recipients: &[Party { addr_key: [0xb0; 32], address: "bob@nightmail.local" }],
        in_reply_to: None,
        subject,
        body: "Hola, Bob.",
    }
}

/// A mail from `tb` to Bob, as a copy signed with `signer`'s key and sealed to `to`.
fn sent_copy((tb, signer, to): (&TestBox, &TestBox, &TestBox), id: u8, subject: &str) -> Vec<u8> {
    let sender = address(tb).display;
    let mail = to_bob(tb, &sender, id, subject);
    to.seal(&crate::mail::e2e::sign_sent_copy(&signer.auth_seed, &mail).unwrap())
}

/// Mails `ids` from `tb` to Bob (subject «Enviado <id>»), as a batch signed with `signer`'s key and sealed to `to`.
fn sent_batch((tb, signer, to): (&TestBox, &TestBox, &TestBox), ids: &[u8]) -> Vec<u8> {
    let sender = address(tb).display;
    let sign = |&id: &u8| {
        let subject = format!("Enviado {id}");
        crate::mail::e2e::sign_mail(&signer.auth_seed, &to_bob(tb, &sender, id, &subject)).unwrap()
    };
    let mails: Vec<_> = ids.iter().map(sign).collect();
    to.seal(&crate::mail::e2e::sign_sent_batch(&signer.auth_seed, &tb.addr_key, &mails).unwrap())
}

fn sent_subjects(f: &Fixture) -> Vec<(String, String, crate::store::SentState)> {
    let list = f.store.list_sent(&crate::store::SentFilter::default()).unwrap();
    list.into_iter().map(|m| (m.subject, m.to_addr, m.state)).collect()
}

#[tokio::test]
async fn a_copy_of_our_own_sent_mail_goes_back_to_sent_never_to_the_inbox() {
    let f = fixture(1, QUICK).await;
    let tb = &f.boxes[0];
    let id = f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 1, "Enviado"));
    let report = f.run().await;
    assert_eq!((report.stored, report.skipped, report.fresh), (0, 0, 0), "no new mail to tell");
    let sent = crate::store::SentState::Sent;
    assert_eq!(sent_subjects(&f), [("Enviado".into(), "bob@nightmail.local".into(), sent)]);
    assert!(f.subjects(tb).is_empty() && f.store.list_messages(&MessageFilter::default()).unwrap().is_empty());
    let stored = f.store.list_sent(&crate::store::SentFilter::default()).unwrap().remove(0);
    assert_eq!((stored.message_id, stored.sent_at, stored.addr_key), ([1; 16], 1_900_000_000, tb.addr_key));

    // A second copy of the same mail (a retry that reached the server twice) and the same envelope again.
    f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 1, "Enviado"));
    let downloads = f.downloads();
    f.run().await;
    f.sync_for(&f.server.base, QUICK).sync_all(&f.targets(), &NoRegistry).await.unwrap();
    assert_eq!(f.downloads(), downloads + 1, "each envelope downloaded once, even by a new session's relisting");
    assert_eq!(sent_subjects(&f).len(), 1, "deduplicated by Message-ID");
    assert_eq!(f.skip_reason(tb, &id), None);
    let marks = f.store.pending_read_marks(&tb.addr_key, i64::MAX, 10).unwrap();
    assert_eq!(marks.len(), 2, "each copy gets a read mark for the server, like a mail read");
    assert!(marks.iter().any(|mark| mark.server_id == id && mark.is_read));
}

/// A copy that puts a sent mail back in «Sent» is a change for the screen («Enviados» reads it again), but not new
/// mail (no notice). The same copy seen again changes nothing.
#[tokio::test]
async fn a_restored_copy_makes_the_round_report_a_change() {
    let f = fixture(1, QUICK).await;
    let tb = &f.boxes[0];
    f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 1, "Enviado"));
    let target = &f.targets()[0];
    let fetched = f.sync.sync_one(target, &NoRegistry).await.unwrap();
    assert_eq!(fetched.sent_restored, 1);
    assert!(fetched.changed_anything(), "«Enviados» has to read again");
    assert_eq!((fetched.report.stored, fetched.report.fresh), (0, 0), "not new mail: {fetched:?}");
    f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 1, "Enviado"));
    let again = f.sync.sync_one(target, &NoRegistry).await.unwrap();
    assert_eq!(again.sent_restored, 0);
    assert!(!again.changed_anything(), "already in «Sent»: {again:?}");
}

#[tokio::test]
async fn a_copy_not_signed_by_our_own_key_is_dropped_unseen() {
    let f = fixture(2, QUICK).await;
    let (mine, other) = (&f.boxes[0], &f.boxes[1]);
    let forged = f.fake.deliver_envelope(mine, sent_copy((mine, other, mine), 1, "Falso"));
    // A genuine copy of another address's mail, re-sealed to us.
    let foreign = f.fake.deliver_envelope(mine, sent_copy((other, other, mine), 2, "Ajeno"));
    let report = f.run().await;
    assert_eq!(report.skipped, 2);
    assert_eq!(f.skip_reason(mine, &forged), Some(SkipReason::ForgedSender));
    assert_eq!(f.skip_reason(mine, &foreign), Some(SkipReason::ForgedSender));
    assert!(sent_subjects(&f).is_empty() && f.subjects(mine).is_empty());
}

// ---------- Sent batches ----------

/// The sent mails in «Sent», by subject.
fn sent_titles(f: &Fixture) -> Vec<String> {
    let mut titles: Vec<String> = sent_subjects(f).into_iter().map(|(subject, _, _)| subject).collect();
    titles.sort();
    titles
}

/// Test 20: a restore takes single copies and batches alike; a mail held by two envelopes comes back once, and the
/// round counts every mail it put back.
#[tokio::test]
async fn a_restore_brings_back_single_copies_and_batches_each_mail_once() {
    let f = fixture(1, QUICK).await;
    let tb = &f.boxes[0];
    let single = f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 1, "Enviado 1"));
    let first = f.fake.deliver_envelope(tb, sent_batch((tb, tb, tb), &[2, 3]));
    // A batch delivered again after a lost answer, plus a later mail.
    let second = f.fake.deliver_envelope(tb, sent_batch((tb, tb, tb), &[3, 4]));
    let fetched = f.sync.sync_one(&f.targets()[0], &NoRegistry).await.unwrap();
    assert_eq!(fetched.sent_restored, 4, "every mail put back, the overlap once");
    assert!(fetched.changed_anything());
    assert_eq!((fetched.report.stored, fetched.report.skipped, fetched.report.fresh), (0, 0, 0), "never new mail");
    assert_eq!(sent_titles(&f), ["Enviado 1", "Enviado 2", "Enviado 3", "Enviado 4"]);
    assert!(f.store.list_messages(&MessageFilter::default()).unwrap().is_empty(), "nothing in the inbox");
    let restored = f.store.list_sent(&crate::store::SentFilter::default()).unwrap();
    assert!(restored.iter().all(|m| m.state == crate::store::SentState::Sent && m.to_addr == "bob@nightmail.local"));
    assert!(f.store.copy_batches().unwrap().is_empty(), "on the server already: nothing to upload again");
    assert_eq!(f.store.backup_counts().unwrap().sent, 0);
    let mut marks: Vec<String> =
        f.store.pending_read_marks(&tb.addr_key, i64::MAX, 10).unwrap().into_iter().map(|m| m.server_id).collect();
    marks.sort();
    let mut envelopes = vec![single.clone(), first.clone(), second.clone()];
    envelopes.sort();
    assert_eq!(marks, envelopes, "each envelope gets its read mark, like any mail read");

    // Seen once: a new session's relisting downloads none of them again.
    let downloads = f.downloads();
    let again = f.sync_for(&f.server.base, QUICK);
    assert_eq!(again.sync_one(&f.targets()[0], &NoRegistry).await.unwrap().sent_restored, 0);
    assert_eq!(f.downloads(), downloads);

    // Each envelope was recorded with the mails it holds: deleting the mail of the single copy deletes it, deleting a
    // mail of the first batch repacks the other one.
    let id = |n: u8| f.store.find_sent(&[n; 16]).unwrap().unwrap();
    f.store.delete_sent_with(id(1), 0, 0).unwrap();
    assert_eq!(f.store.pending_delete_marks(&tb.addr_key, i64::MAX, 10).unwrap(), [single]);
    f.store.delete_sent_with(id(2), 0, 0).unwrap();
    assert_eq!(f.store.backup_counts().unwrap().repacks, 1, "mail 3 goes up again before the first batch goes");
}

/// A batch holding the same mail twice puts it back once and counts it once; a batch the server already has read
/// gets no read mark.
#[tokio::test]
async fn a_mail_twice_in_a_batch_counts_once_and_a_batch_already_read_gets_no_mark() {
    let f = fixture(1, QUICK).await;
    let tb = &f.boxes[0];
    let twice = f.fake.deliver_envelope(tb, sent_batch((tb, tb, tb), &[1, 1, 2]));
    let read = f.fake.deliver_envelope(tb, sent_batch((tb, tb, tb), &[3]));
    f.fake.set(|s| {
        s.read.insert(read.clone(), true);
    });
    let fetched = f.sync.sync_one(&f.targets()[0], &NoRegistry).await.unwrap();
    assert_eq!(fetched.sent_restored, 3);
    assert_eq!(sent_titles(&f), ["Enviado 1", "Enviado 2", "Enviado 3"]);
    let marks: Vec<String> =
        f.store.pending_read_marks(&tb.addr_key, i64::MAX, 10).unwrap().into_iter().map(|m| m.server_id).collect();
    assert_eq!(marks, [twice], "the server already has the other one read");
}

/// Test 21: on the device that sent them, a mail deleted before its batch comes back is not brought back; the batch is
/// repacked on arrival (its live mails go up again, then it is deleted), and a batch with nothing alive is deleted.
#[tokio::test]
async fn a_mail_deleted_before_its_batch_comes_back_never_reappears() {
    let f = fixture(1, QUICK).await;
    let tb = &f.boxes[0];
    let sender = address(tb).display;
    let send = |id: u8| {
        let mail = NewSentMessage {
            message_id: [id; 16],
            addr_key: tb.addr_key,
            from_addr: sender.clone(),
            to_addr: "bob@nightmail.local".into(),
            subject: format!("Enviado {id}"),
            body: Zeroizing::new("Hola, Bob.".into()),
            sent_at: 1_900_000_000,
            in_reply_to: None,
        };
        let sent_id = f.store.insert_sent(&mail).unwrap().id();
        f.store.mark_sent_with_batch_copy(sent_id, &[0xb0; 32], 100, 500).unwrap();
        sent_id
    };
    let ids: Vec<i64> = (1..=5).map(send).collect();
    // The batches went (200), and the user deleted mails 1, 4 and 5 before they were fetched back.
    f.store.copies_delivered(&ids, 600).unwrap();
    for &gone in &[ids[0], ids[3], ids[4]] {
        f.store.delete_sent_with(gone, 600, 900).unwrap();
    }
    let mixed = f.fake.deliver_envelope(tb, sent_batch((tb, tb, tb), &[1, 2, 3]));
    let dead = f.fake.deliver_envelope(tb, sent_batch((tb, tb, tb), &[4, 5]));
    let fetched = f.sync.sync_one(&f.targets()[0], &NoRegistry).await.unwrap();
    assert_eq!(fetched.sent_restored, 0);
    assert_eq!(sent_titles(&f), ["Enviado 2", "Enviado 3"], "nothing deleted reappears");
    assert_eq!(f.store.pending_delete_marks(&tb.addr_key, i64::MAX, 10).unwrap(), std::slice::from_ref(&dead));
    assert!(f.store.pending_read_marks(&tb.addr_key, i64::MAX, 10).unwrap().iter().all(|m| m.server_id != dead));
    let batches = f.store.copy_batches().unwrap();
    assert_eq!((batches.len(), batches[0].copies), (1, 2), "mails 2 and 3 go up again, in one batch");
    assert_eq!(f.store.backup_counts().unwrap().repacks, 1);
    // Once they are on the server again, the old batch goes too.
    assert_eq!(f.store.copies_delivered(&[ids[1], ids[2]], 1000).unwrap(), 1);
    let mut marks = f.store.pending_delete_marks(&tb.addr_key, i64::MAX, 10).unwrap();
    marks.sort();
    let mut expected = vec![mixed, dead];
    expected.sort();
    assert_eq!(marks, expected);
}

/// A batch not signed by our own key is dropped unseen; one that does not decode is set aside, like a single copy.
#[tokio::test]
async fn a_batch_not_signed_by_our_own_key_is_dropped_unseen() {
    let f = fixture(2, QUICK).await;
    let (mine, other) = (&f.boxes[0], &f.boxes[1]);
    let forged = f.fake.deliver_envelope(mine, sent_batch((mine, other, mine), &[1, 2]));
    let foreign = f.fake.deliver_envelope(mine, sent_batch((other, other, mine), &[3]));
    let sender = address(mine).display;
    let mail = crate::mail::e2e::sign_mail(&mine.auth_seed, &to_bob(mine, &sender, 4, "Corto")).unwrap();
    let mut cut = crate::mail::e2e::sign_sent_batch(&mine.auth_seed, &mine.addr_key, &[mail]).unwrap();
    cut.pop();
    let invalid = f.fake.deliver_envelope(mine, mine.seal(&cut));
    assert_eq!(f.run().await.skipped, 3);
    assert_eq!(f.skip_reason(mine, &forged), Some(SkipReason::ForgedSender));
    assert_eq!(f.skip_reason(mine, &foreign), Some(SkipReason::ForgedSender));
    assert_eq!(f.skip_reason(mine, &invalid), Some(SkipReason::Unparseable));
    assert!(sent_subjects(&f).is_empty() && f.subjects(mine).is_empty());
}

/// A fixture with only the address of the sent-batch vectors (`packages/test-vectors/crypto/sent-batch.json`), with
/// its keys, and its round's target.
async fn vector_fixture(vectors: &serde_json::Value) -> (Fixture, TestBox, SyncTarget) {
    use crate::crypto::test_vectors::array;
    let sender = &vectors["sender"];
    let vb = TestBox {
        addr_key: array(&sender["addrKey"]),
        kem_seed: random_bytes(),
        auth_seed: array(&sender["authSecretKey"]),
    };
    let f = fixture(0, QUICK).await;
    f.fake.add_box(&vb);
    f.store.insert_address(&address(&vb)).unwrap();
    let target = SyncTarget { addr_key: vb.addr_key, address: address(&vb).display, keys: vb.keys() };
    (f, vb, target)
}

/// The Message-IDs in «Sent», in hex, sorted.
fn sent_message_ids(f: &Fixture) -> Vec<String> {
    let list = f.store.list_sent(&crate::store::SentFilter::default()).unwrap();
    let mut ids: Vec<String> = list.iter().map(|m| hex::encode(m.message_id)).collect();
    ids.sort();
    ids
}

/// The batch vectors through a round: the batches TypeScript signed, sealed here, put their mails back in «Sent».
#[tokio::test]
async fn the_batches_typescript_sealed_restore_their_mails() {
    use crate::crypto::test_vectors::{bytes, items, load, text};
    let vectors = load("sent-batch.json");
    let (f, vb, target) = vector_fixture(&vectors).await;
    let me = text(&vectors["sender"]["addrKey"]);
    let mut mails = Vec::new();
    for v in items(&vectors["valid"]).iter().filter(|v| text(&v["me"]) == me) {
        // The largest one carries only its length.
        let Some(plaintext) = v.get("plaintext") else { continue };
        f.fake.deliver_envelope(&vb, vb.seal(&bytes(plaintext)));
        mails.extend(items(&v["mails"]).iter().map(|m| text(&m["messageId"]).to_owned()));
    }
    mails.sort();
    mails.dedup();
    assert!(mails.len() >= 3);
    let fetched = f.sync.sync_one(&target, &NoRegistry).await.unwrap();
    assert_eq!((fetched.sent_restored, fetched.report.skipped), (mails.len(), 0));
    assert_eq!(sent_message_ids(&f), mails);
}

/// The batch vectors through a round: a batch with entries this app cannot read gives up only those (one warning), is
/// remembered as seen, and is never deleted nor repacked, even once every mail taken from it is deleted; forged and
/// invalid batches are set aside as such.
#[tokio::test]
async fn a_batch_with_entries_this_app_cannot_read_keeps_the_rest_and_is_left_as_it_is() {
    use crate::crypto::test_vectors::{bytes, items, load, text};
    let vectors = load("sent-batch.json");
    let (f, vb, target) = vector_fixture(&vectors).await;
    let deliver = |v: &serde_json::Value| {
        let envelope = vb.seal(&bytes(&v["plaintext"]));
        f.fake.deliver_envelope(&vb, envelope)
    };
    let (mut partial, mut taken) = (Vec::new(), Vec::new());
    for v in items(&vectors["partial"]) {
        partial.push(deliver(v));
        taken.extend(items(&v["taken"]).iter().map(|id| text(id).to_owned()));
    }
    taken.sort();
    taken.dedup();
    let batches = |name: &str| -> Vec<String> {
        let batch = |v: &&serde_json::Value| crate::mail::e2e::is_sent_batch(&bytes(&v["plaintext"]));
        items(&vectors[name]).iter().filter(batch).map(deliver).collect()
    };
    let (forged, invalid) = (batches("forged"), batches("invalid"));
    assert!(partial.len() >= 8 && forged.len() >= 7 && invalid.len() >= 10);

    let fetched = f.sync.sync_one(&target, &NoRegistry).await.unwrap();
    assert_eq!(fetched.sent_restored, taken.len());
    assert_eq!(sent_message_ids(&f), taken);
    assert_eq!(fetched.report.skipped, forged.len() + invalid.len());
    for id in &partial {
        assert_eq!(f.skip_reason(&vb, id), None, "a partial batch is taken, never set aside");
    }
    assert!(forged.iter().all(|id| f.skip_reason(&vb, id) == Some(SkipReason::ForgedSender)));
    assert!(invalid.iter().all(|id| f.skip_reason(&vb, id) == Some(SkipReason::Unparseable)));
    let seen = f.store.known_server_ids(&vb.addr_key, &partial).unwrap();
    assert_eq!(seen.len(), partial.len(), "never downloaded again, even the one with nothing taken");

    // It may hold what a newer app wrote: deleting every mail taken from it leaves it on the server as it is.
    for m in f.store.list_sent(&crate::store::SentFilter::default()).unwrap() {
        f.store.delete_sent_with(m.id, 0, 0).unwrap();
    }
    assert!(f.store.pending_delete_marks(&vb.addr_key, i64::MAX, 100).unwrap().is_empty());
    assert_eq!(f.store.backup_counts().unwrap().repacks, 0, "never repacked");
    assert!(f.store.copy_batches().unwrap().is_empty());
}

// ---------- The one-time relink ----------

/// Test 23: the envelopes this device set aside before v12 are downloaded once more in the relist. A copy whose mail is
/// still in «Sent» is recorded with it (a later deletion finds it); one whose mail was deleted before the update
/// tombstones it and is deleted; anything else is left alone; one the server no longer gives, and an id no longer
/// listed, are forgotten. Nothing is restored, nothing is set aside as skipped, and it is done once.
#[tokio::test]
async fn the_relink_records_old_copies_once_and_deletes_those_of_mail_deleted_before_v12() {
    let f = fixture(1, QUICK).await;
    let tb = &f.boxes[0];
    let addr = tb.addr_key;
    let sender = address(tb).display;
    // As a store from before v12 left them: copy 1 seen with its mail in «Sent», copy 2 seen and its mail deleted
    // since, a plain mail and copy 3 set aside, and one more envelope gone from the server.
    let kept = f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 1, "Enviado 1"));
    let mail = NewSentMessage {
        message_id: [1; 16],
        addr_key: addr,
        from_addr: sender.clone(),
        to_addr: "bob@nightmail.local".into(),
        subject: "Enviado 1".into(),
        body: Zeroizing::new("Hola, Bob.".into()),
        sent_at: 1_900_000_000,
        in_reply_to: None,
    };
    assert!(matches!(f.store.insert_sent_from_copy(&addr, &kept, &mail, None), Ok(crate::store::CopyInsert::New(_))));
    let deleted = f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 2, "Enviado 2"));
    let other = f.fake.deliver(tb, plain("otro", "x").as_bytes());
    let lost = f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 3, "Enviado 3"));
    f.break_message(&lost, 404);
    let unlisted = "f".repeat(32);
    let todo = [kept.clone(), deleted.clone(), other.clone(), lost.clone(), unlisted.clone()];
    for id in &todo {
        f.store.set_aside_before_v12(&addr, id).unwrap();
    }

    let fetched = f.sync.sync_one(&f.targets()[0], &NoRegistry).await.unwrap();
    assert_eq!((fetched.sent_restored, fetched.report.stored, fetched.report.skipped), (0, 0, 0), "{fetched:?}");
    assert_eq!(f.downloads(), 4, "each listed one downloaded once more");
    assert_eq!(sent_titles(&f), ["Enviado 1"], "a mail deleted before the update never comes back");
    assert!(f.store.is_deleted_sent(&[2; 16]).unwrap() && !f.store.is_deleted_sent(&[3; 16]).unwrap());
    assert_eq!(f.store.pending_delete_marks(&addr, i64::MAX, 10).unwrap(), std::slice::from_ref(&deleted));
    assert!(f.subjects(tb).is_empty(), "what was set aside stays so");
    assert!([&kept, &deleted, &other, &lost].iter().all(|id| f.skip_reason(tb, id).is_none()));
    assert!(f.store.relink_ids(&addr, &todo).unwrap().is_empty(), "every row went, the unlisted one at the end");

    // Done once: a new session's relist downloads none of them again.
    let again = f.sync_for(&f.server.base, QUICK);
    assert_eq!(again.sync_one(&f.targets()[0], &NoRegistry).await.unwrap().sent_restored, 0);
    assert_eq!(f.downloads(), 4);

    // The old copy was recorded with its mail: deleting the mail now deletes it too.
    f.store.delete_sent_with(f.store.find_sent(&[1; 16]).unwrap().unwrap(), 0, 0).unwrap();
    let mut marks = f.store.pending_delete_marks(&addr, i64::MAX, 10).unwrap();
    marks.sort();
    let mut expected = vec![kept, deleted];
    expected.sort();
    assert_eq!(marks, expected);
}

/// An envelope to relink whose download fails for now keeps its row, and a later round of the session relinks it.
#[tokio::test]
async fn an_envelope_to_relink_that_fails_for_now_waits_for_a_later_round() {
    let f = fixture(1, QUICK).await;
    let tb = &f.boxes[0];
    let deleted = f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 2, "Enviado 2"));
    f.store.set_aside_before_v12(&tb.addr_key, &deleted).unwrap();
    f.break_message(&deleted, 500);
    f.sync.sync_one(&f.targets()[0], &NoRegistry).await.unwrap();
    let todo = std::slice::from_ref(&deleted);
    assert_eq!(f.store.relink_ids(&tb.addr_key, todo).unwrap().len(), 1, "kept for a later try");
    assert!(f.store.pending_delete_marks(&tb.addr_key, i64::MAX, 10).unwrap().is_empty());
    f.fake.set(|s| {
        s.broken.clear();
    });
    f.sync.sync_one(&f.targets()[0], &NoRegistry).await.unwrap();
    assert!(f.store.relink_ids(&tb.addr_key, todo).unwrap().is_empty());
    assert_eq!(f.store.pending_delete_marks(&tb.addr_key, i64::MAX, 10).unwrap(), todo);
    assert_eq!(f.skip_reason(tb, &deleted), None, "the attempt counted on it is forgotten");
}

/// A relist that the round's budget pauses keeps the envelopes to relink it did not reach, and forgets none of the
/// rest: the next round goes on from there. A batch is relinked like a single copy.
#[tokio::test]
async fn a_relist_paused_by_the_budget_keeps_what_it_did_not_reach_to_relink() {
    let f = fixture(1, SyncConfig { round_budget: 4096 + 62, ..QUICK }).await;
    let tb = &f.boxes[0];
    let single = f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 1, "Enviado 1"));
    let batch = f.fake.deliver_envelope(tb, sent_batch((tb, tb, tb), &[2, 3]));
    let unlisted = "f".repeat(32);
    let todo = [single.clone(), batch.clone(), unlisted.clone()];
    for id in &todo {
        f.store.set_aside_before_v12(&tb.addr_key, id).unwrap();
    }
    f.sync.sync_one(&f.targets()[0], &NoRegistry).await.unwrap();
    assert_eq!(f.downloads(), 1, "the budget takes one envelope");
    let mut left: Vec<String> = f.store.relink_ids(&tb.addr_key, &todo).unwrap().into_iter().collect();
    left.sort();
    let mut expected = vec![batch.clone(), unlisted];
    expected.sort();
    assert_eq!(left, expected, "not reached, and the relist did not end");
    f.sync.sync_one(&f.targets()[0], &NoRegistry).await.unwrap();
    assert_eq!(f.downloads(), 2);
    assert!(f.store.relink_ids(&tb.addr_key, &todo).unwrap().is_empty());
    assert!(f.store.is_deleted_sent(&[2; 16]).unwrap() && f.store.is_deleted_sent(&[3; 16]).unwrap());
    let mut marks = f.store.pending_delete_marks(&tb.addr_key, i64::MAX, 10).unwrap();
    marks.sort();
    let mut expected = vec![single, batch];
    expected.sort();
    assert_eq!(marks, expected);
}

/// An envelope to relink that runs out of attempts only ends its relink: never set aside as failed, nothing deleted.
#[tokio::test]
async fn an_envelope_to_relink_out_of_attempts_is_left_as_it_is() {
    let f = fixture(1, SyncConfig { max_attempts: 1, ..QUICK }).await;
    let tb = &f.boxes[0];
    let deleted = f.fake.deliver_envelope(tb, sent_copy((tb, tb, tb), 2, "Enviado 2"));
    f.store.set_aside_before_v12(&tb.addr_key, &deleted).unwrap();
    f.break_message(&deleted, 500);
    assert_eq!(f.sync.sync_one(&f.targets()[0], &NoRegistry).await.unwrap().report, SyncReport::default());
    assert!(f.store.relink_ids(&tb.addr_key, std::slice::from_ref(&deleted)).unwrap().is_empty());
    assert_eq!(f.skip_reason(tb, &deleted), None);
    assert!(f.store.pending_delete_marks(&tb.addr_key, i64::MAX, 10).unwrap().is_empty());
}

// --- Where mail came in by, and the server's seal --------------------------------------------

#[tokio::test]
async fn mail_that_did_not_come_by_the_servers_smtp_is_marked_so() {
    let f = fixture(1, SyncConfig::default()).await;
    let tb = &f.boxes[0];
    let by_smtp = f.fake.deliver(tb, plain("por smtp", "x").as_bytes());
    let by_deliver = f.fake.deliver(tb, plain("por deliver", "x").as_bytes());
    f.fake.set(|s| {
        s.smtp.insert(by_smtp.clone());
    });
    assert_eq!(f.run().await, report(2, 0, 0, 0));
    let filter = MessageFilter { addr_key: Some(tb.addr_key), ..MessageFilter::default() };
    let stored = f.store.list_messages(&filter).unwrap();
    let origin = |id: &str| stored.iter().find(|m| m.server_id == id).unwrap().via_smtp;
    assert_eq!(origin(&by_smtp), Some(true));
    assert_eq!(origin(&by_deliver), Some(false), "anyone can hand this one in, with any sender");
    assert!(f.store.key_alarms().unwrap().is_empty());
}

#[tokio::test]
async fn mail_the_server_sealed_with_another_key_raises_an_alarm() {
    let f = fixture(1, SyncConfig::default()).await;
    let tb = &f.boxes[0];
    // Sealed for another key. Handed in by anyone: only rubbish, skipped as before.
    let other = TestBox::new(9);
    let sealed = |text: &str| other.seal(plain(text, "x").as_bytes());
    let anyone = f.fake.deliver_envelope(tb, sealed("de cualquiera"));
    assert_eq!(f.run().await, report(0, 1, 0, 0));
    assert_eq!(f.skip_reason(tb, &anyone), Some(SkipReason::Undecryptable));
    assert!(f.store.key_alarms().unwrap().is_empty(), "anyone can deliver rubbish");
    // The server says it sealed this one itself: it holds another key for this mailbox.
    let by_server = f.fake.deliver_envelope(tb, sealed("del servidor"));
    f.fake.set(|s| {
        s.smtp.insert(by_server.clone());
    });
    assert_eq!(f.run().await, report(0, 1, 0, 0));
    let alarms = f.store.key_alarms().unwrap();
    assert_eq!(alarms.len(), 1);
    assert_eq!((alarms[0].kind, alarms[0].addr_key, alarms[0].own), (crate::store::KeyAlarmKind::ServerSeal, tb.addr_key, true));
}

#[tokio::test]
async fn a_server_that_keeps_refusing_a_mailbox_raises_an_alarm_only_after_a_while() {
    let f = fixture(1, SyncConfig { backoff_base: Duration::ZERO, backoff_cap: Duration::ZERO, ..SyncConfig::default() }).await;
    let tb = &f.boxes[0];
    f.fake.set(|s| s.reject_next = u32::MAX);
    for _ in 0..5 {
        assert_eq!(f.run().await.failed, 1);
    }
    assert!(f.store.key_alarms().unwrap().is_empty(), "a new address, or a server rebuilding its index");
    // The same refusals, going on for over half an hour.
    f.sync.refusals.lock().unwrap().get_mut(&tb.addr_key).unwrap().0 = Instant::now() - Duration::from_secs(31 * 60);
    assert_eq!(f.run().await.failed, 1);
    let alarms = f.store.key_alarms().unwrap();
    assert_eq!((alarms.len(), alarms[0].kind), (1, crate::store::KeyAlarmKind::ServerAuth));
    // Once it accepts the signature again, the count starts over.
    f.fake.set(|s| s.reject_next = 0);
    assert_eq!(f.run().await.failed, 0);
    assert!(f.sync.refusals.lock().unwrap().is_empty());
}
