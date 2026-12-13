//! Several recipients of a sent message (v14, e2e `0x05`): each with its own delivery, the message's state what they
//! add up to.

use rusqlite::params;
use tempfile::TempDir;
use zeroize::Zeroizing;

use super::*;
use crate::store::{SlotKind, StoreScope, schema};

const KEY: [u8; 32] = [7; 32];
/// The key an envelope was sealed to, where it does not matter (the first recipient's is already stored).
const SEALED_TO: [u8; 32] = [0xee; 32];
const A: u8 = 1;

fn scope() -> StoreScope {
    StoreScope { network: "devnet".into(), contract: "c1".into() }
}

fn address(b: u8) -> crate::store::Address {
    crate::store::Address {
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
    (dir, store)
}

fn recipient(b: u8, due_at: Option<i64>) -> NewRecipient {
    NewRecipient { address: format!("p{b:x}@nightmail.local"), addr_key: [b; 32], due_at, reply_hidden: false }
}

fn message(id: u8, first: &NewRecipient) -> NewSentMessage {
    NewSentMessage {
        message_id: [id; 16],
        addr_key: [A; 32],
        from_addr: "a1@nightmail.local".into(),
        to_addr: first.address.clone(),
        subject: "Hola".into(),
        body: Zeroizing::new("x".into()),
        sent_at: 10,
        in_reply_to: None,
    }
}

/// Three recipients: the first goes now, the others at 50 and 70.
fn three(s: &LocalStore) -> i64 {
    let list = [recipient(0xb0, None), recipient(0xc0, Some(50)), recipient(0xd0, Some(70))];
    s.insert_sent_many(&message(1, &list[0]), &list).unwrap().id()
}

fn states(s: &LocalStore, id: i64) -> Vec<SentState> {
    s.sent_recipients(id).unwrap().iter().map(|r| r.state).collect()
}

fn state(s: &LocalStore, id: i64) -> SentState {
    s.get_sent(id).unwrap().unwrap().summary.state
}

fn copies(s: &LocalStore, id: i64) -> i64 {
    s.conn().query_row("SELECT count(*) FROM sent_copies WHERE sent_id = ?1", [id], |r| r.get(0)).unwrap()
}

#[test]
fn the_list_is_kept_in_order_with_each_moment() {
    let (_d, s) = fresh();
    let id = three(&s);
    let list = s.sent_recipients(id).unwrap();
    let seen: Vec<_> = list.iter().map(|r| (r.position, r.address.as_str(), r.addr_key, r.due_at)).collect();
    assert_eq!(
        seen,
        [
            (0, "pb0@nightmail.local", Some([0xb0; 32]), None),
            (1, "pc0@nightmail.local", Some([0xc0; 32]), Some(50)),
            (2, "pd0@nightmail.local", Some([0xd0; 32]), Some(70)),
        ]
    );
    assert_eq!(states(&s, id), [SentState::Queued; 3]);
    let summary = s.get_sent(id).unwrap().unwrap().summary;
    assert_eq!((summary.to_addr.as_str(), summary.state), ("pb0@nightmail.local", SentState::Queued));
    // The same message again is found, and its list left as it is.
    let list = [recipient(0xb0, None)];
    assert_eq!(s.insert_sent_many(&message(1, &list[0]), &list).unwrap(), SentInsert::Existing(id));
    assert_eq!(s.sent_recipients(id).unwrap().len(), 3);
}

#[test]
fn a_bad_list_stores_nothing() {
    let (_d, s) = fresh();
    let b = recipient(0xb0, None);
    let refused = |list: &[NewRecipient], first: &NewRecipient| s.insert_sent_many(&message(2, first), list).err();
    assert_eq!(refused(&[], &b), Some(StoreError::OutOfRange));
    assert_eq!(refused(&[recipient(0xc0, None)], &b), Some(StoreError::OutOfRange), "the first is not `to_addr`");
    let eleven: Vec<_> = (0..11).map(|i| recipient(0xb0 + i, None)).collect();
    assert_eq!(refused(&eleven, &eleven[0]), Some(StoreError::OutOfRange));
    assert_eq!(refused(&[b.clone(), recipient(0xc0, None), b.clone()], &b), Some(StoreError::Conflict));
    let long = NewRecipient { address: "x".repeat(256), ..recipient(0xc0, None) };
    assert_eq!(refused(&[b.clone(), long], &b), Some(StoreError::OutOfRange));
    assert_eq!(s.count_sent(None).unwrap(), 0);
    let rows: i64 = s.conn().query_row("SELECT count(*) FROM sent_recipients", [], |r| r.get(0)).unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn the_message_is_sent_once_every_recipient_is_and_its_copy_queued_at_the_first() {
    let (_d, s) = fresh();
    let id = three(&s);
    s.recipient_delivered(id, 0, &SEALED_TO, 20, 500).unwrap();
    assert_eq!(states(&s, id), [SentState::Sent, SentState::Queued, SentState::Queued]);
    assert_eq!((state(&s, id), copies(&s, id)), (SentState::Queued, 1), "the copy goes once one has it");
    s.recipient_delivered(id, 2, &SEALED_TO, 21, 600).unwrap();
    assert_eq!(state(&s, id), SentState::Queued);
    s.recipient_delivered(id, 1, &SEALED_TO, 22, 700).unwrap();
    assert_eq!(state(&s, id), SentState::Sent);
    let due: i64 = s.conn().query_row("SELECT due_at FROM sent_copies WHERE sent_id = ?1", [id], |r| r.get(0)).unwrap();
    assert_eq!((copies(&s, id), due), (1, 500), "one copy, at the first moment drawn");
    // Delivered twice: `sent` has no way out, and nothing changes.
    s.recipient_delivered(id, 1, &SEALED_TO, 23, 800).unwrap();
    assert_eq!(s.set_recipient_state(id, 1, SentState::Queued).err(), Some(StoreError::InvalidTransition));
    assert_eq!(s.set_recipient_state(id, 3, SentState::Sent).err(), Some(StoreError::NotFound));
}

#[test]
fn a_failure_shows_until_retried_and_a_retry_touches_only_who_did_not_get_it() {
    let (_d, s) = fresh();
    let id = three(&s);
    s.recipient_delivered(id, 0, &SEALED_TO, 20, 500).unwrap();
    s.set_recipient_state(id, 2, SentState::Failed(SendFailure::MailboxFull)).unwrap();
    // One still waits: the message too.
    assert_eq!(state(&s, id), SentState::Queued);
    s.set_recipient_state(id, 1, SentState::Failed(SendFailure::Network)).unwrap();
    assert_eq!(state(&s, id), SentState::Failed(SendFailure::Network), "the first that failed, by position");
    let waiting = s.sent_recipients(id).unwrap();
    assert!(waiting.iter().all(|r| r.due_at.is_none()), "a failed one waits for no moment");
    // A retry of the whole message: those that failed are queued again, the one that got it stays `sent`.
    s.set_sent_state(id, SentState::Queued).unwrap();
    assert_eq!(states(&s, id), [SentState::Sent, SentState::Queued, SentState::Queued]);
    s.set_sent_state(id, SentState::Sent).unwrap();
    assert_eq!((states(&s, id), state(&s, id)), (vec![SentState::Sent; 3], SentState::Sent));
}

#[test]
fn the_moments_come_in_order_and_never_for_a_hidden_message() {
    let (_d, s) = fresh();
    let id = three(&s);
    assert_eq!(s.next_delivery_due().unwrap(), Some(50));
    assert_eq!(s.due_deliveries(49).unwrap(), []);
    let due = |now| s.due_deliveries(now).unwrap().iter().map(|d| (d.sent_id, d.position, d.due_at)).collect::<Vec<_>>();
    assert_eq!(due(100), [(id, 1, 50), (id, 2, 70)]);
    s.set_recipient_due(id, 1, 90).unwrap();
    assert_eq!(due(100), [(id, 2, 70), (id, 1, 90)]);
    // A recipient that has no moment gets none.
    s.set_recipient_due(id, 0, 10).unwrap();
    assert_eq!(due(100).len(), 2);
    s.set_recipient_state(id, 2, SentState::Failed(SendFailure::Network)).unwrap();
    assert_eq!(due(100), [(id, 1, 90)]);
    s.abandon_address(&[A; 32], 5).unwrap();
    assert_eq!((due(100), s.next_delivery_due().unwrap()), (vec![], None));
    assert_eq!(s.sent_recipients(id).unwrap(), []);
}

#[test]
fn a_message_to_one_keeps_working_as_before() {
    let (_d, s) = fresh();
    let b = recipient(0xb0, None);
    let id = s.insert_sent(&message(3, &b)).unwrap().id();
    let list = s.sent_recipients(id).unwrap();
    assert_eq!(list.iter().map(|r| (r.address.as_str(), r.addr_key)).collect::<Vec<_>>(), [("pb0@nightmail.local", None)]);
    s.mark_sent_with_batch_copy(id, &[0xb0; 32], 20, 500).unwrap();
    let list = s.sent_recipients(id).unwrap();
    assert_eq!((list[0].addr_key, list[0].state), (Some([0xb0; 32]), SentState::Sent), "the key follows the message's");
    assert_eq!(state(&s, id), SentState::Sent);
}

#[test]
fn a_retried_message_stored_without_its_recipients_key_gets_it_when_delivered() {
    let (_d, s) = fresh();
    // As a message that failed before v12: no key for its recipient.
    let b = recipient(0xb0, None);
    let id = s.insert_sent(&message(4, &b)).unwrap().id();
    s.set_recipient_state(id, 0, SentState::Failed(SendFailure::Network)).unwrap();
    s.set_recipient_state(id, 0, SentState::Queued).unwrap();
    s.recipient_delivered(id, 0, &[0xb0; 32], 20, 500).unwrap();
    let list = s.sent_recipients(id).unwrap();
    assert_eq!((list[0].addr_key, list[0].state), (Some([0xb0; 32]), SentState::Sent));
    assert_eq!((state(&s, id), copies(&s, id)), (SentState::Sent, 1), "sent, and its copy queued");
}

#[test]
fn deleting_a_message_one_recipient_got_leaves_its_tombstone_though_another_failed() {
    let (_d, s) = fresh();
    let id = three(&s);
    s.recipient_delivered(id, 0, &SEALED_TO, 20, 500).unwrap();
    s.set_recipient_state(id, 1, SentState::Failed(SendFailure::MailboxFull)).unwrap();
    assert_eq!(state(&s, id), SentState::Queued, "one still waits for its moment");
    s.delete_sent_with(id, 30, 600).unwrap();
    assert!(s.is_deleted_sent(&[1; 16]).unwrap(), "its copy is on the server: restoring must not bring it back");
}

#[test]
fn migration_v14_gives_every_older_message_its_one_recipient() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("db");
    {
        let s = LocalStore::open_with_migrations(&path, &KEY, &scope(), &schema::MIGRATIONS[..13]).unwrap();
        s.insert_address(&address(A)).unwrap();
        let c = s.conn();
        c.execute(
            "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status,
               to_addr_key) VALUES (?1, ?2, 'a1@x', 'b@x', 's', 'cuerpo', 10, 'sent', ?3)",
            params![[1u8; 16], [A; 32], [0xb0u8; 32]],
        )
        .unwrap();
        c.execute(
            "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status,
               failure) VALUES (?1, ?2, 'a1@x', 'c@x', 's', 'cuerpo', 11, 'failed', 'network')",
            params![[2u8; 16], [A; 32]],
        )
        .unwrap();
    }
    let s = LocalStore::open(&path, &KEY, &scope()).unwrap();
    assert_eq!(s.schema_version().unwrap() as usize, schema::MIGRATIONS.len(), "v14 and what came after it");
    let sent = s.list_sent(&SentFilter::default()).unwrap();
    let lists: Vec<_> = sent
        .iter()
        .map(|m| {
            let list = s.sent_recipients(m.id).unwrap();
            assert_eq!(list.len(), 1);
            (list[0].address.clone(), list[0].addr_key, list[0].state, m.state)
        })
        .collect();
    assert_eq!(
        lists,
        [
            ("c@x".into(), None, SentState::Failed(SendFailure::Network), SentState::Failed(SendFailure::Network)),
            ("b@x".into(), Some([0xb0; 32]), SentState::Sent, SentState::Sent),
        ]
    );
    // An older message still retries as one recipient.
    let failed = sent[0].id;
    s.set_sent_state(failed, SentState::Queued).unwrap();
    assert_eq!(states(&s, failed), [SentState::Queued]);
}
