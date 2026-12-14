use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zeroize::Zeroizing;

use super::*;
use crate::crypto::open_envelope;
use crate::mail::client::ClientConfig;
use crate::mail::directory::{DirectoryError, Recipient};
use crate::mail::e2e::{Address as Declared, SenderRecord};
use crate::mail::fake_mailbox::{FakeMailbox, TestBox};
use crate::mail::inbox::{BoxFuture, SenderAnswer};
use crate::mail::send::{Outbox, SendContext};
use crate::mail::sync::{MailSync, SyncConfig, SyncTarget};
use crate::mail::test_server::{Reply, Request, TestServer};
use crate::store::{Address, MessageFilter, SentState, SlotKind, StoreScope};
use crate::transport::{BaseUrl, Transport, TransportConfig};

const DOMAIN: &str = "nightmail.local";
const ALICE: &str = "alice@nightmail.local";
const BOB: &str = "bob@nightmail.local";

const NO_PACE: ClientConfig = ClientConfig {
    busy_retries: 0,
    busy_max_wait: Duration::ZERO,
    pace: Duration::ZERO,
    pace_jitter: Duration::ZERO,
};

/// Receipts looked at on every poll, and a mail sent to the public mailbox as soon as its box is seen uncollected.
const IMPATIENT: ChannelConfig = ChannelConfig {
    poll: (Duration::ZERO, Duration::ZERO),
    max_reads: 2 * MAX_BOXES,
    retired_keep: Duration::from_secs(7 * 24 * 3600),
    receipt_check: Duration::ZERO,
    fallback_after: Duration::ZERO,
};

/// Receipts looked at on every poll, but a box may wait two days for its reader.
const PATIENT: ChannelConfig = ChannelConfig { fallback_after: Duration::from_secs(48 * 3600), ..IMPATIENT };

// ---------- The wrapper ----------

#[test]
fn a_wrapper_carries_the_mail_untouched_and_a_note_only_its_sender_could_write() {
    let seed = [7u8; 32];
    let public = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
    let (from, to) = ([1u8; 32], [2u8; 32]);
    let offer = WriteCap::from_seed(&[9; 32]).read_cap().to_bytes();
    let ack = [5u8; 32];
    let mail = [&e2e::MAGIC[..], &[0x05], b"the signed mail"].concat();

    let wrapped = wrap(&seed, (&from, &to), Some(&offer), Some(&ack), &mail);
    assert_eq!(wrapped.len(), WRAPPER_OVERHEAD + mail.len());
    assert!(is_wrapped(&wrapped) && !is_wrapped(&mail));
    let (note, inner) = unwrap(&wrapped).unwrap();
    assert_eq!(inner, mail);
    assert_eq!(note.offer.as_ref().map(|o| o.to_vec()), Some(offer.to_vec()));
    assert_eq!(note.ack, Some(ack));
    assert!(note.verified(&public, &from, &to));
    // Not another sender's, not for another recipient, not with another key.
    assert!(!note.verified(&public, &to, &from));
    assert!(!note.verified(&public, &from, &[3; 32]));
    assert!(!note.verified(&SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes(), &from, &to));
    assert!(!note.verified(&[0; 32], &from, &to));

    // A note changed on the way no longer verifies (here: the offer swapped for another channel's).
    let mut swapped = wrapped.to_vec();
    let other = WriteCap::from_seed(&[10; 32]).read_cap().to_bytes();
    let at = e2e::MAGIC.len() + 2;
    swapped[at..at + READ_CAP_LENGTH].copy_from_slice(other.as_ref());
    assert!(!unwrap(&swapped).unwrap().0.verified(&public, &from, &to));

    // Without offer or ack the wrapper is as long, and says so.
    let bare = wrap(&seed, (&from, &to), None, None, &mail);
    assert_eq!(bare.len(), wrapped.len());
    let (note, _) = unwrap(&bare).unwrap();
    assert!(note.offer.is_none() && note.ack.is_none() && note.verified(&public, &from, &to));
}

