//! Private boxes ("casilleros privados"): conversation channels the mail server cannot tell apart
//! nor link, by blinding keys and handing out capabilities.
//!
//! A channel is a sequence of boxes written by one party and read by whoever holds its read capability:
//!
//! - **Write capability** ([`WriteCap`]): the channel's root secret `a` (an Ed25519 scalar) and the ratchet state
//!   `H`. **Read capability** ([`ReadCap`]): the root public key `P = a·B` and the same state. The read capability
//!   is what travels to the other party; nobody can write with it.
//! - **Each box** takes its values from the state with HKDF-SHA256 (`info` = `"nightmail/box/v2/" ‖ label ‖ P`): a
//!   blinding factor `k`, an encryption key, a nonce key, a collect secret, and the next state. Its **id** is the
//!   blinded public key `k·P`. The state then moves on: an old state cannot be worked out from a newer one.
//! - Without the state, `k` is unknown and uniformly random, so `k·P` is a random point: the server (or anyone)
//!   cannot tell that two ids belong to one channel, nor whose they are ([`tests`] check what can be checked).
//! - **One writer:** the box is signed with the blinded secret `k·a`, whose public key is the id itself. The server
//!   checks an ordinary Ed25519 signature against the id and learns nothing else; a reader knows `k` and `P` but not
//!   `a`, so it cannot sign.
//! - **Handed to the writer, by periods** ([`WriteCap::offer`], [`WriteCap::for_period`]): in a conversation it is the
//!   reader who makes the channel, from its seed, and gives it to the writer. Each week has a state of its own.
//! - **Content:** ChaCha20-Poly1305 under the box's key, the nonce derived from the nonce key and the plaintext (the
//!   same box sealed twice gives the same bytes; two different contents never share a nonce). Always
//!   [`BOX_PLAINTEXT`] bytes: every box is [`RECORD_LENGTH`] bytes, the smallest mailbox envelope.
//! - **Collect secret:** the record carries `SHA-256("nightmail/box-collect/v1" ‖ id ‖ secret)`; a reader shows the
//!   secret to have the box deleted once it has it. **Tombstone:** the writer's signature that deletes it early.
//! - **Key commitment:** that same collect tag is what ties a record to one key. The collect secret and the
//!   encryption key come from the same state and root by HKDF, and the id from them too, so a tag that is the one the
//!   reader works out says the record was made for this state, hence for this key: ChaCha20-Poly1305 alone would let
//!   one ciphertext open under two keys. A reader compares it in constant time before it decrypts anything
//!   ([`ReadCap::open`]); every writer has always written it ([`WriteCap::seal`]). The record gains no byte.
//! - **Send stamp:** a box written with one names the stamp's key in the record and brings that key's signature
//!   over the box's id ([`stamp_for`]): the stamp is good for that box only.
//!
//! - **Read by groups** ([`Group`], [`ReadCap::find_in`]): a box the server announces is not asked for
//!   by its id but with the group of 20 the server put it in, whole. Each slot of the answer is sealed under its own
//!   box's id, so a reader opens only its own, and gets there what the box's own path would give: the record, or
//!   what deleted the box. The record is then opened as ever ([`ReadCap::open`]). The boxes of a whole round come in
//!   slots like those, under a domain of their own ([`ReadCap::find_in_round`]).
//!
//! Record layout and the server's side: `apps/server/src/boxes/format.ts`. Vectors:
//! `packages/test-vectors/crypto/box.json` (written by the tests here, checked by the server's).

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::{Scalar, clamp_integer};
use curve25519_dalek::traits::IsIdentity;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use hkdf::Hkdf;
use sha2::{Digest, Sha256, Sha512};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

#[cfg(test)]
use crate::crypto::fill_random;

/// Bytes of a box as the server stores it: the smallest mailbox envelope (62 + 4096).
pub const RECORD_LENGTH: usize = 4158;
const BIND_LENGTH: usize = 32;
const COLLECT_TAG_LENGTH: usize = 32;
const SIGNATURE_LENGTH: usize = 64;
const NONCE_LENGTH: usize = 12;
const TAG_LENGTH: usize = 16;
const SIGNATURE_START: usize = BIND_LENGTH + COLLECT_TAG_LENGTH;
const NONCE_START: usize = SIGNATURE_START + SIGNATURE_LENGTH;
const CIPHERTEXT_START: usize = NONCE_START + NONCE_LENGTH;
/// Bytes of plaintext in every box.
pub const BOX_PLAINTEXT: usize = RECORD_LENGTH - CIPHERTEXT_START - TAG_LENGTH;
/// Bytes of a read capability: root public key and state.
pub const READ_CAP_LENGTH: usize = 64;

