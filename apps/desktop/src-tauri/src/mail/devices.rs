//! The profile's own channel (always on, like `super::channels`): the installations of one
//! profile tell each other what they do, through private boxes (`crate::boxes`) only they can find, with SDS
//! (`crate::sds`) to know what is missing.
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
//! **Who wrote what**. The channel's seed is every installation's, so it says nothing of
//! which one wrote a message: each signs what it writes with a key of its own, and its id is that key's
//! (`crate::sds`). Nobody writes in the name of another installation. A message of an installation signed out is
//! dropped whole, whatever it says and whenever it was written ([`ProfileSync::signed_off_writes`]), and that
//! installation is never listed again. What this cannot do: whoever holds the 24 words can still join as a new
//! installation, which the others take as one more of the profile.
//!
//! **The state** of this installation (SDS's, where it reads each day, the others it knows) is kept in tables of its
//! own (`crate::store::devices`, v32): each round loads it and writes back only what changed.
//!
//! **Reading.** At each round: today and yesterday from where this installation stopped, until a box is not there yet;
//! at the first round of a session, the last [`DevicesConfig::window_days`] days. A message whose causal history is
//! not all here is held back, and the missing one fetched at its retrieval hint (the box it was in). What another
//! installation away for more than [`DevicesConfig::window_days`] missed comes again: SDS sends again what an active installation has not
//! acknowledged ([`crate::sds::SdsConfig::resend_after`]).
//!
//! **Reading by the news of the boxes** (`super::box_news`; only while the cover traffic runs and the server
//! has them): each day of the channel keeps the server's time at which it had nothing left to read. A day whose mark
//! the news held reach back to asks nothing unless the tag of its next box is listed, and then reads it from the file
//! of its round, or by the group of 20 boxes the server put it in, asked for whole: no request names the box
//! (`super::channels`). Any
//! other day (a new one, the first round after a long while) is read box by box as before and marked. The mark moves
//! only when the day was read to its end, and is kept with the rest of the round's state. Still by its id: a box
//! the news cannot answer for, the steps of a pairing (written to be read before their round, when they are in no
//! group yet) and a box this installation found taken when it went to write it.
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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use self::pairing::{PairMessage, PairRole, PairWork, Pairing, Phase, Step};
use super::box_news::{Coverage, Place};
use super::client::{BoxAnswer, MailError, MailboxClient, local_now};
use crate::transport::{HttpResponse, OwnPath};
use crate::boxes::{self, Partial, ReadCap, WriteCap};
use crate::crypto::random_bytes;
use crate::sds::{self, Hint, SdsConfig, SenderId};
pub use crate::store::DevicePeer;
use crate::store::{
    Boxed, Conversation, DeleteRule, DeviceDay, DeviceState, LearnedFrom, LocalStore, MarkKind, NewSentMessage, SentMessage,
    SentRecipient, StoreError, Unit, WaitingMark,
};

const DAY: i64 = 24 * 3600;
/// A day's boxes are written by the clock of the installation that writes them, not the server's: none is there before
/// the day begins by the server's clock, give or take this.
const DAY_SLACK: u64 = DAY.unsigned_abs();
/// Mail leaves the server this long after its first download, whoever lacks it.
pub const HELD_WAIT: i64 = 7 * DAY;
/// An installation no longer heard still counts as one that may come back for this long after
/// it was last heard (what the server keeps a box): until then mail waits its week instead of going at once.
const GHOST_FOR: i64 = 67 * DAY;
/// Kept with an installation signed out (the store's `until`): it is remembered for good now (after
/// this long a `Hello` of its would have listed it again), so nothing reads it.
const SIGNED_OFF_FOR: i64 = GHOST_FOR;
/// Asks answered from here in a day, from all: whoever holds the 24 words cannot keep this installation answering
/// (and so going at once, outside the cover traffic) all day long.
const ASKS_PER_DAY: usize = 24;
/// Asks answered from here in [`pairing::LIFE`], from one device and from all: each one is one more guess at the code
/// for whoever stands between two devices.
const ASKS_PER_DEVICE: usize = 6;
const ASKS_IN_ALL: usize = 12;
/// Units told in one round, and in one event.
const HAVE_PER_ROUND: u32 = 256;
const HAVE_PER_EVENT: usize = 64;
/// Boxes looked at past the first one missing ([`ProfileSync::look_past`]).
const LOOK_PAST: u32 = 4;
const DAY_DOMAIN: &[u8] = b"nightmail/devices/day/v1";
/// The server's answer to a box written before.
const BOX_EXISTS: &str = "box_exists";
/// Store key (`meta`): another installation signed this one out. Kept so that an app closed before the profile was
/// removed removes it at its next unlock.
pub const SIGNED_OUT: &str = "devices.signed-out";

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
    /// Between rounds while the user looks at their devices ([`ProfileSync::watch`]): a new device asking to be
    /// paired is answered at once, not at the next turn of the cover traffic.
    pub watch_poll: Duration,
    /// How long one look lasts.
    pub watch_for: Duration,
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
            // The user is in front of both screens: a round right after the other. What a round costs is what the
            // pairing waits for (a Tor circuit for each box, and the server's proof of work for each write).
            pair_poll: Duration::from_millis(500),
            // No wait in a pairing either while the history goes.
            copy_poll: Duration::from_secs(1),
            watch_poll: Duration::from_secs(2),
            watch_for: Duration::from_secs(15),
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
    /// The user signed that installation out («Cerrar sesión»): the others take it off their list, and that one, on
    /// hearing it, removes the profile from its computer ([`ProfileSync::signed_out`]).
    Forgotten { id: SenderId },
    /// This installation holds, stored and read back, those units the server has for our address `addr_key`
    /// (`crate::store::held`: `kind` and the 16 bytes that name each).
    Have { kind: u8, addr_key: [u8; 32], ids: Vec<[u8; 16]> },
    /// A received mail starred or archived, or the opposite (`None`: left as it was).
    Flags { addr_key: [u8; 32], server_id: String, starred: Option<bool>, archived: Option<bool> },
    /// A step of a pairing ([`pairing`]).
    Pair(PairMessage),
    /// This installation is being deleted (the profile removed from that computer): the others take it off their list
    /// at once and no mail waits on the server for it any more ([`ProfileSync::farewell`]).
    Leaving,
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
            Self::Leaving => "Leaving",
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
const LEAVING: u8 = 14;
const NEWER: [u8; 5] = [GIVEN, BOXED, HAVE, FLAGS, LEAVING];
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
            Self::Leaving => out.push(LEAVING),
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
                LEAVING => Self::Leaving,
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

/// This installation's state of the channel, for one round: loaded whole from the store and kept again at its end,
/// where only what changed is written ([`LocalStore::save_device_state`], tables of their own since v32). The marks
/// taken for each mail are not here: they are asked and kept one by one ([`LocalStore::device_mark_newer`]).
#[derive(Clone)]
struct Kept {
    sds: sds::State,
    /// The next box to read, per day.
    days: BTreeMap<u32, u32>,
    lane: u8,
    /// Other installations by id.
    peers: BTreeMap<SenderId, DevicePeer>,
    /// Sent mails dated from here on are told to the others (when the channel was first used: not the old ones).
    sent_since: i64,
    announced: Vec<[u8; 16]>,
    hello_at: i64,
    /// When this installation last wrote something the server took.
    wrote_at: i64,
    /// Installations that went silent, by id, and until when (the mail server's clock)
    /// each still counts as one that may come back ([`GHOST_FOR`]).
    ghosts: BTreeMap<SenderId, i64>,
    /// Installations signed out, for good: nothing they write is taken ([`ProfileSync::signed_off_writes`]).
    signed_off: BTreeMap<SenderId, i64>,
    /// Signed-out installations told so again in this round (not kept).
    told_again: HashSet<SenderId>,
    /// Per day, the mail server's time at which the day's channel had nothing left to read, as the news of the boxes
    /// told it (`super::box_news`).
    clean: BTreeMap<u32, u64>,
    /// As loaded (`None`: nothing kept yet): what is written is what changed since.
    base: Option<DeviceState>,
}