#[test]
fn a_malformed_wrapper_is_refused() {
    let mail = [&e2e::MAGIC[..], &[0x05], b"mail"].concat();
    let wrapped = wrap(&[7; 32], (&[1; 32], &[2; 32]), None, None, &mail).to_vec();
    assert!(unwrap(&mail).is_none(), "a plain mail is not a wrapper");
    assert!(unwrap(&wrapped[..WRAPPER_OVERHEAD - 1]).is_none(), "cut short");
    let flags = e2e::MAGIC.len() + 1;
    let mut unknown = wrapped.clone();
    unknown[flags] = 0x04;
    assert!(unwrap(&unknown).is_none(), "a flag nobody knows");
    let mut stray = wrapped.clone();
    stray[flags + 1] = 1;
    assert!(unwrap(&stray).is_none(), "bytes in a field said to be absent");
}

// ---------- A mail server with private boxes ----------

/// The private boxes of the fake server: what the real one does with them (`apps/server/src/api/boxes.ts`), checked
/// here with nothing of `crate::boxes` (the id is the key the record's signature must verify against).
#[derive(Default)]
struct BoxServer {
    /// By id: the record, or `None` once collected or deleted.
    boxes: Mutex<HashMap<[u8; 32], Option<Vec<u8>>>>,
    /// A server without `NIGHTMAIL_BOXES=on`: every box route is `404`.
    off: AtomicBool,
    /// The collects are refused with `500` (a reader that cannot reach the server).
    no_collects: AtomicBool,
}

