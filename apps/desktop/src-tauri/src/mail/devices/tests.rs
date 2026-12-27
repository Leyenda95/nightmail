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
    watch_poll: Duration::from_secs(1),
    watch_for: Duration::from_secs(15),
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
    /// Seconds the clock of the news has been set back.
    news_behind: std::sync::atomic::AtomicU64,
    /// Boxes asked for (`GET`), whether they were there or not.
    asked: Mutex<Vec<[u8; 32]>>,
    /// The boxes that have had their round, in the order they had it: 20 after 20, they are the groups
    /// (`apps/server/src/boxes/store.ts`). One written at `/now` on a server with rounds is in none until then.
    grouped: Mutex<Vec<[u8; 32]>>,
    /// Groups asked for (`GET /v1/boxes/group/<n>`).
    groups_asked: Mutex<Vec<u32>>,
    /// A server with rounds: a box written as always waits here, unreadable, until [`Self::round`]; one written at
    /// `/now` does not.
    held: std::sync::atomic::AtomicBool,
    waiting: Mutex<HashMap<[u8; 32], Vec<u8>>>,
    /// Boxes written at `/now`.
    now_writes: AtomicUsize,
    /// Every box written is taken, and its answer never comes.
    answers_lost: std::sync::atomic::AtomicBool,
}

impl BoxServer {
    /// The server's round: what waited can be read.
    fn round(&self) {
        let waiting = std::mem::take(&mut *self.waiting.lock().unwrap());
        let mut boxes = self.boxes.lock().unwrap();
        boxes.extend(waiting);
        // Every box readable has now had its round: the ones read before it too.
        let mut grouped = self.grouped.lock().unwrap();
        let mut new: Vec<[u8; 32]> = boxes.keys().filter(|id| !grouped.contains(id)).copied().collect();
        new.sort_unstable();
        grouped.extend(new);
    }

    /// The group of a box that has had its round, from 1; 0 for one that has not.
    fn group_of(&self, id: &[u8; 32]) -> u32 {
        let at = self.grouped.lock().unwrap().iter().position(|grouped| grouped == id);
        at.map_or(0, |at| 1 + u32::try_from(at / boxes::GROUP_SLOTS).unwrap())
    }

    fn written(&self) -> std::collections::HashSet<[u8; 32]> {
        self.boxes.lock().unwrap().keys().copied().collect()
    }

