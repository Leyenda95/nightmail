//! Scalable Data Sync: knowing which messages of a group are missing, in the style of Logos'
//! SDS (its specification, not its code nor its network). Transport-agnostic: `mail::devices` carries the messages in
//! the profile's private boxes.
//!
//! Every participant (here: an installation of the profile) keeps a **log** of the messages it has delivered. Each
//! message it sends carries:
//!
//! - its **Lamport clock** (`lamport`): the time now in milliseconds, or one more than the highest it has seen if that
//!   is later. Messages sort causally, and a participant that joins late, or comes back after the boxes it missed
//!   expired, does not sort before what the others said long ago (as the specification says);
//! - a **causal history**: the ids of the last [`HISTORY`] messages of its log, each with a *retrieval hint* ([`Hint`],
//!   where the message can be read again). A receiver that lacks one of them holds the message back (the **pending**
//!   buffer) until the missing one arrives, is fetched by its hint, or [`SdsConfig::pending_max`] passes (then it is
//!   delivered anyway: that dependency is taken as lost, as the specification says);
//! - a **Bloom filter** of the ids in its log (the last [`SdsConfig::bloom_window`]): what it has, in [`BLOOM_BYTES`].
//!
//! The sender keeps what it sent in an **outgoing** buffer until every active participant has acknowledged it: an id in
//! a received message's causal history is a sure acknowledgement; an id in its Bloom filter, a probable one (taken
//! after [`SdsConfig::bloom_acks`] messages of that participant say so, against the filter's false positives). What is
//! not acknowledged is published again every [`SdsConfig::resend_after`], so a participant away for longer than the
//! boxes are kept still gets it. A participant not heard from for [`SdsConfig::peer_active`] is no longer waited for.
//!
//! Messages without content (**sync messages**) carry only the history and the filter: they acknowledge, are never
//! acknowledged, logged or sent again, and are sent only when something received has not been acknowledged yet
//! ([`State::owes_ack`]), so two participants never answer each other for ever.
//!
//! **Who writes**. Every participant has a signing key of its own (Ed25519), drawn with its
//! state and never told. Each message carries the public half and a signature over all of it, and the participant's
//! id is a hash of that public key: nobody writes in another participant's name, whatever else they share with it, and
//! there is no first use to trust. A message's id is a hash of what it says (key, clock, history, filter, content), so
//! it cannot be worked out before the message exists, nor given to another message. A message that fails any of the
//! three is not well formed ([`Message::decode`]).
//!
//! Wire format ([`Message::encode`]): `version (1) ‖ key (32) ‖ id (16) ‖ lamport (8, BE) ‖ n (1) ‖ n × (id (16) ‖
//! day (4, BE) ‖ index (4, BE)) ‖ bloom (512) ‖ length (2, BE) ‖ content ‖ signature (64)`. At most [`OVERHEAD`] bytes
//! around the content.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub type MessageId = [u8; 16];
/// Who sends: a hash of the participant's public signing key ([`sender_of`]).
pub type SenderId = [u8; 16];
/// A participant's public signing key.
pub type SenderKey = [u8; 32];

/// Ids of the causal history in each message.
pub const HISTORY: usize = 8;
/// Bytes of the Bloom filter in each message: 4096 bits.
pub const BLOOM_BYTES: usize = 512;
const BLOOM_BITS: usize = BLOOM_BYTES * 8;
const BLOOM_HASHES: usize = 5;
const VERSION: u8 = 2;
const HINT_ENTRY: usize = 16 + 4 + 4;
const HEAD: usize = 1 + 32 + 16 + 8 + 1;
const SIGNATURE: usize = 64;
/// Most bytes a message adds to its content.
pub const OVERHEAD: usize = HEAD + HISTORY * HINT_ENTRY + BLOOM_BYTES + 2 + SIGNATURE;
const ID_DOMAIN: &[u8] = b"nightmail/sds/id/v2";
const SENDER_DOMAIN: &[u8] = b"nightmail/sds/sender/v2";
const SIGN_DOMAIN: &[u8] = b"nightmail/sds/sign/v2";
/// A Lamport clock is the time in milliseconds: one further ahead of this participant's time than this is not taken
/// (a huge one would be every clock's value for ever).
const LAMPORT_AHEAD: u64 = 24 * 3600 * 1000;

