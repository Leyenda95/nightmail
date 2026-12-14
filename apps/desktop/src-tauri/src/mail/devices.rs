//! The profile's own channel (behind the experimental setting «Casilleros privados», like
//! `super::channels`): the installations of one profile tell each other what they do, through private boxes
//! (`crate::boxes`) only they can find, with SDS (`crate::sds`) to know what is missing.
//!
//! **The channel.** Its seed is `H(seed, "devices")` (`KeyManager::devices_seed`): only the profile's installations
//! can work it out. Each day (UTC, local clock) has its own channel, `WriteCap::from_seed(HKDF(devices seed, day))`:
//! the server cannot tell its boxes from any others, nor that two days belong together. Every installation holds the
//! write capability (they are all the same owner), so the channel has several writers: the server keeps a box written
//! once (`409 box_exists` for a second write), so whoever writes at a taken position reads what is there, takes it, and
//! writes at the next one. Boxes are never collected (several readers): they expire after the server's seven days.
//!
//! **What travels** ([`DeviceEvent`], several per message): that this installation exists and its bono lane
//! (`Hello`), the read marks and
//! deletions of received mail, the mails it sent (with their body, if they fit in one box) and the sent mails it
//! deleted. What another installation did is applied here as the server's read marks are: never told to the server
//! again. A mark for a mail not downloaded here yet waits for it. Marks are last-writer-wins by SDS's Lamport clock.
//!
//! **Reading.** At each round: today and yesterday from where this installation stopped, until a box is not there yet;
//! at the first round of a session, the last [`DevicesConfig::window_days`] days. A message whose causal history is
//! not all here is held back, and the missing one fetched at its retrieval hint (the box it was in). What another
//! installation away for more than seven days missed comes again: SDS sends again what an active installation has not
//! acknowledged ([`crate::sds::SdsConfig::resend_after`]).
//!
//! **Not covered:** mail
//! received through a conversation's boxes (the first installation that reads a box deletes it), long sent mails
//! (their copy comes through the mailbox as always), starred and archived, a timing of the writes that hides when the user
//! acts, and the use of the lane by the bono purchases.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use super::client::{BoxAnswer, MailboxClient, local_now};
use crate::boxes::{self, Partial, ReadCap, WriteCap};
use crate::crypto::random_bytes;
use crate::sds::{self, Hint, SdsConfig, SenderId};
use crate::store::{LocalStore, NewSentMessage, SentMessage, SentRecipient, StoreError};

const DAY: i64 = 24 * 3600;
const DAY_DOMAIN: &[u8] = b"nightmail/devices/day/v1";
/// The server's answer to a box written before.
const BOX_EXISTS: &str = "box_exists";

/// When the channel is read and how far back. Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DevicesConfig {
    /// A round at a random moment in this window after the last one.
    pub poll: (Duration, Duration),
    /// Most boxes read from one day in one round.
    pub max_reads: usize,
    /// Days read back at the first round of a session (the boxes are kept seven).
    pub window_days: u32,
    /// Taken positions skipped before a write gives up until the next round.
    pub max_conflicts: usize,
    /// A `Hello` again after this long (seconds), so the others keep this installation as active.
    pub hello_every: i64,
    /// A mark for a mail not here waits this long (seconds) for it.
    pub mark_wait: i64,
    pub sds: SdsConfig,
}

impl Default for DevicesConfig {
    fn default() -> Self {
        Self {
            poll: (Duration::from_secs(45), Duration::from_secs(90)),
            max_reads: 64,
            window_days: 7,
            max_conflicts: 16,
            hello_every: DAY,
            mark_wait: 7 * DAY,
            sds: SdsConfig::default(),
        }
    }
}

// ---------- What the installations tell each other ----------

/// A sent mail, as another installation stores it in «Sent».
#[derive(Clone, PartialEq, Eq)]
pub struct SentEvent {
    pub mail: NewSentMessage,
    /// The first recipient's `addrKey`.
    pub to_addr_key: Option<[u8; 32]>,
    /// The other recipients, in the order written.
    pub others: Vec<(String, Option<[u8; 32]>)>,
}