    /// The box can no longer be opened by whoever reads it now (its place stays taken).
    fn lose(&self, id: &[u8; 32]) {
        if let Some(record) = self.boxes.lock().unwrap().get_mut(id) {
            record.iter_mut().for_each(|byte| *byte ^= 0x5a);
        }
    }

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
            let now = u64::try_from(local_now()).unwrap() - self.news_behind.load(Ordering::SeqCst);
            let listed: Vec<([u8; 32], u32)> = self.boxes.lock().unwrap().keys().map(|id| (*id, self.group_of(id))).collect();
            let body = crate::mail::box_news::Tranche::body(now, now - now % 3600 - 3600, now, &listed);
            return Some(Reply::new(200).body(body));
        }
        if let Some(day) = rest.strip_prefix("news/").filter(|_| self.news.load(Ordering::SeqCst)) {
            // A whole day, with nothing in it but what the recent tranche lists.
            let now = u64::try_from(local_now()).unwrap() - self.news_behind.load(Ordering::SeqCst);
            let start = day.parse::<u64>().ok()? * 86_400;
            let end = now.min(start + 86_400);
            return Some(Reply::new(200).body(crate::mail::box_news::Tranche::body(now, start, end, &[])));
        }
        if let Some(group) = rest.strip_prefix("group/").filter(|_| self.news.load(Ordering::SeqCst)) {
            // The group whole, each box sealed under its id (`apps/server/src/api/boxes.ts`).
            let group: u32 = group.parse().ok()?;
            self.groups_asked.lock().unwrap().push(group);
            let boxes = self.boxes.lock().unwrap();
            let held = boxes.iter().filter(|(id, _)| self.group_of(id) == group);
            let held: Vec<_> = held.map(|(id, record)| (*id, boxes::Found::Record(record.clone()))).collect();
            return Some(Reply::new(200).body(boxes::Group::answer(&held)));
        }
        let (rest, now) = match rest.strip_suffix("/now") {
            Some(rest) => (rest, true),
            None => (rest, false),
        };
        let id: [u8; 32] = hex::decode(rest).ok()?.try_into().ok()?;
        if now {
            self.now_writes.fetch_add(1, Ordering::SeqCst);
        }
        if request.method == "GET" {
            self.asked.lock().unwrap().push(id);
        }
        let mut boxes = self.boxes.lock().unwrap();
        let mut waiting = self.waiting.lock().unwrap();
        Some(match request.method.as_str() {
            "GET" if !now => match boxes.get(&id) {
                Some(record) => Reply::new(200).body(record.clone()),
                None => Reply::new(404),
            },
            "POST" if boxes.contains_key(&id) || waiting.contains_key(&id) => Reply::new(409).body(r#"{"error":"box_exists"}"#),
            "POST" if request.body.len() == boxes::RECORD_LENGTH => {
                if self.held.load(Ordering::SeqCst) && !now {
                    waiting.insert(id, request.body.clone());
                } else {
                    boxes.insert(id, request.body.clone());
                    // Without rounds a box is in its group as it is written; with them, one read at once is in none yet.
                    if !self.held.load(Ordering::SeqCst) {
                        self.grouped.lock().unwrap().push(id);
                    }
                }
                if self.answers_lost.load(Ordering::SeqCst) {
                    return Some(Reply::hang());
                }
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
    let me = TestBox { addr_key: keys.addr_key, kem_seed: keys.kem_seed, auth_seed: keys.auth_seed };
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
    // Each test turns on what it looks at: the app always keeps the marks here and deletes what is held.
    store.set_marks_local(false).unwrap();
    store.set_holding_enabled(false).unwrap();
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = || MailboxClient::new(transport.clone(), base.clone(), NO_PACE);
    let devices = Arc::new(ProfileSync::new(store.clone(), client(), Zeroizing::new(seed), CONFIG, on));
    // As in the app: with the profile's only installation, the copies of «Enviados» do not go up.
    let lone = devices.clone();
    let alone: crate::mail::send::Alone = Arc::new(move || {
        let devices = lone.clone();
        Box::pin(async move { devices.alone().await })
    });
    let outbox = Outbox::new(client(), store.clone()).with_alone(alone);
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
        tb.recipient(address);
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
        DeviceEvent::Leaving,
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

/// The question when the window is closed counts what another installation is still to be told, only while there is
/// one: alone, nobody waits for it. A round tells it.
#[tokio::test]
async fn what_is_still_to_be_told_counts_only_with_another_installation() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    w.bob.send(&w.book, ALICE, "uno").await;
    assert_eq!(laptop.fetch(&w.book).await, 1);
    let ids = laptop.message_ids();
    laptop.flags(ids.clone(), READ).await;
    assert!(!laptop.devices.waiting_to_tell().await, "alone: nobody to tell");
    laptop.devices.round().await;
    desktop.devices.round().await;
    laptop.devices.round().await;
    laptop.flags(ids.clone(), DELETE).await;
    assert!(laptop.devices.waiting_to_tell().await, "the desktop is to be told");
    laptop.devices.round().await;
    assert!(!laptop.devices.waiting_to_tell().await, "told");
    laptop.flags(ids, READ).await;
    laptop.devices.set_enabled(false);
    assert!(!laptop.devices.waiting_to_tell().await, "with the setting off nothing is told");
}

/// An installation the others do not know yet has something to say at a lock, but nothing to ask about when closing.
#[tokio::test]
async fn a_new_installation_is_unannounced_until_its_first_round() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    assert!(!laptop.devices.unannounced().await, "created here: no others to tell");
    laptop.store.mark_restored(local_now()).unwrap();
    desktop.store.mark_restored(local_now()).unwrap();
    assert!(laptop.devices.unannounced().await && !laptop.devices.waiting_to_tell().await);
    laptop.devices.round().await;
    assert!(!laptop.devices.unannounced().await);
    desktop.devices.set_enabled(false);
    assert!(!desktop.devices.unannounced().await);
}

/// Just restored, and its first round cut (a lock, the app closed) once the server had its `Hello`: the next one comes
/// from the same installation, not from another, and until something of it is known to have been written it still has
/// to be announced.
#[tokio::test]
async fn a_first_round_cut_after_its_write_does_not_leave_the_installation_twice_on_the_others_lists() {
    let w = world(true).await;
    let (restored, desktop) = (&w.laptop, &w.desktop);
    restored.store.mark_restored(local_now()).unwrap();
    w.boxes.answers_lost.store(true, Ordering::SeqCst);
    let cut = tokio::time::timeout(Duration::from_millis(500), restored.devices.round()).await;
    assert!(cut.is_err() && w.boxes.held().len() == 1, "the server has it, and the round did not end");
    assert!(restored.devices.unannounced().await, "kept, but not as announced");
    w.boxes.answers_lost.store(false, Ordering::SeqCst);
    assert!(restored.devices.round().await.written > 0);
    assert!(!restored.devices.unannounced().await);
    desktop.devices.round().await;
    let (_, known) = desktop.devices.peers().await.unwrap();
    let me = hex::encode(restored.devices.load().await.unwrap().sds.me());
    assert_eq!(known.into_keys().collect::<Vec<_>>(), [me], "one, and the one it goes on being");
}

#[tokio::test]
async fn a_mark_for_a_mail_not_downloaded_yet_waits_for_it_and_the_mail_comes_in_with_it() {
    let w = world(true).await;
    // The desktop is caught up with its mailbox: what it stores from now on is new mail.
    assert_eq!(w.desktop.fetch(&w.book).await, 0);
    // They know each other: a star is only told while there is another installation.
    w.laptop.devices.round().await;
    w.desktop.devices.round().await;
    w.laptop.devices.round().await;
    w.bob.send(&w.book, ALICE, "tarde").await;
    w.bob.send(&w.book, ALICE, "sin leer").await;
    assert_eq!(w.laptop.fetch(&w.book).await, 2);
    let ids = w.laptop.message_ids();
    w.laptop.flags(vec![ids[0]], MessageFlags { starred: Some(true), ..READ }).await;
    w.laptop.devices.round().await;
    // The desktop reads the channel before it downloads the mail: the marks are kept for it.
    assert_eq!(w.desktop.devices.round().await.applied, 0, "nothing here to apply it to");
    assert_eq!(w.desktop.store.device_waiting_count().unwrap(), 1, "the read mark and the star, kept together");
    let target = SyncTarget { addr_key: w.desktop.me.addr_key, address: ALICE.into(), keys: w.desktop.me.keys() };
    let report = w.desktop.sync.sync_one(&target, &w.book).await.unwrap().report;
    assert_eq!((report.stored, report.fresh), (2, 1), "the one read on the laptop is not new mail here");
    assert_eq!(
        w.desktop.inbox(),
        vec![("tarde".to_string(), true, false), ("sin leer".to_string(), false, false)],
        "stored already read, without waiting for the next round"
    );
    let starred = w.desktop.store.list_messages(&MessageFilter::default()).unwrap();
    assert!(starred.iter().any(|m| m.starred), "the star came with it");
    assert_eq!(w.desktop.store.device_waiting_count().unwrap(), 0, "nothing kept once applied");
    // Nothing of it waits for the server: the laptop tells it itself.
    assert!(w.desktop.store.pending_read_marks(&w.desktop.me.addr_key, i64::MAX, 10).unwrap().is_empty());
    w.desktop.devices.round().await;
    assert_eq!(w.desktop.inbox()[0], ("tarde".to_string(), true, false));
}

#[tokio::test]
async fn a_mark_kept_for_a_mail_that_never_comes_is_forgotten_after_its_wait() {
    let w = world(true).await;
    w.bob.send(&w.book, ALICE, "nunca").await;
    w.laptop.fetch(&w.book).await;
    w.laptop.flags(w.laptop.message_ids(), READ).await;
    w.laptop.devices.round().await;
    w.desktop.devices.round().await;
    assert_eq!(w.desktop.store.device_waiting_count().unwrap(), 1);
    w.desktop.devices.skew(CONFIG.mark_wait + 60);
    w.desktop.devices.round().await;
    assert_eq!(w.desktop.store.device_waiting_count().unwrap(), 0);
}

#[tokio::test]
async fn a_mark_kept_for_a_mail_stored_another_way_is_applied_at_the_next_round() {
    let w = world(true).await;
    w.desktop.devices.round().await;
    let (addr_key, server_id) = (w.desktop.me.addr_key, "0123456789abcdef0123456789abcdef");
    let mark = crate::store::WaitingMark { is_read: Some(true), ..Default::default() };
    w.desktop.store.device_wait(&addr_key, server_id, mark, local_now()).unwrap();
    // Taken when the mail is stored, whatever the way.
    let message = crate::store::NewMessage {
        addr_key,
        server_id: server_id.into(),
        received_at: local_now(),
        size_bucket: 4096,
        raw: b"Subject: hola\r\n\r\ncuerpo".to_vec(),
        parsed: crate::store::ParsedFields { subject: Some("hola".into()), ..Default::default() },
    };
    w.desktop.store.insert_message(&message).unwrap().unwrap();
    assert_eq!(w.desktop.inbox(), vec![("hola".to_string(), true, false)]);
    assert_eq!(w.desktop.store.device_waiting_count().unwrap(), 0);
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
    assert!(w.laptop.store.device_state().unwrap().is_none());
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
    let Some(PairStatus { phase: Phase::Compare(code), .. }) = device.devices.pairing() else {
        panic!("{:?}", device.devices.pairing())
    };
    code
}

fn phase(devices: &ProfileSync) -> Phase {
    devices.pairing().expect("a pairing").phase
}

#[tokio::test]
async fn a_new_device_is_paired_through_the_board_and_gets_the_secret_of_the_history() {
    let w = world(true).await;
    let (old, new) = (&w.laptop.devices, &w.desktop.devices);
    talk(&w).await;
    // Only the new one is touched: the old one answers by itself, and its user sees the code.
    new.pair(PairRole::New).await.unwrap();
    assert!(new.pairing_active() && new.pair_poll().is_some() && !old.pairing_active());
    talk(&w).await;
    assert_eq!(old.pairing().unwrap().role, PairRole::Old);
    assert_eq!(shown_code(&w.laptop), shown_code(&w.desktop));

    assert!(new.pair_confirm() && new.pair_work().is_none(), "nothing to bring yet");
    assert!(!new.pairing().unwrap().peer_confirmed);
    talk(&w).await;
    assert!(old.pairing().unwrap().peer_confirmed, "told that the other user said so");
    assert!(old.pair_confirm());
    let Some(PairWork::Send { secret }) = old.pair_work() else { panic!() };
    talk(&w).await;
    let status = new.pairing().unwrap();
    assert!(status.peer_confirmed && !status.uploaded, "both said so, and it is still going up");
    assert!(new.pair_work().is_none());
    old.pair_sent([6; 16]);
    assert!(old.pairing().unwrap().uploaded);
    talk(&w).await;
    assert!(new.pairing().unwrap().uploaded);
    let Some(PairWork::Fetch { secret: theirs, upload }) = new.pair_work() else { panic!() };
    assert_eq!((theirs, upload), (secret, hex::encode([6; 16])));
    assert_eq!(phase(old), Phase::Copying);
    new.pair_finished(true);
    talk(&w).await;
    assert_eq!((phase(old), phase(new)), (Phase::Done, Phase::Done));
    assert!(!old.pairing_active() && !new.pairing_active() && old.pair_poll().is_none());
    // A pairing makes no device more: each one still knows only the other.
    assert_eq!((old.peers().await.unwrap().1.len(), new.peers().await.unwrap().1.len()), (1, 1));
}

#[tokio::test]
async fn a_pairing_given_up_on_one_screen_ends_on_the_other_and_can_begin_again() {
    let w = world(true).await;
    let (old, new) = (&w.laptop.devices, &w.desktop.devices);
    new.pair(PairRole::New).await.unwrap();
    talk(&w).await;
    let first = shown_code(&w.laptop);
    new.pair_cancel();
    assert!(new.pairing().is_none() && new.pairing_active(), "the other one has to be told");
    talk(&w).await;
    assert_eq!(phase(old), Phase::Cancelled, "its user saw the code: told why it went");
    assert!(!new.pairing_active());
    // The new one starts, changes its mind before anyone answers, and starts once more: the answer to the first ask
    // ends without its user seeing anything.
    new.pair(PairRole::New).await.unwrap();
    new.round().await;
    new.pair(PairRole::New).await.unwrap();
    talk(&w).await;
    assert_eq!(shown_code(&w.laptop), shown_code(&w.desktop));
    assert_ne!(shown_code(&w.laptop), first);
    // Given up after the answer and before going on: the answer is forgotten here without a word.
    new.pair_cancel();
    talk(&w).await;
    assert_eq!(phase(old), Phase::Cancelled);
    old.pair_cancel();
    new.pair(PairRole::New).await.unwrap();
    new.round().await;
    old.round().await;
    assert!(old.pairing().is_some_and(|status| status.phase == Phase::Waiting) && old.pairing_active());
    new.pair_cancel();
    new.round().await;
    old.round().await;
    assert!(old.pairing().is_none() && !old.pairing_active());
    // With the setting off there is nothing left of it.
    new.pair(PairRole::New).await.unwrap();
    talk(&w).await;
    old.set_enabled(false);
    assert!(old.pairing().is_none() && !old.pairing_active());
}

/// The old device had heard a third installation of the profile whose message the
/// new one could not read, so every message of the old one after it waited for it (an hour, `pending_max`) and the new
/// one stayed in «Esperando la confirmación». The steps of a pairing do not wait for that.
#[tokio::test]
async fn a_pairing_goes_on_though_the_other_device_heard_one_this_one_cannot_read() {
    let w = world(true).await;
    let (old, new) = (&w.laptop.devices, &w.desktop.devices);
    talk(&w).await;
    let third = device(&w._server.base, &w.laptop.me, ALICE, PROFILE_SEED, true);
    let before = w.boxes.written();
    third.devices.round().await;
    let its: Vec<_> = w.boxes.written().difference(&before).copied().collect();
    assert!(!its.is_empty());
    old.round().await;
    its.iter().for_each(|id| w.boxes.lose(id));

    new.pair(PairRole::New).await.unwrap();
    talk(&w).await;
    assert_eq!(shown_code(&w.laptop), shown_code(&w.desktop));
    assert!(new.pair_confirm() && old.pair_confirm());
    let Some(PairWork::Send { .. }) = old.pair_work() else { panic!() };
    talk(&w).await;
    assert!(new.pairing().unwrap().peer_confirmed, "the old one's confirmation came");
    old.pair_sent([6; 16]);
    talk(&w).await;
    assert!(matches!(new.pair_work(), Some(PairWork::Fetch { .. })), "and so did the history's name");
    new.pair_finished(true);
    talk(&w).await;
    assert_eq!((phase(old), phase(new)), (Phase::Done, Phase::Done));
}

/// On a server with rounds: every step waited for one (30 s), and a box another
/// installation had taken but the server did not show yet was skipped, so what was written there was never read.
#[tokio::test]
async fn with_rounds_a_pairing_waits_for_none_and_a_box_not_shown_yet_is_not_skipped() {
    let w = world(true).await;
    let (old, new) = (&w.laptop.devices, &w.desktop.devices);
    talk(&w).await;
    w.boxes.held.store(true, Ordering::SeqCst);
    // Never a round of the server: the whole pairing goes through boxes readable at once.
    new.pair(PairRole::New).await.unwrap();
    talk(&w).await;
    assert_eq!(shown_code(&w.laptop), shown_code(&w.desktop));
    assert!(new.pair_confirm() && old.pair_confirm());
    let Some(PairWork::Send { .. }) = old.pair_work() else { panic!() };
    old.pair_sent([6; 16]);
    talk(&w).await;
    assert!(matches!(new.pair_work(), Some(PairWork::Fetch { .. })));
    assert!(w.boxes.now_writes.load(Ordering::SeqCst) > 0);
    new.pair_finished(true);
    talk(&w).await;
    assert_eq!((phase(old), phase(new)), (Phase::Done, Phase::Done));
    old.pair_cancel();
    new.pair_cancel();
    talk(&w).await;
    w.boxes.round();

    // Out of a pairing, the laptop's name waits for the round; the desktop, writing its own, finds the place taken.
    w.laptop.store.set_device_name("Portátil").unwrap();
    old.renamed();
    old.round().await;
    w.desktop.store.set_device_name("Sobremesa").unwrap();
    new.renamed();
    new.round().await;
    new.round().await;
    w.boxes.round();
    new.round().await;
    let names: Vec<String> = new.peers().await.unwrap().1.into_values().map(|peer| peer.name).collect();
    assert_eq!(names, ["Portátil"], "what was in the taken place was read once shown");
}

#[tokio::test]
async fn looking_at_the_devices_reads_the_channel_at_once_for_a_while() {
    let w = world(true).await;
    let old = &w.laptop.devices;
    assert!(old.pair_poll().is_none());
    assert!(old.watch());
    assert!(!old.watch(), "already looking");
    assert_eq!(old.pair_poll(), Some(old.config().watch_poll));
    old.skew(i64::try_from(old.config().watch_for.as_secs()).unwrap() + 1);
    assert!(old.pair_poll().is_none());
}

#[tokio::test]
async fn names_are_seen_on_the_other_and_one_signed_out_leaves_for_good() {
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
    desktop.devices.round().await;
    assert!(of(desktop).await.is_none());
    assert!(!laptop.devices.signed_out());
    // The laptop reads it: it is signed out, kept for its next opening, and says nothing more.
    laptop.devices.round().await;
    assert!(laptop.devices.signed_out());
    assert!(!desktop.devices.signed_out());
    assert!(laptop.store.get_meta(SIGNED_OUT).unwrap().is_some());
    assert_eq!(laptop.devices.round().await, Round::default());
    desktop.devices.round().await;
    assert!(of(desktop).await.is_none(), "it does not come back");
}

/// Signed out while switched off for more than a day, its next round reads the sign out and would also
/// write its due `Hello`: it writes nothing, and the other does not take it back.
#[tokio::test]
async fn one_signed_out_with_a_hello_due_writes_nothing_and_does_not_come_back() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    talk(&w).await;
    let id: SenderId = hex::decode(desktop.devices.peers().await.unwrap().1.into_keys().next().unwrap()).unwrap().try_into().unwrap();
    assert!(desktop.devices.forget(&id).await.unwrap());
    desktop.devices.round().await;
    // A day later: its `Hello` is due.
    laptop.devices.skew(DAY);
    let round = laptop.devices.round().await;
    assert!(laptop.devices.signed_out());
    assert_eq!(round.written, 0, "not a word after reading it");
    desktop.devices.skew(DAY);
    desktop.devices.round().await;
    assert!(desktop.devices.peers().await.unwrap().1.is_empty(), "it does not come back");
}

/// One signed out that writes before hearing it (the sign out was lost on the way) is not taken back, and
/// is told again.
#[tokio::test]
async fn a_hello_of_one_signed_out_is_not_taken_and_the_sign_out_is_told_again() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    talk(&w).await;
    let id: SenderId = laptop.devices.load().await.unwrap().sds.me();
    assert!(desktop.devices.forget(&id).await.unwrap());
    let before = w.boxes.written();
    desktop.devices.round().await;
    w.boxes.written().difference(&before).for_each(|id| w.boxes.lose(id));
    laptop.devices.skew(DAY);
    assert!(laptop.devices.round().await.written > 0, "its `Hello`");
    assert!(!laptop.devices.signed_out());
    desktop.devices.skew(DAY);
    desktop.devices.round().await;
    assert!(desktop.devices.peers().await.unwrap().1.is_empty(), "its `Hello` is not taken");
    assert!(desktop.devices.load().await.unwrap().signed_off.contains_key(&id), "remembered");
    laptop.devices.round().await;
    assert!(laptop.devices.signed_out(), "told again");
    desktop.devices.round().await;
    assert!(desktop.devices.peers().await.unwrap().1.is_empty());
}

