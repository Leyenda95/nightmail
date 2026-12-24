//! The copies and the pairing as the UI uses them: whole apps, each with its own folder, on one fake server.

use std::sync::Mutex as StdMutex;
use std::time::Duration;

use super::super::tests::{app_with, polling_config, private_tempdir, secret};
use super::super::{App, RECOVERY_PENDING};
use super::*;
use crate::mail::devices::tests::BoxServer;
use crate::mail::packs::tests::FakePacks;
use crate::mail::test_server::{Reply, TestServer};
use crate::store::{Address, MessageFilter, NewMessage, ParsedFields, SlotKind};

struct Device {
    _dir: tempfile::TempDir,
    app: App,
    session: Arc<Session>,
    events: Arc<StdMutex<Vec<AppEvent>>>,
}

async fn server() -> (Arc<FakePacks>, TestServer) {
    let (boxes, packs) = (BoxServer::default(), Arc::new(FakePacks::new()));
    let kept = Arc::clone(&packs);
    let server = TestServer::start(move |r| {
        if r.target == "/v1/time" {
            Reply::new(200).body(format!("{{\"time\":{}}}", local_now()))
        } else if r.target.starts_with("/v1/packs/") || r.target == "/v1/pow" {
            kept.answer(r)
        } else if r.target.starts_with("/v1/box/") {
            Reply::new(200).body("{\"messages\":[],\"next\":0}")
        } else {
            boxes.answer_box(r).unwrap_or_else(|| Reply::new(404))
        }
    })
    .await;
    (packs, server)
}

impl Device {
    /// A profile: new, or restored from `phrase` with the restore already finished.
    async fn open(server: &TestServer, phrase: Option<&str>) -> (Self, String) {
        let dir = private_tempdir();
        let mut config = polling_config(dir.path(), server);
        let ms = Duration::from_millis;
        (config.devices.pair_poll, config.devices.copy_poll) = (ms(20), ms(20));
        (config.packs.tries, config.packs.retry) = (2, ms(10));
        let events = Arc::new(StdMutex::new(Vec::new()));
        let seen = Arc::clone(&events);
        let app = app_with(config, Arc::new(move |e| seen.lock().unwrap().push(e)));
        let phrase = match phrase {
            None => app.create_seed_now(secret("clave")).await.unwrap().phrase.clone(),
            Some(phrase) => {
                app.restore_seed(secret(phrase), secret("otra")).await.unwrap();
                phrase.to_owned()
            }
        };
        let session = app.session().await.unwrap();
        let address = Address {
            addr_key: [7; 32],
            kind: SlotKind::Mailbox,
            n: 0,
            j: 7,
            display: "a7@nightmail.local".into(),
            name: Some("a7".into()),
            created_at: 1,
        };
        session.store.insert_address(&address).unwrap();
        (Self { _dir: dir, app, session, events }, phrase)
    }

    fn receive(&self, id: &str) {
        let mail = NewMessage {
            addr_key: [7; 32],
            server_id: id.into(),
            received_at: 10,
            size_bucket: 4096,
            raw: vec![b'x'; 700_000],
            parsed: ParsedFields::default(),
        };
        self.session.store.insert_message(&mail).unwrap();
    }

    fn mails(&self) -> usize {
        self.session.store.list_messages(&MessageFilter::default()).unwrap().len()
    }

