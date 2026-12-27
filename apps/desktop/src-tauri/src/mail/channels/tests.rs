use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zeroize::Zeroizing;

use super::*;
use crate::envelope::open_envelope;
use crate::mail::client::ClientConfig;
use crate::mail::conversations::{ConversationList, ListConfig};
use crate::mail::directory::{DirectoryError, Recipient};
use crate::mail::e2e::{Address as Declared, SenderRecord};
use crate::mail::fake_mailbox::{FakeMailbox, TestBox};
use crate::mail::inbox::{BoxFuture, SenderAnswer};
use crate::mail::send::paced::Waiting;
use crate::mail::send::{Outbox, SendContext};
use crate::mail::sync::{MailSync, SyncConfig, SyncTarget};
use crate::mail::test_server::{Reply, Request, TestServer};
use crate::store::{Address, LearnedFrom, MessageFilter, SentState, SlotKind, StoreScope};
use crate::transport::{BaseUrl, Transport, TransportConfig};

const DOMAIN: &str = "nightmail.local";
const DAY: i64 = 24 * 3600;
const ALICE: &str = "alice@nightmail.local";
const BOB: &str = "bob@nightmail.local";

const NO_PACE: ClientConfig = ClientConfig {
    busy_retries: 0,
    busy_max_wait: Duration::ZERO,
    pace: Duration::ZERO,
    pace_jitter: Duration::ZERO,
};

const CONFIG: ChannelConfig = ChannelConfig {
    poll: (Duration::ZERO, Duration::ZERO),
    max_reads: 2 * MAX_BOXES,
    look_back: Duration::from_secs(67 * 24 * 3600),
    max_conflicts: 16,
    receipt_alone: (Duration::from_secs(2 * DAY as u64), Duration::from_secs(5 * DAY as u64)),
    receipt_late: (Duration::ZERO, Duration::ZERO),
    receipt_margin: Duration::from_secs(7 * DAY as u64),
    parcel_gap: (Duration::ZERO, Duration::ZERO),
    parcel_again: Duration::ZERO,
    // Collected as soon as their message may go: the tests of what leaves the server wait for nothing.
    leave_after: (Duration::ZERO, Duration::ZERO),
    leave_late: (Duration::ZERO, Duration::ZERO),
    leaves_a_reading: u32::MAX,
};

/// The seeds of both profiles' channels (`KeyManager::channels_seed`).
const ALICE_SEED: [u8; 32] = [0xa5; 32];
const BOB_SEED: [u8; 32] = [0xb5; 32];

// ---------- The wrapper ----------

#[test]
fn a_wrapper_carries_the_mail_untouched_and_a_note_only_its_sender_could_write() {
    let seed = [7u8; 32];
    let public = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
    let (from, to) = ([1u8; 32], [2u8; 32]);
    let offer = WriteCap::from_seed(&[9; 32]).offer();
    let mail = [&e2e::MAGIC[..], &[0x05], b"the signed mail"].concat();

    let wrapped = wrap(&seed, (&from, &to), Some(&offer), &mail);
    assert_eq!(wrapped.len(), WRAPPER_OVERHEAD + mail.len());
    assert!(is_wrapped(&wrapped) && !is_wrapped(&mail));
    let (note, inner) = unwrap(&wrapped).unwrap();
    assert_eq!(inner, mail);
    assert_eq!(note.offer.as_ref().map(|o| o.to_vec()), Some(offer.to_vec()));
    assert!(note.verified(&public, &from, &to));
    // Not another sender's, not for another recipient, not with another key.
    assert!(!note.verified(&public, &to, &from));
    assert!(!note.verified(&public, &from, &[3; 32]));
    assert!(!note.verified(&SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes(), &from, &to));
    assert!(!note.verified(&[0; 32], &from, &to));

    // A note changed on the way no longer verifies (here: the offer swapped for another channel).
    let mut swapped = wrapped.to_vec();
    let at = e2e::MAGIC.len() + 2;
    swapped[at..at + OFFER_LENGTH].copy_from_slice(WriteCap::from_seed(&[10; 32]).offer().as_ref());
    assert!(!unwrap(&swapped).unwrap().0.verified(&public, &from, &to));

    // Without an offer the wrapper is as long, and says so.
    let bare = wrap(&seed, (&from, &to), None, &mail);
    assert_eq!(bare.len(), wrapped.len());
    let (note, _) = unwrap(&bare).unwrap();
    assert!(note.offer.is_none() && note.verified(&public, &from, &to));
}

#[test]
fn a_malformed_wrapper_is_refused() {
    let mail = [&e2e::MAGIC[..], &[0x05], b"mail"].concat();
    let wrapped = wrap(&[7; 32], (&[1; 32], &[2; 32]), None, &mail).to_vec();
    assert!(unwrap(&mail).is_none(), "a plain mail is not a wrapper");
    assert!(unwrap(&wrapped[..WRAPPER_OVERHEAD - 1]).is_none(), "cut short");
    let flags = e2e::MAGIC.len() + 1;
    let mut unknown = wrapped.clone();
    unknown[flags] = 0x02;
    assert!(unwrap(&unknown).is_none(), "a flag nobody knows");
    let mut stray = wrapped.clone();
    stray[flags + 1] = 1;
    assert!(unwrap(&stray).is_none(), "bytes in a field said to be absent");
}

// ---------- A mail server with private boxes ----------

/// The private boxes of the fake server: what the real one does with them (`apps/server/src/api/boxes.ts`), checked
/// here with nothing of `crate::boxes` (the id is the key the record's signature must verify against).
/// A box write the fake server refused: its id and the record it was sent.
type Refused = ([u8; 32], Vec<u8>);

#[derive(Default)]
struct BoxServer {
    /// By id: the record, or `None` once collected or deleted.
    boxes: Mutex<HashMap<[u8; 32], Option<Vec<u8>>>>,
    /// What each box gone was deleted with (the collect secret or the tombstone), given with its `410`.
    proofs: Mutex<HashMap<[u8; 32], Vec<u8>>>,
    /// A server that lies: these boxes and pieces answer `410` with nothing to show for it, whatever they hold.
    lying: Mutex<Vec<[u8; 32]>>,
    /// A server without `NIGHTMAIL_BOXES=on`: every box route is `404`.
    off: AtomicBool,
    /// The conversation lists, by id (`apps/server/src/boxes/lists.ts`).
    lists: Mutex<HashMap<String, Vec<u8>>>,
    /// The news of the boxes (`apps/server/src/boxes/news.ts`).
    desk: Mutex<Desk>,
    /// The parcels of long mail (`apps/server/src/api/parcels.ts`).
    parcels: Mutex<ParcelDesk>,
    /// How many of the next box writes answer `502` (the record read, and kept here: a server sees what it refuses),
    /// and those records with their ids.
    refusing: Mutex<(usize, Vec<Refused>)>,
    /// Box writes taken before every later one gets that answer; `None`: all are taken.
    outage: Mutex<Option<(usize, u16)>>,
    /// Every box write is told that it needs a send stamp (`429` `stamp_required`).
    stamps_only: AtomicBool,
}