fn signed_by(id: &[u8; 32], message: &[u8], signature: &[u8]) -> bool {
    let (Ok(key), Ok(signature)) = (VerifyingKey::from_bytes(id), Signature::from_slice(signature)) else {
        return false;
    };
    key.verify_strict(message, &signature).is_ok()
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
        if self.off.load(Ordering::SeqCst) {
            return Some(Reply::new(404));
        }
        let (id_hex, what) = rest.split_at_checked(64)?;
        let id: [u8; 32] = hex::decode(id_hex).ok()?.try_into().ok()?;
        let mut boxes = self.boxes.lock().unwrap();
        let body = &request.body;
        let status = match (request.method.as_str(), what) {
            ("GET", "") => match boxes.get(&id) {
                Some(Some(record)) => return Some(Reply::new(200).body(record.clone())),
                Some(None) => 410,
                None => 404,
            },
            ("POST", "") if boxes.contains_key(&id) => return Some(Reply::new(409).body(r#"{"error":"box_exists"}"#)),
            ("POST", "") => {
                let signed = body.len() == boxes::RECORD_LENGTH
                    && signed_by(&id, &[b"nightmail/box/v1", &id[..], &body[..64], &body[128..]].concat(), &body[64..128]);
                if signed {
                    boxes.insert(id, Some(body.clone()));
                }
                if signed { 200 } else { 403 }
            }
            ("POST", "/collect") if self.no_collects.load(Ordering::SeqCst) => 500,
            ("POST", "/collect") => match boxes.get(&id) {
                Some(Some(record)) => {
                    let tag = Sha256::new().chain_update(b"nightmail/box-collect/v1").chain_update(id).chain_update(body);
                    let ours = tag.finalize()[..] == record[32..64];
                    if ours {
                        boxes.insert(id, None);
                    }
                    if ours { 200 } else { 403 }
                }
                Some(None) => 410,
                None => 404,
            },
            ("POST", "/tombstone") if signed_by(&id, &[b"nightmail/box-tombstone/v1", &id[..]].concat(), body) => {
                boxes.insert(id, None);
                200
            }
            ("POST", "/tombstone") => 403,
            _ => 405,
        };
        Some(Reply::new(status))
    }

    /// Boxes ever written, and those still held.
    fn counts(&self) -> (usize, usize) {
        let boxes = self.boxes.lock().unwrap();
        (boxes.len(), boxes.values().filter(|record| record.is_some()).count())
    }

    fn records(&self) -> Vec<Vec<u8>> {
        self.boxes.lock().unwrap().values().flatten().cloned().collect()
    }
}

// ---------- Two profiles that write to each other ----------

/// The registry both profiles read: every address with its keys.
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

/// One profile: its address, its store and what the app runs over it.
struct Peer {
    _dir: TempDir,
    me: TestBox,
    address: &'static str,
    store: Arc<LocalStore>,
    outbox: Outbox,
    sync: MailSync,
    channels: Arc<Channels>,
}

struct World {
    fake: Arc<FakeMailbox>,
    server: TestServer,
    boxes: Arc<BoxServer>,
    book: Book,
    alice: Peer,
    bob: Peer,
}

fn peer(base: &BaseUrl, me: TestBox, address: &'static str, config: ChannelConfig, on: bool) -> Peer {
    peer_with(base, me, address, config, on, None)
}

/// [`peer`], with its box requests through `cover` if given.
fn peer_with(
    base: &BaseUrl,
    me: TestBox,
    address: &'static str,
    config: ChannelConfig,
    on: bool,
    cover: Option<Arc<crate::mail::cover::Cover>>,
) -> Peer {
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
    store.set_boxes_enabled(on).unwrap();
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = || {
        let client = MailboxClient::new(transport.clone(), base.clone(), NO_PACE);
        match &cover {
            Some(cover) => client.with_cover(cover.clone()),
            None => client,
        }
    };
    let channels = Arc::new(Channels::new(store.clone(), client(), config, store.boxes_enabled().unwrap()));
    let outbox = Outbox::new(client(), store.clone()).with_channels(channels.clone());
    let sync = MailSync::new(client(), store.clone(), SyncConfig::default(), DOMAIN).with_channels(channels.clone());
    Peer { _dir: dir, me, address, store, outbox, sync, channels }
}

fn entry(tb: &TestBox, address: &str) -> (Recipient, [u8; 32]) {
    let recipient =
        Recipient { address: address.into(), addr_key: tb.addr_key, enc_pk: tb.enc_public(), auth_pk: tb.auth_public() };
    (recipient, tb.auth_seed)
}

/// Alice and Bob on one server with private boxes; `on`: whether each has the experimental setting on.
async fn world(config: ChannelConfig, on: (bool, bool)) -> World {
    let boxes = Arc::new(BoxServer::default());
    let front = boxes.clone();
    let (fake, server) = FakeMailbox::serve_behind(0, move |fake, request| front.answer(fake, request)).await;
    let (alice, bob) = (TestBox::new(0xa1), TestBox::new(0xb0));
    fake.add_box(&alice);
    fake.add_box(&bob);
    let book = Book(vec![entry(&alice, ALICE), entry(&bob, BOB)]);
    let alice = peer(&server.base, alice, ALICE, config, on.0);
    let bob = peer(&server.base, bob, BOB, config, on.1);
    World { fake, server, boxes, book, alice, bob }
}

impl Peer {
    /// Sends a mail to `to`; it must end `sent`.
    async fn send(&self, book: &Book, to: &Peer, subject: &str, body: &str) -> i64 {
        let body = Zeroizing::new(body.to_owned());
        let id = self.outbox.send(book, &self.me.addr_key, &[to.address.into()], subject, body, None).await.unwrap();
        assert_eq!(self.store.get_sent(id).unwrap().unwrap().summary.state, SentState::Sent);
        id
    }

    /// One round of the public mailbox; how many mails it stored.
    async fn fetch(&self, book: &Book) -> usize {
        let target = SyncTarget { addr_key: self.me.addr_key, address: self.address.into(), keys: self.me.keys() };
        self.sync.sync_one(&target, book).await.unwrap().report.stored
    }

    /// The subjects of the mail received, oldest first, all from a verified sender.
    fn subjects(&self) -> Vec<String> {
        let mut list = self.store.list_messages(&MessageFilter::default()).unwrap();
        list.sort_by_key(|m| m.id);
        assert!(list.iter().all(|m| m.e2e && m.sender_verified));
        list.into_iter().map(|m| m.parsed.subject.unwrap_or_default()).collect()
    }

    fn out_to(&self, peer: &Peer) -> Option<OutChannel> {
        self.store.channel_out(&self.me.addr_key, &peer.me.addr_key).unwrap()
    }
}

impl World {
    /// The first mails each way, through the public mailboxes: after them both channels are open, and Alice's is
    /// acked (Bob's is once Alice writes again).
    async fn introduce(&self) {
        let World { book, alice, bob, .. } = self;
        alice.send(book, bob, "hola", "primera").await;
        assert_eq!(bob.fetch(book).await, 1);
        bob.send(book, alice, "re: hola", "respuesta").await;
        assert_eq!(alice.fetch(book).await, 1);
    }

    /// What the last envelope delivered to `to`'s public mailbox holds.
    async fn last_envelope(&self, to: &Peer) -> Zeroizing<Vec<u8>> {
        let client = MailboxClient::new(
            Arc::new(Transport::direct(&TransportConfig::default()).unwrap()),
            self.server.base.clone(),
            NO_PACE,
        );
        let mut session = client.open_session(&to.me.addr_key, &to.me.auth_seed).await.unwrap();
        let page = client.list(&mut session, 0).await.unwrap();
        let envelope = client.download(&mut session, page.messages.last().unwrap()).await.unwrap();
        open_envelope(&to.me.enc_secret, &envelope).unwrap()
    }
}

// ---------- The conversation ----------

#[tokio::test]
async fn a_conversation_moves_to_private_boxes_after_the_first_mail_each_way() {
    let w = world(PATIENT, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;

    // First contact: the public mailbox, as always, with the offer inside the sealed envelope.
    alice.send(book, bob, "hola", "primera").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts()), (1, (0, 0)));
    assert!(is_wrapped(&w.last_envelope(bob).await));
    assert!(!alice.out_to(bob).unwrap().acked);
    assert_eq!(bob.fetch(book).await, 1);
    assert!(bob.store.channel_in_cap_id(&bob.me.addr_key, &alice.me.addr_key).unwrap().is_some());

    // The answer cannot go by a channel yet (Alice does not know Bob's): public too, with offer and ack.
    bob.send(book, alice, "re: hola", "respuesta").await;
    assert_eq!((fake.delivered_to(&alice.me), boxes.counts()), (1, (0, 0)));
    assert_eq!(alice.fetch(book).await, 1);
    assert!(alice.out_to(bob).unwrap().acked);

    // From here on the server sees no more deliveries to either mailbox: only boxes.
    alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts()), (1, (1, 1)));
    let polled = bob.channels.poll(book).await;
    assert_eq!((polled.stored, polled.fallbacks.len()), (1, 0));
    assert_eq!(bob.subjects(), ["hola", "sigue"]);
    // Bob told the server he has it, and the server deleted it; Alice sees her mail collected.
    assert_eq!(boxes.counts(), (1, 0));
    assert_eq!(alice.store.box_receipts().unwrap().len(), 1);
    assert_eq!(alice.channels.poll(book).await, Polled::default());
    assert!(alice.store.box_receipts().unwrap().is_empty());

    // That mail carried Alice's ack: Bob's answers go by his channel.
    assert!(bob.out_to(alice).unwrap().acked);
    bob.send(book, alice, "re: sigue", "también por el canal").await;
    assert_eq!((fake.delivered_to(&alice.me), boxes.counts()), (1, (2, 1)));
    assert_eq!(alice.channels.poll(book).await.stored, 1);
    assert_eq!(alice.subjects(), ["re: hola", "re: sigue"]);

    // A mail of several boxes, and then another: the channel goes on where it was.
    let long = "párrafo largo. ".repeat(600);
    alice.send(book, bob, "largo", &long).await;
    alice.send(book, bob, "corto", "y otro").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (1, 2 + 3 + 1));
    assert_eq!(bob.channels.poll(book).await.stored, 2);
    assert_eq!(bob.subjects(), ["hola", "sigue", "largo", "corto"]);
    assert_eq!(boxes.counts().1, 0, "every box read was collected");

    // Polling again stores nothing twice.
    assert_eq!(bob.channels.poll(book).await.stored, 0);
    assert_eq!(bob.fetch(book).await, 0);
    assert_eq!(bob.subjects().len(), 4);
}