/// The id of the participant that signs with `key`.
pub fn sender_of(key: &SenderKey) -> SenderId {
    let digest = Sha256::new().chain_update(SENDER_DOMAIN).chain_update(key).finalize();
    digest[..16].try_into().expect("16 of 32 bytes")
}
const BLOOM_DOMAIN: &[u8] = b"nightmail/sds/bloom/v1";

/// A message that is not well formed. It never says what is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SdsError;

/// Where a message can be read again: the day of the profile's channel and the box's position in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Hint {
    pub day: u32,
    pub index: u32,
}

/// A Bloom filter of message ids.
#[derive(Clone, PartialEq, Eq)]
pub struct Bloom(Box<[u8; BLOOM_BYTES]>);

impl Default for Bloom {
    fn default() -> Self {
        Self(Box::new([0; BLOOM_BYTES]))
    }
}

impl std::fmt::Debug for Bloom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bloom({} bits set)", self.0.iter().map(|b| b.count_ones()).sum::<u32>())
    }
}

fn bloom_bits(id: &MessageId) -> [usize; BLOOM_HASHES] {
    let hash = Sha256::new().chain_update(BLOOM_DOMAIN).chain_update(id).finalize();
    // 4096 bits: 12 bits of each pair of bytes, uniform.
    std::array::from_fn(|i| usize::from(u16::from_be_bytes([hash[2 * i], hash[2 * i + 1]])) % BLOOM_BITS)
}

impl Bloom {
    pub fn insert(&mut self, id: &MessageId) {
        for bit in bloom_bits(id) {
            self.0[bit / 8] |= 1 << (bit % 8);
        }
    }

    pub fn contains(&self, id: &MessageId) -> bool {
        bloom_bits(id).iter().all(|&bit| self.0[bit / 8] & (1 << (bit % 8)) != 0)
    }
}

/// One message of the group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Its sender's public key, and the id that follows from it.
    pub key: SenderKey,
    pub sender: SenderId,
    pub id: MessageId,
    pub lamport: u64,
    pub history: Vec<(MessageId, Hint)>,
    pub bloom: Bloom,
    pub content: Zeroizing<Vec<u8>>,
    /// Its sender's, over everything else.
    pub signature: [u8; SIGNATURE],
}

