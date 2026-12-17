//! The post-quantum mailbox envelope (version `0x02`): X-Wing, HPKE's key schedule and a key commitment.
//!
//! The exact byte layout is specified in `packages/test-vectors/crypto/README.md` §5; the tests replay the vectors in
//! that directory (`xwing.json`, `hpke.json`, `mailbox-v2.json`, `mailbox-v2-ts.json`, `kem-key.json`).
//!
//! - KEM: X-Wing (ML-KEM-768 + X25519, draft-connolly-cfrg-xwing-kem-11), from the `x-wing` and `ml-kem` crates.
//! - From the shared secret to the cipher: the key schedule of HPKE (RFC 9180 §5.1) in base mode, a single message
//!   (sequence number 0), with HKDF-SHA256 and ChaCha20-Poly1305. Written here: it is a handful of HKDF calls.
//! - Key commitment: 32 bytes from HPKE's exporter, compared in constant time before anything is decrypted.
//!
//! This is the only mailbox envelope: version `0x01` (X25519 and AES-256-GCM) is neither written nor read.
//!
//! Not standard, to be looked at by the external review: the commitment taken from the exporter; the padding (the one
//! of version 1); the X25519 ephemeral key of X-Wing being the key a send stamp is proved for; X-Wing before it is an
//! RFC, under the KEM number its draft asks for (`0x647a`, not assigned yet).
//!
//! Known memory limit: `x-wing` 0.1.1 leaves the ML-KEM shared secret and the SHAKE output of the key expansion on its
//! own stack without wiping them, and `hkdf` does the same with its HMAC state (as in `keys`). Everything owned by
//! this module is wiped.

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use x_wing::kem::{Decapsulator, KeyExport, TryDecapsulate, TryKeyInit};
use x_wing::{Ciphertext, DecapsulationKeyRejectNonContrib, EncapsulationKey};
use zeroize::{Zeroize, Zeroizing};

use crate::crypto::{EnvelopeError, SealError, fill_random, is_usable_x25519_public_key};

// ---------- Sizes and labels (README §5.1) ----------

/// An X-Wing public key: ML-KEM-768 encapsulation key (1184) ‖ X25519 public key (32).
pub const KEM_PUBLIC_KEY_LENGTH: usize = 1216;
const MLKEM_PUBLIC_KEY_LENGTH: usize = 1184;
/// An X-Wing ciphertext: ML-KEM-768 ciphertext (1088) ‖ ephemeral X25519 public key (32).
const KEM_CIPHERTEXT_LENGTH: usize = 1120;
const MLKEM_CIPHERTEXT_LENGTH: usize = 1088;
const COMMITMENT_LENGTH: usize = 32;
const TAG_LENGTH: usize = 16;

/// `version` ‖ `suite`; also the AAD.
pub const ENVELOPE_HEADER: [u8; 2] = [0x02, SUITE];
/// The only suite: X-Wing, HKDF-SHA256, ChaCha20-Poly1305.
pub const SUITE: u8 = 0x01;
const ENC_START: usize = 2;
/// Where the ephemeral X25519 public key sits: the key a send stamp is proved for.
pub const STAMP_KEY_START: usize = ENC_START + MLKEM_CIPHERTEXT_LENGTH;
const COMMITMENT_START: usize = ENC_START + KEM_CIPHERTEXT_LENGTH;
const CIPHERTEXT_START: usize = COMMITMENT_START + COMMITMENT_LENGTH;
/// Header, KEM ciphertext, commitment and tag: every byte that is not padded message.
const OVERHEAD: usize = CIPHERTEXT_START + TAG_LENGTH;

