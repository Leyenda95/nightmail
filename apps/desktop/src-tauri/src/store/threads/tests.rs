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

/// e2e `0x05`: each recipient of a sent mail is a correspondent of it.
#[test]
fn a_mail_to_several_joins_the_reply_of_any_of_them_and_what_it_answers() {
    let (_d, s) = fresh();
    let carol_wrote = receive(&s, A, CAROL, 0x11, None);
    let recipients = [BOB, CAROL].map(|b| crate::store::NewRecipient {
        address: format!("p{b:x}@nightmail.local"),
        addr_key: [b; 32],
        due_at: None,
        reply_hidden: false,
    });
    let to_both = NewSentMessage { to_addr: recipients[0].address.clone(), ..sent(A, 0x21, Some(0x11)) };
    let to_both = Mail::Sent(s.insert_sent_many(&to_both, &recipients).unwrap().id());
    assert_eq!(thread(&s, to_both), thread(&s, carol_wrote), "it answers Carol, its second recipient");
    let bob_answers = receive(&s, A, BOB, 0x12, Some(0x21));
    let carol_answers = receive(&s, A, CAROL, 0x13, Some(0x21));
    assert!([bob_answers, carol_answers].iter().all(|&m| thread(&s, m) == thread(&s, to_both)));
    // Someone not on its list answering it stays apart.
    let stranger = receive(&s, A, 0xdd, 0x14, Some(0x21));
    assert_ne!(thread(&s, stranger), thread(&s, to_both));
}

/// Mail `id` from `from` to our address `at` with the list `to` in its MIME (as `synthesize_mime` writes it).
fn receive_listed(s: &LocalStore, at: u8, from: u8, id: u8, answers: Option<u8>, to: &[u8]) -> Mail {
    let to: Vec<String> = to.iter().map(|b| format!("<a{b}@nightmail.local>")).collect();
    let raw = format!("From: <a{from}@nightmail.local>\r\nTo: {}\r\nSubject: x\r\n\r\nx", to.join(",\r\n "));
    let message = NewMessage { raw: raw.into_bytes(), ..new_message(at, &format!("r{at}-{id}")) };
    let stored = s.insert_e2e_message(&message, &meta(from, id, answers, None));
    let E2eInsert::Stored { id, .. } = stored.unwrap() else { panic!("not stored") };
    Mail::Received(id)
}

/// Bob answering Carol's mail to us both joins it, whichever arrives first.
#[test]
fn an_answer_from_someone_on_the_list_of_a_mail_to_several_joins_it_in_either_order() {
    let (_d, s) = fresh();
    let carol_wrote = receive_listed(&s, A, CAROL, 0x31, None, &[A, BOB]);
    let bob_answers = receive_listed(&s, A, BOB, 0x41, Some(0x31), &[CAROL, A]);
    assert_eq!(thread(&s, bob_answers), thread(&s, carol_wrote));

    let bob_first = receive_listed(&s, A, BOB, 0x42, Some(0x32), &[CAROL, A]);
    let carol_later = receive_listed(&s, A, CAROL, 0x32, None, &[A, BOB]);
    assert_eq!(thread(&s, bob_first), thread(&s, carol_later));
    assert_ne!(thread(&s, bob_first), thread(&s, carol_wrote));
}

#[test]
fn an_answer_from_someone_not_on_the_list_or_at_another_address_stays_apart() {
    let (_d, s) = fresh();
    let carol_wrote = receive_listed(&s, A, CAROL, 0x51, None, &[A]);
    let bob_answers = receive_listed(&s, A, BOB, 0x61, Some(0x51), &[CAROL, A]);
    assert_ne!(thread(&s, bob_answers), thread(&s, carol_wrote), "Bob was not on Carol's list");
    let to_a2 = receive_listed(&s, A2, CAROL, 0x52, None, &[A2, BOB]);
    let bob_to_a = receive_listed(&s, A, BOB, 0x62, Some(0x52), &[CAROL, A]);
    assert_ne!(thread(&s, bob_to_a), thread(&s, to_a2), "never across two addresses of ours");
    // An unverified sender links nothing.
    let listed = receive_listed(&s, A, CAROL, 0x53, None, &[A, BOB]);
    let raw = format!("From: <a{BOB}@nightmail.local>\r\nTo: <a{A}@nightmail.local>\r\n\r\nx");
    let message = NewMessage { raw: raw.into_bytes(), ..new_message(A, "forged") };
    let forged = meta(BOB, 0x63, Some(0x53), Some(SenderProblem::KeyMismatch));
    let E2eInsert::Stored { id, .. } = s.insert_e2e_message(&message, &forged).unwrap() else { panic!() };
    assert_ne!(thread(&s, Mail::Received(id)), thread(&s, listed));
}
