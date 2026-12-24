//! Fake mailbox server for tests. Mirrors `apps/server/src/api/mailbox-api.ts` and `mailbox/store.ts` (routes, list
//! format, `since`, read marks, deletes, 401 with `Date`, 429 with `Retry-After`, per-address rate limit) and verifies
//! signatures for real (`encode_request` + `verify_strict`, ±60 s window and single-use nonces).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
use serde_json::json;
use zeroize::Zeroizing;

use super::client::local_now;
use super::test_server::{Reply, Request, TestServer};
use crate::crypto::{MailboxRequest, encode_request, random_bytes};
use crate::envelope::{KEM_PUBLIC_KEY_LENGTH, kem_key_hash, kem_public_key, seal_envelope};
use crate::keys::AddressKeys;

/// Keys of a test address; `addr_key` is `tag` repeated 32 times.
pub struct TestBox {
    pub addr_key: [u8; 32],
    /// The X-Wing seed.
    pub kem_seed: [u8; 32],
    pub auth_seed: [u8; 32],
}

impl TestBox {
    pub fn new(tag: u8) -> Self {
        Self { addr_key: [tag; 32], kem_seed: random_bytes(), auth_seed: random_bytes() }
    }

    /// The X-Wing public key mail is sealed to.
    pub fn kem_public(&self) -> Vec<u8> {
        kem_public_key(&self.kem_seed).to_vec()
    }

    /// What the registry holds as `encPk`: the hash of the X-Wing key.
    pub fn enc_pk(&self) -> [u8; 32] {
        kem_key_hash(&self.kem_public()).unwrap()
    }

    pub fn auth_public(&self) -> [u8; 32] {
        SigningKey::from_bytes(&self.auth_seed).verifying_key().to_bytes()
    }

    pub fn keys(&self) -> AddressKeys {
        AddressKeys::from_seeds(Zeroizing::new(self.kem_seed), Zeroizing::new(self.auth_seed))
    }

    /// `message` in an envelope sealed to this address.
    pub fn seal(&self, message: &[u8]) -> Vec<u8> {
        seal_envelope(&self.addr_key, &self.kem_public(), message).unwrap()
    }

    /// This address as a recipient found in the registry, in a group of its own.
    pub fn recipient(&self, address: &str) -> crate::mail::directory::Recipient {
        crate::mail::directory::Recipient {
            address: address.into(),
            addr_key: self.addr_key,
            enc_pk: self.enc_pk(),
            auth_pk: self.auth_public(),
            group: crate::mail::directory::KemGroup::alone(self.addr_key, self.enc_pk()),
        }
    }
}

/// Hands in the X-Wing keys of `boxes` to the real server at `base`, as their owners' apps do after creating them
/// (the tests against `apps/server/test/serve-mailbox-api.ts`): without them nobody can write to those addresses.
pub async fn hand_in_keys(base: &crate::transport::BaseUrl, boxes: &[&TestBox]) {
    use super::client::{ClientConfig, KemUpload, MailboxClient};
    let transport = crate::transport::Transport::direct(&crate::transport::TransportConfig::default()).unwrap();
    let client = MailboxClient::new(std::sync::Arc::new(transport), base.clone(), ClientConfig::default());
    for tb in boxes {
        assert_eq!(client.kem_upload(&tb.addr_key, tb.kem_public()).await.unwrap(), KemUpload::Stored);
    }
}

