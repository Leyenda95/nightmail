//! The server's drawer through sync: kept like any mail, confirmed only once stored, cut at every point, damaged.

use super::tests::{Fixture, QUICK, fixture};
use super::*;
use crate::mail::inbox::tests::NoRegistry;
use crate::mail::parser::tests::plain;
use crate::store::MessageFilter;

/// An app session on the fixture's store, that knows this of the profile's other devices.
fn session(f: &Fixture, alone: Option<bool>) -> MailSync {
    f.store.set_holding_enabled(true).unwrap();
    f.sync_for(&f.server.base, QUICK).with_holding(sole(alone))
}

/// What the profile's own channel would say: this is the only device (everything held may go), there are others that
/// have said nothing (only the week counts, and it is not over), or it cannot be known now.
pub(super) fn sole(alone: Option<bool>) -> Holding {
    let rule = alone.map(|alone| DeleteRule { everyone: alone.then(Vec::new), before: i64::MIN });
    Arc::new(move || {
        let rule = rule.clone();
        Box::pin(async move { rule })
    })
}

async fn run(f: &Fixture, sync: &MailSync) -> Fetched {
    sync.round_over(&f.targets(), &NoRegistry, sync.generation()).await.unwrap()
}

/// Requests to the drawer so far: lists, reads, confirmations.
fn asked(f: &Fixture) -> (usize, usize, usize) {
    let requests = f.server.requests();
    let count = |wanted: fn(&str) -> bool| {
        requests.iter().filter_map(|r| r.target.split_once("/drawer").map(|(_, rest)| rest)).filter(|r| wanted(r)).count()
    };
    (count(str::is_empty), count(|r| r.starts_with('/') && !r.contains('?')), count(|r| r.contains('?')))
}

fn names(range: std::ops::Range<usize>) -> Vec<String> {
    range.map(|i| format!("m{i:02}")).collect()
}

/// A mail of some 60 KB (a whole tranche, more or less).
fn large(subject: &str) -> Vec<u8> {
    plain(subject, &"x".repeat(60_000)).into_bytes()
}

#[tokio::test]
async fn mail_in_the_drawer_is_stored_as_if_listed_and_then_confirmed() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let ids = f.deliver_many(3);
    f.fake.set(|s| {
        s.smtp.insert(ids[1].clone());
        s.read.insert(ids[2].clone(), true);
    });
    f.fake.to_drawer(a, &ids);
    let later = f.fake.deliver(a, plain("z", "in the list").as_bytes());
    let sync = session(&f, Some(true));
    let fetched = run(&f, &sync).await;
    assert_eq!((fetched.report.stored, fetched.report.fresh, fetched.settled, fetched.unfinished), (4, 0, true, false));
    assert_eq!(f.subjects(a), ["m00", "m01", "m02", "z"]);
    let mut stored = f.store.list_messages(&MessageFilter::default()).unwrap();
    stored.sort_by_key(|m| m.parsed.subject.clone());
    let seen: Vec<_> = stored.iter().map(|m| (m.server_id.clone(), m.received_at, m.is_read, m.via_smtp)).collect();
    assert_eq!(seen[0], (ids[0].clone(), 0, false, Some(false)));
    assert_eq!(seen[1], (ids[1].clone(), 7200, false, Some(true)));
    assert_eq!(seen[2], (ids[2].clone(), 14400, true, Some(false)));
    assert_eq!(seen[3].0, later);
    assert!(f.fake.drawer(a).is_empty());
    assert_eq!(asked(&f), (1, 1, 1));
    assert_eq!(run(&f, &sync).await.report.stored, 0);
    assert_eq!(asked(&f), (1, 1, 1), "nothing more to ask");
    assert!(f.store.drawer_tranches(&a.addr_key).unwrap().is_empty());
}

#[tokio::test]
async fn a_server_that_mentions_no_drawer_is_never_asked_for_one() {
    let f = fixture(1, QUICK).await;
    f.deliver_many(2);
    let fetched = run(&f, &session(&f, Some(true))).await;
    assert_eq!((fetched.report.stored, fetched.settled, fetched.unfinished), (2, true, false));
    assert_eq!(asked(&f), (0, 0, 0));
}