/// One thing an installation did.
#[derive(Clone, PartialEq, Eq)]
pub enum DeviceEvent {
    /// This installation exists, with its bono lane (0: none chosen yet).
    Hello { lane: u8 },
    /// A received mail (our mailbox `addr_key`, its id on the server) marked read or unread.
    Read { addr_key: [u8; 32], server_id: String, is_read: bool },
    /// A received mail deleted.
    Deleted { addr_key: [u8; 32], server_id: String },
    /// A mail sent.
    Sent(Box<SentEvent>),
    /// A sent mail deleted.
    SentDeleted { message_id: [u8; 16], addr_key: [u8; 32] },
}

/// Leaves what was done out of logs.
impl std::fmt::Debug for DeviceEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Hello { .. } => "Hello",
            Self::Read { .. } => "Read",
            Self::Deleted { .. } => "Deleted",
            Self::Sent(_) => "Sent",
            Self::SentDeleted { .. } => "SentDeleted",
        })
    }
}

const HELLO: u8 = 1;
const READ: u8 = 2;
const DELETED: u8 = 3;
const SENT: u8 = 4;
const SENT_DELETED: u8 = 5;

fn put_short(out: &mut Vec<u8>, text: &str) -> Option<()> {
    out.push(u8::try_from(text.len()).ok()?);
    out.extend_from_slice(text.as_bytes());
    Some(())
}

fn put_long(out: &mut Vec<u8>, text: &str) -> Option<()> {
    out.extend_from_slice(&u16::try_from(text.len()).ok()?.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    Some(())
}

fn put_key(out: &mut Vec<u8>, key: Option<&[u8; 32]>) {
    match key {
        Some(key) => {
            out.push(1);
            out.extend_from_slice(key);
        }
        None => out.push(0),
    }
}

/// Reads an event's fields one after the other.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn short(&mut self) -> Option<String> {
        let n = usize::from(self.byte()?);
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
    fn long(&mut self) -> Option<String> {
        let n = usize::from(u16::from_be_bytes(self.array()?));
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
    fn key(&mut self) -> Option<Option<[u8; 32]>> {
        match self.byte()? {
            0 => Some(None),
            1 => self.array().map(Some),
            _ => None,
        }
    }
}

impl DeviceEvent {
    /// Its bytes; `None` if a field is too long for the format (a server id of more than 255 bytes, a body of more
    /// than 65 535…).
    pub fn encode(&self) -> Option<Zeroizing<Vec<u8>>> {
        let mut out = Zeroizing::new(Vec::new());
        match self {
            Self::Hello { lane } => out.extend_from_slice(&[HELLO, *lane]),
            Self::Read { addr_key, server_id, is_read } => {
                out.push(READ);
                out.extend_from_slice(addr_key);
                put_short(&mut out, server_id)?;
                out.push(u8::from(*is_read));
            }
            Self::Deleted { addr_key, server_id } => {
                out.push(DELETED);
                out.extend_from_slice(addr_key);
                put_short(&mut out, server_id)?;
            }
            Self::Sent(sent) => {
                let m = &sent.mail;
                out.push(SENT);
                out.extend_from_slice(&m.message_id);
                out.extend_from_slice(&m.addr_key);
                put_short(&mut out, &m.from_addr)?;
                put_short(&mut out, &m.to_addr)?;
                put_long(&mut out, &m.subject)?;
                put_long(&mut out, &m.body)?;
                out.extend_from_slice(&m.sent_at.to_be_bytes());
                match &m.in_reply_to {
                    Some(id) => {
                        out.push(1);
                        out.extend_from_slice(id);
                    }
                    None => out.push(0),
                }
                put_key(&mut out, sent.to_addr_key.as_ref());
                out.push(u8::try_from(sent.others.len()).ok()?);
                for (address, key) in &sent.others {
                    put_short(&mut out, address)?;
                    put_key(&mut out, key.as_ref());
                }
            }
            Self::SentDeleted { message_id, addr_key } => {
                out.push(SENT_DELETED);
                out.extend_from_slice(message_id);
                out.extend_from_slice(addr_key);
            }
        }
        Some(out)
    }

    /// The events of a message's content, in order; `None` if any is not well formed (the whole message is dropped).
    pub fn decode_all(content: &[u8]) -> Option<Vec<Self>> {
        let mut r = Reader(content);
        let mut events = Vec::new();
        while !r.0.is_empty() {
            events.push(match r.byte()? {
                HELLO => Self::Hello { lane: r.byte()? },
                READ => {
                    let addr_key = r.array()?;
                    let server_id = r.short()?;
                    let is_read = match r.byte()? {
                        0 => false,
                        1 => true,
                        _ => return None,
                    };
                    Self::Read { addr_key, server_id, is_read }
                }
                DELETED => Self::Deleted { addr_key: r.array()?, server_id: r.short()? },
                SENT => {
                    let message_id = r.array()?;
                    let addr_key = r.array()?;
                    let (from_addr, to_addr) = (r.short()?, r.short()?);
                    let (subject, body) = (r.long()?, Zeroizing::new(r.long()?));
                    let sent_at = i64::from_be_bytes(r.array()?);
                    let in_reply_to = match r.byte()? {
                        0 => None,
                        1 => Some(r.array()?),
                        _ => return None,
                    };
                    let to_addr_key = r.key()?;
                    let count = r.byte()?;
                    let mut others = Vec::with_capacity(usize::from(count));
                    for _ in 0..count {
                        others.push((r.short()?, r.key()?));
                    }
                    let mail =
                        NewSentMessage { message_id, addr_key, from_addr, to_addr, subject, body, sent_at, in_reply_to };
                    Self::Sent(Box::new(SentEvent { mail, to_addr_key, others }))
                }
                SENT_DELETED => Self::SentDeleted { message_id: r.array()?, addr_key: r.array()? },
                _ => return None,
            });
        }
        Some(events)
    }

    /// The event of a mail of ours in «Sent».
    pub fn sent(message: &SentMessage, recipients: &[SentRecipient]) -> Self {
        let s = &message.summary;
        let first = recipients.iter().find(|r| r.position == 0);
        let mail = NewSentMessage {
            message_id: s.message_id,
            addr_key: s.addr_key,
            from_addr: s.from_addr.clone(),
            to_addr: s.to_addr.clone(),
            subject: s.subject.clone(),
            body: message.body.clone(),
            sent_at: s.sent_at,
            in_reply_to: s.in_reply_to,
        };
        let others = recipients.iter().filter(|r| r.position > 0).map(|r| (r.address.clone(), r.addr_key)).collect();
        Self::Sent(Box::new(SentEvent { mail, to_addr_key: first.and_then(|r| r.addr_key), others }))
    }
}

/// Room for events in one message: what one box carries, less SDS's own fields.
pub fn content_room() -> usize {
    boxes::room_in(1) - sds::OVERHEAD
}

// ---------- This installation's state ----------

/// Another installation, as this one knows it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct DevicePeer {
    pub lane: u8,
    pub last_seen: i64,
}