/// What a box's values are derived under. `v2`: channels that only ever travelled inside the post-quantum envelope
/// (`crate::envelope`) or another box; the records and what the server checks are as before ([`RECORD_DOMAIN`]).
const KDF_DOMAIN: &[u8] = b"nightmail/box/v2/";
const RECORD_DOMAIN: &[u8] = b"nightmail/box/v1";
const TOMBSTONE_DOMAIN: &[u8] = b"nightmail/box-tombstone/v1";
const COLLECT_DOMAIN: &[u8] = b"nightmail/box-collect/v1";
const STAMP_FOR_DOMAIN: &[u8] = b"nightmail/box-stamp/v1";
const ROOT_DOMAIN: &[u8] = b"nightmail/box/root/v1";
const SIGN_DOMAIN: &[u8] = b"nightmail/box/sign-nonce/v1";

/// A box or a capability that is not what it should be. It never says which check failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxError;

impl std::fmt::Display for BoxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid private box")
    }
}

impl std::error::Error for BoxError {}

/// HKDF-SHA256 of the state for one label.
fn expand(state: &[u8; 32], root: &[u8; 32], label: &[u8], out: &mut [u8]) {
    let info = [KDF_DOMAIN, label, root].concat();
    Hkdf::<Sha256>::new(None, state).expand(&info, out).expect("an HKDF output of at most 64 bytes");
}

/// What a state gives for its box. Its secrets are wiped when it is dropped: it is worked out again at
/// every use of a capability, and each one would otherwise leave them behind in memory.
struct Position {
    blind: Scalar,
    id: [u8; 32],
    key: Zeroizing<[u8; 32]>,
    nonce_key: Zeroizing<[u8; 32]>,
    collect: Zeroizing<[u8; 32]>,
}

impl Drop for Position {
    fn drop(&mut self) {
        self.blind.zeroize();
    }
}

fn position(root: &[u8; 32], state: &[u8; 32]) -> Result<Position, BoxError> {
    // A point of the prime-order group and not its identity: blinded, any other would give ids out of a few values.
    let usable = |point: &EdwardsPoint| point.is_torsion_free() && !point.is_identity();
    let point = CompressedEdwardsY(*root).decompress().filter(usable).ok_or(BoxError)?;
    let mut wide = Zeroizing::new([0u8; 64]);
    expand(state, root, b"blind", wide.as_mut());
    let blind = Scalar::from_bytes_mod_order_wide(&wide);
    let (mut key, mut nonce_key) = (Zeroizing::new([0; 32]), Zeroizing::new([0; 32]));
    let mut collect = Zeroizing::new([0u8; 32]);
    expand(state, root, b"key", key.as_mut());
    expand(state, root, b"nonce", nonce_key.as_mut());
    expand(state, root, b"collect", collect.as_mut());
    Ok(Position { blind, id: (blind * point).compress().to_bytes(), key, nonce_key, collect })
}

fn collect_tag(id: &[u8; 32], secret: &[u8; 32]) -> [u8; 32] {
    Sha256::new().chain_update(COLLECT_DOMAIN).chain_update(id).chain_update(secret).finalize().into()
}

/// The capability to read a channel from one box on: what the other party is given.
#[derive(Clone, PartialEq, Eq)]
pub struct ReadCap {
    root: [u8; 32],
    state: Zeroizing<[u8; 32]>,
}

/// Leaves the capability out of logs.
impl std::fmt::Debug for ReadCap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReadCap(…)")
    }
}

/// A box read with a [`ReadCap`].
pub struct OpenedBox {
    pub plaintext: Zeroizing<Vec<u8>>,
    /// What tells the server this reader has the box ([`ReadCap::collect_secret`]): sent once every installation of
    /// the reader has it (`crate::store::held`).
    pub collect_secret: Zeroizing<[u8; 32]>,
}

