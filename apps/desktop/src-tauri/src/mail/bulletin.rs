//! The server's bulletin of news (the server's side is `apps/server/src/mailbox/bulletin.ts`).
//!
//! Asking each mailbox "anything new?" every few seconds shows the server, per mailbox, when its owner is connected;
//! mailboxes that come and go together belong to one person. Instead the app downloads one list, unsigned and the
//! same for everybody ([`super::client::MailboxClient::bulletin`], each time on a Tor circuit of its own), and only
//! reads a mailbox whose tag is in it, at that mailbox's own random moment ([`super::schedule`]).
//!
//! - Each mailbox has a **tag key** only its owner and the server know; the owner gets it in its signed listing
//!   ([`TagKey`]) and keeps it (`store::bulletin`).
//! - A message stored in minute `m` (Unix minutes, by the server's clock) puts [`tag`]`(key, m)` in the bulletin. The
//!   server never stores a message under a minute that is over, so once the bulletin's own time (`now`) is past a
//!   minute, that minute's tags are all there.
//! - [`Watch`] reads each bulletin for each mailbox: which minutes have a tag that is not settled yet. A mailbox's
//!   minutes are settled up to the server minute at which a fetch of it started, if that fetch got everything
//!   ([`Watch::settled`]); a minute that is over and has no tag is settled too. That minute is kept in the store, so
//!   the next opening only looks at what came since.
//!
//! - Once the loop has read a bulletin, the next ones bring only what is new ([`Span::From`]): the tags from
//!   the last whole 5 minutes before what it read ([`Watch::fresh_from`]), not the 2 hours again. With 10,000 tags in
//!   2 hours that is some 10 MB a day instead of 350. A mailbox that needs more (one added meanwhile) gets the short
//!   one, and the full one after it, as before.
//!
//! - The operator's notice «use the mailboxes for now» comes at its end, when there is one ([`super::detour`], which
//!   checks it): the same bytes for everybody, like the rest.
//!
//! The server time used here is the bulletin's `now` plus the time gone by since it was received, so it is never
//! ahead of the server's own.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use super::detour::{NOTICE_LENGTH, RawNotice};

pub const TAG_LENGTH: usize = 8;
const MAGIC: &[u8; 4] = b"NMB1";
const HEADER_LENGTH: usize = 32;
const TAG_LABEL: &[u8] = b"nightmail/bulletin/tag/v1";
/// Largest bulletin accepted: the server keeps at most 2,000,000 tags (16 MB).
pub const BODY_LIMIT: usize = 17 << 20;
/// Largest signable timestamp (README §2.2).
const MAX_TIMESTAMP: u64 = (1 << 53) - 1;
/// A bulletin never goes further back than this (the server's is 7 days).
const MAX_SPAN_S: u64 = 32 * 24 * 3600;
/// A collection waits until this long after its minute is over.
const AFTER_MINUTE: Duration = Duration::from_secs(1);
/// A bulletin «only from» ([`Span::From`]) starts at a whole multiple of this many seconds (the server's
/// `FROM_STEP_S`), so the apps online at one time all ask for the same one or two moments.
pub const FROM_STEP_S: u64 = 300;

/// Which bulletin to download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Span {
    /// The last 2 hours.
    Recent,
    /// The last 7 days.
    Full,
    /// Only from this moment on (Unix seconds, a whole [`FROM_STEP_S`]): what is new since the last one read.
    From(u64),
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// HMAC-SHA256 (RFC 2104) with a 32-byte key.
fn hmac_sha256(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let (mut inner, mut outer) = ([0x36u8; 64], [0x5cu8; 64]);
    for (i, byte) in key.iter().enumerate() {
        inner[i] ^= byte;
        outer[i] ^= byte;
    }
    let mut message: Vec<&[u8]> = vec![&inner];
    message.extend_from_slice(parts);
    let digest = sha256(&message);
    sha256(&[&outer, &digest])
}