/// A mark for a mail not downloaded here yet.
#[derive(Clone, Serialize, Deserialize)]
struct WaitingMark {
    addr_key: [u8; 32],
    server_id: String,
    is_read: Option<bool>,
    deleted: bool,
    at: i64,
}

/// Kept in the store between rounds (`device_sync`, as JSON).
#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    sds: sds::State,
    /// The next box to read, per day.
    days: BTreeMap<u32, u32>,
    lane: u8,
    /// Other installations by id (hex).
    peers: BTreeMap<String, DevicePeer>,
    waiting: Vec<WaitingMark>,
    /// The Lamport clock and sender of the last mark taken for each mail (`addrKey` hex ‖ server id), and when.
    marks: BTreeMap<String, (u64, SenderId, i64)>,
    /// Sent mails dated from here on are told to the others (when the channel was first used: not the old ones).
    sent_since: i64,
    announced: Vec<[u8; 16]>,
    hello_at: i64,
}

impl Kept {
    fn new(now: i64) -> Self {
        Self {
            sds: sds::State::new(random_bytes()),
            days: BTreeMap::new(),
            lane: 0,
            peers: BTreeMap::new(),
            waiting: Vec::new(),
            marks: BTreeMap::new(),
            sent_since: now,
            announced: Vec::new(),
            hello_at: 0,
        }
    }
}

fn mark_key(addr_key: &[u8; 32], server_id: &str) -> String {
    format!("{}{server_id}", hex::encode(addr_key))
}

/// What a round did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Round {
    /// Boxes read.
    pub read: usize,
    /// Events of other installations applied here.
    pub applied: usize,
    /// Boxes written.
    pub written: usize,
    /// Positions found taken by another installation when writing.
    pub conflicts: usize,
}

