use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use x_wing::kem::Decapsulate;
use x_wing::{DecapsulationKey, ENCAPSULATION_KEY_SIZE};

use super::*;
use crate::crypto::stamp_ephemeral;
use crate::crypto::test_vectors::{array, bytes, items, load, number, text};

/// HPKE KEM number of the RFC 9180 vectors: DHKEM(X25519, HKDF-SHA256).
const HPKE_KEM_X25519: u16 = 0x0020;

/// The address every generated vector is sealed to.
const SEED: [u8; 32] = [0x51; 32];
const ADDR_KEY: [u8; 32] = [0xa7; 32];

fn pattern(length: usize) -> Vec<u8> {
    (0..length).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

/// 64 bytes of encapsulation randomness that differ per vector. Never so in the app: they are random there.
fn randomness(tag: u8) -> [u8; 64] {
    std::array::from_fn(|i| tag ^ u8::try_from(i).unwrap().wrapping_mul(7))
}

fn shared_secret(seed: &[u8; 32], envelope: &[u8]) -> [u8; 32] {
    let enc = Ciphertext::try_from(&envelope[ENC_START..COMMITMENT_START]).unwrap();
    DecapsulationKeyRejectNonContrib::from(*seed).try_decapsulate(&enc).unwrap().0
}

// --- xwing.json: the draft's own vectors ---

#[test]
fn xwing_official_vectors() {
    let vectors = load("xwing.json");
    assert_eq!(items(&vectors["vectors"]).len(), 3);
    for v in items(&vectors["vectors"]) {
        assert_eq!(v["seed"], v["sk"]);
        let seed: [u8; 32] = array(&v["sk"]);
        let public = kem_public_key(&seed);
        assert_eq!(public.to_vec(), bytes(&v["pk"]), "key generation");
        let key = parse_public_key(public.as_slice()).expect("usable key");
        let (ct, ss) = key.encapsulate_deterministic(&array::<64>(&v["eseed"]).into());
        assert_eq!(ct.to_vec(), bytes(&v["ct"]), "ciphertext");
        assert_eq!(ss.to_vec(), bytes(&v["ss"]), "shared secret");
        let ct = Ciphertext::try_from(bytes(&v["ct"]).as_slice()).unwrap();
        assert_eq!(DecapsulationKey::from(seed).decapsulate(&ct).to_vec(), bytes(&v["ss"]), "decapsulation");
        let strict = DecapsulationKeyRejectNonContrib::from(seed).try_decapsulate(&ct).unwrap();
        assert_eq!(strict.to_vec(), bytes(&v["ss"]), "decapsulation, refusing low-order keys");
    }
}

// --- hpke.json: RFC 9180 A.2.1 ---

#[test]
fn hpke_official_key_schedule_encryptions_and_exports() {
    let vectors = load("hpke.json");
    let setup = &vectors["setup"];
    assert_eq!(
        (number(&setup["mode"]), number(&setup["kem_id"]), number(&setup["kdf_id"]), number(&setup["aead_id"])),
        (0, usize::from(HPKE_KEM_X25519), usize::from(HPKE_KDF_HKDF_SHA256), usize::from(HPKE_AEAD_CHACHA20_POLY1305))
    );
    let schedule = Schedule::new(HPKE_KEM_X25519, &array(&setup["shared_secret"]), &bytes(&setup["info"]));
    assert_eq!(schedule.key.to_vec(), bytes(&setup["key"]));
    assert_eq!(schedule.base_nonce.to_vec(), bytes(&setup["base_nonce"]));
    assert_eq!(schedule.exporter.to_vec(), bytes(&setup["exporter_secret"]));

    assert_eq!(items(&vectors["encryptions"]).len(), 6);
    for v in items(&vectors["encryptions"]) {
        // The envelope only ever uses sequence number 0, whose nonce is the base nonce; the others are checked here
        // with the RFC's rule (base nonce XOR sequence number).
        let mut nonce = schedule.base_nonce;
        for (byte, seq) in nonce.iter_mut().rev().zip(number(&v["sequence_number"]).to_le_bytes()) {
            *byte ^= seq;
        }
        assert_eq!(nonce.to_vec(), bytes(&v["nonce"]));
        let mut buffer = bytes(&v["pt"]);
        let tag = schedule
            .cipher()
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), &bytes(&v["aad"]), &mut buffer)
            .unwrap();
        buffer.extend_from_slice(&tag);
        assert_eq!(buffer, bytes(&v["ct"]), "sequence number {}", v["sequence_number"]);
    }

    assert_eq!(items(&vectors["exports"]).len(), 3);
    for v in items(&vectors["exports"]) {
        let mut out = vec![0u8; number(&v["L"])];
        schedule.export(&bytes(&v["exporter_context"]), &mut out);
        assert_eq!(out, bytes(&v["exported_value"]));
    }
}