#[tokio::test]
async fn with_other_devices_it_stays_on_the_server_and_is_not_downloaded_again() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let tranches = f.fake.to_drawer(a, &f.deliver_many(3));
    f.store.set_holding_enabled(true).unwrap();
    // Neither a session that knows nothing of devices confirms.
    assert_eq!(run(&f, &f.sync_for(&f.server.base, QUICK)).await.report.stored, 3);
    assert!(!run(&f, &session(&f, Some(false))).await.unfinished);
    assert_eq!((f.fake.drawer(a), asked(&f)), (tranches, (1, 1, 0)));
    // What comes later is, alone.
    let more = f.fake.deliver(a, plain("m03", "x").as_bytes());
    f.fake.to_drawer(a, &[more]);
    assert_eq!(run(&f, &session(&f, Some(false))).await.report.stored, 1);
    assert_eq!(asked(&f), (2, 2, 0));
    // Nothing can be said now (the channel not read yet, a clock far from the server's…): it stays, and the round is
    // done all the same. Then it is the only one.
    assert!(!run(&f, &session(&f, None)).await.unfinished);
    assert_eq!(f.fake.drawer(a).len(), 2);
    assert!(!run(&f, &session(&f, Some(true))).await.unfinished);
    assert!(f.fake.drawer(a).is_empty());
    assert_eq!((f.subjects(a), asked(&f)), (names(0..4), (2, 2, 1)));
}

#[tokio::test]
async fn the_drawer_goes_a_week_after_its_download_and_only_what_reads_back() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    f.fake.to_drawer(a, &f.deliver_many(2));
    let later = f.fake.deliver(a, plain("m02", "x").as_bytes());
    f.fake.to_drawer(a, &[later]);
    let with = |holding: Holding| f.sync_for(&f.server.base, QUICK).with_holding(holding);
    // With it off (only the tests can) nothing is confirmed, even by the only device.
    f.store.set_holding_enabled(false).unwrap();
    assert_eq!(run(&f, &with(sole(Some(true)))).await.report.stored, 3);
    assert_eq!(f.fake.drawer(a).len(), 2);
    // Turned on, the tranches are gone through again and read back.
    f.store.set_holding_enabled(true).unwrap();
    f.store.forget_all_drawer_tranches().unwrap();
    let week_over = || -> Holding {
        Arc::new(|| Box::pin(async { Some(DeleteRule { everyone: None, before: local_now() - 7 * 24 * 3600 }) }))
    };
    run(&f, &with(week_over())).await;
    f.store.age_held(6 * 24 * 3600).unwrap();
    run(&f, &with(week_over())).await;
    assert_eq!(f.fake.drawer(a).len(), 2, "the week since the first download is not over");
    // The disk changes a stored message: its tranche does not go, the other one does.
    let stored = f.store.list_messages(&MessageFilter::default()).unwrap();
    let damaged = stored.iter().find(|m| m.parsed.subject.as_deref() == Some("m02")).unwrap();
    f.store.damage_message(&a.addr_key, &damaged.server_id).unwrap();
    f.store.forget_all_drawer_tranches().unwrap();
    f.store.age_held(2 * 24 * 3600).unwrap();
    run(&f, &with(week_over())).await;
    run(&f, &with(week_over())).await;
    assert_eq!(f.fake.drawer(a).len(), 1, "the tranche of a message that does not read back as stored is kept");
}

#[tokio::test]
async fn cut_between_storing_and_confirming_it_is_confirmed_later_and_stored_once() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    f.fake.to_drawer(a, &f.deliver_many(3));
    f.fake.set(|s| s.fail_taken = 1);
    let fetched = run(&f, &session(&f, Some(true))).await;
    assert_eq!((fetched.report.stored, fetched.report.failed, f.fake.drawer(a).len()), (3, 1, 1));
    // The next opening confirms without downloading anything again.
    assert_eq!(run(&f, &session(&f, Some(true))).await.report.stored, 0);
    assert_eq!((f.fake.drawer(a).len(), asked(&f)), (0, (1, 1, 2)));

    // Cut after the mail was stored and before its tranche was noted: downloaded again, stored once.
    let tranches = f.fake.to_drawer(a, &f.deliver_many(2));
    run(&f, &session(&f, Some(false))).await;
    f.store.forget_drawer_tranches(&a.addr_key, &tranches).unwrap();
    assert_eq!(run(&f, &session(&f, Some(true))).await.report.stored, 0);
    assert_eq!(f.store.list_messages(&MessageFilter::default()).unwrap().len(), 5);
    assert!(f.fake.drawer(a).is_empty());
}

