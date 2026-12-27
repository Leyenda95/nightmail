use std::collections::HashSet;

use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{Value, json};

use super::*;

fn padded(text: &[u8]) -> Vec<u8> {
    let mut plaintext = text.to_vec();
    plaintext.resize(BOX_PLAINTEXT, 0);
    plaintext
}

#[test]
fn sizes_match_the_smallest_envelope() {
    assert_eq!(RECORD_LENGTH, 62 + 4096);
    assert_eq!(BOX_PLAINTEXT, 4002);
    assert_eq!(room_in(1), 3997);
    assert_eq!(room_in(4), 3997 + 3 * 4001);
}

#[test]
fn a_seed_gives_one_channel_and_the_reader_follows_the_writer() {
    let mut writer = WriteCap::from_seed(&[7; 32]);
    let again = WriteCap::from_seed(&[7; 32]);
    assert_eq!(writer.box_id(), again.box_id());
    assert_ne!(writer.box_id(), WriteCap::from_seed(&[8; 32]).box_id());
    let mut reader = ReadCap::from_bytes(writer.read_cap().to_bytes().as_ref()).unwrap();
    let mut ids = HashSet::new();
    for i in 0..20u8 {
        assert_eq!(reader.box_id(), writer.box_id());
        let sealed = writer.seal(&[i; 32], &padded(&[i; 100])).unwrap();
        assert_eq!(sealed.id, writer.box_id());
        assert_eq!(sealed.record.len(), RECORD_LENGTH);
        let opened = reader.open(&sealed.record).unwrap();
        assert_eq!(&opened.plaintext[..100], &[i; 100]);
        assert_eq!(*opened.collect_secret, reader.collect_secret());
        assert!(ids.insert(sealed.id), "every box has an id of its own");
        writer.advance();
        reader.advance();
    }
}

/// The state of the next box is HKDF of this one's with the label `next`, whatever else its position gives
///: the names of a channel's boxes must never change.
#[test]
fn advancing_takes_the_next_state_of_the_channel() {
    let mut reader = WriteCap::from_seed(&[7; 32]).read_cap();
    let mut state = *reader.state;
    for _ in 0..5 {
        let info = [&b"nightmail/box/v2/next"[..], &reader.root].concat();
        let mut next = [0u8; 32];
        Hkdf::<Sha256>::new(None, &state).expand(&info, &mut next).unwrap();
        state = next;
        reader.advance();
        assert_eq!(*reader.state, state);
    }
}

#[test]
fn a_write_capability_survives_storage_and_a_wrong_one_is_refused() {
    let mut writer = WriteCap::generate();
    writer.advance();
    let stored = writer.to_bytes();
    let back = WriteCap::from_bytes(stored.as_ref()).unwrap();
    assert_eq!(back.box_id(), writer.box_id());
    let sealed = back.seal(&[0; 32], &padded(b"x")).unwrap();
    assert!(writer.read_cap().open(&sealed.record).is_ok());
    // A secret that is not the root's, a root that is not a key, a short one.
    let mut wrong = *stored;
    wrong[0] ^= 1;
    assert!(WriteCap::from_bytes(&wrong).is_err());
    assert!(WriteCap::from_bytes(&stored[..95]).is_err());
    let mut bad_root = *writer.read_cap().to_bytes();
    bad_root[..32].copy_from_slice(&[0xff; 32]);
    assert!(ReadCap::from_bytes(&bad_root).is_err());
    // A point of small order as the root would make every id one of 8 points.
    let mut identity = [0u8; READ_CAP_LENGTH];
    identity[0] = 1;
    assert!(ReadCap::from_bytes(&identity).is_err());
    let mut order_two = [0u8; READ_CAP_LENGTH];
    order_two[..32].copy_from_slice(&[0xff; 32]);
    (order_two[0], order_two[31]) = (0xec, 0x7f);
    assert!(ReadCap::from_bytes(&order_two).is_err());
    assert_ne!(writer.read_cap(), WriteCap::generate().read_cap());
}