/// The sign out is taken as soon as its box is read, without waiting for its causal history.
#[tokio::test]
async fn a_sign_out_is_heard_at_once_though_its_history_is_missing() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    talk(&w).await;
    // A third installation the laptop cannot read: whatever the desktop writes after hearing it waits for it.
    let third = device(&w._server.base, &w.laptop.me, ALICE, PROFILE_SEED, true);
    let before = w.boxes.written();
    third.devices.round().await;
    let its: Vec<_> = w.boxes.written().difference(&before).copied().collect();
    desktop.devices.round().await;
    its.iter().for_each(|id| w.boxes.lose(id));
    let id: SenderId = laptop.devices.load().await.unwrap().sds.me();
    assert!(desktop.devices.forget(&id).await.unwrap());
    desktop.devices.round().await;
    assert_eq!(laptop.devices.round().await.written, 0);
    assert!(laptop.devices.signed_out());
}

/// A device that asks again and again in one pairing draws no number after the second ask, and is not
/// answered for a while; nor is any device past a few asks.
#[tokio::test]
async fn a_device_that_asks_too_often_is_not_answered_for_a_while() {
    let w = world(true).await;
    let old = &w.laptop.devices;
    let (me, thief, now) = ([7; 16], [3; 16], local_now());
    let ask = |at: i64| {
        let (asking, step) = Pairing::start(PairRole::New, thief, at);
        asking.message(step.unwrap(), at)
    };
    // Asks, and keeps the pairing that asked.
    let ask_with = |at: i64| {
        let (asking, step) = Pairing::start(PairRole::New, thief, at);
        old.pair_step(me, thief, asking.message(step.unwrap(), at), at);
        asking
    };
    // An old device's pairing that failed before any code is not shown: `None`.
    let waiting = || old.pairing().is_some_and(|status| status.phase == Phase::Waiting);
    old.pair_step(me, thief, ask(now), now);
    old.pair_step(me, thief, ask(now), now);
    assert!(waiting(), "asked again once: answered");
    old.pair_step(me, thief, ask(now), now);
    assert!(old.pairing().is_none(), "a third time: no more numbers");
    old.pair_step(me, thief, ask(now), now);
    assert!(old.pairing().is_none(), "and not answered for a while");
    old.skew(pairing::LIFE + 1);
    let later = now + pairing::LIFE + 1;
    // Asks given up one after the other, each with its cancel: only a few are answered.
    let mut asking = ask_with(later);
    assert!(waiting(), "answered again after a while");
    let mut answered = 1;
    for _ in 0..ASKS_PER_DEVICE + 2 {
        old.pair_step(me, thief, asking.message(Step::Cancel, later), later);
        asking = ask_with(later);
        answered += usize::from(waiting());
    }
    assert_eq!(answered, ASKS_PER_DEVICE);
}

