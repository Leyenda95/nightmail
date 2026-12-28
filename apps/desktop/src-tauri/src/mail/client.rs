//! Mailbox API client (test-vectors README §2.2-§2.4).
//!
//! - **Time per address and round** ([`Session`]): each session fetches its own `GET /v1/time` and signs with
//!   `server time + elapsed time` from a monotonic clock. Never the local clock, and never an offset shared between
//!   addresses (it would be a common identifier the server could choose).
//! - A `401` is retried once, with the time from its `Date` header (or `/v1/time` if missing) and a fresh nonce; it
//!   only corrects that address's session. Backoff after a second failure is handled by [`super::sync`].
//! - **Pacing** per session: at least `pace` plus jitter between two signed requests (the server allows 120 per
//!   minute and address). The client follows the current server limit.
//! - A `429` with a short `Retry-After` (`busy`) is waited out and retried a few times; a long one (`rate_limited`)
//!   is returned as [`MailError::Busy`] so sync postpones the address.
//! - A read past the server's free cap (`428`, `FreeFirstAdmission` on the server) is paid with the proof of work and
//!   sent again on the same circuit ([`ReadPow`]), within [`READ_SOLVE_BUDGET`] and without the UI's notice; if the
//!   work cannot be done in time the `428` stays the answer and that read is skipped, as before.
//! - Bounded responses: the list (≤ 1000 entries, ≤ 128 KiB, valid size buckets and dates) and each envelope (at
//!   most its bucket size).

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use super::box_news::{self, Coverage, RoundFile, Tranche};
use super::bulletin::{self, Bulletin, TagKey};
use super::cover::{Cover, Turn};
use super::random_between;
use crate::crypto::{MailboxRequest, random_bytes, sign_request};
use crate::envelope::{KEM_PUBLIC_KEY_LENGTH, MAX_ENVELOPE_LENGTH};
use crate::pow::{BUSY_RETRY_S, Challenge, POW_HEADER, PowBudget, PowHeader};
use crate::stamp::Stamp;
use crate::transport::{BaseUrl, HttpResponse, Isolation, OwnPath, Transport, TransportError};

const TIME_PATH: &str = "/v1/time";
/// The proof of work a delivery needs now (unsigned, like the time).
const POW_PATH: &str = "/v1/pow";
/// The proof of work a box written without a stamp, a conversation list and the start of a pack need: asked for
/// before the write, which then goes once (the server asks it of every one of them).
const BOX_POW_PATH: &str = "/v1/boxes/pow";
/// The bulletin of news ([`super::bulletin`]): the last 2 hours, or the last 7 days (unsigned, like the time).
const BULLETIN_PATH: &str = "/v1/bulletin";
const BOX_NEWS_PATH: &str = "/v1/boxes/news";
/// Every box of a round ([`RoundFile`]).
const BOX_ROUND_PATH: &str = "/v1/boxes/round";
/// A group of private boxes, whole (`crate::boxes::Group`).
const BOX_GROUP_PATH: &str = "/v1/boxes/group";
const BULLETIN_FULL_PATH: &str = "/v1/bulletin/full";
const POW_BODY_LIMIT: usize = 1024;
const API_VERSION: u8 = 1;
const TIME_BODY_LIMIT: usize = 1024;
/// Most time one read spends on the proof of work, the wait for its turn included ([`ReadPow`]): well under a round
/// of 30 s, so a read that cannot be paid in time is skipped and goes again in the next one.
pub const READ_SOLVE_BUDGET: Duration = Duration::from_secs(10);
/// The delivery answers are short fixed JSON bodies.
const DELIVER_BODY_LIMIT: usize = 1024;
/// Envelope header: what it takes on top of its bucket size.
const ENVELOPE_PREFIX_LENGTH: usize = 62;
const MIN_BUCKET: u32 = 4096;
const MAX_BUCKET: u32 = 1 << 25;
/// Largest signable timestamp (README §2.2).
const MAX_TIMESTAMP: u64 = (1 << 53) - 1;
/// The server sends 500 per page; this is the accepted maximum.
pub const MAX_PAGE_ENTRIES: usize = 1000;
pub const LIST_BODY_LIMIT: usize = 128 * 1024;
/// The server accepts `since` values of up to 15 digits.
pub const MAX_CURSOR: u64 = 999_999_999_999_999;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailError {
    Transport(TransportError),
    /// Signature rejected after the retry.
    Unauthorized,
    /// `429`: wait `retry_after` seconds.
    Busy {
        retry_after: u64,
    },
    NotFound,
    /// Response that does not follow the API.
    Protocol,
    /// Local store error.
    Store,
}

impl fmt::Display for MailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => error.fmt(f),
            Self::Unauthorized => f.write_str("the mailbox server rejected the request"),
            Self::Busy { .. } => f.write_str("the mailbox server is busy"),
            Self::NotFound => f.write_str("message not found"),
            Self::Protocol => f.write_str("invalid mailbox server response"),
            Self::Store => f.write_str("local store error"),
        }
    }
}

impl std::error::Error for MailError {}

impl From<TransportError> for MailError {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

/// Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientConfig {
    /// Retries on a short `429`.
    pub busy_retries: u32,
    /// A longer `Retry-After` is not waited out here.
    pub busy_max_wait: Duration,
    /// Minimum gap between two signed requests of the same session, plus jitter of up to `pace_jitter`.
    pub pace: Duration,
    pub pace_jitter: Duration,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            busy_retries: 3,
            busy_max_wait: Duration::from_secs(5),
            pace: Duration::from_millis(600),
            pace_jitter: Duration::from_millis(300),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedMessage {
    pub id: String,
    /// Envelope size bucket.
    pub size: u32,
    /// Receipt time, rounded by the server.
    pub received_at: i64,
    /// Read or not, as this address's owner last told the server ([`MailboxClient::set_read`]); `None` if it never did
    /// (or the server is older than these marks).
    #[serde(default)]
    pub read: Option<bool>,
    /// `"smtp"` if the server took the message on its own SMTP entrance and sealed it itself; absent on
    /// anything handed to the anonymous delivery, and on every message of a server older than this mark.
    #[serde(default)]
    pub origin: Option<String>,
}

impl ListedMessage {
    /// Whether the server says it took this message on its own SMTP entrance.
    pub fn via_smtp(&self) -> bool {
        self.origin.as_deref() == Some("smtp")
    }

    /// Exact length of its envelope.
    pub fn envelope_length(&self) -> usize {
        (self.size as usize + ENVELOPE_PREFIX_LENGTH).min(MAX_ENVELOPE_LENGTH)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MessagePage {
    pub messages: Vec<ListedMessage>,
    /// Cursor for the next request.
    pub next: u64,
    /// This mailbox's tag key for the bulletin of news ([`super::bulletin`]); `None` from a server without it.
    #[serde(default)]
    pub bulletin: Option<TagKey>,
    /// The last tranche of this mailbox's drawer ([`super::drawer`]), while it has one.
    #[serde(default)]
    pub drawer: Option<String>,
}

#[derive(Deserialize)]
struct DrawerReply {
    tranches: Vec<String>,
}

#[derive(Deserialize)]
struct TimeReply {
    time: u64,
    /// The length of the server's rounds in seconds, from a server that has them and says so.
    #[serde(default)]
    round: Option<u64>,
}

/// Local clock Unix seconds: only for local dates (store), never for signing.
pub(crate) fn local_now() -> i64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let now = i64::try_from(since_epoch.as_secs()).unwrap_or(i64::MAX);
    #[cfg(test)]
    let now = now.saturating_add(AHEAD.get());
    now
}

#[cfg(test)]
thread_local! {
    /// Tests: seconds [`local_now`] runs ahead on this thread ([`clock_ahead`]).
    static AHEAD: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

/// Tests: [`local_now`] runs `seconds` further ahead for the code on this thread (a `#[tokio::test]` on its default
/// single thread, its test server included), so that time goes by without waiting for it.
#[cfg(test)]
pub(crate) fn clock_ahead(seconds: i64) {
    AHEAD.set(AHEAD.get() + seconds);
}

/// Tests: puts this thread's clock back when dropped ([`clock_ahead`]).
#[cfg(test)]
pub(crate) struct ClockBack;

#[cfg(test)]
impl Drop for ClockBack {
    fn drop(&mut self) {
        AHEAD.set(0);
    }
}

/// Server time anchored to a monotonic clock instant.
#[derive(Debug, Clone, Copy)]
struct Clock {
    server_time: u64,
    anchor: Instant,
}

impl Clock {
    fn at(server_time: u64) -> Self {
        Self { server_time, anchor: Instant::now() }
    }

    fn now(&self) -> u64 {
        self.server_time.saturating_add(self.anchor.elapsed().as_secs())
    }
}

/// Requests of one address in one round: its own server time and its own pace.
pub struct Session<'a> {
    addr_key: &'a [u8; 32],
    auth_seed: &'a [u8; 32],
    clock: Clock,
    last_request: Option<Instant>,
}

impl Session<'_> {
    pub fn addr_key(&self) -> &[u8; 32] {
        self.addr_key
    }

