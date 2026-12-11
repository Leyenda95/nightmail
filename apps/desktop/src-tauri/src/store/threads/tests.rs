//! Conversations: who joins whom, and who never does.

use tempfile::TempDir;
use zeroize::Zeroizing;

use super::*;
use crate::mail::e2e::SenderProblem;
use crate::store::{
    Address, E2eInsert, E2eMeta, LocalStore, NewMessage, NewSenderCheck, NewSentMessage, ParsedFields,
    SenderCheckSettled, SlotKind, StoreScope, schema,
};

const KEY: [u8; 32] = [7; 32];
/// Our addresses.
const A: u8 = 1;
const A2: u8 = 2;
/// Correspondents.
const BOB: u8 = 0xb0;
const CAROL: u8 = 0xca;

fn scope() -> StoreScope {
    StoreScope { network: "devnet".into(), contract: "c1".into() }
}

fn address(b: u8) -> Address {
    Address {
        addr_key: [b; 32],
        kind: SlotKind::Alias,
        n: 0,
        j: u32::from(b),
        display: format!("a{b}@nightmail.local"),
        name: None,
        created_at: 100,
    }
}

fn fresh() -> (TempDir, LocalStore) {
    let dir = TempDir::new().unwrap();
    let store = LocalStore::open(&dir.path().join("db"), &KEY, &scope()).unwrap();
    store.insert_address(&address(A)).unwrap();
    store.insert_address(&address(A2)).unwrap();
    (dir, store)
}

fn new_message(at: u8, server_id: &str) -> NewMessage {
    NewMessage {
        addr_key: [at; 32],
        server_id: server_id.into(),
        received_at: 7200,
        size_bucket: 4096,
        raw: b"Subject: x\r\n\r\nx".to_vec(),
        parsed: ParsedFields::default(),
    }
}

fn meta(from: u8, id: u8, answers: Option<u8>, problem: Option<SenderProblem>) -> E2eMeta {
    E2eMeta {
        sender_addr_key: [from; 32],
        sender_message_id: [id; 16],
        sender_date: 99,
        sender_problem: problem,
        in_reply_to: answers.map(|a| [a; 16]),
    }
}

/// Mail `id` from `from` to our address `at`, answering `answers`, its sender checked out.
fn receive(s: &LocalStore, at: u8, from: u8, id: u8, answers: Option<u8>) -> Mail {
    let stored = s.insert_e2e_message(&new_message(at, &format!("r{at}-{id}")), &meta(from, id, answers, None));
    let E2eInsert::Stored { id, .. } = stored.unwrap() else { panic!("not stored") };
    Mail::Received(id)
}

fn sent(from: u8, id: u8, answers: Option<u8>) -> NewSentMessage {
    NewSentMessage {
        message_id: [id; 16],
        addr_key: [from; 32],
        from_addr: format!("a{from}@nightmail.local"),
        to_addr: "otro@nightmail.local".into(),
        subject: "Re: x".into(),
        body: Zeroizing::new("x".into()),
        sent_at: 10,
        in_reply_to: answers.map(|a| [a; 16]),
    }
}

/// Mail `id` sent from our address `from` to `to`, answering `answers`.
fn send(s: &LocalStore, from: u8, to: u8, id: u8, answers: Option<u8>) -> Mail {
    Mail::Sent(s.insert_sent_to(&sent(from, id, answers), Some(&[to; 32])).unwrap().id())
}

fn thread(s: &LocalStore, mail: Mail) -> i64 {
    let (table, id) = match mail {
        Mail::Received(id) => ("messages", id),
        Mail::Sent(id) => ("sent_messages", id),
    };
    s.conn().query_row(&format!("SELECT thread_id FROM {table} WHERE id = ?1"), [id], |r| r.get(0)).unwrap()
}

#[test]
fn a_conversation_back_and_forth_is_one_thread_and_another_one_is_not() {
    let (_d, s) = fresh();
    let r1 = receive(&s, A, BOB, 0x11, None);
    let s1 = send(&s, A, BOB, 0x21, Some(0x11));
    let r2 = receive(&s, A, BOB, 0x12, Some(0x21));
    // Bob writing again on his own last mail, and us on our own.
    let r3 = receive(&s, A, BOB, 0x13, Some(0x12));
    let s2 = send(&s, A, BOB, 0x22, Some(0x21));
    let t = thread(&s, r1);
    assert!([s1, r2, r3, s2].iter().all(|&m| thread(&s, m) == t));
    let other = receive(&s, A, BOB, 0x14, None);
    assert_ne!(thread(&s, other), t, "a new mail that answers nothing starts its own");
}

#[test]
fn mail_that_arrives_before_the_one_it_answers_joins_when_that_one_comes() {
    let (_d, s) = fresh();
    let r1 = receive(&s, A, BOB, 0x11, None);
    let r3 = receive(&s, A, BOB, 0x13, Some(0x12));
    let r4 = receive(&s, A, BOB, 0x14, Some(0x13));
    assert_ne!(thread(&s, r1), thread(&s, r3));
    assert_eq!(thread(&s, r3), thread(&s, r4));
    let r2 = receive(&s, A, BOB, 0x12, Some(0x11));
    let t = thread(&s, r1);
    assert!([r2, r3, r4].iter().all(|&m| thread(&s, m) == t), "the two halves are one now");
}

