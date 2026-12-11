use std::path::PathBuf;

use tempfile::TempDir;
use zeroize::Zeroizing;

use super::*;
use crate::mail::e2e::SenderProblem;
use crate::store::{
    Address, MessageFilter, MessageFlags, NewSentMessage, ParsedFields, RESTORED_AT, SkipReason, SlotKind, StoreScope,
    schema,
};

const KEY: [u8; 32] = [7; 32];
/// The verdicts a sender check ends with: verified, or the sender still not in the registry.
const VERIFIED: Option<SenderProblem> = None;
const NOT_FOUND: SenderProblem = SenderProblem::SenderNotFound;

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

/// A store with our addresses 1 and 2.
fn fresh() -> (TempDir, LocalStore) {
    let dir = TempDir::new().unwrap();
    let store = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    store.insert_address(&address(1)).unwrap();
    store.insert_address(&address(2)).unwrap();
    (dir, store)
}

/// A received message (to our address `addr`) as sync would store it.
fn message(addr: u8, server_id: &str, subject: &str) -> NewMessage {
    NewMessage {
        addr_key: [addr; 32],
        server_id: server_id.into(),
        received_at: 7200,
        size_bucket: 4096,
        raw: format!("Subject: {subject}\r\n\r\ncuerpo").into_bytes(),
        parsed: ParsedFields { subject: Some(subject.into()), ..ParsedFields::default() },
    }
}

/// Mail `id` from sender `sender`.
fn meta(sender: u8, id: u8, verified: bool) -> E2eMeta {
    let sender_problem = (!verified).then_some(NOT_FOUND);
    E2eMeta {
        sender_addr_key: [sender; 32],
        sender_message_id: [id; 16],
        sender_date: 99,
        sender_problem,
        in_reply_to: None,
    }
}

fn listed(store: &LocalStore) -> Vec<(String, bool, bool)> {
    let filter = MessageFilter { include_deleted: true, ..MessageFilter::default() };
    let mut all: Vec<_> = store
        .list_messages(&filter)
        .unwrap()
        .into_iter()
        .map(|m| (m.parsed.subject.unwrap_or_default(), m.e2e, m.sender_verified))
        .collect();
    all.sort();
    all
}

fn known(store: &LocalStore, addr: u8, ids: &[&str]) -> Vec<String> {
    let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
    let mut known: Vec<_> = store.known_server_ids(&[addr; 32], &ids).unwrap().into_iter().collect();
    known.sort();
    known
}

fn stored_id(inserted: E2eInsert) -> i64 {
    match inserted {
        E2eInsert::Stored { id, .. } => id,
        other => panic!("not stored: {other:?}"),
    }
}

#[test]
fn a_verified_mail_is_stored_once_and_later_copies_are_dropped() {
    let (_dir, s) = fresh();
    let id = stored_id(s.insert_e2e_message(&message(1, "s1", "real"), &meta(5, 1, true)).unwrap());
    // The server delivers it again, or a copy that does not verify.
    assert_eq!(s.insert_e2e_message(&message(1, "s2", "again"), &meta(5, 1, true)).unwrap(), E2eInsert::Duplicate);
    assert_eq!(s.insert_e2e_message(&message(1, "s3", "fake"), &meta(5, 1, false)).unwrap(), E2eInsert::Duplicate);
    assert_eq!(listed(&s), [("real".into(), true, true)]);
    // Neither is downloaded again.
    assert_eq!(known(&s, 1, &["s1", "s2", "s3", "s4"]), ["s1", "s2", "s3"]);
    // The same envelope a second time changes nothing.
    assert_eq!(s.insert_e2e_message(&message(1, "s1", "real"), &meta(5, 1, true)).unwrap(), E2eInsert::Known);
    assert_eq!(s.insert_e2e_message(&message(1, "s2", "again"), &meta(5, 1, true)).unwrap(), E2eInsert::Known);
    assert_eq!(s.get_message(id).unwrap().unwrap().summary.server_id, "s1");
}