/// The tag of the mailbox with that key for `minute` (Unix minutes).
pub fn tag(key: &[u8; 32], minute: u64) -> [u8; TAG_LENGTH] {
    let mac = hmac_sha256(key, &[TAG_LABEL, &minute.to_be_bytes()]);
    let mut tag = [0; TAG_LENGTH];
    tag.copy_from_slice(&mac[..TAG_LENGTH]);
    tag
}

/// A mailbox's tag key as its signed listing carries it (`bulletin: {id, key}`, both in hex).
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct TagKey {
    id: String,
    key: String,
}

impl TagKey {
    /// The id of the server secret (8 bytes) and the key (32 bytes); `None` if either is not that.
    pub fn decode(&self) -> Option<([u8; 8], [u8; 32])> {
        let (mut id, mut key) = ([0; 8], [0; 32]);
        hex::decode_to_slice(&self.id, &mut id).ok()?;
        hex::decode_to_slice(&self.key, &mut key).ok()?;
        Some((id, key))
    }

    #[cfg(test)]
    pub(crate) fn new(id: &[u8; 8], key: &[u8; 32]) -> Self {
        Self { id: hex::encode(id), key: hex::encode(key) }
    }
}

/// The key stays out of the logs.
impl std::fmt::Debug for TagKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TagKey")
    }
}

/// One download of the bulletin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bulletin {
    /// Names the server secret the tags come from.
    pub id: [u8; 8],
    /// The server's time when it built it (Unix seconds).
    pub now: u64,
    /// It holds every tag of this moment's minute and later ones (Unix seconds, a whole minute).
    pub from: u64,
    tags: HashSet<[u8; TAG_LENGTH]>,
    /// The operator's notice as it came, not checked ([`super::detour::Detour::heard`]).
    pub detour: Option<RawNotice>,
}

impl Bulletin {
    /// `"NMB1" ‖ id (8) ‖ now (8) ‖ from (8) ‖ count (4) ‖ count × tag (8)`, numbers big-endian, and after them nothing
    /// or one notice of the operator's ([`NOTICE_LENGTH`]); `None` if `body` is not exactly that, or its times make no
    /// sense.
    pub fn parse(body: &[u8]) -> Option<Self> {
        let (header, tags) = body.split_at_checked(HEADER_LENGTH)?;
        if &header[..4] != MAGIC {
            return None;
        }
        let id: [u8; 8] = header[4..12].try_into().ok()?;
        let now = u64::from_be_bytes(header[12..20].try_into().ok()?);
        let from = u64::from_be_bytes(header[20..28].try_into().ok()?);
        let count = u32::from_be_bytes(header[28..32].try_into().ok()?) as usize;
        let times_ok = now <= MAX_TIMESTAMP && from <= now && now - from <= MAX_SPAN_S && from % 60 == 0;
        if !times_ok {
            return None;
        }
        let (tags, rest) = tags.split_at_checked(count.checked_mul(TAG_LENGTH)?)?;
        let detour = match rest.len() {
            0 => None,
            NOTICE_LENGTH => Some(rest.try_into().ok()?),
            _ => return None,
        };
        let tags = tags.chunks_exact(TAG_LENGTH).filter_map(|tag| tag.try_into().ok()).collect();
        Some(Self { id, now, from, tags, detour })
    }

    /// Whether the mailbox with that key got mail in `minute`.
    pub fn has(&self, key: &[u8; 32], minute: u64) -> bool {
        self.tags.contains(&tag(key, minute))
    }

    #[cfg(test)]
    pub(crate) fn of(id: [u8; 8], now: u64, from: u64, tags: &[[u8; TAG_LENGTH]]) -> Self {
        Self { id, now, from, tags: tags.iter().copied().collect(), detour: None }
    }

    /// Tests: the bytes the server would send.
    #[cfg(test)]
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut tags: Vec<_> = self.tags.iter().copied().collect();
        tags.sort_unstable();
        let mut body = MAGIC.to_vec();
        body.extend_from_slice(&self.id);
        body.extend_from_slice(&self.now.to_be_bytes());
        body.extend_from_slice(&self.from.to_be_bytes());
        body.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        tags.iter().for_each(|tag| body.extend_from_slice(tag));
        body.extend(self.detour.iter().flatten());
        body
    }
}