#[test]
fn the_server_check_is_plain_ed25519_against_the_id() {
    let writer = WriteCap::from_seed(&[1; 32]);
    let sealed = writer.seal(&[9; 32], &padded(b"hello")).unwrap();
    let record = &sealed.record;
    let message = [&b"nightmail/box/v1"[..], &sealed.id, &record[..64], &record[128..]].concat();
    let signature = Signature::from_slice(&record[64..128]).unwrap();
    let id_key = VerifyingKey::from_bytes(&sealed.id).unwrap();
    assert!(id_key.verify_strict(&message, &signature).is_ok());
    // Not by the channel's root key: the signature says nothing of the channel.
    let root: [u8; 32] = writer.read_cap().to_bytes()[..32].try_into().unwrap();
    assert!(VerifyingKey::from_bytes(&root).unwrap().verify_strict(&message, &signature).is_err());
    let tombstone = Signature::from_bytes(&sealed.tombstone);
    let tombstone_message = [&b"nightmail/box-tombstone/v1"[..], &sealed.id].concat();
    assert!(id_key.verify_strict(&tombstone_message, &tombstone).is_ok());
    assert!(id_key.verify_strict(&message, &tombstone).is_err());
    // The collect tag opens with the reader's secret.
    let tag: [u8; 32] = Sha256::new()
        .chain_update(b"nightmail/box-collect/v1")
        .chain_update(sealed.id)
        .chain_update(writer.read_cap().collect_secret())
        .finalize()
        .into();
    assert_eq!(&record[32..64], &tag);
    assert_eq!(&record[..32], &[9; 32]);
}

#[test]
fn a_box_is_refused_if_touched_out_of_place_or_from_another_channel() {
    let mut writer = WriteCap::from_seed(&[2; 32]);
    let reader = writer.read_cap();
    let sealed = writer.seal(&[0; 32], &padded(b"one")).unwrap();
    for at in [0, 33, 70, 130, 200, RECORD_LENGTH - 1] {
        let mut changed = sealed.record.clone();
        changed[at] ^= 1;
        assert_eq!(reader.open(&changed).err(), Some(BoxError), "byte {at}");
    }
    assert!(reader.open(&sealed.record[1..]).is_err());
    // The next box of the same channel does not open at this position, nor does another channel's.
    writer.advance();
    let next = writer.seal(&[0; 32], &padded(b"two")).unwrap();
    assert!(reader.open(&next.record).is_err());
    let other = WriteCap::from_seed(&[3; 32]).seal(&[0; 32], &padded(b"one")).unwrap();
    assert!(reader.open(&other.record).is_err());
    // Whoever only reads cannot write: a box sealed with another secret under the reader's root does not open.
    let mut forged = *WriteCap::from_seed(&[4; 32]).to_bytes();
    forged[32..].copy_from_slice(reader.to_bytes().as_ref());
    assert!(WriteCap::from_bytes(&forged).is_err());
}

#[test]
fn sealing_is_deterministic_and_different_contents_never_share_a_nonce() {
    let writer = WriteCap::from_seed(&[5; 32]);
    let a = writer.seal(&[1; 32], &padded(b"same")).unwrap();
    let b = writer.seal(&[1; 32], &padded(b"same")).unwrap();
    assert_eq!(a.record, b.record);
    let c = writer.seal(&[1; 32], &padded(b"other")).unwrap();
    assert_ne!(a.record[128..140], c.record[128..140]);
    assert!(writer.seal(&[1; 32], b"short").is_err());
}

/// What the server holds of a box: its id and its record. No byte string of 8 bytes or more is shared by two boxes of
/// one channel (beyond the fields the test fixes), none of them holds the channel's root key, and the boxes of one
/// channel look no more alike than those of two.
#[test]
fn two_boxes_of_one_channel_cannot_be_related_without_the_capability() {
    let windows = |bytes: &[u8]| bytes.windows(8).map(<[u8]>::to_vec).collect::<HashSet<_>>();
    let mut writer = WriteCap::from_seed(&[6; 32]);
    let root = writer.read_cap().to_bytes()[..32].to_vec();
    let mut seen: Vec<(Vec<u8>, HashSet<Vec<u8>>)> = Vec::new();
    for i in 0..12u8 {
        // The same content and a random bind in every box: only the channel's values differ.
        let sealed = writer.seal(&crate::crypto::random_bytes(), &padded(b"the very same mail")).unwrap();
        let held = [&sealed.id[..], &sealed.record].concat();
        assert!(!held.windows(32).any(|window| window == root), "box {i} holds the root key");
        let its = windows(&held);
        for (other, theirs) in &seen {
            assert!(its.is_disjoint(theirs), "box {i} shares bytes with another box of its channel");
            assert_ne!(&held[..32], &other[..32]);
        }
        seen.push((held, its));
        writer.advance();
    }
    // The ids are points only the state leads to: from the root and a wrong state, never the same id.
    let reader = WriteCap::from_seed(&[6; 32]).read_cap();
    let mut wrong = *reader.to_bytes();
    wrong[40] ^= 1;
    let mut wrong = ReadCap::from_bytes(&wrong).unwrap();
    let ids: HashSet<[u8; 32]> = seen.iter().map(|(held, _)| held[..32].try_into().unwrap()).collect();
    for _ in 0..12 {
        assert!(!ids.contains(&wrong.box_id()));
        wrong.advance();
    }
    // A later state does not give the earlier boxes: a reader let in at box 5 reads from there on only.
    let mut writer = WriteCap::from_seed(&[6; 32]);
    let first = writer.seal(&[0; 32], &padded(b"early")).unwrap();
    (0..5).for_each(|_| writer.advance());
    let mut late = writer.read_cap();
    assert!(late.open(&first.record).is_err());
    for _ in 0..12 {
        assert_ne!(late.box_id(), first.id);
        late.advance();
    }
}

