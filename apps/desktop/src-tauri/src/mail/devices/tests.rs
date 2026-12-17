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
    pair_poll: Duration::ZERO,
    copy_poll: Duration::ZERO,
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
pub(crate) struct BoxServer {
    boxes: Mutex<HashMap<[u8; 32], Vec<u8>>>,
    requests: AtomicUsize,
    /// Answers every box request with an error.
    down: std::sync::atomic::AtomicBool,
    /// A server with the news of the boxes (`apps/server/src/boxes/news.ts`): every box written is listed.
    news: std::sync::atomic::AtomicBool,
    /// Boxes asked for (`GET`), whether they were there or not.
    asked: Mutex<Vec<[u8; 32]>>,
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
        self.answer_box(request)
    }

    pub(crate) fn answer_box(&self, request: &Request) -> Option<Reply> {
        let rest = request.target.strip_prefix("/v1/boxes/")?;
        self.requests.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) {
            return Some(Reply::new(500));
        }
        if rest == "news" && self.news.load(Ordering::SeqCst) {
            // The recent tranche; everything here was written in the last moments.
            let now = u64::try_from(local_now()).unwrap();
            let mut body = b"NMC1".to_vec();
            for number in [now, now - now % 3600 - 3600, now] {
                body.extend_from_slice(&number.to_be_bytes());
            }
            let boxes = self.boxes.lock().unwrap();
            body.extend_from_slice(&u32::try_from(boxes.len()).unwrap().to_be_bytes());
            boxes.keys().for_each(|id| body.extend_from_slice(&crate::mail::box_news::tag(id).to_be_bytes()));
            return Some(Reply::new(200).body(body));
        }
        let id: [u8; 32] = hex::decode(rest).ok()?.try_into().ok()?;
        if request.method == "GET" {
            self.asked.lock().unwrap().push(id);
        }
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
    devices: Arc<ProfileSync>,
    base: BaseUrl,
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
    let devices = Arc::new(ProfileSync::new(store.clone(), client(), Zeroizing::new(seed), CONFIG, on));
    let outbox = Outbox::new(client(), store.clone());
    let sync = session(base, &store, &devices);
    Device { _dir: dir, me, address, store, outbox, sync, devices, base: base.clone() }
}

