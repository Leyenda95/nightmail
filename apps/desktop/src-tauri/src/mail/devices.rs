//! The profile's own channel (behind the experimental setting «Casilleros privados», like
//! `super::channels`): the installations of one profile tell each other what they do, through private boxes
//! (`crate::boxes`) only they can find, with SDS (`crate::sds`) to know what is missing.
//!
//! **The channel.** Its seed is `H(seed, "devices")` (`KeyManager::devices_seed`): only the profile's installations
//! can work it out. Each day (UTC, local clock) has its own channel, `WriteCap::from_seed(HKDF(devices seed, day))`:
//! the server cannot tell its boxes from any others, nor that two days belong together. Every installation holds the
//! write capability (they are all the same owner), so the channel has several writers: the server keeps a box written
//! once (`409 box_exists` for a second write), so whoever writes at a taken position reads what is there, takes it, and
//! writes at the next one. Boxes are never collected (several readers): they expire when the server's time for them is over.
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
//! installation away for more than [`DevicesConfig::window_days`] missed comes again: SDS sends again what an active installation has not
//! acknowledged ([`crate::sds::SdsConfig::resend_after`]).
//!
//! **Reading by the news of the boxes** (`super::box_news`; only while the cover traffic runs and the server
//! has them): each day of the channel keeps the server's time at which it had nothing left to read. A day whose mark
//! the news held reach back to asks nothing unless the tag of its next box is listed; any other day (a new one, the
//! first round after a long while) is read box by box as before and marked. The mark moves only when the day was read
//! to its end, and is kept with the rest of the round's state.
//!
//! **Conversations through private boxes** (`super::channels`): each installation tells the others which ones it has,
//! and each reads the mail in them by itself, receipts included. They tell each other which receipts they gave, so
//! that a mail gets one and not one per installation, and which mails they left in boxes.
//!
//! **What each one holds** (`crate::store::held`, behind its own setting, off unless set): each installation
//! tells the others which mail of the server it has stored and read back ([`DeviceEvent::Have`]). Once they all have
//! it, or a week after the first download, any of them asks the server to delete it ([`ProfileSync::delete_rule`],
//! which says when that can be known and when it cannot).
//!
//! **Not covered:** long sent mails
//! (their copy comes through the mailbox as always), a timing of the writes that hides when the user acts, and the
//! use of the lane by the bono purchases.

pub mod pairing;

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use self::pairing::{PairMessage, PairRole, PairWork, Pairing, Phase, Step};
use super::box_news::Coverage;
use super::client::{BoxAnswer, MailError, MailboxClient, local_now};
use crate::transport::HttpResponse;
use crate::boxes::{self, Partial, ReadCap, WriteCap};
use crate::crypto::random_bytes;
use crate::sds::{self, Hint, SdsConfig, SenderId};
use crate::store::{
    Boxed, Conversation, DeleteRule, LearnedFrom, LocalStore, NewSentMessage, SentMessage, SentRecipient, StoreError, Unit,
};

const DAY: i64 = 24 * 3600;
/// Mail leaves the server this long after its first download, whoever lacks it.
pub const HELD_WAIT: i64 = 7 * DAY;
/// An installation no longer heard, or taken off the list, still counts as one that may come back for this long after
/// it was last heard (what the server keeps a box): until then mail waits its week instead of going at once.
const GHOST_FOR: i64 = 67 * DAY;
/// Units told in one round, and in one event.
const HAVE_PER_ROUND: u32 = 256;
const HAVE_PER_EVENT: usize = 64;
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
    /// Days read back at the first round of a session (the server keeps the boxes longer).
    pub window_days: u32,
    /// Taken positions skipped before a write gives up until the next round.
    pub max_conflicts: usize,
    /// A `Hello` again after this long (seconds), so the others keep this installation as active.
    pub hello_every: i64,
    /// A mark for a mail not here waits this long (seconds) for it.
    pub mark_wait: i64,
    /// Between rounds while two devices are being paired, and once the history is on its way (it may take long).
    pub pair_poll: Duration,
    pub copy_poll: Duration,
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
            pair_poll: Duration::from_secs(3),
            copy_poll: Duration::from_secs(15),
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
    /// A conversation through private boxes (`super::channels`), or the channel its correspondent gave us.
    Conversation(Conversation),
    /// The name this installation is shown with in the others.
    Name(String),
    /// A correspondent has been told that those mails of its are here (`super::channels::receipts`).
    Given { addr_key: [u8; 32], peer_key: [u8; 32], ids: Vec<[u8; 16]> },
    /// A mail sent was left in its recipient's private boxes.
    Boxed(Boxed),
    /// The user took that installation off the list of their devices.
    Forgotten { id: SenderId },
    /// This installation holds, stored and read back, those units the server has for our address `addr_key`
    /// (`crate::store::held`: `kind` and the 16 bytes that name each).
    Have { kind: u8, addr_key: [u8; 32], ids: Vec<[u8; 16]> },
    /// A received mail starred or archived, or the opposite (`None`: left as it was).
    Flags { addr_key: [u8; 32], server_id: String, starred: Option<bool>, archived: Option<bool> },
    /// A step of a pairing ([`pairing`]).
    Pair(PairMessage),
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
            Self::Conversation(_) => "Conversation",
            Self::Name(_) => "Name",
            Self::Given { .. } => "Given",
            Self::Boxed(_) => "Boxed",
            Self::Forgotten { .. } => "Forgotten",
            Self::Have { .. } => "Have",
            Self::Flags { .. } => "Flags",
            Self::Pair(_) => "Pair",
        })
    }
}