/// The ids of a channel are spread like random points: their bytes show no bias a channel would give away (each bit
/// set about half the time over many boxes of one channel and of many).
#[test]
fn ids_of_one_channel_are_spread_like_those_of_many() {
    let ones = |ids: &[[u8; 32]]| ids.iter().flat_map(|id| id.iter()).map(|byte| byte.count_ones()).sum::<u32>();
    let mut writer = WriteCap::from_seed(&[11; 32]);
    let mut one_channel = Vec::new();
    for _ in 0..200 {
        one_channel.push(writer.box_id());
        writer.advance();
    }
    let many: Vec<[u8; 32]> = (0..200u8).map(|i| WriteCap::from_seed(&[i; 32]).box_id()).collect();
    // 200 ids × 256 bits: 25 600 expected ones, standard deviation 113. Both within 5 deviations.
    for total in [ones(&one_channel), ones(&many)] {
        assert!((25_035..=26_165).contains(&total), "{total} ones");
    }
    // The first byte and the sign bit of two consecutive ids agree about as often as chance says.
    let same_first = one_channel.windows(2).filter(|pair| pair[0][0] == pair[1][0]).count();
    assert!(same_first < 10, "{same_first} consecutive ids share their first byte");
}

#[test]
fn a_message_is_split_over_boxes_and_put_together_again() {
    for length in [0, 1, 3996, 3997, 3998, 7998, 7999, 16_000] {
        let message: Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();
        let boxes = split(&message);
        assert_eq!(boxes.len(), boxes_for(length), "{length}");
        assert!(boxes.iter().all(|plaintext| plaintext.len() == BOX_PLAINTEXT));
        let mut partial = Partial::default();
        let mut whole = None;
        for (i, plaintext) in boxes.iter().enumerate() {
            assert!(whole.is_none());
            whole = partial.push(plaintext, 16_000);
            assert_eq!(whole.is_some(), i + 1 == boxes.len());
        }
        assert_eq!(whole.unwrap().as_slice(), message.as_slice());
        assert!(partial.0.is_empty());
    }
    assert!(room_in(boxes_for(16_000)) >= 16_000);
}

#[test]
fn boxes_out_of_place_drop_what_was_begun() {
    let long: Vec<u8> = vec![7; 9000];
    let boxes = split(&long);
    let mut partial = Partial::default();
    // A continuation with nothing begun.
    assert!(partial.push(&boxes[1], 16_000).is_none());
    assert!(partial.0.is_empty());
    // A message begun and then another one begun: the second wins.
    assert!(partial.push(&boxes[0], 16_000).is_none());
    let short = split(b"short");
    assert_eq!(partial.push(&short[0], 16_000).unwrap().as_slice(), b"short");
    // An empty box changes nothing; an unknown kind drops the message begun.
    assert!(partial.push(&boxes[0], 16_000).is_none());
    assert!(partial.push(&padded(&[EMPTY]), 16_000).is_none());
    assert!(!partial.0.is_empty());
    assert!(partial.push(&padded(&[0x7f]), 16_000).is_none());
    assert!(partial.0.is_empty());
    // A message longer than allowed is not begun.
    assert!(partial.push(&boxes[0], 8000).is_none());
    assert!(partial.0.is_empty());
}