#[tokio::test]
async fn with_the_cover_traffic_the_conversation_goes_on_its_writes_paced_and_its_reads_in_rounds() {
    use crate::mail::cover::{Cover, CoverConfig};
    let quick = CoverConfig {
        round: Duration::from_millis(500),
        reads_per_round: 6,
        write_mean: Duration::from_millis(40),
        decoy_life: 1000,
    };
    let boxes = Arc::new(BoxServer::default());
    let front = boxes.clone();
    let (fake, server) = FakeMailbox::serve_behind(0, move |fake, request| front.answer(fake, request)).await;
    let (a, b) = (TestBox::new(0xa1), TestBox::new(0xb0));
    fake.add_box(&a);
    fake.add_box(&b);
    let book = Book(vec![entry(&a, ALICE), entry(&b, BOB)]);
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let cover = || Arc::new(Cover::new(MailboxClient::new(transport.clone(), server.base.clone(), NO_PACE), quick, true));
    let (alice_cover, bob_cover) = (cover(), cover());
    let (stop, stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(alice_cover.clone().run(stopped.clone()));
    tokio::spawn(bob_cover.clone().run(stopped));
    let alice = peer_with(&server.base, a, ALICE, PATIENT, true, Some(alice_cover.clone()));
    let bob = peer_with(&server.base, b, BOB, PATIENT, true, Some(bob_cover.clone()));
    let w = World { fake, server, boxes, book, alice, bob };
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;

    // By the channel: Alice's box waits for a moment of her pace.
    alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts()), (1, (1, 1)));
    assert_eq!(alice_cover.counts().real_writes, 1);
    // Bob asks at the start of a round, as his loop does: the read and the collect take moments of rounds.
    let mut rounds = bob_cover.rounds();
    rounds.borrow_and_update();
    rounds.changed().await.unwrap();
    assert_eq!(bob.channels.poll(book).await.stored, 1);
    assert_eq!(bob.subjects(), ["hola", "sigue"]);
    assert_eq!(boxes.counts(), (1, 0), "collected");
    let counts = bob_cover.counts();
    assert!(counts.real_reads >= 3, "the box, the next one and the collect: {counts:?}");
    assert!(counts.decoy_reads > 0, "among decoys");
    // The fake writes found no sink on this server (the boxes counted only the real one) and stopped.
    assert!(alice_cover.sink_missing());
    stop.send(true).unwrap();
}