/// Total lengths are the ones of version 1: 62 bytes plus a power of 2 between 4 KiB and 32 MiB.
const LEGACY_PREFIX_LENGTH: usize = 62;
const MIN_BUCKET: usize = 4096;
const MAX_BUCKET: usize = 33_554_432;
/// What version 2 takes from each bucket that version 1 did not.
const BUCKET_COST: usize = OVERHEAD - LEGACY_PREFIX_LENGTH;
/// Largest message that fits in the last bucket, after its 4-byte length.
pub const MAX_PLAINTEXT_LENGTH: usize = MAX_BUCKET - BUCKET_COST - 4;
/// Longest envelope, the same as in version 1. The transport must check it before reading the whole body.
pub const MAX_ENVELOPE_LENGTH: usize = LEGACY_PREFIX_LENGTH + MAX_BUCKET;

/// HPKE `info`: this label ‖ `addrKey`.
const MAILBOX_DOMAIN: &[u8] = b"nightmail:mailbox:v2";
/// HPKE exporter context of the key commitment.
const COMMIT_DOMAIN: &[u8] = b"nightmail:mailbox:v2:commit";
/// The hash published as `encPk`: SHA-256 of this label ‖ suite ‖ public key.
pub(crate) const KEY_HASH_DOMAIN: &[u8] = b"nightmail:kem-key:v1";

/// HPKE identifiers (RFC 9180 §7). The KEM number is the one the X-Wing draft requests.
const HPKE_KEM_XWING: u16 = 0x647a;
const HPKE_KDF_HKDF_SHA256: u16 = 0x0001;
const HPKE_AEAD_CHACHA20_POLY1305: u16 = 0x0003;

// ---------- The address's key (README §5.2) ----------

/// The X-Wing public key of the 32-byte seed `KeyManager::kem_seed` derives for an address.
pub fn kem_public_key(seed: &[u8; 32]) -> Box<[u8; KEM_PUBLIC_KEY_LENGTH]> {
    let secret = DecapsulationKeyRejectNonContrib::from(*seed);
    let mut public = Box::new([0u8; KEM_PUBLIC_KEY_LENGTH]);
    public.copy_from_slice(&secret.encapsulation_key().to_bytes());
    public
}

/// The 32 bytes an address publishes as `encPk`: whoever writes to it checks the key it was handed against them.
/// `None` for anything that is not 1216 bytes.
pub fn kem_key_hash(public: &[u8]) -> Option<[u8; 32]> {
    if public.len() != KEM_PUBLIC_KEY_LENGTH {
        return None;
    }
    Some(Sha256::new().chain_update(KEY_HASH_DOMAIN).chain_update([SUITE]).chain_update(public).finalize().into())
}

fn parse_public_key(public: &[u8]) -> Option<EncapsulationKey> {
    let x25519: &[u8; 32] = public.get(MLKEM_PUBLIC_KEY_LENGTH..)?.try_into().ok()?;
    // The ML-KEM half must pass the encapsulation key check of FIPS 203 §7.2 (the crate does it); the X25519 half
    // must be canonical and not of low order, as the key of version 1 had to be.
    let key = EncapsulationKey::new_from_slice(public).ok()?;
    is_usable_x25519_public_key(x25519).then_some(key)
}

/// Can mail be sealed to this X-Wing public key? 1216 bytes, a well-formed ML-KEM-768 key and a canonical X25519 key
/// that is not of low order. The server's `isUsableKemPublicKey`.
pub fn is_usable_kem_public_key(public: &[u8]) -> bool {
    parse_public_key(public).is_some()
}

// ---------- HPKE key schedule (RFC 9180 §4 and §5.1, base mode) ----------

/// `"HPKE" ‖ kem_id ‖ kdf_id ‖ aead_id`.
fn suite_id(kem_id: u16) -> [u8; 10] {
    let mut id = *b"HPKE\0\0\0\0\0\0";
    id[4..6].copy_from_slice(&kem_id.to_be_bytes());
    id[6..8].copy_from_slice(&HPKE_KDF_HKDF_SHA256.to_be_bytes());
    id[8..10].copy_from_slice(&HPKE_AEAD_CHACHA20_POLY1305.to_be_bytes());
    id
}