#[test]
fn unverified_copies_never_block_the_verified_mail_which_replaces_them() {
    let (_dir, s) = fresh();
    // Two unverified copies claiming sender 5 and id 1 (anyone can write them): both kept.
    let first = stored_id(s.insert_e2e_message(&message(1, "u1", "fake 1"), &meta(5, 1, false)).unwrap());
    stored_id(s.insert_e2e_message(&message(1, "u2", "fake 2"), &meta(5, 1, false)).unwrap());
    // Unrelated mail: another id, another sender, plain SMTP mail.
    stored_id(s.insert_e2e_message(&message(1, "o1", "other id"), &meta(5, 2, false)).unwrap());
    stored_id(s.insert_e2e_message(&message(1, "o2", "other sender"), &meta(6, 1, false)).unwrap());
    s.insert_message(&message(1, "smtp", "smtp")).unwrap();
    // Whatever was done with a copy (here: deleted) does not stop the verified mail.
    s.set_flags(first, &MessageFlags { deleted: Some(true), is_read: Some(true), ..MessageFlags::default() }).unwrap();
    let inserted = s.insert_e2e_message(&message(1, "v1", "real"), &meta(5, 1, true)).unwrap();
    assert!(matches!(inserted, E2eInsert::Stored { replaced: 2, .. }), "{inserted:?}");
    assert_eq!(
        listed(&s),
        [
            ("other id".into(), true, false),
            ("other sender".into(), true, false),
            ("real".into(), true, true),
            ("smtp".into(), false, false)
        ]
    );
    let real = s.get_message(stored_id(inserted)).unwrap().unwrap().summary;
    assert!(!real.deleted && !real.is_read, "it arrives as new mail");
    // The replaced copies are gone for good and not downloaded again.
    assert!(s.get_message(first).unwrap().is_none());
    assert_eq!(known(&s, 1, &["u1", "u2", "v1", "x"]), ["u1", "u2", "v1"]);
}

#[test]
fn a_deleted_mail_does_not_come_back() {
    let (_dir, s) = fresh();
    let id = stored_id(s.insert_e2e_message(&message(1, "s1", "real"), &meta(5, 1, true)).unwrap());
    s.set_flags(id, &MessageFlags { deleted: Some(true), ..MessageFlags::default() }).unwrap();
    assert_eq!(s.insert_e2e_message(&message(1, "s2", "real"), &meta(5, 1, true)).unwrap(), E2eInsert::Duplicate);
    assert!(s.list_messages(&MessageFilter::default()).unwrap().is_empty());
    assert!(s.get_message(id).unwrap().unwrap().summary.deleted);
}

#[test]
fn each_of_our_addresses_keeps_its_own_copy() {
    let (_dir, s) = fresh();
    stored_id(s.insert_e2e_message(&message(1, "s1", "to one"), &meta(5, 1, true)).unwrap());
    stored_id(s.insert_e2e_message(&message(2, "s1", "to two"), &meta(5, 1, true)).unwrap());
    assert_eq!(listed(&s).len(), 2);
}

#[test]
fn storing_forgets_the_pending_copy_and_failed_attempts() {
    let (_dir, s) = fresh();
    s.bump_message_attempt(&[1; 32], "s1", 5).unwrap();
    s.add_e2e_pending(&pending(1, "s1"), 0).unwrap();
    stored_id(s.insert_e2e_message(&message(1, "s1", "real"), &meta(5, 1, true)).unwrap());
    assert!(s.get_e2e_pending(&[1; 32], "s1").unwrap().is_none());
    assert_eq!(s.skip_reason(&[1; 32], "s1").unwrap(), None);
    assert!(s.due_e2e_pending(&[1; 32], i64::MAX, 10).unwrap().is_empty());
}