/// Signed out while locked: the unlock waits for the first round (or the word itself) before letting the user in, and
/// only for a short while if the channel does not answer.
#[tokio::test]
async fn an_unlock_hears_a_sign_out_before_the_mailbox_shows() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    talk(&w).await;
    let short = Duration::from_millis(50);
    // Nothing read in this wait: in, as before.
    assert!(!laptop.devices.settle_at_unlock(short).await);
    let id: SenderId = hex::decode(desktop.devices.peers().await.unwrap().1.into_keys().next().unwrap()).unwrap().try_into().unwrap();
    assert!(desktop.devices.forget(&id).await.unwrap());
    desktop.devices.round().await;
    // A round that ends without the word lets the wait go at once, signed in.
    let quiet = device(&w._server.base, &TestBox::new(0xb2), ALICE, PROFILE_SEED, true);
    let (heard, _) = tokio::join!(quiet.devices.settle_at_unlock(Duration::from_secs(60)), quiet.devices.round());
    assert!(!heard);
    // The laptop unlocks (a new session over its store): its first round brings it, and the user is not let in.
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = MailboxClient::new(transport, laptop.base.clone(), NO_PACE);
    let unlocked = ProfileSync::new(laptop.store.clone(), client, Zeroizing::new(PROFILE_SEED), CONFIG, true);
    let (heard, _) = tokio::join!(unlocked.settle_at_unlock(Duration::from_secs(60)), unlocked.round());
    assert!(heard);
    assert!(unlocked.settle_at_unlock(short).await, "known at once from then on");
}