/// The X-Wing keys a fake server holds, and its two routes for them (`apps/server/src/api/kem.ts`): `POST
/// /v1/kem/<addrKey>` keeps a key of the right length, `GET /v1/kem?bits=<n>&prefix=<hex>` gives the keys of the
/// addresses that begin with those bits, in order. `None`: the request is for something else.
pub fn kem_reply(keys: &mut HashMap<[u8; 32], Vec<u8>>, request: &Request) -> Option<Reply> {
    let rest = request.target.strip_prefix("/v1/kem")?;
    if let Some(addr) = rest.strip_prefix('/') {
        let addr_key: [u8; 32] = hex::decode(addr).ok()?.try_into().ok()?;
        if request.method != "POST" || request.body.len() != KEM_PUBLIC_KEY_LENGTH {
            return Some(Reply::new(400).body(r#"{"error":"bad_request"}"#));
        }
        keys.insert(addr_key, request.body.clone());
        return Some(json_reply(json!({ "status": "stored" })));
    }
    let (bits, prefix) = rest.strip_prefix("?bits=")?.split_once("&prefix=")?;
    let (bits, prefix): (usize, Vec<u8>) = (bits.parse().ok()?, hex::decode(prefix).ok()?);
    if request.method != "GET" || bits > 256 || prefix.len() != bits.div_ceil(8) {
        return Some(Reply::new(400).body(r#"{"error":"bad_request"}"#));
    }
    let within = |addr_key: &[u8; 32]| {
        (0..bits).all(|bit| (addr_key[bit / 8] ^ prefix[bit / 8]) & (0x80 >> (bit % 8)) == 0)
    };
    let mut found: Vec<_> = keys.iter().filter(|(addr_key, _)| within(addr_key)).collect();
    found.sort();
    let mut body = b"NMK1".to_vec();
    body.extend(u32::try_from(found.len()).unwrap().to_be_bytes());
    for (addr_key, key) in found {
        body.extend(addr_key);
        body.extend(key);
    }
    Some(Reply::new(200).header("Content-Type", "application/octet-stream").body(body))
}

/// A tranche of a drawer: its id and its sealed bytes.
type Tranche = (String, Vec<u8>);

/// Behaviour tests can tweak; the `*_next` counters are consumed one at a time.
pub struct State {
    /// Offset `/v1/time` lies by, relative to the time used for verification.
    pub time_lie: i64,
    /// `/v1/time` answers 500.
    pub time_down: bool,
    /// Reject (401) the next signed requests even if valid.
    pub reject_next: u32,
    /// 401 without a `Date` header.
    pub omit_date: bool,
    pub busy_next: u32,
    pub retry_after: u64,
    /// Answer 500.
    pub fail_next: u32,
    pub page_size: usize,
    /// Like the server: at most `limit` authenticated requests per address within `window` (429 with
    /// `Retry-After` = `retry_after`).
    pub rate_limit: Option<(usize, Duration)>,
    /// Downloading that id always returns that HTTP status.
    pub broken: HashMap<String, u16>,
    /// Size bucket advertised in the list for that id (to lie).
    pub listed_size: HashMap<String, u32>,
    /// Read marks by id, as the owner set them (`POST …/flags`); the list shows `read` only for these.
    pub read: HashMap<String, bool>,
    /// Ids the listing marks `origin: "smtp"`: taken on the server's own SMTP entrance.
    pub smtp: HashSet<String>,
    /// The read-marks requests received, as sent (path with its query).
    pub read_requests: Vec<String>,
    /// Answer `POST …/delete` with 404, like a server older than deletions.
    pub no_deletes: bool,
    /// The delete requests received, as sent (path with its query).
    pub delete_requests: Vec<String>,
    /// Every listing carries this as the mailbox's tag key for the bulletin of news (`bulletin: {id, key}`, hex).
    pub tag_key: Option<(String, String)>,
    /// Messages the owner deleted: no longer listed nor served, and their position (`seq`) never used again.
    deleted: HashSet<String>,
    /// The drawers, by address: their tranches (id, sealed), in order. `None`: a server without them.
    pub drawers: Option<HashMap<String, Vec<Tranche>>>,
    /// Tranches in one answer, like the server's `DRAWER_READ`.
    pub drawer_read: usize,
    /// Confirmations left to fail (500) without deleting anything.
    pub fail_taken: u32,
    /// Put at the end of the drawer right after its next tranches are read.
    pub drawer_arrival: Option<(String, Vec<u8>)>,
    /// The X-Wing keys handed in ([`kem_reply`]); a box added with [`FakeMailbox::add_box`] has its own from the
    /// start.
    pub kem: HashMap<[u8; 32], Vec<u8>>,
    /// `/v1/kem` answers 404, like a server from before the keys.
    pub no_kem: bool,
    boxes: HashMap<String, (VerifyingKey, Vec<(String, i64)>)>,
    envelopes: HashMap<String, Vec<u8>>,
    nonces: HashSet<String>,
    windows: HashMap<String, (Instant, usize)>,
}

pub struct FakeMailbox {
    /// Server time = local clock + `skew`.
    skew: i64,
    host: OnceLock<String>,
    state: Mutex<State>,
    /// Asked first about every request ([`FakeMailbox::serve_behind`]): what it answers is the reply.
    front: Option<Front>,
}

type Front = Box<dyn Fn(&FakeMailbox, &Request) -> Option<Reply> + Send + Sync>;

fn take(counter: &mut u32) -> bool {
    let active = *counter > 0;
    *counter = counter.saturating_sub(1);
    active
}

fn http_date(seconds: i64) -> String {
    httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).unwrap()))
}

/// `/v1/box/<addrKey>/…` → (hex addrKey, the rest after it).
fn split_box(target: &str) -> Option<(&str, &str)> {
    let (addr, rest) = target.strip_prefix("/v1/box/")?.split_at_checked(64)?;
    let known = ["/messages", "/flags?", "/delete?", "/drawer"].iter().any(|route| rest.starts_with(route));
    known.then_some((addr, rest))
}

/// Ids written one after the other (32 hex digits each).
fn ids_in(text: &str) -> Option<Vec<String>> {
    let ids: Vec<String> = text.as_bytes().chunks(32).map(|c| String::from_utf8_lossy(c).into_owned()).collect();
    (!ids.is_empty() && ids.iter().all(|id| super::client::is_message_id(id))).then_some(ids)
}

/// `read=<ids>`, `unread=<ids>` or `read=<ids>&unread=<ids>`, at most 60 ids and none twice, like the server.
fn read_marks(query: &str) -> Option<Vec<(String, bool)>> {
    let (read, unread) = match query.split_once("&unread=") {
        Some((read, unread)) => (Some(read.strip_prefix("read=")?), Some(unread)),
        None => match query.strip_prefix("read=") {
            Some(read) => (Some(read), None),
            None => (None, Some(query.strip_prefix("unread=")?)),
        },
    };
    let mut marks: Vec<(String, bool)> = Vec::new();
    for (list, value) in [(read, true), (unread, false)] {
        if let Some(list) = list {
            marks.extend(ids_in(list)?.into_iter().map(|id| (id, value)));
        }
    }
    let distinct = marks.iter().map(|(id, _)| id).collect::<HashSet<_>>().len() == marks.len();
    (marks.len() <= 60 && distinct).then_some(marks)
}

struct Credentials {
    timestamp: u64,
    nonce: [u8; 16],
    signature: Signature,
}

fn credentials(request: &Request) -> Option<Credentials> {
    let decode = |name| hex::decode(request.header(name)?).ok();
    let signature: [u8; 64] = decode("nightmail-signature")?.try_into().ok()?;
    Some(Credentials {
        timestamp: request.header("nightmail-timestamp")?.parse().ok()?,
        nonce: decode("nightmail-nonce")?.try_into().ok()?,
        signature: Signature::from_bytes(&signature),
    })
}

/// Envelope bucket as computed when sealing (power of two from 4 KiB).
fn bucket_of(envelope: &[u8]) -> u32 {
    u32::try_from(envelope.len().saturating_sub(62).next_power_of_two().max(4096)).unwrap()
}

impl FakeMailbox {
    pub async fn serve(skew: i64) -> (Arc<Self>, TestServer) {
        Self::serve_with(skew, None).await
    }

    /// [`Self::serve`] with `front` asked first about every request: the routes a test adds to the mailbox's (the
    /// anonymous deliveries, the private boxes).
    pub async fn serve_behind(
        skew: i64,
        front: impl Fn(&FakeMailbox, &Request) -> Option<Reply> + Send + Sync + 'static,
    ) -> (Arc<Self>, TestServer) {
        Self::serve_with(skew, Some(Box::new(front))).await
    }

    async fn serve_with(skew: i64, front: Option<Front>) -> (Arc<Self>, TestServer) {
        let state = State {
            time_lie: 0,
            time_down: false,
            reject_next: 0,
            omit_date: false,
            busy_next: 0,
            retry_after: 1,
            fail_next: 0,
            page_size: 500,
            rate_limit: None,
            broken: HashMap::new(),
            listed_size: HashMap::new(),
            read: HashMap::new(),
            smtp: HashSet::new(),
            read_requests: Vec::new(),
            no_deletes: false,
            delete_requests: Vec::new(),
            tag_key: None,
            deleted: HashSet::new(),
            drawers: None,
            drawer_read: 15,
            fail_taken: 0,
            drawer_arrival: None,
            kem: HashMap::new(),
            no_kem: false,
            boxes: HashMap::new(),
            envelopes: HashMap::new(),
            nonces: HashSet::new(),
            windows: HashMap::new(),
        };
        let fake = Arc::new(Self { skew, host: OnceLock::new(), state: Mutex::new(state), front });
        let handler = fake.clone();
        let server = TestServer::start(move |request| handler.handle(request)).await;
        fake.host.set(server.base.host().to_owned()).unwrap();
        (fake, server)
    }

    /// Mailbox with one address already registered.
    pub async fn with_box(skew: i64) -> (Arc<Self>, TestServer, TestBox) {
        let (fake, server) = Self::serve(skew).await;
        let tb = TestBox::new(1);
        fake.add_box(&tb);
        (fake, server, tb)
    }

    pub fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
    }

    pub fn add_box(&self, tb: &TestBox) {
        let key = VerifyingKey::from_bytes(&tb.auth_public()).unwrap();
        self.set(|s| {
            s.boxes.insert(hex::encode(tb.addr_key), (key, Vec::new()));
            s.kem.insert(tb.addr_key, tb.kem_public());
        });
    }

    /// Seals `message` for the address and delivers it; returns the id.
    pub fn deliver(&self, tb: &TestBox, message: &[u8]) -> String {
        self.deliver_envelope(tb, tb.seal(message))
    }

    /// Moves these messages from the list to the drawer, in tranches of their own, as the server's daily sweep does.
    /// Returns the tranches' ids.
    pub fn to_drawer(&self, tb: &TestBox, ids: &[String]) -> Vec<String> {
        let addr = hex::encode(tb.addr_key);
        let mut state = self.state.lock().unwrap();
        let mut frames = Vec::new();
        for id in ids {
            let received_at = state.boxes[&addr].1.iter().find(|(m, _)| m == id).unwrap().1;
            let envelope = state.envelopes[id].clone();
            let listed = super::client::ListedMessage {
                id: id.clone(),
                size: bucket_of(&envelope),
                received_at,
                read: state.read.get(id).copied(),
                origin: state.smtp.contains(id).then(|| "smtp".to_owned()),
            };
            frames.push(super::drawer::tests::frame(&listed, &envelope));
            state.deleted.insert(id.clone());
        }
        let sealed = super::drawer::tests::pack(&frames).into_iter().map(|plain| {
            (hex::encode(random_bytes::<16>()), tb.seal(&plain))
        });
        let sealed: Vec<_> = sealed.collect();
        let names = sealed.iter().map(|(id, _)| id.clone()).collect();
        state.drawers.get_or_insert_default().entry(addr).or_default().extend(sealed);
        names
    }

    /// These messages leave the list because their time on the server is over: the owner asked for nothing.
    pub fn expire(&self, ids: &[String]) {
        self.state.lock().unwrap().deleted.extend(ids.iter().cloned());
    }

    /// Takes a tranche out of the drawer.
    pub fn take_tranche(&self, tb: &TestBox, id: &str) -> (String, Vec<u8>) {
        let mut state = self.state.lock().unwrap();
        let drawer = state.drawers.as_mut().unwrap().get_mut(&hex::encode(tb.addr_key)).unwrap();
        let at = drawer.iter().position(|(tranche, _)| tranche == id).unwrap();
        drawer.remove(at)
    }

    /// Changes a byte of a tranche.
    pub fn damage_tranche(&self, tb: &TestBox, id: &str) {
        let mut state = self.state.lock().unwrap();
        let drawer = state.drawers.as_mut().unwrap().get_mut(&hex::encode(tb.addr_key)).unwrap();
        drawer.iter_mut().find(|(tranche, _)| tranche == id).unwrap().1[1000] ^= 1;
    }

    /// The tranches in the drawer of `tb`.
    pub fn drawer(&self, tb: &TestBox) -> Vec<String> {
        let state = self.state.lock().unwrap();
        let drawer = state.drawers.as_ref().and_then(|drawers| drawers.get(&hex::encode(tb.addr_key)));
        drawer.into_iter().flatten().map(|(id, _)| id.clone()).collect()
    }

    /// Delivers an envelope as is (including a corrupt one).
    pub fn deliver_envelope(&self, tb: &TestBox, envelope: Vec<u8>) -> String {
        self.deliver_to(&hex::encode(tb.addr_key), envelope).unwrap()
    }

    /// Delivers an envelope to the mailbox with that `addrKey` (hex); `None` if there is none.
    pub fn deliver_to(&self, addr_key: &str, envelope: Vec<u8>) -> Option<String> {
        let id = hex::encode(random_bytes::<16>());
        let mut state = self.state.lock().unwrap();
        let messages = &mut state.boxes.get_mut(addr_key)?.1;
        messages.push((id.clone(), 7200 * messages.len() as i64));
        state.envelopes.insert(id.clone(), envelope);
        Some(id)
    }

    /// How many messages the mailbox of `tb` has been delivered.
    pub fn delivered_to(&self, tb: &TestBox) -> usize {
        self.state.lock().unwrap().boxes.get(&hex::encode(tb.addr_key)).map_or(0, |(_, messages)| messages.len())
    }

    /// The ids of the messages delivered to the mailbox of `tb` and not deleted, oldest first.
    pub fn listed_ids(&self, tb: &TestBox) -> Vec<String> {
        let state = self.state.lock().unwrap();
        let messages = state.boxes.get(&hex::encode(tb.addr_key)).map(|(_, messages)| messages.clone()).unwrap_or_default();
        messages.into_iter().map(|(id, _)| id).filter(|id| !state.deleted.contains(id)).collect()
    }

    /// The read-marks requests received so far (paths with their query).
    pub fn read_requests(&self) -> Vec<String> {
        self.state.lock().unwrap().read_requests.clone()
    }

    /// The read mark the owner set on a message, if any.
    pub fn read_mark(&self, id: &str) -> Option<bool> {
        self.state.lock().unwrap().read.get(id).copied()
    }

    /// The delete requests received so far (paths with their query).
    pub fn delete_requests(&self) -> Vec<String> {
        self.state.lock().unwrap().delete_requests.clone()
    }

    /// Whether the owner deleted that message.
    pub fn is_deleted(&self, id: &str) -> bool {
        self.state.lock().unwrap().deleted.contains(id)
    }

    pub fn envelope(&self, id: &str) -> Vec<u8> {
        self.state.lock().unwrap().envelopes[id].clone()
    }

    fn now(&self) -> i64 {
        local_now() + self.skew
    }

    fn handle(&self, request: &Request) -> Reply {
        if let Some(reply) = self.front.as_ref().and_then(|front| front(self, request)) {
            return reply;
        }
        let now = self.now();
        let mut state = self.state.lock().unwrap();
        if request.target == "/v1/time" {
            if state.time_down {
                return Reply::new(500);
            }
            return json_reply(json!({ "time": now + state.time_lie }));
        }
        if request.target.starts_with("/v1/kem") {
            let state = &mut *state;
            let reply = if state.no_kem { None } else { kem_reply(&mut state.kem, request) };
            return reply.unwrap_or_else(|| Reply::new(404).body(r#"{"error":"not_found"}"#));
        }
        let Some((addr, rest)) = split_box(&request.target) else { return Reply::new(404) };
        if !self.authentic(&mut state, request, addr, now) || take(&mut state.reject_next) {
            return unauthorized(now, state.omit_date);
        }
        let limited = !within_rate(&mut state, addr);
        if limited || take(&mut state.busy_next) {
            return Reply::new(429).header("Retry-After", &state.retry_after.to_string()).body("{\"error\":\"busy\"}");
        }
        if take(&mut state.fail_next) {
            return Reply::new(500);
        }
        if let Some(rest) = rest.strip_prefix("/drawer") {
            return drawer(&mut state, addr, &request.method, rest).unwrap_or_else(|| Reply::new(404));
        }
        let reply = match (request.method.as_str(), rest.strip_prefix("/flags?"), rest.strip_prefix("/messages")) {
            ("POST", Some(query), _) => mark_read(&mut state, addr, &request.target, query),
            ("GET", None, Some(rest)) => serve_box(&state, addr, rest),
            ("POST", None, None) if !state.no_deletes => delete(&mut state, addr, &request.target, rest),
            ("POST", None, None) => None,
            _ => return Reply::new(405),
        };
        reply.unwrap_or_else(|| Reply::new(404))
    }

    /// Valid signature from the address in the path, within ±60 s and with an unused nonce.
    fn authentic(&self, state: &mut State, request: &Request, addr: &str, now: i64) -> bool {
        let (Some(c), Some((key, _))) = (credentials(request), state.boxes.get(addr)) else { return false };
        let signed = MailboxRequest {
            host: self.host.get().unwrap(),
            version: 1,
            method: &request.method,
            path: &request.target,
            addr_key: hex::decode(addr).unwrap().try_into().unwrap(),
            timestamp: c.timestamp,
            nonce: c.nonce,
        };
        let message = encode_request(&signed).unwrap();
        let fresh = (now - c.timestamp as i64).abs() <= 60;
        key.verify_strict(&message, &c.signature).is_ok() && fresh && state.nonces.insert(hex::encode(c.nonce))
    }
}

/// Like the server's `RateLimiter` (`apps/server/src/limits.ts`): a fixed window starting at the first event; a
/// rejected event is not counted.
fn within_rate(state: &mut State, addr: &str) -> bool {
    let Some((limit, window)) = state.rate_limit else { return true };
    let (start, count) = state.windows.entry(addr.to_owned()).or_insert((Instant::now(), 0));
    if start.elapsed() >= window {
        (*start, *count) = (Instant::now(), 0);
    }
    let allowed = *count < limit;
    *count += usize::from(allowed);
    allowed
}

fn json_reply(value: serde_json::Value) -> Reply {
    Reply::new(200).header("Content-Type", "application/json").body(value.to_string())
}

fn unauthorized(now: i64, omit_date: bool) -> Reply {
    let reply = Reply::new(401).body("{\"error\":\"unauthorized\"}");
    if omit_date { reply } else { reply.header("Date", &http_date(now)) }
}

fn download(state: &State, messages: &[(String, i64)], id: &str) -> Option<Reply> {
    (messages.iter().any(|(m, _)| m == id) && !state.deleted.contains(id)).then_some(())?;
    Some(match state.broken.get(id) {
        Some(&status) => Reply::new(status),
        None => Reply::new(200).body(state.envelopes[id].clone()),
    })
}

/// Read marks for this box's messages (others' ids are ignored, like the server).
fn mark_read(state: &mut State, addr: &str, target: &str, query: &str) -> Option<Reply> {
    let marks = read_marks(query)?;
    let ids: HashSet<String> = state.boxes.get(addr)?.1.iter().map(|(id, _)| id.clone()).collect();
    for (id, read) in marks.into_iter().filter(|(id, _)| ids.contains(id)) {
        state.read.insert(id, read);
    }
    state.read_requests.push(target.to_owned());
    Some(json_reply(json!({ "status": "saved" })))
}

/// `/delete?ids=<ids>`: deletes this box's messages among them (others' and unknown ids are ignored), 1 to 60 ids and
/// none twice, like the server.
fn delete(state: &mut State, addr: &str, target: &str, rest: &str) -> Option<Reply> {
    let ids = ids_in(rest.strip_prefix("/delete?ids=")?)?;
    let distinct = ids.iter().collect::<HashSet<_>>().len() == ids.len();
    (ids.len() <= 60 && distinct).then_some(())?;
    let own: HashSet<String> = state.boxes.get(addr)?.1.iter().map(|(id, _)| id.clone()).collect();
    state.deleted.extend(ids.into_iter().filter(|id| own.contains(id)));
    state.delete_requests.push(target.to_owned());
    Some(json_reply(json!({ "status": "deleted" })))
}

/// List from `since` (cursor = position 1, 2, 3… in the mailbox, never reused: a deleted message leaves a gap) or the
/// envelope of an id.
fn serve_box(state: &State, addr: &str, rest: &str) -> Option<Reply> {
    let messages = &state.boxes.get(addr)?.1;
    if let Some(id) = rest.strip_prefix('/') {
        return download(state, messages, id);
    }
    let since: usize = rest.strip_prefix("?since=")?.parse().ok()?;
    let live = messages.iter().enumerate().skip(since).filter(|(_, (id, _))| !state.deleted.contains(id));
    let page: Vec<_> = live.take(state.page_size).collect();
    let next = page.last().map_or(since, |(position, _)| position + 1);
    let listed: Vec<_> = page
        .iter()
        .map(|(_, (id, at))| {
            let size = state.listed_size.get(id).copied().unwrap_or_else(|| bucket_of(&state.envelopes[id]));
            let mut entry = match state.read.get(id.as_str()) {
                Some(read) => json!({ "id": id, "size": size, "receivedAt": at, "read": read }),
                None => json!({ "id": id, "size": size, "receivedAt": at }),
            };
            if state.smtp.contains(id.as_str()) {
                entry["origin"] = json!("smtp");
            }
            entry
        })
        .collect();
    let mut reply = json!({ "messages": listed, "next": next });
    if let Some((id, key)) = &state.tag_key {
        reply["bulletin"] = json!({ "id": id, "key": key });
    }
    if let Some((newest, _)) = state.drawers.as_ref().and_then(|drawers| drawers.get(addr)?.last()) {
        reply["drawer"] = json!(newest);
    }
    Some(json_reply(reply))
}

/// The drawer's routes (`rest`: what follows `/drawer`): the list, a run of tranches, and the confirmation.
fn drawer(state: &mut State, addr: &str, method: &str, rest: &str) -> Option<Reply> {
    let tranches = state.drawers.as_mut()?.entry(addr.to_owned()).or_default();
    if let ("POST", Some(ids)) = (method, rest.strip_prefix("/taken?ids=")) {
        if take(&mut state.fail_taken) {
            return Some(Reply::new(500));
        }
        let ids = ids_in(ids).filter(|ids| ids.len() <= 60)?;
        tranches.retain(|(id, _)| !ids.contains(id));
        return Some(json_reply(json!({ "status": "deleted" })));
    }
    if rest.is_empty() {
        return Some(json_reply(json!({ "tranches": tranches.iter().map(|(id, _)| id).collect::<Vec<_>>() })));
    }
    let id = rest.strip_prefix('/')?;
    let from = tranches.iter().position(|(tranche, _)| tranche == id)?;
    if let Some(&status) = state.broken.get(id) {
        return Some(Reply::new(status));
    }
    let run = tranches[from..].iter().take(state.drawer_read);
    let body = run.flat_map(|(id, sealed)| [hex::decode(id).unwrap(), sealed.clone()].concat()).collect::<Vec<u8>>();
    tranches.extend(state.drawer_arrival.take());
    Some(Reply::new(200).body(body))
}