#[test]
fn a_thread_never_joins_two_addresses_of_ours_nor_two_correspondents() {
    let (_d, s) = fresh();
    let r1 = receive(&s, A, BOB, 0x11, None);
    let s1 = send(&s, A, BOB, 0x21, Some(0x11));
    // Bob answers our mail from A, but at our other address: not one conversation.
    let elsewhere = receive(&s, A2, BOB, 0x12, Some(0x21));
    // Carol claims to answer our mail to Bob (she learnt its id): not her conversation.
    let carol = receive(&s, A, CAROL, 0x31, Some(0x21));
    // We answer Bob's mail but to Carol: the id is Bob's, the conversation is not.
    let to_carol = send(&s, A, CAROL, 0x41, Some(0x11));
    let t = thread(&s, r1);
    assert_eq!(thread(&s, s1), t);
    for (mail, why) in [(elsewhere, "another address of ours"), (carol, "another sender"), (to_carol, "to another")] {
        assert_ne!(thread(&s, mail), t, "{why}");
    }
}

#[test]
fn a_sender_not_checked_yet_joins_only_once_it_checks_out() {
    let (_d, s) = fresh();
    let r1 = receive(&s, A, BOB, 0x11, None);
    let pending = meta(BOB, 0x12, Some(0x11), Some(SenderProblem::SenderNotFound));
    let check = NewSenderCheck { plaintext: b"firmado", next_at: 0 };
    let E2eInsert::Stored { id, .. } = s.insert_e2e_checking(&new_message(A, "r2"), &pending, check).unwrap() else {
        panic!("not stored")
    };
    let r2 = Mail::Received(id);
    assert_ne!(thread(&s, r2), thread(&s, r1), "a sender not checked out stays apart");
    let settled = s.settle_sender_check(id, b"firmado", None).unwrap();
    assert!(matches!(settled, SenderCheckSettled::Verified { .. }));
    assert_eq!(thread(&s, r2), thread(&s, r1));
}

#[test]
fn a_sent_mail_joins_once_its_recipient_is_known_and_smtp_mail_stays_on_its_own() {
    let (_d, s) = fresh();
    let r1 = receive(&s, A, BOB, 0x11, None);
    // Saved before its recipient was known (a retry of mail queued by an older version).
    let id = s.insert_sent(&sent(A, 0x21, Some(0x11))).unwrap().id();
    assert_ne!(thread(&s, Mail::Sent(id)), thread(&s, r1));
    s.mark_sent_with_copy(id, &[BOB; 32], 1, 2).unwrap();
    assert_eq!(thread(&s, Mail::Sent(id)), thread(&s, r1));
    let smtp = s.insert_message(&new_message(A, "smtp")).unwrap().unwrap();
    let smtp = Mail::Received(smtp);
    assert_ne!(thread(&s, smtp), thread(&s, r1));
}

#[test]
fn migration_v13_gives_each_older_mail_a_thread_of_its_own_and_new_ones_follow() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("db");
    {
        let s = LocalStore::open_with_migrations(&path, &KEY, &scope(), &schema::MIGRATIONS[..12]).unwrap();
        s.insert_address(&address(A)).unwrap();
        let c = s.conn();
        for server_id in ["m1", "m2"] {
            c.execute(
                "INSERT INTO messages (addr_key, server_id, received_at, size_bucket, raw)
                 VALUES (?1, ?2, 1, 4096, x'68')",
                rusqlite::params![[A; 32], server_id],
            )
            .unwrap();
        }
        c.execute(
            "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status)
             VALUES (?1, ?2, 'a1@x', 'b@x', 's', 'cuerpo', 10, 'sent')",
            rusqlite::params![[1u8; 16], [A; 32]],
        )
        .unwrap();
    }
    let s = LocalStore::open(&path, &KEY, &scope()).unwrap();
    let all = |sql: &str| -> Vec<i64> {
        let c = s.conn();
        let mut stmt = c.prepare(sql).unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    };
    let mut threads = all("SELECT thread_id FROM messages UNION ALL SELECT thread_id FROM sent_messages");
    assert_eq!(threads.len(), 3);
    threads.sort_unstable();
    threads.dedup();
    assert_eq!(threads.len(), 3, "each on its own");
    let new = receive(&s, A, BOB, 0x11, None);
    assert!(threads.iter().all(|&t| t < thread(&s, new)), "a new mail gets a thread never used");
    let new_sent = send(&s, A, BOB, 0x21, None);
    assert!(thread(&s, new_sent) > thread(&s, new));
}

#[test]
fn the_conversation_of_a_message_holds_its_received_and_sent_mail_in_order_and_not_the_deleted() {
    let (_d, s) = fresh();
    let Mail::Received(r1) = receive(&s, A, BOB, 0x11, None) else { unreachable!() };
    let Mail::Sent(s1) = send(&s, A, BOB, 0x21, Some(0x11)) else { unreachable!() };
    let Mail::Received(r2) = receive(&s, A, BOB, 0x12, Some(0x21)) else { unreachable!() };
    let Mail::Received(gone) = receive(&s, A, BOB, 0x13, Some(0x12)) else { unreachable!() };
    receive(&s, A, BOB, 0x14, None);
    s.set_flags(gone, &crate::store::MessageFlags { deleted: Some(true), ..Default::default() }).unwrap();
    let (thread, received) = s.messages_in_thread_of(r2).unwrap().unwrap();
    assert_eq!(received.iter().map(|m| m.id).collect::<Vec<_>>(), [r1, r2]);
    assert!(received.iter().all(|m| m.thread_id == thread));
    assert_eq!(s.sent_in_thread(thread).unwrap().iter().map(|m| m.id).collect::<Vec<_>>(), [s1]);
    assert_eq!(s.messages_in_thread_of(9999).unwrap(), None);
    s.abandon_address(&[A; 32], 5).unwrap();
    assert_eq!(s.messages_in_thread_of(r1).unwrap(), None, "an abandoned address: hidden whole");
}
