//! Batched copies and deletions in the store (migration v12): the migration from a v11 store, delete marks, tombstones, repacks, batches per
//! mailbox and the «Copia completa» counts.

use std::path::PathBuf;

use rusqlite::params;
use tempfile::TempDir;
use zeroize::Zeroizing;

use super::*;
use crate::mail::e2e::SenderProblem;
use crate::store::{
    Address, BackupCounts, CopyEntry, E2eInsert, E2eMeta, EnvelopeInsert, MessageFlags, NewMessage, NewSentMessage,
    ParsedFields, ReadMark, SeenEnvelope, SentState, SlotKind, StoreError, StoreScope, schema,
};

const KEY: [u8; 32] = [7; 32];
const RECIPIENT: [u8; 32] = [0xb0; 32];

fn scope() -> StoreScope {
    StoreScope { network: "devnet".into(), contract: "c1".into() }
}

fn db_path(dir: &TempDir) -> PathBuf {
    dir.path().join("sub").join("nightmail.db")
}

fn address(b: u8) -> Address {
    Address {
        addr_key: [b; 32],
        kind: SlotKind::Alias,
        n: 0,
        j: u32::from(b),
        display: format!("a{b}@nightmail.local"),
        name: None,
        created_at: 100 + i64::from(b),
    }
}

/// A store with our addresses 1 and 2, its read marks going to the server (the app keeps them between its devices).
fn fresh() -> (TempDir, LocalStore) {
    let dir = TempDir::new().unwrap();
    let store = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    store.set_marks_local(false).unwrap();
    store.insert_address(&address(1)).unwrap();
    store.insert_address(&address(2)).unwrap();
    (dir, store)
}

fn message(addr: u8, server_id: &str) -> NewMessage {
    NewMessage {
        addr_key: [addr; 32],
        server_id: server_id.into(),
        received_at: 7200,
        size_bucket: 4096,
        raw: b"Subject: hola\r\n\r\ncuerpo".to_vec(),
        parsed: ParsedFields { subject: Some("hola".into()), ..ParsedFields::default() },
    }
}

fn meta(sender: u8, id: u8, verified: bool) -> E2eMeta {
    let sender_problem = (!verified).then_some(SenderProblem::SenderNotFound);
    E2eMeta {
        sender_addr_key: [sender; 32],
        sender_message_id: [id; 16],
        sender_date: 99,
        sender_problem,
        in_reply_to: None,
    }
}

fn sent(addr: u8, id: u8) -> NewSentMessage {
    NewSentMessage {
        message_id: [id; 16],
        addr_key: [addr; 32],
        from_addr: format!("a{addr}@nightmail.local"),
        to_addr: "destino@nightmail.local".into(),
        subject: format!("asunto {id}"),
        body: Zeroizing::new(format!("cuerpo {id}")),
        sent_at: 10,
        in_reply_to: None,
    }
}

fn entry(addr: u8, id: u8) -> CopyEntry {
    CopyEntry { mail: sent(addr, id), to_addr_key: RECIPIENT, others: vec![] }
}

/// Sends mail `id` from address `addr`: stored, `sent`, its copy queued (and delivered, with `delivered`).
fn send(s: &LocalStore, addr: u8, id: u8, delivered: bool) -> i64 {
    let sent_id = s.insert_sent(&sent(addr, id)).unwrap().id();
    s.mark_sent_with_batch_copy(sent_id, &RECIPIENT, 100, 500).unwrap();
    if delivered {
        s.copies_delivered(&[sent_id], 600).unwrap();
    }
    sent_id
}

/// Records copy envelope `server_id` of address 1 holding mails `ids`.
fn record(s: &LocalStore, server_id: &str, ids: &[u8], opaque: bool) -> EnvelopeInsert {
    let entries: Vec<CopyEntry> = ids.iter().map(|&id| entry(1, id)).collect();
    let envelope = SeenEnvelope { addr_key: [1; 32], server_id, entries: &entries, opaque, relink: false };
    s.record_copy_envelope(&envelope, None, 700, 900).unwrap()
}

fn marks(s: &LocalStore, addr: u8) -> Vec<String> {
    s.pending_delete_marks(&[addr; 32], i64::MAX, 100).unwrap()
}

fn count(s: &LocalStore, sql: &str) -> i64 {
    s.conn().query_row(sql, [], |r| r.get(0)).unwrap()
}

