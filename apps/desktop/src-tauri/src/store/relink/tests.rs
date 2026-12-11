//! The one-time relink's store side.

use tempfile::TempDir;
use zeroize::Zeroizing;

use super::*;
use crate::mail::e2e::SenderProblem;
use crate::store::{
    Address, CopyEntry, E2eInsert, E2eMeta, EnvelopeFate, EnvelopeInsert, MessageFlags, NewMessage, NewSentMessage,
    ParsedFields, SeenEnvelope, SkipReason, SlotKind, StoreScope,
};

/// A store with our addresses 1 and 2.
fn fresh() -> (TempDir, LocalStore) {
    let dir = TempDir::new().unwrap();
    let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
    let store = LocalStore::open(&dir.path().join("db"), &[7; 32], &scope).unwrap();
    for b in [1u8, 2] {
        let display = format!("a{b}@nightmail.local");
        let kind = SlotKind::Alias;
        let address = Address { addr_key: [b; 32], kind, n: 0, j: u32::from(b), display, name: None, created_at: 1 };
        store.insert_address(&address).unwrap();
    }
    (dir, store)
}

/// Stores, at our address `addr`, envelope `server_id`: e2e mail `id` from sender 9, verified or not.
fn receive(s: &LocalStore, addr: u8, server_id: &str, id: u8, verified: bool) -> E2eInsert {
    let message = NewMessage {
        addr_key: [addr; 32],
        server_id: server_id.into(),
        received_at: 7200,
        size_bucket: 4096,
        raw: b"Subject: hola\r\n\r\ncuerpo".to_vec(),
        parsed: ParsedFields { subject: Some("hola".into()), ..ParsedFields::default() },
    };
    let sender_problem = (!verified).then_some(SenderProblem::SenderNotFound);
    let meta = E2eMeta {
        sender_addr_key: [9; 32],
        sender_message_id: [id; 16],
        sender_date: 99,
        sender_problem,
        in_reply_to: None,
    };
    s.insert_e2e_message(&message, &meta).unwrap()
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| id.to_string()).collect()
}

fn todo(s: &LocalStore, addr: u8) -> Vec<String> {
    let listed = ids(&["a", "b", "c", "d", "e"]);
    let mut left: Vec<String> = s.relink_ids(&[addr; 32], &listed).unwrap().into_iter().collect();
    left.sort();
    left
}

fn marks(s: &LocalStore, addr: u8) -> Vec<String> {
    s.pending_delete_marks(&[addr; 32], i64::MAX, 100).unwrap()
}