/// What a session of the app runs over a store to fetch its mail: told by the profile's own channel when mail may
/// leave the server.
fn session(base: &BaseUrl, store: &Arc<LocalStore>, devices: &Arc<ProfileSync>) -> MailSync {
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let devices = devices.clone();
    let holding: crate::mail::sync::Holding = Arc::new(move || {
        let devices = devices.clone();
        Box::pin(async move { devices.delete_rule().await })
    });
    MailSync::new(MailboxClient::new(transport, base.clone(), NO_PACE), store.clone(), SyncConfig::default(), DOMAIN)
        .with_holding(holding)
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
        self.devices.record_flags(ids, update.is_read, update.deleted, (update.starred, update.archived)).await;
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

/// A channel as a correspondent gives it.
fn offer(seed: u8) -> Zeroizing<Vec<u8>> {
    Zeroizing::new(WriteCap::from_seed(&[seed; 32]).offer().to_vec())
}

#[tokio::test]
async fn a_conversation_begun_on_one_installation_is_known_on_the_other() {
    let w = world(true).await;
    let World { laptop, desktop, bob, .. } = &w;
    let (me, peer) = (laptop.me.addr_key, bob.me.addr_key);
    let known = |d: &Device| d.store.conversations().unwrap().into_iter().map(|c| c.peer_offer).collect::<Vec<_>>();
    laptop.store.conversation_open(&me, &peer, 1).unwrap();
    laptop.devices.round().await;
    assert!(laptop.store.conversations_untold(10).unwrap().is_empty());
    desktop.devices.round().await;
    assert_eq!(known(desktop), [None]);
    // The correspondent's channel came to the laptop: told too, and not told back.
    laptop.store.conversation_offered(&me, &peer, &offer(9), 2).unwrap();
    laptop.devices.round().await;
    desktop.devices.round().await;
    assert_eq!(known(desktop), [Some(offer(9))]);
    assert!(desktop.store.conversations_untold(10).unwrap().is_empty());
}

#[tokio::test]
async fn where_a_mail_was_left_is_told_apart_and_only_if_there_is_another_installation() {
    let w = world(true).await;
    let World { laptop, desktop, book, boxes, bob, .. } = &w;
    let (me, peer) = (laptop.me.addr_key, bob.me.addr_key);
    let left = |s: &LocalStore, id: u8| {
        let boxed = s.sent_boxed(&me, &peer, &[id; 16], 100, 100).unwrap();
        s.queue_device_events(&[DeviceEvent::Boxed(boxed).encode().unwrap()]).unwrap();
    };
    laptop.devices.round().await;
    let held = boxes.held().len();
    left(&laptop.store, 1);
    laptop.devices.round().await;
    assert_eq!(boxes.held().len(), held, "nobody to tell");
    assert!(laptop.store.device_queue(10).unwrap().is_empty());
    desktop.devices.round().await;
    laptop.devices.round().await;
    let id = laptop.send(book, BOB, "a un casillero").await;
    let message_id = laptop.store.get_sent(id).unwrap().unwrap().summary.message_id;
    let boxed = laptop.store.sent_boxed(&me, &peer, &message_id, 100, 100).unwrap();
    laptop.store.queue_device_events(&[DeviceEvent::Boxed(boxed).encode().unwrap()]).unwrap();
    // In a message of its own: an installation that does not know the kind still takes the mail.
    let held = boxes.held().len();
    laptop.devices.round().await;
    assert_eq!(boxes.held().len(), held + 2);
    desktop.devices.round().await;
    let there = desktop.store.find_sent(&message_id).unwrap().unwrap();
    assert_eq!(desktop.store.sent_recipients(there).unwrap()[0].delivery, crate::store::Delivery::Boxed);
}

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
        DeviceEvent::Conversation(Conversation { addr_key: [1; 32], peer_key: [2; 32], peer_offer: None }),
        DeviceEvent::Conversation(Conversation { addr_key: [1; 32], peer_key: [2; 32], peer_offer: Some(offer(9)) }),
        DeviceEvent::Name("Portátil de casa".into()),
        DeviceEvent::Forgotten { id: [7; 16] },
        DeviceEvent::Pair(PairMessage { id: [8; 16], at: 1_800_000_000, step: Step::Ready { upload: [6; 16] } }),
        DeviceEvent::Given { addr_key: [1; 32], peer_key: [2; 32], ids: vec![[3; 16]; 200] },
        DeviceEvent::Boxed(Boxed {
            addr_key: [1; 32],
            peer_key: [2; 32],
            message_id: [3; 16],
            boxed_at: 1_800_000_000,
            expected: true,
        }),
        DeviceEvent::Have { kind: 3, addr_key: [1; 32], ids: vec![[5; 16]; 64] },
        DeviceEvent::Flags { addr_key: [1; 32], server_id: "abc".into(), starred: Some(true), archived: None },
        DeviceEvent::Flags { addr_key: [1; 32], server_id: "abc".into(), starred: None, archived: Some(false) },
    ];
    let content: Vec<u8> = events.iter().flat_map(|e| e.encode().unwrap().to_vec()).collect();
    assert!(DeviceEvent::decode_all(&content).unwrap() == events);
    assert!(DeviceEvent::decode_all(&content[..content.len() - 1]).is_none(), "cut short");
    assert!(DeviceEvent::decode_all(&[0xee]).is_none(), "an event nobody knows");
    let named = |length| DeviceEvent::Name("x".repeat(length)).encode().unwrap();
    assert!(DeviceEvent::decode_all(&named(MAX_NAME)).is_some());
    assert!(DeviceEvent::decode_all(&named(MAX_NAME + 1)).is_none(), "a name longer than any app writes");
    assert!(DeviceEvent::decode_all(&[]).unwrap().is_empty());
    let most = crate::mail::channels::receipts::IDS_PER_EVENT;
    let longest = DeviceEvent::Given { addr_key: [1; 32], peer_key: [2; 32], ids: vec![[3; 16]; most] };
    assert!(longest.encode().unwrap().len() <= content_room());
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
    assert_eq!(w.desktop.devices.round().await.applied, 2, "only the hello and the name");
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