fn waits(s: &LocalStore) -> Vec<(String, i64)> {
    let sql = "SELECT server_id, sent_id FROM repack_waits ORDER BY server_id, sent_id";
    crate::store::all(&s.conn(), sql, [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
}

fn copied_at(s: &LocalStore, id: i64) -> Option<i64> {
    s.conn().query_row("SELECT copied_at FROM sent_messages WHERE id = ?1", [id], |r| r.get(0)).unwrap()
}

// ---------- 14: migration v12 on a v11 store with data ----------

#[test]
fn migration_v12_backfills_from_a_v11_store_and_loses_nothing() {
    let dir = TempDir::new().unwrap();
    {
        let s = LocalStore::open_with_migrations(&db_path(&dir), &KEY, &scope(), &schema::MIGRATIONS[..11]).unwrap();
        assert_eq!(s.schema_version().unwrap(), 11);
        s.insert_address(&address(1)).unwrap();
        s.insert_address(&address(2)).unwrap();
        let c = s.conn();
        // As a 0.3.x / v11 app wrote them.
        let insert_message = |addr: u8, server_id: &str, deleted: bool| {
            c.execute(
                "INSERT INTO messages (addr_key, server_id, received_at, size_bucket, raw, deleted)
                 VALUES (?1, ?2, 1, 4096, x'6869', ?3)",
                params![[addr; 32], server_id, deleted],
            )
            .unwrap();
            c.last_insert_rowid()
        };
        let gone = insert_message(1, "gone", true);
        let kept = insert_message(1, "kept", false);
        insert_message(2, "gone-abandoned", true);
        for id in [gone, kept] {
            c.execute("INSERT INTO read_marks (message_id, is_read, queued_at) VALUES (?1, 1, 5)", [id]).unwrap();
        }
        let insert_sent = |id: u8| {
            c.execute(
                "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status)
                 VALUES (?1, ?2, 'a1@x', 'b@x', 's', 'cuerpo', 10, 'sent')",
                params![[id; 16], [1u8; 32]],
            )
            .unwrap();
            c.last_insert_rowid()
        };
        let waiting = insert_sent(1);
        insert_sent(2);
        c.execute(
            "INSERT INTO sent_copies (sent_id, to_addr_key, queued_at, due_at) VALUES (?1, ?2, 100, 500)",
            params![waiting, RECIPIENT],
        )
        .unwrap();
        c.execute("INSERT INTO e2e_dropped (addr_key, server_id) VALUES (?1, 'copy-1')", [[1u8; 32]]).unwrap();
        c.execute("INSERT INTO e2e_dropped (addr_key, server_id) VALUES (?1, 'dup-2')", [[2u8; 32]]).unwrap();
        c.execute("UPDATE addresses SET abandoned_at = 50 WHERE addr_key = ?1", [[2u8; 32]]).unwrap();
    }
    let before = crate::mail::client::local_now();
    let s = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    let after = crate::mail::client::local_now();
    assert_eq!(s.schema_version().unwrap(), schema::MIGRATIONS.len() as u32);
    // Nothing lost.
    assert_eq!(count(&s, "SELECT count(*) FROM messages"), 3);
    assert_eq!(count(&s, "SELECT count(*) FROM sent_messages"), 2);
    assert_eq!(count(&s, "SELECT count(*) FROM sent_copies"), 1);
    assert_eq!(count(&s, "SELECT count(*) FROM e2e_dropped"), 2);
    // `to_addr_key` from the copy still waiting; none for the other; no `copied_at` inferred.
    let to = |id: u8| -> Option<Vec<u8>> {
        s.conn().query_row("SELECT to_addr_key FROM sent_messages WHERE message_id = ?1", [[id; 16]], |r| r.get(0)).unwrap()
    };
    assert_eq!(to(1), Some(RECIPIENT.to_vec()));
    assert_eq!(to(2), None);
    assert_eq!(count(&s, "SELECT count(*) FROM sent_messages WHERE copied_at IS NOT NULL"), 0);
    // Every set-aside envelope is to be looked at once more.
    assert_eq!(count(&s, "SELECT count(*) FROM relink_todo"), 2);
    // Delete marks only for the deleted mail of mailboxes not abandoned, set ahead within the hour.
    let rows = crate::store::all(&s.conn(), "SELECT addr_key, server_id, queued_at FROM delete_marks", [], |r| {
        Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
    })
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_slice(), rows[0].1.as_str()), (&[1u8; 32][..], "gone"));
    assert!((before..=after + 3600).contains(&rows[0].2), "set ahead 0-60 min: {}", rows[0].2);
    assert!(!s.has_delete_marks(&[1; 32], before - 1).unwrap(), "none goes before its moment");
    // The deleted mail's read mark goes; the other stays (seen with the marks going to the server).
    s.set_marks_local(false).unwrap();
    assert_eq!(s.pending_read_marks(&[1; 32], i64::MAX, 10).unwrap(), [ReadMark { server_id: "kept".into(), is_read: true }]);
    drop(s);
    // Opening again changes nothing (the migration runs once).
    let s = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    assert_eq!(s.schema_version().unwrap(), schema::MIGRATIONS.len() as u32);
    assert_eq!(count(&s, "SELECT queued_at FROM delete_marks"), rows[0].2);
    assert_eq!(count(&s, "SELECT count(*) FROM delete_marks"), 1);
    assert_eq!(count(&s, "SELECT count(*) FROM relink_todo"), 2);
}

#[test]
fn migration_v12_on_an_empty_v11_store() {
    let dir = TempDir::new().unwrap();
    drop(LocalStore::open_with_migrations(&db_path(&dir), &KEY, &scope(), &schema::MIGRATIONS[..11]).unwrap());
    let s = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    assert_eq!(s.schema_version().unwrap(), schema::MIGRATIONS.len() as u32);
    assert_eq!(s.backup_counts().unwrap(), BackupCounts::default());
}

// ---------- 15: deleting received mail ----------

#[test]
fn deleting_a_received_mail_queues_its_delete_mark_and_drops_its_read_mark() {
    let (_d, s) = fresh();
    let a = s.insert_message(&message(1, "a")).unwrap().unwrap();
    let b = s.insert_message(&message(1, "b")).unwrap().unwrap();
    let deleted = |value| MessageFlags { deleted: Some(value), ..Default::default() };
    s.set_flags(a, &MessageFlags { is_read: Some(true), ..Default::default() }).unwrap();
    s.set_flags(b, &MessageFlags { is_read: Some(true), ..Default::default() }).unwrap();
    s.set_flags(a, &deleted(true)).unwrap();
    assert_eq!(marks(&s, 1), ["a"]);
    let read = s.pending_read_marks(&[1; 32], i64::MAX, 10).unwrap();
    assert_eq!(read, [ReadMark { server_id: "b".into(), is_read: true }], "not marked read just before it goes");
    // Young: it waits like a read mark.
    assert!(!s.has_delete_marks(&[1; 32], crate::mail::client::local_now() - 60).unwrap());
    s.age_delete_marks(600).unwrap();
    assert!(s.has_delete_marks(&[1; 32], crate::mail::client::local_now() - 300).unwrap());
    // Deleting again keeps the first moment; undeleting before the server was told forgets it.
    s.set_flags(a, &deleted(true)).unwrap();
    assert!(s.has_delete_marks(&[1; 32], crate::mail::client::local_now() - 300).unwrap());
    s.set_flags(a, &deleted(false)).unwrap();
    assert!(marks(&s, 1).is_empty());
    s.set_flags_many(&[a, b], &deleted(true)).unwrap();
    assert_eq!(marks(&s, 1), ["a", "b"]);
    assert!(marks(&s, 2).is_empty(), "each address its own");
    // Confirmed: the mark goes, the row stays as this device's tombstone.
    s.deleted_on_server(&[1; 32], &["a".into()]).unwrap();
    assert_eq!(marks(&s, 1), ["b"]);
    assert!(s.get_message(a).unwrap().unwrap().summary.deleted);
}