/// The parcels of the fake server: what the real one does with a piece (written once under a name, read by it, erased
/// by the secret the name is the hash of), checked here with nothing of `crate::parcel`.
#[derive(Default)]
struct ParcelDesk {
    /// A server with the store: without, its paths are `404` like any unknown one.
    on: bool,
    /// By name: the piece, or `None` once erased.
    pieces: HashMap<[u8; 32], Option<Vec<u8>>>,
    /// The secret each piece gone was erased with, given with its `410`.
    erased: HashMap<[u8; 32], Vec<u8>>,
    /// A server that lies: every piece answers `410` with nothing to show for it.
    lying: bool,
    /// Bytes it still has room for; `None`: all it is given.
    room: Option<usize>,
    /// Pieces taken before every later write answers `503`; `None`: all of them.
    writes_left: Option<u32>,
    /// What those later writes answer instead of `503`.
    refuse_with: Option<u16>,
    /// The next write never gets an answer, once.
    hang_write: bool,
    /// Pieces given before every later read answers `503`; `None`: all of them.
    reads_left: Option<u32>,
    /// Every request about a piece, as it came: the method and what follows `/v1/parcels/`.
    asked: Vec<(String, String)>,
}

impl ParcelDesk {
    fn serve(&mut self, request: &Request, rest: &str) -> Reply {
        if !self.on {
            return Reply::new(404);
        }
        if rest == "pow" {
            return Reply::new(200).body(r#"{"pow":null}"#);
        }
        self.asked.push((request.method.clone(), rest.to_owned()));
        let Some((name, what)) = rest.split_at_checked(64) else { return Reply::new(404) };
        let Some(name) = hex::decode(name).ok().and_then(|name| <[u8; 32]>::try_from(name).ok()) else {
            return Reply::new(404);
        };
        let body = &request.body;
        let status = match (request.method.as_str(), what) {
            ("GET", "") if self.lying => 410,
            ("GET", "") => match self.pieces.get(&name) {
                Some(Some(_)) if self.reads_left == Some(0) => 503,
                Some(Some(piece)) => {
                    self.reads_left = self.reads_left.map(|left| left - 1);
                    return Reply::new(200).body(piece.clone());
                }
                Some(None) => return Reply::new(410).body(self.erased.get(&name).cloned().unwrap_or_default()),
                None => 404,
            },
            ("POST", "") if !crate::parcel::PIECE_SIZES.contains(&body.len()) => 400,
            ("POST", "") if self.pieces.contains_key(&name) => return Reply::new(409).body(r#"{"error":"piece_exists"}"#),
            ("POST", "") if self.room.is_some_and(|room| room < body.len()) => 507,
            ("POST", "") if self.writes_left == Some(0) => self.refuse_with.unwrap_or(503),
            ("POST", "") if std::mem::take(&mut self.hang_write) => return Reply::hang(),
            ("POST", "") => {
                self.room = self.room.map(|room| room - body.len());
                self.writes_left = self.writes_left.map(|left| left - 1);
                self.pieces.insert(name, Some(body.clone()));
                200
            }
            ("POST", "/erase") => {
                let ours = Sha256::new().chain_update(b"nightmail/parcel-name/v1").chain_update(body).finalize()[..] == name;
                match self.pieces.get_mut(&name) {
                    _ if !ours => 403,
                    Some(piece) => {
                        if let Some(piece) = piece.take() {
                            self.room = self.room.map(|room| room + piece.len());
                            self.erased.insert(name, body.clone());
                        }
                        200
                    }
                    None => 404,
                }
            }
            _ => 405,
        };
        Reply::new(status)
    }

    /// Pieces ever written, and those still held.
    fn counts(&self) -> (usize, usize) {
        (self.pieces.len(), self.pieces.values().filter(|piece| piece.is_some()).count())
    }

    /// How many requests of that method and kind (`""`: the piece itself, `"/erase"`) came.
    fn asked(&self, method: &str, what: &str) -> usize {
        self.asked.iter().filter(|(m, rest)| m == method && &rest[64.min(rest.len())..] == what).count()
    }
}

/// The news of the boxes of the fake server: what the real one lists (every box written, by the hour it became
/// readable; here a box is readable as soon as it is written), in its tranches.
#[derive(Default)]
struct Desk {
    /// A server with the news: without, their paths are `404` like any unknown one.
    on: bool,
    /// Seconds the server's clock is ahead of this computer's: time goes by without waiting for it.
    ahead: i64,
    /// When each box became readable, and its id, in the order they came: 20 after 20, they are the groups
    /// (`apps/server/src/boxes/store.ts`).
    listed: Vec<(u64, [u8; 32])>,
    /// The reads of groups answer `500`.
    groups_down: bool,
    /// The collects answer `500`.
    collects_down: bool,
    /// The reads of groups answer with bytes that are no group.
    groups_garbled: bool,
    /// Boxes listed as in no group yet, as one read before its round is.
    early: Vec<[u8; 32]>,
    /// Hours before this moment are no longer listed (expired, or cut for size).
    held_from: u64,
    /// The news answer `500`.
    down: bool,
    /// Every box route answers `503`: the server is restarting.
    stopped: bool,
    /// Boxes whose next read answers `500`, once each.
    failing: Vec<[u8; 32]>,
}

impl Desk {
    /// The group of a listed box: where it first came, 20 boxes to a group, from 1.
    fn group_of(&self, id: &[u8; 32]) -> Option<u32> {
        if self.early.contains(id) {
            return Some(0);
        }
        let at = self.listed.iter().position(|(_, listed)| listed == id)?;
        Some(1 + u32::try_from(at / crate::boxes::GROUP_SLOTS).unwrap())
    }

    /// The boxes of group `group`, each once.
    fn group(&self, group: u32) -> Vec<[u8; 32]> {
        let mut ids: Vec<[u8; 32]> = Vec::new();
        for (_, id) in &self.listed {
            if self.group_of(id) == Some(group) && !ids.contains(id) {
                ids.push(*id);
            }
        }
        ids
    }

    fn now(&self) -> u64 {
        u64::try_from(crate::mail::client::local_now() + self.ahead).unwrap()
    }

    /// `rest`: what follows `/v1/boxes/news` in the path.
    fn serve(&self, rest: &str) -> Reply {
        if !self.on {
            return Reply::new(404);
        }
        if self.down {
            return Reply::new(500);
        }
        let now = self.now();
        let held_from = self.held_from - self.held_from % 3600;
        let (from, end, until) = match rest.strip_prefix('/') {
            None => (held_from.max(now - now % 3600 - 3600), u64::MAX, now),
            Some(day) => {
                let day: u64 = day.parse().unwrap();
                let (from, end) = (held_from.max(day * 86_400), (day + 1) * 86_400);
                if from >= end || day * 86_400 > now {
                    return Reply::new(404);
                }
                (from, end, now.min(end))
            }
        };
        let within = self.listed.iter().filter(|(at, _)| *at >= from && *at < end);
        let boxes: Vec<([u8; 32], u32)> = within.map(|(_, id)| (*id, self.group_of(id).unwrap())).collect();
        Reply::new(200).body(crate::mail::box_news::Tranche::body(now, from, until, &boxes))
    }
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
        if let Some(id) = request.target.strip_prefix("/v1/lists/") {
            return Some(self.list(id, request));
        }
        if let Some(rest) = request.target.strip_prefix("/v1/parcels/") {
            return Some(self.parcels.lock().unwrap().serve(request, rest));
        }
        let rest = request.target.strip_prefix("/v1/boxes/")?;
        if self.off.load(Ordering::SeqCst) {
            return Some(Reply::new(404));
        }
        if self.desk.lock().unwrap().stopped {
            return Some(Reply::new(503));
        }
        if let Some(rest) = rest.strip_prefix("news") {
            return Some(self.desk.lock().unwrap().serve(rest));
        }
        if let Some(group) = rest.strip_prefix("group/") {
            return Some(self.group(group.parse().ok()?));
        }
        let (id_hex, what) = rest.split_at_checked(64)?;
        let id: [u8; 32] = hex::decode(id_hex).ok()?.try_into().ok()?;
        if request.method == "GET" {
            let mut desk = self.desk.lock().unwrap();
            if let Some(at) = desk.failing.iter().position(|failing| *failing == id) {
                desk.failing.swap_remove(at);
                return Some(Reply::new(500));
            }
        }
        let mut boxes = self.boxes.lock().unwrap();
        let body = &request.body;
        let status = match (request.method.as_str(), what) {
            ("GET", "") if self.lying.lock().unwrap().contains(&id) => 410,
            ("GET", "") => match boxes.get(&id) {
                Some(Some(record)) => return Some(Reply::new(200).body(record.clone())),
                Some(None) => {
                    let proof = self.proofs.lock().unwrap().get(&id).cloned().unwrap_or_default();
                    return Some(Reply::new(410).body(proof));
                }
                None => 404,
            },
            ("POST", "") if boxes.contains_key(&id) => return Some(Reply::new(409).body(r#"{"error":"box_exists"}"#)),
            ("POST", "") if self.stamps_only.load(Ordering::SeqCst) => {
                return Some(Reply::new(429).body(r#"{"error":"stamp_required"}"#));
            }
            ("POST", "") if self.outage.lock().unwrap().is_some_and(|(left, _)| left == 0) => {
                self.outage.lock().unwrap().unwrap().1
            }
            ("POST", "") if self.refusing.lock().unwrap().0 > 0 => {
                let mut refusing = self.refusing.lock().unwrap();
                refusing.0 -= 1;
                refusing.1.push((id, body.clone()));
                502
            }
            ("POST", "") => {
                let signed = body.len() == boxes::RECORD_LENGTH
                    && signed_by(&id, &[b"nightmail/box/v1", &id[..], &body[..64], &body[128..]].concat(), &body[64..128]);
                if signed {
                    if let Some((left, _)) = self.outage.lock().unwrap().as_mut() {
                        *left -= 1;
                    }
                    boxes.insert(id, Some(body.clone()));
                    let mut desk = self.desk.lock().unwrap();
                    let now = desk.now();
                    desk.listed.push((now, id));
                }
                if signed { 200 } else { 403 }
            }
            ("POST", "/collect") if self.desk.lock().unwrap().collects_down => 500,
            ("POST", "/collect") => match boxes.get(&id) {
                Some(Some(record)) => {
                    let tag = Sha256::new().chain_update(b"nightmail/box-collect/v1").chain_update(id).chain_update(body);
                    let ours = tag.finalize()[..] == record[32..64];
                    if ours {
                        boxes.insert(id, None);
                        self.proofs.lock().unwrap().insert(id, body.clone());
                    }
                    if ours { 200 } else { 403 }
                }
                Some(None) => 410,
                None => 404,
            },
            ("POST", "/tombstone") if signed_by(&id, &[b"nightmail/box-tombstone/v1", &id[..]].concat(), body) => {
                boxes.insert(id, None);
                self.proofs.lock().unwrap().insert(id, body.clone());
                200
            }
            ("POST", "/tombstone") => 403,
            _ => 405,
        };
        Some(Reply::new(status))
    }

    /// `GET /v1/boxes/group/<n>` (`apps/server/src/api/boxes.ts`): the boxes of the group, each sealed under its id,
    /// with what the box's own path would answer; the same length for a group with nothing in it.
    fn group(&self, group: u32) -> Reply {
        let ids = {
            let mut desk = self.desk.lock().unwrap();
            if !desk.on {
                return Reply::new(404);
            }
            let ids = desk.group(group);
            // Boxes whose next read fails: the read of their group does, once.
            let failing = desk.failing.iter().any(|failing| ids.contains(failing));
            desk.failing.retain(|failing| !ids.contains(failing));
            if desk.groups_down || failing {
                return Reply::new(500);
            }
            if desk.groups_garbled {
                return Reply::new(200).body(vec![0x5a; boxes::GROUP_LENGTH - 1]);
            }
            ids
        };
        let (boxes, proofs, lying) = (self.boxes.lock().unwrap(), self.proofs.lock().unwrap(), self.lying.lock().unwrap());
        let held = ids.iter().filter_map(|id| {
            let found = match boxes.get(id)? {
                _ if lying.contains(id) => boxes::Found::Gone(Vec::new()),
                Some(record) => boxes::Found::Record(record.clone()),
                None => boxes::Found::Gone(proofs.get(id).cloned().unwrap_or_default()),
            };
            Some((*id, found))
        });
        Reply::new(200).body(boxes::Group::answer(&held.collect::<Vec<_>>()))
    }

    fn list(&self, id: &str, request: &Request) -> Reply {
        let mut lists = self.lists.lock().unwrap();
        if self.off.load(Ordering::SeqCst) {
            return Reply::new(404);
        }
        let revision = |record: &[u8]| u64::from_be_bytes(record[..8].try_into().unwrap());
        if request.method == "GET" {
            return lists.get(id).map_or(Reply::new(404), |record| Reply::new(200).body(record.clone()));
        }
        let body = &request.body;
        let key: [u8; 32] = hex::decode(id).unwrap().try_into().unwrap();
        assert_eq!(body.len(), 65_536);
        assert!(signed_by(&key, &[b"nightmail/list/v1", &key[..], &body[..8], &body[72..]].concat(), &body[8..72]));
        if revision(body) != lists.get(id).map_or(0, |record| revision(record)) + 1 {
            return Reply::new(409).body(r#"{"error":"list_changed"}"#);
        }
        lists.insert(id.into(), body.clone());
        Reply::new(200).body(r#"{"status":"stored"}"#)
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
    _dir: Arc<TempDir>,
    /// Its cover traffic, if it runs one, and what stops it.
    cover: Option<(Arc<crate::mail::cover::Cover>, tokio::sync::watch::Sender<bool>)>,
    me: TestBox,
    address: &'static str,
    store: Arc<LocalStore>,
    outbox: Outbox,
    sync: MailSync,
    channels: Arc<Channels>,
    list: ConversationList,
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
    let dir = Arc::new(TempDir::new().unwrap());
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
    store.set_meta(TEST_BOXES_KEY, &[u8::from(on)]).unwrap();
    // Each test turns on what it looks at: the app always keeps the marks here and deletes what is held.
    store.set_marks_local(false).unwrap();
    store.set_holding_enabled(false).unwrap();
    over(base, me, address, config, (dir, store), cover)
}

/// Whether a peer of these tests runs with the boxes (the app always does; here, to see the module's switch): kept in
/// its store, so a reopening keeps it.
const TEST_BOXES_KEY: &str = "test.boxes";

/// What the app runs for the profile kept in `store`: a session of it.
fn over(
    base: &BaseUrl,
    me: TestBox,
    address: &'static str,
    config: ChannelConfig,
    (dir, store): (Arc<TempDir>, Arc<LocalStore>),
    cover: Option<Arc<crate::mail::cover::Cover>>,
) -> Peer {
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = || {
        let client = MailboxClient::new(transport.clone(), base.clone(), NO_PACE);
        match &cover {
            Some(cover) => client.with_cover(cover.clone()),
            None => client,
        }
    };
    let seed = if address == ALICE { ALICE_SEED } else { BOB_SEED };
    let on = store.get_meta(TEST_BOXES_KEY).unwrap().as_deref() != Some(&[0]);
    let channels = Arc::new(Channels::new(store.clone(), client(), Zeroizing::new(seed), config, on));
    let list = ConversationList::new(store.clone(), client(), &seed, ListConfig::default());
    let outbox = Outbox::new(client(), store.clone()).with_channels(channels.clone());
    let sync = MailSync::new(client(), store.clone(), SyncConfig::default(), DOMAIN).with_channels(channels.clone());
    Peer { _dir: dir, cover: None, me, address, store, outbox, sync, channels, list }
}

fn entry(tb: &TestBox, address: &str) -> (Recipient, [u8; 32]) {
    let recipient =
        tb.recipient(address);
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
        self.by_turns(book).await;
        assert_eq!(self.store.get_sent(id).unwrap().unwrap().summary.state, SentState::Sent);
        id
    }

    /// With its cover traffic running, what waits for a turn goes, one after the other, until nobody can take one (the
    /// session's loop does it in the app). Without it nothing waits.
    async fn by_turns(&self, ctx: &impl SendContext) {
        while self.outbox.paced() && self.outbox.waiting(crate::mail::client::local_now()).await == Ok(Waiting::Now) {
            let turn = self.outbox.turn().await;
            assert!(turn.granted(), "the pace runs");
            if let Some(claim) = self.outbox.claim(turn).await.unwrap() {
                self.outbox.deliver_claimed(ctx, claim).await;
            }
        }
    }

    /// Queues a mail to `to` and tries it once; it may not get there.
    async fn try_send(&self, book: &Book, to: &Peer, subject: &str, body: &str) -> i64 {
        let body = Zeroizing::new(body.to_owned());
        let id = self.outbox.send(book, &self.me.addr_key, &[to.address.into()], subject, body, None).await.unwrap();
        self.by_turns(book).await;
        id
    }

    fn state(&self, id: i64) -> SentState {
        self.store.sent_recipients(id).unwrap()[0].state
    }

    /// A mail waiting for its turn again (the server could not keep it) goes now, as its moment would send it.
    async fn its_moment(&self, book: &Book, id: i64) {
        self.outbox.ask_again();
        self.store.set_recipient_due(id, 0, 0).unwrap();
        self.outbox.deliver_due(book, id, 0).await.unwrap();
        self.by_turns(book).await;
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

    /// The conversation with `peer`, if there is one.
    fn with(&self, peer: &Peer) -> Option<Conversation> {
        self.store.conversations().unwrap().into_iter().find(|c| c.peer_key == peer.me.addr_key)
    }
}

impl World {
    /// The first mail, through the public mailbox, and its answer, through boxes: after them both hold a channel of
    /// the other's, one box has been written and nothing more goes to the mailboxes.
    async fn introduce(&self) {
        let World { book, alice, bob, .. } = self;
        alice.send(book, bob, "hola", "primera").await;
        assert_eq!(bob.fetch(book).await, 1);
        bob.send(book, alice, "re: hola", "respuesta").await;
        assert_eq!(alice.channels.poll(book).await, 1);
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
        open_envelope(&to.me.kem_seed, &to.me.addr_key, &envelope).unwrap()
    }
}

// ---------- The conversation ----------

#[tokio::test]
async fn a_conversation_moves_to_private_boxes_from_the_first_answer_on() {
    let w = world(CONFIG, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;

    // First contact: the public mailbox, as always, with the offer inside the sealed envelope.
    alice.send(book, bob, "hola", "primera").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts()), (1, (0, 0)));
    assert!(is_wrapped(&w.last_envelope(bob).await));
    assert!(alice.with(bob).unwrap().peer_offer.is_none());
    assert_eq!(bob.fetch(book).await, 1);
    assert!(bob.with(alice).unwrap().peer_offer.is_some());

    // The answer already goes by the channel Alice offered, with Bob's offer.
    bob.send(book, alice, "re: hola", "respuesta").await;
    assert_eq!((fake.delivered_to(&alice.me), boxes.counts()), (0, (1, 1)));
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(alice.subjects(), ["re: hola"]);

    // The server sees no more deliveries to either mailbox: only boxes. Reading deletes nothing.
    alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts()), (1, (2, 2)));
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!(bob.subjects(), ["hola", "sigue"]);
    assert_eq!(boxes.counts(), (2, 2));

    // A mail of several boxes, and then another: the channel goes on where it was.
    let long = "párrafo largo. ".repeat(600);
    alice.send(book, bob, "largo", &long).await;
    alice.send(book, bob, "corto", "y otro").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (1, 2 + 3 + 1));
    assert_eq!(bob.channels.poll(book).await, 2);
    assert_eq!(bob.subjects(), ["hola", "sigue", "largo", "corto"]);

    // Polling again stores nothing twice.
    assert_eq!(bob.channels.poll(book).await, 0);
    assert_eq!(bob.fetch(book).await, 0);
    assert_eq!(bob.subjects().len(), 4);
}

/// A box the server did not take keeps its place, and what is tried there next may be something else:
/// another mail to the same person. The server would have seen two records signed for one id, and could serve the
/// first in place of the second. What a box was sent goes there again, as it was, before anything else does.
#[tokio::test]
async fn a_box_the_server_refused_is_sent_the_same_content_again_whatever_comes_next() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    // What a record says: the plaintext's nonce and ciphertext (after the stamp's bind, the tag and the signature).
    let content = |record: &[u8]| record[128..].to_vec();
    let send = |subject: &'static str, body: String| async move {
        let body = Zeroizing::new(body);
        alice.outbox.send(book, &alice.me.addr_key, &[bob.address.into()], subject, body, None).await.unwrap()
    };

    // A mail of one box, refused (502): its recipient is not sent.
    boxes.refusing.lock().unwrap().0 = 1;
    let first = send("primero", "uno".into()).await;
    assert_ne!(alice.store.get_sent(first).unwrap().unwrap().summary.state, SentState::Sent);
    let (refused_id, refused) = boxes.refusing.lock().unwrap().1[0].clone();
    assert!(!boxes.boxes.lock().unwrap().contains_key(&refused_id));

    // Another mail to Bob goes before the first is tried again: the box gets what it was sent the first time, and
    // the new mail starts at the box after it.
    alice.outbox.ask_again();
    let second = send("segundo", "dos".into()).await;
    assert_eq!(alice.store.get_sent(second).unwrap().unwrap().summary.state, SentState::Sent);
    let stored = boxes.boxes.lock().unwrap().get(&refused_id).cloned().flatten().expect("the box is written now");
    assert_eq!(content(&stored), content(&refused), "one content for the id, whatever was tried next");
    // Bob reads both: the first one came whole in the box that was refused, the second after it.
    assert_eq!(bob.channels.poll(book).await, 2);
    assert_eq!(bob.subjects(), ["hola", "primero", "segundo"]);
    // The first mail's own retry finds nothing left over, and Bob keeps one of each.
    alice.its_moment(book, first).await;
    assert_eq!(alice.store.get_sent(first).unwrap().unwrap().summary.state, SentState::Sent);
    bob.channels.poll(book).await;
    assert_eq!(bob.subjects(), ["hola", "primero", "segundo"]);

    // The same mail tried again as it was (nothing else in between) is not sent twice over: one box.
    let before = boxes.counts().0;
    boxes.refusing.lock().unwrap().0 = 1;
    let third = send("tercero", "tres".into()).await;
    alice.its_moment(book, third).await;
    assert_eq!(alice.store.get_sent(third).unwrap().unwrap().summary.state, SentState::Sent);
    assert_eq!(boxes.counts().0, before + 1);
    let (id, refused) = boxes.refusing.lock().unwrap().1[1].clone();
    assert_eq!(content(&boxes.boxes.lock().unwrap()[&id].clone().unwrap()), content(&refused));

    // A long mail refused at its second box, and tried again from its start: the box refused gets what it was sent,
    // and the mail goes whole after it.
    let long = "párrafo largo. ".repeat(600);
    boxes.refusing.lock().unwrap().0 = 0;
    let before = boxes.counts().0;
    let fourth = {
        // The first box is taken, the second refused.
        let id = send("largo", long.clone());
        let refuse_second = async {
            while boxes.counts().0 == before {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            boxes.refusing.lock().unwrap().0 = 1;
        };
        tokio::join!(id, refuse_second).0
    };
    if alice.store.get_sent(fourth).unwrap().unwrap().summary.state != SentState::Sent {
        let (id, refused) = boxes.refusing.lock().unwrap().1.last().unwrap().clone();
        alice.its_moment(book, fourth).await;
        assert_eq!(alice.store.get_sent(fourth).unwrap().unwrap().summary.state, SentState::Sent);
        assert_eq!(content(&boxes.boxes.lock().unwrap()[&id].clone().unwrap()), content(&refused));
    }
    bob.channels.poll(book).await;
    assert_eq!(bob.subjects(), ["hola", "primero", "segundo", "tercero", "largo"]);
}

#[tokio::test]
async fn the_conversation_goes_on_from_one_week_to_the_next() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "esta semana", "uno").await;
    // Bob is away five weeks; Alice writes in two of them.
    for (subject, weeks) in [("dos semanas después", 2), ("y tres más", 3)] {
        alice.channels.skew(weeks * PERIOD);
        alice.send(book, bob, subject, "sigue").await;
    }
    bob.channels.skew(5 * PERIOD);
    assert_eq!(bob.channels.poll(book).await, 3);
    let mut subjects = bob.subjects();
    subjects.sort();
    assert_eq!(subjects, ["dos semanas después", "esta semana", "hola", "y tres más"]);
    // Up to date, only this week is asked for, and last week's while it may still get something.
    let asked = |server: &TestServer| server.requests().iter().filter(|r| r.target.starts_with("/v1/boxes/")).count();
    let before = asked(&w.server);
    assert_eq!(bob.channels.poll(book).await, 0);
    assert!(asked(&w.server) - before <= 2);
    // And his answer is found by an Alice whose clock is at the same week.
    bob.send(book, alice, "de vuelta", "hola").await;
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(boxes.counts().0, 1 + 3 + 1);
}

#[tokio::test]
async fn a_clock_set_months_ahead_and_then_corrected_loses_no_mail() {
    let w = world(CONFIG, (true, true)).await;
    let World { book, alice, bob, .. } = &w;
    w.introduce().await;
    // Bob's computer believes it is four months later, reads its conversations, and the clock is put right.
    // (And the server's time was not heard lately: with it, nothing is believed read past it.)
    bob.channels.misset(17 * PERIOD);
    bob.channels.forget_server();
    assert_eq!(bob.channels.poll(book).await, 0);
    bob.channels.misset(-17 * PERIOD);
    alice.send(book, bob, "con el reloj ya bien", "uno").await;
    assert_eq!(bob.channels.poll(book).await, 1, "what is written after the clock was wrong is read");
    // And a profile that already kept a moment still to come (a version before this one) reads again too.
    let (me, peer) = (bob.me.addr_key, alice.me.addr_key);
    let ahead = super::local_now() + 17 * PERIOD;
    bob.store.conversation_read_until(&me, &peer, ahead, 0).unwrap();
    alice.send(book, bob, "con un valor futuro guardado", "dos").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    assert!(bob.store.conversations_to_read().unwrap()[0].1 <= super::local_now() + 5, "the kept moment came back");
}

#[tokio::test]
async fn a_clock_months_behind_reads_again_once_it_is_right() {
    let w = world(CONFIG, (true, true)).await;
    let World { book, alice, bob, .. } = &w;
    w.introduce().await;
    bob.channels.misset(-17 * PERIOD);
    bob.channels.forget_server();
    alice.send(book, bob, "mientras iba atrasado", "uno").await;
    bob.channels.poll(book).await;
    bob.channels.misset(17 * PERIOD);
    bob.channels.poll(book).await;
    assert!(bob.subjects().contains(&"mientras iba atrasado".to_owned()));
}

/// The other half: the one who WRITES with a clock months off. The week it writes in is the mail server's, never its
/// own clock's, so the reader (whose clock is right) finds the mail; and so does the receipt on its way back.
#[tokio::test]
async fn a_writer_whose_clock_is_months_ahead_or_behind_writes_where_the_reader_looks() {
    for wrong in [17 * PERIOD, -17 * PERIOD] {
        let w = world(CONFIG, (true, true)).await;
        let World { boxes, book, alice, bob, .. } = &w;
        w.introduce().await;
        alice.channels.misset(wrong);
        let sent = alice.send(book, bob, "con mi reloj mal", "uno").await;
        assert_eq!(boxes.counts().0, 2, "it went by a box, not by the mailbox ({wrong})");
        assert_eq!(bob.channels.poll(book).await, 1, "the reader finds it ({wrong})");
        // The receipt comes back behind Bob's answer, and Alice, clock still wrong, finds both.
        bob.send(book, alice, "re", "dos").await;
        assert_eq!(alice.channels.poll(book).await, 1, "and the writer reads the answer ({wrong})");
        assert_eq!(alice.store.sent_recipients(sent).unwrap()[0].delivery, crate::store::Delivery::Received);
        // Put right, nothing comes twice and the conversation goes on.
        alice.channels.misset(-wrong);
        alice.send(book, bob, "con el reloj ya bien", "tres").await;
        assert_eq!(bob.channels.poll(book).await, 1);
        assert_eq!(alice.channels.poll(book).await, 0);
    }
}

/// The server's time as last heard can be old without looking it: it is counted on a clock that stops while the
/// computer sleeps. Far from this computer's clock, it is asked again before a week is chosen.
#[tokio::test]
async fn a_servers_time_heard_before_a_long_sleep_is_asked_again_before_writing() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    // Bob is up to date: he looks at this week and the end of the last one, no further back.
    assert_eq!(bob.channels.poll(book).await, 0);
    alice.channels.server_at(super::local_now() - 3 * PERIOD);
    alice.send(book, bob, "recién despierto", "uno").await;
    assert_eq!(boxes.counts().0, 2);
    assert_eq!(bob.channels.poll(book).await, 1);
}