#[tokio::test]
async fn a_mail_too_long_for_its_boxes_goes_to_the_public_mailbox() {
    let w = world(PATIENT, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    let long = "x".repeat(boxes::room_in(MAX_BOXES));
    alice.send(book, bob, "muy largo", &long).await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (2, 0));
    assert_eq!(bob.fetch(book).await, 1);
    // The channel is still good for what fits.
    alice.send(book, bob, "corto", "cabe").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (2, 1));
    assert_eq!(bob.channels.poll(book).await.stored, 1);
    assert_eq!(bob.subjects(), ["hola", "muy largo", "corto"]);
}

#[tokio::test]
async fn the_server_cannot_tell_whose_boxes_they_are_nor_relate_them() {
    let w = world(PATIENT, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    w.boxes.no_collects.store(true, Ordering::SeqCst);
    for i in 0..4 {
        alice.send(book, bob, &format!("n{i}"), "mismo texto").await;
    }
    let records = boxes.records();
    assert_eq!(records.len(), 4);
    let ids: Vec<[u8; 32]> = boxes.boxes.lock().unwrap().keys().copied().collect();
    // All the same size, and nothing either address is known by is in what the server holds.
    let known: Vec<[u8; 32]> = [&alice.me, &bob.me]
        .iter()
        .flat_map(|tb| [tb.addr_key, tb.enc_public(), tb.auth_public()])
        .collect();
    for record in &records {
        assert_eq!(record.len(), boxes::RECORD_LENGTH);
        for secret in &known {
            assert!(!record.windows(32).any(|window| window == secret));
        }
    }
    // No two boxes share an id, a signature, a nonce or a stretch of ciphertext.
    for (i, a) in records.iter().enumerate() {
        for b in &records[i + 1..] {
            for at in (0..boxes::RECORD_LENGTH - 16).step_by(16) {
                assert_ne!(a[at..at + 16], b[at..at + 16], "bytes {at}.. repeat between two boxes");
            }
        }
    }
    assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 4);
}