impl ReadCap {
    /// From its [`READ_CAP_LENGTH`] bytes; refused if the root is not a usable key.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, BoxError> {
        let (root, state) = bytes.split_at_checked(32).ok_or(BoxError)?;
        let cap = Self {
            root: root.try_into().map_err(|_| BoxError)?,
            state: Zeroizing::new(state.try_into().map_err(|_| BoxError)?),
        };
        position(&cap.root, &cap.state).map(|_| cap)
    }

    pub fn to_bytes(&self) -> Zeroizing<[u8; READ_CAP_LENGTH]> {
        let mut bytes = Zeroizing::new([0u8; READ_CAP_LENGTH]);
        bytes[..32].copy_from_slice(&self.root);
        bytes[32..].copy_from_slice(self.state.as_ref());
        bytes
    }

    fn position(&self) -> Position {
        position(&self.root, &self.state).expect("a capability checked when it was built")
    }

    /// The id of the box at the current position.
    pub fn box_id(&self) -> [u8; 32] {
        self.position().id
    }

    /// The collect secret of the box at the current position.
    #[cfg(test)]
    pub fn collect_secret(&self) -> [u8; 32] {
        *self.position().collect
    }

    /// Moves to the next box.
    pub fn advance(&mut self) {
        // Only the next state. The id of the box left behind takes a point multiplication nobody needs here, and an
        // unlock goes past hundreds of boxes (`mail::devices`).
        let mut next = Zeroizing::new([0; 32]);
        expand(&self.state, &self.root, b"next", next.as_mut());
        self.state = next;
    }

    /// Whether `proof` shows that the box at the current position was deleted: what the server gives with its "gone".
    /// Either the writer's tombstone (64 bytes: its signature over the box's id, verified as the
    /// server does, see [`Self::signed`]) or this box's collect secret (32 bytes), which only a reader of the channel
    /// could have shown. Without it a "gone" is only the server's word, and nothing must move past the box.
    pub fn gone(&self, proof: &[u8]) -> bool {
        let at = self.position();
        match proof.len() {
            SIGNATURE_LENGTH => VerifyingKey::from_bytes(&at.id).ok().zip(Signature::from_slice(proof).ok()).is_some_and(
                |(key, signature)| key.verify(&[TOMBSTONE_DOMAIN, &at.id[..]].concat(), &signature).is_ok(),
            ),
            32 => bool::from(at.collect.ct_eq(proof)),
            _ => false,
        }
    }

    /// Whether `record` is, byte for byte, what the writer of the box at the current position signed. One that is and
    /// still does not open ([`Self::open`]) will never open: its writer made it so, nobody changed it on the way.
    ///
    /// Not the strict verification of [`Self::open`] but the ordinary one, the same the server does before it keeps a
    /// box (OpenSSL's: `S` canonical, `R` compared byte for byte, no cofactor). A writer can sign with an `R` of low
    /// order, which the server keeps and the strict one refuses: by that one the box would look changed on the way
    /// and the channel would stop at it.
    pub fn signed(&self, record: &[u8]) -> bool {
        record.len() == RECORD_LENGTH
            && signature_in(&self.position().id, record)
                .is_some_and(|(key, signature, message)| key.verify(&message, &signature).is_ok())
    }

    /// Opens the record the server gave for the current position: committed to this position's key (its collect tag
    /// is the one worked out here, compared in constant time before anything is decrypted), signed by the box's key,
    /// and its content.
    pub fn open(&self, record: &[u8]) -> Result<OpenedBox, BoxError> {
        if record.len() != RECORD_LENGTH {
            return Err(BoxError);
        }
        let at = self.position();
        let committed = collect_tag(&at.id, &at.collect).ct_eq(&record[BIND_LENGTH..SIGNATURE_START]);
        if !bool::from(committed) || !signed_by(&at.id, record) {
            return Err(BoxError);
        }
        let mut plaintext = Zeroizing::new(record[CIPHERTEXT_START..RECORD_LENGTH - TAG_LENGTH].to_vec());
        let nonce = Nonce::from_slice(&record[NONCE_START..CIPHERTEXT_START]);
        let tag = Tag::from_slice(&record[RECORD_LENGTH - TAG_LENGTH..]);
        let aad = [RECORD_DOMAIN, &at.id[..]].concat();
        ChaCha20Poly1305::new(Key::from_slice(at.key.as_ref()))
            .decrypt_in_place_detached(nonce, &aad, plaintext.as_mut_slice(), tag)
            .map_err(|_| BoxError)?;
        Ok(OpenedBox { plaintext, collect_secret: at.collect.clone() })
    }
}

// ---------- A group of boxes, as the server answers it ----------

/// Boxes in a group: what one read brings, whichever of them was wanted.
pub const GROUP_SLOTS: usize = 20;
const GROUP_MAGIC: &[u8; 4] = b"NMG1";
pub const GROUP_NONCE_LENGTH: usize = 16;
/// Bytes of a box in a group's answer, or in the file of a round.
pub const GROUP_SLOT_LENGTH: usize = 1 + RECORD_LENGTH + TAG_LENGTH;
/// Bytes of a group's answer, always: its header and [`GROUP_SLOTS`] slots.
pub const GROUP_LENGTH: usize = GROUP_MAGIC.len() + GROUP_NONCE_LENGTH + GROUP_SLOTS * GROUP_SLOT_LENGTH;
const GROUP_DOMAIN: &[u8] = b"nightmail/box-group/v1";
const ROUND_DOMAIN: &[u8] = b"nightmail/box-round/v1";
const GROUP_RECORD: u8 = 1;
const GROUP_GONE: u8 = 2;