impl Message {
    /// What the signature covers: all but the signature itself.
    fn signed(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(OVERHEAD + self.content.len()));
        out.push(VERSION);
        out.extend_from_slice(&self.key);
        out.extend_from_slice(&self.id);
        self.put_rest(&mut out);
        out
    }

    /// The id its content gives it.
    fn id_of(&self) -> MessageId {
        let mut rest = Zeroizing::new(Vec::with_capacity(OVERHEAD + self.content.len()));
        self.put_rest(&mut rest);
        let digest = Sha256::new().chain_update(ID_DOMAIN).chain_update(self.key).chain_update(&*rest).finalize();
        digest[..16].try_into().expect("16 of 32 bytes")
    }

    pub fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut out = self.signed();
        out.extend_from_slice(&self.signature);
        out
    }

    /// Everything after the id and before the signature.
    fn put_rest(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.lamport.to_be_bytes());
        let history = &self.history[..self.history.len().min(HISTORY)];
        out.push(u8::try_from(history.len()).expect("at most HISTORY"));
        for (id, hint) in history {
            out.extend_from_slice(id);
            out.extend_from_slice(&hint.day.to_be_bytes());
            out.extend_from_slice(&hint.index.to_be_bytes());
        }
        out.extend_from_slice(self.bloom.0.as_ref());
        let length = u16::try_from(self.content.len()).expect("content checked by its builder");
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&self.content);
    }

    /// A message as its sender wrote it: well formed, with the id its content gives it and signed by the key it names.
    pub fn decode(bytes: &[u8]) -> Result<Self, SdsError> {
        let message = Self::parse(bytes)?;
        let key = VerifyingKey::from_bytes(&message.key).map_err(|_| SdsError)?;
        let body = bytes.len().checked_sub(SIGNATURE).and_then(|end| bytes.get(..end)).ok_or(SdsError)?;
        let signed = Zeroizing::new([SIGN_DOMAIN, body].concat());
        key.verify_strict(&signed, &Signature::from_bytes(&message.signature)).map_err(|_| SdsError)?;
        if message.id != message.id_of() {
            return Err(SdsError);
        }
        Ok(message)
    }

    /// [`Self::decode`] without its checks: only for bytes that passed them before (the pending buffer).
    fn parse(bytes: &[u8]) -> Result<Self, SdsError> {
        let mut rest = bytes;
        let mut take = |n: usize| -> Result<&[u8], SdsError> {
            let (head, tail) = rest.split_at_checked(n).ok_or(SdsError)?;
            rest = tail;
            Ok(head)
        };
        if take(1)? != [VERSION] {
            return Err(SdsError);
        }
        let key: SenderKey = take(32)?.try_into().map_err(|_| SdsError)?;
        let id: MessageId = take(16)?.try_into().map_err(|_| SdsError)?;
        let lamport = u64::from_be_bytes(take(8)?.try_into().map_err(|_| SdsError)?);
        let n = usize::from(take(1)?[0]);
        if n > HISTORY {
            return Err(SdsError);
        }
        let mut history = Vec::with_capacity(n);
        for _ in 0..n {
            let entry = take(HINT_ENTRY)?;
            let id: MessageId = entry[..16].try_into().map_err(|_| SdsError)?;
            let day = u32::from_be_bytes(entry[16..20].try_into().map_err(|_| SdsError)?);
            let index = u32::from_be_bytes(entry[20..24].try_into().map_err(|_| SdsError)?);
            history.push((id, Hint { day, index }));
        }
        let bloom = Bloom(Box::new(take(BLOOM_BYTES)?.try_into().map_err(|_| SdsError)?));
        let length = usize::from(u16::from_be_bytes(take(2)?.try_into().map_err(|_| SdsError)?));
        let content = Zeroizing::new(take(length)?.to_vec());
        let signature: [u8; SIGNATURE] = take(SIGNATURE)?.try_into().map_err(|_| SdsError)?;
        if !rest.is_empty() {
            return Err(SdsError);
        }
        Ok(Self { key, sender: sender_of(&key), id, lamport, history, bloom, content, signature })
    }
}

/// How long things are kept and waited for, in seconds. Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SdsConfig {
    /// A message whose history is not all here is delivered anyway after this long.
    pub pending_max: i64,
    /// What is not acknowledged by every active participant is published again after this long (less than the
    /// seven days a box is kept).
    pub resend_after: i64,
    /// What we sent is given up after this long, acknowledged or not.
    pub keep_outgoing: i64,
    /// Ids delivered are remembered this long (duplicates of something sent again are recognised).
    pub keep_log: i64,
    /// The ids of the last this long go in the Bloom filter.
    pub bloom_window: i64,
    /// A participant not heard from for this long is no longer waited for.
    pub peer_active: i64,
    /// Messages of a participant whose filter holds an id before it counts as acknowledged by it.
    pub bloom_acks: u8,
}

const DAY: i64 = 24 * 3600;

impl Default for SdsConfig {
    fn default() -> Self {
        Self {
            pending_max: 3600,
            resend_after: 3 * DAY,
            keep_outgoing: 30 * DAY,
            keep_log: 45 * DAY,
            bloom_window: 10 * DAY,
            peer_active: 30 * DAY,
            bloom_acks: 2,
        }
    }
}

/// A message in the log: delivered here, or ours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub id: MessageId,
    pub sender: SenderId,
    pub lamport: u64,
    pub hint: Option<Hint>,
    pub at: i64,
}

/// A message held back until its history is here.
#[derive(Clone, PartialEq, Eq)]
pub struct Pending {
    pub id: MessageId,
    pub bytes: Zeroizing<Vec<u8>>,
    pub first_seen: i64,
    pub hint: Option<Hint>,
}