/// `packages/test-vectors/crypto/box.json`: boxes the server's tests check with its own code
/// (`apps/server/test/boxes.test.ts`). Written again with `NIGHTMAIL_WRITE_VECTORS=1`.
#[test]
fn vectors_are_the_ones_the_server_checks() {
    let seed = [0x42u8; 32];
    let mut writer = WriteCap::from_seed(&seed);
    let read_cap = hex::encode(writer.read_cap().to_bytes().as_ref());
    // Every box written with the same send stamp (never so in the app: a stamp pays for one box).
    let stamp_secret = [0x24u8; 32];
    let mut boxes = Vec::new();
    for i in 0..4u8 {
        let plaintext = padded(format!("box {i}").as_bytes());
        let (bind, stamp_for) = stamp_for(&stamp_secret, &writer.box_id());
        let sealed = writer.seal(&bind, &plaintext).unwrap();
        boxes.push(json!({
            "id": hex::encode(sealed.id),
            "bind": hex::encode(bind),
            "stampFor": hex::encode(stamp_for),
            "plaintext": hex::encode(format!("box {i}")),
            "record": hex::encode(&sealed.record),
            "collectSecret": hex::encode(writer.read_cap().collect_secret()),
            "tombstone": hex::encode(sealed.tombstone),
        }));
        writer.advance();
    }
    // Records for the channel's first box that its reader must refuse, each with the same content as `boxes[0]`.
    // `signed`: by the box's own key, as only a writer of the channel can; then the server, which checks that
    // signature and nothing else, stores it, and the collect tag is all that tells the reader.
    let first = WriteCap::from_seed(&seed);
    let (bind, _) = stamp_for(&stamp_secret, &first.box_id());
    let good = first.seal(&bind, &padded(b"box 0")).unwrap().record;
    let good_tag: [u8; 32] = good[32..64].try_into().unwrap();
    let mut next = WriteCap::from_seed(&seed);
    next.advance();
    let next_tag: [u8; 32] = next.seal(&bind, &padded(b"box 1")).unwrap().record[32..64].try_into().unwrap();
    let mut flipped_tag = good_tag;
    flipped_tag[31] ^= 1;
    let resigned = |tag: &[u8; 32]| first.seal_with_tag(&bind, tag, &padded(b"box 0")).unwrap().record;
    let touched = |at: usize| {
        let mut record = good.clone();
        record[at] ^= 1;
        record
    };
    let refused = [
        ("the collect tag of the channel's next box, signed by the writer", resigned(&next_tag), true),
        ("a collect tag one bit away, signed by the writer", resigned(&flipped_tag), true),
        ("a collect tag of zeros, signed by the writer", resigned(&[0; 32]), true),
        ("the collect tag's first byte changed on the way", touched(32), false),
        ("the collect tag's last byte changed on the way", touched(63), false),
    ];
    let refused: Vec<Value> = refused
        .iter()
        .map(|(name, record, signed)| json!({ "name": name, "record": hex::encode(record), "signed": signed }))
        .collect();
    // The slots of the first two boxes in a group's answer with this nonce: the first with its record, the
    // second gone, collected with its secret. Their SHA-256: the server's tests make the same slots and compare.
    let group_nonce = [0x17u8; 16];
    let slot_digest = |at: usize, held: Found| {
        let id: [u8; 32] = hex::decode(boxes[at]["id"].as_str().unwrap()).unwrap().try_into().unwrap();
        hex::encode(Sha256::digest(Group::slot(&id, &group_nonce, &held)))
    };
    let group = json!({
        "nonce": hex::encode(group_nonce),
        "recordSlot": slot_digest(0, Found::Record(hex::decode(boxes[0]["record"].as_str().unwrap()).unwrap())),
        "goneSlot": slot_digest(1, Found::Gone(hex::decode(boxes[1]["collectSecret"].as_str().unwrap()).unwrap())),
    });
    // The same two in the file of a round with that nonce.
    let round_digest = |at: usize, held: Found| {
        let id: [u8; 32] = hex::decode(boxes[at]["id"].as_str().unwrap()).unwrap().try_into().unwrap();
        hex::encode(Sha256::digest(round_slot(&id, &group_nonce, &held)))
    };
    let round = json!({
        "nonce": hex::encode(group_nonce),
        "recordSlot": round_digest(0, Found::Record(hex::decode(boxes[0]["record"].as_str().unwrap()).unwrap())),
        "goneSlot": round_digest(1, Found::Gone(hex::decode(boxes[1]["collectSecret"].as_str().unwrap()).unwrap())),
    });
    let vectors = json!({
        "description": "Private boxes: a channel from a seed, its read capability and its first boxes; records for its first box that a reader refuses by their collect tag (bytes 32..64), which is its key commitment; and the SHA-256 of the slots of its first two boxes in a group's answer and in the file of a round. Generated by apps/desktop/src-tauri/src/boxes/tests.rs.",
        "seed": hex::encode(seed),
        "readCap": read_cap,
        "stampSecret": hex::encode(stamp_secret),
        "stampKey": hex::encode(x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(stamp_secret)).to_bytes()),
        "boxes": boxes,
        "refused": refused,
        "group": group,
        "round": round,
    });
    let path = format!("{}/../../../packages/test-vectors/crypto/box.json", env!("CARGO_MANIFEST_DIR"));
    if std::env::var_os("NIGHTMAIL_WRITE_VECTORS").is_some() {
        std::fs::write(&path, serde_json::to_string_pretty(&vectors).unwrap() + "\n").unwrap();
    }
    let stored: Value = crate::crypto::test_vectors::load("box.json");
    assert_eq!(stored, vectors, "run again with NIGHTMAIL_WRITE_VECTORS=1 if the format changed on purpose");
    // And they read back from the stored read capability alone.
    let mut reader = ReadCap::from_bytes(&hex::decode(stored["readCap"].as_str().unwrap()).unwrap()).unwrap();
    for (i, vector) in stored["boxes"].as_array().unwrap().iter().enumerate() {
        let opened = reader.open(&hex::decode(vector["record"].as_str().unwrap()).unwrap()).unwrap();
        assert!(opened.plaintext.starts_with(format!("box {i}").as_bytes()));
        reader.advance();
    }
    // The refused ones, from the stored bytes alone: none opens, and the signed ones are told from the changed ones.
    let reader = ReadCap::from_bytes(&hex::decode(stored["readCap"].as_str().unwrap()).unwrap()).unwrap();
    let cases = stored["refused"].as_array().unwrap();
    assert_eq!(cases.len(), 5);
    for case in cases {
        let record = hex::decode(case["record"].as_str().unwrap()).unwrap();
        assert_eq!(reader.open(&record).err(), Some(BoxError), "{}", case["name"]);
        assert_eq!(reader.signed(&record), case["signed"].as_bool().unwrap(), "{}", case["name"]);
    }
}