/// A sign out waited for the server's round (30 s) to be readable, and the unlock then
/// for a random moment of the cover traffic (2 to 15 s) to read it. Both go at once, also with a box before the sign out
/// that still waits for its round.
#[tokio::test]
async fn an_unlock_hears_at_once_a_sign_out_written_a_moment_before() {
    use crate::mail::cover::{Cover, CoverConfig};
    let w = world(true).await;
    w.boxes.news.store(true, Ordering::SeqCst);
    w.boxes.held.store(true, Ordering::SeqCst);
    let alice = TestBox::new(0xa1);
    let (laptop, laptop_cover, stop_laptop) = covered(&w._server.base, &alice);
    let (desktop, desktop_cover, _stop_desktop) = covered(&w._server.base, &alice);
    for _ in 0..4 {
        turn(&laptop, &laptop_cover).await;
        turn(&desktop, &desktop_cover).await;
        w.boxes.round();
    }
    // The laptop locks. The desktop writes something of its own, which waits for the server's round...
    stop_laptop.send(true).unwrap();
    desktop.store.set_device_name("Sobremesa").unwrap();
    desktop.devices.renamed();
    assert_eq!(turn(&desktop, &desktop_cover).await.written, 1);
    assert_eq!(w.boxes.waiting.lock().unwrap().len(), 1);
    // ... and signs the laptop out, which does not.
    let id: SenderId = laptop.devices.load().await.unwrap().sds.me();
    let before = w.boxes.now_writes.load(Ordering::SeqCst);
    assert!(desktop.devices.forget(&id).await.unwrap());
    turn(&desktop, &desktop_cover).await;
    assert_eq!(w.boxes.now_writes.load(Ordering::SeqCst), before + 1);
    // What comes after it waits as always.
    desktop.devices.renamed();
    turn(&desktop, &desktop_cover).await;
    assert_eq!(w.boxes.now_writes.load(Ordering::SeqCst), before + 1);

    // The laptop unlocks, with rounds as long as the real ones, and no round of the server in between.
    let unlock = || {
        let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
        let pace = CoverConfig { round: Duration::from_secs(30), write_mean: Duration::from_secs(20), ..CoverConfig::default() };
        let raw = MailboxClient::new(transport.clone(), w._server.base.clone(), NO_PACE);
        let cover = Arc::new(Cover::new(raw, pace, true));
        let client = MailboxClient::new(transport, w._server.base.clone(), NO_PACE).with_cover(cover.clone());
        let devices = ProfileSync::new(laptop.store.clone(), client, Zeroizing::new(PROFILE_SEED), CONFIG, true);
        (cover, devices)
    };
    let (cover, devices) = unlock();
    let (_stop, stopped) = tokio::sync::watch::channel(false);
    let mut opened = cover.hurried();
    tokio::spawn(cover.clone().run(stopped));
    opened.changed().await.unwrap();
    let (heard, _) = tokio::join!(devices.settle_at_unlock(Duration::from_secs(60)), devices.round());
    assert!(heard);
    assert_eq!(cover.counts().real_reads, 0, "none at a moment of the cover traffic");
}