const HELLO: u8 = 1;
const READ: u8 = 2;
const DELETED: u8 = 3;
const SENT: u8 = 4;
const SENT_DELETED: u8 = 5;
const CONVERSATION: u8 = 6;
const NAME: u8 = 7;
const FORGOTTEN: u8 = 8;
const PAIR: u8 = 9;
const GIVEN: u8 = 10;
const BOXED: u8 = 11;
/// Kinds an installation from before them does not know: it drops the whole message they come in, so they go in
/// messages of their own.
const HAVE: u8 = 12;
const FLAGS: u8 = 13;
const NEWER: [u8; 4] = [GIVEN, BOXED, HAVE, FLAGS];
/// Longest name of a device, in bytes.
pub const MAX_NAME: usize = 64;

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
            Self::Conversation(c) => {
                out.push(CONVERSATION);
                out.extend_from_slice(&c.addr_key);
                out.extend_from_slice(&c.peer_key);
                match &c.peer_offer {
                    Some(offer) if offer.len() == boxes::OFFER_LENGTH => {
                        out.push(1);
                        out.extend_from_slice(offer);
                    }
                    Some(_) => return None,
                    None => out.push(0),
                }
            }
            Self::Name(name) => {
                out.push(NAME);
                put_short(&mut out, name)?;
            }
            Self::Forgotten { id } => {
                out.push(FORGOTTEN);
                out.extend_from_slice(id);
            }
            Self::Pair(message) => {
                out.push(PAIR);
                message.encode(&mut out);
            }
            Self::Given { addr_key, peer_key, ids } => {
                out.push(GIVEN);
                out.extend_from_slice(addr_key);
                out.extend_from_slice(peer_key);
                out.push(u8::try_from(ids.len()).ok()?);
                out.extend_from_slice(ids.as_flattened());
            }
            Self::Have { kind, addr_key, ids } => {
                out.extend_from_slice(&[HAVE, *kind]);
                out.extend_from_slice(addr_key);
                out.push(u8::try_from(ids.len()).ok()?);
                out.extend_from_slice(ids.as_flattened());
            }
            Self::Flags { addr_key, server_id, starred, archived } => {
                out.push(FLAGS);
                out.extend_from_slice(addr_key);
                put_short(&mut out, server_id)?;
                out.extend([starred, archived].map(|flag| flag.map_or(2, u8::from)));
            }
            Self::Boxed(b) => {
                out.push(BOXED);
                out.extend_from_slice(&b.addr_key);
                out.extend_from_slice(&b.peer_key);
                out.extend_from_slice(&b.message_id);
                out.extend_from_slice(&b.boxed_at.to_be_bytes());
                out.push(u8::from(b.expected));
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
                CONVERSATION => {
                    let (addr_key, peer_key) = (r.array()?, r.array()?);
                    let peer_offer = match r.byte()? {
                        0 => None,
                        1 => {
                            let offer = r.take(boxes::OFFER_LENGTH)?;
                            WriteCap::from_offer(offer).ok()?;
                            Some(Zeroizing::new(offer.to_vec()))
                        }
                        _ => return None,
                    };
                    Self::Conversation(Conversation { addr_key, peer_key, peer_offer })
                }
                NAME => Self::Name(r.short().filter(|name| name.len() <= MAX_NAME)?),
                FORGOTTEN => Self::Forgotten { id: r.array()? },
                PAIR => Self::Pair(PairMessage::decode(&mut r)?),
                GIVEN => {
                    let (addr_key, peer_key) = (r.array()?, r.array()?);
                    let count = r.byte()?;
                    let ids = (0..count).map(|_| r.array()).collect::<Option<_>>()?;
                    Self::Given { addr_key, peer_key, ids }
                }
                BOXED => Self::Boxed(Boxed {
                    addr_key: r.array()?,
                    peer_key: r.array()?,
                    message_id: r.array()?,
                    boxed_at: i64::from_be_bytes(r.array()?),
                    expected: r.byte()? == 1,
                }),
                HAVE => {
                    let (kind, addr_key) = (r.byte()?, r.array()?);
                    let count = r.byte()?;
                    let ids = (0..count).map(|_| r.array()).collect::<Option<_>>()?;
                    Self::Have { kind, addr_key, ids }
                }
                FLAGS => {
                    let (addr_key, server_id) = (r.array()?, r.short()?);
                    let mut flag = || match r.byte()? {
                        0 => Some(Some(false)),
                        1 => Some(Some(true)),
                        2 => Some(None),
                        _ => None,
                    };
                    let (starred, archived) = (flag()?, flag()?);
                    Self::Flags { addr_key, server_id, starred, archived }
                }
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
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DevicePeer {
    pub lane: u8,
    pub last_seen: i64,
    /// Empty until it says it.
    #[serde(default)]
    pub name: String,
}

/// A mark for a mail not downloaded here yet.
#[derive(Clone, Serialize, Deserialize)]
struct WaitingMark {
    addr_key: [u8; 32],
    server_id: String,
    is_read: Option<bool>,
    deleted: bool,
    at: i64,
    #[serde(default)]
    starred: Option<bool>,
    #[serde(default)]
    archived: Option<bool>,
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
    /// When this installation last wrote something the server took.
    #[serde(default)]
    wrote_at: i64,
    /// Installations that went silent or were taken off the list, by id (hex), and until when (the mail server's
    /// clock) each still counts as one that may come back ([`GHOST_FOR`]).
    #[serde(default)]
    ghosts: BTreeMap<String, i64>,
    /// Per day, the mail server's time at which the day's channel had nothing left to read, as the news of the boxes
    /// told it (`super::box_news`).
    #[serde(default)]
    clean: BTreeMap<u32, u64>,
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
            wrote_at: 0,
            ghosts: BTreeMap::new(),
            clean: BTreeMap::new(),
        }
    }
}