#[test]
fn the_ids_to_relink_are_the_listed_ones_of_that_mailbox_and_each_goes_when_done() {
    let (_d, s) = fresh();
    for id in ["a", "b", "c"] {
        s.set_aside_before_v12(&[1; 32], id).unwrap();
    }
    s.set_aside_before_v12(&[2; 32], "d").unwrap();
    let mut listed: Vec<String> = s.relink_ids(&[1; 32], &ids(&["b", "c", "d", "z"])).unwrap().into_iter().collect();
    listed.sort();
    assert_eq!(listed, ["b", "c"], "only listed ones of this mailbox");
    assert!(s.known_server_ids(&[1; 32], &ids(&["a"])).unwrap().contains("a"), "still set aside: never synced as new");

    // Done: its row goes, and the attempts counted on it while it was downloaded again; a skip with a reason stays.
    s.bump_message_attempt(&[1; 32], "a", 10).unwrap();
    s.mark_skipped(&[1; 32], "b", SkipReason::Undecryptable, 10).unwrap();
    s.forget_relink(&[1; 32], "a").unwrap();
    s.forget_relink(&[1; 32], "b").unwrap();
    assert_eq!(todo(&s, 1), ["c"]);
    let attempts = "SELECT count(*) FROM skipped_messages WHERE server_id = 'a'";
    assert_eq!(s.conn().query_row(attempts, [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert_eq!(s.skip_reason(&[1; 32], "b").unwrap(), Some(SkipReason::Undecryptable));

    // A relist that ends clean takes what is left of its own mailbox only.
    assert_eq!(s.end_relink(&[1; 32]).unwrap(), 1);
    assert!(todo(&s, 1).is_empty());
    assert_eq!(todo(&s, 2), ["d"]);
    assert_eq!(s.end_relink(&[1; 32]).unwrap(), 0);
}

#[test]
fn a_set_aside_duplicate_of_a_verified_mail_is_delete_marked_once() {
    let (_d, s) = fresh();
    assert!(matches!(receive(&s, 1, "real", 1, true), E2eInsert::Stored { .. }));
    for id in ["a", "b", "c", "d", "e"] {
        s.set_aside_before_v12(&[1; 32], id).unwrap();
    }
    assert!(marks(&s, 1).is_empty(), "nothing was marked before v12");
    // The same sender and id as the verified mail: a duplicate.
    assert!(s.relink_duplicate(&[1; 32], "a", &[9; 32], &[1; 16]).unwrap());
    // Another id, another sender: not ours to delete.
    assert!(!s.relink_duplicate(&[1; 32], "b", &[9; 32], &[2; 16]).unwrap());
    assert!(!s.relink_duplicate(&[1; 32], "c", &[8; 32], &[1; 16]).unwrap());
    // Only an unverified mail with that id: it stops nothing, so it says nothing about a duplicate.
    assert!(matches!(receive(&s, 1, "forged", 3, false), E2eInsert::Stored { .. }));
    assert!(!s.relink_duplicate(&[1; 32], "d", &[9; 32], &[3; 16]).unwrap());
    // The verified mail is at our other address: not a duplicate here.
    assert!(matches!(receive(&s, 2, "elsewhere", 4, true), E2eInsert::Stored { .. }));
    assert!(!s.relink_duplicate(&[1; 32], "e", &[9; 32], &[4; 16]).unwrap());
    assert_eq!(marks(&s, 1), ["a"]);
    assert!(todo(&s, 1).is_empty(), "every row goes, marked or not");
}

/// Test 23 (F4): a copy that 0.3.x could not have put in «Sent» (over the limits, or at an address given up) was never
/// there, so its mail missing now says nothing: the relink leaves it unknown, with no tombstone and no delete mark.
#[test]
fn the_relink_leaves_alone_a_copy_that_could_never_have_been_stored() {
    let (_d, s) = fresh();
    let entry = |addr: u8, id: u8, sent_at: i64| CopyEntry {
        mail: NewSentMessage {
            message_id: [id; 16],
            addr_key: [addr; 32],
            from_addr: format!("a{addr}@nightmail.local"),
            to_addr: "destino@nightmail.local".into(),
            subject: "asunto".into(),
            body: Zeroizing::new("cuerpo".into()),
            sent_at,
            in_reply_to: None,
        },
        to_addr_key: [0xb0; 32],
        others: vec![],
    };
    assert!(s.abandon_address(&[2; 32], 50).unwrap());
    let over = [entry(1, 1, -1)];
    let given_up = [entry(2, 2, 10)];
    for (addr, server_id, entries) in [(1u8, "over", &over), (2, "given-up", &given_up)] {
        let envelope = SeenEnvelope { addr_key: [addr; 32], server_id, entries, opaque: false, relink: true };
        let recorded = s.record_copy_envelope(&envelope, None, 700, 900).unwrap();
        assert_eq!(recorded, EnvelopeInsert::Recorded { restored: vec![], fate: EnvelopeFate::Untouched });
    }
    assert!(!s.is_deleted_sent(&[1; 16]).unwrap() && !s.is_deleted_sent(&[2; 16]).unwrap());
    let tombstones = "SELECT count(*) FROM deleted_sent";
    assert_eq!(s.conn().query_row(tombstones, [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert!(marks(&s, 1).is_empty() && marks(&s, 2).is_empty());
}

#[test]
fn a_duplicate_of_a_deleted_mail_is_marked_but_never_the_stored_envelope_itself() {
    let (_d, s) = fresh();
    let E2eInsert::Stored { id, .. } = receive(&s, 1, "real", 1, true) else { panic!("not stored") };
    s.set_flags(id, &MessageFlags { deleted: Some(true), ..MessageFlags::default() }).unwrap();
    s.deleted_on_server(&[1; 32], &ids(&["real"])).unwrap();
    s.set_aside_before_v12(&[1; 32], "dup").unwrap();
    assert!(s.relink_duplicate(&[1; 32], "dup", &[9; 32], &[1; 16]).unwrap(), "the tombstone still counts");
    // An id that is a stored message is never marked by the relink (a row that should not be there).
    s.set_aside_before_v12(&[1; 32], "real").unwrap();
    assert!(!s.relink_duplicate(&[1; 32], "real", &[9; 32], &[1; 16]).unwrap());
    assert_eq!(marks(&s, 1), ["dup"]);
}