#[test]
fn a_deleted_mail_delivered_again_is_dropped_and_delete_marked() {
    let (_d, s) = fresh();
    let E2eInsert::Stored { id, .. } = s.insert_e2e_message(&message(1, "m1"), &meta(5, 1, true)).unwrap() else {
        panic!("not stored")
    };
    s.set_flags(id, &MessageFlags { deleted: Some(true), ..Default::default() }).unwrap();
    s.deleted_on_server(&[1; 32], &["m1".into()]).unwrap();
    let again = s.insert_e2e_message(&message(1, "m2"), &meta(5, 1, true)).unwrap();
    assert_eq!(again, E2eInsert::Duplicate);
    assert_eq!(marks(&s, 1), ["m2"], "the second envelope goes from the server too");
}

/// Once the server confirms the delete, the mail's content goes; the row keeps what deduplication needs.
#[test]
fn a_delete_the_server_confirms_wipes_the_mail_and_keeps_its_tombstone() {
    let (_d, s) = fresh();
    let full = |server_id: &str| NewMessage {
        parsed: ParsedFields {
            from_addr: Some("ana@nightmail.local".into()),
            subject: Some("hola".into()),
            sent_at: Some(5),
            preview: Some("cuerpo".into()),
        },
        ..message(1, server_id)
    };
    let E2eInsert::Stored { id, .. } = s.insert_e2e_message(&full("m1"), &meta(5, 1, true)).unwrap() else {
        panic!("not stored")
    };
    let check = crate::store::NewSenderCheck { plaintext: b"firmado", next_at: 0 };
    let E2eInsert::Stored { id: checking, .. } = s.insert_e2e_checking(&full("c1"), &meta(6, 1, false), check).unwrap()
    else {
        panic!("not stored")
    };
    let kept = s.insert_message(&full("k1")).unwrap().unwrap();
    let undeleted = s.insert_message(&full("u1")).unwrap().unwrap();
    let deleted = |value| MessageFlags { deleted: Some(value), ..Default::default() };
    s.set_flags_many(&[id, checking, undeleted], &deleted(true)).unwrap();
    // Undeleted while its delete was on the way: the server deleted it, but here it stays as it is.
    s.set_flags(undeleted, &deleted(false)).unwrap();
    let ids = ["c1", "m1", "u1"].map(String::from);
    s.deleted_on_server(&[1; 32], &ids).unwrap();
    assert!(marks(&s, 1).is_empty());
    for wiped in [id, checking] {
        let mail = s.get_message(wiped).unwrap().unwrap();
        assert!(mail.raw.is_empty(), "the MIME goes");
        let p = &mail.summary.parsed;
        assert_eq!((&p.from_addr, &p.subject, &p.preview), (&None, &None, &None), "sender, subject and preview go");
        assert_eq!(p.sent_at, None, "its date too");
        assert!(mail.summary.deleted, "still the tombstone");
    }
    assert_eq!(count(&s, "SELECT count(*) FROM sender_checks"), 0, "the check's signed plaintext goes too");
    for untouched in [kept, undeleted] {
        let mail = s.get_message(untouched).unwrap().unwrap();
        assert_eq!(mail.raw, message(1, "x").raw);
        assert_eq!(mail.summary.parsed.subject.as_deref(), Some("hola"));
    }
    // What deduplication goes by is still there: the same mail delivered again is dropped and delete-marked.
    assert_eq!(s.insert_e2e_message(&full("m2"), &meta(5, 1, true)).unwrap(), E2eInsert::Duplicate);
    assert_eq!(marks(&s, 1), ["m2"]);
    assert_eq!(s.insert_e2e_message(&full("m1"), &meta(5, 1, true)).unwrap(), E2eInsert::Known, "never fetched again");
}

/// The marks of a mailbox are due when it has read marks, delete marks, or both, old enough.
#[test]
fn delete_marks_alone_make_a_mailbox_have_marks_waiting() {
    let (_d, s) = fresh();
    let a = s.insert_message(&message(1, "a")).unwrap().unwrap();
    let b = s.insert_message(&message(2, "b")).unwrap().unwrap();
    assert!(!s.has_marks(&[1; 32], i64::MAX, true).unwrap());
    s.set_flags(a, &MessageFlags { deleted: Some(true), ..Default::default() }).unwrap();
    s.set_flags(b, &MessageFlags { is_read: Some(true), ..Default::default() }).unwrap();
    assert!(s.has_marks(&[1; 32], i64::MAX, true).unwrap(), "a delete mark alone");
    assert!(s.has_marks(&[2; 32], i64::MAX, true).unwrap(), "a read mark alone");
    assert!(!s.has_marks(&[1; 32], crate::mail::client::local_now() - 300, true).unwrap(), "young: not yet");
    assert!(!s.has_marks(&[1; 32], i64::MAX, false).unwrap(), "deletes refused: the delete mark does not count");
    assert!(s.has_marks(&[2; 32], i64::MAX, false).unwrap(), "the read mark still does");
}