/// The new installation never saw how far the other's clock had gone: its marks still count as the later ones.
#[tokio::test]
async fn a_new_installation_marks_count_even_if_it_missed_everything_before() {
    let w = world(true).await;
    w.bob.send(&w.book, ALICE, "vuelta").await;
    w.laptop.fetch(&w.book).await;
    let unread = MessageFlags { is_read: Some(false), ..READ };
    for flags in [READ, unread, READ] {
        w.laptop.flags(w.laptop.message_ids(), flags).await;
        w.laptop.devices.round().await;
    }
    // Eight days later those boxes are gone, and a second installation starts and marks the mail unread.
    w.boxes.expire_all();
    w.laptop.devices.skew(8 * DAY);
    w.desktop.devices.skew(8 * DAY);
    w.desktop.fetch(&w.book).await;
    w.desktop.flags(w.desktop.message_ids(), unread).await;
    w.desktop.devices.round().await;
    w.laptop.devices.round().await;
    assert_eq!(w.laptop.inbox(), vec![("vuelta".to_string(), false, false)]);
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

/// Rounds of both, in turn, until neither has anything to tell the other.
async fn talk(w: &World) {
    for _ in 0..4 {
        w.laptop.devices.round().await;
        w.desktop.devices.round().await;
    }
}

fn shown_code(device: &Device) -> String {
    let Some((_, Phase::Compare(code))) = device.devices.pairing() else { panic!("{:?}", device.devices.pairing()) };
    code
}

#[tokio::test]
async fn a_new_device_is_paired_through_the_board_and_gets_the_secret_of_the_history() {
    let w = world(true).await;
    let (old, new) = (&w.laptop.devices, &w.desktop.devices);
    // The new one first: the old one finds its question when it starts.
    new.pair(PairRole::New).await.unwrap();
    assert!(new.pairing_active() && new.pair_poll().is_some() && !old.pairing_active());
    talk(&w).await;
    assert!(old.pairing().is_none(), "nothing happens without the user");
    old.pair(PairRole::Old).await.unwrap();
    talk(&w).await;
    assert_eq!(shown_code(&w.laptop), shown_code(&w.desktop));

    assert!(new.pair_confirm() && new.pair_work().is_none(), "nothing to bring yet");
    assert!(old.pair_confirm());
    let Some(PairWork::Send { secret }) = old.pair_work() else { panic!() };
    talk(&w).await;
    assert!(new.pair_work().is_none());
    old.pair_sent([6; 16]);
    talk(&w).await;
    let Some(PairWork::Fetch { secret: theirs, upload }) = new.pair_work() else { panic!() };
    assert_eq!((theirs, upload), (secret, hex::encode([6; 16])));
    assert_eq!(old.pairing().unwrap().1, Phase::Copying);
    new.pair_finished(true);
    talk(&w).await;
    assert_eq!((old.pairing().unwrap().1, new.pairing().unwrap().1), (Phase::Done, Phase::Done));
    assert!(!old.pairing_active() && !new.pairing_active() && old.pair_poll().is_none());
}

#[tokio::test]
async fn a_pairing_given_up_on_one_screen_ends_on_the_other_and_can_begin_again() {
    let w = world(true).await;
    let (old, new) = (&w.laptop.devices, &w.desktop.devices);
    old.pair(PairRole::Old).await.unwrap();
    new.pair(PairRole::New).await.unwrap();
    talk(&w).await;
    let first = shown_code(&w.laptop);
    new.pair_cancel();
    assert!(new.pairing().is_none() && new.pairing_active(), "the other one has to be told");
    talk(&w).await;
    assert_eq!(old.pairing().unwrap().1, Phase::Cancelled);
    assert!(!new.pairing_active());
    // Again, the old one first: it does not answer the question of before.
    old.pair(PairRole::Old).await.unwrap();
    talk(&w).await;
    assert_eq!(old.pairing().unwrap().1, Phase::Waiting);
    // The new one starts, changes its mind before anyone answers, and starts once more.
    new.pair(PairRole::New).await.unwrap();
    new.round().await;
    new.pair(PairRole::New).await.unwrap();
    talk(&w).await;
    assert_eq!(shown_code(&w.laptop), shown_code(&w.desktop));
    assert_ne!(shown_code(&w.laptop), first);
    // With the setting off there is nothing left of it.
    old.set_enabled(false);
    assert!(old.pairing().is_none() && !old.pairing_active());
}

#[tokio::test]
async fn names_are_seen_on_the_other_and_one_forgotten_comes_back_only_if_it_is_used() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    talk(&w).await;
    let of = async |d: &Device| d.devices.peers().await.unwrap().1.into_iter().next();
    assert_eq!(of(desktop).await.unwrap().1.name, default_name());
    laptop.store.set_device_name("Portátil").unwrap();
    laptop.devices.renamed();
    talk(&w).await;
    let (id, peer) = of(desktop).await.unwrap();
    assert_eq!(peer.name, "Portátil");
    let id: SenderId = hex::decode(id).unwrap().try_into().unwrap();
    assert!(desktop.devices.forget(&id).await.unwrap());
    assert!(!desktop.devices.forget(&id).await.unwrap(), "already");
    // While the laptop is not used it stays away, whatever the desktop does.
    desktop.devices.round().await;
    desktop.devices.round().await;
    assert!(of(desktop).await.is_none());
    laptop.devices.round().await;
    desktop.devices.round().await;
    assert_eq!(of(desktop).await.unwrap().1.name, "Portátil");
}