/// A bulletin's server time, tied to when it was received.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    pub id: [u8; 8],
    now: u64,
    at: Instant,
}

impl Anchor {
    /// The server minute at `at`, or an earlier one: never a later one.
    pub fn minute_at(&self, at: Instant) -> u64 {
        let seconds = match at.checked_duration_since(self.at) {
            Some(after) => self.now.saturating_add(after.as_secs()),
            // Whole seconds, rounded away from the bulletin's time.
            None => self.now.saturating_sub((self.at - at).as_secs().saturating_add(1)),
        };
        seconds / 60
    }
}

/// What a bulletin says of one mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// This short bulletin does not reach back to where this mailbox was left: the full one is needed.
    NeedsFull,
    /// Nothing new. `checked`: every minute before it is settled (to keep in the store).
    Quiet { checked: u64 },
    /// Mail to collect, not before `ready_in` from the bulletin's arrival (its minute must be over first, or the fetch
    /// could come before a second message of the same minute, whose tag is the same).
    News { ready_in: Duration },
}

#[derive(Default)]
struct Seen {
    /// Minutes before this one were looked at in some bulletin of this loop.
    scanned: Option<u64>,
    /// Minutes with news not settled yet.
    news: BTreeSet<u64>,
}

#[derive(Default)]
struct Inner {
    last: Option<Anchor>,
    boxes: HashMap<[u8; 32], Seen>,
}

/// What one mail loop has read in the bulletins (a new one at each opening and unlock).
#[derive(Default)]
pub struct Watch {
    inner: Mutex<Inner>,
}

impl Watch {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The last bulletin read, to tell the server minute a fetch starts at ([`Watch::settled`]).
    pub fn anchor(&self) -> Option<Anchor> {
        self.lock().last
    }

    /// The moment a bulletin «only from» ([`Span::From`]) can start at, asked at `at`: the last whole step before
    /// the minute the last bulletin read reached, which every mailbox it was read for has looked at. `None` before
    /// any bulletin, and when that step is not one of the last two by the server's clock: an app back after a while
    /// asks for the short one, like everybody else does at an opening, so its request does not say how long ago it
    /// read the one before.
    pub fn fresh_from(&self, at: Instant) -> Option<u64> {
        let last = self.lock().last?;
        let from = last.now / FROM_STEP_S * FROM_STEP_S;
        let now = last.minute_at(at).saturating_mul(60).max(last.now);
        let latest = now / FROM_STEP_S * FROM_STEP_S;
        (from.saturating_add(FROM_STEP_S) >= latest).then_some(from)
    }

    /// `bulletin` arrived at `at`.
    pub fn read(&self, bulletin: &Bulletin, at: Instant) {
        self.lock().last = Some(Anchor { id: bulletin.id, now: bulletin.now, at });
    }

    /// What `bulletin` (the `full` one or the short one) says of the mailbox `addr_key`, whose key is `key` and whose
    /// minutes are settled up to `checked` (from the store).
    pub fn look(&self, addr_key: [u8; 32], key: &[u8; 32], checked: Option<u64>, bulletin: &Bulletin, full: bool) -> Look {
        let (first, open) = (bulletin.from / 60, bulletin.now / 60);
        let mut inner = self.lock();
        let seen = inner.boxes.entry(addr_key).or_default();
        let mut start = seen.scanned.unwrap_or(0).max(checked.unwrap_or(0));
        if start < first {
            if !full {
                return Look::NeedsFull;
            }
            // What happened between `start` and the bulletin's first minute is not known: fetched to find out.
            seen.news.insert(start);
            start = first;
        }
        // The open minute is looked at again next time: it may still get its tag.
        seen.news.extend((start..=open).filter(|minute| bulletin.has(key, *minute)));
        seen.scanned = Some(seen.scanned.unwrap_or(0).max(open));
        match seen.news.last() {
            None => Look::Quiet { checked: open.max(checked.unwrap_or(0)) },
            Some(latest) => {
                let over = latest.saturating_add(1).saturating_mul(60);
                let ready_in = match over.checked_sub(bulletin.now) {
                    Some(left) if *latest >= first => Duration::from_secs(left) + AFTER_MINUTE,
                    _ => Duration::ZERO,
                };
                Look::News { ready_in }
            }
        }
    }