/// A mail wiped once the server deleted it cannot be undeleted (nothing is left of it); other flags still change,
/// and in a selection the other mails are undeleted as asked.
#[test]
fn a_wiped_mail_stays_deleted() {
    let (_d, s) = fresh();
    let wiped = s.insert_message(&message(1, "w")).unwrap().unwrap();
    let waiting = s.insert_message(&message(1, "p")).unwrap().unwrap();
    let deleted = |value| MessageFlags { deleted: Some(value), ..Default::default() };
    s.set_flags_many(&[wiped, waiting], &deleted(true)).unwrap();
    s.deleted_on_server(&[1; 32], &["w".into()]).unwrap();
    s.set_flags_many(&[wiped, waiting], &MessageFlags { is_read: Some(true), ..deleted(false) }).unwrap();
    let wiped = s.get_message(wiped).unwrap().unwrap().summary;
    assert!(wiped.deleted && wiped.is_read, "still deleted, read as asked");
    assert!(!s.get_message(waiting).unwrap().unwrap().summary.deleted, "not wiped yet: undeleted");
    assert!(marks(&s, 1).is_empty(), "no delete mark comes back or stays");
}

// ---------- 16: duplicates (F3) ----------

#[test]
fn duplicates_and_replaced_copies_are_delete_marked_and_the_kept_mail_is_not() {
    let (_d, s) = fresh();
    s.insert_e2e_message(&message(1, "u1"), &meta(5, 1, false)).unwrap();
    s.insert_e2e_message(&message(1, "u2"), &meta(5, 1, false)).unwrap();
    assert!(marks(&s, 1).is_empty(), "unverified copies stop nothing");
    let stored = s.insert_e2e_message(&message(1, "v"), &meta(5, 1, true)).unwrap();
    assert!(matches!(stored, E2eInsert::Stored { replaced: 2, .. }));
    assert_eq!(marks(&s, 1), ["u1", "u2"], "the replaced copies go from the server");
    assert_eq!(s.insert_e2e_message(&message(1, "d"), &meta(5, 1, true)).unwrap(), E2eInsert::Duplicate);
    assert_eq!(marks(&s, 1), ["d", "u1", "u2"], "the duplicate too, never the kept one");
    assert_eq!(s.insert_e2e_message(&message(1, "v"), &meta(5, 1, true)).unwrap(), E2eInsert::Known);
    assert_eq!(marks(&s, 1).len(), 3);
}

#[test]
fn a_sender_check_that_ends_in_a_duplicate_is_delete_marked() {
    let (_d, s) = fresh();
    let check = crate::store::NewSenderCheck { plaintext: b"firmado", next_at: 0 };
    let E2eInsert::Stored { id: checking, .. } =
        s.insert_e2e_checking(&message(1, "c"), &meta(5, 1, false), check).unwrap()
    else {
        panic!("not stored")
    };
    s.insert_e2e_message(&message(1, "v"), &meta(5, 1, true)).unwrap();
    assert_eq!(marks(&s, 1), ["c"], "replaced by the verified one");
    assert_eq!(s.settle_sender_check(checking, b"firmado", None).unwrap(), crate::store::SenderCheckSettled::Gone);
    // Verified first, then a checking copy settles as verified: it is the duplicate.
    s.insert_e2e_message(&message(2, "v2"), &meta(5, 2, true)).unwrap();
    s.conn()
        .execute(
            "INSERT INTO messages (addr_key, server_id, received_at, size_bucket, raw, e2e, sender_addr_key,
               sender_message_id, sender_date, sender_problem) VALUES (?1, 'c2', 1, 1, x'', 1, ?2, ?3, 99, 'sender-not-found')",
            params![[2u8; 32], [5u8; 32], [2u8; 16]],
        )
        .unwrap();
    let late = s.conn().last_insert_rowid();
    s.conn()
        .execute("INSERT INTO sender_checks (message_id, plaintext, attempts, next_at) VALUES (?1, x'00', 0, 0)", [late])
        .unwrap();
    assert_eq!(s.settle_sender_check(late, &[0], None).unwrap(), crate::store::SenderCheckSettled::Duplicate);
    assert_eq!(marks(&s, 2), ["c2"]);
}

// ---------- 17, 18: deleting sent mail ----------

#[test]
fn deleting_sent_mail_whose_copy_waits_leaves_a_tombstone_and_queues_nothing() {
    let (_d, s) = fresh();
    let waiting = send(&s, 1, 1, false);
    let draft = s.insert_sent(&sent(1, 2)).unwrap().id();
    s.delete_sent_with(waiting, 0, 0).unwrap();
    s.delete_sent_with(draft, 0, 0).unwrap();
    assert_eq!(count(&s, "SELECT count(*) FROM sent_copies"), 0, "its copy never leaves");
    assert!(marks(&s, 1).is_empty());
    assert!(s.is_deleted_sent(&[1; 16]).unwrap(), "it was sent: tombstone");
    assert!(!s.is_deleted_sent(&[2; 16]).unwrap(), "never sent: nothing on the server, no tombstone");
    assert_eq!(s.delete_sent_with(waiting, 0, 0), Err(StoreError::NotFound));
}

#[test]
fn deleting_the_mail_of_a_single_copy_deletes_the_copy() {
    let (_d, s) = fresh();
    let id = send(&s, 1, 1, true);
    record(&s, "c1", &[1], false);
    s.delete_sent_with(id, 0, 0).unwrap();
    assert_eq!(marks(&s, 1), ["c1"]);
    s.deleted_on_server(&[1; 32], &["c1".into()]).unwrap();
    assert_eq!(count(&s, "SELECT count(*) FROM copy_envelopes"), 0);
    assert_eq!(count(&s, "SELECT count(*) FROM copy_members"), 0);
}