/// A group of boxes as the server gave it (`GET /v1/boxes/group/<n>`; the format: `apps/server/src/boxes/format.ts`):
/// [`GROUP_SLOTS`] slots that look alike, each sealed under the id of its box, or random bytes where there is none.
/// It names no box and gives nothing to whoever lacks an id; with one, [`ReadCap::find_in`].
#[derive(Clone, PartialEq, Eq)]
pub struct Group {
    nonce: [u8; GROUP_NONCE_LENGTH],
    slots: Vec<u8>,
}

/// Leaves its bytes out of logs.
impl std::fmt::Debug for Group {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Group(…)")
    }
}

/// What a group holds for one box ([`ReadCap::find_in`]): what its own path would have answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// The record as the server holds it: not opened yet ([`ReadCap::open`]).
    Record(Vec<u8>),
    /// The box is gone, the server says, with what it gives as proof of it: not checked yet ([`ReadCap::gone`]).
    Gone(Vec<u8>),
    /// No slot of the group is this box's: it expired, or was never there.
    Absent,
}

/// What opens the slot of the box `id` in an answer of `domain` with `nonce`.
fn slot_key(domain: &[u8], id: &[u8; 32], nonce: &[u8; GROUP_NONCE_LENGTH]) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(Sha256::new().chain_update(domain).chain_update(id).chain_update(nonce).finalize().into())
}

/// What `slot` holds, if it was sealed with `key`.
fn open_slot(key: &[u8; 32], slot: &[u8]) -> Option<Found> {
    let (sealed, tag) = slot.split_at_checked(1 + RECORD_LENGTH).filter(|(_, tag)| tag.len() == TAG_LENGTH)?;
    let mut plain = sealed.to_vec();
    ChaCha20Poly1305::new(Key::from_slice(key))
        .decrypt_in_place_detached(Nonce::from_slice(&[0; NONCE_LENGTH]), &[], &mut plain, Tag::from_slice(tag))
        .ok()?;
    let content = &plain[1..];
    Some(match plain[0] {
        GROUP_RECORD => Found::Record(content.to_vec()),
        GROUP_GONE => Found::Gone(content.get(1..1 + usize::from(content[0])).unwrap_or_default().to_vec()),
        _ => Found::Absent,
    })
}

/// Tests: the slot a server seals for the box `id`, holding `held` of it.
#[cfg(test)]
fn seal_slot(domain: &[u8], id: &[u8; 32], nonce: &[u8; GROUP_NONCE_LENGTH], held: &Found) -> Vec<u8> {
    let mut plain = vec![0u8; 1 + RECORD_LENGTH];
    match held {
        Found::Record(record) => {
            plain[0] = GROUP_RECORD;
            plain[1..].copy_from_slice(record);
        }
        Found::Gone(proof) => {
            plain[0] = GROUP_GONE;
            plain[1] = u8::try_from(proof.len()).expect("a proof of 64 bytes at most");
            plain[2..2 + proof.len()].copy_from_slice(proof);
        }
        Found::Absent => panic!("a slot holds a box"),
    }
    let tag = ChaCha20Poly1305::new(Key::from_slice(slot_key(domain, id, nonce).as_ref()))
        .encrypt_in_place_detached(Nonce::from_slice(&[0; NONCE_LENGTH]), &[], &mut plain)
        .expect("a slot's length");
    plain.extend_from_slice(&tag);
    plain
}

/// Tests: the slot of the box `id` in the file of a round with `nonce`.
#[cfg(test)]
pub fn round_slot(id: &[u8; 32], nonce: &[u8; GROUP_NONCE_LENGTH], held: &Found) -> Vec<u8> {
    seal_slot(ROUND_DOMAIN, id, nonce, held)
}