// --- mailbox-v2.json: written here, checked by packages/core-ts ---

fn seal_vector(name: &str, message: &[u8], tag: u8, public: &[u8]) -> Value {
    let randomness = randomness(tag);
    let envelope = seal_with(&ADDR_KEY, public, message, &randomness).unwrap();
    let schedule = Schedule::for_mailbox(&shared_secret(&SEED, &envelope), &ADDR_KEY);
    let mut vector = json!({
        "name": name,
        "plaintextLength": message.len(),
        "randomness": hex::encode(randomness),
        "kemCiphertext": hex::encode(&envelope[ENC_START..COMMITMENT_START]),
        "sharedSecret": hex::encode(shared_secret(&SEED, &envelope)),
        "key": hex::encode(schedule.key.as_ref()),
        "baseNonce": hex::encode(schedule.base_nonce),
        "commitment": hex::encode(schedule.commitment()),
        "envelopeLength": envelope.len(),
        "envelopeSha256": hex::encode(Sha256::digest(&envelope)),
    });
    // Short envelopes are stored whole; of the long ones, the hash and the message's rule (byte i = i mod 251).
    if envelope.len() <= LEGACY_PREFIX_LENGTH + 2 * MIN_BUCKET {
        vector["plaintext"] = json!(hex::encode(message));
        vector["envelope"] = json!(hex::encode(&envelope));
    }
    vector
}

fn failure(name: &str, envelope: &[u8]) -> Value {
    json!({ "name": name, "seed": hex::encode(SEED), "addrKey": hex::encode(ADDR_KEY), "envelope": hex::encode(envelope) })
}

fn flipped(envelope: &[u8], at: usize) -> Vec<u8> {
    let mut changed = envelope.to_vec();
    changed[at] ^= 0x01;
    changed
}