    /// This address's server time now (Unix seconds): the date of a mail it sends (README §4.3).
    pub fn now(&self) -> u64 {
        self.clock.now()
    }
}

/// 32 lowercase hex digits: the only thing ever put in a path.
pub fn is_message_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn list_path(addr_key: &[u8; 32], since: u64) -> String {
    format!("/v1/box/{}/messages?since={since}", hex::encode(addr_key))
}

fn message_path(addr_key: &[u8; 32], id: &str) -> String {
    format!("/v1/box/{}/messages/{id}", hex::encode(addr_key))
}

/// The signed requests about a backpack ([`super::packs`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PackOp {
    Begin,
    Commit,
    Delete,
}

impl PackOp {
    /// What its signature covers.
    pub(crate) fn code(self) -> u8 {
        match self {
            Self::Begin => 1,
            Self::Commit => 2,
            Self::Delete => 3,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Begin => "begin",
            Self::Commit => "commit",
            Self::Delete => "delete",
        }
    }
}

/// Most ids one read-marks request carries (the server's limit): its signed path stays within 2048 characters.
pub const MAX_READ_MARKS: usize = 60;
/// The answer to read marks is a short fixed JSON body.
const READ_MARKS_BODY_LIMIT: usize = 1024;

/// `?read=<ids>&unread=<ids>`, each list the ids one after the other; an empty one is left out.
fn read_marks_path(addr_key: &[u8; 32], read: &[String], unread: &[String]) -> String {
    let mut path = format!("/v1/box/{}/flags?", hex::encode(addr_key));
    if !read.is_empty() {
        path.push_str("read=");
        path.extend(read.iter().map(String::as_str));
    }
    if !unread.is_empty() {
        path.push_str(if read.is_empty() { "unread=" } else { "&unread=" });
        path.extend(unread.iter().map(String::as_str));
    }
    path
}

/// Most ids one delete request carries (the server's `MAX_DELETES`).
pub const MAX_DELETES: usize = 60;

/// `/v1/box/<addrKey>/delete?ids=<ids>`, the ids one after the other.
fn delete_path(addr_key: &[u8; 32], ids: &[String]) -> String {
    let mut path = format!("/v1/box/{}/delete?ids=", hex::encode(addr_key));
    path.extend(ids.iter().map(String::as_str));
    path
}

/// `/v1/box/<addrKey>/drawer`, with `rest` for what is asked of it.
fn drawer_path(addr_key: &[u8; 32], rest: &str) -> String {
    format!("/v1/box/{}/drawer{rest}", hex::encode(addr_key))
}

/// A full mailbox is some 5,000 tranches of 35 bytes each in the list.
const DRAWER_LIST_LIMIT: usize = 1 << 20;
const TRANCHE_ID_LENGTH: usize = 16;
/// A sealed tranche: an envelope of a 64 KiB bucket.
pub const TRANCHE_LENGTH: usize = 65_536 + ENVELOPE_PREFIX_LENGTH;
/// Most tranches one answer brings (the server's `DRAWER_READ`).
pub const TRANCHES_PER_READ: usize = 15;
/// Most tranches one confirmation names (the server's `MAX_TAKEN`).
pub const MAX_TAKEN: usize = 60;

/// A private box's path, with `suffix` for what is asked of it (`""`, `"/collect"`, `"/tombstone"`).
fn box_path(id: &[u8; 32], suffix: &str) -> String {
    format!("/v1/boxes/{}{suffix}", hex::encode(id))
}

fn conversation_list_path(id: &[u8; 32]) -> String {
    format!("/v1/lists/{}", hex::encode(id))
}

/// Room for a box's record in an answer.
const BOX_BODY_LIMIT: usize = crate::boxes::RECORD_LENGTH;

/// What the server says of a private box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoxAnswer {
    Record(Vec<u8>),
    /// Never written, or expired.
    Absent,
    /// Collected by a reader or deleted by its writer, the server says, with what it gives as proof of it: not
    /// checked here (`crate::boxes::ReadCap::gone`). One that is not proved is not gone.
    Gone(Vec<u8>),
}

/// What a group of boxes holds for one of them is what that box's own path would have answered.
impl From<crate::boxes::Found> for BoxAnswer {
    fn from(found: crate::boxes::Found) -> Self {
        match found {
            crate::boxes::Found::Record(record) => Self::Record(record),
            crate::boxes::Found::Gone(proof) => Self::Gone(proof),
            crate::boxes::Found::Absent => Self::Absent,
        }
    }
}

/// The proof of work a piece of a parcel needs now; `404` from a server without that store.
const PARCEL_POW_PATH: &str = "/v1/parcels/pow";

/// The path of a piece of a parcel, with `suffix` for what is asked of it (`""`, `"/erase"`).
fn parcel_path(name: &[u8; 32], suffix: &str) -> String {
    format!("/v1/parcels/{}{suffix}", hex::encode(name))
}

/// What the server says of a piece of a parcel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PieceAnswer {
    Piece(Vec<u8>),
    /// Never written, or expired.
    Absent,
    /// Erased by whoever held its ticket: the server showed the secret its name is made from.
    Gone,
}

/// The X-Wing keys of the addresses (`super::kem`): one's own is handed in at `/v1/kem/<addrKey>`, a group is asked
/// for at `/v1/kem?bits=<n>&prefix=<hex>`.
const KEM_PATH: &str = "/v1/kem";
/// One key of a group's answer: `addrKey` ‖ key.
const KEM_ENTRY_LENGTH: usize = 32 + KEM_PUBLIC_KEY_LENGTH;
/// What a group's answer begins with, before the count.
const KEM_GROUP_MAGIC: &[u8; 4] = b"NMK1";
/// Most keys read of one group's answer. The server keeps a group under 256 keys unless somebody registered many
/// addresses side by side on purpose; past this the answer is not read at all.
pub const MAX_KEM_GROUP: usize = 4096;
const KEM_GROUP_BODY_LIMIT: usize = 8 + KEM_ENTRY_LENGTH * MAX_KEM_GROUP;

/// What the server answered to a group of keys asked for.
#[derive(Clone, PartialEq, Eq)]
pub enum KemGroupAnswer {
    /// The keys it has of the group, each with its address, as it sent them: nothing in them is checked yet.
    Keys(Vec<([u8; 32], Vec<u8>)>),
    /// It takes the group for too wide (`413`): the registry was read at different moments here and there.
    TooLarge,
    /// It knows nothing of keys (`404`): a server from before them.
    NoService,
}

/// Leaves the addresses out of logs.
impl fmt::Debug for KemGroupAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keys(keys) => write!(f, "Keys({})", keys.len()),
            Self::TooLarge => f.write_str("TooLarge"),
            Self::NoService => f.write_str("NoService"),
        }
    }
}

/// What the server answered to the key of one of our addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KemUpload {
    /// It has the key, from now or from before.
    Stored,
    /// Its read of the registry does not have the address yet: the same goes again after this many seconds.
    UnknownAddress { retry_after: u64 },
    /// The key is not the one the registry names for the address. Asking again changes nothing.
    Mismatch,
    /// It is the registry's key, but nothing can be sealed to it. Asking again changes nothing.
    Unusable,
    /// It knows nothing of keys: a server from before them.
    NoService,
}

/// `"NMK1"` ‖ count (4, big-endian) ‖ count × (`addrKey` ‖ key), and nothing else.
fn parse_kem_group(body: &[u8]) -> Option<Vec<([u8; 32], Vec<u8>)>> {
    let (magic, rest) = body.split_first_chunk::<4>()?;
    let (count, entries) = rest.split_first_chunk::<4>()?;
    let count = usize::try_from(u32::from_be_bytes(*count)).ok()?;
    if magic != KEM_GROUP_MAGIC || count > MAX_KEM_GROUP || entries.len() != count * KEM_ENTRY_LENGTH {
        return None;
    }
    let keys = entries.chunks_exact(KEM_ENTRY_LENGTH).map(|entry| {
        let (addr_key, key) = entry.split_at(32);
        (addr_key.try_into().expect("32 bytes"), key.to_vec())
    });
    Some(keys.collect())
}

/// The `error` of a short JSON answer (`{"error":"…"}`), if it is `code`.
fn answer_says(response: &HttpResponse, code: &str) -> bool {
    serde_json::from_slice::<serde_json::Value>(&response.body).is_ok_and(|value| value["error"] == code)
}

pub(crate) fn deliver_path(addr_key: &[u8; 32]) -> String {
    format!("/v1/box/{}/deliver", hex::encode(addr_key))
}