/// The profile's own channel, for the open profile.
pub struct ProfileSync {
    store: Arc<LocalStore>,
    client: MailboxClient,
    seed: Zeroizing<[u8; 32]>,
    config: DevicesConfig,
    enabled: AtomicBool,
    /// One round at a time.
    busy: tokio::sync::Mutex<()>,
    /// The first round of the session reads further back.
    first_done: AtomicBool,
    /// Retrieval hints already tried in this session.
    tried: Mutex<HashSet<Hint>>,
    /// Tests: seconds added to the clock.
    skew: AtomicI64,
}

impl ProfileSync {
    pub fn new(
        store: Arc<LocalStore>,
        client: MailboxClient,
        seed: Zeroizing<[u8; 32]>,
        config: DevicesConfig,
        enabled: bool,
    ) -> Self {
        Self {
            store,
            client,
            seed,
            config,
            enabled: AtomicBool::new(enabled),
            busy: Default::default(),
            first_done: AtomicBool::new(false),
            tried: Default::default(),
            skew: AtomicI64::new(0),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::SeqCst);
    }

    pub fn config(&self) -> &DevicesConfig {
        &self.config
    }

    /// Tests: moves this installation's clock.
    #[cfg(test)]
    pub fn skew(&self, seconds: i64) {
        self.skew.fetch_add(seconds, Ordering::SeqCst);
    }

    fn now(&self) -> i64 {
        local_now().saturating_add(self.skew.load(Ordering::SeqCst))
    }

    fn today(&self) -> u32 {
        u32::try_from(self.now().div_euclid(DAY)).unwrap_or(0)
    }

    /// The write capability of `day`'s channel at position `index`.
    fn cap(&self, day: u32, index: u32) -> WriteCap {
        let mut seed = Zeroizing::new([0u8; 32]);
        let info = [DAY_DOMAIN, &day.to_be_bytes()[..]].concat();
        Hkdf::<Sha256>::new(None, self.seed.as_ref()).expand(&info, seed.as_mut()).expect("32 bytes");
        let mut cap = WriteCap::from_seed(&seed);
        for _ in 0..index {
            cap.advance();
        }
        cap
    }