#[test]
fn deleting_one_mail_of_a_batch_repacks_the_rest_and_deletes_the_batch_once_they_are_up() {
    let (_d, s) = fresh();
    let (one, two, three) = (send(&s, 1, 1, true), send(&s, 1, 2, true), send(&s, 1, 3, true));
    record(&s, "b1", &[1, 2, 3], false);
    s.delete_sent_with(one, 800, 900).unwrap();
    assert!(marks(&s, 1).is_empty(), "the live mail is not on the server elsewhere yet");
    assert_eq!(waits(&s), [("b1".to_string(), two), ("b1".to_string(), three)]);
    let batch = s.copy_batches().unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!((batch[0].copies, batch[0].due_at, batch[0].oldest_queued_at), (2, 900, 800), "queued now, one batch");
    assert_eq!(s.backup_counts().unwrap().repacks, 1);
    // The repack batch is on the server: the old envelope goes.
    assert_eq!(s.copies_delivered(&[two, three], 1000).unwrap(), 1);
    assert_eq!(marks(&s, 1), ["b1"]);
    assert!(waits(&s).is_empty());
    assert!(s.copy_batches().unwrap().is_empty());
}

#[test]
fn deleting_the_rest_of_a_batch_being_repacked_deletes_it_at_once() {
    let (_d, s) = fresh();
    let (one, two, three) = (send(&s, 1, 1, true), send(&s, 1, 2, true), send(&s, 1, 3, true));
    record(&s, "b1", &[1, 2, 3], false);
    s.delete_sent_with(one, 0, 0).unwrap();
    s.delete_sent_with(two, 0, 0).unwrap();
    assert_eq!(waits(&s), [("b1".to_string(), three)], "the deleted one's wait goes with it");
    assert!(marks(&s, 1).is_empty());
    s.delete_sent_with(three, 0, 0).unwrap();
    assert_eq!(marks(&s, 1), ["b1"], "nothing alive left");
    assert!(waits(&s).is_empty());
    assert!(s.copy_batches().unwrap().is_empty(), "nothing to repack any more");
}

#[test]
fn an_opaque_envelope_is_never_repacked_or_deleted() {
    let (_d, s) = fresh();
    let (one, two) = (send(&s, 1, 1, true), send(&s, 1, 2, true));
    record(&s, "o1", &[1, 2], true);
    s.delete_sent_with(one, 0, 0).unwrap();
    s.delete_sent_with(two, 0, 0).unwrap();
    assert!(marks(&s, 1).is_empty());
    assert!(waits(&s).is_empty());
}

#[test]
fn a_member_missing_but_not_tombstoned_never_makes_an_envelope_dead() {
    let (_d, s) = fresh();
    let (one, two) = (send(&s, 1, 1, true), send(&s, 1, 2, true));
    record(&s, "b1", &[1, 2], false);
    // Lost without a deletion (a bug, a dropped row): unknown, not dead.
    s.conn().execute("DELETE FROM sent_messages WHERE id = ?1", [two]).unwrap();
    s.delete_sent_with(one, 0, 0).unwrap();
    assert!(marks(&s, 1).is_empty(), "the envelope is left alone");
    assert!(waits(&s).is_empty());
    assert!(!s.is_deleted_sent(&[2; 16]).unwrap());
}

#[test]
fn a_copy_of_a_deleted_mail_coming_back_is_not_restored_and_is_deleted() {
    let (_d, s) = fresh();
    let one = send(&s, 1, 1, true);
    let two = send(&s, 1, 2, true);
    // Deleted while its batch was in flight: the envelope has not been seen yet.
    s.delete_sent_with(one, 0, 0).unwrap();
    let recorded = record(&s, "b1", &[1, 2], false);
    assert_eq!(recorded, EnvelopeInsert::Recorded { restored: vec![], fate: EnvelopeFate::Repacking });
    assert_eq!(s.find_sent(&[1; 16]).unwrap(), None, "never back in «Sent»");
    assert_eq!(waits(&s), [("b1".to_string(), two)]);
    let alone = record(&s, "c1", &[1], false);
    assert_eq!(alone, EnvelopeInsert::Recorded { restored: vec![], fate: EnvelopeFate::Deleted });
    assert_eq!(marks(&s, 1), ["c1"]);
    assert_eq!(record(&s, "c1", &[1], false), EnvelopeInsert::Known);
}

#[test]
fn a_copy_given_up_inside_a_repack_stops_the_wait_and_the_envelope_stays() {
    let (_d, s) = fresh();
    let (one, two, three) = (send(&s, 1, 1, true), send(&s, 1, 2, true), send(&s, 1, 3, true));
    record(&s, "b1", &[1, 2, 3], false);
    s.delete_sent_with(one, 800, 900).unwrap();
    assert_eq!(s.backup_counts().unwrap().repacks, 1);
    s.give_up_sent_copy(two, 950).unwrap();
    assert!(waits(&s).is_empty(), "every wait of the envelope goes, not only the given-up mail's");
    assert_eq!(s.backup_counts().unwrap().repacks, 0);
    s.copies_delivered(&[three], 1000).unwrap();
    assert!(marks(&s, 1).is_empty(), "it still holds the given-up mail: never delete-marked");
    // A later deletion meets the given-up mail: still left as it is, and nothing waits.
    s.delete_sent_with(three, 1100, 1200).unwrap();
    assert!(marks(&s, 1).is_empty());
    assert!(waits(&s).is_empty());
    assert_eq!(s.backup_counts().unwrap().repacks, 0);
}

#[test]
fn an_envelope_holding_a_mail_whose_copy_was_given_up_is_not_repacked() {
    let (_d, s) = fresh();
    let (one, two) = (send(&s, 1, 1, false), send(&s, 1, 2, false));
    s.give_up_sent_copy(two, 600).unwrap();
    record(&s, "b1", &[1, 2], false);
    s.delete_sent_with(one, 800, 900).unwrap();
    assert!(waits(&s).is_empty());
    assert!(marks(&s, 1).is_empty());
}