/// The key commitment: a record opens only if its collect tag (bytes 32..64) is the one the reader works out for its
/// own position. The signature and the encryption of these are the writer's own and right, so nothing else refuses
/// them.
#[test]
fn a_box_with_another_collect_tag_is_refused_before_it_is_decrypted() {
    let mut writer = WriteCap::from_seed(&[6; 32]);
    let reader = writer.read_cap();
    let plaintext = padded(b"committed");
    let good = writer.seal(&[3; 32], &plaintext).unwrap();
    let tag: [u8; 32] = good.record[32..64].try_into().unwrap();
    assert_eq!(writer.seal_with_tag(&[3; 32], &tag, &plaintext).unwrap().record, good.record, "the tag every writer puts");
    assert!(reader.open(&good.record).is_ok() && reader.signed(&good.record));

    // Every bit of the tag counts.
    for bit in 0..256 {
        let mut other = tag;
        other[bit / 8] ^= 1 << (bit % 8);
        let sealed = writer.seal_with_tag(&[3; 32], &other, &plaintext).unwrap();
        assert_eq!(sealed.id, good.id);
        assert!(reader.signed(&sealed.record), "bit {bit}: its writer signed it");
        assert_eq!(reader.open(&sealed.record).err(), Some(BoxError), "bit {bit}");
        // Nothing else differs from the good one but the tag and the signature over it.
        assert_eq!((&sealed.record[..32], &sealed.record[128..]), (&good.record[..32], &good.record[128..]));
    }
    // The tag of another position of the channel, of the same position of another period, of another channel.
    let mut ahead = WriteCap::from_seed(&[6; 32]);
    ahead.advance();
    let elsewhere = [ahead, WriteCap::from_seed(&[6; 32]).for_period(1), WriteCap::from_seed(&[7; 32])];
    for other in &elsewhere {
        let foreign: [u8; 32] = other.seal(&[3; 32], &plaintext).unwrap().record[32..64].try_into().unwrap();
        assert_ne!(foreign, tag);
        let sealed = writer.seal_with_tag(&[3; 32], &foreign, &plaintext).unwrap();
        assert!(reader.signed(&sealed.record) && reader.open(&sealed.record).is_err());
    }
    // Changed on the way instead: not what the writer signed either.
    let mut changed = good.record.clone();
    changed[40] ^= 0x80;
    assert!(!reader.signed(&changed) && reader.open(&changed).is_err());
    assert!(!reader.signed(&good.record[1..]) && !reader.signed(&[]));
    // The position moves and the old box is not this one's any more.
    writer.advance();
    assert!(!writer.read_cap().signed(&good.record));
}