/// A reader whose clock is months behind still looks at the week the server is in.
#[tokio::test]
async fn a_reader_whose_clock_is_months_behind_reads_the_week_the_server_is_in() {
    let w = world(CONFIG, (true, true)).await;
    let World { book, alice, bob, .. } = &w;
    w.introduce().await;
    bob.channels.misset(-17 * PERIOD);
    alice.send(book, bob, "hoy", "uno").await;
    bob.channels.hear_server().await;
    assert_eq!(bob.channels.poll(book).await, 1);
}

/// Without the server's time there is no week to write in: nothing is written anywhere, the mail waits for its
/// retry, and then goes once.
#[tokio::test]
async fn without_the_servers_time_a_mail_for_a_channel_waits_and_is_not_written_twice() {
    let w = world(CONFIG, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.channels.forget_server();
    fake.set(|state| state.time_down = true);
    let before = (boxes.counts().0, fake.delivered_to(&bob.me));
    let body = Zeroizing::new("uno".to_owned());
    let to = [bob.address.into()];
    let id = alice.outbox.send(book, &alice.me.addr_key, &to, "esperando la hora", body, None).await.unwrap();
    let state = |id| alice.store.get_sent(id).unwrap().unwrap().summary.state;
    assert_eq!(state(id), SentState::Queued, "to be tried again");
    assert_eq!((boxes.counts().0, fake.delivered_to(&bob.me)), before, "neither a box nor the mailbox");
    fake.set(|state| state.time_down = false);
    alice.its_moment(book, id).await;
    assert_eq!(state(id), SentState::Sent);
    assert_eq!((boxes.counts().0, fake.delivered_to(&bob.me)), (before.0 + 1, before.1));
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!(bob.subjects().iter().filter(|s| *s == "esperando la hora").count(), 1);
}

// ---------- Several installations, and restoring from the 24 words ----------

#[tokio::test]
async fn every_installation_of_the_reader_finds_the_mail() {
    let w = world(CONFIG, (true, true)).await;
    let World { server, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "para los dos", "equipos").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    // Another device of Bob's, which another installation told of the conversation.
    let other = peer(&server.base, clone_box(&bob.me), BOB, CONFIG, true);
    other.store.conversations_learned(&bob.store.conversations().unwrap(), LearnedFrom::Device).unwrap();
    assert_eq!(other.channels.poll(book).await, 1);
    assert_eq!(other.subjects(), ["para los dos"]);
    // Both name the mail alike: a read mark of one finds it on the other.
    let names = |p: &Peer| {
        let list = p.store.list_messages(&MessageFilter::default()).unwrap();
        let id = list.iter().find(|m| m.parsed.subject.as_deref() == Some("para los dos")).unwrap().id;
        p.store.message_keys(&[id]).unwrap()
    };
    assert_eq!(names(bob), names(&other));
}

#[tokio::test]
async fn a_profile_restored_from_its_words_finds_what_was_waiting_in_boxes() {
    let w = world(CONFIG, (true, true)).await;
    let World { fake, server, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "leído", "antes de perderlo").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!(bob.list.sync().await, Ok(0));
    // Bob loses his only computer; Alice goes on writing.
    alice.send(book, bob, "pendiente", "¿llega?").await;

    // Nothing but the words: no conversations, and with the setting off as any new installation.
    let restored = peer(&server.base, clone_box(&bob.me), BOB, CONFIG, false);
    assert_eq!(restored.channels.poll(book).await, 0);
    assert!(!restored.list.known().await && restored.list.wanted().await);
    assert_eq!(restored.list.sync().await, Ok(1));
    assert_eq!(restored.channels.poll(book).await, 2);
    assert_eq!(restored.subjects(), ["leído", "pendiente"]);
    assert_eq!(fake.delivered_to(&bob.me), 1, "only the first mail ever went to the mailbox");

    // The conversation goes on from there by boxes: Bob had already written this week, and goes on after it.
    restored.channels.set_enabled(true);
    restored.send(book, alice, "he vuelto", "sin empezar de cero").await;
    assert_eq!(fake.delivered_to(&alice.me), 0);
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(alice.subjects(), ["re: hola", "he vuelto"]);

    // What the server holds of the list is one block that names nobody.
    let lists = boxes.lists.lock().unwrap();
    assert_eq!(lists.len(), 1);
    for (id, record) in lists.iter() {
        for key in [alice.me.addr_key, bob.me.addr_key] {
            assert_ne!(*id, hex::encode(key));
            assert!(!record.windows(32).any(|window| window == key));
        }
    }
}

#[tokio::test]
async fn without_the_list_the_first_mail_to_the_same_person_finds_the_rest() {
    let w = world(CONFIG, (true, true)).await;
    let World { server, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "pendiente", "¿llega?").await;
    let restored = peer(&server.base, clone_box(&bob.me), BOB, CONFIG, true);
    assert_eq!(restored.channels.poll(book).await, 0);
    // The channel Bob reads from Alice is always the same: once he writes to her, he reads it.
    restored.send(book, alice, "¿sigues ahí?", "he perdido el portátil").await;
    assert_eq!(restored.channels.poll(book).await, 1);
    assert_eq!(restored.subjects(), ["pendiente"]);
}

#[tokio::test]
async fn two_installations_write_to_the_same_channel_and_every_mail_arrives_whole() {
    let w = world(CONFIG, (true, true)).await;
    let World { fake, server, book, alice, bob, .. } = &w;
    w.introduce().await;
    let other = peer(&server.base, clone_box(&bob.me), BOB, CONFIG, true);
    other.store.conversations_learned(&bob.store.conversations().unwrap(), LearnedFrom::Device).unwrap();
    // Both at once, each a mail of several boxes, and one of them far behind the other.
    for i in 0..6 {
        bob.send(book, alice, &format!("solo {i}"), "corto").await;
    }
    let long = "párrafo largo. ".repeat(600);
    tokio::join!(
        bob.send(book, alice, "del portátil", &long),
        other.send(book, alice, "del sobremesa", &long),
    );
    other.send(book, alice, "otro", "corto").await;
    bob.send(book, alice, "y otro", "corto").await;
    let mut stored = 0;
    for _ in 0..6 {
        stored += alice.channels.poll(book).await;
    }
    assert_eq!((stored, fake.delivered_to(&alice.me)), (10, 0));
    let mut subjects = alice.subjects();
    subjects.sort();
    subjects.dedup();
    assert_eq!(subjects.len(), 11, "with the first answer, each of them once");
}

#[tokio::test]
async fn the_next_free_box_is_found_without_trying_them_one_by_one() {
    let w = world(CONFIG, (true, true)).await;
    let World { server, boxes, alice, bob, .. } = &w;
    w.introduce().await;
    let (me, peer_key) = (alice.me.addr_key, bob.me.addr_key);
    for taken in [1, 2, 7, 128, 129, 300] {
        let period = 1000 + taken;
        let mut cap = bob.channels.inbound(&peer_key, &me).for_period(period);
        let mut place = Place { period, cap: bob.channels.inbound(&peer_key, &me).for_period(period) };
        for _ in 0..taken {
            boxes.boxes.lock().unwrap().insert(cap.box_id(), Some(vec![0; boxes::RECORD_LENGTH]));
            cap.advance();
        }
        let before = server.requests().len();
        // Past the last one looked at, a try that finds it taken searches again.
        let mut searches = 0;
        while boxes.boxes.lock().unwrap().contains_key(&place.cap.box_id()) {
            assert!(alice.channels.next_free(&mut place).await.unwrap());
            searches += 1;
        }
        assert_eq!(place.cap.box_id(), cap.box_id(), "after {taken}");
        assert!(searches <= 3 && server.requests().len() - before <= 60, "{taken}: {searches} searches");
    }
}

#[tokio::test]
async fn with_the_cover_traffic_the_conversation_goes_on_its_writes_paced_and_its_reads_in_rounds() {
    use crate::mail::cover::{Cover, CoverConfig};
    let quick = CoverConfig {
        round: Duration::from_millis(500),
        reads_per_round: 6,
        write_mean: Duration::from_millis(40),
        decoy_life: 1000,
        round_bounds: (Duration::from_millis(100), Duration::from_secs(3600)),
        recheck: Duration::from_secs(3600),
        after_close: (Duration::from_millis(50), Duration::from_millis(150)),
        late_file: (Duration::from_millis(100), Duration::from_millis(150)),
    };
    let boxes = Arc::new(BoxServer::default());
    let front = boxes.clone();
    let (fake, server) = FakeMailbox::serve_behind(0, move |fake, request| front.answer(fake, request)).await;
    let (a, b) = (TestBox::new(0xa1), TestBox::new(0xb0));
    fake.add_box(&a);
    fake.add_box(&b);
    let book = Book(vec![entry(&a, ALICE), entry(&b, BOB)]);
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let cover = || {
        let cover = Arc::new(Cover::new(MailboxClient::new(transport.clone(), server.base.clone(), NO_PACE), quick, true));
        cover.set_fakes(true);
        cover
    };
    let (alice_cover, bob_cover) = (cover(), cover());
    let (stop, stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(alice_cover.clone().run(stopped.clone()));
    tokio::spawn(bob_cover.clone().run(stopped));
    let alice = peer_with(&server.base, a, ALICE, CONFIG, true, Some(alice_cover.clone()));
    let bob = peer_with(&server.base, b, BOB, CONFIG, true, Some(bob_cover.clone()));
    let w = World { fake, server, boxes, book, alice, bob };
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;

    // By the channel: Alice's box waits for a moment of her pace.
    alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts()), (1, (2, 2)));
    assert_eq!(alice_cover.counts().real_writes, 2, "her first envelope waited for one too");
    // Bob asks at the start of a round, as his loop does: the reads take moments of rounds.
    let mut rounds = bob_cover.rounds();
    rounds.borrow_and_update();
    rounds.changed().await.unwrap();
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!(bob.subjects(), ["hola", "sigue"]);
    let counts = bob_cover.counts();
    assert!(counts.real_reads >= 2, "the box and the next one: {counts:?}");
    assert!(counts.decoy_reads > 0, "among decoys");
    // The fake writes found no sink on this server (the boxes counted only the real one) and stopped.
    assert!(alice_cover.sink_missing());
    stop.send(true).unwrap();
}