#[test]
fn the_relink_tombstones_a_member_deleted_before_v12_instead_of_restoring_it() {
    let (_d, s) = fresh();
    let kept = send(&s, 1, 1, true);
    // Mail 2 was in «Sent» when its copy was seen before v12, and deleted before the update.
    let entries = [entry(1, 1), entry(1, 2)];
    let envelope = SeenEnvelope { addr_key: [1; 32], server_id: "old", entries: &entries, opaque: false, relink: true };
    let recorded = s.record_copy_envelope(&envelope, None, 700, 900).unwrap();
    assert_eq!(recorded, EnvelopeInsert::Recorded { restored: vec![], fate: EnvelopeFate::Repacking });
    assert_eq!(s.find_sent(&[2; 16]).unwrap(), None, "never brought back");
    assert!(s.is_deleted_sent(&[2; 16]).unwrap());
    assert_eq!(waits(&s), [("old".to_string(), kept)]);
    let alone = [entry(1, 3)];
    let single = SeenEnvelope { addr_key: [1; 32], server_id: "old3", entries: &alone, opaque: false, relink: true };
    let recorded = s.record_copy_envelope(&single, None, 700, 900).unwrap();
    assert_eq!(recorded, EnvelopeInsert::Recorded { restored: vec![], fate: EnvelopeFate::Deleted });
    assert_eq!(marks(&s, 1), ["old3"]);
    // Not a relink (a restore): the same kind of envelope brings its mail back.
    let later = [entry(1, 4)];
    let restore = SeenEnvelope { addr_key: [1; 32], server_id: "new", entries: &later, opaque: false, relink: false };
    let EnvelopeInsert::Recorded { restored, .. } = s.record_copy_envelope(&restore, None, 700, 900).unwrap() else {
        panic!("known")
    };
    assert_eq!(restored.len(), 1);
}

// ---------- 19: copied_at, batches and the card ----------

#[test]
fn copied_at_is_set_at_the_200_and_when_a_copy_is_opened() {
    let (_d, s) = fresh();
    let up = send(&s, 1, 1, false);
    let seen = send(&s, 1, 2, false);
    assert_eq!(copied_at(&s, up), None);
    s.copies_delivered(&[up], 600).unwrap();
    assert_eq!(copied_at(&s, up), Some(600));
    record(&s, "c2", &[2], false);
    assert_eq!(copied_at(&s, seen), Some(700), "seen in a copy on the server");
    s.copies_delivered(&[up], 800).unwrap();
    assert_eq!(copied_at(&s, up), Some(600), "the first time stays");
    // A single copy delivered today's way counts too.
    let single = send(&s, 1, 3, false);
    s.forget_sent_copy(single).unwrap();
    assert!(copied_at(&s, single).is_some());
}

#[test]
fn a_restore_brings_back_each_mail_of_a_batch_once_with_its_recipient() {
    let (_d, s) = fresh();
    let EnvelopeInsert::Recorded { restored, fate } = record(&s, "b1", &[1, 2], false) else { panic!("known") };
    assert_eq!((restored.len(), fate), (2, EnvelopeFate::Untouched));
    let EnvelopeInsert::Recorded { restored, .. } = record(&s, "b2", &[2, 3], false) else { panic!("known") };
    assert_eq!(restored.len(), 1, "the overlap is not brought back twice");
    assert_eq!(s.count_sent(None).unwrap(), 3);
    let id = s.find_sent(&[3; 16]).unwrap().unwrap();
    assert_eq!(s.get_sent(id).unwrap().unwrap().summary.state, SentState::Sent);
    assert_eq!(copied_at(&s, id), Some(700));
    assert!(s.pending_sent_copies().unwrap().is_empty(), "nothing to upload again");
    assert_eq!(s.known_server_ids(&[1; 32], &["b1".into(), "b2".into()]).unwrap().len(), 2);
    let foreign = SeenEnvelope { addr_key: [2; 32], server_id: "x", entries: &[entry(1, 9)], opaque: false, relink: false };
    assert_eq!(s.record_copy_envelope(&foreign, None, 0, 0), Err(StoreError::Conflict));
}

/// A copy envelope downloaded at an address given up brings nothing back to «Sent», yet it is remembered as seen
/// (never downloaded again) with its read mark, and nothing on the server is touched.
#[test]
fn a_copy_envelope_at_an_abandoned_address_restores_nothing_and_is_remembered() {
    let (_d, s) = fresh();
    assert!(s.abandon_address(&[1; 32], 50).unwrap());
    let entries = [entry(1, 1), entry(1, 2)];
    let envelope = SeenEnvelope { addr_key: [1; 32], server_id: "b1", entries: &entries, opaque: false, relink: false };
    let recorded = s.record_copy_envelope(&envelope, Some(0), 700, 900).unwrap();
    assert_eq!(recorded, EnvelopeInsert::Recorded { restored: vec![], fate: EnvelopeFate::Untouched });
    assert_eq!(s.count_sent(None).unwrap(), 0);
    assert_eq!(s.known_server_ids(&[1; 32], &["b1".into()]).unwrap().len(), 1);
    let read = ReadMark { server_id: "b1".into(), is_read: true };
    assert_eq!(s.pending_read_marks(&[1; 32], i64::MAX, 10).unwrap(), [read]);
    assert!(marks(&s, 1).is_empty() && waits(&s).is_empty());
    assert_eq!(s.record_copy_envelope(&envelope, Some(0), 700, 900).unwrap(), EnvelopeInsert::Known);
}