/// The same with the sign out already in its group: the group is asked for at once, not at a moment of its own.
#[tokio::test]
async fn an_unlock_reads_at_once_a_sign_out_from_before() {
    let w = world(true).await;
    w.boxes.news.store(true, Ordering::SeqCst);
    let alice = TestBox::new(0xa1);
    let (laptop, laptop_cover, _stop_laptop) = covered(&w._server.base, &alice);
    let (desktop, desktop_cover, _stop_desktop) = covered(&w._server.base, &alice);
    for _ in 0..4 {
        turn(&laptop, &laptop_cover).await;
        turn(&desktop, &desktop_cover).await;
    }
    let id: SenderId = laptop.devices.load().await.unwrap().sds.me();
    assert!(desktop.devices.forget(&id).await.unwrap());
    turn(&desktop, &desktop_cover).await;
    // A new session over the laptop's store.
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = MailboxClient::new(transport, w._server.base.clone(), NO_PACE).with_cover(laptop_cover.clone());
    let devices = ProfileSync::new(laptop.store.clone(), client, Zeroizing::new(PROFILE_SEED), CONFIG, true);
    let real = laptop_cover.counts().real_reads;
    let mut rounds = laptop_cover.rounds();
    rounds.borrow_and_update();
    rounds.changed().await.unwrap();
    let (heard, _) = tokio::join!(devices.settle_at_unlock(Duration::from_secs(60)), devices.round());
    assert!(heard);
    assert_eq!(laptop_cover.counts().real_reads, real, "none at a moment of the cover traffic");
}

/// Restored with the 24 words, an installation starts from what the server still has: the mail sent before the restore
/// that the channel still remembers does not come back to «Enviados», and one sent after does.
#[tokio::test]
async fn a_restored_installation_gets_no_mail_sent_before_its_restore_from_the_channel() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    talk(&w).await;
    laptop.send(&w.book, BOB, "antes").await;
    laptop.devices.round().await;
    desktop.store.mark_restored(local_now() + 120).unwrap();
    desktop.devices.round().await;
    assert!(desktop.sent_subjects().is_empty(), "sent before the restore");
    desktop.store.mark_restored(local_now() - 120).unwrap();
    laptop.send(&w.book, BOB, "después").await;
    laptop.devices.round().await;
    desktop.devices.round().await;
    assert_eq!(desktop.sent_subjects(), vec!["después".to_string()]);
}

/// Signed out in a session that ended before the profile was removed: the next opening knows it before anything.
#[tokio::test]
async fn a_sign_out_heard_once_is_known_again_at_the_next_opening() {
    let w = world(true).await;
    assert!(!w.laptop.devices.heard_signed_out().await);
    w.laptop.store.set_meta(SIGNED_OUT, b"1").unwrap();
    assert!(!w.laptop.devices.signed_out());
    assert!(w.laptop.devices.heard_signed_out().await);
    assert!(w.laptop.devices.signed_out());
    assert_eq!(w.laptop.devices.round().await, Round::default(), "nothing more from it");
}

/// «Cerrar las demás sesiones»: every other one is signed out, and this one never signs itself out.
#[tokio::test]
async fn signing_out_the_others_signs_out_every_other_and_never_this_one() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    talk(&w).await;
    let me = laptop.devices.load().await.unwrap().sds.me();
    assert!(!laptop.devices.forget(&me).await.unwrap(), "not itself");
    assert_eq!(laptop.devices.forget_others().await.unwrap(), 1);
    assert_eq!(laptop.devices.forget_others().await.unwrap(), 0, "nobody left");
    laptop.devices.round().await;
    desktop.devices.round().await;
    assert!(desktop.devices.signed_out());
    laptop.devices.round().await;
    assert!(!laptop.devices.signed_out(), "its own message does not sign it out");
    assert!(laptop.devices.peers().await.unwrap().1.is_empty());
}