#[tokio::test]
async fn the_server_cannot_tell_whose_boxes_they_are_nor_relate_them() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    for i in 0..4 {
        alice.send(book, bob, &format!("n{i}"), "mismo texto").await;
    }
    let records = boxes.records();
    assert_eq!(records.len(), 5);
    let ids: Vec<[u8; 32]> = boxes.boxes.lock().unwrap().keys().copied().collect();
    // All the same size, and nothing either address is known by is in what the server holds.
    let known: Vec<[u8; 32]> = [&alice.me, &bob.me]
        .iter()
        .flat_map(|tb| [tb.addr_key, tb.enc_pk(), tb.auth_public()])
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
    assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 5);
}

fn clone_box(tb: &TestBox) -> TestBox {
    TestBox { addr_key: tb.addr_key, kem_seed: tb.kem_seed, auth_seed: tb.auth_seed }
}

#[tokio::test]
async fn on_a_server_without_boxes_the_first_mail_goes_and_the_conversation_waits() {
    let w = world(CONFIG, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    boxes.off.store(true, Ordering::SeqCst);
    alice.send(book, bob, "hola", "primera").await;
    assert_eq!(bob.fetch(book).await, 1);
    // Bob holds Alice's channel now: his answer never goes to her mailbox because the server says it has no boxes.
    let answer = bob.try_send(book, alice, "re: hola", "por el canal").await;
    assert_eq!((bob.state(answer), fake.delivered_to(&alice.me), boxes.counts().0), (SentState::Queued, 0, 0));
    // Nor does it keep lists: it is not taken for up to date.
    assert!(bob.list.sync().await.is_err());
    assert!(bob.list.behind().await);
    boxes.off.store(false, Ordering::SeqCst);
    bob.its_moment(book, answer).await;
    assert_eq!((bob.state(answer), fake.delivered_to(&alice.me), boxes.counts().0), (SentState::Sent, 0, 1));
    assert_eq!(alice.channels.poll(book).await, 1);
}

// ---------- The setting off ----------

#[tokio::test]
async fn with_the_setting_off_mail_goes_exactly_as_before_and_nothing_is_asked_about_boxes() {
    let w = world(CONFIG, (false, false)).await;
    let World { fake, server, boxes, book, alice, bob, .. } = &w;
    alice.send(book, bob, "hola", "primera").await;
    assert_eq!(bob.fetch(book).await, 1);
    bob.send(book, alice, "re: hola", "respuesta").await;
    assert_eq!(alice.fetch(book).await, 1);
    alice.send(book, bob, "otra", "más").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (2, 0));
    // The envelope holds the signed mail and nothing else: no wrapper, no note.
    let plaintext = w.last_envelope(bob).await;
    assert!(!is_wrapped(&plaintext));
    assert!(inbox::declared_sender(&plaintext).is_some_and(|d: Declared| d.addr_key == alice.me.addr_key));
    assert_eq!(bob.fetch(book).await, 1);
    assert_eq!((alice.channels.poll(book).await, bob.channels.poll(book).await), (0, 0));
    // Nothing was kept about conversations, and no request named a box.
    assert!(alice.with(bob).is_none() && bob.with(alice).is_none());
    assert!(!server.requests().iter().any(|r| r.target.starts_with("/v1/boxes")));
    // The list is asked for once, and never written.
    assert_eq!(bob.list.sync().await, Ok(0));
    assert!(!bob.list.wanted().await && !bob.list.behind().await);
    assert!(boxes.lists.lock().unwrap().is_empty());
}