/// `LabeledExtract`: HKDF-Extract(salt, "HPKE-v1" ‖ suite_id ‖ label ‖ ikm).
fn labeled_extract(suite: &[u8; 10], salt: &[u8], label: &[u8], ikm: &[u8]) -> Hkdf<Sha256> {
    let mut labeled = Zeroizing::new(Vec::with_capacity(7 + suite.len() + label.len() + ikm.len()));
    labeled.extend_from_slice(b"HPKE-v1");
    labeled.extend_from_slice(suite);
    labeled.extend_from_slice(label);
    labeled.extend_from_slice(ikm);
    Hkdf::<Sha256>::new(Some(salt), &labeled)
}

/// [`labeled_extract`] when the pseudorandom key itself is needed (the two hashes of the context).
fn labeled_extract_bytes(suite: &[u8; 10], label: &[u8], ikm: &[u8]) -> [u8; 32] {
    let mut labeled = Vec::with_capacity(7 + suite.len() + label.len() + ikm.len());
    labeled.extend_from_slice(b"HPKE-v1");
    labeled.extend_from_slice(suite);
    labeled.extend_from_slice(label);
    labeled.extend_from_slice(ikm);
    Hkdf::<Sha256>::extract(Some(&[]), &labeled).0.into()
}

/// `LabeledExpand`: HKDF-Expand(prk, u16be(L) ‖ "HPKE-v1" ‖ suite_id ‖ label ‖ info, L).
fn labeled_expand(prk: &Hkdf<Sha256>, suite: &[u8; 10], label: &[u8], info: &[u8], out: &mut [u8]) {
    let length = u16::try_from(out.len()).expect("short output").to_be_bytes();
    prk.expand_multi_info(&[&length, b"HPKE-v1", suite, label, info], out).expect("output fits in HKDF-SHA256");
}

/// What HPKE's `KeySchedule` leaves for one message: the AEAD key, its nonce (the base nonce, sequence number 0) and
/// the exporter secret.
struct Schedule {
    key: Zeroizing<[u8; 32]>,
    base_nonce: [u8; 12],
    exporter: Zeroizing<[u8; 32]>,
    suite: [u8; 10],
}

impl Schedule {
    /// `KeySchedule(mode_base, shared_secret, info, default psk, default psk_id)`.
    fn new(kem_id: u16, shared_secret: &[u8; 32], info: &[u8]) -> Self {
        let suite = suite_id(kem_id);
        let mut context = [0u8; 65];
        context[1..33].copy_from_slice(&labeled_extract_bytes(&suite, b"psk_id_hash", &[]));
        context[33..].copy_from_slice(&labeled_extract_bytes(&suite, b"info_hash", info));
        let secret = labeled_extract(&suite, shared_secret, b"secret", &[]);
        let mut schedule =
            Self { key: Zeroizing::new([0; 32]), base_nonce: [0; 12], exporter: Zeroizing::new([0; 32]), suite };
        labeled_expand(&secret, &suite, b"key", &context, schedule.key.as_mut());
        labeled_expand(&secret, &suite, b"base_nonce", &context, &mut schedule.base_nonce);
        labeled_expand(&secret, &suite, b"exp", &context, schedule.exporter.as_mut());
        schedule
    }

    /// The schedule of an envelope to `addr_key`.
    fn for_mailbox(shared_secret: &[u8; 32], addr_key: &[u8; 32]) -> Self {
        Self::new(HPKE_KEM_XWING, shared_secret, &[MAILBOX_DOMAIN, addr_key].concat())
    }

    /// `Context.Export(exporter_context, L)`.
    fn export(&self, context: &[u8], out: &mut [u8]) {
        let exporter = Hkdf::<Sha256>::from_prk(self.exporter.as_ref()).expect("32-byte pseudorandom key");
        labeled_expand(&exporter, &self.suite, b"sec", context, out);
    }