/// A sign out that names this installation but was written by itself (or names another): nothing happens here.
#[tokio::test]
async fn a_sign_out_written_by_itself_or_for_another_does_nothing() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    talk(&w).await;
    let me = laptop.devices.load().await.unwrap().sds.me();
    let event = DeviceEvent::Forgotten { id: me }.encode().unwrap();
    laptop.store.queue_device_events(&[event]).unwrap();
    let other = DeviceEvent::Forgotten { id: [9; 16] }.encode().unwrap();
    desktop.store.queue_device_events(&[other]).unwrap();
    talk(&w).await;
    talk(&w).await;
    assert!(!laptop.devices.signed_out() && !desktop.devices.signed_out());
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

/// One gone silent (and not signed out) may come back, so this one is not the only one.
#[tokio::test]
async fn one_gone_silent_still_counts_as_another_installation() {
    let w = world(true).await;
    talk(&w).await;
    w.laptop.devices.skew(46 * DAY);
    w.laptop.devices.round().await;
    let seen = w.laptop.store.device_overview().unwrap();
    assert_eq!((seen.peers.len(), seen.ghosts), (0, 1));
    assert_eq!(w.laptop.devices.alone().await, Some(false), "one gone silent may come back");
    w.laptop.devices.forget_others().await.unwrap();
    w.laptop.devices.round().await;
    assert_eq!(w.laptop.devices.alone().await, Some(true));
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
        after_close: (Duration::from_millis(50), Duration::from_millis(150)),
        late_file: (Duration::from_millis(100), Duration::from_millis(150)),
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

    // The laptop tells of a conversation: the desktop downloads the group that box is in, and names no box.
    // (The laptop looked by id for where to write: `Devices::publish`.)
    laptop.store.conversation_open(&me, &peer, 1).unwrap();
    assert_eq!(turn(&laptop, &laptop_cover).await.written, 1);
    w.boxes.asked.lock().unwrap().clear();
    w.boxes.groups_asked.lock().unwrap().clear();
    let round = turn(&desktop, &desktop_cover).await;
    assert_eq!((round.read, known(&desktop)), (1, 1));
    assert_eq!(w.boxes.asked.lock().unwrap().len(), 0);
    assert_eq!(w.boxes.groups_asked.lock().unwrap().len(), 1);
    for cover in [&laptop_cover, &desktop_cover] {
        assert!(cover.with_news() && cover.counts().decoy_reads == 0);
    }
}