#[tokio::test]
async fn cut_during_the_download_only_what_is_whole_is_confirmed_and_the_rest_comes_later() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let ids: Vec<String> = (0..6).map(|i| f.fake.deliver(a, &large(&format!("m{i:02}")))).collect();
    let tranches = f.fake.to_drawer(a, &ids);
    assert_eq!(tranches.len(), 7);
    f.fake.set(|s| s.drawer_read = 2);
    f.break_message(&tranches[4], 500);
    let fetched = run(&f, &session(&f, Some(true))).await;
    // Four tranches came: three messages whole, the fourth cut.
    assert_eq!((fetched.report.stored, fetched.report.failed, fetched.unfinished), (3, 1, true));
    assert_eq!(f.fake.drawer(a), tranches, "nothing confirmed by a round that was cut");
    assert_eq!(f.store.drawer_tranches(&a.addr_key).unwrap().len(), 3, "the one with the cut message is not done");
    f.fake.set(|s| s.broken.clear());
    assert_eq!(run(&f, &session(&f, Some(true))).await.report.stored, 3);
    assert_eq!(f.subjects(a), names(0..6));
    assert!(f.fake.drawer(a).is_empty());
    assert_eq!(f.store.list_messages(&MessageFilter::default()).unwrap().len(), 6);
}

#[tokio::test]
async fn a_stop_or_a_spent_budget_leaves_the_rest_for_another_round() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let ids: Vec<String> = (0..4).map(|i| f.fake.deliver(a, &large(&format!("m{i:02}")))).collect();
    f.fake.to_drawer(a, &ids);
    f.fake.set(|s| s.drawer_read = 2);
    let one_read = SyncConfig { round_budget: (TRANCHES_PER_READ * TRANCHE_LENGTH) as u64, ..QUICK };
    f.store.set_holding_enabled(true).unwrap();
    let sync = f.sync_for(&f.server.base, one_read).with_holding(sole(Some(true)));
    let mut stored = Vec::new();
    for _ in 0..4 {
        let fetched = run(&f, &sync).await;
        stored.push((fetched.report.stored, fetched.unfinished));
    }
    assert_eq!(stored, [(1, true), (1, true), (1, true), (1, false)]);
    assert!(f.fake.drawer(a).is_empty());
}

#[tokio::test]
async fn what_comes_to_the_drawer_between_the_download_and_the_confirmation_is_not_lost() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let ids = f.deliver_many(2);
    f.fake.to_drawer(a, &ids[1..]);
    let late = f.fake.drawer(a);
    f.fake.to_drawer(a, &ids[..1]);
    // The first one leaves and comes back right after the app has read.
    let arrival = f.fake.take_tranche(a, &late[0]);
    f.fake.set(|s| s.drawer_arrival = Some(arrival));
    let sync = session(&f, Some(true));
    assert_eq!(run(&f, &sync).await.report.stored, 1);
    assert_eq!(f.fake.drawer(a), late);
    assert_eq!(run(&f, &sync).await.report.stored, 1);
    assert_eq!(f.subjects(a), names(0..2));
    assert!(f.fake.drawer(a).is_empty());
}

#[tokio::test]
async fn a_damaged_envelope_or_tranche_stops_nothing_else_and_is_never_confirmed() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    // An envelope that does not open, between two good ones; a forged one; and, apart, a damaged tranche.
    let mut broken = a.seal(b"x");
    broken[100] ^= 1;
    let first = f.fake.deliver(a, &large("m00"));
    let bad = f.fake.deliver_envelope(a, broken);
    let second = f.fake.deliver(a, &large("m01"));
    let kept = f.fake.to_drawer(a, &[first, bad.clone(), second]);
    let forged = f.fake.deliver(a, b"From: x@nightmail.local\r\nSubject: forged\r\n\r\nx");
    let good = f.fake.to_drawer(a, &[f.fake.deliver(a, plain("m02", "x").as_bytes()), forged]);
    let damaged = f.fake.to_drawer(a, &[f.fake.deliver(a, plain("lost", "x").as_bytes())]);
    f.fake.damage_tranche(a, &damaged[0]);
    let last = f.fake.to_drawer(a, &[f.fake.deliver(a, plain("m03", "x").as_bytes())]);

    let sync = session(&f, Some(true));
    let fetched = run(&f, &sync).await;
    assert_eq!((fetched.report.failed, fetched.unfinished), (0, false));
    assert_eq!(f.subjects(a), names(0..4));
    assert_eq!(f.skip_reason(a, &bad), Some(SkipReason::Undecryptable));
    let left = f.fake.drawer(a);
    assert!(left.contains(&damaged[0]) && left.iter().any(|id| kept.contains(id)), "{left:?}");
    assert!(!left.contains(&good[0]) && !left.contains(&last[0]));
    // Not asked for again in this session; once more in the next one.
    let before = asked(&f);
    run(&f, &sync).await;
    assert_eq!(asked(&f), before);
    run(&f, &session(&f, Some(true))).await;
    assert_eq!((asked(&f).0, f.fake.drawer(a)), (before.0 + 1, left));
}