/// A message of ours waiting to be acknowledged.
#[derive(Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub id: MessageId,
    pub bytes: Zeroizing<Vec<u8>>,
    pub created_at: i64,
    /// `None` until a box holds it.
    pub published_at: Option<i64>,
    /// Participants that surely have it.
    pub acked_by: Vec<SenderId>,
    /// Messages of each participant whose filter held it.
    pub bloom_hits: Vec<(SenderId, u8)>,
}

/// Another participant, and when it was last heard from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub id: SenderId,
    pub last_seen: i64,
}

/// One participant's SDS state as it is kept between runs, piece by piece (`store::devices`, in tables of its own):
/// [`State::saved`] and [`State::from_saved`].
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Saved {
    /// This participant's signing key (the secret half): who it is.
    pub key: Zeroizing<[u8; 32]>,
    pub lamport: u64,
    pub owes_ack: bool,
    pub log: Vec<LogEntry>,
    pub pending: Vec<Pending>,
    pub outgoing: Vec<Outgoing>,
    pub peers: Vec<Peer>,
}

/// A message ready for the application.
#[derive(Debug)]
pub struct Delivered {
    pub sender: SenderId,
    pub id: MessageId,
    pub lamport: u64,
    pub content: Zeroizing<Vec<u8>>,
}

/// One participant's SDS state, kept between runs ([`Saved`]).
#[derive(Clone)]
pub struct State {
    key: Zeroizing<[u8; 32]>,
    me: SenderId,
    lamport: u64,
    log: Vec<LogEntry>,
    pending: Vec<Pending>,
    outgoing: Vec<Outgoing>,
    peers: Vec<Peer>,
    owes_ack: bool,
}

impl State {
    /// A new participant that signs with the secret `key` (random).
    pub fn new(key: [u8; 32]) -> Self {
        let key = Zeroizing::new(key);
        Self {
            me: sender_of(&SigningKey::from_bytes(&key).verifying_key().to_bytes()),
            key,
            lamport: 0,
            log: Vec::new(),
            pending: Vec::new(),
            outgoing: Vec::new(),
            peers: Vec::new(),
            owes_ack: false,
        }
    }

    /// The state as it is kept.
    pub fn saved(&self) -> Saved {
        Saved {
            key: self.key.clone(),
            lamport: self.lamport,
            owes_ack: self.owes_ack,
            log: self.log.clone(),
            pending: self.pending.clone(),
            outgoing: self.outgoing.clone(),
            peers: self.peers.clone(),
        }
    }

    /// The state kept by [`Self::saved`].
    pub fn from_saved(saved: Saved) -> Self {
        let Saved { key, lamport, owes_ack, log, pending, outgoing, peers } = saved;
        let me = sender_of(&SigningKey::from_bytes(&key).verifying_key().to_bytes());
        Self { key, me, lamport, log, pending, outgoing, peers, owes_ack }
    }

    pub fn me(&self) -> SenderId {
        self.me
    }

    /// The Lamport clock a message created at `now` (seconds) will carry: never behind the time, never behind what was
    /// seen.
    pub fn next_lamport(&self, now: i64) -> u64 {
        let millis = u64::try_from(now).unwrap_or(0).saturating_mul(1000);
        millis.max(self.lamport.saturating_add(1))
    }

    fn known(&self, id: &MessageId) -> bool {
        self.log.iter().any(|e| &e.id == id)
    }

    fn history(&self) -> Vec<(MessageId, Hint)> {
        let mut entries: Vec<&LogEntry> = self.log.iter().filter(|e| e.hint.is_some()).collect();
        entries.sort_by(|a, b| (b.lamport, b.id).cmp(&(a.lamport, a.id)));
        entries.iter().take(HISTORY).map(|e| (e.id, e.hint.unwrap_or_default())).collect()
    }

    fn bloom(&self, now: i64, config: &SdsConfig) -> Bloom {
        let mut bloom = Bloom::default();
        for entry in self.log.iter().filter(|e| now.saturating_sub(e.at) < config.bloom_window) {
            bloom.insert(&entry.id);
        }
        bloom
    }