impl Kept {
    fn new(now: i64) -> Self {
        Self {
            sds: sds::State::new(random_bytes()),
            days: BTreeMap::new(),
            lane: 0,
            peers: BTreeMap::new(),
            sent_since: now,
            announced: Vec::new(),
            hello_at: 0,
            wrote_at: 0,
            ghosts: BTreeMap::new(),
            signed_off: BTreeMap::new(),
            told_again: HashSet::new(),
            clean: BTreeMap::new(),
            base: None,
        }
    }

    fn from_state(state: DeviceState) -> Self {
        let days = state.days.iter().map(|d| (d.day, d.next)).collect();
        let clean = state.days.iter().filter_map(|d| Some((d.day, d.clean?))).collect();
        Self {
            sds: sds::State::from_saved(state.sds.clone()),
            days,
            lane: state.lane,
            peers: state.peers.iter().cloned().collect(),
            sent_since: state.sent_since,
            announced: state.announced.clone(),
            hello_at: state.hello_at,
            wrote_at: state.wrote_at,
            ghosts: state.ghosts.iter().copied().collect(),
            signed_off: state.signed_off.iter().copied().collect(),
            told_again: HashSet::new(),
            clean,
            base: Some(state),
        }
    }

    fn state(&self) -> DeviceState {
        let mut days: BTreeMap<u32, DeviceDay> = BTreeMap::new();
        for (&day, &next) in &self.days {
            days.insert(day, DeviceDay { day, next, clean: None });
        }
        for (&day, &clean) in &self.clean {
            days.entry(day).or_insert(DeviceDay { day, next: 0, clean: None }).clean = Some(clean);
        }
        DeviceState {
            sds: self.sds.saved(),
            lane: self.lane,
            sent_since: self.sent_since,
            hello_at: self.hello_at,
            wrote_at: self.wrote_at,
            peers: self.peers.iter().map(|(id, peer)| (*id, peer.clone())).collect(),
            ghosts: self.ghosts.iter().map(|(id, until)| (*id, *until)).collect(),
            signed_off: self.signed_off.iter().map(|(id, until)| (*id, *until)).collect(),
            days: days.into_values().collect(),
            announced: self.announced.clone(),
        }
    }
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

/// A device's name as it is shown: without controls nor the characters that change how a text looks without being
/// seen (the marks that turn it around, the invisible spaces and operators, the tags). The joiners
/// (U+200C, U+200D) stay: scripts and emoji need them, and they neither reorder nor hide.
pub fn shown_name(name: &str) -> String {
    let hidden = |c: char| {
        matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e007f}'
        )
    };
    name.chars().filter(|c| !c.is_control() && !hidden(*c)).collect()
}

/// For the log.
fn phase_name(phase: &Phase) -> &'static str {
    match phase {
        Phase::Waiting => "waiting",
        Phase::Compare(_) => "comparing codes",
        Phase::Copying => "confirmed here",
        Phase::Done => "done",
        Phase::Cancelled => "cancelled",
        Phase::Failed => "failed",
    }
}

/// How a pairing goes ([`ProfileSync::pairing`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairStatus {
    pub role: PairRole,
    pub phase: Phase,
    /// The other device's user said the codes are the same.
    pub peer_confirmed: bool,
    /// The history is on the server.
    pub uploaded: bool,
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
    /// What other installations said they hold ([`DeviceEvent::Have`]), taken: some mail may leave the server now.
    pub held: usize,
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
    /// This round's writes carry a pairing: readable at once ([`Self::write_box`]).
    pair_write: AtomicBool,
    /// The steps of pairings taken in this session (a hash of each, with its sender): each only once, whether read
    /// at once ([`Self::pair_steps_now`]) or delivered later in causal order.
    pair_seen: Mutex<HashSet<[u8; 32]>>,
    /// What this installation has to tell the others at the next round, besides what is queued in the store.
    outbox: Mutex<Vec<DeviceEvent>>,
    /// Two devices wait for each other: what a round still has to read or write goes at once, not at its turn of the
    /// cover traffic (a round may hold [`Self::busy`] for minutes otherwise).
    urgent: tokio::sync::watch::Sender<bool>,
    /// A pairing is about to begin and waits for the round under way ([`Self::busy`]).
    starting: AtomicBool,
    /// Until when the user looks at their devices (this installation's clock, seconds; [`Self::watch`]).
    watching: AtomicI64,
    /// The circuit the news of the boxes are downloaded on during one look ([`Self::watch`]); none between looks.
    look: Mutex<Option<Arc<OwnPath>>>,
    /// Tests: seconds added to the clock.
    skew: AtomicI64,
    /// What [`Self::delete_rule`] last said, for the log: a line only when it changes.
    rule_said: Mutex<String>,
    /// The farewell is being written ([`Self::farewell`]): at once, not at a turn of the cover traffic.
    leaving: AtomicBool,
    /// The farewell was sent, whether or not its answer came: this session writes nothing more (it is locked right
    /// after; a new one, if the deletion fails, writes again), unless it stays after all ([`Self::stay`]).
    left: AtomicBool,
    /// The asks of new devices answered from here in the last day, by whom and when ([`ASKS_PER_DEVICE`],
    /// [`ASKS_PER_DAY`]).
    answered_asks: Mutex<Vec<(SenderId, i64)>>,
    /// Devices not answered until then: they asked too often in one pairing ([`pairing::MAX_ASKS`]).
    ask_quiet: Mutex<HashMap<SenderId, i64>>,
    /// Another installation signed this one out ([`Self::signed_out`]). Shared with the app, which outlives the session.
    signed_out: Arc<AtomicBool>,
    /// The round under way tells the others of this installation for the first time ([`Self::write_box`]).
    announcing: AtomicBool,
    /// An unlock waits to know whether this installation was signed out ([`Self::settle_at_unlock`]): the
    /// session's first round reads at once and not at the cover traffic's moments.
    settling: AtomicBool,
    /// Another installation was signed out here and has not been told yet: told at once ([`Self::write_box`]).
    telling: AtomicBool,
    /// Rounds ended in this session, and a wake when this installation hears it is signed out
    /// ([`Self::settle_at_unlock`]).
    rounds: tokio::sync::watch::Sender<u64>,
}

/// Ends a round, however it returns: [`ProfileSync::rounds`] counts it.
struct RoundEnd<'a>(&'a tokio::sync::watch::Sender<u64>);