impl Group {
    /// `None` for anything that is not a whole answer (one cut on the way included).
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.len() != GROUP_LENGTH || !body.starts_with(GROUP_MAGIC) {
            return None;
        }
        let (nonce, slots) = body[GROUP_MAGIC.len()..].split_at(GROUP_NONCE_LENGTH);
        Some(Self { nonce: nonce.try_into().ok()?, slots: slots.to_vec() })
    }

    /// Tests: the slot a server makes for the box `id` in an answer with `nonce`, holding `held` of it.
    #[cfg(test)]
    pub fn slot(id: &[u8; 32], nonce: &[u8; GROUP_NONCE_LENGTH], held: &Found) -> Vec<u8> {
        seal_slot(GROUP_DOMAIN, id, nonce, held)
    }

    /// Tests: the answer a server gives for a group that holds `boxes` (each its id and what the server has of it),
    /// with random bytes in the slots left.
    #[cfg(test)]
    pub fn answer(boxes: &[([u8; 32], Found)]) -> Vec<u8> {
        assert!(boxes.len() <= GROUP_SLOTS);
        let mut nonce = [0u8; GROUP_NONCE_LENGTH];
        fill_random(&mut nonce);
        let mut body = [&GROUP_MAGIC[..], &nonce].concat();
        for (id, held) in boxes {
            body.extend_from_slice(&Self::slot(id, &nonce, held));
        }
        let mut rest = vec![0u8; GROUP_LENGTH - body.len()];
        fill_random(&mut rest);
        body.extend_from_slice(&rest);
        body
    }
}

impl ReadCap {
    /// What `group` holds for the box at the current position: the one slot sealed under its id, if there is one.
    /// What comes out is as much the server's word as the answer of the box's own path was: the record is opened
    /// with [`Self::open`] and a "gone" checked with [`Self::gone`], as ever.
    pub fn find_in(&self, group: &Group) -> Found {
        let key = slot_key(GROUP_DOMAIN, &self.position().id, &group.nonce);
        group.slots.chunks_exact(GROUP_SLOT_LENGTH).find_map(|slot| open_slot(&key, slot)).unwrap_or(Found::Absent)
    }

    /// What `slot`, of a round's file with `nonce`, holds for the box at the current position: as much the server's
    /// word as [`Self::find_in`]. `None`: it is not sealed under this box's id.
    pub fn find_in_round(&self, nonce: &[u8; GROUP_NONCE_LENGTH], slot: &[u8]) -> Option<Found> {
        open_slot(&slot_key(ROUND_DOMAIN, &self.position().id, nonce), slot)
    }
}

/// The key `id`, the signature in `record` (of [`RECORD_LENGTH`] bytes) and what it is over: the rest of the record.
fn signature_in(id: &[u8; 32], record: &[u8]) -> Option<(VerifyingKey, Signature, Vec<u8>)> {
    let key = VerifyingKey::from_bytes(id).ok()?;
    let signature = Signature::from_slice(&record[SIGNATURE_START..NONCE_START]).ok()?;
    Some((key, signature, [RECORD_DOMAIN, id, &record[..SIGNATURE_START], &record[NONCE_START..]].concat()))
}

/// Whether the signature in `record` is by the key `id`, verified strictly.
fn signed_by(id: &[u8; 32], record: &[u8]) -> bool {
    signature_in(id, record).is_some_and(|(key, signature, message)| key.verify_strict(&message, &signature).is_ok())
}

/// The capability to write a channel: its only writer keeps it.
pub struct WriteCap {
    /// The root secret scalar, canonical bytes.
    secret: Zeroizing<[u8; 32]>,
    read: ReadCap,
}

/// Leaves the capability out of logs.
impl std::fmt::Debug for WriteCap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WriteCap(…)")
    }
}

/// An Ed25519 signature (`R ‖ S`) by the secret scalar `secret`, whose public key is `public`: what any Ed25519
/// verifier takes. The nonce comes from `nonce_key` (a secret only the signer has), the key and the message, so the
/// same message always gets the same signature and no two messages share a nonce.
fn sign_with(secret: &Scalar, public: &[u8; 32], nonce_key: &[u8], message: &[u8]) -> [u8; 64] {
    let mut wide = Zeroizing::new([0u8; 64]);
    let nonce_hash = Sha512::new().chain_update(SIGN_DOMAIN).chain_update(nonce_key).chain_update(public);
    wide.copy_from_slice(&nonce_hash.chain_update(message).finalize());
    let mut r = Scalar::from_bytes_mod_order_wide(&wide);
    let big_r = EdwardsPoint::mul_base(&r).compress().to_bytes();
    let mut challenge = [0u8; 64];
    challenge.copy_from_slice(&Sha512::new().chain_update(big_r).chain_update(public).chain_update(message).finalize());
    let s = r + Scalar::from_bytes_mod_order_wide(&challenge) * secret;
    // Whoever read the nonce from memory, with the signature in hand, would have the key.
    r.zeroize();
    let mut signature = [0u8; 64];
    signature[..32].copy_from_slice(&big_r);
    signature[32..].copy_from_slice(&s.to_bytes());
    signature
}

