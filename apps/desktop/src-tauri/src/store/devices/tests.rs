//! The profile channel's state in tables (migration v32): what v20 kept as one JSON document comes over piece by
//! piece, a state read back is the one kept, and only what changed is written.

use std::path::PathBuf;

use tempfile::TempDir;
use zeroize::Zeroizing;

use super::*;
use crate::store::{Address, SlotKind, StoreScope, schema};

const KEY: [u8; 32] = [7; 32];
/// The state of an installation of three, as v20 kept it (`mail::devices` before v32, after a few rounds), with
/// a message held back, acknowledgements, days read to their end and one that may come back added by hand.
const V31_STATE: &str = include_str!("v31_state.json");

fn scope() -> StoreScope {
    StoreScope { network: "devnet".into(), contract: "c1".into() }
}

fn db_path(dir: &TempDir) -> PathBuf {
    dir.path().join("sub").join("nightmail.db")
}

fn bytes(value: &serde_json::Value) -> Vec<u8> {
    value.as_array().unwrap().iter().map(|b| u8::try_from(b.as_u64().unwrap()).unwrap()).collect()
}

fn id16(value: &serde_json::Value) -> [u8; 16] {
    bytes(value).try_into().unwrap()
}

#[test]
fn the_state_of_v20_comes_over_to_its_tables_and_v34_starts_the_channel_anew() {
    let dir = TempDir::new().unwrap();
    let mut json: serde_json::Value = serde_json::from_str(V31_STATE).unwrap();
    // A read mark of a mailbox of ours whose key begins like an archiving (`af`), and one of a mailbox not ours.
    let ours = [0xaf; 32];
    let (lamport, sender) = (1_797_631_000_000_u64, [9u8; 16]);
    let marks = json["marks"].as_object_mut().unwrap();
    marks.insert(format!("{}9", hex::encode(ours)), serde_json::json!([lamport, sender, 1_797_631_000]));
    marks.insert(format!("{}10", hex::encode([0xaf; 32])), serde_json::json!([lamport, sender, 1_797_631_000]));
    {
        let s = LocalStore::open_with_migrations(&db_path(&dir), &KEY, &scope(), &schema::MIGRATIONS[..31]).unwrap();
        let own = Address {
            addr_key: ours,
            kind: SlotKind::Alias,
            n: 0,
            j: 1,
            display: "a@nightmail.local".into(),
            name: None,
            created_at: 1,
        };
        s.insert_address(&own).unwrap();
        s.conn().execute("INSERT INTO device_sync (id, state) VALUES (1, ?1)", [json.to_string().as_bytes()]).unwrap();
        s.conn().execute("INSERT INTO device_queue (event) VALUES (x'0101')", []).unwrap();
    }
    let s = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    assert_eq!(s.schema_version().unwrap() as usize, schema::MIGRATIONS.len());
    // v34: an installation signs with a key of its own and its id follows from it. The state of before is not carried
    // over (this installation starts as a new one); the sent mails already told, the marks and the queue stay.
    assert!(s.device_state().unwrap().is_none());
    assert_eq!(s.device_overview().unwrap(), DeviceOverview::default());
    for table in ["device_log", "device_pending", "device_outgoing", "device_acks", "device_heard", "device_ghosts", "device_signed_out", "device_days"] {
        let rows: i64 = s.conn().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0, "{table}");
    }
    let told: i64 = s.conn().query_row("SELECT COUNT(*) FROM device_announced", [], |r| r.get(0)).unwrap();
    assert_eq!(usize::try_from(told).unwrap(), json["announced"].as_array().unwrap().len());

    // The marks, each of its kind: an older one is not taken, one as new is.
    let older = |addr: &[u8; 32], sid: &str, kind| s.device_mark_newer(addr, sid, kind, (1, &[0; 16]), 0).unwrap();
    let count: i64 = s.conn().query_row("SELECT COUNT(*) FROM device_marks", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 6);
    let (read, flagged) = ([0xa1; 32], "06a2a3b405f9e6608ff0e817415e8984");
    for kind in [MarkKind::Read, MarkKind::Starred, MarkKind::Archived] {
        assert!(!older(&read, flagged, kind), "{kind:?}");
    }
    assert!(!older(&read, "7034f954b26b762506ec57e7ec8d9592", MarkKind::Read));
    assert!(!older(&ours, "9", MarkKind::Read), "ours: a read mark");
    assert!(!older(&[0xaf; 32], "10", MarkKind::Read), "the same key, read the same way");
    assert!(s.device_mark_newer(&ours, "9", MarkKind::Read, (lamport, &sender), 5).unwrap(), "as new: taken");
    // What was queued stays.
    assert_eq!(s.device_queue(10).unwrap().len(), 1);
}

#[test]
fn a_database_without_a_state_migrates_to_none() {
    let dir = TempDir::new().unwrap();
    drop(LocalStore::open_with_migrations(&db_path(&dir), &KEY, &scope(), &schema::MIGRATIONS[..31]).unwrap());
    let s = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    assert!(s.device_state().unwrap().is_none());
    assert_eq!(s.device_overview().unwrap(), DeviceOverview::default());
}