fn mark_key(addr_key: &[u8; 32], server_id: &str) -> String {
    format!("{}{server_id}", hex::encode(addr_key))
}

/// [`mark_key`] for the star and the archive of a mail: they change apart from its read mark.
fn flags_key(addr_key: &[u8; 32], server_id: &str) -> String {
    format!("f{}", mark_key(addr_key, server_id))
}

/// What this installation is called until the user names it. Never the computer's own name: the user may not know the
/// others see it.
pub fn default_name() -> String {
    let system = match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "Mac",
        "linux" => "Linux",
        other => other,
    };
    system.to_owned()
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
    /// The name changed: told at the next round.
    renamed: AtomicBool,
    /// The pairing under way, or how the last one ended.
    pairing: Mutex<Option<Pairing>>,
    /// The last device that asked to be paired, for one that starts after it asked.
    asked: Mutex<Option<(SenderId, PairMessage)>>,
    /// What this installation has to tell the others at the next round, besides what is queued in the store.
    outbox: Mutex<Vec<DeviceEvent>>,
    /// Two devices wait for each other: what a round still has to read or write goes at once, not at its turn of the
    /// cover traffic (a round may hold [`Self::busy`] for minutes otherwise).
    urgent: tokio::sync::watch::Sender<bool>,
    /// A pairing is about to begin and waits for the round under way ([`Self::busy`]).
    starting: AtomicBool,
    /// Tests: seconds added to the clock.
    skew: AtomicI64,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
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
            renamed: AtomicBool::new(false),
            pairing: Default::default(),
            asked: Default::default(),
            outbox: Default::default(),
            urgent: tokio::sync::watch::channel(false).0,
            starting: AtomicBool::new(false),
            skew: AtomicI64::new(0),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::SeqCst);
        if !on {
            // Nothing would be told any more.
            lock(&self.pairing).take();
            lock(&self.outbox).clear();
        }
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

    /// Queues what the user did here to received mail (`ids`): read or unread, deleted, starred or archived (or not).
    /// Nothing with the setting off.
    pub async fn record_flags(
        &self,
        ids: Vec<i64>,
        is_read: Option<bool>,
        deleted: Option<bool>,
        (starred, archived): (Option<bool>, Option<bool>),
    ) {
        let flagged = starred.is_some() || archived.is_some();
        if !self.enabled() || (is_read.is_none() && deleted != Some(true) && !flagged) {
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
                    if flagged {
                        events.push(DeviceEvent::Flags { addr_key, server_id: server_id.clone(), starred, archived });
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

    /// Whether this is the profile's only installation, as far as the channel can tell; `None` until it has been read
    /// in this session. Anything it cannot rule out is `Some(false)`: the setting off (the others may be there and say
    /// nothing), a channel this installation cannot write in, another one known or being paired, or a profile restored
    /// here not long ago (one switched off since before the restore has not been heard yet).
    pub async fn alone(&self) -> Option<bool> {
        if !self.enabled() {
            return Some(false);
        }
        if !self.first_done.load(Ordering::SeqCst) {
            return None;
        }
        let Ok(kept) = self.load().await else { return Some(false) };
        let Ok(restored) = self.store.with(|s| s.restored_at()).await else { return Some(false) };
        let ago = |at: i64| self.now().saturating_sub(at);
        let heard = ago(kept.wrote_at) < 2 * self.config.hello_every;
        let settled = restored.is_none_or(|at| ago(at) >= self.config.sds.keep_log);
        Some(heard && settled && kept.peers.is_empty() && !self.pairing_active())
    }

    /// The mail server's time, if it was heard lately and this computer's clock is within a day of it. Everything that
    /// decides what leaves the server waits for one: a clock set months ahead would take every other installation for
    /// gone, and a week for over.
    fn sane_now(&self) -> Option<i64> {
        let server = i64::try_from(self.client.clock.now()?).ok()?;
        (self.now().abs_diff(server) <= DAY.unsigned_abs()).then_some(server)
    }

    /// Tests: the mail server's time is heard, and it is this installation's.
    #[cfg(test)]
    pub fn hear_server(&self) {
        self.client.clock.heard(u64::try_from(self.now()).unwrap_or(0));
    }

    /// `id` (hex), last heard at `last_seen`, is off the list: it still counts as one that may come back.
    fn haunt(&self, kept: &mut Kept, id: String, last_seen: i64) {
        let until = last_seen.saturating_add(GHOST_FOR).max(self.now().saturating_add(HELD_WAIT));
        let ghost = kept.ghosts.entry(id).or_insert(until);
        *ghost = until.max(*ghost);
    }

    /// When mail may be deleted from the server now ([`DeleteRule`]); `None`: not now, whatever it is. That is so with
    /// either setting off, before the channel has been read in this session, without the mail server's time or with
    /// this computer's clock far from it, and while two devices are being paired.
    ///
    /// `everyone` is only given when nothing says another installation may be there unheard: this one wrote to the
    /// channel lately, the profile was not restored here in the last [`SdsConfig::keep_log`], and none went silent
    /// or was taken off the list in the last [`GHOST_FOR`]. Otherwise only the week counts.
    pub async fn delete_rule(&self) -> Option<DeleteRule> {
        if !self.enabled() || !self.first_done.load(Ordering::SeqCst) || self.pairing_active() {
            return None;
        }
        let now = self.sane_now()?;
        let (on, restored) = self.store.with(|s| Ok((s.holding_enabled()?, s.restored_at()?))).await.ok()?;
        if !on {
            return None;
        }
        let kept = self.load().await.ok()?;
        let ago = |at: i64| self.now().saturating_sub(at);
        let heard = (0..2 * self.config.hello_every).contains(&ago(kept.wrote_at));
        let settled = restored.is_none_or(|at| ago(at) >= self.config.sds.keep_log);
        let peers = || -> Option<Vec<SenderId>> {
            kept.peers.keys().map(|id| hex::decode(id).ok()?.try_into().ok()).collect()
        };
        let everyone = if heard && settled && kept.ghosts.is_empty() { peers() } else { None };
        Some(DeleteRule { everyone, before: now.saturating_sub(HELD_WAIT) })
    }

    /// The name the others show for this installation changed ([`LocalStore::set_device_name`]).
    pub fn renamed(&self) {
        self.renamed.store(true, Ordering::SeqCst);
    }

    /// Takes installation `id` off the list, here and in the others. It does not keep it out: one that still has the
    /// 24 words comes back the next time it is used. `false`: there was no such one.
    pub async fn forget(&self, id: &SenderId) -> Result<bool, StoreError> {
        let _one = self.busy.lock().await;
        let mut kept = self.load().await?;
        let Some(gone) = kept.peers.remove(&hex::encode(id)) else { return Ok(false) };
        self.haunt(&mut kept, hex::encode(id), gone.last_seen);
        kept.sds.forget(id);
        self.save(&kept, None).await?;
        lock(&self.outbox).push(DeviceEvent::Forgotten { id: *id });
        Ok(true)
    }

    /// Starts a pairing here, in place of any other.
    pub async fn pair(&self, role: PairRole) -> Result<(), StoreError> {
        self.pair_cancel();
        self.starting.store(true, Ordering::SeqCst);
        self.urgent.send_replace(true);
        let _one = self.busy.lock().await;
        self.starting.store(false, Ordering::SeqCst);
        let kept = self.load().await?;
        // The state may be new: kept, so that this installation goes on being who it says now.
        self.save(&kept, None).await?;
        let now = self.now();
        let (mut pairing, mut step) = Pairing::start(role, kept.sds.me(), now);
        // Once: an ask already answered is of a pairing that ended.
        if role == PairRole::Old && let Some((from, ask)) = lock(&self.asked).take() {
            step = pairing.receive(from, &ask, now);
        }
        self.say(&pairing, step);
        *lock(&self.pairing) = Some(pairing);
        Ok(())
    }

    fn say(&self, pairing: &Pairing, step: Option<Step>) {
        if let Some(step) = step {
            lock(&self.outbox).push(DeviceEvent::Pair(pairing.message(step, self.now())));
        }
    }

    /// How the pairing goes, if there is or was one.
    pub fn pairing(&self) -> Option<(PairRole, Phase)> {
        let mut pairing = lock(&self.pairing);
        let pairing = pairing.as_mut()?;
        pairing.expire(self.now());
        Some((pairing.role(), pairing.phase().clone()))
    }

    /// Whether a pairing is under way, or something about one still has to be told: the rounds go fast meanwhile.
    pub fn pairing_active(&self) -> bool {
        self.pairing().is_some_and(|(_, phase)| !matches!(phase, Phase::Done | Phase::Cancelled | Phase::Failed))
            || lock(&self.outbox).iter().any(|event| matches!(event, DeviceEvent::Pair(_)))
    }

    /// How long until the next round while a pairing is under way; `None`: at the usual moments.
    pub fn pair_poll(&self) -> Option<Duration> {
        let copying = matches!(self.pairing(), Some((_, Phase::Copying)));
        self.pairing_active().then_some(if copying { self.config.copy_poll } else { self.config.pair_poll })
    }

    /// The user says the codes are the same.
    pub fn pair_confirm(&self) -> bool {
        lock(&self.pairing).as_mut().is_some_and(Pairing::confirm)
    }

    /// The user cancels the pairing, or closes the one that ended.
    pub fn pair_cancel(&self) {
        let ended = lock(&self.pairing).take();
        if let Some(mut pairing) = ended {
            let step = pairing.cancel();
            self.say(&pairing, step);
        }
    }

    /// What the app has to do for the pairing now, once ([`Pairing::work`]).
    pub fn pair_work(&self) -> Option<PairWork> {
        lock(&self.pairing).as_mut().and_then(Pairing::work)
    }

    /// That work is done: the old device's, with the pack's name; the new one's, whether it has it all.
    pub fn pair_sent(&self, upload: [u8; 16]) {
        if let Some(pairing) = lock(&self.pairing).as_mut() {
            let step = pairing.ready(upload);
            self.say(pairing, step);
        }
    }

    pub fn pair_finished(&self, whole: bool) {
        if let Some(pairing) = lock(&self.pairing).as_mut() {
            let step = pairing.finished(whole);
            self.say(pairing, step);
        }
    }

    async fn hurried(&self) {
        let mut urgent = self.urgent.subscribe();
        let _ = urgent.wait_for(|urgent| *urgent).await.is_ok();
    }

    /// Reads a box: at its turn of the cover traffic, or at once while two devices wait for each other.
    async fn read_box(&self, id: &[u8; 32]) -> Result<BoxAnswer, MailError> {
        tokio::select! {
            biased;
            () = self.hurried() => self.client.box_read_now(id).await,
            answer = self.client.box_read(id) => answer,
        }
    }

    /// The same for a write. One that was already going when the pairing began may be written twice: the second time
    /// the box is taken, by us ([`Self::publish`]).
    async fn write_box(&self, id: &[u8; 32], record: bytes::Bytes) -> Option<HttpResponse> {
        let answer = tokio::select! {
            biased;
            () = self.hurried() => self.client.box_write_now(id, record, None).await,
            answer = self.client.box_write(id, record.clone(), None) => answer,
        };
        answer.ok()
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
        let urgent = self.starting.load(Ordering::SeqCst) || self.pairing_active();
        self.urgent.send_replace(urgent);
        let Ok(mut kept) = self.load().await else { return round };
        let now = self.now();
        let today = self.today();
        let back = if self.first_done.load(Ordering::SeqCst) { 1 } else { self.config.window_days };
        let mut whole = true;
        let days = today.saturating_sub(back)..=today;
        // The news of the boxes, taken before anything is asked, back to the oldest mark of the days to read.
        let need = days.clone().filter_map(|day| kept.clean.get(&day).copied()).min().unwrap_or(0);
        // Not while two devices wait for each other: their rounds go one after the other, faster than the news come.
        let coverage = if urgent { None } else { self.client.box_coverage(need).await };
        for day in days {
            if self.read_day(&mut kept, day, &mut round, coverage.as_deref()).await.is_err() {
                log::warn!("devices: the profile's channel could not be read; tried again later");
                whole = false;
                break;
            }
        }
        self.fetch_missing(&mut kept, &mut round).await;
        let late = kept.sds.release_due(now, &self.config.sds);
        self.apply(&mut kept, late, &mut round).await;
        self.retry_waiting(&mut kept, now).await;
        self.choose_lane(&mut kept);
        let (taken, told, had) = self.write(&mut kept, now, &mut round).await;
        kept.sds.prune(now, &self.config.sds);
        let oldest = today.saturating_sub(self.config.window_days + 1);
        kept.days.retain(|&day, _| day >= oldest);
        kept.clean.retain(|&day, _| day >= oldest);
        kept.marks.retain(|_, (_, _, at)| now.saturating_sub(*at) < self.config.sds.keep_log);
        kept.waiting.retain(|w| now.saturating_sub(w.at) < self.config.mark_wait);
        let silent = |p: &DevicePeer| now.saturating_sub(p.last_seen) >= self.config.sds.keep_log;
        let gone: Vec<(String, i64)> =
            kept.peers.iter().filter(|(_, p)| silent(p)).map(|(id, p)| (id.clone(), p.last_seen)).collect();
        for (id, last_seen) in gone {
            // Silent for long is not gone for good: it may be back before the server drops what waits for it.
            self.haunt(&mut kept, id, last_seen);
        }
        kept.peers.retain(|_, p| !silent(p));
        // Only by the mail server's clock: a clock of ours set ahead must not end the wait.
        if let Some(sane) = self.sane_now() {
            kept.ghosts.retain(|_, until| *until > sane);
        }
        if self.save(&kept, taken).await.is_err() {
            log::warn!("devices: the profile channel's state could not be kept");
            return round;
        }
        if whole {
            self.first_done.store(true, Ordering::SeqCst);
        }
        if !told.is_empty() {
            // Only once the state that has them is kept: told twice does no harm, never told would.
            let _ = self.store.with(move |s| s.conversations_told(&told)).await;
        }
        if !had.is_empty() {
            let _ = self.store.with(move |s| s.held_told(&had)).await;
        }
        round
    }

    /// Reads `day`'s boxes from where this installation stopped until one is not there yet. With the news of the
    /// boxes (`news`) reaching back to the day's mark, a box is asked only if its tag is listed. A day read to its end
    /// is marked as clean at the news' last moment: they were taken before anything was asked.
    async fn read_day(&self, kept: &mut Kept, day: u32, round: &mut Round, news: Option<&Coverage>) -> Result<(), ()> {
        let mut index = kept.days.get(&day).copied().unwrap_or(0);
        let mut cap = self.cap(day, index).read_cap();
        let announced = news.filter(|news| kept.clean.get(&day).is_some_and(|&clean| news.covers(clean)));
        let mut whole = false;
        for _ in 0..self.config.max_reads {
            if announced.is_some_and(|news| !news.has(&cap.box_id())) {
                whole = true;
                break;
            }
            match self.read_box(&cap.box_id()).await.map_err(|_| ())? {
                BoxAnswer::Absent => {
                    whole = true;
                    break;
                }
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
        if let (true, Some(news)) = (whole, news) {
            kept.clean.insert(day, news.until);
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
            if let Ok(BoxAnswer::Record(record)) = self.read_box(&cap.box_id()).await {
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
                        let id = hex::encode(message.sender);
                        kept.ghosts.remove(&id);
                        if !kept.peers.contains_key(&id) {
                            // It has heard nothing of what is held here.
                            let _ = self.store.with(|s| s.held_tell_again()).await;
                        }
                        let peer = kept.peers.entry(id).or_default();
                        (peer.lane, peer.last_seen) = (lane, now);
                        Ok(true)
                    }
                    DeviceEvent::Have { kind, addr_key, ids } => {
                        let (device, at) = (message.sender, self.sane_now());
                        let held = move |s: &LocalStore| s.held_by(kind, &addr_key, &ids, &device, at, now);
                        self.store.with(held).await.map(|()| false)
                    }
                    DeviceEvent::Flags { addr_key, server_id, starred, archived } => {
                        self.flag(kept, (message.lamport, message.sender), addr_key, server_id, (starred, archived)).await
                    }
                    DeviceEvent::Name(name) => {
                        let peer = kept.peers.entry(hex::encode(message.sender)).or_default();
                        // Shown as it is: nothing that could pass for something else.
                        (peer.name, peer.last_seen) = (name.chars().filter(|c| !c.is_control()).collect(), now);
                        Ok(true)
                    }
                    DeviceEvent::Forgotten { id } => {
                        // This one, still in use: the others hear from it again.
                        if id == kept.sds.me() {
                            kept.hello_at = 0;
                            Ok(false)
                        } else {
                            kept.sds.forget(&id);
                            let gone = kept.peers.remove(&hex::encode(id));
                            if let Some(gone) = &gone {
                                self.haunt(kept, hex::encode(id), gone.last_seen);
                            }
                            Ok(gone.is_some())
                        }
                    }
                    DeviceEvent::Pair(step) => {
                        self.pair_step(message.sender, step, now);
                        Ok(false)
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
                    DeviceEvent::Given { addr_key, peer_key, ids } => {
                        let given = move |s: &LocalStore| s.receipts_given(&addr_key, &peer_key, &ids, None, now);
                        self.store.with(given).await.map(|()| false)
                    }
                    DeviceEvent::Boxed(boxed) => self.store.with(move |s| s.learn_boxed(&boxed, now)).await,
                    DeviceEvent::Conversation(c) => {
                        self.store.with(move |s| Ok(s.conversations_learned(&[c], LearnedFrom::Device)? > 0)).await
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

    fn pair_step(&self, from: SenderId, message: PairMessage, now: i64) {
        if matches!(message.step, Step::Ask { .. }) && message.fresh(now) {
            *lock(&self.asked) = Some((from, message.clone()));
        }
        if let Some(pairing) = lock(&self.pairing).as_mut() {
            let answer = pairing.receive(from, &message, now);
            self.say(pairing, answer);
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
        // One from the same message as the last taken comes after it in that message: it counts too.
        let newer = kept.marks.get(&key).is_none_or(|&(l, s, _)| (lamport, sender) >= (l, s));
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
            kept.waiting.push(WaitingMark { addr_key, server_id, is_read, deleted, at: now, starred: None, archived: None });
        }
        Ok(found)
    }

    /// A star or an archiving from another installation, if newer than the last one taken for that mail.
    async fn flag(
        &self,
        kept: &mut Kept,
        (lamport, sender): (u64, SenderId),
        addr_key: [u8; 32],
        server_id: String,
        (starred, archived): (Option<bool>, Option<bool>),
    ) -> Result<bool, StoreError> {
        let now = self.now();
        // Each of the two on its own, and one from the same message as the last taken (it comes after it) counts.
        let mut newer = |flag: Option<bool>, which: char| {
            let key = format!("{which}{}", flags_key(&addr_key, &server_id));
            let newer = flag.is_some() && kept.marks.get(&key).is_none_or(|&(l, s, _)| (lamport, sender) >= (l, s));
            if newer {
                kept.marks.insert(key, (lamport, sender, now));
            }
            flag.filter(|_| newer)
        };
        let (starred, archived) = (newer(starred, 's'), newer(archived, 'a'));
        if starred.is_none() && archived.is_none() {
            return Ok(false);
        }
        let sid = server_id.clone();
        let found = self.store.with(move |s| s.device_flags(&addr_key, &sid, starred, archived)).await?;
        if !found {
            kept.waiting.push(WaitingMark { addr_key, server_id, is_read: None, deleted: false, at: now, starred, archived });
        }
        Ok(found)
    }

    /// The marks for mails not here before: applied to those downloaded since.
    async fn retry_waiting(&self, kept: &mut Kept, now: i64) {
        let waiting = std::mem::take(&mut kept.waiting);
        for mark in waiting {
            let (addr_key, sid) = (mark.addr_key, mark.server_id.clone());
            let (is_read, deleted, flags) = (mark.is_read, mark.deleted, (mark.starred, mark.archived));
            let apply = move |s: &LocalStore| {
                if flags.0.is_some() || flags.1.is_some() {
                    s.device_flags(&addr_key, &sid, flags.0, flags.1)
                } else {
                    s.device_mark(&addr_key, &sid, is_read, deleted)
                }
            };
            match self.store.with(apply).await {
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
    /// Returns the last queued event taken (forgotten from the queue when the state is saved) and the conversations
    /// told (marked so then).
    async fn write(&self, kept: &mut Kept, now: i64, round: &mut Round) -> (Option<i64>, Vec<Conversation>, Vec<Unit>) {
        let mut published_any = false;
        for (id, bytes) in kept.sds.due(now, &self.config.sds) {
            match self.publish(kept, &bytes, round).await {
                Some(hint) => {
                    kept.sds.published(&id, hint, now);
                    published_any = true;
                }
                None => return (None, Vec::new(), Vec::new()),
            }
        }
        let mut events: Vec<Zeroizing<Vec<u8>>> = Vec::new();
        let renamed = self.renamed.swap(false, Ordering::SeqCst);
        if renamed || now.saturating_sub(kept.hello_at) >= self.config.hello_every {
            events.extend((DeviceEvent::Hello { lane: kept.lane }).encode());
            let name = self.store.with(|s| s.device_name()).await.ok().flatten();
            events.extend(DeviceEvent::Name(name.unwrap_or_else(default_name)).encode());
            kept.hello_at = now;
        }
        events.extend(std::mem::take(&mut *lock(&self.outbox)).iter().filter_map(DeviceEvent::encode));
        let told = self.store.with(|s| s.conversations_untold(50)).await.unwrap_or_default();
        events.extend(told.iter().filter_map(|c| DeviceEvent::Conversation(c.clone()).encode()));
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
        let newer = |event: &[u8]| event.first().is_some_and(|kind| NEWER.contains(kind));
        // What only another installation has a use for is not written while there is none.
        let alone = kept.peers.is_empty();
        let queued = queued.into_iter().map(|(_, bytes)| bytes);
        events.extend(queued.filter(|b| b.len() <= content_room() && !(alone && newer(b))));
        // What is held here, for the others to know: only while there are others, and with its setting on.
        let had = match alone {
            true => Vec::new(),
            false => self.store.with(|s| if s.holding_enabled()? { s.held_untold(HAVE_PER_ROUND) } else { Ok(Vec::new()) }).await.unwrap_or_default(),
        };
        for same in had.chunk_by(|a, b| (a.kind, a.addr_key) == (b.kind, b.addr_key)) {
            for part in same.chunks(HAVE_PER_EVENT) {
                let ids = part.iter().map(|unit| unit.id).collect();
                events.extend((DeviceEvent::Have { kind: same[0].kind, addr_key: same[0].addr_key, ids }).encode());
            }
        }
        events.sort_by_key(|event| newer(event));
        let mut content = Zeroizing::new(Vec::new());
        let mut events = events.into_iter().peekable();
        while let Some(event) = events.next() {
            content.extend_from_slice(&event);
            let full = events
                .peek()
                .is_none_or(|next| content.len() + next.len() > content_room() || newer(next) != newer(&event));
            if full {
                self.note_own_marks(kept, &content, now);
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
        (taken, told, had)
    }

    /// Our own marks in a message about to be created: an older one from another installation does not undo them.
    fn note_own_marks(&self, kept: &mut Kept, content: &[u8], now: i64) {
        let (lamport, me) = (kept.sds.next_lamport(now), kept.sds.me());
        for event in DeviceEvent::decode_all(content).unwrap_or_default() {
            match event {
                DeviceEvent::Read { addr_key, server_id, .. } | DeviceEvent::Deleted { addr_key, server_id } => {
                    kept.marks.insert(mark_key(&addr_key, &server_id), (lamport, me, now));
                }
                DeviceEvent::Flags { addr_key, server_id, starred, archived } => {
                    for (_, which) in [(starred, 's'), (archived, 'a')].into_iter().filter(|(flag, _)| flag.is_some()) {
                        kept.marks.insert(format!("{which}{}", flags_key(&addr_key, &server_id)), (lamport, me, now));
                    }
                }
                _ => {}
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
            let record = bytes::Bytes::from(sealed.record);
            let answer = self.write_box(&sealed.id, record).await?;
            let exists = answer.status == 409
                && serde_json::from_slice::<serde_json::Value>(&answer.body).is_ok_and(|v| v["error"] == BOX_EXISTS);
            let hint = Hint { day, index };
            if answer.status == 200 {
                round.written += 1;
                kept.wrote_at = self.now();
                kept.days.insert(day, index + 1);
                return Some(hint);
            }
            if !exists {
                return None;
            }
            // Taken: ours from an earlier try whose answer was lost, or another installation's.
            let read = cap.read_cap();
            if let Ok(BoxAnswer::Record(record)) = self.read_box(&sealed.id).await {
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
pub(crate) mod tests;