    /// A fetch of `addr_key` that started at `started`, `anchor` being the last bulletin read by then, got everything
    /// the mailbox had. Returns the minute its news are settled up to (to keep in the store).
    pub fn settled(&self, addr_key: [u8; 32], anchor: Anchor, started: Instant) -> u64 {
        let minute = anchor.minute_at(started);
        if let Some(seen) = self.lock().boxes.get_mut(&addr_key) {
            seen.news.retain(|news| *news >= minute);
        }
        minute
    }

    /// `addr_key` no longer follows this bulletin (its key is of another secret now): what was read of it is dropped.
    pub fn forget(&self, addr_key: &[u8; 32]) {
        self.lock().boxes.remove(addr_key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: [u8; 8] = [7; 8];
    const KEY: [u8; 32] = [3; 32];
    const A: [u8; 32] = [1; 32];
    /// A whole minute.
    const T0: u64 = 1_794_873_600;
    const M0: u64 = T0 / 60;

    fn bulletin(now: u64, from: u64, minutes: &[u64]) -> Bulletin {
        let tags: Vec<_> = minutes.iter().map(|m| tag(&KEY, *m)).collect();
        Bulletin::of(ID, now, from, &tags)
    }

    #[test]
    fn the_tag_matches_the_servers() {
        // RFC 4231, test case 2 would need a 4-byte key; this HMAC only takes 32-byte ones, so the vector is the
        // server's own (Node's `createHmac`).
        assert_eq!(hex::encode(tag(&KEY, M0)), SERVER_TAG);
        assert_eq!(M0, 29_914_560);
        assert_ne!(tag(&KEY, M0), tag(&KEY, M0 + 1));
        assert_ne!(tag(&KEY, M0), tag(&[4; 32], M0));
    }

    /// `bulletinTag(Buffer.alloc(32, 3), 29914560).toString('hex')` on the server.
    const SERVER_TAG: &str = "1edb329a5a7e3dfa";

    #[test]
    fn a_bulletin_is_parsed_only_if_it_is_exactly_the_format() {
        let sent = bulletin(T0 + 90, T0 - 7200, &[M0, M0 + 1]);
        let body = sent.encode();
        assert_eq!(body.len(), 32 + 16);
        assert_eq!(Bulletin::parse(&body), Some(sent.clone()));
        assert!(sent.has(&KEY, M0) && sent.has(&KEY, M0 + 1) && !sent.has(&KEY, M0 + 2) && !sent.has(&[9; 32], M0));
        assert_eq!(Bulletin::parse(&body[..body.len() - 1]), None, "a tag cut short");
        assert_eq!(Bulletin::parse(&[body.clone(), vec![0; 8]].concat()), None, "more tags than it says");
        assert_eq!(Bulletin::parse(&body[..31]), None, "no header");
        let told = Bulletin { detour: Some([0xd5; NOTICE_LENGTH]), ..sent.clone() };
        assert_eq!(Bulletin::parse(&told.encode()), Some(told.clone()), "with the operator's notice after the tags");
        assert_eq!(Bulletin::parse(&told.encode()[..body.len() + 89]), None, "a notice cut short");
        assert_eq!(Bulletin::parse(&[told.encode(), vec![0]].concat()), None, "something after it");
        let mut other = body.clone();
        other[0] = b'X';
        assert_eq!(Bulletin::parse(&other), None, "another format");
        assert_eq!(Bulletin::parse(&bulletin(T0, T0 + 60, &[]).encode()), None, "from after now");
        assert_eq!(Bulletin::parse(&bulletin(T0, T0 - 30, &[]).encode()), None, "from not a whole minute");
        assert_eq!(Bulletin::parse(&bulletin(T0, T0 - 60 * 24 * 3600, &[]).encode()), None, "too far back");
        assert_eq!(Bulletin::parse(&bulletin(1 << 60, (1 << 60) - 64, &[]).encode()), None, "a time out of range");
        assert_eq!(Bulletin::parse(&bulletin(T0, T0, &[]).encode()).map(|b| b.now), Some(T0));
    }

    #[test]
    fn a_tag_key_is_8_and_32_bytes_in_hex_and_stays_out_of_debug() {
        let key = TagKey::new(&ID, &KEY);
        assert_eq!(key.decode(), Some((ID, KEY)));
        assert_eq!(format!("{key:?}"), "TagKey");
        let parsed: TagKey = serde_json::from_str(r#"{"id":"0707","key":"03"}"#).unwrap();
        assert_eq!(parsed.decode(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_new_settles_the_minutes_that_are_over() {
        let watch = Watch::default();
        let look = watch.look(A, &KEY, Some(M0 - 5), &bulletin(T0 + 30, T0 - 7200, &[]), false);
        assert_eq!(look, Look::Quiet { checked: M0 });
        // Never back.
        let look = watch.look(A, &KEY, Some(M0 + 9), &bulletin(T0 + 90, T0 - 7200, &[]), false);
        assert_eq!(look, Look::Quiet { checked: M0 + 9 });
    }

    #[tokio::test(start_paused = true)]
    async fn news_wait_until_their_minute_is_over_and_stay_until_a_fetch_settles_them() {
        let watch = Watch::default();
        // A tag in the open minute, seen 20 s into it: 40 s left, and a second more.
        let first = bulletin(T0 + 20, T0 - 7200, &[M0]);
        watch.read(&first, Instant::now());
        assert_eq!(watch.look(A, &KEY, Some(M0 - 1), &first, false), Look::News { ready_in: Duration::from_secs(41) });
        // Still news in the next bulletin, with its minute over: no wait.
        tokio::time::advance(Duration::from_secs(50)).await;
        let second = bulletin(T0 + 70, T0 - 7200, &[M0]);
        assert_eq!(watch.look(A, &KEY, Some(M0 - 1), &second, false), Look::News { ready_in: Duration::ZERO });
        // A fetch that started before the minute was over (by the first bulletin's clock) does not settle it.
        let anchor = watch.anchor().unwrap();
        assert_eq!(watch.settled(A, anchor, Instant::now() - Duration::from_secs(20)), M0);
        assert_eq!(watch.look(A, &KEY, Some(M0), &second, false), Look::News { ready_in: Duration::ZERO });
        // One that started after it does: 50 s after a bulletin that said T0 + 20 is minute M0 + 1.
        assert_eq!(watch.settled(A, anchor, Instant::now()), M0 + 1);
        assert_eq!(watch.look(A, &KEY, Some(M0 + 1), &second, false), Look::Quiet { checked: M0 + 1 });
        // The same tag again in a later bulletin is not news again.
        let third = bulletin(T0 + 200, T0 - 7200, &[M0]);
        assert_eq!(watch.look(A, &KEY, Some(M0 + 1), &third, false), Look::Quiet { checked: M0 + 3 });
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_message_in_a_later_minute_is_news_again() {
        let watch = Watch::default();
        let first = bulletin(T0 + 70, T0 - 7200, &[M0]);
        watch.read(&first, Instant::now());
        assert!(matches!(watch.look(A, &KEY, None, &first, true), Look::News { .. }));
        assert_eq!(watch.settled(A, watch.anchor().unwrap(), Instant::now()), M0 + 1);
        // The open minute (M0 + 1) was looked at with no tag; a message then arrives in it.
        let second = bulletin(T0 + 130, T0 - 7200, &[M0, M0 + 1]);
        assert_eq!(watch.look(A, &KEY, Some(M0 + 1), &second, false), Look::News { ready_in: Duration::ZERO });
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_bulletin_that_does_not_reach_back_asks_for_the_full_one_which_fetches_what_it_cannot_tell() {
        let watch = Watch::default();
        let day = 24 * 3600;
        // Left 3 days ago: the short one (2 hours) cannot tell.
        let short = bulletin(T0, T0 - 7200, &[]);
        assert_eq!(watch.look(A, &KEY, Some(M0 - 3 * 1440), &short, false), Look::NeedsFull);
        // The full one (7 days) can: nothing.
        let full = bulletin(T0, T0 - 7 * day, &[]);
        assert_eq!(watch.look(A, &KEY, Some(M0 - 3 * 1440), &full, true), Look::Quiet { checked: M0 });
        // From then on the short ones are enough.
        assert_eq!(watch.look(A, &KEY, Some(M0), &bulletin(T0 + 60, T0 - 7140, &[]), false), Look::Quiet { checked: M0 + 1 });
        // Left 10 days ago, or never looked at: not even the full one can tell, so it is fetched, at once.
        let b = [2; 32];
        assert_eq!(watch.look(b, &KEY, Some(M0 - 10 * 1440), &full, true), Look::News { ready_in: Duration::ZERO });
        let c = [5; 32];
        assert_eq!(watch.look(c, &KEY, None, &full, true), Look::News { ready_in: Duration::ZERO });
        // A fetch settles that too.
        watch.read(&full, Instant::now());
        assert_eq!(watch.settled(c, watch.anchor().unwrap(), Instant::now()), M0);
        assert_eq!(watch.look(c, &KEY, Some(M0), &bulletin(T0 + 60, T0 - 7140, &[]), false), Look::Quiet { checked: M0 + 1 });
    }

    #[tokio::test(start_paused = true)]
    async fn only_what_is_new_from_the_last_whole_step_and_the_short_one_after_a_while() {
        let watch = Watch::default();
        assert_eq!(watch.fresh_from(Instant::now()), None, "before any bulletin");
        // Read at T0 + 7 min 20 s: from T0 + 5 min, which every mailbox looked at has read past.
        let read = bulletin(T0 + 440, T0 - 7200, &[]);
        watch.read(&read, Instant::now());
        assert_eq!(watch.fresh_from(Instant::now()), Some(T0 + 300));
        assert_eq!(watch.look(A, &KEY, Some(M0), &read, false), Look::Quiet { checked: M0 + 7 });
        // A bulletin from there reaches back far enough for that mailbox.
        let fresh = bulletin(T0 + 460, T0 + 300, &[]);
        assert_eq!(watch.look(A, &KEY, Some(M0 + 7), &fresh, false), Look::Quiet { checked: M0 + 7 });
        // One that does not (a mailbox never looked at in this loop) asks for more.
        assert_eq!(watch.look([9; 32], &KEY, Some(M0 - 60), &fresh, false), Look::NeedsFull);
        // Still one of the last two steps 5 minutes on; not 10 minutes on: the short one then.
        tokio::time::advance(Duration::from_secs(300)).await;
        assert_eq!(watch.fresh_from(Instant::now()), Some(T0 + 300));
        tokio::time::advance(Duration::from_secs(300)).await;
        assert_eq!(watch.fresh_from(Instant::now()), None);
    }

    #[tokio::test(start_paused = true)]
    async fn the_servers_minute_is_never_taken_to_be_later_than_it_is() {
        let watch = Watch::default();
        let read = bulletin(T0 + 59, T0 - 7200, &[]);
        watch.read(&read, Instant::now());
        let anchor = watch.anchor().unwrap();
        assert_eq!(anchor.minute_at(Instant::now()), M0);
        assert_eq!(anchor.minute_at(Instant::now() + Duration::from_millis(999)), M0);
        assert_eq!(anchor.minute_at(Instant::now() + Duration::from_secs(1)), M0 + 1);
        // Before the bulletin arrived: that much earlier.
        tokio::time::advance(Duration::from_secs(700)).await;
        assert_eq!(anchor.minute_at(Instant::now() - Duration::from_secs(700 + 600)), M0 - 10);
    }
}