    /// A new message with `content` (empty: a sync message). One with content waits in the outgoing buffer until it is
    /// acknowledged; [`Self::published`] once a box holds it.
    pub fn create(&mut self, content: &[u8], now: i64, config: &SdsConfig) -> Message {
        self.lamport = self.next_lamport(now);
        let signer = SigningKey::from_bytes(&self.key);
        let mut message = Message {
            key: signer.verifying_key().to_bytes(),
            sender: self.me,
            id: MessageId::default(),
            lamport: self.lamport,
            history: self.history(),
            bloom: self.bloom(now, config),
            content: Zeroizing::new(content.to_vec()),
            signature: [0; SIGNATURE],
        };
        // The clock goes up with every message, so no two of one participant say the same.
        message.id = message.id_of();
        let id = message.id;
        let signed = Zeroizing::new([SIGN_DOMAIN, &message.signed()[..]].concat());
        message.signature = signer.sign(&signed).to_bytes();
        if !content.is_empty() {
            self.outgoing.push(Outgoing {
                id,
                bytes: message.encode(),
                created_at: now,
                published_at: None,
                acked_by: Vec::new(),
                bloom_hits: Vec::new(),
            });
            self.log.push(LogEntry { id, sender: self.me, lamport: self.lamport, hint: None, at: now });
        }
        self.owes_ack = false;
        message
    }

    /// Our message `id` goes once and is not kept: never sent again, nor named in a later one's history. The clock stays
    /// past it.
    pub fn once(&mut self, id: &MessageId) {
        self.outgoing.retain(|out| &out.id != id);
        self.log.retain(|entry| &entry.id != id);
    }

    /// A box at `hint` now holds our message `id` (new, or sent again).
    pub fn published(&mut self, id: &MessageId, hint: Hint, now: i64) {
        if let Some(out) = self.outgoing.iter_mut().find(|o| &o.id == id) {
            out.published_at = Some(now);
        }
        if let Some(entry) = self.log.iter_mut().find(|e| &e.id == id) {
            entry.hint = Some(hint);
        }
    }

    /// A message read from the group at `hint` (`None`: not from a box). What it acknowledges is taken; what is now
    /// deliverable (it, or pending ones it completed) comes back in causal order.
    pub fn receive(&mut self, bytes: &[u8], hint: Option<Hint>, now: i64, config: &SdsConfig) -> Result<Vec<Delivered>, SdsError> {
        let message = Message::decode(bytes)?;
        let ahead = u64::try_from(now).unwrap_or(0).saturating_mul(1000).saturating_add(LAMPORT_AHEAD);
        if message.lamport > ahead {
            // A clock from far in the future: dropped whole, before it moves ours.
            return Ok(Vec::new());
        }
        if message.sender == self.me {
            // Ours, read back: where it is.
            if let (Some(hint), Some(entry)) = (hint, self.log.iter_mut().find(|e| e.id == message.id)) {
                entry.hint.get_or_insert(hint);
            }
            return Ok(Vec::new());
        }
        match self.peers.iter_mut().find(|p| p.id == message.sender) {
            Some(peer) => peer.last_seen = peer.last_seen.max(now),
            None => self.peers.push(Peer { id: message.sender, last_seen: now }),
        }
        self.take_acks(&message, now, config);
        self.lamport = self.lamport.max(message.lamport);
        if message.content.is_empty() || self.known(&message.id) || self.pending.iter().any(|p| p.id == message.id) {
            return Ok(Vec::new());
        }
        self.pending.push(Pending { id: message.id, bytes: Zeroizing::new(bytes.to_vec()), first_seen: now, hint });
        Ok(self.release(now, config))
    }

    /// Acknowledgements in a message of another participant.
    fn take_acks(&mut self, message: &Message, now: i64, config: &SdsConfig) {
        let from = message.sender;
        for out in &mut self.outgoing {
            if out.acked_by.contains(&from) {
                continue;
            }
            if message.history.iter().any(|(id, _)| id == &out.id) {
                out.acked_by.push(from);
            } else if message.bloom.contains(&out.id) {
                let hits = match out.bloom_hits.iter_mut().find(|(peer, _)| peer == &from) {
                    Some((_, hits)) => hits,
                    None => {
                        out.bloom_hits.push((from, 0));
                        &mut out.bloom_hits.last_mut().expect("just pushed").1
                    }
                };
                *hits = hits.saturating_add(1);
                if *hits >= config.bloom_acks {
                    out.acked_by.push(from);
                }
            }
        }
        let active = self.active_peers(now, config);
        self.outgoing.retain(|out| active.is_empty() || !active.iter().all(|peer| out.acked_by.contains(peer)));
    }