#[tokio::test]
async fn it_is_the_only_one_once_the_channel_says_so_and_never_while_anything_is_in_doubt() {
    let w = world(true).await;
    let restored = |device: &Device, days: i64| device.store.mark_restored(local_now() - days * DAY).unwrap();
    assert_eq!(w.laptop.devices.alone().await, None, "not read yet");
    w.laptop.devices.round().await;
    assert_eq!(w.laptop.devices.alone().await, Some(true));
    // Restored a while ago, or not so long: one switched off since before has not been heard.
    restored(&w.laptop, 60);
    assert_eq!(w.laptop.devices.alone().await, Some(true));
    restored(&w.laptop, 40);
    assert_eq!(w.laptop.devices.alone().await, Some(false));
    restored(&w.laptop, 60);
    // Another one speaks, and goes quiet.
    w.desktop.devices.round().await;
    w.laptop.devices.round().await;
    assert_eq!(w.laptop.devices.alone().await, Some(false));
    let (_, peers) = w.laptop.devices.peers().await.unwrap();
    let id = hex::decode(peers.keys().next().unwrap()).unwrap().try_into().unwrap();
    assert!(w.laptop.devices.forget(&id).await.unwrap());
    assert_eq!(w.laptop.devices.alone().await, Some(true));
    // Nothing written for days (the server does not take it), or the setting off.
    w.laptop.devices.skew(3 * DAY);
    assert_eq!(w.laptop.devices.alone().await, Some(false));
    w.laptop.devices.set_enabled(false);
    assert_eq!(w.laptop.devices.alone().await, Some(false));
}

#[tokio::test]
async fn a_channel_that_cannot_be_read_never_says_it_is_the_only_one() {
    let w = world(true).await;
    w.boxes.down.store(true, Ordering::SeqCst);
    w.laptop.devices.round().await;
    assert_eq!(w.laptop.devices.alone().await, None);
    w.boxes.down.store(false, Ordering::SeqCst);
    w.desktop.devices.round().await;
    w.laptop.devices.round().await;
    assert_eq!(w.laptop.devices.alone().await, Some(false), "the first whole reading goes back all the days");
}

mod held;

// ---------- The news of the boxes ----------