#[tokio::test]
async fn a_mail_nobody_collects_goes_to_the_public_mailbox_and_the_channel_is_replaced() {
    let w = world(IMPATIENT, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    let first_offer = alice.out_to(bob).unwrap().offer;
    alice.send(book, bob, "perdido", "¿llega?").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts()), (1, (1, 1)));

    // Bob never reads the channel (he lost it: a restore). Alice sees the box still there.
    let polled = alice.channels.poll(book).await;
    assert_eq!(polled.fallbacks.len(), 1);
    for receipt in polled.fallbacks {
        assert!(alice.outbox.deliver_publicly(book, receipt).await.unwrap());
    }
    // The same mail is in Bob's public mailbox, the box is gone, and Alice offers a new channel.
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts()), (2, (1, 0)));
    assert!(alice.store.box_receipts().unwrap().is_empty());
    let replaced = alice.out_to(bob).unwrap();
    assert!(!replaced.acked && replaced.offer != first_offer);
    assert_eq!(alice.channels.poll(book).await, Polled::default());

    // A Bob who did read the box before shows the mail once; this one had not, and gets it from the mailbox.
    assert_eq!(bob.fetch(book).await, 1);
    assert_eq!(bob.subjects(), ["hola", "perdido"]);
    // Until Bob acks the new channel, Alice's mail goes to the mailbox.
    alice.send(book, bob, "otra", "pública").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (3, 1));
}

#[tokio::test]
async fn a_mail_that_arrives_both_ways_shows_once() {
    let w = world(IMPATIENT, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "dos caminos", "una vez").await;
    // Bob reads the box but cannot tell the server; Alice, impatient, sends it publicly too.
    boxes.no_collects.store(true, Ordering::SeqCst);
    assert_eq!(bob.channels.poll(book).await.stored, 1);
    let polled = alice.channels.poll(book).await;
    assert_eq!(polled.fallbacks.len(), 1);
    for receipt in polled.fallbacks {
        assert!(alice.outbox.deliver_publicly(book, receipt).await.unwrap());
    }
    bob.fetch(book).await;
    assert_eq!(bob.subjects(), ["hola", "dos caminos"]);
}