    /// Moves to the log what has its history (or waited long enough), in causal order.
    fn release(&mut self, now: i64, config: &SdsConfig) -> Vec<Delivered> {
        let mut delivered = Vec::new();
        loop {
            let ready = self.pending.iter().position(|p| {
                let Ok(m) = Message::parse(&p.bytes) else { return true };
                now.saturating_sub(p.first_seen) >= config.pending_max
                    || m.history.iter().all(|(id, _)| self.known(id) || id == &m.id)
            });
            let Some(at) = ready else { break };
            let pending = self.pending.swap_remove(at);
            let Ok(m) = Message::parse(&pending.bytes) else { continue };
            if self.known(&m.id) {
                continue;
            }
            self.log.push(LogEntry { id: m.id, sender: m.sender, lamport: m.lamport, hint: pending.hint, at: now });
            self.owes_ack = true;
            delivered.push(Delivered { sender: m.sender, id: m.id, lamport: m.lamport, content: m.content });
        }
        delivered.sort_by_key(|d| (d.lamport, d.id));
        delivered
    }

    /// Forgets a participant: its acknowledgements are not waited for, unless it is heard from again.
    pub fn forget(&mut self, id: &SenderId) {
        self.peers.retain(|p| &p.id != id);
    }

    /// What pending messages wait for and where it can be read: worth fetching.
    pub fn missing(&self) -> Vec<(MessageId, Hint)> {
        let mut missing = Vec::new();
        for pending in &self.pending {
            let Ok(m) = Message::parse(&pending.bytes) else { continue };
            for (id, hint) in m.history {
                if !self.known(&id) && !missing.iter().any(|(known, _)| known == &id) {
                    missing.push((id, hint));
                }
            }
        }
        missing
    }

    /// Delivers what waited long enough for its history ([`SdsConfig::pending_max`]).
    pub fn release_due(&mut self, now: i64, config: &SdsConfig) -> Vec<Delivered> {
        self.release(now, config)
    }

    /// The participants heard from lately, other than us.
    pub fn active_peers(&self, now: i64, config: &SdsConfig) -> Vec<SenderId> {
        self.peers.iter().filter(|p| now.saturating_sub(p.last_seen) < config.peer_active).map(|p| p.id).collect()
    }

    /// Our messages to publish (again): never published yet, or not acknowledged by an active participant
    /// [`SdsConfig::resend_after`] after the last time. Their id and bytes.
    pub fn due(&self, now: i64, config: &SdsConfig) -> Vec<(MessageId, Zeroizing<Vec<u8>>)> {
        let active = self.active_peers(now, config);
        self.outgoing
            .iter()
            .filter(|out| match out.published_at {
                None => true,
                Some(at) => {
                    now.saturating_sub(at) >= config.resend_after && active.iter().any(|p| !out.acked_by.contains(p))
                }
            })
            .map(|out| (out.id, out.bytes.clone()))
            .collect()
    }

    /// Something received has not been acknowledged by a message of ours yet.
    pub fn owes_ack(&self) -> bool {
        self.owes_ack
    }

    /// Our messages not yet acknowledged by every active participant.
    #[cfg(test)]
    pub fn unacknowledged(&self) -> usize {
        self.outgoing.len()
    }

    /// Forgets what is too old to matter.
    pub fn prune(&mut self, now: i64, config: &SdsConfig) {
        self.log.retain(|e| now.saturating_sub(e.at) < config.keep_log);
        self.outgoing.retain(|o| now.saturating_sub(o.created_at) < config.keep_outgoing);
        self.peers.retain(|p| now.saturating_sub(p.last_seen) < config.keep_log);
    }
}

#[cfg(test)]
mod tests;