    async fn load(&self) -> Result<Kept, StoreError> {
        let now = self.now();
        let bytes = self.store.with(|s| s.device_sync_state()).await?;
        Ok(bytes.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| Kept::new(now)))
    }

    /// Saves the state and forgets the queued events up to `taken` (they are in it now), in one transaction.
    async fn save(&self, kept: &Kept, taken: Option<i64>) -> Result<(), StoreError> {
        let bytes = Zeroizing::new(serde_json::to_vec(kept).map_err(|_| StoreError::Db)?);
        self.store.with(move |s| s.save_device_sync(&bytes, taken)).await
    }

    /// Queues what the user did here to received mail (`ids`): read or unread, deleted. Nothing with the setting off.
    pub async fn record_flags(&self, ids: Vec<i64>, is_read: Option<bool>, deleted: Option<bool>) {
        if !self.enabled() || (is_read.is_none() && deleted != Some(true)) {
            return;
        }
        let queued = self
            .store
            .with(move |s| {
                let mut events = Vec::new();
                for (addr_key, server_id) in s.message_keys(&ids)? {
                    if let Some(is_read) = is_read {
                        events.push(DeviceEvent::Read { addr_key, server_id: server_id.clone(), is_read });
                    }
                    if deleted == Some(true) {
                        events.push(DeviceEvent::Deleted { addr_key, server_id });
                    }
                }
                let bytes: Vec<Zeroizing<Vec<u8>>> = events.iter().filter_map(DeviceEvent::encode).collect();
                s.queue_device_events(&bytes)
            })
            .await;
        if queued.is_err() {
            log::warn!("devices: what was done here could not be queued for the other devices");
        }
    }

    /// Queues that a sent mail was deleted here. Nothing with the setting off.
    pub async fn record_sent_deleted(&self, message_id: [u8; 16], addr_key: [u8; 32]) {
        if !self.enabled() {
            return;
        }
        let Some(bytes) = (DeviceEvent::SentDeleted { message_id, addr_key }).encode() else { return };
        if self.store.with(move |s| s.queue_device_events(&[bytes])).await.is_err() {
            log::warn!("devices: what was done here could not be queued for the other devices");
        }
    }

    /// The other installations of the profile this one knows, by id (hex), and this one's lane.
    pub async fn peers(&self) -> Result<(u8, BTreeMap<String, DevicePeer>), StoreError> {
        let kept = self.load().await?;
        Ok((kept.lane, kept.peers))
    }

    /// Tests: our messages not yet acknowledged by every other installation.
    #[cfg(test)]
    pub async fn unacknowledged(&self) -> usize {
        self.load().await.map_or(0, |kept| kept.sds.unacknowledged())
    }

    /// One round: reads what the others wrote, applies it, and writes what this installation did (and what SDS says
    /// to write again, or to acknowledge). Nothing with the setting off.
    pub async fn round(&self) -> Round {
        let mut round = Round::default();
        if !self.enabled() {
            return round;
        }
        let _one = self.busy.lock().await;
        let Ok(mut kept) = self.load().await else { return round };
        let now = self.now();
        let today = self.today();
        let back = if self.first_done.swap(true, Ordering::SeqCst) { 1 } else { self.config.window_days };
        for day in today.saturating_sub(back)..=today {
            if self.read_day(&mut kept, day, &mut round).await.is_err() {
                log::warn!("devices: the profile's channel could not be read; tried again later");
                break;
            }
        }
        self.fetch_missing(&mut kept, &mut round).await;
        let late = kept.sds.release_due(now, &self.config.sds);
        self.apply(&mut kept, late, &mut round).await;
        self.retry_waiting(&mut kept, now).await;
        self.choose_lane(&mut kept);
        let taken = self.write(&mut kept, now, &mut round).await;
        kept.sds.prune(now, &self.config.sds);
        let oldest = today.saturating_sub(self.config.window_days + 1);
        kept.days.retain(|&day, _| day >= oldest);
        kept.marks.retain(|_, (_, _, at)| now.saturating_sub(*at) < self.config.sds.keep_log);
        kept.waiting.retain(|w| now.saturating_sub(w.at) < self.config.mark_wait);
        kept.peers.retain(|_, p| now.saturating_sub(p.last_seen) < self.config.sds.keep_log);
        if self.save(&kept, taken).await.is_err() {
            log::warn!("devices: the profile channel's state could not be kept");
        }
        round
    }

    /// Reads `day`'s boxes from where this installation stopped until one is not there yet.
    async fn read_day(&self, kept: &mut Kept, day: u32, round: &mut Round) -> Result<(), ()> {
        let mut index = kept.days.get(&day).copied().unwrap_or(0);
        let mut cap = self.cap(day, index).read_cap();
        for _ in 0..self.config.max_reads {
            match self.client.box_read(&cap.box_id()).await.map_err(|_| ())? {
                BoxAnswer::Absent => break,
                BoxAnswer::Gone => {}
                BoxAnswer::Record(record) => {
                    round.read += 1;
                    self.take(kept, &cap, &record, Hint { day, index }, round).await;
                }
            }
            index += 1;
            cap.advance();
            kept.days.insert(day, index);
        }
        Ok(())
    }

    /// A box of the channel read at `hint`: its message to SDS, and what that delivers applied.
    async fn take(&self, kept: &mut Kept, cap: &ReadCap, record: &[u8], hint: Hint, round: &mut Round) {
        // Not what an installation of ours wrote (changed on the way, or not a message): skipped.
        let Ok(opened) = cap.open(record) else { return };
        let Some(bytes) = Partial::default().push(&opened.plaintext, boxes::room_in(1)) else { return };
        let Ok(delivered) = kept.sds.receive(&bytes, Some(hint), self.now(), &self.config.sds) else { return };
        self.apply(kept, delivered, round).await;
    }

    /// Reads, once a session, the boxes where the messages pending ones wait for were.
    async fn fetch_missing(&self, kept: &mut Kept, round: &mut Round) {
        for (_, hint) in kept.sds.missing() {
            if !self.tried.lock().unwrap_or_else(|e| e.into_inner()).insert(hint) {
                continue;
            }
            let cap = self.cap(hint.day, hint.index).read_cap();
            if let Ok(BoxAnswer::Record(record)) = self.client.box_read(&cap.box_id()).await {
                round.read += 1;
                self.take(kept, &cap, &record, hint, round).await;
            }
        }
    }

    /// Applies what other installations did.
    async fn apply(&self, kept: &mut Kept, delivered: Vec<sds::Delivered>, round: &mut Round) {
        let now = self.now();
        for message in delivered {
            let Some(events) = DeviceEvent::decode_all(&message.content) else { continue };
            for event in events {
                let applied = match event {
                    DeviceEvent::Hello { lane } => {
                        let peer = DevicePeer { lane, last_seen: now };
                        kept.peers.insert(hex::encode(message.sender), peer);
                        Ok(true)
                    }
                    DeviceEvent::Read { addr_key, server_id, is_read } => {
                        self.mark(kept, (message.lamport, message.sender), addr_key, server_id, (Some(is_read), false)).await
                    }
                    DeviceEvent::Deleted { addr_key, server_id } => {
                        self.mark(kept, (message.lamport, message.sender), addr_key, server_id, (None, true)).await
                    }
                    DeviceEvent::Sent(sent) => {
                        let SentEvent { mail, to_addr_key, others } = *sent;
                        kept.announced.push(mail.message_id);
                        self.store.with(move |s| s.device_sent(&mail, to_addr_key.as_ref(), &others)).await
                    }
                    DeviceEvent::SentDeleted { message_id, addr_key } => {
                        self.store.with(move |s| s.device_sent_deleted(&message_id, &addr_key, now, now)).await
                    }
                };
                match applied {
                    Ok(true) => round.applied += 1,
                    Ok(false) => {}
                    Err(_) => log::warn!("devices: something another device did could not be applied here"),
                }
            }
        }
    }

    /// A read mark or a deletion from another installation, if newer than the last one taken for that mail.
    async fn mark(
        &self,
        kept: &mut Kept,
        (lamport, sender): (u64, SenderId),
        addr_key: [u8; 32],
        server_id: String,
        (is_read, deleted): (Option<bool>, bool),
    ) -> Result<bool, StoreError> {
        let now = self.now();
        let key = mark_key(&addr_key, &server_id);
        let newer = kept.marks.get(&key).is_none_or(|&(l, s, _)| (lamport, sender) > (l, s));
        // A deletion always counts: nothing undeletes from another installation.
        if !newer && !deleted {
            return Ok(false);
        }
        if newer {
            kept.marks.insert(key, (lamport, sender, now));
        }
        let sid = server_id.clone();
        let found = self.store.with(move |s| s.device_mark(&addr_key, &sid, is_read, deleted)).await?;
        if !found {
            kept.waiting.push(WaitingMark { addr_key, server_id, is_read, deleted, at: now });
        }
        Ok(found)
    }

    /// The marks for mails not here before: applied to those downloaded since.
    async fn retry_waiting(&self, kept: &mut Kept, now: i64) {
        let waiting = std::mem::take(&mut kept.waiting);
        for mark in waiting {
            let (addr_key, sid) = (mark.addr_key, mark.server_id.clone());
            let (is_read, deleted) = (mark.is_read, mark.deleted);
            match self.store.with(move |s| s.device_mark(&addr_key, &sid, is_read, deleted)).await {
                Ok(true) => {}
                _ if now.saturating_sub(mark.at) < self.config.mark_wait => kept.waiting.push(mark),
                _ => {}
            }
        }
    }

    /// A bono lane for this installation: one no other installation announced. Of two that chose the same, the
    /// one with the higher id chooses again (nothing uses the lane yet, so it can).
    fn choose_lane(&self, kept: &mut Kept) {
        let me = hex::encode(kept.sds.me());
        let clash = kept.peers.iter().any(|(id, p)| p.lane == kept.lane && *id < me);
        if kept.lane != 0 && !clash {
            return;
        }
        let taken: HashSet<u8> = kept.peers.values().map(|p| p.lane).collect();
        let free: Vec<u8> = (1..=255).filter(|lane| !taken.contains(lane)).collect();
        if free.is_empty() {
            return;
        }
        let pick = free[usize::try_from(super::random_below(free.len() as u64)).unwrap_or(0)];
        kept.lane = pick;
        // Told to the others at once.
        kept.hello_at = 0;
    }

    /// Writes what is due: messages SDS says to send again, then a `Hello` if due, the mails sent here and what was
    /// queued, packed in as few messages as fit, and a sync message if something received was not acknowledged.
    /// Returns the last queued event taken (forgotten from the queue when the state is saved).
    async fn write(&self, kept: &mut Kept, now: i64, round: &mut Round) -> Option<i64> {
        let mut published_any = false;
        for (id, bytes) in kept.sds.due(now, &self.config.sds) {
            match self.publish(kept, &bytes, round).await {
                Some(hint) => {
                    kept.sds.published(&id, hint, now);
                    published_any = true;
                }
                None => return None,
            }
        }
        let mut events: Vec<Zeroizing<Vec<u8>>> = Vec::new();
        if now.saturating_sub(kept.hello_at) >= self.config.hello_every {
            events.extend((DeviceEvent::Hello { lane: kept.lane }).encode());
            kept.hello_at = now;
        }
        let since = kept.sent_since;
        let sent = self.store.with(move |s| s.sent_since(since, 50)).await.unwrap_or_default();
        for (message, recipients) in sent {
            if kept.announced.contains(&message.summary.message_id) {
                continue;
            }
            kept.announced.push(message.summary.message_id);
            // Too long for a box: its copy comes through the mailbox as always.
            if let Some(bytes) = DeviceEvent::sent(&message, &recipients).encode().filter(|b| b.len() <= content_room()) {
                events.push(bytes);
            }
        }
        let excess = kept.announced.len().saturating_sub(1000);
        kept.announced.drain(..excess);
        let queued = self.store.with(|s| s.device_queue(200)).await.unwrap_or_default();
        let taken = queued.last().map(|(seq, _)| *seq);
        events.extend(queued.into_iter().map(|(_, bytes)| bytes).filter(|b| b.len() <= content_room()));
        let mut content = Zeroizing::new(Vec::new());
        let mut events = events.into_iter().peekable();
        while let Some(event) = events.next() {
            content.extend_from_slice(&event);
            let full = events.peek().is_none_or(|next| content.len() + next.len() > content_room());
            if full {
                self.note_own_marks(kept, &content);
                let message = kept.sds.create(&content, now, &self.config.sds);
                content = Zeroizing::new(Vec::new());
                // Not written now: SDS has it as not yet published, and it goes at the next round.
                if let Some(hint) = self.publish(kept, &message.encode(), round).await {
                    kept.sds.published(&message.id, hint, now);
                    published_any = true;
                }
            }
        }
        if kept.sds.owes_ack() && !published_any {
            let sync = kept.sds.create(&[], now, &self.config.sds);
            let _ = self.publish(kept, &sync.encode(), round).await;
        }
        taken
    }

    /// Our own marks in a message about to be created: an older one from another installation does not undo them.
    fn note_own_marks(&self, kept: &mut Kept, content: &[u8]) {
        let (lamport, me, now) = (kept.sds.next_lamport(), kept.sds.me(), self.now());
        for event in DeviceEvent::decode_all(content).unwrap_or_default() {
            if let DeviceEvent::Read { addr_key, server_id, .. } | DeviceEvent::Deleted { addr_key, server_id } = event {
                kept.marks.insert(mark_key(&addr_key, &server_id), (lamport, me, now));
            }
        }
    }

    /// Writes one message in today's channel at the first free position: one taken by another installation is read
    /// (and taken) and the next one tried. Where it went, or `None` (not now).
    async fn publish(&self, kept: &mut Kept, bytes: &[u8], round: &mut Round) -> Option<Hint> {
        let pieces = boxes::split(bytes);
        let [piece] = pieces.as_slice() else { return None };
        let day = self.today();
        let mut index = kept.days.get(&day).copied().unwrap_or(0);
        let mut cap = self.cap(day, index);
        for _ in 0..self.config.max_conflicts {
            let sealed = cap.seal(&random_bytes(), piece).ok()?;
            let answer = self.client.box_write(&sealed.id, bytes::Bytes::from(sealed.record), None).await.ok()?;
            let exists = answer.status == 409
                && serde_json::from_slice::<serde_json::Value>(&answer.body).is_ok_and(|v| v["error"] == BOX_EXISTS);
            let hint = Hint { day, index };
            if answer.status == 200 {
                round.written += 1;
                kept.days.insert(day, index + 1);
                return Some(hint);
            }
            if !exists {
                return None;
            }
            // Taken: ours from an earlier try whose answer was lost, or another installation's.
            let read = cap.read_cap();
            if let Ok(BoxAnswer::Record(record)) = self.client.box_read(&sealed.id).await {
                if read.open(&record).is_ok_and(|opened| opened.plaintext.as_slice() == piece.as_slice()) {
                    kept.days.insert(day, index + 1);
                    return Some(hint);
                }
                round.read += 1;
                round.conflicts += 1;
                self.take(kept, &read, &record, hint, round).await;
            }
            index += 1;
            cap.advance();
            kept.days.insert(day, index);
        }
        None
    }
}

#[cfg(test)]
mod tests;