#[tokio::test]
async fn a_message_that_went_to_the_drawer_while_it_was_being_asked_for_is_found_there() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let ids = f.deliver_many(1);
    f.break_message(&ids[0], 404);
    let sync = session(&f, Some(true));
    assert_eq!(run(&f, &sync).await.report.skipped, 1);
    assert_eq!(f.skip_reason(a, &ids[0]), Some(SkipReason::NotFound));
    f.fake.to_drawer(a, &ids);
    assert_eq!(run(&f, &sync).await.report.stored, 1);
    assert_eq!((f.skip_reason(a, &ids[0]), f.subjects(a)), (None, names(0..1)));
}

#[tokio::test]
async fn a_mail_deleted_here_does_not_come_back_from_the_drawer() {
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let tranches = f.fake.to_drawer(a, &f.deliver_many(1));
    run(&f, &session(&f, Some(false))).await;
    let id = f.store.list_messages(&MessageFilter::default()).unwrap()[0].id;
    let deleted = crate::store::MessageFlags { deleted: Some(true), ..Default::default() };
    f.store.set_flags(id, &deleted).unwrap();
    f.store.forget_drawer_tranches(&a.addr_key, &tranches).unwrap();
    assert_eq!(run(&f, &session(&f, Some(true))).await.report.stored, 0);
    assert!(f.subjects(a).is_empty() && f.fake.drawer(a).is_empty());
}

/// The same against the real routes and the real move (`apps/server/test/serve-mailbox-api.ts`): the two sides agree
/// on the format. Needs `node` 24 on the PATH (nvm).
#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn the_drawer_of_the_real_server_is_emptied() {
    use std::io::BufRead;
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let f = fixture(1, QUICK).await;
    let a = &f.boxes[0];
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/test/serve-mailbox-api.ts");
    let key = |bytes: [u8; 32]| hex::encode(bytes);
    let boxes = serde_json::json!([{ "addrKey": key(a.addr_key), "encPk": key(a.enc_pk()), "authPk": key(a.auth_public()) }]);
    let mut child = std::process::Command::new("node")
        .arg(script)
        .arg(boxes.to_string())
        .env("NIGHTMAIL_DRAWER", "on")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("node");
    let stdout = child.stdout.take().unwrap();
    let _child = Child(child);
    let mut line = String::new();
    std::io::BufReader::new(stdout).read_line(&mut line).unwrap();
    let base = crate::transport::BaseUrl::parse(line.trim()).expect("the server's base URL");
    let transport = crate::transport::Transport::direct(&crate::transport::TransportConfig::default()).unwrap();
    let client = MailboxClient::new(Arc::new(transport), base.clone(), super::tests::NO_PACE);
    // Without the owner's key the server cannot seal anything into the drawer: the mail would stay in the list.
    crate::mail::fake_mailbox::hand_in_keys(&base, &[a]).await;
    for (subject, size) in [("m00", 10), ("m01", 1_500_000), ("m02", 60_000)] {
        let sealed = a.seal(plain(subject, &"x".repeat(size)).as_bytes());
        assert_eq!(client.deliver(&a.addr_key, sealed).await.unwrap().status, 200);
    }
    let keys = a.keys();
    for _ in 0..100 {
        let mut session = client.open_session(&a.addr_key, &keys.auth_seed).await.unwrap();
        let page = client.list(&mut session, 0).await.unwrap();
        if page.messages.is_empty() && page.drawer.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    f.store.set_holding_enabled(true).unwrap();
    let sync = f.sync_for(&base, QUICK).with_holding(sole(Some(true)));
    assert_eq!(run(&f, &sync).await.report.stored, 3);
    assert_eq!(f.subjects(a), names(0..3));
    let mut session = client.open_session(&a.addr_key, &keys.auth_seed).await.unwrap();
    let page = client.list(&mut session, 0).await.unwrap();
    assert!(page.messages.is_empty() && page.drawer.is_none());
}