fn sample() -> DeviceState {
    let entry = |b: u8, hint| sds::LogEntry { id: [b; 16], sender: [b; 16], lamport: 1000 + u64::from(b), hint, at: 50 };
    let out = |b: u8| sds::Outgoing {
        id: [b; 16],
        bytes: Zeroizing::new(vec![b; 40]),
        created_at: 10,
        published_at: None,
        acked_by: vec![[2; 16]],
        bloom_hits: vec![([2; 16], 1), ([3; 16], 1)],
    };
    DeviceState {
        sds: sds::Saved {
            key: Zeroizing::new([1; 32]),
            lamport: 1_797_631_000_000,
            owes_ack: true,
            log: vec![entry(4, Some(Hint { day: 7, index: 1 })), entry(5, None)],
            pending: vec![sds::Pending { id: [6; 16], bytes: Zeroizing::new(vec![6; 30]), first_seen: 9, hint: None }],
            outgoing: vec![out(7), out(8)],
            peers: vec![sds::Peer { id: [2; 16], last_seen: 70 }],
        },
        lane: 3,
        sent_since: 11,
        hello_at: 12,
        wrote_at: 13,
        peers: vec![([2; 16], DevicePeer { lane: 4, last_seen: 70, name: "Portátil".into() })],
        ghosts: vec![([3; 16], 900)],
        signed_off: vec![([12; 16], 950)],
        days: vec![DeviceDay { day: 7, next: 2, clean: None }, DeviceDay { day: 8, next: 0, clean: Some(77) }],
        announced: vec![[9; 16], [10; 16]],
    }
}

#[test]
fn a_state_kept_is_read_back_and_only_what_changed_is_written() {
    let dir = TempDir::new().unwrap();
    let s = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    let first = sample();
    s.save_device_state(None, &first, None, None).unwrap();
    assert!(s.device_state().unwrap() == Some(first.clone()));
    let seen = s.device_overview().unwrap();
    assert_eq!((seen.lane, seen.wrote_at, seen.peers.len(), seen.ghosts), (3, 13, 1, 1));

    // Nothing changed: nothing written.
    let before = s.conn().total_changes();
    s.save_device_state(Some(&first), &first, None, None).unwrap();
    assert_eq!(s.conn().total_changes(), before);

    // A round: a message delivered, one of ours acknowledged and gone, a hit more, a box read, one told.
    let mut next = first.clone();
    next.sds.log.push(sds::LogEntry { id: [11; 16], sender: [2; 16], lamport: 2000, hint: None, at: 60 });
    next.sds.log.remove(0);
    next.sds.outgoing.remove(0);
    next.sds.outgoing[0].bloom_hits[1].1 = 2;
    next.sds.outgoing[0].acked_by.push([3; 16]);
    next.sds.pending.clear();
    next.days[0].next = 3;
    next.announced.remove(0);
    next.announced.push([12; 16]);
    next.ghosts.clear();
    next.wrote_at = 14;
    let before = s.conn().total_changes();
    s.save_device_state(Some(&first), &next, None, None).unwrap();
    // Head, 2 log rows, 1 message held back, 1 of ours with its 3 acknowledgements (gone with it), 1 acknowledgement
    // changed, 1 day, 2 told, 1 ghost.
    let written = s.conn().total_changes() - before;
    assert!(written <= 16, "{written} rows written");
    assert!(s.device_state().unwrap() == Some(next.clone()));
    let acks: i64 = s.conn().query_row("SELECT COUNT(*) FROM device_acks", [], |r| r.get(0)).unwrap();
    assert_eq!(acks, 2, "those of the message gone, gone with it");
}

#[test]
fn the_marks_are_taken_by_their_clock_and_forgotten_with_the_queue_when_old() {
    let dir = TempDir::new().unwrap();
    let s = LocalStore::open(&db_path(&dir), &KEY, &scope()).unwrap();
    let (addr, a, b) = ([1; 32], [2; 16], [3; 16]);
    assert!(s.device_mark_newer(&addr, "x", MarkKind::Read, (10, &a), 100).unwrap());
    assert!(!s.device_mark_newer(&addr, "x", MarkKind::Read, (9, &b), 100).unwrap(), "older");
    assert!(s.device_mark_newer(&addr, "x", MarkKind::Read, (10, &b), 100).unwrap(), "same clock, higher sender");
    assert!(s.device_mark_newer(&addr, "x", MarkKind::Read, (10, &b), 100).unwrap(), "the same one again");
    assert!(s.device_mark_newer(&addr, "x", MarkKind::Starred, (1, &a), 100).unwrap(), "each kind on its own");
    s.device_marks_own(&[(addr, "x".into(), MarkKind::Read)], (5, &[1; 16]), 200).unwrap();
    assert!(s.device_mark_newer(&addr, "x", MarkKind::Read, (6, &a), 200).unwrap(), "ours replaced it, whatever its clock");
    s.queue_device_events(&[Zeroizing::new(vec![1, 1]), Zeroizing::new(vec![1, 2])]).unwrap();
    let taken = s.device_queue(1).unwrap()[0].0;
    s.save_device_state(None, &sample(), Some(taken), Some(150)).unwrap();
    assert_eq!(s.device_queue(10).unwrap().len(), 1);
    let left: Vec<u8> = s.conn().query_row("SELECT group_concat(kind) FROM device_marks", [], |r| r.get::<_, String>(0)).unwrap().into_bytes();
    assert_eq!(left, b"0", "the star, taken at 100, forgotten");
}