/// A writer can make a signature an ordinary verifier takes (the server's OpenSSL among them) and a strict one does not:
/// its nonce point the identity. The box does not open, and it still is what its writer signed: whoever reads the
/// channel goes past it instead of asking for it until it expires.
#[test]
fn a_box_signed_with_a_low_order_nonce_point_is_its_writers_and_does_not_open() {
    let writer = WriteCap::from_seed(&[9; 32]);
    let reader = writer.read_cap();
    let mut record = writer.seal(&[3; 32], &padded(b"crafted")).unwrap().record;
    let at = reader.position();
    let message = [RECORD_DOMAIN, &at.id, &record[..SIGNATURE_START], &record[NONCE_START..]].concat();
    let mut identity = [0u8; 32];
    identity[0] = 1;
    let hash = Sha512::new().chain_update(identity).chain_update(at.id).chain_update(&message).finalize();
    let root = Scalar::from_canonical_bytes(*writer.secret).unwrap();
    let s = Scalar::from_bytes_mod_order_wide(&hash.into()) * at.blind * root;
    record[SIGNATURE_START..SIGNATURE_START + 32].copy_from_slice(&identity);
    record[SIGNATURE_START + 32..NONCE_START].copy_from_slice(s.as_bytes());

    assert_eq!(reader.open(&record).err(), Some(BoxError));
    assert!(reader.signed(&record));
    // Changed on the way, it is nobody's.
    record[NONCE_START] ^= 1;
    assert!(!reader.signed(&record));
}

/// The tag is a commitment to the key because both come from the same state: two capabilities that differ in
/// anything (root, state, position) give different tags, keys and ids, and a record of one never opens with another.
#[test]
fn the_collect_tag_and_the_key_come_from_the_same_state() {
    let caps: Vec<WriteCap> = (0..5u8)
        .flat_map(|i| {
            let base = WriteCap::from_seed(&[i; 32]);
            let mut moved = WriteCap::from_seed(&[i; 32]);
            moved.advance();
            [base.for_period(u32::from(i)), moved, base]
        })
        .collect();
    let plaintext = padded(b"same content");
    let sealed: Vec<SealedBox> = caps.iter().map(|cap| cap.seal(&[0; 32], &plaintext).unwrap()).collect();
    let tags: HashSet<&[u8]> = sealed.iter().map(|sealed| &sealed.record[32..64]).collect();
    let ciphertexts: HashSet<&[u8]> = sealed.iter().map(|sealed| &sealed.record[140..172]).collect();
    assert_eq!((tags.len(), ciphertexts.len()), (caps.len(), caps.len()));
    for (i, cap) in caps.iter().enumerate() {
        for (j, sealed) in sealed.iter().enumerate() {
            assert_eq!(cap.read_cap().open(&sealed.record).is_ok(), i == j, "{i} {j}");
        }
    }
}

/// Channels made under the labels used before are not these: nothing of a `v1` channel is found, read or written.
#[test]
fn the_derivation_labels_are_the_second_ones() {
    use hkdf::Hkdf;
    let seed = [0x42u8; 32];
    let cap = WriteCap::from_seed(&seed);
    let bytes = cap.read_cap().to_bytes();
    let (root, state) = bytes.split_at(32);
    let derived = |domain: &[u8], label: &[u8]| {
        let mut out = [0u8; 32];
        Hkdf::<Sha256>::new(None, state).expand(&[domain, label, root].concat(), &mut out).unwrap();
        out
    };
    assert_eq!(cap.read_cap().collect_secret(), derived(b"nightmail/box/v2/", b"collect"));
    assert_ne!(cap.read_cap().collect_secret(), derived(b"nightmail/box/v1/", b"collect"));
    let mut next = WriteCap::from_seed(&seed);
    next.advance();
    assert_eq!(next.read_cap().to_bytes()[32..], derived(b"nightmail/box/v2/", b"next"));
}