fn compute_vectors() -> Value {
    let public = kem_public_key(&SEED);
    let buckets: Vec<usize> = (12..=25).map(|k| 1usize << k).collect();

    // Both edges of every bucket.
    let mut padding = vec![json!({ "plaintextLength": 0, "bucket": MIN_BUCKET, "envelopeLength": 62 + MIN_BUCKET })];
    for &bucket in &buckets {
        let largest = bucket - BUCKET_COST - 4;
        padding.push(json!({ "plaintextLength": largest, "bucket": bucket, "envelopeLength": 62 + bucket }));
        if bucket < MAX_BUCKET {
            padding.push(json!({ "plaintextLength": largest + 1, "bucket": 2 * bucket, "envelopeLength": 62 + 2 * bucket }));
        }
    }

    let seal = vec![
        seal_vector("empty", b"", 1, public.as_slice()),
        seal_vector("one byte", b"\x00", 2, public.as_slice()),
        seal_vector("text", "hola, buzón poscuántico".as_bytes(), 3, public.as_slice()),
        seal_vector("largest in the smallest envelope", &pattern(2984), 4, public.as_slice()),
        seal_vector("smallest in the second envelope", &pattern(2985), 5, public.as_slice()),
        seal_vector("largest in the second envelope", &pattern(7080), 6, public.as_slice()),
        seal_vector("smallest in the third envelope", &pattern(7081), 7, public.as_slice()),
        seal_vector("one megabyte", &pattern(1 << 20), 8, public.as_slice()),
    ];

    // The X25519 half of the randomness is the secret of a send stamp: its public key is in the envelope.
    let stamp_secret = [0x24u8; 32];
    let mut stamped_randomness = randomness(9);
    stamped_randomness[32..].copy_from_slice(&stamp_secret);
    let stamped = seal_with(&ADDR_KEY, public.as_slice(), b"stamped", &stamped_randomness).unwrap();
    let stamp = json!({
        "stampSecret": hex::encode(stamp_secret),
        "stampKey": hex::encode(x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(stamp_secret)).to_bytes()),
        "stampKeyOffset": STAMP_KEY_START,
        "randomness": hex::encode(stamped_randomness),
        "plaintext": hex::encode(b"stamped"),
        "envelope": hex::encode(&stamped),
    });

    let base = seal_with(&ADDR_KEY, public.as_slice(), b"must not open", &randomness(10)).unwrap();
    let other_seed = [0x52u8; 32];
    let other_addr_key = [0xa8u8; 32];
    let key = parse_public_key(public.as_slice()).unwrap();
    let raw = |total: usize, fill: &dyn Fn(&mut [u8])| seal_region(&ADDR_KEY, &key, total, &randomness(11), fill).unwrap();
    let mut failures = vec![
        failure("key commitment changed", &flipped(&base, COMMITMENT_START)),
        failure("key commitment changed in its last byte", &flipped(&base, CIPHERTEXT_START - 1)),
        failure("ML-KEM ciphertext changed", &flipped(&base, ENC_START)),
        failure("ML-KEM ciphertext changed in its last byte", &flipped(&base, STAMP_KEY_START - 1)),
        failure("ephemeral X25519 key changed", &flipped(&base, STAMP_KEY_START)),
        failure("message ciphertext changed", &flipped(&base, CIPHERTEXT_START)),
        failure("tag changed", &flipped(&base, base.len() - 1)),
        failure("one byte short", &base[..base.len() - 1]),
        failure("one byte long", &[base.as_slice(), &[0]].concat()),
        failure("only the header and the tag", &base[..OVERHEAD]),
        failure("empty", &[]),
        failure("version 1 header on a version 2 body", &[&[0x01, 0x01], &base[2..]].concat()),
        failure("unknown suite", &[&[0x02, 0x02], &base[2..]].concat()),
        failure("unknown version", &[&[0x03, 0x01], &base[2..]].concat()),
        failure("length prefix beyond the padded message", &raw(base.len(), &|padded| {
            let beyond = u32::try_from(padded.len() - 3).unwrap();
            padded[..4].copy_from_slice(&beyond.to_be_bytes());
        })),
        failure("a length that is not in the table, otherwise well sealed", &raw(62 + 6000, &|_| {})),
        failure("below the smallest envelope, otherwise well sealed", &raw(62 + 2048, &|_| {})),
    ];
    let mut wrong_address = failure("sealed to another address with the same key", &base);
    wrong_address["addrKey"] = json!(hex::encode(other_addr_key));
    failures.push(wrong_address);
    let mut wrong_seed = failure("another key", &base);
    wrong_seed["seed"] = json!(hex::encode(other_seed));
    failures.push(wrong_seed);

    json!({
        "description": "NightMail mailbox envelope, version 2 (X-Wing + HPKE key schedule + key commitment). Generated by apps/desktop/src-tauri/src/envelope/tests.rs (NIGHTMAIL_WRITE_VECTORS=1); the specification is in README.md §5. Lowercase hex without 0x. packages/core-ts must open `seal` and `stamp`, rebuild every byte from the KEM ciphertext (OpenSSL cannot be handed the ML-KEM randomness), and reject `openFailures`.",
        "constants": {
            "version": ENVELOPE_HEADER[0],
            "suite": SUITE,
            "domain": std::str::from_utf8(MAILBOX_DOMAIN).unwrap(),
            "commitDomain": std::str::from_utf8(COMMIT_DOMAIN).unwrap(),
            "keyHashDomain": std::str::from_utf8(KEY_HASH_DOMAIN).unwrap(),
            "hpkeKemId": HPKE_KEM_XWING,
            "hpkeKdfId": HPKE_KDF_HKDF_SHA256,
            "hpkeAeadId": HPKE_AEAD_CHACHA20_POLY1305,
            "kemPublicKeyLength": KEM_PUBLIC_KEY_LENGTH,
            "kemCiphertextLength": KEM_CIPHERTEXT_LENGTH,
            "commitmentLength": COMMITMENT_LENGTH,
            "tagLength": TAG_LENGTH,
            "stampKeyOffset": STAMP_KEY_START,
            "overhead": OVERHEAD,
            "maxPlaintextLength": MAX_PLAINTEXT_LENGTH,
            "maxEnvelopeLength": MAX_ENVELOPE_LENGTH,
            "buckets": buckets,
        },
        "recipient": {
            "seed": hex::encode(SEED),
            "addrKey": hex::encode(ADDR_KEY),
            "publicKey": hex::encode(public.as_slice()),
            "keyHash": hex::encode(kem_key_hash(public.as_slice()).unwrap()),
        },
        "padding": padding,
        "seal": seal,
        "stamp": stamp,
        "openFailures": failures,
        "sealFailures": { "plaintextLengthTooLarge": MAX_PLAINTEXT_LENGTH + 1 },
    })
}