/// What ties a send stamp to the one box it pays for: the stamp was proved for the X25519 public key of
/// `ephemeral`, and here that same key signs the box's id. Returns the key (the record's `bind` field) and the
/// signature (the `NightMail-Stamp-For` header). Whoever sees the stamp on its way has neither the secret to sign
/// for another box nor any use for this one.
///
/// An X25519 key names a point and its negative alike, so the signature is by whichever of the two has the Ed25519
/// key with sign bit 0 (as XEdDSA does): the server works that key out from the X25519 one
/// (`apps/server/src/boxes/format.ts`) and checks an ordinary Ed25519 signature.
pub fn stamp_for(ephemeral: &[u8; 32], id: &[u8; 32]) -> ([u8; 32], [u8; 64]) {
    let mut secret = Scalar::from_bytes_mod_order(clamp_integer(*ephemeral));
    let mut point = EdwardsPoint::mul_base(&secret);
    let bind = point.to_montgomery().to_bytes();
    if point.compress().to_bytes()[31] & 0x80 != 0 {
        secret = -secret;
        point = -point;
    }
    let message = [STAMP_FOR_DOMAIN, &id[..]].concat();
    let signature = sign_with(&secret, &point.compress().to_bytes(), ephemeral, &message);
    secret.zeroize();
    (bind, signature)
}

/// Bytes of a channel as it is handed to its writer ([`WriteCap::offer`]): secret scalar and state.
pub const OFFER_LENGTH: usize = 64;

/// Bytes of a stored write capability: the secret scalar, the root key and the state.
pub const WRITE_CAP_LENGTH: usize = 96;

/// A box ready for the server.
pub struct SealedBox {
    pub id: [u8; 32],
    pub record: Vec<u8>,
    /// The writer's signature that deletes the box early (`POST /v1/boxes/<id>/tombstone`). Not used yet.
    #[cfg_attr(not(test), allow(dead_code))]
    pub tombstone: [u8; 64],
}

impl WriteCap {
    /// A new channel, from fresh randomness.
    #[cfg(test)]
    pub fn generate() -> Self {
        let mut seed = Zeroizing::new([0u8; 32]);
        fill_random(seed.as_mut());
        Self::from_seed(&seed)
    }

    /// The channel of a seed: the same seed gives the same channel (a profile's own channels).
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let mut wide = Zeroizing::new([0u8; 64]);
        wide.copy_from_slice(&Sha512::new().chain_update(ROOT_DOMAIN).chain_update(seed).finalize());
        let secret = Scalar::from_bytes_mod_order_wide(&wide);
        let root = EdwardsPoint::mul_base(&secret).compress().to_bytes();
        let mut state = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(None, seed).expand(b"nightmail/box/state/v1", state.as_mut()).expect("32 bytes");
        Self { secret: Zeroizing::new(secret.to_bytes()), read: ReadCap { root, state } }
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, BoxError> {
        let (secret, read) = bytes.split_at_checked(32).ok_or(BoxError)?;
        let secret: [u8; 32] = secret.try_into().map_err(|_| BoxError)?;
        let scalar = Option::<Scalar>::from(Scalar::from_canonical_bytes(secret)).ok_or(BoxError)?;
        let read = ReadCap::from_bytes(read)?;
        if EdwardsPoint::mul_base(&scalar).compress().to_bytes() != read.root {
            return Err(BoxError);
        }
        Ok(Self { secret: Zeroizing::new(secret), read })
    }

    pub fn to_bytes(&self) -> Zeroizing<[u8; WRITE_CAP_LENGTH]> {
        let mut bytes = Zeroizing::new([0u8; WRITE_CAP_LENGTH]);
        bytes[..32].copy_from_slice(self.secret.as_ref());
        bytes[32..].copy_from_slice(self.read.to_bytes().as_ref());
        bytes
    }

    /// The channel as it is handed to whoever is to write it. The reader works channels out from its own seed and
    /// gives them away this way (`mail::channels`), so its 24 words are enough to read them again.
    pub fn offer(&self) -> Zeroizing<[u8; OFFER_LENGTH]> {
        let mut bytes = Zeroizing::new([0u8; OFFER_LENGTH]);
        bytes[..32].copy_from_slice(self.secret.as_ref());
        bytes[32..].copy_from_slice(self.read.state.as_ref());
        bytes
    }

    /// From [`Self::offer`]; refused if it is not one.
    pub fn from_offer(bytes: &[u8]) -> Result<Self, BoxError> {
        let bytes: &[u8; OFFER_LENGTH] = bytes.try_into().map_err(|_| BoxError)?;
        let (secret, state) = bytes.split_at(32);
        let secret: [u8; 32] = secret.try_into().map_err(|_| BoxError)?;
        let scalar = Option::<Scalar>::from(Scalar::from_canonical_bytes(secret)).ok_or(BoxError)?;
        let root = EdwardsPoint::mul_base(&scalar).compress().to_bytes();
        let read = ReadCap::from_bytes(&[&root[..], state].concat())?;
        Ok(Self { secret: Zeroizing::new(secret), read })
    }