#[tokio::test]
async fn a_correspondent_who_lost_the_channel_gets_a_new_one() {
    let w = world(PATIENT, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "uno", "por el canal").await;
    assert_eq!(bob.channels.poll(book).await.stored, 1);
    let written = alice.out_to(bob).unwrap();
    assert!(written.acked && written.written());

    // Bob restores his profile on a new device: nothing of the channels is there.
    let restored = peer(&w.server.base, clone_box(&bob.me), BOB, PATIENT, true);
    restored.send(book, alice, "he vuelto", "sin canales").await;
    assert_eq!(fake.delivered_to(&alice.me), 2, "it went to the public mailbox");
    assert_eq!(alice.fetch(book).await, 1);
    // His mail acks nothing: Alice forgets the channel she was writing and offers another.
    assert!(alice.out_to(bob).is_none());
    let before = (fake.delivered_to(&bob.me), boxes.counts().0);
    alice.send(book, bob, "dos", "al buzón").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (before.0 + 1, before.1));
    let fresh = alice.out_to(bob).unwrap();
    assert!(!fresh.acked && !fresh.written() && fresh.offer != written.offer);
    // The restored Bob takes it (and the old mail still on the server), acks, and the conversation is private again.
    assert!(restored.fetch(book).await >= 1);
    // Alice's mail acked his new channel, so his answer already goes by it, and acks hers.
    restored.send(book, alice, "re: dos", "ack").await;
    assert_eq!(fake.delivered_to(&alice.me), 2);
    assert_eq!(alice.channels.poll(book).await.stored, 1);
    alice.send(book, bob, "tres", "por el canal nuevo").await;
    assert_eq!(boxes.counts().0, before.1 + 2);
    assert_eq!(restored.channels.poll(book).await.stored, 1);
    assert_eq!(restored.subjects().last().map(String::as_str), Some("tres"));
}

fn clone_box(tb: &TestBox) -> TestBox {
    TestBox { addr_key: tb.addr_key, enc_secret: tb.enc_secret, auth_seed: tb.auth_seed }
}

#[tokio::test]
async fn a_server_without_boxes_gets_everything_in_the_public_mailbox() {
    let w = world(PATIENT, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    boxes.off.store(true, Ordering::SeqCst);
    w.introduce().await;
    alice.send(book, bob, "sin casilleros", "al buzón").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (2, 0));
    assert_eq!(bob.fetch(book).await, 1);
    assert_eq!(bob.channels.poll(book).await, Polled::default());
    assert_eq!(bob.subjects(), ["hola", "sin casilleros"]);
}

// ---------- The setting off ----------

#[tokio::test]
async fn with_the_setting_off_mail_goes_exactly_as_before_and_nothing_is_asked_about_boxes() {
    let w = world(PATIENT, (false, false)).await;
    let World { fake, server, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "otra", "más").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (2, 0));
    // The envelope holds the signed mail and nothing else: no wrapper, no note.
    let plaintext = w.last_envelope(bob).await;
    assert!(!is_wrapped(&plaintext));
    assert!(inbox::declared_sender(&plaintext).is_some_and(|d: Declared| d.addr_key == alice.me.addr_key));
    assert_eq!(bob.fetch(book).await, 1);
    assert_eq!(alice.channels.poll(book).await, Polled::default());
    assert_eq!(bob.channels.poll(book).await, Polled::default());
    // Nothing was kept about channels, and no request named a box.
    assert!(alice.out_to(bob).is_none() && bob.out_to(alice).is_none());
    assert!(alice.store.channels_in(0).unwrap().is_empty() && bob.store.channels_in(0).unwrap().is_empty());
    assert!(!server.requests().iter().any(|r| r.target.starts_with("/v1/boxes")));
}

#[tokio::test]
async fn one_side_with_the_setting_off_still_reads_the_other_and_no_channel_is_used() {
    let w = world(PATIENT, (true, false)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    // Bob (off) read Alice's wrapped mail, kept nothing of her offer and sent no note: Alice's channel is never
    // acked, and her mail keeps going to his mailbox.
    assert_eq!(bob.subjects(), ["hola"]);
    assert!(bob.store.channels_in(0).unwrap().is_empty());
    assert!(!alice.out_to(bob).unwrap().acked);
    alice.send(book, bob, "sigue", "al buzón").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (2, 0));
    assert_eq!(bob.fetch(book).await, 1);
    assert_eq!(bob.subjects(), ["hola", "sigue"]);

    // Turned off in the middle of a conversation, the next mail goes to the mailbox, unwrapped.
    let w = world(PATIENT, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.channels.set_enabled(false);
    alice.send(book, bob, "apagado", "al buzón").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (2, 0));
    assert!(!is_wrapped(&w.last_envelope(bob).await));
}

// ---------- The real server ----------