/// The message of a `seal` vector: `plaintext`, or `plaintextLength` bytes where byte `i` is `i mod 251`.
fn seal_message(v: &Value) -> Vec<u8> {
    v.get("plaintext").map_or_else(|| pattern(number(&v["plaintextLength"])), bytes)
}

#[test]
fn vectors_are_the_ones_the_server_checks() {
    let vectors = compute_vectors();
    let path = format!("{}/../../../packages/test-vectors/crypto/mailbox-v2.json", env!("CARGO_MANIFEST_DIR"));
    if std::env::var_os("NIGHTMAIL_WRITE_VECTORS").is_some() {
        std::fs::write(&path, serde_json::to_string_pretty(&vectors).unwrap() + "\n").unwrap();
    }
    let stored = load("mailbox-v2.json");
    assert_eq!(stored, vectors, "run again with NIGHTMAIL_WRITE_VECTORS=1 if the format changed on purpose");
}

#[test]
fn stored_envelopes_open_and_have_the_sizes_of_version_1() {
    let vectors = load("mailbox-v2.json");
    let (seed, addr_key) = (array(&vectors["recipient"]["seed"]), array(&vectors["recipient"]["addrKey"]));
    assert_eq!(items(&vectors["seal"]).len(), 8);
    for v in items(&vectors["seal"]) {
        let Some(envelope) = v.get("envelope").map(bytes) else { continue };
        assert_eq!(envelope.len(), number(&v["envelopeLength"]));
        assert_eq!(open_envelope(&seed, &addr_key, &envelope).unwrap().to_vec(), seal_message(v), "{}", v["name"]);
    }
    let stamp = &vectors["stamp"];
    let envelope = bytes(&stamp["envelope"]);
    assert_eq!(stamp_key(&envelope), Some(array(&stamp["stampKey"])));
    assert_eq!(open_envelope(&seed, &addr_key, &envelope).unwrap().to_vec(), bytes(&stamp["plaintext"]));

    // The same totals as version 1 (`crypto`): 62 bytes plus the bucket.
    assert_eq!(items(&vectors["padding"]).len(), 1 + 14 * 2 - 1);
    for v in items(&vectors["padding"]) {
        let length = number(&v["plaintextLength"]);
        assert_eq!(bucket_for(length), number(&v["bucket"]), "{length}");
        assert!(is_envelope_length(number(&v["envelopeLength"])));
        assert_eq!(number(&v["envelopeLength"]), LEGACY_PREFIX_LENGTH + number(&v["bucket"]));
    }
    assert_eq!(LEGACY_PREFIX_LENGTH + bucket_for(0), 4158);
    assert_eq!(MAX_ENVELOPE_LENGTH, 62 + 32 * 1024 * 1024, "what the server takes");
    assert_eq!(MAX_PLAINTEXT_LENGTH, 33_553_320);
}