    /// The stretch of this channel for one period of time, from its first box: the same key, and a state of its own
    /// that gives away neither the channel's nor another period's. Whoever holds the channel finds a period's boxes
    /// without knowing how many were written before it.
    pub fn for_period(&self, period: u32) -> Self {
        let mut state = Zeroizing::new([0u8; 32]);
        let label = [&b"period"[..], &period.to_be_bytes()].concat();
        expand(&self.read.state, &self.read.root, &label, state.as_mut());
        Self { secret: self.secret.clone(), read: ReadCap { root: self.read.root, state } }
    }

    /// The read capability from the current position on: what the other party is given.
    pub fn read_cap(&self) -> ReadCap {
        self.read.clone()
    }

    /// The id of the box at the current position.
    pub fn box_id(&self) -> [u8; 32] {
        self.read.box_id()
    }

    /// Moves to the next box.
    pub fn advance(&mut self) {
        self.read.advance();
    }

    /// Ed25519 with the blinded secret `blind · a` (whose public key is `id`): `R ‖ S`, the nonce derived from the
    /// root secret and the message, so the same message always gets the same signature.
    fn sign(&self, at: &Position, message: &[u8]) -> [u8; 64] {
        let mut root = Scalar::from_canonical_bytes(*self.secret).expect("a scalar checked when it was built");
        let mut blinded = at.blind * root;
        let signature = sign_with(&blinded, &at.id, self.secret.as_ref(), message);
        root.zeroize();
        blinded.zeroize();
        signature
    }

    /// Seals `plaintext` (exactly [`BOX_PLAINTEXT`] bytes, already padded) in the box at the current position, bound
    /// to `bind` (the key of the send stamp the write goes with, [`stamp_for`], or random bytes without one). The position
    /// does not move: [`Self::advance`] once the server has the box.
    pub fn seal(&self, bind: &[u8; 32], plaintext: &[u8]) -> Result<SealedBox, BoxError> {
        let at = self.read.position();
        let tag = collect_tag(&at.id, &at.collect);
        self.seal_tagged(&at, bind, &tag, plaintext)
    }

    /// Tests: [`Self::seal`] with another collect tag, as no writer of this app does: signed and encrypted like any
    /// box, so only the tag tells it apart.
    #[cfg(test)]
    pub fn seal_with_tag(&self, bind: &[u8; 32], tag: &[u8; 32], plaintext: &[u8]) -> Result<SealedBox, BoxError> {
        self.seal_tagged(&self.read.position(), bind, tag, plaintext)
    }

    fn seal_tagged(
        &self,
        at: &Position,
        bind: &[u8; 32],
        collect: &[u8; 32],
        plaintext: &[u8],
    ) -> Result<SealedBox, BoxError> {
        if plaintext.len() != BOX_PLAINTEXT {
            return Err(BoxError);
        }
        let mut record = Vec::with_capacity(RECORD_LENGTH);
        record.extend_from_slice(bind);
        record.extend_from_slice(collect);
        record.extend_from_slice(&[0; SIGNATURE_LENGTH]);
        let nonce: [u8; 32] = Sha256::new().chain_update(at.nonce_key.as_ref()).chain_update(plaintext).finalize().into();
        record.extend_from_slice(&nonce[..NONCE_LENGTH]);
        record.extend_from_slice(plaintext);
        let aad = [RECORD_DOMAIN, &at.id[..]].concat();
        let tag = ChaCha20Poly1305::new(Key::from_slice(at.key.as_ref()))
            .encrypt_in_place_detached(Nonce::from_slice(&nonce[..NONCE_LENGTH]), &aad, &mut record[CIPHERTEXT_START..])
            .map_err(|_| BoxError)?;
        record.extend_from_slice(&tag);
        let message = [RECORD_DOMAIN, &at.id, &record[..SIGNATURE_START], &record[NONCE_START..]].concat();
        let signature = self.sign(at, &message);
        record[SIGNATURE_START..NONCE_START].copy_from_slice(&signature);
        let tombstone = self.sign(at, &[TOMBSTONE_DOMAIN, &at.id[..]].concat());
        Ok(SealedBox { id: at.id, record, tombstone })
    }
}

// ---------- A message over several boxes ----------