#[tokio::test]
async fn with_one_side_off_no_conversation_moves_to_boxes() {
    let w = world(CONFIG, (true, false)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    alice.send(book, bob, "hola", "primera").await;
    assert_eq!(bob.fetch(book).await, 1);
    // Bob (off) read Alice's wrapped mail, kept nothing of her offer and answers without one of his.
    assert!(bob.with(alice).is_none());
    bob.send(book, alice, "re: hola", "respuesta").await;
    assert!(!is_wrapped(&w.last_envelope(alice).await));
    assert_eq!(alice.fetch(book).await, 1);
    alice.send(book, bob, "sigue", "al buzón").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (2, 0));
    assert_eq!(bob.fetch(book).await, 1);
    assert_eq!(bob.subjects(), ["hola", "sigue"]);
}

#[tokio::test]
async fn turned_off_in_the_middle_of_a_conversation_it_is_still_read() {
    let w = world(CONFIG, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    bob.channels.set_enabled(false);
    // Alice cannot know, and goes on by boxes: Bob reads them.
    alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (1, 2));
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!(bob.subjects(), ["hola", "sigue"]);
    // His own mail goes to her mailbox, unwrapped.
    bob.send(book, alice, "apagado", "al buzón").await;
    assert_eq!((fake.delivered_to(&alice.me), boxes.counts().0), (1, 2));
    assert!(!is_wrapped(&w.last_envelope(alice).await));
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
/// (`apps/server/test/serve-mailbox-api.ts`: the real routes, store and checks of the private boxes and of the list of
/// conversations): the first mail by the public mailbox, then boxes, and a profile restored from its words. Needs `node`
/// 24 on the PATH (nvm) and the repo's `node_modules`. Run: `cargo test mail::channels -- --ignored`.
#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn a_conversation_goes_through_the_real_server_boxes() {
    use std::io::BufRead;

    let (alice, bob) = (TestBox::new(0xa1), TestBox::new(0xb0));
    let listed = |tb: &TestBox| {
        serde_json::json!({
            "addrKey": hex::encode(tb.addr_key),
            "encPk": hex::encode(tb.enc_pk()),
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
    crate::mail::fake_mailbox::hand_in_keys(&base, &[&alice, &bob]).await;

    let book = Book(vec![entry(&alice, ALICE), entry(&bob, BOB)]);
    let (alice_box, bob_box) = (clone_box(&alice), clone_box(&bob));
    let alice = peer(&base, alice_box, ALICE, CONFIG, true);
    let bob = peer(&base, bob_box, BOB, CONFIG, true);

    alice.send(&book, &bob, "hola", "primera").await;
    assert_eq!(bob.fetch(&book).await, 1);
    // The answer and two mails by boxes, one of several: nothing new in the public mailboxes.
    bob.send(&book, &alice, "re: hola", "respuesta").await;
    assert_eq!(alice.channels.poll(&book).await, 1);
    alice.send(&book, &bob, "sigue", "por el canal").await;
    alice.send(&book, &bob, "largo", &"párrafo largo. ".repeat(600)).await;
    assert_eq!((alice.fetch(&book).await, bob.fetch(&book).await), (0, 0));
    assert_eq!(bob.channels.poll(&book).await, 2);
    assert_eq!(bob.subjects(), ["hola", "sigue", "largo"]);

    // The server takes the list, and gives it back to Bob restored from his words, who reads the same boxes again.
    assert_eq!(bob.list.sync().await, Ok(0));
    assert!(bob.list.known().await && !bob.list.behind().await);
    let restored = peer(&base, clone_box(&bob.me), BOB, CONFIG, true);
    assert_eq!(restored.list.sync().await, Ok(1));
    assert_eq!(restored.channels.poll(&book).await, 2);
    assert_eq!(restored.subjects(), ["sigue", "largo"]);
    // Where Bob had already written this week, the server says so and the next mail goes after it.
    restored.send(&book, &alice, "he vuelto", "por el canal").await;
    assert_eq!(alice.channels.poll(&book).await, 1);
    assert_eq!(alice.subjects(), ["re: hola", "he vuelto"]);
    // And both answers told Alice that her mails got there.
    for sent in alice.store.list_sent(&Default::default()).unwrap() {
        assert_eq!(alice.store.sent_recipients(sent.id).unwrap()[0].delivery, crate::store::Delivery::Received);
    }
    drop(child);
}

mod held;
mod news;
mod paced;
mod parcels;
mod receipts;
mod v2;
mod waits;