impl Drop for RoundEnd<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_add(1));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// When `day` begins, in Unix seconds.
fn day_start(day: u32) -> u64 {
    u64::from(day).saturating_mul(DAY.unsigned_abs())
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
            pair_seen: Default::default(),
            pair_write: AtomicBool::new(false),
            outbox: Default::default(),
            urgent: tokio::sync::watch::channel(false).0,
            starting: AtomicBool::new(false),
            watching: AtomicI64::new(0),
            look: Mutex::new(None),
            skew: AtomicI64::new(0),
            rule_said: Default::default(),
            leaving: AtomicBool::new(false),
            left: AtomicBool::new(false),
            answered_asks: Default::default(),
            ask_quiet: Default::default(),
            signed_out: Arc::default(),
            announcing: AtomicBool::new(false),
            settling: AtomicBool::new(false),
            telling: AtomicBool::new(false),
            rounds: tokio::sync::watch::channel(0).0,
        }
    }

    /// Where [`Self::signed_out`] is told: a flag the app holds beyond the session.
    #[must_use]
    pub fn with_signed_out(mut self, flag: Arc<AtomicBool>) -> Self {
        self.signed_out = flag;
        self
    }

    /// Whether another installation of the profile signed this one out («Cerrar sesión» there, [`Self::forget`]): the
    /// profile is then removed from this computer (`commands::leave_signed_out`). Only a [`DeviceEvent::Forgotten`]
    /// read in the profile's channel, written by another installation and naming exactly this one's id, says so. That
    /// id is drawn anew with each new database: a profile restored here (24 words) is another installation, which an
    /// older one never named.
    pub fn signed_out(&self) -> bool {
        self.signed_out.load(Ordering::SeqCst)
    }

    /// Reads whether this installation was signed out in an earlier session and the profile not removed yet (the app
    /// closed first): [`Self::signed_out`] from the start.
    pub async fn heard_signed_out(&self) -> bool {
        if self.store.with(|s| s.get_meta(SIGNED_OUT)).await.is_ok_and(|kept| kept.is_some()) {
            self.signed_out.store(true, Ordering::SeqCst);
        }
        self.signed_out()
    }

    /// At an unlock, before the user is let in: waits up to `wait` for the session's first round to end, or for a
    /// word that another installation signed this one out. `true`: signed out, the user does not go in. A round that
    /// takes longer goes on behind, and what it reads is applied as always. No wait with no other installation known:
    /// none could have signed this one out.
    ///
    /// Meanwhile the boxes the news list are asked for at once, not each at a moment of its own (2 to 15 seconds): the
    /// user is in front of the screen. The price: the server sees a group asked for right after somebody took the
    /// list. What the round writes keeps its turn.
    pub async fn settle_at_unlock(&self, wait: Duration) -> bool {
        if !self.enabled() || self.signed_out() {
            return self.signed_out();
        }
        // Before anything is waited for: a round that began meanwhile would leave a sign out just written for the next
        // one, and end this wait without it.
        if !self.first_done.load(Ordering::SeqCst) {
            self.settling.store(true, Ordering::SeqCst);
            // A round already waiting for its moment goes on at once.
            self.urgent.send_replace(true);
        }
        let others = self.store.with(|s| s.device_overview()).await.map_or(true, |seen| !seen.peers.is_empty() || seen.ghosts > 0);
        if !others {
            // Nobody to hear: the first round is in no hurry. (One that has already taken it ends it by itself.)
            if self.settling.swap(false, Ordering::SeqCst) && !self.pairing_active() {
                self.urgent.send_replace(false);
            }
            return false;
        }
        let mut rounds = self.rounds.subscribe();
        let _ = tokio::time::timeout(wait, rounds.wait_for(|&n| n > 0 || self.signed_out())).await;
        self.signed_out()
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
        let state = self.store.with(|s| s.device_state()).await?;
        Ok(state.map_or_else(|| Kept::new(now), Kept::from_state))
    }

    /// Saves what changed of the state and, in one transaction, forgets the queued events up to `taken` (they are in
    /// it now) and the marks taken before `marks_before`. What is written becomes the state as loaded.
    async fn save(&self, kept: &mut Kept, taken: Option<i64>, marks_before: Option<i64>) -> Result<(), StoreError> {
        let (old, new) = (kept.base.take(), kept.state());
        let saved = self
            .store
            .with(move |s| {
                let written = s.save_device_state(old.as_ref(), &new, taken, marks_before);
                Ok((written, old, new))
            })
            .await;
        match saved {
            Ok((Ok(()), _, new)) => {
                kept.base = Some(new);
                Ok(())
            }
            Ok((Err(e), old, _)) => {
                kept.base = old;
                Err(e)
            }
            Err(e) => Err(e),
        }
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
        let seen = self.store.with(|s| s.device_overview()).await?;
        Ok((seen.lane, seen.peers.into_iter().map(|(id, peer)| (hex::encode(id), peer)).collect()))
    }

    /// Whether something done here still waits to be told to another installation of the profile (the question when
    /// the window is closed, `lib::ask_before_exit`). Only with the setting on and another installation known: with
    /// none, nobody is waiting for it.
    pub async fn waiting_to_tell(&self) -> bool {
        if !self.enabled() || !self.store.with(|s| s.device_overview()).await.is_ok_and(|seen| !seen.peers.is_empty()) {
            return false;
        }
        !lock(&self.outbox).is_empty() || self.store.with(|s| s.device_queue(1)).await.is_ok_and(|q| !q.is_empty())
    }

    /// Whether this installation came from the 24 words and has never written in the channel: the others do not know of
    /// it yet. A lock right after signing in tells them before the session closes (`app::tell_at_lock`). A profile
    /// created here has no others to tell.
    pub async fn unannounced(&self) -> bool {
        if !self.enabled() || self.signed_out() {
            return false;
        }
        let read = |s: &LocalStore| Ok(s.restored_at()?.is_some() && s.device_overview()?.wrote_at == 0);
        self.store.with(read).await.unwrap_or(false)
    }

    /// Whether this is the profile's only installation, as far as the channel can tell; `None` until it has been read
    /// in this session. Anything it cannot rule out is `Some(false)`: the setting off (the others may be there and say
    /// nothing), a channel this installation cannot write in, another one known, gone silent or being paired, or a profile restored
    /// here not long ago (one switched off since before the restore has not been heard yet).
    pub async fn alone(&self) -> Option<bool> {
        if !self.enabled() {
            return Some(false);
        }
        if !self.first_done.load(Ordering::SeqCst) {
            return None;
        }
        let Ok((seen, restored)) = self.store.with(|s| Ok((s.device_overview()?, s.restored_at()?))).await else {
            return Some(false);
        };
        let ago = |at: i64| self.now().saturating_sub(at);
        let heard = ago(seen.wrote_at) < 2 * self.config.hello_every;
        let settled = restored.is_none_or(|at| ago(at) >= self.config.sds.keep_log);
        Some(heard && settled && seen.peers.is_empty() && seen.ghosts == 0 && !self.pairing_active())
    }

    /// Whether the channel has been read whole once in this session.
    pub fn first_read(&self) -> bool {
        self.first_done.load(Ordering::SeqCst)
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

    /// `id`, last heard at `last_seen`, went silent and is off the list: it still counts as one that may come back.
    fn haunt(&self, kept: &mut Kept, id: SenderId, last_seen: i64) {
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
    /// in the last [`GHOST_FOR`]. Otherwise only the week counts.
    pub async fn delete_rule(&self) -> Option<DeleteRule> {
        let (rule, said) = self.delete_rule_said().await;
        // Diagnosis (window.log): why mail is or is not deleted from the server, a line each time that changes.
        let mut last = lock(&self.rule_said);
        if *last != said {
            log::info!("profile: deleting from the server (received mail and copies of «Enviados»): {said}");
            *last = said;
        }
        rule
    }

    /// [`Self::delete_rule`], and why, in words for the log (counts only).
    async fn delete_rule_said(&self) -> (Option<DeleteRule>, String) {
        let not = |why: &str| (None, format!("not now ({why})"));
        if !self.enabled() {
            return not("setting off");
        }
        if !self.first_done.load(Ordering::SeqCst) {
            return not("the channel not read yet");
        }
        if self.pairing_agreed() {
            return not("pairing");
        }
        let Some(now) = self.sane_now() else { return not("no server time, or the clock far from it") };
        let read = |s: &LocalStore| Ok((s.holding_enabled()?, s.restored_at()?, s.device_overview()?));
        let Ok((on, restored, seen)) = self.store.with(read).await else { return not("store error") };
        if !on {
            return not("setting off");
        }
        let ago = |at: i64| self.now().saturating_sub(at);
        let heard = (0..2 * self.config.hello_every).contains(&ago(seen.wrote_at));
        let settled = restored.is_none_or(|at| ago(at) >= self.config.sds.keep_log);
        let everyone = (heard && settled && seen.ghosts == 0).then(|| seen.peers.iter().map(|(id, _)| *id).collect::<Vec<_>>());
        let said = match &everyone {
            Some(peers) => format!("once read by everyone ({} other installation(s))", peers.len()),
            None => format!("after a week only (heard {heard}, settled {settled}, {} ghost(s))", seen.ghosts),
        };
        (Some(DeleteRule { everyone, before: now.saturating_sub(HELD_WAIT) }), said)
    }

    /// The name the others show for this installation changed ([`LocalStore::set_device_name`]).
    pub fn renamed(&self) {
        self.renamed.store(true, Ordering::SeqCst);
    }

    /// «Cerrar sesión» of installation `id`: off the list, here and in the others, for good, and no mail waits on the
    /// server for it any more, as with its farewell. That installation, on reading it, removes the profile from its
    /// computer ([`Self::signed_out`]): it only comes back restored with the 24 words, as a new one. `false`: there was
    /// no such one (this installation itself is never one).
    pub async fn forget(&self, id: &SenderId) -> Result<bool, StoreError> {
        // The round under way does not hold this until its turns come.
        self.urgent.send_replace(true);
        let _one = self.busy.lock().await;
        let mut kept = self.load().await?;
        // Never this one: it is not on its own list.
        if *id == kept.sds.me() || kept.peers.remove(id).is_none() {
            return Ok(false);
        }
        self.sign_out(&mut kept, &[*id]).await?;
        Ok(true)
    }

    /// «Cerrar las demás sesiones»: [`Self::forget`] for every other installation, listed or gone silent. How many
    /// were listed.
    pub async fn forget_others(&self) -> Result<usize, StoreError> {
        self.urgent.send_replace(true);
        let _one = self.busy.lock().await;
        let mut kept = self.load().await?;
        let me = kept.sds.me();
        let listed = std::mem::take(&mut kept.peers);
        let ids: Vec<SenderId> = listed.keys().chain(kept.ghosts.keys()).copied().filter(|id| *id != me).collect();
        if ids.is_empty() {
            return Ok(0);
        }
        self.sign_out(&mut kept, &ids).await?;
        Ok(listed.len())
    }

    /// Takes `ids` (already off `kept.peers`) off for good and tells them they are signed out.
    async fn sign_out(&self, kept: &mut Kept, ids: &[SenderId]) -> Result<(), StoreError> {
        let until = self.now().saturating_add(SIGNED_OFF_FOR);
        for id in ids {
            kept.ghosts.remove(id);
            kept.sds.forget(id);
            kept.signed_off.insert(*id, until);
        }
        self.save(kept, None, None).await?;
        // Told from the store's queue, so that an app closed before the next round still tells it at the next opening.
        let events: Vec<_> = ids.iter().filter_map(|id| DeviceEvent::Forgotten { id: *id }.encode()).collect();
        self.store.with(move |s| s.queue_device_events(&events)).await?;
        self.telling.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// This installation is about to be deleted: tells the other installations of the profile, in one message of the
    /// channel written once, that it is gone for good ([`DeviceEvent::Leaving`]), so that they take it off their list
    /// and stop keeping mail on the server for it. Nothing with the setting off or with no other installation known.
    /// Written at once and not at a turn of the cover traffic: the installation leaves the traffic for good right
    /// after, which says more than the moment of this one write. The caller bounds the wait (a round under way holds
    /// the channel). `true` if the server took it; otherwise the others go on taking it for silent, as before.
    pub async fn farewell(&self) -> bool {
        if !self.enabled() {
            return false;
        }
        let _one = self.busy.lock().await;
        let Ok(mut kept) = self.load().await else { return false };
        if kept.peers.is_empty() {
            return false;
        }
        let Some(content) = DeviceEvent::Leaving.encode() else { return false };
        let message = kept.sds.create(&content, self.now(), &self.config.sds);
        // Only the clock past it is kept: the farewell written again later would take this installation off their lists.
        kept.sds.once(&message.id);
        // If the deletion fails after all, this installation is still in use: the others hear from it again at once.
        // Kept before the farewell goes: its answer may be lost, or the caller's wait over, with the others told.
        kept.hello_at = 0;
        let _ = self.save(&mut kept, None, None).await;
        // Nothing after it from this session, taken or not: a round waiting for the channel would write a `Hello` past
        // it. Dropped in the middle (the caller's wait is over), both stay so.
        self.leaving.store(true, Ordering::SeqCst);
        self.left.store(true, Ordering::SeqCst);
        let taken = self.publish(&mut kept, &message.encode(), &mut Round::default()).await.is_some();
        self.leaving.store(false, Ordering::SeqCst);
        taken
    }

    /// The deletion that [`Self::farewell`] was for did not go on, and this session does: it writes again, first of
    /// all that it is here.
    pub fn stay(&self) {
        self.leaving.store(false, Ordering::SeqCst);
        self.left.store(false, Ordering::SeqCst);
    }

    /// Starts a pairing here, in place of any other.
    pub async fn pair(&self, role: PairRole) -> Result<(), StoreError> {
        self.pair_cancel();
        self.starting.store(true, Ordering::SeqCst);
        self.urgent.send_replace(true);
        let _one = self.busy.lock().await;
        self.starting.store(false, Ordering::SeqCst);
        let mut kept = self.load().await?;
        // The state may be new: kept, so that this installation goes on being who it says now.
        self.save(&mut kept, None, None).await?;
        let now = self.now();
        let (mut pairing, mut step) = Pairing::start(role, kept.sds.me(), now);
        log::info!("pairing: started here as the {} device", if role == PairRole::New { "new" } else { "old" });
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
            log::info!("pairing: step «{}» to be written", step.name());
            lock(&self.outbox).push(DeviceEvent::Pair(pairing.message(step, self.now())));
        }
    }

    /// How the pairing goes, if there is or was one. One this installation answered by itself and that ended before
    /// there was a code is no longer there: its user was never shown it.
    pub fn pairing(&self) -> Option<PairStatus> {
        let mut kept = lock(&self.pairing);
        let pairing = kept.as_mut()?;
        pairing.expire(self.now());
        if pairing.role() == PairRole::Old && pairing.over() && !pairing.compared() {
            kept.take();
            return None;
        }
        Some(PairStatus {
            role: pairing.role(),
            phase: pairing.phase().clone(),
            peer_confirmed: pairing.peer_confirmed(),
            uploaded: pairing.uploaded(),
        })
    }

    /// Whether a pairing is under way, or something about one still has to be told: the rounds go fast meanwhile.
    pub fn pairing_active(&self) -> bool {
        self.pairing().is_some_and(|status| !matches!(status.phase, Phase::Done | Phase::Cancelled | Phase::Failed))
            || lock(&self.outbox).iter().any(|event| matches!(event, DeviceEvent::Pair(_)))
    }

    /// Whether a pairing under way is one a user stands behind: started here by hand (the new device), or with its
    /// code worked out. An ask answered by itself is not yet (whoever holds the 24 words can send asks
    /// all day, and that must not keep mail on the server).
    fn pairing_agreed(&self) -> bool {
        let agreed = lock(&self.pairing).as_ref().is_some_and(|p| p.role() == PairRole::New || p.compared());
        agreed && self.pairing_active()
    }

    /// The user looks at their devices: for [`DevicesConfig::watch_for`], there is a round every
    /// [`DevicesConfig::watch_poll`], at once and not at the turns of the cover traffic, so that a new device that
    /// asks to be paired gets its code here without waiting.
    ///
    /// With the news of the boxes, such a round downloads the recent tranche (the same bytes for everybody, on one
    /// circuit for the whole look) and asks for the channel's next box only once its tag is listed: the
    /// server sees that somebody takes the list every couple of seconds, and no box asked for again and again. A
    /// pairing's boxes are listed as soon as they are written (`apps/server/src/boxes/news.ts`), so the ask is seen as
    /// soon as before. Once a pairing is under way ([`Self::pairing_active`]) its boxes are asked for directly, as
    /// they were. A server without the news is still asked box by box.
    /// `true` if it was not looking: the loop has to be woken.
    pub fn watch(&self) -> bool {
        let until = self.now().saturating_add(i64::try_from(self.config.watch_for.as_secs()).unwrap_or(0));
        let before = self.watching.swap(until, Ordering::SeqCst);
        let woken = before < self.now();
        if woken {
            // A round already waiting for its turn of the cover traffic goes at once.
            self.urgent.send_replace(true);
        }
        woken
    }

    fn watched(&self) -> bool {
        self.watching.load(Ordering::SeqCst) >= self.now()
    }

    /// How long until the next round while a pairing is under way or the user looks at their devices; `None`: at the
    /// usual moments.
    pub fn pair_poll(&self) -> Option<Duration> {
        let copying = matches!(self.pairing(), Some(PairStatus { phase: Phase::Copying, .. }));
        if self.pairing_active() {
            return Some(if copying { self.config.copy_poll } else { self.config.pair_poll });
        }
        self.watched().then_some(self.config.watch_poll)
    }

    /// The code the user is comparing now, and as which of the two devices; `None` with nothing to compare.
    pub fn pair_comparing(&self) -> Option<(PairRole, String)> {
        match self.pairing()? {
            PairStatus { role, phase: Phase::Compare(code), .. } => Some((role, code)),
            _ => None,
        }
    }

    /// [`Self::pair_confirm`] only if the code being compared is still `code`: the one the user was shown when asked
    /// (another pairing may have taken this one's place while the system's question was open).
    pub fn pair_confirm_code(&self, code: &str) -> bool {
        self.pair_comparing().is_some_and(|(_, now)| now == code) && self.pair_confirm()
    }

    /// The user says the codes are the same; the other device is told.
    pub fn pair_confirm(&self) -> bool {
        let mut pairing = lock(&self.pairing);
        let Some(pairing) = pairing.as_mut() else { return false };
        let step = pairing.confirm();
        let confirmed = step.is_some();
        log::info!("pairing: the user says the codes match (taken: {confirmed})");
        self.say(pairing, step);
        confirmed
    }

    /// The user cancels the pairing, or closes the one that ended.
    pub fn pair_cancel(&self) {
        let ended = lock(&self.pairing).take();
        if let Some(mut pairing) = ended {
            log::info!("pairing: closed or cancelled here ({})", phase_name(pairing.phase()));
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
        log::info!("pairing: the history is on the server");
        if let Some(pairing) = lock(&self.pairing).as_mut() {
            let step = pairing.ready(upload);
            self.say(pairing, step);
        }
    }

    pub fn pair_finished(&self, whole: bool) {
        log::info!("pairing: finished here (whole: {whole})");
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

    /// Reads a box the news of the boxes list (`news`): by the group the server put it in, asked for whole, so that
    /// the request names no box; at its turn of the cover traffic, or at once while the user looks at
    /// their devices or two of them wait for each other. Only then is a box listed before its round, which is in no
    /// group yet (a step of a pairing), read by its id; otherwise it waits for its round.
    async fn read_listed(&self, news: &Coverage, cap: &ReadCap) -> Result<BoxAnswer, MailError> {
        tokio::select! {
            biased;
            () = self.hurried() => self.client.box_read_listed_now(news, cap).await,
            answer = self.client.box_read_listed(news, cap, false) => answer,
        }
    }

    /// The same for a write. One that was already going when the pairing began may be written twice: the second time
    /// the box is taken, by us ([`Self::publish`]).
    ///
    /// While a pairing goes on, it is written to be read at once and not after the server's round (`/now`): each step
    /// would otherwise wait for one (30 s by default) on each side. The price: for those boxes the server sees the read
    /// come seconds after the write, so it can tell the two connections are the two ends of one channel, and that
    /// someone wanted them fast. A server without that route answers 404, and the box is written as always.
    ///
    /// A sign out is written the same way: whoever opens that installation is told at once, not after the round.
    ///
    /// The first word of an installation the others do not know goes at once too, not at a turn of the cover traffic
    /// (20 s away on average): the user has just signed in and expects to see it on their other devices.
    async fn write_box(&self, id: &[u8; 32], record: bytes::Bytes) -> Option<HttpResponse> {
        if self.leaving.load(Ordering::SeqCst) || self.announcing.load(Ordering::SeqCst) {
            return self.client.box_write_now(id, record, None).await.ok();
        }
        if self.pair_write.load(Ordering::SeqCst) {
            match self.client.box_write_readable_now(id, record.clone()).await {
                Ok(answer) if answer.status != 404 => return Some(answer),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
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
        let _end = RoundEnd(&self.rounds);
        if !self.enabled() || self.signed_out() {
            return round;
        }
        let _one = self.busy.lock().await;
        if self.left.load(Ordering::SeqCst) || self.signed_out() {
            return round;
        }
        // Two devices wait for each other (or the session starts): the boxes are asked for directly, one round after
        // the other. The user only looks at their devices: as fast, but by the news of the boxes.
        let direct = self.starting.load(Ordering::SeqCst) || self.pairing_active();
        let looking = !direct && self.watched();
        // An unlock waits for this round, or an installation signed out here is to be told: at once too, by the news.
        let settling = self.settling.swap(false, Ordering::SeqCst) && !self.first_done.load(Ordering::SeqCst);
        let telling = self.telling.load(Ordering::SeqCst);
        let urgent = direct || looking || settling || telling;
        self.urgent.send_replace(urgent);
        let look = looking.then(|| Arc::clone(lock(&self.look).get_or_insert_with(|| Arc::new(self.client.news_circuit()))));
        if !looking {
            lock(&self.look).take();
        }
        let Ok(mut kept) = self.load().await else { return round };
        // A new state is kept before anything is written with it, as in [`Self::pair`]: a round cut short (a lock, the
        // app closed) would leave the others with an installation that is no more, and this one would be another at the
        // next round. It still counts as not announced ([`Self::unannounced`], `hello_at`): nothing was written yet.
        if kept.base.is_none() && self.save(&mut kept, None, None).await.is_err() {
            log::warn!("devices: the profile channel's state could not be kept");
            return round;
        }
        let now = self.now();
        let today = self.today();
        // Rounds one after the other: yesterday only if a step of a pairing can still be there.
        let back = match (self.first_done.load(Ordering::SeqCst), urgent) {
            (false, _) => self.config.window_days,
            (true, true) if now.rem_euclid(DAY) > pairing::LIFE => 0,
            (true, _) => 1,
        };
        let mut whole = true;
        let days = today.saturating_sub(back)..=today;
        // The news of the boxes, taken before anything is asked, back to the oldest mark of the days to read.
        let need = days.clone().filter_map(|day| kept.clean.get(&day).copied()).min().unwrap_or(0);
        // Not while two devices wait for each other: their rounds go one after the other, faster than the news come.
        let mut coverage = match &look {
            _ if direct => None,
            Some(look) => self.client.box_coverage_now(need, look).await,
            None => self.client.box_coverage(need).await,
        };
        // Marks later than the news (the server's clock was set back) are no marks: those days are asked of the news
        // from their start, not box by box ([`Coverage::answers`]).
        let ahead = coverage.as_deref().and_then(|news| {
            let set_back = |day: &u32| kept.clean.get(day).is_some_and(|&clean| news.ends_before(clean));
            days.clone().filter(set_back).map(|day| day_start(day).saturating_sub(DAY_SLACK).max(1)).min()
        });
        if let Some(need) = ahead {
            coverage = self.client.box_coverage(need).await;
        }
        // Not at the usual moments, and the news could not be had: nothing is asked this round (as any round without its news), or whoever runs the server would get the channel's next box asked every two seconds by failing them.
        // Nor when the days before could not be had for a mark later than the news.
        let blind = (urgent && !direct || ahead.is_some()) && coverage.is_none() && self.client.box_news_down();
        for day in days {
            if blind {
                whole = false;
                break;
            }
            if self.read_day(&mut kept, day, &mut round, coverage.as_deref()).await.is_err() {
                log::warn!("devices: the profile's channel could not be read; tried again later");
                whole = false;
                break;
            }
        }
        self.fetch_missing(&mut kept, &mut round, coverage.as_deref()).await;
        let late = kept.sds.release_due(now, &self.config.sds);
        self.apply(&mut kept, late, &mut round).await;
        // Signed out by what was just read: not a word more (a `Hello` would put it back on the others' lists).
        if self.signed_out() {
            return round;
        }
        // What a signed-out one still writes does not make it a participant again. It stays signed out for good.
        for id in kept.signed_off.keys() {
            kept.sds.forget(id);
        }
        self.retry_waiting(now).await;
        self.choose_lane(&mut kept);
        if settling && !(direct || looking || telling) && !self.pairing_active() {
            // Only the reading was in a hurry.
            self.urgent.send_replace(false);
        }
        self.announcing.store(kept.hello_at == 0, Ordering::SeqCst);
        let (taken, told, had) = self.write(&mut kept, now, &mut round).await;
        self.announcing.store(false, Ordering::SeqCst);
        kept.sds.prune(now, &self.config.sds);
        let oldest = today.saturating_sub(self.config.window_days + 1);
        kept.days.retain(|&day, _| day >= oldest);
        kept.clean.retain(|&day, _| day >= oldest);
        let silent = |p: &DevicePeer| now.saturating_sub(p.last_seen) >= self.config.sds.keep_log;
        let gone: Vec<(SenderId, i64)> =
            kept.peers.iter().filter(|(_, p)| silent(p)).map(|(id, p)| (*id, p.last_seen)).collect();
        for (id, last_seen) in gone {
            // Silent for long is not gone for good: it may be back before the server drops what waits for it.
            self.haunt(&mut kept, id, last_seen);
        }
        kept.peers.retain(|_, p| !silent(p));
        // Only by the mail server's clock: a clock of ours set ahead must not end the wait.
        if let Some(sane) = self.sane_now() {
            kept.ghosts.retain(|_, until| *until > sane);
        }
        // The marks taken for each mail are forgotten after as long as SDS remembers what it delivered.
        let marks_before = now.saturating_sub(self.config.sds.keep_log);
        if self.save(&mut kept, taken, Some(marks_before)).await.is_err() {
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
        let clean = kept.clean.get(&day).copied();
        let announced = news.filter(|news| clean.is_some() && news.answers(clean, day_start(day), DAY_SLACK));
        let mut whole = false;
        for _ in 0..self.config.max_reads {
            if announced.is_some_and(|news| !news.has(&cap.box_id())) {
                whole = true;
                break;
            }
            // Announced: from its round's file or by its group, never by its id. Not answered for by the news: box by box.
            let answer = match announced {
                Some(news) => self.read_listed(news, &cap).await,
                None => self.read_box(&cap.box_id()).await,
            };
            match answer.map_err(|_| ())? {
                BoxAnswer::Absent => {
                    whole = true;
                    break;
                }
                // Gone on the server's word alone: nothing moves, it is asked for again.
                BoxAnswer::Gone(proof) if !cap.gone(&proof) => return Err(()),
                BoxAnswer::Gone(_) => {}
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
            self.look_past(kept, day, index, news).await;
        }
        Ok(())
    }

    /// A box readable before its round (a sign out, a step of a pairing) may come after one that still waits for it,
    /// where the reading stops. The news say so without a request: such a box within [`LOOK_PAST`] of `index`, the
    /// first one missing, is read for what does not wait ([`Self::steps_now`]). It is read again in its turn.
    async fn look_past(&self, kept: &Kept, day: u32, index: u32, news: &Coverage) {
        for index in index + 1..=index + LOOK_PAST {
            if self.signed_out() {
                return;
            }
            let cap = self.cap(day, index).read_cap();
            if news.place(&cap.box_id()) != Some(Place::Early) {
                continue;
            }
            let Ok(BoxAnswer::Record(record)) = self.read_listed(news, &cap).await else { continue };
            let Ok(opened) = cap.open(&record) else { continue };
            let Some(bytes) = Partial::default().push(&opened.plaintext, boxes::room_in(1)) else { continue };
            if self.steps_now(kept, &bytes, Hint { day, index }) {
                let _ = self.hear_signed_out().await;
            }
        }
    }

    /// A box of the channel read at `hint`: its message to SDS, and what that delivers applied.
    async fn take(&self, kept: &mut Kept, cap: &ReadCap, record: &[u8], hint: Hint, round: &mut Round) {
        // Not what an installation of ours wrote (changed on the way, or not a message): skipped.
        let Ok(opened) = cap.open(record) else { return };
        let Some(bytes) = Partial::default().push(&opened.plaintext, boxes::room_in(1)) else { return };
        if self.steps_now(kept, &bytes, hint) {
            let _ = self.hear_signed_out().await;
        }
        let Ok(delivered) = kept.sds.receive(&bytes, Some(hint), self.now(), &self.config.sds) else { return };
        self.apply(kept, delivered, round).await;
    }

    /// The steps of a pairing in a message, taken as soon as its box is read: they do not wait for the message's causal
    /// history like the rest. Two devices wait for each other on them, and a message held back for a missing one (of an
    /// installation the other never heard, or a box that could not be read once) would stop the pairing for up to
    /// [`SdsConfig::pending_max`] (an hour). Each step is taken once, whichever way it comes first. Likewise a sign out
    /// of this installation by another one: `true` if there is one. Nothing of an installation signed out: neither
    /// its steps nor its sign outs.
    fn steps_now(&self, kept: &Kept, bytes: &[u8], hint: Hint) -> bool {
        // Signed by the installation it names, or not a message.
        let Ok(message) = sds::Message::decode(bytes) else { return false };
        let me = kept.sds.me();
        if message.sender == me || kept.signed_off.contains_key(&message.sender) {
            return false;
        }
        let Some(events) = DeviceEvent::decode_all(&message.content) else { return false };
        let mut signed_out = false;
        for event in events {
            match event {
                DeviceEvent::Pair(step) => {
                    log::info!("pairing: read a step in box {}/{}", hint.day, hint.index);
                    self.pair_step(me, message.sender, step, self.now());
                }
                DeviceEvent::Forgotten { id } if id == me => signed_out = true,
                _ => {}
            }
        }
        signed_out
    }

    /// Another installation signed this one out: kept first, then acted on.
    async fn hear_signed_out(&self) -> Result<(), StoreError> {
        if self.signed_out() {
            return Ok(());
        }
        let kept_mark = self.store.with(|s| s.set_meta(SIGNED_OUT, b"1")).await;
        self.signed_out.store(true, Ordering::SeqCst);
        // An unlock waiting for this ([`Self::settle_at_unlock`]) hears it now.
        self.rounds.send_modify(|_| {});
        log::info!("devices: another installation signed this one out");
        kept_mark
    }

    /// `id` was signed out and still writes: nothing of it is taken, and it is told again once a round.
    async fn signed_off_writes(&self, kept: &mut Kept, id: SenderId) -> bool {
        if !kept.signed_off.contains_key(&id) {
            return false;
        }
        if kept.told_again.insert(id) {
            let events: Vec<_> = DeviceEvent::Forgotten { id }.encode().into_iter().collect();
            if self.store.with(move |s| s.queue_device_events(&events)).await.is_err() {
                log::warn!("devices: a sign out could not be queued again");
            }
        }
        true
    }

    /// Reads, once a session, the boxes where the messages pending ones wait for were: by its group one the news
    /// held (`news`) list, by its id one they do not.
    async fn fetch_missing(&self, kept: &mut Kept, round: &mut Round, news: Option<&Coverage>) {
        for (_, hint) in kept.sds.missing() {
            if !self.tried.lock().unwrap_or_else(|e| e.into_inner()).insert(hint) {
                continue;
            }
            let cap = self.cap(hint.day, hint.index).read_cap();
            let answer = match news.filter(|news| news.grouped(&cap.box_id())) {
                Some(news) => self.read_listed(news, &cap).await,
                None => self.read_box(&cap.box_id()).await,
            };
            if let Ok(BoxAnswer::Record(record)) = answer {
                round.read += 1;
                self.take(kept, &cap, &record, hint, round).await;
            }
        }
    }

    /// Applies what other installations did.
    async fn apply(&self, kept: &mut Kept, delivered: Vec<sds::Delivered>, round: &mut Round) {
        let now = self.now();
        for message in delivered {
            // The whole message, whatever it says: a deletion, a sent mail, a sign out of another one.
            if self.signed_off_writes(kept, message.sender).await {
                continue;
            }
            let Some(events) = DeviceEvent::decode_all(&message.content) else { continue };
            for event in events {
                let applied = match event {
                    DeviceEvent::Hello { lane } => {
                        let id = message.sender;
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
                        let taken = self.store.with(held).await;
                        round.held += usize::from(taken.is_ok());
                        taken.map(|()| false)
                    }
                    DeviceEvent::Flags { addr_key, server_id, starred, archived } => {
                        self.flag((message.lamport, message.sender), addr_key, server_id, (starred, archived)).await
                    }
                    DeviceEvent::Name(name) => {
                        let peer = kept.peers.entry(message.sender).or_default();
                        // Shown as it is: nothing that could pass for something else.
                        (peer.name, peer.last_seen) = (shown_name(&name), now);
                        Ok(true)
                    }
                    DeviceEvent::Forgotten { id } => {
                        if id == kept.sds.me() {
                            // Signed out by another installation (never by itself): kept first, then acted on.
                            if message.sender == id { Ok(false) } else { self.hear_signed_out().await.map(|()| false) }
                        } else {
                            // For good, as here ([`Self::forget`]).
                            kept.sds.forget(&id);
                            kept.ghosts.remove(&id);
                            kept.signed_off.insert(id, now.saturating_add(SIGNED_OFF_FOR));
                            Ok(kept.peers.remove(&id).is_some())
                        }
                    }
                    DeviceEvent::Pair(step) => {
                        self.pair_step(kept.sds.me(), message.sender, step, now);
                        Ok(false)
                    }
                    DeviceEvent::Leaving => {
                        // Gone for good, as its own last word: not one that may come back (no ghost), so nothing
                        // waits for it any more.
                        let id = message.sender;
                        if id == kept.sds.me() {
                            Ok(false)
                        } else {
                            kept.sds.forget(&id);
                            kept.ghosts.remove(&id);
                            let gone = kept.peers.remove(&id).is_some();
                            if gone {
                                log::info!("devices: another installation of the profile was deleted; no longer waited for");
                            }
                            Ok(gone)
                        }
                    }
                    DeviceEvent::Read { addr_key, server_id, is_read } => {
                        self.mark((message.lamport, message.sender), addr_key, server_id, (Some(is_read), false)).await
                    }
                    DeviceEvent::Deleted { addr_key, server_id } => {
                        self.mark((message.lamport, message.sender), addr_key, server_id, (None, true)).await
                    }
                    DeviceEvent::Sent(sent) => {
                        let SentEvent { mail, to_addr_key, others } = *sent;
                        kept.announced.push(mail.message_id);
                        // A profile restored here starts from what the server still has, received and sent alike: a
                        // mail sent before the restore comes back only by its copy on the server or a history passed
                        // here, never from what the channel still remembers of the days before.
                        let sent_at = mail.sent_at;
                        self.store
                            .with(move |s| {
                                if s.restored_at()?.is_some_and(|at| sent_at < at) {
                                    return Ok(false);
                                }
                                s.device_sent(&mail, to_addr_key.as_ref(), &others)
                            })
                            .await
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

    /// A step of another installation's pairing. A new device's ask is answered by itself if no pairing goes on here:
    /// only the new device's user starts one. A thief with the 24 words gets no more by asking than a code the user of
    /// this one would have to see on the thief's screen too.
    fn pair_step(&self, me: SenderId, from: SenderId, message: PairMessage, now: i64) {
        let mut encoded = from.to_vec();
        message.encode(&mut encoded);
        let seen: [u8; 32] = sha2::Digest::finalize(<Sha256 as sha2::Digest>::new_with_prefix(&encoded)).into();
        if !lock(&self.pair_seen).insert(seen) {
            return;
        }
        let asks = matches!(message.step, Step::Ask { .. }) && message.fresh(now);
        if asks {
            *lock(&self.asked) = Some((from, message.clone()));
        } else if message.step == Step::Cancel {
            // It gave up before anybody answered it.
            lock(&self.asked).take_if(|(asker, ask)| *asker == from && ask.id == message.id);
        }
        let mut pairing = lock(&self.pairing);
        let free = pairing.as_mut().is_none_or(|going| {
            going.expire(now);
            going.over()
        });
        let refused = asks && free && self.ask_refused(from, now);
        if refused {
            log::info!("pairing: a device asked too often lately; not answered for now");
        }
        if asks && free && !refused {
            log::info!("pairing: a new device asks, answered from here");
            let (answering, _) = Pairing::start(PairRole::Old, me, now);
            *pairing = Some(answering);
            lock(&self.asked).take();
            // From here on the round under way goes at once too, its writes included (the answer).
            self.urgent.send_replace(true);
        }
        if let Some(pairing) = pairing.as_mut() {
            let before = pairing.phase().clone();
            let answer = pairing.receive(from, &message, now);
            if matches!(answer, Some(Step::Offer { .. })) {
                lock(&self.answered_asks).push((from, now));
            }
            if pairing.asked_too_often() && before != Phase::Failed {
                lock(&self.ask_quiet).insert(from, now.saturating_add(pairing::LIFE));
            }
            // An earlier try's steps are told apart by their pairing's id, and left alone.
            log::info!("pairing: step «{}» from another device ({})", message.step.name(), match pairing.owns(&message) {
                true => "of this pairing",
                false => "of another try, left alone",
            });
            if *pairing.phase() != before {
                log::info!("pairing: now {}", phase_name(pairing.phase()));
            }
            self.say(pairing, answer);
        }
    }

    /// Whether an ask of `from` goes unanswered: it asked too often in a pairing, or too many asks were answered
    /// lately or in the last day.
    fn ask_refused(&self, from: SenderId, now: i64) -> bool {
        let mut quiet = lock(&self.ask_quiet);
        quiet.retain(|_, until| *until > now);
        let mut answered = lock(&self.answered_asks);
        answered.retain(|(_, at)| now.saturating_sub(*at) < DAY);
        let lately = |(_, at): &&(SenderId, i64)| now.saturating_sub(*at) < pairing::LIFE;
        let by_it = answered.iter().filter(lately).filter(|(id, _)| *id == from).count();
        let in_all = answered.iter().filter(lately).count();
        quiet.contains_key(&from) || by_it >= ASKS_PER_DEVICE || in_all >= ASKS_IN_ALL || answered.len() >= ASKS_PER_DAY
    }

    /// A read mark or a deletion from another installation, if newer than the last one taken for that mail.
    async fn mark(
        &self,
        (lamport, sender): (u64, SenderId),
        addr_key: [u8; 32],
        server_id: String,
        (is_read, deleted): (Option<bool>, bool),
    ) -> Result<bool, StoreError> {
        let now = self.now();
        let sid = server_id.clone();
        // One from the same message as the last taken comes after it in that message: it counts too (and is taken).
        let newer = move |s: &LocalStore| s.device_mark_newer(&addr_key, &sid, MarkKind::Read, (lamport, &sender), now);
        let newer = self.store.with(newer).await?;
        // A deletion always counts: nothing undeletes from another installation.
        if !newer && !deleted {
            return Ok(false);
        }
        // An older one that deletes: only the deletion counts.
        let is_read = is_read.filter(|_| newer);
        let sid = server_id.clone();
        let found = self.store.with(move |s| s.device_mark(&addr_key, &sid, is_read, deleted)).await?;
        if !found {
            let mark = WaitingMark { is_read, deleted, ..WaitingMark::default() };
            self.store.with(move |s| s.device_wait(&addr_key, &server_id, mark, now)).await?;
        }
        Ok(found)
    }

    /// A star or an archiving from another installation, if newer than the last one taken for that mail.
    async fn flag(
        &self,
        (lamport, sender): (u64, SenderId),
        addr_key: [u8; 32],
        server_id: String,
        (starred, archived): (Option<bool>, Option<bool>),
    ) -> Result<bool, StoreError> {
        let now = self.now();
        // Each of the two on its own, and one from the same message as the last taken (it comes after it) counts.
        let sid = server_id.clone();
        let newer = move |s: &LocalStore| {
            let newer = |flag: Option<bool>, kind: MarkKind| -> Result<Option<bool>, StoreError> {
                let taken = flag.is_some() && s.device_mark_newer(&addr_key, &sid, kind, (lamport, &sender), now)?;
                Ok(flag.filter(|_| taken))
            };
            Ok((newer(starred, MarkKind::Starred)?, newer(archived, MarkKind::Archived)?))
        };
        let (starred, archived) = self.store.with(newer).await?;
        if starred.is_none() && archived.is_none() {
            return Ok(false);
        }
        let sid = server_id.clone();
        let found = self.store.with(move |s| s.device_flags(&addr_key, &sid, starred, archived)).await?;
        if !found {
            let mark = WaitingMark { starred, archived, ..WaitingMark::default() };
            self.store.with(move |s| s.device_wait(&addr_key, &server_id, mark, now)).await?;
        }
        Ok(found)
    }

    /// The marks for mails not here before, kept in the store: applied to those stored since by a way that did not
    /// take them already (the mail is stored with them, `store::devices`), and forgotten after
    /// [`DevicesConfig::mark_wait`].
    async fn retry_waiting(&self, now: i64) {
        let forget_before = now.saturating_sub(self.config.mark_wait);
        if self.store.with(move |s| s.device_waiting_retry(forget_before)).await.is_err() {
            log::warn!("devices: the marks waiting for their mail could not be applied; tried again later");
        }
    }

    /// A bono lane for this installation: one no other installation announced. Of two that chose the same, the
    /// one with the higher id chooses again (nothing uses the lane yet, so it can).
    fn choose_lane(&self, kept: &mut Kept) {
        let me = kept.sds.me();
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
        // Before the steps leave the outbox: the last one of a pairing (its end) goes at once too.
        // And a sign out, until it is written.
        self.pair_write.store(self.pairing_active() || self.telling.load(Ordering::SeqCst), Ordering::SeqCst);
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
                self.note_own_marks(kept, &content, now).await;
                let message = kept.sds.create(&content, now, &self.config.sds);
                content = Zeroizing::new(Vec::new());
                // Not written now: SDS has it as not yet published, and it goes at the next round.
                if let Some(hint) = self.publish(kept, &message.encode(), round).await {
                    kept.sds.published(&message.id, hint, now);
                    published_any = true;
                }
            }
        }
        if published_any {
            self.telling.store(false, Ordering::SeqCst);
        }
        if kept.sds.owes_ack() && !published_any {
            let sync = kept.sds.create(&[], now, &self.config.sds);
            let _ = self.publish(kept, &sync.encode(), round).await;
        }
        (taken, told, had)
    }

    /// Our own marks in a message about to be created: an older one from another installation does not undo them.
    async fn note_own_marks(&self, kept: &Kept, content: &[u8], now: i64) {
        let (lamport, me) = (kept.sds.next_lamport(now), kept.sds.me());
        let mut marks = Vec::new();
        for event in DeviceEvent::decode_all(content).unwrap_or_default() {
            match event {
                DeviceEvent::Read { addr_key, server_id, .. } | DeviceEvent::Deleted { addr_key, server_id } => {
                    marks.push((addr_key, server_id, MarkKind::Read));
                }
                DeviceEvent::Flags { addr_key, server_id, starred, archived } => {
                    let kinds = [(starred, MarkKind::Starred), (archived, MarkKind::Archived)];
                    for (_, kind) in kinds.into_iter().filter(|(flag, _)| flag.is_some()) {
                        marks.push((addr_key, server_id.clone(), kind));
                    }
                }
                _ => {}
            }
        }
        if marks.is_empty() {
            return;
        }
        if self.store.with(move |s| s.device_marks_own(&marks, (lamport, &me), now)).await.is_err() {
            log::warn!("devices: the marks made here could not be kept");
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
            // Never after the farewell, nor once signed out (a taken box read below may say so).
            let left = self.left.load(Ordering::SeqCst) && !self.leaving.load(Ordering::SeqCst);
            if left || self.signed_out() {
                return None;
            }
            let sealed = cap.seal(&random_bytes(), piece).ok()?;
            let record = bytes::Bytes::from(sealed.record);
            let Some(answer) = self.write_box(&sealed.id, record).await else {
                if self.pairing_active() {
                    log::info!("pairing: box {day}/{index} could not be written; tried again at the next round");
                }
                return None;
            };
            let exists = answer.status == 409
                && serde_json::from_slice::<serde_json::Value>(&answer.body).is_ok_and(|v| v["error"] == BOX_EXISTS);
            let hint = Hint { day, index };
            if self.pairing_active() {
                log::info!("pairing: box {day}/{index} written, answer {}", answer.status);
            }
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
            match self.read_box(&sealed.id).await {
                Ok(BoxAnswer::Record(record)) => {
                    if read.open(&record).is_ok_and(|opened| opened.plaintext.as_slice() == piece.as_slice()) {
                        kept.days.insert(day, index + 1);
                        return Some(hint);
                    }
                    round.read += 1;
                    round.conflicts += 1;
                    self.take(kept, &read, &record, hint, round).await;
                }
                Ok(BoxAnswer::Gone(proof)) if read.gone(&proof) => {}
                // Taken, and not readable yet (it waits for the server's round) or not now: it is not skipped, or what
                // the other installation wrote there would never be read here (the old
                // device's «ready» lost so). Read and written again at the next round.
                // Or said to be gone without proof.
                Ok(BoxAnswer::Absent | BoxAnswer::Gone(_)) | Err(_) => {
                    if self.pairing_active() {
                        log::info!("pairing: box {day}/{index} taken and not readable yet; read at the next round");
                    }
                    return None;
                }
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
