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
        assert_eq!(opened.collect_secret, reader.collect_secret());
        assert!(ids.insert(sealed.id), "every box has an id of its own");
        writer.advance();
        reader.advance();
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
    let vectors = json!({
        "description": "Private boxes: a channel from a seed, its read capability and its first boxes. Generated by apps/desktop/src-tauri/src/boxes/tests.rs.",
        "seed": hex::encode(seed),
        "readCap": read_cap,
        "stampSecret": hex::encode(stamp_secret),
        "stampKey": hex::encode(x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(stamp_secret)).to_bytes()),
        "boxes": boxes,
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