/// An installation of Alice's profile whose box requests go through a cover traffic of its own, as in the app.
fn covered(base: &BaseUrl, keys: &TestBox) -> (Device, Arc<crate::mail::cover::Cover>, tokio::sync::watch::Sender<bool>) {
    use crate::mail::cover::{Cover, CoverConfig};
    let quick = CoverConfig {
        round: Duration::from_millis(200),
        round_bounds: (Duration::from_millis(100), Duration::from_secs(3600)),
        recheck: Duration::from_secs(3600),
        reads_per_round: 4,
        write_mean: Duration::from_millis(15),
        decoy_life: 1000,
    };
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let cover = Arc::new(Cover::new(MailboxClient::new(transport.clone(), base.clone(), NO_PACE), quick, true));
    let (stop, stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(cover.clone().run(stopped));
    let mut device = device(base, keys, ALICE, PROFILE_SEED, true);
    let client = MailboxClient::new(transport, base.clone(), NO_PACE).with_cover(cover.clone());
    device.devices = Arc::new(ProfileSync::new(device.store.clone(), client, Zeroizing::new(PROFILE_SEED), CONFIG, true));
    (device, cover, stop)
}

/// What the loop does: a round of the profile's channel at the start of a round of the cover traffic.
async fn turn(device: &Device, cover: &crate::mail::cover::Cover) -> Round {
    let mut rounds = cover.rounds();
    rounds.borrow_and_update();
    rounds.changed().await.unwrap();
    device.devices.round().await
}

#[tokio::test]
async fn with_the_news_the_profiles_channel_asks_only_for_the_boxes_announced() {
    let w = world(true).await;
    w.boxes.news.store(true, Ordering::SeqCst);
    let alice = TestBox::new(0xa1);
    let (laptop, laptop_cover, _stop_laptop) = covered(&w._server.base, &alice);
    let (desktop, desktop_cover, _stop_desktop) = covered(&w._server.base, &alice);
    let (me, peer) = (laptop.me.addr_key, w.bob.me.addr_key);
    let known = |d: &Device| d.store.conversations().unwrap().len();

    // The first rounds read the days of the window box by box, as before, and mark them; both say hello.
    for _ in 0..3 {
        turn(&laptop, &laptop_cover).await;
        turn(&desktop, &desktop_cover).await;
    }
    // Up to date and marked: rounds with nothing new ask for no box.
    w.boxes.asked.lock().unwrap().clear();
    for _ in 0..2 {
        assert_eq!(turn(&laptop, &laptop_cover).await.read, 0);
        assert_eq!(turn(&desktop, &desktop_cover).await.read, 0);
    }
    assert_eq!(w.boxes.asked.lock().unwrap().len(), 0);

    // The laptop tells of a conversation: the desktop asks for that box, which is there, and for no other.
    laptop.store.conversation_open(&me, &peer, 1).unwrap();
    assert_eq!(turn(&laptop, &laptop_cover).await.written, 1);
    let round = turn(&desktop, &desktop_cover).await;
    assert_eq!((round.read, known(&desktop)), (1, 1));
    let asked = w.boxes.asked.lock().unwrap().clone();
    assert!(!asked.is_empty() && asked.iter().all(|id| w.boxes.boxes.lock().unwrap().contains_key(id)), "{}", asked.len());
    for cover in [&laptop_cover, &desktop_cover] {
        assert!(cover.with_news() && cover.counts().decoy_reads == 0);
    }
}

#[tokio::test]
async fn with_the_news_two_installations_that_write_at_the_same_place_still_hear_each_other() {
    let w = world(true).await;
    w.boxes.news.store(true, Ordering::SeqCst);
    let alice = TestBox::new(0xa1);
    let (laptop, laptop_cover, _stop_laptop) = covered(&w._server.base, &alice);
    let (desktop, desktop_cover, _stop_desktop) = covered(&w._server.base, &alice);
    let me = laptop.me.addr_key;
    for _ in 0..3 {
        turn(&laptop, &laptop_cover).await;
        turn(&desktop, &desktop_cover).await;
    }
    // Each begins a conversation and both write in the same round, at the same next box of the day: one finds it
    // taken, reads it and writes after it.
    laptop.store.conversation_open(&me, &[0xc1; 32], 1).unwrap();
    desktop.store.conversation_open(&me, &[0xc2; 32], 1).unwrap();
    let (first, second) = tokio::join!(laptop.devices.round(), desktop.devices.round());
    assert_eq!(first.written + second.written, 2);
    assert_eq!(first.conflicts + second.conflicts, 1);
    for _ in 0..3 {
        turn(&laptop, &laptop_cover).await;
        turn(&desktop, &desktop_cover).await;
    }
    for device in [&laptop, &desktop] {
        assert_eq!(device.store.conversations().unwrap().len(), 2);
    }
    // And once both are up to date, nothing is asked again.
    w.boxes.asked.lock().unwrap().clear();
    turn(&laptop, &laptop_cover).await;
    turn(&desktop, &desktop_cover).await;
    assert_eq!(w.boxes.asked.lock().unwrap().len(), 0);
}