/// The server tells an earlier time than before: the marks of the days are later than its news. No box of the channel
/// is asked for by its id then, and what the others wrote is still read.
#[tokio::test]
async fn a_server_whose_clock_is_set_back_gets_no_box_of_the_channel_asked_for_by_its_id() {
    let w = world(true).await;
    w.boxes.news.store(true, Ordering::SeqCst);
    let alice = TestBox::new(0xa1);
    let (laptop, laptop_cover, _stop_laptop) = covered(&w._server.base, &alice);
    let (desktop, desktop_cover, _stop_desktop) = covered(&w._server.base, &alice);
    for _ in 0..3 {
        turn(&laptop, &laptop_cover).await;
        turn(&desktop, &desktop_cover).await;
    }
    w.boxes.news_behind.store(120, Ordering::SeqCst);
    w.boxes.asked.lock().unwrap().clear();
    for _ in 0..2 {
        assert_eq!(turn(&desktop, &desktop_cover).await.read, 0);
    }
    assert_eq!(w.boxes.asked.lock().unwrap().len(), 0, "no box is asked for by its id");

    laptop.store.conversation_open(&laptop.me.addr_key, &w.bob.me.addr_key, 1).unwrap();
    assert_eq!(turn(&laptop, &laptop_cover).await.written, 1);
    w.boxes.news_behind.store(240, Ordering::SeqCst);
    w.boxes.asked.lock().unwrap().clear();
    assert_eq!(turn(&desktop, &desktop_cover).await.read, 1);
    assert_eq!(w.boxes.asked.lock().unwrap().len(), 0);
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

/// Nothing an installation signed out writes is taken, a sign out of another one least of all.
#[tokio::test]
async fn nothing_one_signed_out_writes_is_taken_not_even_a_sign_out() {
    let w = world(true).await;
    let World { laptop, desktop, bob, book, .. } = &w;
    talk(&w).await;
    bob.send(book, ALICE, "uno").await;
    assert_eq!((laptop.fetch(book).await, desktop.fetch(book).await), (1, 1));
    let (stolen, mine) = (laptop.devices.load().await.unwrap().sds.me(), desktop.devices.load().await.unwrap().sds.me());
    assert!(desktop.devices.forget(&stolen).await.unwrap());
    // The sign out never reaches the stolen one (as an app changed not to obey it).
    let before = w.boxes.written();
    desktop.devices.round().await;
    w.boxes.written().difference(&before).for_each(|id| w.boxes.lose(id));
    // It signs the desktop out, deletes the mail and says it sent one.
    let (addr_key, server_id) = laptop.store.message_keys(&laptop.message_ids()).unwrap().remove(0);
    let events = [DeviceEvent::Forgotten { id: mine }, DeviceEvent::Deleted { addr_key, server_id }];
    laptop.store.queue_device_events(&events.iter().filter_map(DeviceEvent::encode).collect::<Vec<_>>()).unwrap();
    assert!(laptop.devices.round().await.written > 0);
    let round = desktop.devices.round().await;
    assert!(round.read > 0 && round.applied == 0, "{round:?}");
    assert!(!desktop.devices.signed_out(), "the desktop keeps its profile");
    assert_eq!(desktop.store.list_messages(&MessageFilter::default()).unwrap().len(), 1, "and its mail");
    // Nor is it listed again once the old term is over.
    laptop.devices.skew(70 * DAY);
    desktop.devices.skew(70 * DAY);
    w.boxes.written().iter().for_each(|id| w.boxes.lose(id));
    assert!(laptop.devices.round().await.written > 0, "its `Hello`");
    desktop.devices.round().await;
    assert!(desktop.devices.peers().await.unwrap().1.is_empty(), "not back on the list");
    assert!(desktop.devices.load().await.unwrap().signed_off.contains_key(&stolen), "signed out for good");
}

/// What is in the channel under another installation's name, not signed by its key, is not a message.
#[tokio::test]
async fn a_message_in_the_name_of_another_installation_is_not_taken() {
    let w = world(true).await;
    let (laptop, desktop) = (&w.laptop, &w.desktop);
    talk(&w).await;
    let mine = desktop.devices.load().await.unwrap().sds.me();
    // Whoever holds the 24 words writes in the channel, with a key of their own, as if the laptop signed the desktop out.
    let mut thief = sds::State::new([0x66; 32]);
    let mut forged = thief.create(&DeviceEvent::Forgotten { id: mine }.encode().unwrap(), local_now(), &SdsConfig::default());
    forged.sender = laptop.devices.load().await.unwrap().sds.me();
    let mut kept = desktop.devices.load().await.unwrap();
    let bytes = forged.encode();
    assert_eq!(sds::Message::decode(&bytes).unwrap().sender, thief.me(), "its sender is its key's, whatever it says");
    let mut changed = bytes.to_vec();
    changed[20] ^= 1;
    for bytes in [&changed[..], &bytes[..bytes.len() - 1]] {
        assert!(!desktop.devices.steps_now(&kept, bytes, Hint::default()), "not signed: not a message");
        assert!(kept.sds.receive(bytes, None, local_now(), &SdsConfig::default()).is_err());
    }
    assert!(!desktop.devices.signed_out());
}

/// A device's name is shown without what would turn it around or hide part of it.
#[test]
fn a_devices_name_is_shown_without_hidden_characters() {
    assert_eq!(shown_name("Port\u{202e}átil\u{200b}\u{feff}\u{2066}\n\u{ad}\u{e0041}"), "Portátil");
    assert_eq!(shown_name("👨\u{200d}💻 سلام"), "👨\u{200d}💻 سلام", "joiners and other scripts stay");
}

/// Asks are answered only so many times a day.
#[tokio::test]
async fn only_so_many_asks_are_answered_in_a_day() {
    let w = world(true).await;
    let old = &w.laptop.devices;
    let now = local_now();
    // Spread over the day, each from another device: never too many at once.
    let earlier = (0..ASKS_PER_DAY).map(|n| ([n as u8; 16], now - 2 * pairing::LIFE - n as i64 * 60));
    lock(&old.answered_asks).extend(earlier);
    assert!(old.ask_refused([0xee; 16], now), "the day's asks are spent");
    assert!(!old.ask_refused([0xee; 16], now + DAY), "answered again the day after");
}

/// With the devices' screen open, the channel is followed by the news of the boxes, not by asking for its
/// next box round after round; and a pairing's ask is still heard at the very next round.
#[tokio::test]
async fn looking_at_the_devices_follows_the_news_and_asks_for_a_box_only_once_it_is_listed() {
    let w = world(true).await;
    w.boxes.news.store(true, Ordering::SeqCst);
    w.boxes.held.store(true, Ordering::SeqCst);
    let alice = TestBox::new(0xa1);
    let (laptop, laptop_cover, _stop_laptop) = covered(&w._server.base, &alice);
    let (desktop, desktop_cover, _stop_desktop) = covered(&w._server.base, &alice);
    let (old, new) = (&laptop.devices, &desktop.devices);
    for _ in 0..3 {
        turn(&laptop, &laptop_cover).await;
        turn(&desktop, &desktop_cover).await;
        w.boxes.round();
    }
    for _ in 0..2 {
        turn(&laptop, &laptop_cover).await;
        turn(&desktop, &desktop_cover).await;
    }
    // The user looks at their devices on the old one: rounds one after the other, and not a box asked for.
    w.boxes.asked.lock().unwrap().clear();
    assert!(old.watch());
    let from = w._server.requests().len();
    for _ in 0..4 {
        assert_eq!(old.round().await.read, 0);
    }
    assert_eq!(w.boxes.asked.lock().unwrap().len(), 0, "no box asked for while nothing is listed");
    let news = |from: usize| w._server.requests()[from..].iter().filter(|r| r.target == "/v1/boxes/news").count();
    assert!(news(from) >= 4, "each of those rounds took the list itself");

    // The list cannot be had: nothing is asked box by box instead.
    w.boxes.down.store(true, Ordering::SeqCst);
    let from = w._server.requests().len();
    old.round().await;
    assert!(w._server.requests()[from..].iter().all(|r| r.target == "/v1/boxes/news"), "only the list was asked for");
    w.boxes.down.store(false, Ordering::SeqCst);

    // The new device asks to be paired: its box can be read at once and is listed at once, so the old one's very next
    // round reads it, with no round of the server or of the cover traffic in between.
    new.pair(PairRole::New).await.unwrap();
    new.round().await;
    // Only the old one's reads count: a pairing asks by id, for yesterday's next box too just after midnight (UTC).
    w.boxes.asked.lock().unwrap().clear();
    assert!(!old.pairing_active());
    old.round().await;
    assert!(old.pairing_active(), "the ask was read while looking");
    let asked = w.boxes.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|id| w.boxes.boxes.lock().unwrap().contains_key(id)), "and only boxes that were there");
    // From here on the pairing asks for its boxes directly, as before.
    new.round().await;
    old.round().await;
    new.round().await;
    assert_eq!(old.pairing().unwrap().role, PairRole::Old);
    assert_eq!(shown_code(&laptop), shown_code(&desktop));
}
