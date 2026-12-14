//! Two (or three) installations of one profile on one fake server with private boxes: what one does, the other sees,
//! without waiting for the mailbox.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use zeroize::Zeroizing;

use super::*;
use crate::mail::client::ClientConfig;
use crate::mail::directory::{DirectoryError, Recipient};
use crate::mail::e2e::SenderRecord;
use crate::mail::fake_mailbox::{FakeMailbox, TestBox};
use crate::mail::inbox::{BoxFuture, SenderAnswer, SenderDirectory};
use crate::mail::send::{Outbox, SendContext};
use crate::mail::sync::{MailSync, SyncConfig, SyncTarget};
use crate::mail::test_server::{Reply, Request, TestServer};
use crate::store::{Address, MessageFlags, MessageFilter, SentFilter, SlotKind, StoreScope};
use crate::transport::{BaseUrl, Transport, TransportConfig};

const DOMAIN: &str = "nightmail.local";
const ALICE: &str = "alice@nightmail.local";
const BOB: &str = "bob@nightmail.local";

const NO_PACE: ClientConfig =
    ClientConfig { busy_retries: 0, busy_max_wait: Duration::ZERO, pace: Duration::ZERO, pace_jitter: Duration::ZERO };

const CONFIG: DevicesConfig = DevicesConfig {
    poll: (Duration::ZERO, Duration::ZERO),
    max_reads: 64,
    window_days: 7,
    max_conflicts: 16,
    hello_every: DAY,
    mark_wait: 7 * DAY,
    sds: SdsConfig {
        pending_max: 3600,
        resend_after: 3 * DAY,
        keep_outgoing: 30 * DAY,
        keep_log: 45 * DAY,
        bloom_window: 10 * DAY,
        peer_active: 30 * DAY,
        bloom_acks: 2,
    },
};

/// The private boxes of the fake server, as the real one keeps them (`apps/server/src/api/boxes.ts`): written once,
/// read by id. No collects here: nobody collects the profile's boxes.
#[derive(Default)]
struct BoxServer {
    boxes: Mutex<HashMap<[u8; 32], Vec<u8>>>,
    requests: AtomicUsize,
}