#[test]
fn open_failures_are_one_error() {
    let vectors = load("mailbox-v2.json");
    assert_eq!(items(&vectors["openFailures"]).len(), 19);
    for v in items(&vectors["openFailures"]) {
        let result = open_envelope(&array(&v["seed"]), &array(&v["addrKey"]), &bytes(&v["envelope"]));
        assert_eq!(result.err(), Some(EnvelopeError), "{}", v["name"]);
    }
}

/// The failures that are not caught by a length or a header are caught by the commitment, before any decryption:
/// with the commitment check alone, they are already refused.
#[test]
fn a_wrong_key_is_caught_by_the_commitment() {
    let vectors = load("mailbox-v2.json");
    let commitment_ok = |v: &Value| {
        let envelope = bytes(&v["envelope"]);
        if !is_envelope_length(envelope.len()) || envelope[..2] != ENVELOPE_HEADER {
            return None;
        }
        let schedule = Schedule::for_mailbox(&shared_secret(&array(&v["seed"]), &envelope), &array(&v["addrKey"]));
        Some(schedule.commitment()[..] == envelope[COMMITMENT_START..CIPHERTEXT_START])
    };
    let by_name = |name: &str| items(&vectors["openFailures"]).iter().find(|v| text(&v["name"]) == name).unwrap();
    for name in [
        "key commitment changed",
        "ML-KEM ciphertext changed",
        "ML-KEM ciphertext changed in its last byte",
        "ephemeral X25519 key changed",
        "sealed to another address with the same key",
        "another key",
    ] {
        assert_eq!(commitment_ok(by_name(name)), Some(false), "{name}");
    }
    // These keep a right commitment: the tag or the padding stops them.
    for name in ["message ciphertext changed", "tag changed", "length prefix beyond the padded message"] {
        assert_eq!(commitment_ok(by_name(name)), Some(true), "{name}");
    }
}

// --- mailbox-v2-ts.json: sealed by packages/core-ts with OpenSSL's ML-KEM ---

#[test]
fn envelopes_sealed_by_the_server_code_open() {
    let vectors = load("mailbox-v2-ts.json");
    let (seed, addr_key) = (array(&vectors["recipient"]["seed"]), array(&vectors["recipient"]["addrKey"]));
    assert_eq!(kem_public_key(&seed).to_vec(), bytes(&vectors["recipient"]["publicKey"]));
    assert!(items(&vectors["open"]).len() >= 5);
    for v in items(&vectors["open"]) {
        let envelope = bytes(&v["envelope"]);
        assert_eq!(open_envelope(&seed, &addr_key, &envelope).unwrap().to_vec(), seal_message(v), "{}", v["name"]);
    }
    assert!(items(&vectors["openFailures"]).len() >= 2);
    for v in items(&vectors["openFailures"]) {
        let result = open_envelope(&seed, &addr_key, &bytes(&v["envelope"]));
        assert_eq!(result.err(), Some(EnvelopeError), "{}", v["name"]);
    }
}