    fn commitment(&self) -> [u8; COMMITMENT_LENGTH] {
        let mut commitment = [0u8; COMMITMENT_LENGTH];
        self.export(COMMIT_DOMAIN, &mut commitment);
        commitment
    }

    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(Key::from_slice(self.key.as_ref()))
    }
}

// ---------- Padding (README §5.3) ----------

/// The bucket (a power of 2 between 4 KiB and 32 MiB) of a message: total envelope length minus 62, as in version 1.
fn bucket_for(length: usize) -> usize {
    (length + 4 + BUCKET_COST).next_power_of_two().max(MIN_BUCKET)
}

/// Is this the total length of some envelope? 62 plus a bucket of the table.
fn is_envelope_length(length: usize) -> bool {
    length.checked_sub(LEGACY_PREFIX_LENGTH).is_some_and(|b| b.is_power_of_two() && (MIN_BUCKET..=MAX_BUCKET).contains(&b))
}

/// `u32be(len) ‖ message ‖ padding`.
fn unpad(padded: &[u8]) -> Option<&[u8]> {
    let (prefix, rest) = padded.split_first_chunk::<4>()?;
    let length = usize::try_from(u32::from_be_bytes(*prefix)).ok()?;
    rest.get(..length)
}

// ---------- Sealing (README §5.4) ----------

/// Seals an envelope of `total` bytes whose padded content `fill` writes (it is handed zeros). The encapsulation
/// randomness is 32 bytes for ML-KEM ‖ the ephemeral X25519 secret, and must never repeat.
fn seal_region(
    addr_key: &[u8; 32],
    recipient: &EncapsulationKey,
    total: usize,
    randomness: &[u8; 64],
    fill: impl FnOnce(&mut [u8]),
) -> Result<Vec<u8>, SealError> {
    let (enc, mut shared) = recipient.encapsulate_deterministic(randomness.into());
    let schedule = Schedule::for_mailbox(&shared.0, addr_key);
    shared.0.zeroize();

    // The padded message is written straight into the envelope and encrypted in place: no other copy of it is made.
    let mut envelope = vec![0u8; total];
    envelope[..ENC_START].copy_from_slice(&ENVELOPE_HEADER);
    envelope[ENC_START..COMMITMENT_START].copy_from_slice(&enc);
    envelope[COMMITMENT_START..CIPHERTEXT_START].copy_from_slice(&schedule.commitment());
    let (padded, tag_out) = envelope[CIPHERTEXT_START..].split_at_mut(total - OVERHEAD);
    fill(padded);
    let nonce = Nonce::from_slice(&schedule.base_nonce);
    match schedule.cipher().encrypt_in_place_detached(nonce, &ENVELOPE_HEADER, padded) {
        Ok(tag) => tag_out.copy_from_slice(&tag),
        Err(_) => {
            envelope.zeroize();
            return Err(SealError);
        }
    }
    Ok(envelope)
}

/// Seals `message` with the given encapsulation randomness. Outside the vector tests, only [`seal_envelope`] and
/// [`seal_envelope_stamped`] reach it, with fresh bytes.
fn seal_with(
    addr_key: &[u8; 32],
    recipient: &[u8],
    message: &[u8],
    randomness: &[u8; 64],
) -> Result<Vec<u8>, SealError> {
    let recipient = parse_public_key(recipient).ok_or(SealError)?;
    if message.len() > MAX_PLAINTEXT_LENGTH {
        return Err(SealError);
    }
    let length = u32::try_from(message.len()).map_err(|_| SealError)?;
    let total = LEGACY_PREFIX_LENGTH + bucket_for(message.len());
    // `u32be(len) ‖ message ‖ zeros up to the bucket` (README §5.3).
    seal_region(addr_key, &recipient, total, randomness, |padded| {
        padded[..4].copy_from_slice(&length.to_be_bytes());
        padded[4..4 + message.len()].copy_from_slice(message);
    })
}