impl BoxServer {
    fn answer(&self, fake: &FakeMailbox, request: &Request) -> Option<Reply> {
        if request.target == "/v1/pow" {
            return Some(Reply::new(200).body(r#"{"pow":null}"#));
        }
        if let Some(addr) = request.target.strip_prefix("/v1/box/").and_then(|rest| rest.strip_suffix("/deliver")) {
            return Some(match fake.deliver_to(addr, request.body.clone()) {
                Some(_) => Reply::new(200).body(r#"{"status":"delivered"}"#),
                None => Reply::new(404),
            });
        }
        let rest = request.target.strip_prefix("/v1/boxes/")?;
        self.requests.fetch_add(1, Ordering::SeqCst);
        let id: [u8; 32] = hex::decode(rest).ok()?.try_into().ok()?;
        let mut boxes = self.boxes.lock().unwrap();
        Some(match request.method.as_str() {
            "GET" => match boxes.get(&id) {
                Some(record) => Reply::new(200).body(record.clone()),
                None => Reply::new(404),
            },
            "POST" if boxes.contains_key(&id) => Reply::new(409).body(r#"{"error":"box_exists"}"#),
            "POST" if request.body.len() == boxes::RECORD_LENGTH => {
                boxes.insert(id, request.body.clone());
                Reply::new(200).body(r#"{"status":"stored"}"#)
            }
            _ => Reply::new(400),
        })
    }

    /// Every box expires.
    fn expire_all(&self) {
        self.boxes.lock().unwrap().clear();
    }

    fn held(&self) -> Vec<Vec<u8>> {
        self.boxes.lock().unwrap().values().cloned().collect()
    }
}

/// The registry: Alice and Bob.
struct Book(Vec<(Recipient, [u8; 32])>);

impl SendContext for Book {
    fn auth_seed(&self, address: &Address) -> Option<Zeroizing<[u8; 32]>> {
        self.0.iter().find(|(r, _)| r.addr_key == address.addr_key).map(|(_, seed)| Zeroizing::new(*seed))
    }

    async fn resolve_recipient(&self, text: &str) -> std::result::Result<Recipient, DirectoryError> {
        self.0.iter().find(|(r, _)| r.address == text).map(|(r, _)| r.clone()).ok_or(DirectoryError::NotFound)
    }
}

impl SenderDirectory for Book {
    fn resolve_sender<'a>(&'a self, addr_key: &'a [u8; 32], address: &'a str) -> BoxFuture<'a, SenderAnswer> {
        let found = self.0.iter().find(|(r, _)| r.addr_key == *addr_key && r.address == address);
        let answer = found.map_or(SenderRecord::Refused, |(r, _)| SenderRecord::Key(r.auth_pk));
        Box::pin(async move { Ok(answer) })
    }
}

/// One installation: its own store over the profile's address, and what the app runs over it.
struct Device {
    _dir: TempDir,
    me: TestBox,
    address: &'static str,
    store: Arc<LocalStore>,
    outbox: Outbox,
    sync: MailSync,
    devices: ProfileSync,
}

/// The profile's seed for its channel (`KeyManager::devices_seed`): the same on every installation.
const PROFILE_SEED: [u8; 32] = [0x5e; 32];

fn device(base: &BaseUrl, keys: &TestBox, address: &'static str, seed: [u8; 32], on: bool) -> Device {
    let me = TestBox { addr_key: keys.addr_key, enc_secret: keys.enc_secret, auth_seed: keys.auth_seed };
    let dir = TempDir::new().unwrap();
    let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
    let store = Arc::new(LocalStore::open(&dir.path().join("db"), &[5; 32], &scope).unwrap());
    let name = address.split('@').next().unwrap();
    let own = Address {
        addr_key: me.addr_key,
        kind: SlotKind::Mailbox,
        n: 0,
        j: 0,
        display: address.into(),
        name: Some(name.into()),
        created_at: 1,
    };
    store.insert_address(&own).unwrap();
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = || MailboxClient::new(transport.clone(), base.clone(), NO_PACE);
    let devices = ProfileSync::new(store.clone(), client(), Zeroizing::new(seed), CONFIG, on);
    let outbox = Outbox::new(client(), store.clone());
    let sync = MailSync::new(client(), store.clone(), SyncConfig::default(), DOMAIN);
    Device { _dir: dir, me, address, store, outbox, sync, devices }
}

struct World {
    _fake: Arc<FakeMailbox>,
    _server: TestServer,
    boxes: Arc<BoxServer>,
    book: Book,
    /// Two installations of Alice's profile.
    laptop: Device,
    desktop: Device,
    /// Bob, who writes to Alice.
    bob: Device,
}

fn entry(tb: &TestBox, address: &str) -> (Recipient, [u8; 32]) {
    let recipient =
        Recipient { address: address.into(), addr_key: tb.addr_key, enc_pk: tb.enc_public(), auth_pk: tb.auth_public() };
    (recipient, tb.auth_seed)
}

async fn world(on: bool) -> World {
    let boxes = Arc::new(BoxServer::default());
    let front = boxes.clone();
    let (fake, server) = FakeMailbox::serve_behind(0, move |fake, request| front.answer(fake, request)).await;
    let (alice, bob) = (TestBox::new(0xa1), TestBox::new(0xb0));
    fake.add_box(&alice);
    fake.add_box(&bob);
    let book = Book(vec![entry(&alice, ALICE), entry(&bob, BOB)]);
    let laptop = device(&server.base, &alice, ALICE, PROFILE_SEED, on);
    let desktop = device(&server.base, &alice, ALICE, PROFILE_SEED, on);
    let bob = device(&server.base, &bob, BOB, [0xb0; 32], false);
    World { _fake: fake, _server: server, boxes, book, laptop, desktop, bob }
}

impl Device {
    async fn send(&self, book: &Book, to: &str, subject: &str) -> i64 {
        let body = Zeroizing::new(format!("{subject}: body"));
        let id = self.outbox.send(book, &self.me.addr_key, &[to.into()], subject, body, None).await.unwrap();
        assert_eq!(self.store.get_sent(id).unwrap().unwrap().summary.state, crate::store::SentState::Sent);
        id
    }

    async fn fetch(&self, book: &Book) -> usize {
        let target = SyncTarget { addr_key: self.me.addr_key, address: self.address.into(), keys: self.me.keys() };
        self.sync.sync_one(&target, book).await.unwrap().report.stored
    }

    /// The received mails as (subject, read, deleted), oldest first; deleted ones too.
    fn inbox(&self) -> Vec<(String, bool, bool)> {
        let filter = MessageFilter { include_deleted: true, ..MessageFilter::default() };
        let mut list = self.store.list_messages(&filter).unwrap();
        list.sort_by_key(|m| m.id);
        list.into_iter().map(|m| (m.parsed.subject.unwrap_or_default(), m.is_read, m.deleted)).collect()
    }

    fn sent_subjects(&self) -> Vec<String> {
        let mut list = self.store.list_sent(&SentFilter::default()).unwrap();
        list.sort_by_key(|m| m.id);
        list.into_iter().map(|m| m.subject).collect()
    }

    /// What the user does to received mail `ids` here, as the session does it.
    async fn flags(&self, ids: Vec<i64>, update: MessageFlags) {
        self.store.set_flags_many(&ids, &update).unwrap();
        self.devices.record_flags(ids, update.is_read, update.deleted).await;
    }

    fn message_ids(&self) -> Vec<i64> {
        let mut list = self.store.list_messages(&MessageFilter::default()).unwrap();
        list.sort_by_key(|m| m.id);
        list.into_iter().map(|m| m.id).collect()
    }
}

const READ: MessageFlags = MessageFlags { is_read: Some(true), starred: None, archived: None, deleted: None };
const DELETE: MessageFlags = MessageFlags { is_read: None, starred: None, archived: None, deleted: Some(true) };

// ---------- The events ----------

#[test]
fn every_event_goes_through_its_bytes_untouched() {
    let mail = NewSentMessage {
        message_id: [3; 16],
        addr_key: [1; 32],
        from_addr: ALICE.into(),
        to_addr: BOB.into(),
        subject: "asunto ñ".into(),
        body: Zeroizing::new("cuerpo".into()),
        sent_at: 1_800_000_000,
        in_reply_to: Some([4; 16]),
    };
    let events = vec![
        DeviceEvent::Hello { lane: 7 },
        DeviceEvent::Read { addr_key: [1; 32], server_id: "abc".into(), is_read: true },
        DeviceEvent::Read { addr_key: [1; 32], server_id: "abc".into(), is_read: false },
        DeviceEvent::Deleted { addr_key: [2; 32], server_id: "def".into() },
        DeviceEvent::Sent(Box::new(SentEvent {
            mail,
            to_addr_key: Some([2; 32]),
            others: vec![("carol@nightmail.local".into(), None), ("dan@nightmail.local".into(), Some([9; 32]))],
        })),
        DeviceEvent::SentDeleted { message_id: [3; 16], addr_key: [1; 32] },
    ];
    let content: Vec<u8> = events.iter().flat_map(|e| e.encode().unwrap().to_vec()).collect();
    assert!(DeviceEvent::decode_all(&content).unwrap() == events);
    assert!(DeviceEvent::decode_all(&content[..content.len() - 1]).is_none(), "cut short");
    assert!(DeviceEvent::decode_all(&[0x09]).is_none(), "an event nobody knows");
    assert!(DeviceEvent::decode_all(&[]).unwrap().is_empty());
    let long = DeviceEvent::Read { addr_key: [1; 32], server_id: "x".repeat(256), is_read: true };
    assert!(long.encode().is_none(), "a field too long for the format");
}

// ---------- Two installations of one profile ----------

#[tokio::test]
async fn what_one_installation_does_the_other_sees_without_the_mailbox() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    // Bob writes twice; both installations download the mails, unread.
    w.bob.send(&w.book, ALICE, "uno").await;
    w.bob.send(&w.book, ALICE, "dos").await;
    assert_eq!(laptop.fetch(&w.book).await, 2);
    assert_eq!(desktop.fetch(&w.book).await, 2);
    // They meet: each says it exists.
    laptop.devices.round().await;
    desktop.devices.round().await;
    laptop.devices.round().await;
    let (lane_l, peers_l) = laptop.devices.peers().await.unwrap();
    let (lane_d, peers_d) = desktop.devices.peers().await.unwrap();
    assert_eq!((peers_l.len(), peers_d.len()), (1, 1), "each knows the other");
    assert!(lane_l != 0 && lane_d != 0 && lane_l != lane_d, "two different bono lanes: {lane_l} and {lane_d}");
    assert_eq!(peers_l.values().next().unwrap().lane, lane_d);

    // On the laptop: the first read, the second deleted, and a mail to Bob.
    let ids = laptop.message_ids();
    laptop.flags(vec![ids[0]], READ).await;
    laptop.flags(vec![ids[1]], DELETE).await;
    laptop.send(&w.book, BOB, "desde el portátil").await;
    let wrote = laptop.devices.round().await;
    assert_eq!(wrote.written, 1, "everything in one box");

    // The desktop sees it all at its next round, without asking the mailbox anything.
    let round = desktop.devices.round().await;
    assert_eq!(round.applied, 3);
    assert_eq!(
        desktop.inbox(),
        vec![("uno".to_string(), true, false), ("dos".to_string(), false, true)],
        "read and deleted as on the laptop"
    );
    assert_eq!(desktop.sent_subjects(), vec!["desde el portátil".to_string()]);
    // Not told to the server again: the desktop has no read mark of its own waiting.
    assert!(desktop.store.pending_read_marks(&desktop.me.addr_key, i64::MAX, 10).unwrap().is_empty());
    assert!(!desktop.store.has_delete_marks(&desktop.me.addr_key, i64::MAX).unwrap());

    // The desktop deletes the sent mail: gone on the laptop too.
    let sent = desktop.store.list_sent(&SentFilter::default()).unwrap()[0].clone();
    desktop.store.delete_sent_with(sent.id, 0, 0).unwrap();
    desktop.devices.record_sent_deleted(sent.message_id, sent.addr_key).await;
    desktop.devices.round().await;
    laptop.devices.round().await;
    assert!(laptop.sent_subjects().is_empty());

    // What the server holds says nothing of the profile: no address, no subject.
    for record in w.boxes.held() {
        assert_eq!(record.len(), boxes::RECORD_LENGTH);
        let text = String::from_utf8_lossy(&record);
        assert!(!text.contains("portátil") && !text.contains("nightmail.local"));
        assert!(!record.windows(32).any(|w| w == laptop.me.addr_key));
    }
}

#[tokio::test]
async fn a_mark_for_a_mail_not_downloaded_yet_waits_for_it() {
    let w = world(true).await;
    w.bob.send(&w.book, ALICE, "tarde").await;
    assert_eq!(w.laptop.fetch(&w.book).await, 1);
    let ids = w.laptop.message_ids();
    w.laptop.flags(ids, READ).await;
    w.laptop.devices.round().await;
    // The desktop reads the channel before it downloads the mail.
    assert_eq!(w.desktop.devices.round().await.applied, 1, "only the hello");
    assert_eq!(w.desktop.fetch(&w.book).await, 1);
    assert_eq!(w.desktop.inbox(), vec![("tarde".to_string(), false, false)]);
    w.desktop.devices.round().await;
    assert_eq!(w.desktop.inbox(), vec![("tarde".to_string(), true, false)]);
}

#[tokio::test]
async fn two_installations_writing_at_once_both_get_through() {
    let w = world(true).await;
    w.bob.send(&w.book, ALICE, "a").await;
    w.bob.send(&w.book, ALICE, "b").await;
    w.laptop.fetch(&w.book).await;
    w.desktop.fetch(&w.book).await;
    let (l, d) = (w.laptop.message_ids(), w.desktop.message_ids());
    w.laptop.flags(vec![l[0]], READ).await;
    w.desktop.flags(vec![d[1]], READ).await;
    // Both write in the same round: the same first position of today's channel.
    let (first, second) = tokio::join!(w.laptop.devices.round(), w.desktop.devices.round());
    assert_eq!(first.written + second.written, 2);
    assert!(first.conflicts + second.conflicts >= 1, "one found the position taken and wrote at the next");
    w.laptop.devices.round().await;
    w.desktop.devices.round().await;
    let both = vec![("a".to_string(), true, false), ("b".to_string(), true, false)];
    assert_eq!(w.laptop.inbox(), both);
    assert_eq!(w.desktop.inbox(), both);
}

#[tokio::test]
async fn an_installation_away_longer_than_the_boxes_last_still_gets_it() {
    let w = world(true).await;
    w.bob.send(&w.book, ALICE, "lejos").await;
    w.laptop.fetch(&w.book).await;
    w.desktop.fetch(&w.book).await;
    // They know each other.
    w.laptop.devices.round().await;
    w.desktop.devices.round().await;
    w.laptop.devices.round().await;
    // The desktop goes away; the laptop reads the mail; the boxes expire before the desktop is back.
    let ids = w.laptop.message_ids();
    w.laptop.flags(ids, READ).await;
    w.laptop.devices.round().await;
    w.boxes.expire_all();
    // Three days later the laptop sees the desktop has not acknowledged it, and writes it again.
    w.laptop.devices.skew(3 * DAY + 60);
    // Sent again, with the daily hello.
    assert_eq!(w.laptop.devices.round().await.written, 2);
    assert_eq!(w.laptop.devices.unacknowledged().await, 2, "the hello and the mark, both waiting for the desktop");
    w.desktop.devices.skew(3 * DAY + 120);
    w.desktop.devices.round().await;
    assert_eq!(w.desktop.inbox(), vec![("lejos".to_string(), true, false)]);
    // The desktop's answer acknowledges it: nothing left to send again.
    w.laptop.devices.round().await;
    assert_eq!(w.laptop.devices.unacknowledged().await, 0);
}

#[tokio::test]
async fn an_older_mark_from_another_installation_does_not_undo_a_newer_one() {
    let w = world(true).await;
    w.bob.send(&w.book, ALICE, "vaivén").await;
    w.laptop.fetch(&w.book).await;
    w.desktop.fetch(&w.book).await;
    let (l, d) = (w.laptop.message_ids(), w.desktop.message_ids());
    w.laptop.devices.round().await;
    w.desktop.devices.round().await;
    // The laptop marks it read; the desktop, having seen that, marks it unread again.
    w.laptop.flags(l.clone(), READ).await;
    w.laptop.devices.round().await;
    w.desktop.devices.round().await;
    let unread = MessageFlags { is_read: Some(false), ..READ };
    w.desktop.flags(d, unread).await;
    w.desktop.devices.round().await;
    w.laptop.devices.round().await;
    assert_eq!(w.laptop.inbox(), vec![("vaivén".to_string(), false, false)], "the newer one wins");
    assert_eq!(w.desktop.inbox(), vec![("vaivén".to_string(), false, false)]);
}

#[tokio::test]
async fn with_the_setting_off_nothing_is_asked_of_the_server_nor_kept() {
    let w = world(false).await;
    w.bob.send(&w.book, ALICE, "nada").await;
    w.laptop.fetch(&w.book).await;
    let ids = w.laptop.message_ids();
    w.laptop.flags(ids, READ).await;
    w.laptop.send(&w.book, BOB, "tampoco").await;
    assert_eq!(w.laptop.devices.round().await, Round::default());
    assert_eq!(w.desktop.devices.round().await, Round::default());
    assert_eq!(w.boxes.requests.load(Ordering::SeqCst), 0, "no box was read or written");
    assert!(w.laptop.store.device_sync_state().unwrap().is_none());
    assert!(w.laptop.store.device_queue(10).unwrap().is_empty(), "nothing queued either");
}

#[tokio::test]
async fn another_profile_cannot_find_the_channel() {
    let w = world(true).await;
    w.bob.send(&w.book, ALICE, "mío").await;
    w.laptop.fetch(&w.book).await;
    let ids = w.laptop.message_ids();
    w.laptop.flags(ids, READ).await;
    w.laptop.devices.round().await;
    // An installation with another seed (another profile, or the server guessing) reads nothing.
    let stranger = device(&w._server.base, &w.laptop.me, ALICE, [0x77; 32], true);
    stranger.fetch(&w.book).await;
    let round = stranger.devices.round().await;
    assert_eq!((round.read, round.applied), (0, 0));
    assert!(stranger.devices.peers().await.unwrap().1.is_empty());
}