/// The server's code built an envelope around a low-order ephemeral X25519 key, with the commitment and the tag of
/// the all-zero X25519 secret. Only the refusal of non-contributory keys stops it: a decapsulation that accepts them
/// reaches the very shared secret the commitment was made with.
#[test]
fn a_low_order_ephemeral_key_is_only_stopped_by_the_contributory_check() {
    let vectors = load("mailbox-v2-ts.json");
    let (seed, addr_key): ([u8; 32], [u8; 32]) = (array(&vectors["recipient"]["seed"]), array(&vectors["recipient"]["addrKey"]));
    let forged: Vec<&Value> =
        items(&vectors["openFailures"]).iter().filter(|v| text(&v["name"]).starts_with("low-order")).collect();
    assert!(!forged.is_empty());
    for v in forged {
        let envelope = bytes(&v["envelope"]);
        let enc = Ciphertext::try_from(&envelope[ENC_START..COMMITMENT_START]).unwrap();
        let lenient = DecapsulationKey::from(seed).decapsulate(&enc);
        let schedule = Schedule::for_mailbox(&lenient.0, &addr_key);
        assert_eq!(schedule.commitment()[..], envelope[COMMITMENT_START..CIPHERTEXT_START], "{}", v["name"]);
        assert_eq!(open_envelope(&seed, &addr_key, &envelope).err(), Some(EnvelopeError));
    }
}

// --- Behaviour ---

#[test]
fn seal_envelope_uses_fresh_randomness_and_opens() {
    let public = kem_public_key(&SEED);
    let a = seal_envelope(&ADDR_KEY, public.as_slice(), b"hola").unwrap();
    let b = seal_envelope(&ADDR_KEY, public.as_slice(), b"hola").unwrap();
    assert_eq!(a.len(), 4158);
    assert_ne!(a[ENC_START..STAMP_KEY_START], b[ENC_START..STAMP_KEY_START], "ML-KEM ciphertext");
    assert_ne!(a[STAMP_KEY_START..COMMITMENT_START], b[STAMP_KEY_START..COMMITMENT_START], "ephemeral X25519 key");
    assert_ne!(a[COMMITMENT_START..CIPHERTEXT_START], b[COMMITMENT_START..CIPHERTEXT_START], "commitment");
    assert_eq!(open_envelope(&SEED, &ADDR_KEY, &a).unwrap().as_slice(), b"hola");
    assert_eq!(open_envelope(&SEED, &ADDR_KEY, &b).unwrap().as_slice(), b"hola");
    assert_eq!(open_envelope(&SEED, &[0xa8; 32], &a).err(), Some(EnvelopeError), "another address");
}

#[test]
fn an_envelope_sealed_for_a_stamp_carries_the_stamps_key_and_opens() {
    let public = kem_public_key(&SEED);
    let (secret, stamp_public) = stamp_ephemeral();
    let envelope = seal_envelope_stamped(&ADDR_KEY, public.as_slice(), b"hello", &secret).unwrap();
    assert_eq!(envelope[1090..1122], stamp_public, "the ephemeral public key the stamp was proved for");
    assert_eq!(stamp_key(&envelope), Some(stamp_public));
    assert_eq!(open_envelope(&SEED, &ADDR_KEY, &envelope).unwrap().as_slice(), b"hello");
    let again = seal_envelope_stamped(&ADDR_KEY, public.as_slice(), b"hello", &secret).unwrap();
    assert_eq!(stamp_key(&again), Some(stamp_public));
    assert_ne!(envelope[ENC_START..STAMP_KEY_START], again[ENC_START..STAMP_KEY_START], "fresh ML-KEM randomness each time");
    assert_eq!(stamp_key(&envelope[..envelope.len() - 1]), None);
    assert_eq!(stamp_key(&[&[1u8, 1], &envelope[2..]].concat()), None, "a version 1 envelope keeps its key elsewhere");
}