    /// Waits for the job under way to end.
    async fn ended(&self) -> CopyEnd {
        for _ in 0..1000 {
            if let CopiesView { running: None, last: Some(end), .. } = self.session.copies().await.unwrap() {
                return end;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the copy never ended");
    }

    async fn reaches(&self, phase: PairPhase) -> PairingView {
        for _ in 0..1500 {
            if let Some(pairing) = self.session.devices().await.unwrap().pairing.filter(|p| p.phase == phase) {
                return pairing;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{phase:?} never came: {:?}", self.session.devices().await);
    }
}

/// A whole hour.
const T: i64 = 1_900_000_800;

fn core(error: CoreError) -> AppError {
    AppError::Core(error)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_gets_the_history_of_the_old_one_by_pairing() {
    let (packs, server) = server().await;
    let (old, phrase) = Device::open(&server, None).await;
    let (new, _) = Device::open(&server, Some(&phrase)).await;
    old.receive("a");
    new.receive("b");
    assert_eq!(new.session.start_pairing(PairRole::New).await, Err(core(CoreError::RecoveryPending)));
    new.session.store.set_meta(RECOVERY_PENDING, b"").unwrap();

    old.session.set_device_name(" Sobremesa\n ".into()).await.unwrap();
    assert_eq!(old.session.set_device_name("x".repeat(65)).await, Err(core(CoreError::InvalidInput)));
    // Only the new one is touched: the old one answers by itself and shows the code. Its screen asks for the devices
    // (as Settings does while open), so its channel is read at once instead of at the cover traffic's turns.
    new.session.start_pairing(PairRole::New).await.unwrap();
    let old_code = old.reaches(PairPhase::Compare).await.code;
    let codes = (new.reaches(PairPhase::Compare).await.code, old_code);
    assert_eq!(codes.0, codes.1);
    assert!(old.events.lock().unwrap().iter().any(|e| matches!(e, AppEvent::Pairing)), "the screen was told");
    let (role, code) = new.session.pairing_to_confirm().unwrap();
    assert_eq!(role, PairRole::New);
    assert_eq!(new.session.confirm_pairing("000000x"), Err(core(CoreError::NotFound)), "not another code");
    new.session.confirm_pairing(&code).unwrap();
    assert_eq!(new.session.confirm_pairing(&code), Err(core(CoreError::NotFound)), "once");
    let waiting = new.reaches(PairPhase::Copying).await;
    assert!(!waiting.peer_confirmed && !waiting.uploaded, "it waits for the other user");
    for _ in 0..1500 {
        if old.session.devices().await.unwrap().pairing.is_some_and(|p| p.peer_confirmed) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(old.session.devices().await.unwrap().pairing.unwrap().peer_confirmed);
    old.session.confirm_pairing(&old.session.pairing_to_confirm().unwrap().1).unwrap();
    new.reaches(PairPhase::Done).await;
    let done = old.reaches(PairPhase::Done).await;
    assert!(done.peer_confirmed && done.uploaded);

    let end = new.ended().await;
    assert_eq!((end.task, end.error, end.added, end.no_address), (CopyTask::PairFetch, None, 1, 0));
    assert_eq!((new.mails(), old.mails()), (2, 1), "joined there, untouched here");
    let copies = new.session.copies().await.unwrap();
    assert!(!copies.remind && copies.last_copy.unwrap().kind == CopyKind::Paired, "what came is no mail without a copy");
    assert!(new.events.lock().unwrap().iter().any(|e| matches!(e, AppEvent::Synced { report } if report.stored == 1)));
    assert!(!packs.holds_any(), "deleted once it arrived");
    for _ in 0..100 {
        if old.session.copies().await.unwrap().last_copy.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(old.session.copies().await.unwrap().last_copy.unwrap().kind, CopyKind::Paired);
    let seen = new.session.devices().await.unwrap();
    assert_eq!(seen.others.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["Sobremesa"]);
    assert_eq!(old.session.devices().await.unwrap().others.len(), 1, "a pairing leaves no device more");
    new.session.forget_device(seen.others[0].id.clone()).await.unwrap();
    assert!(new.session.devices().await.unwrap().others.is_empty());
    old.session.cancel_pairing().unwrap();
    assert!(old.session.devices().await.unwrap().pairing.is_none(), "closed");
    old.app.shutdown().await;
    new.app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_cancelled_while_the_history_waits_leaves_nothing_on_the_server() {
    let (packs, server) = server().await;
    let (old, phrase) = Device::open(&server, None).await;
    let (new, _) = Device::open(&server, Some(&phrase)).await;
    new.session.store.set_meta(RECOVERY_PENDING, b"").unwrap();
    old.receive("a");
    new.session.start_pairing(PairRole::New).await.unwrap();
    old.reaches(PairPhase::Compare).await;
    new.reaches(PairPhase::Compare).await;
    // The old one sends; the user of the new one never says the codes are the same, and cancels.
    old.session.confirm_pairing(&old.session.pairing_to_confirm().unwrap().1).unwrap();
    assert_eq!(old.ended().await.error, None);
    assert!(packs.holds_any());
    new.session.cancel_pairing().unwrap();
    old.reaches(PairPhase::Cancelled).await;
    for _ in 0..500 {
        if !packs.holds_any() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!packs.holds_any(), "nobody could open it");
    assert_eq!(new.mails(), 0);
    assert!(old.session.copies().await.unwrap().last_copy.is_none(), "it was no copy");
    old.app.shutdown().await;
    new.app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_in_a_file_needs_no_setting_and_the_reminder_goes_with_it() {
    let (_packs, server) = server().await;
    let (device, phrase) = Device::open(&server, None).await;
    let session = &device.session;
    let view = session.copies().await.unwrap();
    assert!(!view.has_history && !view.remind, "nothing to lose yet");
    device.receive("a");
    assert!(!session.copies().await.unwrap().remind, "not before 30 days of use");
    session.store.set_meta(REMINDED, (local_now() - REMIND_AFTER - 1).to_string().as_bytes()).unwrap();
    assert!(session.copies().await.unwrap().remind, "after 30 days of use");
    session.dismiss_copy_reminder().await.unwrap();
    assert!(!session.copies().await.unwrap().remind);
    session.store.set_meta(REMINDED, (local_now() - REMIND_AFTER - 1).to_string().as_bytes()).unwrap();
    assert!(session.copies().await.unwrap().remind, "again after 30 days");

    let path = device._dir.path().join("copia.nmpack");
    let size = session.copy_size().await.unwrap();
    session.export_copy(path.clone(), true).unwrap();
    assert_eq!(session.export_copy(path.clone(), true), Err(core(CoreError::SessionBusy)), "one at a time");
    assert_eq!(device.ended().await.error, None);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), size.whole);
    let view = session.copies().await.unwrap();
    assert!(!view.remind && view.last_copy.unwrap().kind == CopyKind::File);

    let (other, _) = Device::open(&server, Some(&phrase)).await;
    assert_eq!(other.session.may_join().await, Err(core(CoreError::RecoveryPending)));
    assert_eq!(other.session.import_copy(path.clone()).await, Err(core(CoreError::RecoveryPending)));
    other.session.store.set_meta(RECOVERY_PENDING, b"").unwrap();
    other.session.import_copy(path.clone()).await.unwrap();
    let end = other.ended().await;
    assert_eq!((end.error, end.added, other.mails()), (None, 1, 1));
    std::fs::write(&path, b"something else").unwrap();
    other.session.import_copy(path).await.unwrap();
    assert_eq!(other.ended().await.error, Some(CopyError::CopyNotOne));
    device.app.shutdown().await;
    other.app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_copy_on_the_server_is_seen_brought_and_deleted_and_a_lock_stops_what_is_under_way() {
    let (packs, server) = server().await;
    let (device, _) = Device::open(&server, None).await;
    let session = &device.session;
    device.receive("a");
    assert_eq!(session.server_copy().await.unwrap(), ServerCopyView { copy: None, max_bytes: 8 * CHUNK as u64 });
    session.upload_copy(true).unwrap();
    assert_eq!(device.ended().await.error, None);
    let copy = session.server_copy().await.unwrap().copy.unwrap();
    assert_eq!(copy.bytes, session.copy_size().await.unwrap().whole);
    let noted = session.store.last_copy().unwrap().unwrap().at;
    assert!(copy.since <= local_now(), "never later than now");
    if (copy.expires - PACK_RETENTION - HOUR..=copy.expires - PACK_RETENTION).contains(&noted) {
        assert_eq!(copy.since, noted, "the moment this device noted");
    }
    assert_eq!(copy_since(T + PACK_RETENTION, None), T - HOUR, "the start of the hour, not its end");
    assert_eq!(copy_since(T + PACK_RETENTION, Some(T - 600)), T - 600);
    assert_eq!(copy_since(T + PACK_RETENTION, Some(T + 600)), T - HOUR, "a moment that cannot be this one");
    session.download_copy().await.unwrap();
    let end = device.ended().await;
    assert_eq!((end.error, end.known), (None, 1));
    session.delete_server_copy(copy.upload).await.unwrap();
    assert!(!packs.holds_any());
    session.download_copy().await.unwrap();
    assert_eq!(device.ended().await.error, Some(CopyError::CopyMissing));

    // Locked while a job waits for its turn on the files: it ends, and so does the pairing.
    session.start_pairing(PairRole::Old).await.unwrap();
    session.start_copy(CopyTask::Export, |_, _| std::future::pending()).unwrap();
    device.app.lock().await.unwrap();
    assert_eq!(session.copies().await, Err(core(CoreError::NotUnlocked)));
    device.app.unlock(secret("clave")).await.unwrap();
    let again = device.app.session().await.unwrap();
    assert!(again.devices().await.unwrap().pairing.is_none());
    for _ in 0..100 {
        if again.copies().await.unwrap().running.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(again.copies().await.unwrap().running.is_none());
    again.export_copy(device._dir.path().join("otra.nmpack"), false).unwrap();
    assert_eq!(Device { session: again, ..device }.ended().await.error, None);
}