/// Same rule as the server: with no messages `next` = `since`; with messages it advances (without passing the max).
fn cursor_ok(page: &MessagePage, since: u64) -> bool {
    if page.messages.is_empty() { page.next == since } else { page.next > since && page.next <= MAX_CURSOR }
}

/// Valid id, bucket from the table (power of two from 4 KiB to 32 MiB) and date in range.
fn entry_ok(entry: &ListedMessage) -> bool {
    let bucket_ok = entry.size.is_power_of_two() && (MIN_BUCKET..=MAX_BUCKET).contains(&entry.size);
    let date_ok = u64::try_from(entry.received_at).is_ok_and(|at| at <= MAX_TIMESTAMP);
    is_message_id(&entry.id) && bucket_ok && date_ok
}

/// Well-formed page: consistent cursor, at most [`MAX_PAGE_ENTRIES`] and valid entries.
fn parse_page(body: &[u8], since: u64) -> Result<MessagePage, MailError> {
    let page: MessagePage = serde_json::from_slice(body).map_err(|_| MailError::Protocol)?;
    let drawer_ok = page.drawer.as_deref().is_none_or(is_message_id);
    let valid = page.messages.len() <= MAX_PAGE_ENTRIES && cursor_ok(&page, since) && drawer_ok;
    if valid && page.messages.iter().all(entry_ok) { Ok(page) } else { Err(MailError::Protocol) }
}

fn into_body(response: HttpResponse) -> Result<Vec<u8>, MailError> {
    match response.status {
        200 => Ok(response.body),
        401 => Err(MailError::Unauthorized),
        404 => Err(MailError::NotFound),
        429 => Err(MailError::Busy { retry_after: response.retry_after.unwrap_or(1) }),
        status => {
            // Only the code (a 500 or a 503 from the server, a 400 from a request it does not take): what the
            // «invalid mailbox server response» that follows was, never the path or the mailbox.
            log::warn!("mail: the mailbox server answered HTTP {status}");
            Err(MailError::Protocol)
        }
    }
}

/// The proof of work of one read (or removal, or signed mailbox request) the server answered `428`: free reads have
/// a global cap, and past it each one is paid ([`READ_SOLVE_BUDGET`], quietly: [`PowBudget::quiet`]). Created per
/// operation and dropped with it, so a challenge is only ever paid back on the circuit it came from.
///
/// Two things keep the server from reading more than it should out of what it asks. Solves are one at a
/// time in the whole app, so the reads it answers `428` together would come back one after the other, a solve apart:
/// each waits a moment of its own, drawn in [`READ_PAID_WAIT`], before it goes again. And an effort that is not the
/// one this client was asked a moment ago ([`AskedWork`]) is not paid: asking each read a different one would mark
/// them.
struct ReadPow {
    /// What the log calls the request: a fixed name, never an id.
    route: &'static str,
    budget: PowBudget,
    header: Option<PowHeader>,
    asked: Arc<AskedWork>,
    /// The longest wait before a paid read goes again.
    wait: Duration,
}

/// The longest a paid read waits, after its work is done, before it goes again ([`ReadPow`]).
pub const READ_PAID_WAIT: Duration = Duration::from_secs(3);
/// For this long after a read was asked for work, only that same effort is paid ([`AskedWork`]): a round of the
/// shortest length.
pub const SAME_WORK_FOR: Duration = Duration::from_secs(30);

/// The effort the server last asked this client for on each kind of read (`route`: the server keeps a level for each),
/// and when. Within [`SAME_WORK_FOR`] of it only the same effort is paid; another one is left unpaid (its read is
/// skipped, and goes again in a later round, when the level has settled). A server whose level really changed loses
/// one round of paid reads; one that asks each read a different effort, to tell them apart or to time this computer,
/// gets nothing.
#[derive(Debug, Default)]
pub(crate) struct AskedWork(std::sync::Mutex<std::collections::HashMap<&'static str, (u32, Instant)>>);

impl AskedWork {
    /// Whether `effort` is paid now for `route`; if so, it is the one to hold to from now on.
    fn takes(&self, route: &'static str, effort: u32) -> bool {
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match last.get(route) {
            Some((asked, at)) if *asked != effort && at.elapsed() < SAME_WORK_FOR => false,
            _ => {
                last.insert(route, (effort, Instant::now()));
                true
            }
        }
    }
}

impl ReadPow {
    fn new(route: &'static str, client: &MailboxClient) -> Self {
        Self {
            route,
            budget: PowBudget::quiet(client.read_budget),
            header: None,
            asked: Arc::clone(&client.asked_work),
            wait: client.read_paid_wait,
        }
    }

    /// The headers to send: the solution once there is one.
    fn headers(&self) -> Vec<(&'static str, &str)> {
        self.header.iter().map(|header| (POW_HEADER, header.as_str())).collect()
    }

    /// Whether `response` was a `428` now paid, so the same request goes again with [`Self::headers`]. `false` for
    /// any other answer, a `428` without a challenge, or one this read cannot pay in time: that answer stands.
    async fn paid(&mut self, response: &HttpResponse) -> bool {
        if response.status != 428 {
            return false;
        }
        let Some(challenge) = Challenge::from_required(&response.body) else { return false };
        log::info!("mail: the server asks the proof of work for a read ({}, level {})", self.route, challenge.level());
        if !self.asked.takes(self.route, challenge.effort()) {
            log::info!("mail: a read ({}) skipped: the server asks another level than a moment ago", self.route);
            return false;
        }
        self.header = self.budget.pay(challenge).await;
        if self.header.is_none() {
            log::info!("mail: a read ({}) skipped: its proof of work was not done in time", self.route);
            return false;
        }
        // Not right when the solve ends: the reads paid together would go again in a row, a solve apart.
        tokio::time::sleep(random_between(Duration::ZERO, self.wait)).await;
        true
    }
}

/// The Tor circuit of one mailbox (`addr_hex`, its key in hex): its signed reads and the server time for them, never
/// shared with another mailbox, so the server cannot tell two mailboxes belong to the same person by their circuit.
pub fn mailbox_circuit(addr_hex: &str) -> Isolation<'_> {
    Isolation::Path("mailbox", addr_hex)
}

/// The method of a signed request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Get,
    Post,
}