#[test]
fn the_sender_date_is_kept_apart_and_bounded() {
    let (_dir, s) = fresh();
    let mut late = meta(5, 1, true);
    late.sender_date = crate::mail::e2e::MAX_DATE + 1;
    assert_eq!(s.insert_e2e_message(&message(1, "s1", "x"), &late), Err(StoreError::OutOfRange));
    late.sender_date = crate::mail::e2e::MAX_DATE;
    let id = stored_id(s.insert_e2e_message(&message(1, "s1", "x"), &late).unwrap());
    let row: (i64, Vec<u8>, Vec<u8>) = s
        .conn()
        .query_row("SELECT sender_date, sender_addr_key, sender_message_id FROM messages WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!(row, (crate::mail::e2e::MAX_DATE as i64, vec![5; 32], vec![1; 16]));
    assert_eq!(s.get_message(id).unwrap().unwrap().summary.received_at, 7200);
}

fn pending(addr: u8, server_id: &str) -> PendingE2e {
    PendingE2e {
        addr_key: [addr; 32],
        server_id: server_id.into(),
        received_at: 3600,
        size_bucket: 4096,
        plaintext: Zeroizing::new(b"nightmail:e2e...".to_vec()),
    }
}

#[test]
fn pending_mail_waits_its_turn_and_counts_as_known() {
    let (_dir, s) = fresh();
    s.mark_skipped(&[1; 32], "p1", SkipReason::Failed, 1).unwrap();
    s.add_e2e_pending(&pending(1, "p1"), 100).unwrap();
    s.add_e2e_pending(&pending(1, "p2"), 200).unwrap();
    // Adding it again changes nothing (first try, its due time).
    s.add_e2e_pending(&pending(1, "p1"), 999).unwrap();
    assert_eq!(s.skip_reason(&[1; 32], "p1").unwrap(), None, "no longer a failed download");
    let due = |now, max| s.due_e2e_pending(&[1; 32], now, max).unwrap();
    assert!(due(99, 10).is_empty());
    assert_eq!(due(100, 10), [DueE2e { server_id: "p1".into(), attempts: 1 }]);
    assert_eq!(due(200, 10).len(), 2);
    assert!(s.due_e2e_pending(&[2; 32], 200, 10).unwrap().is_empty(), "per address");
    assert_eq!(known(&s, 1, &["p1", "p2", "p3"]), ["p1", "p2"]);
    let kept = s.get_e2e_pending(&[1; 32], "p1").unwrap().unwrap();
    assert_eq!((kept.received_at, kept.size_bucket, &kept.plaintext[..]), (3600, 4096, &b"nightmail:e2e..."[..]));
    // Out of tries: not due any more, until the next session gives them back.
    s.retry_e2e_pending(&[1; 32], "p1", 3, 150).unwrap();
    assert_eq!(due(200, 3), [DueE2e { server_id: "p2".into(), attempts: 1 }]);
    s.rearm_e2e_pending(&[1; 32]).unwrap();
    assert_eq!(due(0, 3).len(), 2);
    assert_eq!(s.retry_e2e_pending(&[1; 32], "nope", 1, 1), Err(StoreError::NotFound));
    // Dropped: gone, and still known so it is not downloaded again.
    s.drop_e2e_pending(&[1; 32], "p2").unwrap();
    assert!(s.get_e2e_pending(&[1; 32], "p2").unwrap().is_none());
    assert_eq!(known(&s, 1, &["p1", "p2"]), ["p1", "p2"]);
}

const SIGNED: &[u8] = b"nightmail:e2e signed";

/// An unverified mail stored with a sender check due at `next_at`.
fn checking(s: &LocalStore, server_id: &str, subject: &str, meta: E2eMeta, next_at: i64) -> i64 {
    let check = NewSenderCheck { plaintext: SIGNED, next_at };
    stored_id(s.insert_e2e_checking(&message(1, server_id, subject), &meta, check).unwrap())
}

fn is_checking(s: &LocalStore, id: i64) -> bool {
    s.get_message(id).unwrap().unwrap().summary.sender_checking
}

#[test]
fn a_mail_being_checked_is_listed_unverified_and_due_in_turn() {
    let (_dir, s) = fresh();
    let late = checking(&s, "c2", "later", meta(6, 1, false), 200);
    let soon = checking(&s, "c1", "soon", meta(5, 1, false), 100);
    let plain = stored_id(s.insert_e2e_message(&message(1, "u1", "plain"), &meta(7, 1, false)).unwrap());
    assert_eq!(listed(&s), [("later".into(), true, false), ("plain".into(), true, false), ("soon".into(), true, false)]);
    assert!(is_checking(&s, soon) && is_checking(&s, late) && !is_checking(&s, plain));
    let listed_checking: Vec<bool> =
        s.list_messages(&MessageFilter::default()).unwrap().iter().map(|m| m.sender_checking).collect();
    assert_eq!(listed_checking.iter().filter(|c| **c).count(), 2);
    let due = |now| s.due_sender_checks(&[1; 32], now, u32::MAX).unwrap();
    assert!(due(99).is_empty());
    assert_eq!(due(200), [DueSenderCheck { message_id: soon, attempts: 0 }, DueSenderCheck { message_id: late, attempts: 0 }]);
    assert!(s.due_sender_checks(&[2; 32], i64::MAX, u32::MAX).unwrap().is_empty(), "per address");
    assert_eq!(s.sender_check_plaintext(soon).unwrap().as_deref().map(Vec::as_slice), Some(SIGNED));
    s.delay_sender_check(soon, SIGNED, 2, 300).unwrap();
    assert_eq!(due(250), [DueSenderCheck { message_id: late, attempts: 0 }]);
    assert_eq!(due(300)[1], DueSenderCheck { message_id: soon, attempts: 2 });
    assert_eq!(s.delay_sender_check(plain, SIGNED, 1, 1), Err(StoreError::NotFound));
    // Only an unverified mail can be checked, and its plaintext fits a mail.
    let verified = NewSenderCheck { plaintext: SIGNED, next_at: 0 };
    assert_eq!(s.insert_e2e_checking(&message(1, "v", "v"), &meta(8, 1, true), verified), Err(StoreError::Conflict));
    let huge = vec![0; crate::mail::e2e::MAX_MAIL_LENGTH + 1];
    let check = NewSenderCheck { plaintext: &huge, next_at: 0 };
    assert_eq!(s.insert_e2e_checking(&message(1, "h", "h"), &meta(8, 2, false), check), Err(StoreError::OutOfRange));
}

#[test]
fn a_sender_that_checks_out_later_verifies_the_mail_in_place() {
    let (_dir, s) = fresh();
    let id = checking(&s, "c1", "real", meta(5, 1, false), 0);
    // Someone else's copy with the same sender and id, and unrelated mail.
    let fake = stored_id(s.insert_e2e_message(&message(1, "u1", "fake"), &meta(5, 1, false)).unwrap());
    stored_id(s.insert_e2e_message(&message(1, "o1", "other"), &meta(5, 2, false)).unwrap());
    s.set_flags(id, &MessageFlags { is_read: Some(true), starred: Some(true), ..MessageFlags::default() }).unwrap();
    assert_eq!(s.settle_sender_check(id, SIGNED, VERIFIED).unwrap(), SenderCheckSettled::Verified { replaced: 1 });
    let real = s.get_message(id).unwrap().unwrap().summary;
    assert!(real.sender_verified && !real.sender_checking, "the same message, now verified");
    assert!(real.is_read && real.starred, "what was done with it stays");
    assert!(s.get_message(fake).unwrap().is_none());
    assert_eq!(listed(&s), [("other".into(), true, false), ("real".into(), true, true)]);
    assert!(s.due_sender_checks(&[1; 32], i64::MAX, u32::MAX).unwrap().is_empty());
    assert_eq!(known(&s, 1, &["c1", "u1"]), ["c1", "u1"]);
    // Settled once: a second answer changes nothing.
    assert_eq!(s.settle_sender_check(id, SIGNED, Some(NOT_FOUND)).unwrap(), SenderCheckSettled::Gone);
    assert!(s.get_message(id).unwrap().unwrap().summary.sender_verified);
}

#[test]
fn a_mail_checked_out_late_gives_way_to_a_verified_copy() {
    let (_dir, s) = fresh();
    let id = checking(&s, "c1", "late", meta(5, 1, false), 0);
    // The same mail arrives again, and this time it verifies at once: the copy being checked gives way.
    let inserted = s.insert_e2e_message(&message(1, "v1", "real"), &meta(5, 1, true)).unwrap();
    assert!(matches!(inserted, E2eInsert::Stored { replaced: 1, .. }), "{inserted:?}");
    assert_eq!(listed(&s), [("real".into(), true, true)]);
    // (SQLite may give the new message the freed id: the check must not carry over to it.)
    assert!(s.due_sender_checks(&[1; 32], i64::MAX, u32::MAX).unwrap().is_empty(), "its check went with it");
    assert_eq!(s.settle_sender_check(id, SIGNED, VERIFIED).unwrap(), SenderCheckSettled::Gone);
    assert!(!is_checking(&s, stored_id(inserted)));
    // A copy being checked while a verified one is stored (stored as a duplicate before, so build it by hand): if it
    // checks out later, it is removed rather than shown twice.
    let other = checking(&s, "c2", "second", meta(6, 1, false), 0);
    s.conn().execute("UPDATE messages SET sender_addr_key = ?1 WHERE id = ?2", rusqlite::params![[5u8; 32], other]).unwrap();
    assert_eq!(s.settle_sender_check(other, SIGNED, VERIFIED).unwrap(), SenderCheckSettled::Duplicate);
    assert!(s.get_message(other).unwrap().is_none());
    assert_eq!(listed(&s), [("real".into(), true, true)]);
    assert_eq!(known(&s, 1, &["c1", "c2", "v1"]), ["c1", "c2", "v1"], "none is downloaded again");
}

#[test]
fn a_sender_still_missing_after_its_lookups_stays_unverified_for_good() {
    let (_dir, s) = fresh();
    let id = checking(&s, "c1", "forged", meta(5, 1, false), 0);
    assert_eq!(s.settle_sender_check(id, SIGNED, Some(NOT_FOUND)).unwrap(), SenderCheckSettled::Unverified);
    let summary = s.get_message(id).unwrap().unwrap().summary;
    assert!(summary.e2e && !summary.sender_verified && !summary.sender_checking);
    assert_eq!(summary.sender_problem, Some(NOT_FOUND));
    assert!(s.sender_check_plaintext(id).unwrap().is_none(), "its plaintext is not kept");
    // Removing a message removes its check.
    let other = checking(&s, "c2", "x", meta(6, 1, false), 0);
    s.conn().execute("DELETE FROM messages WHERE id = ?1", [other]).unwrap();
    assert!(s.sender_check_plaintext(other).unwrap().is_none());
}

#[test]
fn a_verdict_only_lands_on_the_mail_that_was_checked() {
    let (_dir, s) = fresh();
    let id = checking(&s, "c1", "x", meta(5, 1, false), 0);
    // Another mail under the same id (one removed meanwhile, its id reused): nothing changes.
    assert_eq!(s.delay_sender_check(id, b"another mail", 1, 99), Err(StoreError::NotFound));
    assert_eq!(s.settle_sender_check(id, b"another mail", VERIFIED).unwrap(), SenderCheckSettled::Gone);
    let summary = s.get_message(id).unwrap().unwrap().summary;
    assert!(!summary.sender_verified && summary.sender_checking);
    assert_eq!(s.due_sender_checks(&[1; 32], i64::MAX, u32::MAX).unwrap()[0].attempts, 0);
    assert_eq!(s.due_sender_checks(&[1; 32], i64::MAX, 0).unwrap().len(), 0, "at most `limit`");
}

#[test]
fn abandoning_an_address_ends_the_sender_checks_of_its_mail() {
    let (_dir, s) = fresh();
    let id = checking(&s, "c1", "x", meta(5, 1, false), 0);
    let check = NewSenderCheck { plaintext: SIGNED, next_at: 0 };
    let other = stored_id(s.insert_e2e_checking(&message(2, "c2", "y"), &meta(5, 2, false), check).unwrap());
    assert!(s.abandon_address(&[1; 32], 9).unwrap());
    assert!(s.sender_check_plaintext(id).unwrap().is_none(), "unverified for good, its plaintext dropped");
    assert!(s.due_sender_checks(&[1; 32], i64::MAX, u32::MAX).unwrap().is_empty());
    assert!(is_checking(&s, other), "another address's mail goes on");
    assert_eq!(s.settle_sender_check(id, SIGNED, VERIFIED).unwrap(), SenderCheckSettled::Gone);
}

#[test]
fn the_schema_refuses_inconsistent_e2e_rows() {
    let (_dir, s) = fresh();
    let insert = |extra_columns: &str, extra_values: &str| {
        let sql = format!(
            "INSERT INTO messages (addr_key, server_id, received_at, size_bucket, raw{extra_columns})
             VALUES (x'{}', 'x', 1, 1, x''{extra_values})",
            "01".repeat(32)
        );
        s.conn().execute(&sql, []).map(drop).map_err(StoreError::from)
    };
    let sender = format!("x'{}', x'{}', 5", "05".repeat(32), "01".repeat(16));
    // Verified without being e2e; e2e without its sender; sender fields on a plain message; a bad length.
    assert_eq!(insert(", sender_verified", ", 1"), Err(StoreError::Db));
    assert_eq!(insert(", e2e", ", 1"), Err(StoreError::Db));
    let fields = ", sender_addr_key, sender_message_id, sender_date";
    assert_eq!(insert(fields, &format!(", {sender}")), Err(StoreError::Db));
    let columns = ", e2e, sender_verified, sender_addr_key, sender_message_id, sender_date";
    assert_eq!(insert(columns, ", 1, 1, x'05', x'01', 5"), Err(StoreError::Db));
    assert_eq!(insert(columns, &format!(", 1, 1, {sender}")), Ok(()));
    // A second verified row for the same mail breaks the unique index.
    let second = format!(
        "INSERT INTO messages (addr_key, server_id, received_at, size_bucket, raw{columns})
         VALUES (x'{}', 'y', 1, 1, x'', 1, 1, {sender})",
        "01".repeat(32)
    );
    assert_eq!(s.conn().execute(&second, []).map(drop).map_err(StoreError::from), Err(StoreError::Conflict));
}

/// Through the real `open` path but without migration v4: a v3 database with real data of every kind.
fn v3_database_with_data(dir: &TempDir) -> i64 {
    let s = LocalStore::open_with_migrations(&db_path(dir), &KEY, &scope(), &schema::MIGRATIONS[..3]).unwrap();
    assert_eq!(s.schema_version().unwrap(), 3);
    for b in [1, 2, 3] {
        s.insert_address(&address(b)).unwrap();
    }
    s.abandon_address(&[3; 32], 7).unwrap();
    let read = s.insert_message(&message(1, "m1", "leído")).unwrap().unwrap();
    // By hand: `set_flags` also queues the read mark for the server, in a table a v3 database does not have (v10).
    s.conn().execute("UPDATE messages SET is_read = 1, starred = 1 WHERE id = ?1", [read]).unwrap();
    s.insert_message(&message(2, "m2", "otro")).unwrap();
    s.insert_message(&message(3, "m3", "oculto")).unwrap();
    s.mark_skipped(&[1; 32], "bad", SkipReason::Undecryptable, 9).unwrap();
    s.set_sync_cursor(&[1; 32], "4").unwrap();
    // By hand: `insert_sent` writes `in_reply_to`, a column a v3 database does not have (v13).
    s.conn()
        .execute(
            "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status)
             VALUES (?1, ?2, 'a1@nightmail.local', 'destino@nightmail.local', 'enviado', 'cuerpo enviado', 50,
                     'queued')",
            params![[9u8; 16], [1u8; 32]],
        )
        .unwrap();
    assert!(s.conn().prepare("SELECT e2e FROM messages").is_err(), "v3 has no e2e column");
    s.close().unwrap();
    read
}

#[test]
fn an_encrypted_v3_database_migrates_to_v4_keeping_its_data() {
    let dir = TempDir::new().unwrap();
    let read = v3_database_with_data(&dir);
    let s = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    assert_eq!(s.schema_version().unwrap(), schema::MIGRATIONS.len() as u32);
    assert_eq!(s.list_addresses().unwrap(), vec![address(1), address(2)]);
    assert_eq!(s.list_abandoned_addresses().unwrap(), vec![address(3)]);
    // Old mail is plain (not e2e, not verified) and keeps its flags; the abandoned address's stays hidden.
    assert_eq!(listed(&s), [("leído".into(), false, false), ("otro".into(), false, false)]);
    let old = s.get_message(read).unwrap().unwrap();
    assert!(old.summary.is_read && old.summary.starred && !old.summary.e2e && !old.summary.sender_verified);
    assert_eq!(old.raw, message(1, "m1", "leído").raw);
    assert_eq!(s.skip_reason(&[1; 32], "bad").unwrap(), Some(SkipReason::Undecryptable));
    assert_eq!(s.get_sync_cursor(&[1; 32]).unwrap().as_deref(), Some("4"));
    assert_eq!(s.count_sent(None).unwrap(), 1);
    assert_eq!(known(&s, 3, &["m3"]), ["m3"], "hidden mail is still known to sync");
    // The new columns and tables work on the migrated file.
    stored_id(s.insert_e2e_message(&message(1, "v1", "nuevo"), &meta(5, 1, true)).unwrap());
    s.add_e2e_pending(&pending(2, "p1"), 0).unwrap();
    let check = checking(&s, "c1", "comprobando", meta(6, 1, false), 0);
    s.close().unwrap();
    let again = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    assert_eq!(again.schema_version().unwrap(), schema::MIGRATIONS.len() as u32);
    assert_eq!(listed(&again).len(), 4);
    assert!(again.get_e2e_pending(&[2; 32], "p1").unwrap().is_some());
    assert!(is_checking(&again, check), "a sender check survives a restart");
}

#[test]
fn a_failed_v4_migration_leaves_the_v3_database_untouched() {
    let dir = TempDir::new().unwrap();
    v3_database_with_data(&dir);
    let broken = [
        schema::MIGRATIONS[0],
        schema::MIGRATIONS[1],
        schema::MIGRATIONS[2],
        "ALTER TABLE messages ADD COLUMN e2e INTEGER NOT NULL DEFAULT 0; ESTO NO ES SQL;",
    ];
    let err = LocalStore::open_with_migrations(&db_path(&dir), &KEY, &scope(), &broken).err();
    assert_eq!(err, Some(StoreError::Db));
    let s = LocalStore::open_with_migrations(&db_path(&dir), &KEY, &scope(), &schema::MIGRATIONS[..3]).unwrap();
    assert_eq!(s.schema_version().unwrap(), 3);
    assert!(s.conn().prepare("SELECT e2e FROM messages").is_err(), "the half migration must not remain");
    s.close().unwrap();
    let s = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    assert_eq!(s.schema_version().unwrap(), schema::MIGRATIONS.len() as u32);
    assert_eq!(listed(&s).len(), 2);
}

// --- Restored profile: mail from before the restore arrives read (L1) ---

fn is_read(s: &LocalStore, id: i64) -> bool {
    s.get_message(id).unwrap().unwrap().summary.is_read
}

fn at(addr: u8, server_id: &str, received_at: i64) -> NewMessage {
    NewMessage { received_at, ..message(addr, server_id, "hola") }
}

#[test]
fn only_a_restored_profile_knows_its_restore_moment() {
    let (_d, s) = fresh();
    assert_eq!(s.restored_at().unwrap(), None, "a created profile");
    s.mark_restored(1_800_000_030).unwrap();
    assert_eq!(s.restored_at().unwrap(), Some(1_800_000_000));
    s.set_meta(RESTORED_AT, b"garbage").unwrap();
    assert_eq!(s.restored_at().unwrap(), None, "a malformed mark counts as none");
}

#[test]
fn in_a_restored_profile_mail_from_before_the_restore_is_stored_read() {
    let (_d, s) = fresh();
    s.mark_restored(9_960).unwrap();
    let old = s.insert_message(&at(1, "old", 9_900)).unwrap().unwrap();
    let same = s.insert_message(&at(1, "same", 9_960)).unwrap().unwrap();
    let new = s.insert_message(&at(1, "new", 10_020)).unwrap().unwrap();
    assert_eq!((is_read(&s, old), is_read(&s, same), is_read(&s, new)), (true, false, false));
    // End-to-end mail, verified or still being checked, follows the same rule.
    let e2e_old = stored_id(s.insert_e2e_message(&at(1, "e-old", 5), &meta(9, 1, true)).unwrap());
    let e2e_new = stored_id(s.insert_e2e_message(&at(1, "e-new", 20_000), &meta(9, 2, true)).unwrap());
    let check = NewSenderCheck { plaintext: b"firmado", next_at: 0 };
    let checking_old = stored_id(s.insert_e2e_checking(&at(2, "c-old", 5), &meta(8, 3, false), check).unwrap());
    let checking_new = stored_id(s.insert_e2e_checking(&at(2, "c-new", 20_000), &meta(8, 4, false), check).unwrap());
    assert!(is_read(&s, e2e_old) && is_read(&s, checking_old));
    assert!(!is_read(&s, e2e_new) && !is_read(&s, checking_new));
    // The read mark stays the user's to change.
    s.set_flags(e2e_old, &MessageFlags { is_read: Some(false), ..MessageFlags::default() }).unwrap();
    assert!(!is_read(&s, e2e_old));
}

/// The server stamps mail rounded down to the minute: mail of the restore minute stays unread.
#[test]
fn mail_stamped_in_the_restore_minute_stays_unread() {
    let (_d, s) = fresh();
    // 2027-01-15 10:00:00 UTC; restored at 10:00:30.
    let ten = 1_800_007_200;
    s.mark_restored(ten + 30).unwrap();
    assert_eq!(s.restored_at().unwrap(), Some(ten), "stored rounded down to the minute");
    let same_minute = s.insert_message(&at(1, "same", ten)).unwrap().unwrap();
    let minute_before = s.insert_message(&at(1, "before", ten - 60)).unwrap().unwrap();
    assert!(!is_read(&s, same_minute));
    assert!(is_read(&s, minute_before));
}

#[test]
fn a_profile_that_was_not_restored_stores_all_mail_unread() {
    let (_d, s) = fresh();
    let old = s.insert_message(&at(1, "old", 1)).unwrap().unwrap();
    let e2e = stored_id(s.insert_e2e_message(&at(1, "e", 1), &meta(9, 1, true)).unwrap());
    assert!(!is_read(&s, old) && !is_read(&s, e2e));
}

// ---------- v13: which mail a mail answers ----------

fn in_reply_to_of(store: &LocalStore, id: i64) -> Option<[u8; 16]> {
    store.conn().query_row("SELECT in_reply_to FROM messages WHERE id = ?1", [id], |r| r.get(0)).unwrap()
}

#[test]
fn a_received_reply_keeps_the_id_it_answers_and_a_reply_to_it_may_name_it_from_the_same_address_only() {
    let (_dir, store) = fresh();
    let answer = E2eMeta { in_reply_to: Some([0x33; 16]), ..meta(9, 1, true) };
    let E2eInsert::Stored { id, .. } = store.insert_e2e_message(&message(1, "r", "Re: Hola"), &answer).unwrap() else {
        panic!("not stored");
    };
    assert_eq!(in_reply_to_of(&store, id), Some([0x33; 16]));
    assert_eq!(store.reply_link(id, &[1; 32]).unwrap(), Some(([9; 32], [1; 16])));
    assert_eq!(store.reply_link(id, &[2; 32]).unwrap(), None, "from another address of ours: nothing");
    assert_eq!(store.reply_link(id + 1, &[1; 32]).unwrap(), None, "no such mail");
    // SMTP mail is not end-to-end: nothing to name.
    let smtp = store.insert_message(&message(1, "smtp", "Hola")).unwrap().unwrap();
    assert_eq!(store.reply_link(smtp, &[1; 32]).unwrap(), None);
    // An abandoned address: hidden.
    store.abandon_address(&[1; 32], 5).unwrap();
    assert_eq!(store.reply_link(id, &[1; 32]).unwrap(), None);
}

#[test]
fn only_end_to_end_mail_can_answer_and_a_sent_mail_is_the_same_only_with_the_same_answered_id() {
    let (_dir, store) = fresh();
    let smtp = store.insert_message(&message(1, "smtp", "Hola")).unwrap().unwrap();
    let set = store.conn().execute("UPDATE messages SET in_reply_to = ?2 WHERE id = ?1", params![smtp, [1u8; 16]]);
    assert!(set.is_err(), "the CHECK refuses it");
    let sent = NewSentMessage {
        message_id: [5; 16],
        addr_key: [1; 32],
        from_addr: "a1@nightmail.local".into(),
        to_addr: "b@nightmail.local".into(),
        subject: "Re: Hola".into(),
        body: Zeroizing::new("cuerpo".into()),
        sent_at: 10,
        in_reply_to: Some([0x44; 16]),
    };
    let id = store.insert_sent(&sent).unwrap().id();
    assert_eq!(store.get_sent(id).unwrap().unwrap().summary.in_reply_to, Some([0x44; 16]));
    assert_eq!(store.insert_sent(&sent).unwrap(), crate::store::SentInsert::Existing(id));
    let other = NewSentMessage { in_reply_to: None, ..sent.clone() };
    assert_eq!(store.insert_sent(&other).err(), Some(StoreError::Conflict));
}

#[test]
fn migration_v13_keeps_mail_and_leaves_it_answering_nothing() {
    let dir = TempDir::new().unwrap();
    {
        let s = LocalStore::open_with_migrations(&db_path(&dir), &KEY, &scope(), &schema::MIGRATIONS[..12]).unwrap();
        assert_eq!(s.schema_version().unwrap(), 12);
        s.insert_address(&address(1)).unwrap();
        s.conn()
            .execute(
                "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status)
                 VALUES (?1, ?2, 'a1@x', 'b@x', 's', 'cuerpo', 10, 'sent')",
                params![[1u8; 16], [1u8; 32]],
            )
            .unwrap();
        // As a v12 app wrote it, without `in_reply_to`.
        s.conn()
            .execute(
                "INSERT INTO messages (addr_key, server_id, received_at, size_bucket, raw, e2e, sender_verified,
                   sender_addr_key, sender_message_id, sender_date)
                 VALUES (?1, 'r', 1, 4096, x'6869', 1, 1, ?2, ?3, 99)",
                params![[1u8; 32], [9u8; 32], [1u8; 16]],
            )
            .unwrap();
    }
    let s = LocalStore::open_with_migrations(&db_path(&dir), &KEY, &scope(), &schema::MIGRATIONS[..13]).unwrap();
    assert_eq!(s.schema_version().unwrap(), 13);
    let sent = s.list_sent(&Default::default()).unwrap();
    assert_eq!(sent.iter().map(|m| m.in_reply_to).collect::<Vec<_>>(), [None]);
    let id: i64 = s.conn().query_row("SELECT id FROM messages", [], |r| r.get(0)).unwrap();
    assert_eq!(in_reply_to_of(&s, id), None);
}