/// Records envelope `server_id` of address 1 holding `entries` (a restore), checks that it is remembered as seen and
/// that the deletion rule left it alone, and returns the mails it put back.
fn record_restore(s: &LocalStore, server_id: &str, entries: &[CopyEntry]) -> Vec<i64> {
    let envelope = SeenEnvelope { addr_key: [1; 32], server_id, entries, opaque: false, relink: false };
    let EnvelopeInsert::Recorded { restored, fate } = s.record_copy_envelope(&envelope, None, 700, 900).unwrap() else {
        panic!("known")
    };
    assert_eq!(fate, EnvelopeFate::Untouched);
    assert_eq!(s.known_server_ids(&[1; 32], &[server_id.into()]).unwrap().len(), 1, "seen");
    restored
}

/// An entry the store cannot hold (out of its limits) is not restored and stays an unknown member: the envelope is
/// remembered, and deleting its other mail never deletes it (it still holds the one this device could not keep).
#[test]
fn an_entry_out_of_the_stores_limits_is_not_restored_and_keeps_its_envelope() {
    let (_d, s) = fresh();
    let mut bad = entry(1, 1);
    bad.mail.sent_at = -1;
    let restored = record_restore(&s, "b1", &[bad, entry(1, 2)]);
    assert_eq!(restored, [s.find_sent(&[2; 16]).unwrap().unwrap()]);
    assert_eq!(s.find_sent(&[1; 16]).unwrap(), None);
    s.delete_sent_with(restored[0], 800, 900).unwrap();
    assert!(marks(&s, 1).is_empty() && waits(&s).is_empty());
    assert!(s.copy_batches().unwrap().is_empty());
}

/// An entry whose Message-ID another of our addresses already uses in «Sent» is not restored and stays an unknown
/// member here: deleting its sibling never deletes the envelope.
#[test]
fn an_entry_whose_message_id_another_address_uses_is_not_restored_and_keeps_its_envelope() {
    let (_d, s) = fresh();
    let other = send(&s, 2, 5, true);
    let restored = record_restore(&s, "b1", &[entry(1, 5), entry(1, 6)]);
    assert_eq!(restored, [s.find_sent(&[6; 16]).unwrap().unwrap()]);
    assert_eq!(s.find_sent(&[5; 16]).unwrap(), Some(other), "the other address's mail is kept as it is");
    assert_eq!(s.count_sent(None).unwrap(), 2);
    s.delete_sent_with(restored[0], 800, 900).unwrap();
    assert!(marks(&s, 1).is_empty() && marks(&s, 2).is_empty() && waits(&s).is_empty());
    assert!(s.copy_batches().unwrap().is_empty());
}

#[test]
fn the_copies_of_a_mailbox_share_one_moment_and_one_count_of_tries() {
    let (_d, s) = fresh();
    let first = s.insert_sent(&sent(1, 1)).unwrap().id();
    assert_eq!(s.mark_sent_with_batch_copy(first, &RECIPIENT, 100, 500).unwrap(), 500);
    let second = s.insert_sent(&sent(1, 2)).unwrap().id();
    assert_eq!(s.mark_sent_with_batch_copy(second, &RECIPIENT, 200, 9999).unwrap(), 500, "joins the batch moment");
    let other = s.insert_sent(&sent(2, 3)).unwrap().id();
    s.mark_sent_with_batch_copy(other, &RECIPIENT, 300, 400).unwrap();
    let batches = s.copy_batches().unwrap();
    assert_eq!(batches.iter().map(|b| (b.addr_key[0], b.due_at, b.copies)).collect::<Vec<_>>(), [(2, 400, 1), (1, 500, 2)]);
    assert_eq!(batches[1].oldest_queued_at, 100);
    let ids = |queued_by| s.batch_copies(&[1; 32], queued_by).unwrap().iter().map(|c| c.sent_id).collect::<Vec<_>>();
    assert_eq!(ids(i64::MAX), [first, second], "oldest first");
    assert_eq!(ids(150), [first], "only those old enough");
    s.retry_batch(&[1; 32], 2000).unwrap();
    let third = s.insert_sent(&sent(1, 4)).unwrap().id();
    s.mark_sent_with_batch_copy(third, &RECIPIENT, 300, 9999).unwrap();
    assert!(s.batch_copies(&[1; 32], i64::MAX).unwrap().iter().all(|c| c.attempts == 1 && c.due_at == 2000));
    s.set_batch_due(&[1; 32], 3000).unwrap();
    assert_eq!(s.copy_batches().unwrap()[1].due_at, 3000);
    let to: Vec<u8> =
        s.conn().query_row("SELECT to_addr_key FROM sent_messages WHERE id = ?1", [third], |r| r.get(0)).unwrap();
    assert_eq!(to, RECIPIENT, "the recipient is kept with the mail");
    s.abandon_address(&[2; 32], 5).unwrap();
    assert_eq!(s.copy_batches().unwrap().len(), 1, "an abandoned address's batch never goes");
}

#[test]
fn the_card_counts_what_a_restore_would_miss() {
    let (_d, s) = fresh();
    assert_eq!(s.backup_counts().unwrap(), BackupCounts::default());
    send(&s, 1, 1, false);
    send(&s, 1, 2, false);
    let a = s.insert_message(&message(2, "a")).unwrap().unwrap();
    let b = s.insert_message(&message(2, "b")).unwrap().unwrap();
    s.set_flags(a, &MessageFlags { is_read: Some(true), ..Default::default() }).unwrap();
    s.set_flags(b, &MessageFlags { deleted: Some(true), ..Default::default() }).unwrap();
    assert_eq!(s.backup_counts().unwrap(), BackupCounts { sent: 2, marks: 2, repacks: 0, addresses: 2 });
    s.copies_delivered(&s.batch_copies(&[1; 32], i64::MAX).unwrap().iter().map(|c| c.sent_id).collect::<Vec<_>>(), 9)
        .unwrap();
    s.sent_read_marks(&[2; 32], &[ReadMark { server_id: "a".into(), is_read: true }]).unwrap();
    s.deleted_on_server(&[2; 32], &["b".into()]).unwrap();
    assert_eq!(s.backup_counts().unwrap(), BackupCounts::default(), "everything is on the server");
    send(&s, 2, 3, false);
    s.abandon_address(&[2; 32], 5).unwrap();
    assert_eq!(s.backup_counts().unwrap(), BackupCounts::default(), "abandoned addresses do not count");
}