#[test]
fn every_bucket_edge_round_trips_up_to_a_megabyte_and_the_largest_message_fits() {
    let public = kem_public_key(&SEED);
    for k in 12..=20 {
        let largest = (1usize << k) - BUCKET_COST - 4;
        for (length, total) in [(largest, 62 + (1 << k)), (largest + 1, 62 + (2 << k))] {
            let message = pattern(length);
            let envelope = seal_envelope(&ADDR_KEY, public.as_slice(), &message).unwrap();
            assert_eq!(envelope.len(), total, "{length}");
            assert_eq!(open_envelope(&SEED, &ADDR_KEY, &envelope).unwrap().as_slice(), message, "{length}");
        }
    }
    let largest = pattern(MAX_PLAINTEXT_LENGTH);
    let envelope = seal_envelope(&ADDR_KEY, public.as_slice(), &largest).unwrap();
    assert_eq!(envelope.len(), MAX_ENVELOPE_LENGTH);
    assert_eq!(open_envelope(&SEED, &ADDR_KEY, &envelope).unwrap().as_slice(), largest);
    let too_large = vec![0u8; MAX_PLAINTEXT_LENGTH + 1];
    assert_eq!(seal_envelope(&ADDR_KEY, public.as_slice(), &too_large), Err(SealError));
}

#[test]
fn keys_that_cannot_be_sealed_to() {
    let vectors = load("kem-key.json");
    assert!(items(&vectors["rejected"]).len() >= 20);
    for v in items(&vectors["rejected"]) {
        let key = bytes(&v["publicKey"]);
        assert!(!is_usable_kem_public_key(&key), "{}", v["name"]);
        assert_eq!(seal_envelope(&ADDR_KEY, &key, b"x"), Err(SealError), "{}", v["name"]);
    }
    for v in items(&vectors["addresses"]) {
        let key = bytes(&v["kem"]["publicKey"]);
        assert_eq!(key.len(), ENCAPSULATION_KEY_SIZE);
        assert!(is_usable_kem_public_key(&key));
        assert_eq!(kem_key_hash(&key).unwrap().to_vec(), bytes(&v["kem"]["keyHash"]));
    }
    assert_eq!(kem_key_hash(&[0u8; 1215]), None);
    assert_eq!(kem_key_hash(&[0u8; 32]), None);
}

/// Timings of the three operations, for the notes of the work. Run on purpose:
/// `cargo test --lib envelope::tests::timings -- --ignored --nocapture`.
#[test]
#[ignore = "prints timings; it checks nothing"]
fn timings() {
    use std::time::Instant;
    const ROUNDS: u32 = 2000;
    let per = |start: Instant| start.elapsed() / ROUNDS;
    let start = Instant::now();
    for i in 0..ROUNDS {
        std::hint::black_box(kem_public_key(&[u8::try_from(i % 256).unwrap(); 32]));
    }
    println!("derive the public key from the seed: {:?}", per(start));
    let public = kem_public_key(&SEED);
    let message = pattern(1500);
    let start = Instant::now();
    for _ in 0..ROUNDS {
        std::hint::black_box(seal_envelope(&ADDR_KEY, public.as_slice(), &message).unwrap());
    }
    println!("seal (4158-byte envelope): {:?}", per(start));
    let envelope = seal_envelope(&ADDR_KEY, public.as_slice(), &message).unwrap();
    let start = Instant::now();
    for _ in 0..ROUNDS {
        std::hint::black_box(open_envelope(&SEED, &ADDR_KEY, &envelope).unwrap());
    }
    println!("open (4158-byte envelope): {:?}", per(start));
    let start = Instant::now();
    for _ in 0..ROUNDS {
        std::hint::black_box(is_usable_kem_public_key(public.as_slice()));
    }
    println!("validate a public key: {:?}", per(start));
    let start = Instant::now();
    for _ in 0..ROUNDS {
        std::hint::black_box(kem_key_hash(public.as_slice()));
    }
    println!("hash a public key: {:?}", per(start));
    let megabyte = pattern(1 << 20);
    let start = Instant::now();
    let sealed = seal_envelope(&ADDR_KEY, public.as_slice(), &megabyte).unwrap();
    let sealed_in = start.elapsed();
    let start = Instant::now();
    open_envelope(&SEED, &ADDR_KEY, &sealed).unwrap();
    println!("one megabyte: seal {sealed_in:?}, open {:?}", start.elapsed());
}