/// Kills the server when the test ends, however it ends.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The same conversation against the real Mailbox API with `NIGHTMAIL_BOXES=on`
/// (`apps/server/test/serve-mailbox-api.ts`: the real routes, store and checks of the private boxes): first mails by
/// the public mailboxes, then boxes the server takes, serves, and deletes once collected or tombstoned. Needs `node`
/// 24 on the PATH (nvm) and the repo's `node_modules`. Run: `cargo test mail::channels -- --ignored`.
#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn a_conversation_goes_through_the_real_server_boxes() {
    use std::io::BufRead;

    let (alice, bob) = (TestBox::new(0xa1), TestBox::new(0xb0));
    let listed = |tb: &TestBox| {
        serde_json::json!({
            "addrKey": hex::encode(tb.addr_key),
            "encPk": hex::encode(tb.enc_public()),
            "authPk": hex::encode(tb.auth_public()),
        })
    };
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/test/serve-mailbox-api.ts");
    let mut child = std::process::Command::new("node")
        .arg(script)
        .arg(serde_json::json!([listed(&alice), listed(&bob)]).to_string())
        .env("NIGHTMAIL_BOXES", "on")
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
    let base = BaseUrl::parse(line.trim()).expect("the server's base URL");

    let book = Book(vec![entry(&alice, ALICE), entry(&bob, BOB)]);
    let alice = peer(&base, alice, ALICE, IMPATIENT, true);
    let bob = peer(&base, bob, BOB, IMPATIENT, true);
    let raw = MailboxClient::new(Arc::new(Transport::direct(&TransportConfig::default()).unwrap()), base, NO_PACE);

    alice.send(&book, &bob, "hola", "primera").await;
    assert_eq!(bob.fetch(&book).await, 1);
    bob.send(&book, &alice, "re: hola", "respuesta").await;
    assert_eq!(alice.fetch(&book).await, 1);

    // Two mails by the channel, one of several boxes: nothing new in Bob's public mailbox.
    alice.send(&book, &bob, "sigue", "por el canal").await;
    alice.send(&book, &bob, "largo", &"párrafo largo. ".repeat(600)).await;
    assert_eq!(bob.fetch(&book).await, 0);
    let receipts = alice.store.box_receipts().unwrap();
    assert_eq!(receipts.len(), 2);
    assert!(matches!(raw.box_read(&receipts[0].box_id).await.unwrap(), BoxAnswer::Record(_)));
    assert_eq!(bob.channels.poll(&book).await.stored, 2);
    assert_eq!(bob.subjects(), ["hola", "sigue", "largo"]);
    // Collected: the server deleted them, and says so to whoever knows their ids.
    for receipt in &receipts {
        assert_eq!(raw.box_read(&receipt.box_id).await.unwrap(), BoxAnswer::Gone);
    }
    assert_eq!(alice.channels.poll(&book).await, Polled::default());
    assert!(alice.store.box_receipts().unwrap().is_empty());
    assert_eq!(raw.box_read(&[0x42; 32]).await.unwrap(), BoxAnswer::Absent);

    // Bob answers by his channel; then a mail of his that Alice never collects goes to her mailbox instead, and the
    // server takes the tombstone of its box.
    bob.send(&book, &alice, "re: sigue", "por el canal").await;
    assert_eq!(alice.channels.poll(&book).await.stored, 1);
    bob.send(&book, &alice, "sin recoger", "¿llega?").await;
    let polled = bob.channels.poll(&book).await;
    assert_eq!(polled.fallbacks.len(), 1);
    let lost = polled.fallbacks[0].box_id;
    for receipt in polled.fallbacks {
        assert!(bob.outbox.deliver_publicly(&book, receipt).await.unwrap());
    }
    assert_eq!(raw.box_read(&lost).await.unwrap(), BoxAnswer::Gone);
    assert_eq!(alice.fetch(&book).await, 1);
    assert_eq!(alice.subjects(), ["re: hola", "re: sigue", "sin recoger"]);
    drop(child);
}