/// The stamp key's word for a box: an ordinary Ed25519 signature by the Edwards form (sign bit 0) of the stamp's
/// X25519 key, for that box and no other, whichever sign the secret's own point has.
#[test]
fn a_stamp_key_signs_for_one_box_and_anyone_can_check_it_from_the_x25519_key() {
    use curve25519_dalek::montgomery::MontgomeryPoint;
    let id = WriteCap::from_seed(&[7; 32]).box_id();
    let other = WriteCap::from_seed(&[8; 32]).box_id();
    let mut signs_seen = std::collections::HashSet::new();
    for tag in 0..16u8 {
        let secret = [tag.wrapping_mul(37).wrapping_add(1); 32];
        let (bind, signature) = stamp_for(&secret, &id);
        // The key the stamp was proved for: the one an envelope sealed with this secret carries.
        assert_eq!(bind, x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(secret)).to_bytes());
        let own_sign = EdwardsPoint::mul_base(&Scalar::from_bytes_mod_order(clamp_integer(secret))).compress().to_bytes()[31] >> 7;
        signs_seen.insert(own_sign);
        let key = MontgomeryPoint(bind).to_edwards(0).unwrap().compress().to_bytes();
        let key = VerifyingKey::from_bytes(&key).unwrap();
        let signed = |id: &[u8; 32], signature: &[u8; 64]| {
            let message = [&b"nightmail/box-stamp/v1"[..], id].concat();
            key.verify_strict(&message, &Signature::from_bytes(signature)).is_ok()
        };
        assert!(signed(&id, &signature));
        assert!(!signed(&other, &signature), "good for one box only");
        assert_eq!(stamp_for(&secret, &id).1, signature, "deterministic");
        let (_, elsewhere) = stamp_for(&[0xee; 32], &id);
        assert!(!signed(&id, &elsewhere), "not by another key");
    }
    assert_eq!(signs_seen.len(), 2, "both signs of the secret's point were tried");
}

#[test]
fn a_channel_handed_over_writes_what_its_maker_reads_period_by_period() {
    let maker = WriteCap::from_seed(&[4; 32]);
    let writer = WriteCap::from_offer(maker.offer().as_ref()).unwrap();
    assert_eq!(writer.to_bytes()[..], maker.to_bytes()[..]);
    let plaintext = vec![7u8; BOX_PLAINTEXT];
    let sealed = writer.for_period(9).seal(&[1; 32], &plaintext).unwrap();
    let reader = maker.for_period(9).read_cap();
    assert_eq!(reader.box_id(), sealed.id);
    assert_eq!(reader.open(&sealed.record).unwrap().plaintext[..], plaintext[..]);
    // Each period has boxes of its own, none of them the bare channel's.
    let ids = [maker.box_id(), maker.for_period(8).box_id(), maker.for_period(9).box_id(), maker.for_period(10).box_id()];
    assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 4);
    assert!(maker.for_period(8).read_cap().open(&sealed.record).is_err());
    // Not an offer: another length, a secret that is no scalar, the zero one.
    assert!(WriteCap::from_offer(&[1; 63]).is_err());
    assert!(WriteCap::from_offer(&[0xff; 64]).is_err());
    assert!(WriteCap::from_offer(&[0; 64]).is_err());
}

/// A "gone" is believed only with what deleted the box.
#[test]
fn a_box_is_gone_only_with_its_writers_tombstone_or_its_own_collect_secret() {
    let mut writer = WriteCap::from_seed(&[6; 32]);
    let first = writer.seal(&[9; 32], &padded(b"one")).unwrap();
    let reader = writer.read_cap();
    assert!(reader.gone(&first.tombstone), "taken back by its writer");
    assert!(reader.gone(&reader.collect_secret()), "collected by a reader");
    writer.advance();
    let second = writer.seal(&[9; 32], &padded(b"two")).unwrap();
    let mut next = reader.clone();
    next.advance();
    assert!(!reader.gone(&second.tombstone), "another box's tombstone");
    assert!(!reader.gone(&next.collect_secret()), "another box's secret");
    assert!(!reader.gone(&first.record[64..128]), "the record's signature is no tombstone");
    for nothing in [&[][..], &[0; 32], &[0; 64], br#"{"error":"gone"}"#, &first.tombstone[..63]] {
        assert!(!reader.gone(nothing));
    }
}