// ---------- Copies of «Enviados» that leave the server by the rule of received mail (`store::held::SENT`) ----------

const C1: &str = "c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1";
const C2: &str = "c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2";
const C3: &str = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
const NOBODY_ELSE: crate::store::DeleteRule = crate::store::DeleteRule { everyone: Some(Vec::new()), before: i64::MIN };

#[test]
fn a_copy_envelope_is_held_only_once_all_of_it_is_kept_here_and_then_leaves_by_the_rule() {
    let (_d, s) = fresh();
    let unit = |id: &str| crate::store::Unit::named(crate::store::SENT, [1; 32], id).unwrap();
    // Restored from it: every mail it holds is in «Enviados» now.
    record(&s, C1, &[1, 2], false);
    // Opaque: something in it this app cannot read, never held.
    record(&s, C2, &[3], true);
    assert!(s.copy_envelope_kept(&[1; 32], C1).unwrap() && !s.copy_envelope_kept(&[1; 32], C2).unwrap());
    assert!(!s.copy_envelope_kept(&[1; 32], C3).unwrap(), "not recorded");
    assert!(s.hold_copy_envelope(&[1; 32], C1, Some(50), 60).unwrap());
    assert!(!s.hold_copy_envelope(&[1; 32], C2, Some(50), 60).unwrap());
    assert!(s.holds(&unit(C1)).unwrap() && !s.holds(&unit(C2)).unwrap());
    // Another installation lacks it: it stays, until the week is over.
    let other = crate::store::DeleteRule { everyone: Some(vec![[9; 16]]), before: 49 };
    assert_eq!(s.release_copies(&[1; 32], &other, 70).unwrap(), 0);
    assert!(marks(&s, 1).is_empty());
    let week = crate::store::DeleteRule { everyone: None, before: 50 };
    assert_eq!(s.release_copies(&[1; 32], &week, 70).unwrap(), 1);
    assert_eq!(marks(&s, 1), [C1]);
    assert_eq!(s.release_copies(&[1; 32], &NOBODY_ELSE, 70).unwrap(), 0, "asked once");
    // Gone from the server: nothing kept about it, and «Enviados» stays whole.
    s.deleted_on_server(&[1; 32], &[C1.into()]).unwrap();
    assert!(!s.holds(&unit(C1)).unwrap());
    assert_eq!(s.copy_envelope_rows(&[1; 32]).unwrap().0, 1, "only the opaque one");
    assert_eq!(s.list_sent(&Default::default()).unwrap().len(), 3);
}

#[test]
fn a_mail_deleted_here_still_counts_as_kept_for_its_envelope() {
    let (_d, s) = fresh();
    let (one, _two) = (send(&s, 1, 1, true), send(&s, 1, 2, true));
    record(&s, C1, &[1, 2], false);
    s.delete_sent_with(one, 800, 900).unwrap();
    assert!(s.copy_envelope_kept(&[1; 32], C1).unwrap());
}

#[test]
fn copies_that_never_go_up_are_dropped_and_release_the_envelope_they_would_have_repacked() {
    let (_d, s) = fresh();
    let (one, two) = (send(&s, 1, 1, true), send(&s, 1, 2, true));
    record(&s, "b1", &[1, 2], false);
    s.delete_sent_with(one, 800, 900).unwrap();
    assert_eq!(s.copy_batches().unwrap()[0].copies, 1, "the repack of the live one");
    let fresh_one = send(&s, 1, 3, false);
    send(&s, 2, 4, false);
    assert_eq!(s.backup_counts().unwrap().sent, 2);
    // Only mailbox 1's go; the old envelope is let go, and nothing says the mails are on the server.
    assert_eq!(s.skip_sent_copies(&[1; 32]).unwrap(), 2);
    assert_eq!(s.copy_batches().unwrap().len(), 1, "mailbox 2's batch stays");
    assert_eq!(marks(&s, 1), ["b1"]);
    let copied = |id: i64| count(&s, &format!("SELECT count(*) FROM sent_messages WHERE id = {id} AND copied_at IS NOT NULL"));
    assert_eq!((copied(two), copied(fresh_one)), (1, 0), "the repacked one was up before; the new one never went");
    assert_eq!(s.backup_counts().unwrap().sent, 1);
}

#[test]
fn migration_v29_keeps_what_is_held_and_takes_copy_envelopes() {
    let dir = TempDir::new().unwrap();
    {
        let s = LocalStore::open_with_migrations(&db_path(&dir), &KEY, &scope(), &schema::MIGRATIONS[..28]).unwrap();
        s.conn()
            .execute(
                "INSERT INTO held_units (kind, addr_key, unit, first_at, here, told, noted_at) VALUES (1, ?1, ?2, 5, 1, 1, 6)",
                params![[1u8; 32], [3u8; 16]],
            )
            .unwrap();
        let kind_four = "INSERT INTO held_units (kind, addr_key, unit, noted_at) VALUES (4, ?1, ?2, 6)";
        assert!(s.conn().execute(kind_four, params![[1u8; 32], [4u8; 16]]).is_err(), "unknown before");
    }
    let s = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    let mail = crate::store::Unit { kind: crate::store::MAIL, addr_key: [1; 32], id: [3; 16] };
    assert!(s.holds(&mail).unwrap());
    assert!(s.held_untold(10).unwrap().is_empty(), "told stays told");
    let copy = crate::store::Unit { kind: crate::store::SENT, addr_key: [1; 32], id: [4; 16] };
    s.hold(&copy, None, Some(5), 6).unwrap();
    assert!(s.holds(&copy).unwrap());
}