/// Encrypts `message` to the address `addr_key`, whose X-Wing public key is `recipient` (README §5.4). The caller has
/// already checked that key against the address's published hash ([`kem_key_hash`]). Fails for a key
/// [`is_usable_kem_public_key`] rejects and for a message over [`MAX_PLAINTEXT_LENGTH`] bytes.
pub fn seal_envelope(addr_key: &[u8; 32], recipient: &[u8], message: &[u8]) -> Result<Vec<u8>, SealError> {
    let mut randomness = Zeroizing::new([0u8; 64]);
    fill_random(randomness.as_mut());
    seal_with(addr_key, recipient, message, &randomness)
}

/// [`seal_envelope`] with the ephemeral key of a send stamp (`crypto::stamp_ephemeral`) as the X25519 ephemeral
/// secret of X-Wing: the envelope carries, at [`STAMP_KEY_START`], the public key the stamp was proved for. The
/// ML-KEM half still takes 32 fresh random bytes. Only for that: a stamp goes with one envelope, so its key seals
/// one message, once.
pub(crate) fn seal_envelope_stamped(
    addr_key: &[u8; 32],
    recipient: &[u8],
    message: &[u8],
    ephemeral: &[u8; 32],
) -> Result<Vec<u8>, SealError> {
    let mut randomness = Zeroizing::new([0u8; 64]);
    fill_random(&mut randomness[..32]);
    randomness[32..].copy_from_slice(ephemeral);
    seal_with(addr_key, recipient, message, &randomness)
}

/// The ephemeral X25519 public key of an envelope of this version, or `None` if it is not one: what the server
/// compares a send stamp with. The app only needs it in its tests.
#[cfg_attr(not(test), allow(dead_code))]
pub fn stamp_key(envelope: &[u8]) -> Option<[u8; 32]> {
    if !is_envelope_length(envelope.len()) || envelope[..ENC_START] != ENVELOPE_HEADER {
        return None;
    }
    envelope[STAMP_KEY_START..COMMITMENT_START].try_into().ok()
}

// ---------- Opening (README §5.5) ----------

/// Opens an envelope sent to `addr_key` with that address's X-Wing seed (`KeyManager::kem_seed`). The key commitment
/// is compared, in constant time, before anything is decrypted. Every rejection is the same error. The decrypted
/// padded buffer is wiped on return.
pub fn open_envelope(seed: &[u8; 32], addr_key: &[u8; 32], envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, EnvelopeError> {
    if !is_envelope_length(envelope.len()) || envelope[..ENC_START] != ENVELOPE_HEADER {
        return Err(EnvelopeError);
    }
    let enc = Ciphertext::try_from(&envelope[ENC_START..COMMITMENT_START]).map_err(|_| EnvelopeError)?;
    let (ciphertext, tag) = envelope[CIPHERTEXT_START..].split_at(envelope.len() - OVERHEAD);

    // A low-order ephemeral X25519 key is refused, as in version 1.
    let secret = DecapsulationKeyRejectNonContrib::from(*seed);
    let mut shared = secret.try_decapsulate(&enc).map_err(|_| EnvelopeError)?;
    let schedule = Schedule::for_mailbox(&shared.0, addr_key);
    shared.0.zeroize();

    let committed = &envelope[COMMITMENT_START..CIPHERTEXT_START];
    if !bool::from(schedule.commitment().ct_eq(committed)) {
        return Err(EnvelopeError);
    }
    let mut padded = Zeroizing::new(ciphertext.to_vec());
    schedule
        .cipher()
        .decrypt_in_place_detached(
            Nonce::from_slice(&schedule.base_nonce),
            &ENVELOPE_HEADER,
            padded.as_mut_slice(),
            Tag::from_slice(tag),
        )
        .map_err(|_| EnvelopeError)?;
    unpad(&padded).map(|message| Zeroizing::new(message.to_vec())).ok_or(EnvelopeError)
}

#[cfg(test)]
mod tests;