/// A group of boxes as the server answers it: each box only to whoever holds its id, with what its own
/// path would give, and nothing to anybody else.
#[test]
fn a_group_gives_each_reader_its_own_box_and_nothing_of_the_others() {
    let mut writer = WriteCap::from_seed(&[7; 32]);
    let other = WriteCap::from_seed(&[8; 32]);
    let first = writer.read_cap();
    let sealed = writer.seal(&[0; 32], &padded(b"one")).unwrap();
    writer.advance();
    let second = writer.read_cap();
    let collected = second.collect_secret();
    writer.advance();
    let third = writer.read_cap();
    let deleted = writer.seal(&[0; 32], &padded(b"three")).unwrap();
    writer.advance();
    let foreign = other.seal(&[0; 32], &padded(b"theirs")).unwrap();
    let body = Group::answer(&[
        (foreign.id, Found::Record(foreign.record.clone())),
        (sealed.id, Found::Record(sealed.record.clone())),
        (second.box_id(), Found::Gone(collected.to_vec())),
        (deleted.id, Found::Gone(deleted.tombstone.to_vec())),
    ]);
    assert_eq!(body.len(), GROUP_LENGTH);
    let group = Group::parse(&body).unwrap();
    // Its own record, which opens as ever; the others' slots do not open under its id.
    let Found::Record(record) = first.find_in(&group) else { panic!("its record") };
    assert_eq!(record, sealed.record);
    assert!(first.open(&record).unwrap().plaintext.starts_with(b"one"));
    // Gone, with what deleted it: checked like the answer of the box's own path.
    let Found::Gone(proof) = second.find_in(&group) else { panic!("collected") };
    assert!(second.gone(&proof) && !first.gone(&proof));
    let Found::Gone(proof) = third.find_in(&group) else { panic!("deleted by its writer") };
    assert!(third.gone(&proof) && proof == deleted.tombstone);
    // A box that is not in it, and a reader of another channel.
    assert_eq!(writer.read_cap().find_in(&group), Found::Absent);
    assert_eq!(WriteCap::from_seed(&[9; 32]).read_cap().find_in(&group), Found::Absent);
    // Nothing of a record, an id or a secret is in the answer as it is.
    let within = |needle: &[u8]| body.windows(needle.len()).any(|window| window == needle);
    assert!(!within(&sealed.record[..64]) && !within(&sealed.id) && !within(&collected) && !within(&foreign.record[64..128]));
    // A server that says "gone" with nothing, or with another box's secret, proves nothing.
    let lying = Group::parse(&Group::answer(&[(sealed.id, Found::Gone(Vec::new())), (third.box_id(), Found::Gone(collected.to_vec()))]));
    let lying = lying.unwrap();
    let Found::Gone(nothing) = first.find_in(&lying) else { panic!("said to be gone") };
    assert!(nothing.is_empty() && !first.gone(&nothing));
    let Found::Gone(wrong) = third.find_in(&lying) else { panic!("said to be gone") };
    assert!(!third.gone(&wrong));
    // A slot changed on the way opens for nobody; an answer cut short, or with another header, is none.
    let mut touched = body.clone();
    for slot in 0..GROUP_SLOTS {
        touched[20 + slot * (GROUP_LENGTH - 20) / GROUP_SLOTS + 100] ^= 1;
    }
    assert_eq!(first.find_in(&Group::parse(&touched).unwrap()), Found::Absent);
    assert!(Group::parse(&body[..GROUP_LENGTH - 1]).is_none() && Group::parse(&[&body[..], &[0]].concat()).is_none());
    let mut renamed = body.clone();
    renamed[3] = b'2';
    assert!(Group::parse(&renamed).is_none());
    // Two answers for the same group have nothing in common to compare.
    let again = Group::answer(&[(sealed.id, Found::Record(sealed.record.clone()))]);
    assert!(!again.chunks(64).skip(1).any(within));
}

/// The slots of a round's file: each opens under its own box's id alone, and in no group's answer.
#[test]
fn a_slot_of_a_round_opens_for_its_box_alone_and_not_as_a_groups() {
    let mut writer = WriteCap::from_seed(&[7; 32]);
    let first = writer.read_cap();
    let sealed = writer.seal(&[0; 32], &padded(b"one")).unwrap();
    writer.advance();
    let second = writer.read_cap();
    let nonce = [3u8; GROUP_NONCE_LENGTH];
    let record = Found::Record(sealed.record.clone());
    let slot = round_slot(&sealed.id, &nonce, &record);
    assert_eq!(slot.len(), GROUP_SLOT_LENGTH);
    assert_eq!(first.find_in_round(&nonce, &slot), Some(record.clone()));
    assert_eq!(second.find_in_round(&nonce, &slot), None);
    assert_eq!(first.find_in_round(&[4; GROUP_NONCE_LENGTH], &slot), None);
    assert_eq!(first.find_in_round(&nonce, &Group::slot(&sealed.id, &nonce, &record)), None);
    assert_eq!(first.find_in_round(&nonce, &slot[1..]), None);
    let gone = Found::Gone(second.collect_secret().to_vec());
    assert_eq!(second.find_in_round(&nonce, &round_slot(&second.box_id(), &nonce, &gone)), Some(gone));
}