/// First byte of a box's plaintext: the first box of a message (then its length, 4 bytes big-endian, and its start).
pub const FIRST: u8 = 0x01;
/// A box that goes on with the message the last [`FIRST`] began.
const NEXT: u8 = 0x02;
/// A box that carries nothing (cover traffic): read and dropped.
pub const EMPTY: u8 = 0x00;
const FIRST_ROOM: usize = BOX_PLAINTEXT - 5;
const NEXT_ROOM: usize = BOX_PLAINTEXT - 1;

/// How many boxes a message of `length` bytes takes.
pub fn boxes_for(length: usize) -> usize {
    1 + length.saturating_sub(FIRST_ROOM).div_ceil(NEXT_ROOM)
}

/// Largest message that fits in `boxes` boxes.
pub fn room_in(boxes: usize) -> usize {
    if boxes == 0 { 0 } else { FIRST_ROOM + (boxes - 1) * NEXT_ROOM }
}

/// The bytes left over in the last box of a message of `length` bytes: what a tail ([`split_with`]) may take.
pub fn tail_room(length: usize) -> usize {
    room_in(boxes_for(length)) - length
}

/// The plaintexts of the boxes that carry `message`, each exactly [`BOX_PLAINTEXT`] bytes (zeros after the end).
pub fn split(message: &[u8]) -> Vec<Zeroizing<Vec<u8>>> {
    split_with(message, &[])
}

/// [`split`] with `tail` right after the message, where the zeros would be: it takes no box of its own, the server
/// cannot see it, and a reader that does not look there ([`Partial::push`]) reads the message as ever. One that does
/// not fit ([`tail_room`]) is left out.
pub fn split_with(message: &[u8], tail: &[u8]) -> Vec<Zeroizing<Vec<u8>>> {
    let length = u32::try_from(message.len()).expect("a message far below 4 GiB");
    let (head, mut rest) = message.split_at(message.len().min(FIRST_ROOM));
    let mut first = Zeroizing::new(Vec::with_capacity(BOX_PLAINTEXT));
    first.push(FIRST);
    first.extend_from_slice(&length.to_be_bytes());
    first.extend_from_slice(head);
    let mut boxes = vec![first];
    while !rest.is_empty() {
        let (piece, left) = rest.split_at(rest.len().min(NEXT_ROOM));
        let mut next = Zeroizing::new(Vec::with_capacity(BOX_PLAINTEXT));
        next.push(NEXT);
        next.extend_from_slice(piece);
        boxes.push(next);
        rest = left;
    }
    if tail.len() <= tail_room(message.len())
        && let Some(last) = boxes.last_mut()
    {
        last.extend_from_slice(tail);
    }
    for plaintext in &mut boxes {
        plaintext.resize(BOX_PLAINTEXT, 0);
    }
    boxes
}

type Bytes = Zeroizing<Vec<u8>>;

/// The message being put together from a channel's boxes, as stored between reads: empty, or the total length (4
/// bytes big-endian) and what has arrived of it.
#[derive(Default)]
pub struct Partial(pub Zeroizing<Vec<u8>>);

impl Partial {
    /// Takes the next box's plaintext; `Some(message)` once one is whole. A box out of place (a continuation with
    /// nothing begun, an unknown kind, a length no message can have) drops what was begun.
    pub fn push(&mut self, plaintext: &[u8], max_message: usize) -> Option<Zeroizing<Vec<u8>>> {
        self.push_with_tail(plaintext, max_message).map(|(message, _)| message)
    }

    /// [`Self::push`], with what comes after the message in its last box ([`split_with`]): its tail and zeros.
    pub fn push_with_tail(&mut self, plaintext: &[u8], max_message: usize) -> Option<(Bytes, Bytes)> {
        let (&kind, body) = plaintext.split_first()?;
        match kind {
            FIRST if body.len() >= 4 => {
                let (length, body) = body.split_at(4);
                self.0.clear();
                if u32::from_be_bytes(length.try_into().ok()?) as usize > max_message {
                    return None;
                }
                self.0.extend_from_slice(length);
                self.0.extend_from_slice(body);
            }
            NEXT if self.0.len() >= 4 => self.0.extend_from_slice(body),
            EMPTY => return None,
            _ => {
                self.0.zeroize();
                self.0.clear();
                return None;
            }
        }
        let total = u32::from_be_bytes(self.0[..4].try_into().ok()?) as usize;
        if self.0.len() - 4 < total {
            return None;
        }
        let message = Zeroizing::new(self.0[4..4 + total].to_vec());
        let tail = Zeroizing::new(self.0[4 + total..].to_vec());
        self.0.zeroize();
        self.0.clear();
        Some((message, tail))
    }
}

#[cfg(test)]
mod tests;