impl Verb {
    fn method(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// The mail server's time as last heard on a request that says nothing about who asks: the `Date` of a
/// bulletin download, or a `/v1/time` asked on a Tor circuit of its own. One per session, shared by its clients
/// ([`MailboxClient::with_clock`]): a mail is dated from it, so sending asks the server nothing on the sending
/// mailbox's circuit. It is the server's time, not this computer's, so it carries no clock offset that would link a
/// user's addresses.
#[derive(Debug, Default)]
pub struct ServerClock(std::sync::Mutex<Option<Clock>>);

/// A heard time is used for this long (the monotonic clock it is anchored to stops while the computer sleeps, and
/// the session's bulletin downloads renew it every minute or so).
pub const SERVER_CLOCK_MAX_AGE: Duration = Duration::from_secs(30 * 60);

impl ServerClock {
    /// The server said it is `server_time` (Unix seconds) now. Anything outside the signable range is ignored.
    pub fn heard(&self, server_time: u64) {
        if server_time <= MAX_TIMESTAMP {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Clock::at(server_time));
        }
    }

    /// The server's time now, if it was heard at most [`SERVER_CLOCK_MAX_AGE`] ago.
    pub fn now(&self) -> Option<u64> {
        let clock = (*self.0.lock().unwrap_or_else(|e| e.into_inner()))?;
        (clock.anchor.elapsed() <= SERVER_CLOCK_MAX_AGE).then(|| clock.now())
    }

    #[cfg(test)]
    pub(crate) fn forget(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub struct MailboxClient {
    transport: Arc<Transport>,
    base: BaseUrl,
    config: ClientConfig,
    pub(crate) clock: Arc<ServerClock>,
    /// The session's cover traffic: while it runs, private box reads, collects and writes go
    /// through it ([`super::cover`]).
    cover: Option<Arc<Cover>>,
    /// What one read may spend on the proof of work: [`READ_SOLVE_BUDGET`] (the tests choose theirs, since solves
    /// are one at a time in the whole process and other tests' solves count against it).
    read_budget: Duration,
    /// The longest a paid read waits before it goes again: [`READ_PAID_WAIT`].
    read_paid_wait: Duration,
    /// See [`AskedWork`].
    asked_work: Arc<AskedWork>,
}

impl MailboxClient {
    pub fn new(transport: Arc<Transport>, base: BaseUrl, config: ClientConfig) -> Self {
        Self {
            transport,
            base,
            config,
            clock: Arc::default(),
            cover: None,
            read_budget: READ_SOLVE_BUDGET,
            read_paid_wait: READ_PAID_WAIT,
            asked_work: Arc::default(),
        }
    }

    /// Tests: what one read may spend on the proof of work, with no wait before a paid one goes again.
    #[cfg(test)]
    pub(crate) fn with_read_budget(mut self, within: Duration) -> Self {
        self.read_budget = within;
        self.read_paid_wait = Duration::ZERO;
        self
    }

    /// Tests: the longest a paid read waits before it goes again.
    #[cfg(test)]
    pub(crate) fn with_read_paid_wait(mut self, wait: Duration) -> Self {
        self.read_paid_wait = wait;
        self
    }

    /// Private box reads, collects and writes go through the session's cover traffic while it runs.
    pub fn with_cover(mut self, cover: Arc<Cover>) -> Self {
        self.cover = Some(cover);
        self
    }

    /// The cover traffic, if it shapes this client's private box requests now.
    fn shaped(&self) -> Option<&Arc<Cover>> {
        self.cover.as_ref().filter(|cover| cover.active())
    }

    /// Whether this client has a cover traffic that is turned on (it may not be running yet: [`Self::pace_runs`]).
    pub(crate) fn has_pace(&self) -> bool {
        self.cover.as_ref().is_some_and(|cover| cover.enabled())
    }

    /// Whether the cover traffic gives write moments now.
    pub(crate) fn pace_runs(&self) -> bool {
        self.shaped().is_some()
    }

    /// The next write moment of the cover traffic for mail; at once, and not granted, without it.
    pub(crate) async fn turn(&self) -> Turn {
        match self.shaped() {
            Some(cover) => cover.turn().await,
            None => Turn::default(),
        }
    }

    /// The same for what is not mail, which lets mail go first ([`Cover::background_turn`]).
    pub(crate) async fn background_turn(&self) -> Turn {
        match self.shaped() {
            Some(cover) => cover.background_turn().await,
            None => Turn::background(),
        }
    }

    /// A real write goes now, with `stamp` or without one, `late` after its moment of the pace ([`Cover::seen`]).
    pub(crate) fn wrote(&self, stamp: Option<&Stamp>, late: Duration) {
        if let Some(cover) = self.shaped() {
            cover.seen(stamp, late);
        }
    }

    /// A real write asks the server for a recipient's key first, with `query` ([`Cover::looked_up`]).
    pub(crate) fn looked_up(&self, query: &str) {
        if let Some(cover) = self.shaped() {
            cover.looked_up(query);
        }
    }

    /// Whether the news of the boxes cannot be had now ([`Cover::news_down`]): no box is to be read until they are,
    /// and [`Self::box_read`] refuses meanwhile.
    pub(crate) fn box_news_down(&self) -> bool {
        self.shaped().is_some_and(|cover| cover.news_down())
    }

    /// Whether the server has had the news of the boxes, as this session's cover traffic knows ([`Cover::had_news`]).
    pub(crate) fn had_box_news(&self) -> bool {
        self.cover.as_ref().is_some_and(|cover| cover.had_news())
    }

    /// Whether a request would go out now instead of waiting for Tor.
    pub(crate) async fn reachable(&self) -> bool {
        self.transport.reachable(&self.base).await
    }

    /// Shares the session's [`ServerClock`] with its other clients.
    pub fn with_clock(mut self, clock: Arc<ServerClock>) -> Self {
        self.clock = clock;
        self
    }

    /// An unsigned `GET`, paying a `428` ([`ReadPow`]) and asking again on the same `isolation`, which must therefore
    /// be a path that lasts (never [`Isolation::Fresh`]).
    async fn get_paid(
        &self,
        route: &'static str,
        path: &str,
        max_body: usize,
        isolation: Isolation<'_>,
    ) -> Result<HttpResponse, TransportError> {
        debug_assert!(isolation != Isolation::Fresh, "a challenge goes back on the path it came from");
        let mut pow = ReadPow::new(route, self);
        loop {
            let response = self.transport.get(&self.base, path, &pow.headers(), max_body, isolation).await?;
            if !pow.paid(&response).await {
                return Ok(response);
            }
        }
    }

    /// [`Transport::post_octets`] (a removal: a box collected or deleted, a piece erased, a pack committed or
    /// deleted), paying a `428` like [`Self::get_paid`].
    async fn post_paid(
        &self,
        route: &'static str,
        path: &str,
        body: bytes::Bytes,
        isolation: Isolation<'_>,
    ) -> Result<HttpResponse, TransportError> {
        debug_assert!(isolation != Isolation::Fresh, "a challenge goes back on the path it came from");
        let mut pow = ReadPow::new(route, self);
        loop {
            let response = self
                .transport
                .post_octets_pow(&self.base, path, body.clone(), DELIVER_BODY_LIMIT, isolation, pow.header.as_ref())
                .await?;
            if !pow.paid(&response).await {
                return Ok(response);
            }
        }
    }

    /// The server's time for dating a mail, got without telling the server who asks: the time last
    /// heard on an anonymous request if it is recent, otherwise `GET /v1/time` on a Tor circuit of its own. Never
    /// on a mailbox's circuit: a lone `/v1/time` there, just before an anonymous delivery, told the server which
    /// mailbox was sending.
    pub async fn unlinked_time(&self) -> Result<u64, MailError> {
        if let Some(now) = self.clock.now() {
            return Ok(now);
        }
        let time = self.server_time(Isolation::Fresh).await?;
        self.clock.heard(time);
        Ok(time)
    }

    /// [`Self::unlinked_time`] asked now, whatever was heard before: the server found what was signed with that one
    /// out of date (a backpack's order, [`super::packs`]).
    pub(crate) async fn unlinked_time_again(&self) -> Result<u64, MailError> {
        let time = self.server_time(Isolation::Fresh).await?;
        self.clock.heard(time);
        Ok(time)
    }

    /// `GET /v1/time` (unsigned): server time, within the signable range. On `isolation`'s Tor circuit: a mailbox's
    /// own ([`mailbox_circuit`]) when it opens that mailbox's session.
    pub async fn server_time(&self, isolation: Isolation<'_>) -> Result<u64, MailError> {
        let response = self.transport.get(&self.base, TIME_PATH, &[], TIME_BODY_LIMIT, isolation).await?;
        let reply: TimeReply = serde_json::from_slice(&into_body(response)?).map_err(|_| MailError::Protocol)?;
        if reply.time <= MAX_TIMESTAMP { Ok(reply.time) } else { Err(MailError::Protocol) }
    }

    /// Returns once a request to the server would go out (Tor ready, or not needed): [`Transport::until_reachable`].
    pub(crate) async fn until_reachable(&self) {
        self.transport.until_reachable(&self.base).await;
    }

    /// The server's time and the length of its rounds (`GET /v1/time`, on a Tor circuit of its own); no length from a
    /// server that has none or does not say ([`super::cover`]).
    pub(crate) async fn server_rounds(&self) -> Result<(u64, Option<Duration>), MailError> {
        let response = self.transport.get(&self.base, TIME_PATH, &[], TIME_BODY_LIMIT, Isolation::Fresh).await?;
        let reply: TimeReply = serde_json::from_slice(&into_body(response)?).map_err(|_| MailError::Protocol)?;
        Ok((reply.time, reply.round.map(Duration::from_secs)))
    }

    /// `GET /v1/boxes/round/<n>`, unsigned, on a circuit of its own: every box of round `round`, of `length` seconds,
    /// the same bytes for whoever asks, and the time the server answered at. `None`: it has no file of that round.
    /// [`MailError::Protocol`]: what came is not that file; an answer that is no file at all (a `5xx`) says nothing of
    /// it, and is [`MailError::Busy`].
    pub(crate) async fn box_round(&self, round: u64, length: u64) -> Result<Option<(RoundFile, Option<u64>)>, MailError> {
        let own = self.transport.own_path();
        let path = format!("{BOX_ROUND_PATH}/{round}");
        let response = self.get_paid("box round", &path, box_news::ROUND_BODY_LIMIT, Isolation::Own(&own)).await?;
        let date = response.date;
        match into_body(response) {
            Ok(body) => RoundFile::parse(&body, round, length).map(|file| Some((file, date))).ok_or(MailError::Protocol),
            Err(MailError::NotFound) => Ok(None),
            Err(MailError::Protocol) => Err(MailError::Busy { retry_after: length }),
            Err(error) => Err(error),
        }
    }

    /// `GET /v1/boxes/news` (or `/<day>`), unsigned: a tranche of the news of the private boxes
    /// ([`super::box_news`]), each time on a Tor circuit of its own, the same bytes for whoever asks. `None`: the
    /// server has no news, or nothing of that day (`404`).
    pub(crate) async fn box_news(&self, day: Option<u64>) -> Result<Option<Tranche>, MailError> {
        self.box_news_on(day, None).await
    }

    /// [`Self::box_news`] on the circuit `on` (`None`: one of its own): the downloads of one look at the profile's
    /// devices, seconds apart, share one ([`Self::box_coverage_now`]).
    pub(crate) async fn box_news_on(&self, day: Option<u64>, on: Option<&OwnPath>) -> Result<Option<Tranche>, MailError> {
        let path = day.map_or_else(|| BOX_NEWS_PATH.to_owned(), |day| format!("{BOX_NEWS_PATH}/{day}"));
        let own = self.transport.own_path();
        let isolation = Isolation::Own(on.unwrap_or(&own));
        let response = self.get_paid("box news", &path, box_news::BODY_LIMIT, isolation).await?;
        match into_body(response) {
            Ok(body) => Tranche::parse(&body).map(Some).ok_or(MailError::Protocol),
            Err(MailError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The news of the boxes this session holds, back to `need` if the server's days allow ([`Cover::coverage`]).
    /// `None`: no cover traffic runs or the server has no news, and whoever reads asks box by box; or they could not
    /// be had this round ([`Self::box_news_down`]), and then nothing is read: [`Self::box_read`] refuses.
    pub(crate) async fn box_coverage(&self, need: u64) -> Option<Arc<Coverage>> {
        self.shaped()?.coverage(need).await
    }

    /// The news of the boxes already here ([`Cover::listed`]): never a request, nor a wait for one.
    pub(crate) fn boxes_listed(&self) -> Option<Arc<Coverage>> {
        self.shaped()?.listed()
    }

    /// [`Self::box_coverage`] with the recent tranche downloaded now, on the circuit `on`, and not at the cover
    /// traffic's next round ([`Cover::coverage_now`]): while the user looks at their devices.
    pub(crate) async fn box_coverage_now(&self, need: u64, on: &OwnPath) -> Option<Arc<Coverage>> {
        self.shaped()?.coverage_now(need, on).await
    }

    /// A circuit for the downloads of the news of one look at the profile's devices ([`Self::box_coverage_now`]).
    pub(crate) fn news_circuit(&self) -> OwnPath {
        self.transport.own_path()
    }

    /// `GET /v1/bulletin` (or `/full`), unsigned: the bulletin of news, each time on a Tor circuit of its own, so the
    /// server cannot tell that two downloads are the same reader's, nor tie one to a mailbox. `None`: the server has no
    /// bulletin (`404`: one older than it).
    pub async fn bulletin(&self, full: bool) -> Result<Option<Bulletin>, MailError> {
        self.bulletin_span(if full { bulletin::Span::Full } else { bulletin::Span::Recent }).await
    }

    /// [`MailboxClient::bulletin`], any [`bulletin::Span`]: `GET /v1/bulletin?from=<s>` for only what is new.
    pub async fn bulletin_span(&self, span: bulletin::Span) -> Result<Option<Bulletin>, MailError> {
        let path = match span {
            bulletin::Span::Recent => BULLETIN_PATH.to_owned(),
            bulletin::Span::Full => BULLETIN_FULL_PATH.to_owned(),
            bulletin::Span::From(from) => format!("{BULLETIN_PATH}?from={from}"),
        };
        let own = self.transport.own_path();
        let response = self.get_paid("bulletin", &path, bulletin::BODY_LIMIT, Isolation::Own(&own)).await?;
        // The same download for everybody, on a circuit of its own: its `Date` is a time nobody can tie to a mailbox.
        if let (200, Some(date)) = (response.status, response.date) {
            self.clock.heard(date);
        }
        match into_body(response) {
            Ok(body) => Bulletin::parse(&body).map(Some).ok_or(MailError::Protocol),
            Err(MailError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// `GET /v1/kem?<query>` (`KemGroup::query`), unsigned and with nothing that says who asks, on a Tor circuit of
    /// its own: the X-Wing keys the server has of a group of addresses. A `429` or anything unexpected is an error,
    /// to try again later.
    pub(crate) async fn kem_group(&self, query: &str) -> Result<KemGroupAnswer, MailError> {
        let path = format!("{KEM_PATH}?{query}");
        let own = self.transport.own_path();
        let response = self.get_paid("key group", &path, KEM_GROUP_BODY_LIMIT, Isolation::Own(&own)).await?;
        match response.status {
            200 => parse_kem_group(&response.body).map(KemGroupAnswer::Keys).ok_or(MailError::Protocol),
            413 => Ok(KemGroupAnswer::TooLarge),
            404 => Ok(KemGroupAnswer::NoService),
            _ => into_body(response).and(Err(MailError::Protocol)),
        }
    }

    /// `POST /v1/kem/<addrKey>`: hands in the X-Wing key of our address `addr_key`, unsigned (the registry already
    /// names the key by its hash, so a signature would protect nothing), on a Tor circuit of its own: the keys of
    /// two addresses never go on the same one.
    pub(crate) async fn kem_upload(&self, addr_key: &[u8; 32], key: Vec<u8>) -> Result<KemUpload, MailError> {
        let path = format!("{KEM_PATH}/{}", hex::encode(addr_key));
        let response =
            self.transport.post_octets(&self.base, &path, key, DELIVER_BODY_LIMIT, Isolation::Fresh).await?;
        match response.status {
            200 => Ok(KemUpload::Stored),
            404 if answer_says(&response, "unknown_address") => {
                Ok(KemUpload::UnknownAddress { retry_after: response.retry_after.unwrap_or(15) })
            }
            404 => Ok(KemUpload::NoService),
            409 if answer_says(&response, "key_mismatch") => Ok(KemUpload::Mismatch),
            400 if answer_says(&response, "key_unusable") => Ok(KemUpload::Unusable),
            _ => into_body(response).and(Err(MailError::Protocol)),
        }
    }

    /// `POST /v1/box/<addrKey>/deliver`: hands an envelope already sealed to the recipient's key to its box.
    /// Anonymous: no session, no signature and nothing else that says who sends ([`Transport::post_bytes`]), on a
    /// connection and a Tor circuit of its own. The answer is returned as is (`mail::send` reads it); a `429` is not
    /// waited out here.
    ///
    /// Proof of work (`crate::pow`): first `GET /v1/pow` on the delivery's own circuit (a server without it answers
    /// 404: nothing asked); if it asks, the work is done before sending, since a `428` to a large upload comes before
    /// the body is read and may be missed. A `428` all the same (the level went up meanwhile) is paid and the
    /// delivery sent again on the same circuit. Work this delivery cannot do comes back as a `429` with
    /// [`BUSY_RETRY_S`]: «rate-limited», retried later like any other.
    pub async fn deliver(&self, recipient: &[u8; 32], envelope: Vec<u8>) -> Result<HttpResponse, TransportError> {
        self.deliver_stamped(recipient, bytes::Bytes::from(envelope), None).await
    }

    /// [`Self::deliver`] with a send stamp (`crate::stamp`), if there is one, in its header. With a stamp the proof of
    /// work is not asked for first: a valid new stamp spares it. A server that wants it all the same (an older one,
    /// which ignores the stamp) answers `428`, and it is paid as above.
    pub async fn deliver_stamped(
        &self,
        recipient: &[u8; 32],
        envelope: bytes::Bytes,
        stamp: Option<&Stamp>,
    ) -> Result<HttpResponse, TransportError> {
        self.post_stamped(POW_PATH, &deliver_path(recipient), envelope, stamp.map(|stamp| (stamp, None))).await
    }

    /// An anonymous `POST` of `body` to `path` on a Tor circuit of its own, with the send stamp if there is one and
    /// the proof of work if the server asks for it: a delivery to a mailbox ([`Self::deliver_stamped`]) or the write
    /// of a private box ([`Self::box_write`]). Without a stamp the work is asked for first at `pow_path` and done
    /// before the body goes, so the body goes once: a `428` all the same (the level went up meanwhile) is paid and
    /// the body sent again.
    async fn post_stamped(
        &self,
        pow_path: &str,
        path: &str,
        envelope: bytes::Bytes,
        stamp: Option<(&Stamp, Option<&str>)>,
    ) -> Result<HttpResponse, TransportError> {
        let own = self.transport.own_path();
        let mut budget = PowBudget::default();
        let busy = || HttpResponse { status: 429, date: None, retry_after: Some(BUSY_RETRY_S), body: Vec::new() };
        let mut pow = match stamp {
            Some(_) => None,
            None => {
                let asked = self.transport.get(&self.base, pow_path, &[], POW_BODY_LIMIT, Isolation::Own(&own)).await;
                match asked {
                    // Anything else (404 from an older server, an error, an odd body): go without; the delivery will
                    // tell.
                    Ok(HttpResponse { status: 200, body, .. }) => match Challenge::from_query(&body) {
                        Ok(Some(challenge)) => match budget.pay(challenge).await {
                            Some(header) => Some(header),
                            None => return Ok(busy()),
                        },
                        Ok(None) | Err(()) => None,
                    },
                    Ok(_) | Err(_) => None,
                }
            }
        };
        loop {
            let response = self
                .transport
                .post_delivery(&self.base, path, envelope.clone(), DELIVER_BODY_LIMIT, &own, pow.as_ref(), stamp)
                .await?;
            if response.status != 428 {
                return Ok(response);
            }
            let Some(challenge) = Challenge::from_required(&response.body) else { return Ok(response) };
            match budget.pay(challenge).await {
                Some(header) => pow = Some(header),
                None => return Ok(busy()),
            }
        }
    }

    /// `POST /v1/boxes/<id>`: writes a private box (`crate::boxes`), anonymous like a delivery
    /// and through the same way in: the send stamp if there is one, the proof of work if asked. A stamp comes with
    /// its key's signature for this box (`crate::boxes::stamp_for`; the record must name that key).
    pub async fn box_write(
        &self,
        id: &[u8; 32],
        record: bytes::Bytes,
        stamp: Option<&Stamp>,
    ) -> Result<HttpResponse, TransportError> {
        let written = match self.shaped() {
            Some(cover) => cover.write(id, record, stamp).await,
            None => self.box_write_now(id, record, stamp).await,
        };
        // Diagnosis (how long a reply takes, in window.log): when a box went out. Nothing of its id.
        match &written {
            Ok(response) => log::info!("boxes: wrote a box (HTTP {})", response.status),
            Err(error) => log::info!("boxes: a box could not be written ({error})"),
        }
        written
    }

    /// [`Self::box_write`] at once, whatever the cover traffic.
    pub(crate) async fn box_write_now(
        &self,
        id: &[u8; 32],
        record: bytes::Bytes,
        stamp: Option<&Stamp>,
    ) -> Result<HttpResponse, TransportError> {
        let stamp_for = stamp.map(|stamp| hex::encode(crate::boxes::stamp_for(stamp.ephemeral(), id).1));
        let stamp = stamp.map(|stamp| (stamp, stamp_for.as_deref()));
        self.post_stamped(BOX_POW_PATH, &box_path(id, ""), record, stamp).await
    }

    /// `POST /v1/boxes/<id>/now`: [`Self::box_write_now`] for a box the server lets be read at once, not after its
    /// round (`apps/server/src/api/boxes.ts`): the steps of a pairing, with the user waiting in front of both devices,
    /// and the word that another installation is signed out.
    pub(crate) async fn box_write_readable_now(&self, id: &[u8; 32], record: bytes::Bytes) -> Result<HttpResponse, TransportError> {
        self.post_stamped(BOX_POW_PATH, &box_path(id, "/now"), record, None).await
    }

    /// `GET /v1/boxes/<id>`: the box's record, or that it is not there (yet, or any more) or gone (collected or
    /// deleted by its writer; the caller checks the proof that comes with it). On a circuit only the requests about this one box share: two boxes of a channel are
    /// never asked on the same one.
    pub async fn box_read(&self, id: &[u8; 32]) -> Result<BoxAnswer, MailError> {
        let answer = match self.shaped() {
            Some(cover) => cover.read(id).await,
            None => self.box_read_now(id).await,
        };
        // Diagnosis: when a written box was first read here (a box is written once). Nothing of its id.
        if let Ok(BoxAnswer::Record(record)) = &answer {
            log::info!("boxes: read a box with something in it ({} bytes)", record.len());
        }
        answer
    }

    /// [`Self::box_read`] at once, whatever the cover traffic.
    pub(crate) async fn box_read_now(&self, id: &[u8; 32]) -> Result<BoxAnswer, MailError> {
        let hex = hex::encode(id);
        let isolation = Isolation::Path("box", &hex);
        let response = self.get_paid("box", &box_path(id, ""), BOX_BODY_LIMIT, isolation).await?;
        match response.status {
            200 if response.body.len() == crate::boxes::RECORD_LENGTH => Ok(BoxAnswer::Record(response.body)),
            404 => Ok(BoxAnswer::Absent),
            410 => Ok(BoxAnswer::Gone(response.body)),
            _ => into_body(response).and(Err(MailError::Protocol)),
        }
    }

    /// Reads the box at `cap`'s position, which the news of the boxes list (`news`): from the file of its round, if it
    /// is one of the last, with no request; otherwise by the group the server put it in, asked for whole at a moment of
    /// its own, so that the request names no box ([`Cover::read_listed`]). Never by its id, whatever fails: an error is
    /// for the next round. `early`: whether a box listed before its round, which is in no group yet, is read by its id
    /// (only the profile's own channel while its user looks at their devices: the steps of a pairing); otherwise it
    /// waits for its round.
    pub(crate) async fn box_read_listed(
        &self,
        news: &Coverage,
        cap: &crate::boxes::ReadCap,
        early: bool,
    ) -> Result<BoxAnswer, MailError> {
        match self.shaped() {
            Some(cover) => cover.read_listed(news, cap, early).await,
            // The cover traffic stopped since the news were had (the session locks): nothing is asked.
            None => Err(MailError::Busy { retry_after: 1 }),
        }
    }

    /// [`Self::box_read_listed`] at once, whatever the cover traffic, and a box listed before its round by its id:
    /// for the profile's own channel while its user looks at their devices or pairs one.
    pub(crate) async fn box_read_listed_now(&self, news: &Coverage, cap: &crate::boxes::ReadCap) -> Result<BoxAnswer, MailError> {
        let id = cap.box_id();
        if let Some(found) = self.shaped().and_then(|cover| cover.kept(cap)) {
            return Ok(found.into());
        }
        match news.place(&id) {
            None => Ok(BoxAnswer::Absent),
            Some(box_news::Place::Early) => self.box_read_now(&id).await,
            Some(box_news::Place::Group(group)) => Ok(cap.find_in(&self.box_group_now(group).await?).into()),
        }
    }

    /// `GET /v1/boxes/group/<n>`, unsigned, on a circuit of its own: the group `group` of boxes, whole, the same
    /// length whatever it holds. What it holds for a box only that box's id opens (`crate::boxes::ReadCap::find_in`).
    pub(crate) async fn box_group_now(&self, group: u32) -> Result<crate::boxes::Group, MailError> {
        let own = self.transport.own_path();
        let path = format!("{BOX_GROUP_PATH}/{group}");
        let response = self.get_paid("box group", &path, crate::boxes::GROUP_LENGTH, Isolation::Own(&own)).await?;
        crate::boxes::Group::parse(&into_body(response)?).ok_or(MailError::Protocol)
    }

    /// `POST /v1/boxes/<id>/collect`: tells the server this reader has the box, with the box's collect secret.
    /// `true` once there is nothing more to tell (deleted now, or already gone or expired).
    pub async fn box_collect(&self, id: &[u8; 32], secret: &[u8; 32]) -> Result<bool, MailError> {
        if let Some(cover) = self.shaped() {
            return cover.collect(id, secret).await;
        }
        self.box_collect_now(id, secret).await
    }

    /// [`Self::box_collect`] at once, whatever the cover traffic.
    pub(crate) async fn box_collect_now(&self, id: &[u8; 32], secret: &[u8; 32]) -> Result<bool, MailError> {
        self.box_remove(id, "/collect", secret.to_vec()).await
    }

    /// `GET /v1/lists/<id>`: the profile's sealed list of conversations ([`super::conversations`]), `None` if there
    /// is none. On a circuit of its own.
    pub(crate) async fn list_read(&self, id: &[u8; 32]) -> Result<Option<Vec<u8>>, MailError> {
        let own = self.transport.own_path();
        let limit = super::conversations::RECORD_LENGTH;
        let response = self.get_paid("list", &conversation_list_path(id), limit, Isolation::Own(&own)).await?;
        match response.status {
            200 if response.body.len() == limit => Ok(Some(response.body)),
            404 => Ok(None),
            _ => into_body(response).and(Err(MailError::Protocol)),
        }
    }

    /// `POST /v1/lists/<id>`: puts the list in place of the one before it, with the proof of work, asked for first
    /// where the boxes ask theirs (the same service and level): the 64 KiB go once.
    pub(crate) async fn list_write(&self, id: &[u8; 32], record: Vec<u8>) -> Result<HttpResponse, TransportError> {
        self.post_stamped(BOX_POW_PATH, &conversation_list_path(id), bytes::Bytes::from(record), None).await
    }

    /// A circuit for the chunks of one backpack ([`super::packs`]).
    pub(crate) fn pack_circuit(&self) -> OwnPath {
        self.transport.own_path()
    }

    /// `GET /v1/packs/<id>`: which packs the server has of this profile, and what it misses of one half sent.
    pub(crate) async fn pack_state(&self, id: &[u8; 32]) -> Result<HttpResponse, TransportError> {
        let own = self.transport.own_path();
        let path = format!("/v1/packs/{}", hex::encode(id));
        self.get_paid("pack state", &path, LIST_BODY_LIMIT, Isolation::Own(&own)).await
    }

    /// `POST /v1/packs/<id>/begin`, `/commit` or `/delete`, signed by its caller; the proof of work if asked (a
    /// `begin` always needs it: asked for first, where the boxes ask theirs).
    pub(crate) async fn pack_op(&self, id: &[u8; 32], op: PackOp, body: Vec<u8>) -> Result<HttpResponse, TransportError> {
        let path = format!("/v1/packs/{}/{}", hex::encode(id), op.name());
        if op == PackOp::Begin {
            return self.post_stamped(BOX_POW_PATH, &path, bytes::Bytes::from(body), None).await;
        }
        let own = self.transport.own_path();
        self.post_paid("pack", &path, bytes::Bytes::from(body), Isolation::Own(&own)).await
    }

    /// `POST /v1/packs/<id>/<upload>/<position>`: one chunk, with the proof of work if the server asks for it (it
    /// does not today).
    pub(crate) async fn pack_put(
        &self,
        circuit: &OwnPath,
        id: &[u8; 32],
        upload: &str,
        position: u32,
        chunk: bytes::Bytes,
    ) -> Result<HttpResponse, TransportError> {
        let path = format!("/v1/packs/{}/{upload}/{position}", hex::encode(id));
        self.post_paid("pack chunk", &path, chunk, Isolation::Own(circuit)).await
    }

    /// `GET /v1/packs/<id>/<upload>/<position>`: one chunk of the pack in place.
    pub(crate) async fn pack_get(
        &self,
        circuit: &OwnPath,
        id: &[u8; 32],
        upload: &str,
        position: u32,
    ) -> Result<HttpResponse, TransportError> {
        let path = format!("/v1/packs/{}/{upload}/{position}", hex::encode(id));
        self.get_paid("pack chunk", &path, crate::pack::CHUNK, Isolation::Own(circuit)).await
    }

    /// `POST /v1/parcels/<name>`: one piece of a parcel (`crate::parcel`), anonymous, on a Tor circuit of its own and
    /// with no send stamp: its mail spends one, on the box of its ticket. The proof of work is asked for first, on
    /// that circuit, so the piece is never sent to be told `428`. A server without the store answers that question
    /// with `404`, which is returned as it is, nothing sent. Whatever the cover traffic: a piece is not a box, and has
    /// no moment of the pace.
    pub(crate) async fn parcel_put(&self, name: &[u8; 32], piece: bytes::Bytes) -> Result<HttpResponse, TransportError> {
        let own = self.transport.own_path();
        let mut budget = PowBudget::default();
        let busy = || HttpResponse { status: 429, date: None, retry_after: Some(BUSY_RETRY_S), body: Vec::new() };
        let asked = self.transport.get(&self.base, PARCEL_POW_PATH, &[], POW_BODY_LIMIT, Isolation::Own(&own)).await?;
        if asked.status != 200 {
            return Ok(asked);
        }
        let mut pow = match Challenge::from_query(&asked.body) {
            Ok(Some(challenge)) => match budget.pay(challenge).await {
                Some(header) => Some(header),
                None => return Ok(busy()),
            },
            Ok(None) | Err(()) => None,
        };
        let path = parcel_path(name, "");
        loop {
            let response = self
                .transport
                .post_delivery(&self.base, &path, piece.clone(), DELIVER_BODY_LIMIT, &own, pow.as_ref(), None)
                .await?;
            if response.status != 428 {
                return Ok(response);
            }
            let Some(challenge) = Challenge::from_required(&response.body) else { return Ok(response) };
            match budget.pay(challenge).await {
                Some(header) => pow = Some(header),
                None => return Ok(busy()),
            }
        }
    }

    /// `GET /v1/parcels/<name>`: a piece of `size` bytes, or that it is not there (yet, or any more) or erased. On a
    /// circuit only the requests about this one piece share: two pieces of a parcel are never asked on the same one.
    pub(crate) async fn parcel_get(&self, name: &[u8; 32], size: usize) -> Result<PieceAnswer, MailError> {
        let hex = hex::encode(name);
        let response = self.get_paid("parcel", &parcel_path(name, ""), size, Isolation::Path("parcel", &hex)).await?;
        match response.status {
            200 => Ok(PieceAnswer::Piece(response.body)),
            404 => Ok(PieceAnswer::Absent),
            410 if crate::parcel::erased(name, &response.body) => Ok(PieceAnswer::Gone),
            // Gone on the server's word alone: as one that is not there, asked for again.
            410 => Ok(PieceAnswer::Absent),
            _ => into_body(response).and(Err(MailError::Protocol)),
        }
    }

    /// `POST /v1/parcels/<name>/erase`: erases a piece with the secret its name was made from. `true` once there is
    /// nothing more to ask (erased now, or already gone or expired).
    pub(crate) async fn parcel_erase(&self, name: &[u8; 32], secret: &[u8; 32]) -> Result<bool, MailError> {
        let hex = hex::encode(name);
        let (path, isolation) = (parcel_path(name, "/erase"), Isolation::Path("parcel", &hex));
        let response = self.post_paid("parcel erase", &path, bytes::Bytes::copy_from_slice(secret), isolation).await?;
        match response.status {
            200 | 404 | 410 => Ok(true),
            // Not this piece's secret: asking again would change nothing.
            403 => Ok(true),
            _ => into_body(response).map(|_| false),
        }
    }

    /// A fake write of the cover traffic ([`super::cover`]): the smallest envelope's length of random bytes to the
    /// sink (`apps/server/src/api/sink.ts`), as a delivery (`envelope`) or as a box write, on a Tor path of its own and
    /// done just like a real one. Unless it carries a (fake) stamp, the proof of work is asked for first where a real
    /// write of its kind asks it, the work is really done (as long a pause, by the same computer) and its header
    /// goes with the one `POST`: the sink does not check it, but a request without it would be shorter and sooner. A
    /// fake envelope begins as the real ones do (`crate::envelope::ENVELOPE_HEADER`): the sink reads it whole and
    /// answers as to a delivery only then.
    pub(crate) async fn cover_write(
        &self,
        envelope: bool,
        stamp: Option<(&str, Option<&str>)>,
    ) -> Result<HttpResponse, TransportError> {
        let own = self.transport.own_path();
        let mut pow = None;
        if stamp.is_none() {
            let pow_path = if envelope { POW_PATH } else { BOX_POW_PATH };
            let asked = self.transport.get(&self.base, pow_path, &[], POW_BODY_LIMIT, Isolation::Own(&own)).await;
            if let Ok(HttpResponse { status: 200, body, .. }) = asked
                && let Ok(Some(challenge)) = Challenge::from_query(&body)
            {
                // Work that cannot be done now: a real write would not go either.
                let Some(header) = PowBudget::quiet(crate::pow::SOLVE_BUDGET).pay(challenge).await else {
                    return Ok(HttpResponse { status: 429, date: None, retry_after: Some(BUSY_RETRY_S), body: Vec::new() });
                };
                pow = Some(header);
            }
        }
        let mut body = vec![0u8; crate::boxes::RECORD_LENGTH];
        crate::crypto::fill_random(&mut body);
        let sink = hex::encode([0u8; 32]);
        let path = if envelope {
            body[..crate::envelope::ENVELOPE_HEADER.len()].copy_from_slice(&crate::envelope::ENVELOPE_HEADER);
            format!("/v1/box/{sink}/deliver")
        } else {
            format!("/v1/boxes/{sink}")
        };
        let body = bytes::Bytes::from(body);
        self.transport.post_cover(&self.base, &path, body, DELIVER_BODY_LIMIT, &own, pow.as_ref(), stamp).await
    }

    /// `POST /v1/boxes/<id>/tombstone`: the writer deletes its box early, with its tombstone signature.
    pub async fn box_tombstone(&self, id: &[u8; 32], tombstone: &[u8; 64]) -> Result<bool, MailError> {
        self.box_remove(id, "/tombstone", tombstone.to_vec()).await
    }

    async fn box_remove(&self, id: &[u8; 32], what: &str, body: Vec<u8>) -> Result<bool, MailError> {
        let hex = hex::encode(id);
        let isolation = Isolation::Path("box", &hex);
        let response = self.post_paid("box removal", &box_path(id, what), bytes::Bytes::from(body), isolation).await?;
        match response.status {
            200 | 404 | 410 => Ok(true),
            // Not this box's secret or signature: asking again would change nothing.
            403 => Ok(true),
            _ => into_body(response).map(|_| false),
        }
    }

    /// Opens an address's session for this round (fetches its own server time).
    pub async fn open_session<'a>(
        &self,
        addr_key: &'a [u8; 32],
        auth_seed: &'a [u8; 32],
    ) -> Result<Session<'a>, MailError> {
        let circuit = hex::encode(addr_key);
        let clock = Clock::at(self.server_time(mailbox_circuit(&circuit)).await?);
        Ok(Session { addr_key, auth_seed, clock, last_request: None })
    }

    /// Messages after cursor `since`.
    pub async fn list(&self, session: &mut Session<'_>, since: u64) -> Result<MessagePage, MailError> {
        if since > MAX_CURSOR {
            return Err(MailError::Protocol);
        }
        let body = self.signed(session, Verb::Get, &list_path(session.addr_key, since), LIST_BODY_LIMIT).await?;
        parse_page(&body, since)
    }

    /// The encrypted envelope of a listed message; at most its bucket length.
    pub async fn download(&self, session: &mut Session<'_>, listed: &ListedMessage) -> Result<Vec<u8>, MailError> {
        if !is_message_id(&listed.id) {
            return Err(MailError::Protocol);
        }
        let path = message_path(session.addr_key, &listed.id);
        self.signed(session, Verb::Get, &path, listed.envelope_length()).await
    }

    /// `POST /v1/box/<addrKey>/flags`: tells the server which of this address's messages are read and which are not
    /// (at most [`MAX_READ_MARKS`] ids in all, none twice), so a restore shows them the same. Signed like the reads.
    pub async fn set_read(&self, session: &mut Session<'_>, read: &[String], unread: &[String]) -> Result<(), MailError> {
        let count = read.len() + unread.len();
        let distinct = read.iter().chain(unread).collect::<std::collections::HashSet<_>>().len() == count;
        if count == 0 || count > MAX_READ_MARKS || !distinct || !read.iter().chain(unread).all(|id| is_message_id(id)) {
            return Err(MailError::Protocol);
        }
        let path = read_marks_path(session.addr_key, read, unread);
        self.signed(session, Verb::Post, &path, READ_MARKS_BODY_LIMIT).await.map(drop)
    }

    /// `POST /v1/box/<addrKey>/delete`: the server deletes these messages of this address for good (1 to
    /// [`MAX_DELETES`] ids, none twice); ids it does not have are ignored. Signed like the reads. A server older than
    /// deletions answers `NotFound`.
    pub async fn delete(&self, session: &mut Session<'_>, ids: &[String]) -> Result<(), MailError> {
        let distinct = ids.iter().collect::<std::collections::HashSet<_>>().len() == ids.len();
        if ids.is_empty() || ids.len() > MAX_DELETES || !distinct || !ids.iter().all(|id| is_message_id(id)) {
            return Err(MailError::Protocol);
        }
        let path = delete_path(session.addr_key, ids);
        self.signed(session, Verb::Post, &path, READ_MARKS_BODY_LIMIT).await.map(drop)
    }

    /// `GET /v1/box/<addrKey>/drawer`: the ids of the drawer's tranches, in order. `NotFound` from a server without it.
    pub async fn drawer_list(&self, session: &mut Session<'_>) -> Result<Vec<String>, MailError> {
        let path = drawer_path(session.addr_key, "");
        let body = self.signed(session, Verb::Get, &path, DRAWER_LIST_LIMIT).await?;
        let reply: DrawerReply = serde_json::from_slice(&body).map_err(|_| MailError::Protocol)?;
        if reply.tranches.iter().all(|id| is_message_id(id)) { Ok(reply.tranches) } else { Err(MailError::Protocol) }
    }

    /// `GET /v1/box/<addrKey>/drawer/<id>`: tranche `id` and some of the ones after it, each with its id, sealed.
    /// `NotFound` if it is no longer there.
    pub async fn drawer_read(&self, session: &mut Session<'_>, id: &str) -> Result<Vec<(String, Vec<u8>)>, MailError> {
        const PIECE: usize = TRANCHE_ID_LENGTH + TRANCHE_LENGTH;
        if !is_message_id(id) {
            return Err(MailError::Protocol);
        }
        let path = drawer_path(session.addr_key, &format!("/{id}"));
        let body = self.signed(session, Verb::Get, &path, TRANCHES_PER_READ * PIECE).await?;
        let pieces: Vec<_> = body
            .chunks_exact(PIECE)
            .map(|piece| (hex::encode(&piece[..TRANCHE_ID_LENGTH]), piece[TRANCHE_ID_LENGTH..].to_vec()))
            .collect();
        let valid = body.len() % PIECE == 0 && pieces.first().is_some_and(|(first, _)| first == id);
        if valid { Ok(pieces) } else { Err(MailError::Protocol) }
    }

    /// `POST /v1/box/<addrKey>/drawer/taken`: everything in these tranches (1 to [`MAX_TAKEN`], none twice) is stored
    /// here, so the server deletes them. Ids it does not have are ignored.
    pub async fn drawer_taken(&self, session: &mut Session<'_>, ids: &[String]) -> Result<(), MailError> {
        if ids.is_empty() || ids.len() > MAX_TAKEN || !ids.iter().all(|id| is_message_id(id)) {
            return Err(MailError::Protocol);
        }
        let path = drawer_path(session.addr_key, &format!("/taken?ids={}", ids.concat()));
        self.signed(session, Verb::Post, &path, READ_MARKS_BODY_LIMIT).await.map(drop)
    }

    async fn signed(&self, session: &mut Session<'_>, verb: Verb, path: &str, limit: usize) -> Result<Vec<u8>, MailError> {
        let mut retries = 0;
        loop {
            match self.authorized(session, verb, path, limit).await {
                Err(MailError::Busy { retry_after }) if self.waits_for(retries, retry_after) => {
                    retries += 1;
                    tokio::time::sleep(Duration::from_secs(retry_after)).await;
                }
                other => return other,
            }
        }
    }

    fn waits_for(&self, retries: u32, retry_after: u64) -> bool {
        retries < self.config.busy_retries && Duration::from_secs(retry_after) <= self.config.busy_max_wait
    }

    /// Signed request; on `401`, a single retry with corrected time and a fresh nonce. A `428` (the server's cap of
    /// signed requests from everyone is full) is paid ([`ReadPow`]) and the request signed and sent again, on the
    /// mailbox's circuit like the first.
    async fn authorized(
        &self,
        session: &mut Session<'_>,
        verb: Verb,
        path: &str,
        limit: usize,
    ) -> Result<Vec<u8>, MailError> {
        let mut pow = ReadPow::new("mailbox", self);
        let mut corrected = false;
        loop {
            let response = self.send_signed(session, verb, path, limit, pow.header.as_ref()).await?;
            if response.status == 401 && !corrected {
                corrected = true;
                let time = match response.date.filter(|&date| date <= MAX_TIMESTAMP) {
                    Some(date) => date,
                    None => self.server_time(mailbox_circuit(&hex::encode(session.addr_key))).await?,
                };
                session.clock = Clock::at(time);
                continue;
            }
            if !pow.paid(&response).await {
                return into_body(response);
            }
        }
    }

    /// Waits as long as needed to respect the session's pace.
    async fn keep_pace(&self, session: &mut Session<'_>) {
        if let Some(last) = session.last_request {
            let gap = random_between(self.config.pace, self.config.pace + self.config.pace_jitter);
            tokio::time::sleep_until((last + gap).into()).await;
        }
        session.last_request = Some(Instant::now());
    }

    async fn send_signed(
        &self,
        session: &mut Session<'_>,
        verb: Verb,
        path: &str,
        limit: usize,
        pow: Option<&PowHeader>,
    ) -> Result<HttpResponse, MailError> {
        self.keep_pace(session).await;
        let circuit = hex::encode(session.addr_key);
        let session = &*session;
        // Signed for the host the request goes to (the onion address, or the clearnet name without Tor), once the
        // route is known.
        let sign = |host: &str| {
            let request = MailboxRequest {
                host,
                version: API_VERSION,
                method: verb.method(),
                path,
                addr_key: *session.addr_key,
                timestamp: session.clock.now(),
                nonce: random_bytes(),
            };
            let auth = sign_request(session.auth_seed, &request).map_err(|_| MailError::Protocol)?;
            let mut headers = auth.pairs().map(|(name, value)| (name, value.to_owned())).to_vec();
            headers.extend(pow.map(|pow| (POW_HEADER, pow.as_str().to_owned())));
            Ok(headers)
        };
        let circuit = mailbox_circuit(&circuit);
        match verb {
            Verb::Get => self.transport.get_signed(&self.base, path, sign, limit, circuit).await,
            Verb::Post => self.transport.post_signed(&self.base, path, sign, limit, circuit).await,
        }
    }
}

#[cfg(test)]
mod tests;
