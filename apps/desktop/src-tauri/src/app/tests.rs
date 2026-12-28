//! Application layer tests without Midnight (sidecar unavailable): seed, session and local mail.

use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use super::*;
use zeroize::Zeroizing;
use crate::network::UNPUBLISHED;
use crate::protocol::{InitializeParams, Network};
use crate::store::{Address, NewMessage, ParsedFields, SlotKind};
use crate::transport::TransportConfig;

const R: &str = "0a739f66e79db0e112edf84dd6569ad674f2c60f6f116d72d2de37f14bf41587";
const KEY: &str = "sha256:2fbf047edf2f486015d47830036fdf78399dee92327208228329e63403590892";

pub(crate) fn secret(text: &str) -> Secret {
    Secret(Zeroizing::new(text.into()))
}

/// App on a temp directory, with the sidecar unavailable and events recorded.
pub(crate) fn make_app(dir: &std::path::Path) -> (App, Arc<StdMutex<Vec<AppEvent>>>) {
    let events = Arc::new(StdMutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    (build_app(dir, Arc::new(move |e| seen.lock().unwrap().push(e))), events)
}

/// Events with their arrival time.
type TimedEvents = Arc<StdMutex<Vec<(Instant, AppEvent)>>>;

/// Like [`make_app`], with each event's time (to measure retry waits).
fn make_timed_app(dir: &std::path::Path) -> (App, TimedEvents) {
    make_timed_app_on(dir, CLOSED)
}

/// Like [`make_timed_app`], with the NightMail server (mail, relayer and Issuer) at `server`.
fn make_timed_app_on(dir: &std::path::Path, server: &str) -> (App, TimedEvents) {
    let events = Arc::new(StdMutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    (build_app_on(dir, Arc::new(move |e| seen.lock().unwrap().push((Instant::now(), e))), server), events)
}

/// Like [`make_timed_app_on`], for tests that count every request the server gets: the list of conversations, which a
/// new installation asks for within its first 20 s, waits for hours here, and the private boxes are off from the
/// opening on (their cover traffic's first round asks for the server's time and the news at once: turned off only
/// after the opening, on a loaded machine it could already be out).
fn make_quiet_timed_app_on(dir: &std::path::Path, server: &str) -> (App, TimedEvents) {
    let events = Arc::new(StdMutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    let hours = (Duration::from_secs(10 * 3600), Duration::from_secs(10 * 3600));
    let mut config = config_on(dir, server);
    config.conversations.never = hours;
    config.conversations.first = hours;
    config.boxes_off = true;
    (app_with(config, Arc::new(move |e| seen.lock().unwrap().push((Instant::now(), e)))), events)
}

/// A closed port, so tests do not depend on a real NightMail server that may be running on the machine.
const CLOSED: &str = "http://127.0.0.1:9";

pub(crate) fn build_app(dir: &std::path::Path, sink: EventSink) -> App {
    build_app_on(dir, sink, CLOSED)
}

fn build_app_on(dir: &std::path::Path, sink: EventSink, server: &str) -> App {
    app_with(config_on(dir, server), sink)
}

/// The settings of a test app whose NightMail server (mail, relayer and Issuer) is at `server`.
pub(crate) fn config_on(dir: &std::path::Path, server: &str) -> AppConfig {
    let env = |name: &str| match name {
        "NIGHTMAIL_REGISTRY_ADDRESS" => Some(R.to_string()),
        "NIGHTMAIL_ISSUER_RECEIPT_KEY" => Some(KEY.to_string()),
        "NIGHTMAIL_API_URL" | "NIGHTMAIL_RELAYER_URL" | "NIGHTMAIL_ISSUER_URL" => Some(server.to_string()),
        _ => None,
    };
    AppConfig::new(Network::Undeployed, dir.to_path_buf(), env, None).unwrap()
}

/// App with these settings, on their network, with the sidecar unavailable.
pub(crate) fn app_with(config: AppConfig, sink: EventSink) -> App {
    let init = InitializeParams::new(config.network, false);
    let sidecar = Arc::new(SidecarSupervisor::new(Err("no sidecar in tests".into()), init));
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    // No wait before a mail's first envelope: the tests that send would each take seconds.
    let config = AppConfig { first_send_delay: (Duration::ZERO, Duration::ZERO), ..config };
    App::new(config, sidecar, transport, sink)
}

/// A profile on a network whose NightMail is not published yet (as preprod was at first: no contract, no issuer
/// key, no server addresses). It is created and opens like any other; its servers never answer, which the UI shows as
/// "no connection with the server", and whatever needs the contract says the same, without asking Midnight or anyone.
#[tokio::test(flavor = "multi_thread")]
async fn a_profile_on_a_network_not_published_yet_opens_without_a_server() {
    let dir = private_tempdir();
    let config = AppConfig::from_spec(&UNPUBLISHED, dir.path().to_path_buf(), |_| None, None).unwrap();
    let app = app_with(config, Arc::new(|_| {}));
    app.create_seed_now(secret("contraseña")).await.unwrap();
    assert_eq!(app.status().await, AppStatus { has_seed: true, network_chosen: true, unlocked: true });
    let started = Instant::now();
    assert_eq!(app.server_health().await, ServerHealth { mailbox: false, relayer: false, issuer: false });
    assert!(started.elapsed() < SERVER_PING_WAIT, "nothing is dialled: no waiting for an answer");
    let session = app.session().await.unwrap();
    assert!(session.plan().await.unwrap().bonos.is_empty(), "what is on this device still shows");
    assert_eq!(session.price().await.unwrap_err(), AppError::Orch(OrchError::ServerUnreachable));
    assert_eq!(session.free_plan(1).await.unwrap_err(), AppError::Orch(OrchError::ServerUnreachable));
    assert!(session.addresses().await.unwrap().is_empty());
    assert!(session.messages(MessageQuery::default()).await.unwrap().is_empty());
    // Its data stays apart from any local profile and from a future preprod contract.
    assert!(dir.path().join("networks/preprod/none/mail.db").is_file());
    app.lock().await.unwrap();
    app.unlock(secret("contraseña")).await.unwrap();
    app.shutdown().await;
}

/// A restore needs a chain to restore from: while the network has no contract, `restore_seed` says "no connection with
/// the server" before anything is written. Otherwise its "restore pending" mark would stay in the `none` database,
/// which the profile leaves for a new one when the contract is published, and the chain would never be scanned.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_is_refused_while_the_network_has_no_contract() {
    let source = private_tempdir();
    let (local, _) = make_app(source.path());
    let phrase = local.create_seed_now(secret("uno")).await.unwrap();
    local.shutdown().await;

    let dir = private_tempdir();
    let config = AppConfig::from_spec(&UNPUBLISHED, dir.path().to_path_buf(), |_| None, None).unwrap();
    let app = app_with(config, Arc::new(|_| {}));
    let err = app.restore_seed(secret(&phrase.phrase), secret("dos")).await.unwrap_err();
    assert_eq!(err, AppError::Orch(OrchError::ServerUnreachable));
    assert_eq!(app.status().await, AppStatus { has_seed: false, network_chosen: false, unlocked: false });
    assert!(!dir.path().join(keys::SEED_FILE_NAME).exists(), "the seed is not written");
    assert!(!dir.path().join("networks").exists(), "no database, so no restore pending mark");
    assert!(!dir.path().join(crate::accounts::NETWORK_FILE).exists(), "nor its network");
    // The network decides before the phrase is read, so even an invalid phrase gets the same answer.
    let err = app.restore_seed(secret("no es una frase"), secret("dos")).await.unwrap_err();
    assert_eq!(err, AppError::Orch(OrchError::ServerUnreachable));
    app.shutdown().await;
}

/// What publishing preprod did to every profile created before preprod was published: the same profile opens first with the
/// record unfilled (`none`) and then with the contract in it. It still opens, on a new, empty database under the
/// contract's scope, and the `none` database stays where it was. The servers point to a closed local port, so nothing
/// leaves the machine.
#[tokio::test(flavor = "multi_thread")]
async fn a_preprod_profile_opens_again_once_its_contract_is_published() {
    use crate::network::{NetworkSpec, Servers};

    let dir = private_tempdir();
    let unpublished = AppConfig::from_spec(&UNPUBLISHED, dir.path().to_path_buf(), |_| None, None).unwrap();
    let app = app_with(unpublished, Arc::new(|_| {}));
    app.create_seed_now(secret("contraseña")).await.unwrap();
    app.shutdown().await;
    let none_db = dir.path().join("networks/preprod/none/mail.db");
    assert!(none_db.is_file());

    let closed = Some(crate::network::Server::at(CLOSED));
    let servers = Servers { mail_api: closed, issuer: closed, relayer: closed };
    let filled = NetworkSpec { servers, ..config::tests::FILLED };
    let published = AppConfig::from_spec(&filled, dir.path().to_path_buf(), |_| None, None).unwrap();
    let contract = published.contract.clone().expect("the record has its contract");
    assert_eq!(published.scope_contract(), contract);
    let app = app_with(published, Arc::new(|_| {}));
    assert_eq!(app.status().await, AppStatus { has_seed: true, network_chosen: true, unlocked: false });
    app.unlock(secret("contraseña")).await.unwrap();
    assert_eq!(app.status().await, AppStatus { has_seed: true, network_chosen: true, unlocked: true });
    let session = app.session().await.unwrap();
    assert!(session.plan().await.unwrap().bonos.is_empty());
    assert!(session.addresses().await.unwrap().is_empty());
    assert!(session.messages(MessageQuery::default()).await.unwrap().is_empty());
    let contract_db = dir.path().join(format!("networks/preprod/{contract}/mail.db"));
    assert!(contract_db.is_file(), "a database of its own under the contract's scope");
    app.lock().await.unwrap();
    app.unlock(secret("contraseña")).await.unwrap();
    app.shutdown().await;
    assert!(none_db.is_file(), "the `none` database is left where it was");
}

/// A preprod profile on a record not published yet, with the real sidecar as a build without the Blockfrost key starts
/// it: the sidecar accepts preprod's `initialize` and answers the Midnight check (the UI's `sidecar_ping`) without the
/// indexer, the servers show "no connection with the server", and the profile keeps working. Blockfrost's addresses are swapped
/// for a closed local port, so the test makes no request outside the machine: the indexer is down, never an error.
#[tokio::test(flavor = "multi_thread")]
async fn an_unpublished_preprod_profile_starts_the_real_sidecar_and_shows_no_server() {
    use crate::protocol::PingResult;
    use crate::supervisor::{SidecarConfig, SidecarStatus};

    let dir = private_tempdir();
    let config = AppConfig::from_spec(&UNPUBLISHED, dir.path().to_path_buf(), |_| None, None).unwrap();
    let mut init = InitializeParams::with_key(Network::Preprod, false, None);
    init.endpoints.indexer = CLOSED.into();
    init.endpoints.indexer_ws = CLOSED.replace("http:", "ws:");
    init.endpoints.node = CLOSED.replace("http:", "ws:");
    let sidecar = Arc::new(SidecarSupervisor::new(Ok(SidecarConfig::dev()), init));
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let app = App::new(config, Arc::clone(&sidecar), transport, Arc::new(|_| {}));
    app.create_seed_now(secret("contraseña")).await.unwrap();

    let client = sidecar.client().await.expect("the sidecar takes preprod's initialize");
    let ping: PingResult = client.call("ping", &serde_json::Value::Null, Duration::from_secs(10)).await.unwrap();
    assert!(ping.pong);
    assert!(!ping.indexer, "the indexer is down");
    assert!(matches!(sidecar.status().await, SidecarStatus::Ready { .. }));

    assert_eq!(app.server_health().await, ServerHealth { mailbox: false, relayer: false, issuer: false });
    let session = app.session().await.unwrap();
    assert_eq!(session.price().await.unwrap_err(), AppError::Orch(OrchError::ServerUnreachable));
    assert!(session.messages(MessageQuery::default()).await.unwrap().is_empty());
    assert!(matches!(sidecar.status().await, SidecarStatus::Ready { .. }), "nothing above broke the sidecar");
    app.shutdown().await;
}


/// Private (0700) temp directory, like the profile's.
pub(crate) fn private_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fsutil::ensure_private_dir(dir.path()).unwrap();
    dir
}

const MIME: &[u8] = b"From: Tienda <tienda@example.com>\r\nTo: juan.perez@nightmail.local\r\nSubject: Pedido\r\n\
Date: Thu, 19 Nov 2026 10:00:00 +0000\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nGracias por tu compra.\r\n";

#[tokio::test(flavor = "multi_thread")]
async fn seed_lifecycle_create_lock_unlock_reveal() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    assert_eq!(app.status().await, AppStatus { has_seed: false, network_chosen: false, unlocked: false });
    assert_eq!(app.unlock(secret("x")).await.unwrap_err(), AppError::Core(CoreError::NoSeed));

    let phrase = app.create_seed_now(secret("contraseña")).await.unwrap();
    assert_eq!(phrase.phrase.split(' ').count(), 24);
    assert_eq!(app.status().await, AppStatus { has_seed: true, network_chosen: true, unlocked: true });
    assert_eq!(app.create_seed_now(secret("otra")).await.unwrap_err(), AppError::Core(CoreError::AlreadyUnlocked));

    app.lock().await.unwrap();
    assert_eq!(app.session().await.err(), Some(AppError::Core(CoreError::NotUnlocked)));
    assert_eq!(app.unlock(secret("mala")).await.unwrap_err(), AppError::Core(CoreError::WrongPassword));
    app.unlock(secret("contraseña")).await.unwrap();
    assert_eq!(app.reveal_seed(secret("contraseña")).await.unwrap().phrase, phrase.phrase);
    assert_eq!(app.reveal_seed(secret("mala")).await.unwrap_err(), AppError::Core(CoreError::WrongPassword));
    app.shutdown().await;
}

/// The taskbar badge is decided and set while holding the session lock (a lock cannot slip in between decision and
/// image), and it follows the session: never opened, open, closed.
#[tokio::test(flavor = "multi_thread")]
async fn taskbar_badge_is_decided_under_the_session_lock() {
    use crate::badge::SessionNow;
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    let now = || {
        app.with_session_now(|now| {
            assert!(app.session.try_lock().is_err(), "the badge is set without the session lock");
            now
        })
    };
    assert_eq!(now().await, SessionNow::NeverOpened);
    app.create_seed_now(secret("contraseña")).await.unwrap();
    assert_eq!(now().await, SessionNow::Open);
    app.lock().await.unwrap();
    assert_eq!(now().await, SessionNow::Closed);
    // Afterwards the lock is free.
    assert!(app.session.try_lock().is_ok());
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn change_password_needs_the_session_and_the_current_password() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    let change = |current: &str, new: &str| app.change_password(secret(current), secret(new));
    assert_eq!(change("x", "y").await.unwrap_err(), AppError::Core(CoreError::NotUnlocked));
    let phrase = app.create_seed_now(secret("contraseña")).await.unwrap();
    let seed_file = app.config.seed_dir().join(keys::SEED_FILE_NAME);
    let before = std::fs::read(&seed_file).unwrap();

    assert_eq!(change("mala", "nueva").await.unwrap_err(), AppError::Core(CoreError::WrongPassword));
    assert_eq!(change("contraseña", "").await.unwrap_err(), AppError::Core(CoreError::EmptyPassword));
    assert_eq!(std::fs::read(&seed_file).unwrap(), before, "a failed attempt leaves the file untouched");

    change("contraseña", "nueva").await.unwrap();
    // The session stays open and usable (database and keys do not depend on the password).
    app.session().await.unwrap().plan().await.unwrap();
    app.lock().await.unwrap();
    assert_eq!(app.unlock(secret("contraseña")).await.unwrap_err(), AppError::Core(CoreError::WrongPassword));
    assert_eq!(change("nueva", "otra").await.unwrap_err(), AppError::Core(CoreError::NotUnlocked));
    app.unlock(secret("nueva")).await.unwrap();
    assert_eq!(app.reveal_seed(secret("nueva")).await.unwrap().phrase, phrase.phrase);
    app.shutdown().await;
}

/// Midway through a password change, locking is instant and the session waits for the change before closing, and app
/// exit waits for it: when `shutdown` returns the file is already the new one and no temp file is left.
#[tokio::test(flavor = "multi_thread")]
async fn lock_and_shutdown_respect_a_password_change_in_progress() {
    let dir = private_tempdir();
    let app = Arc::new(make_app(dir.path()).0);
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let seed_dir = app.config.seed_dir().to_path_buf();
    let before = std::fs::read(seed_dir.join(keys::SEED_FILE_NAME)).unwrap();
    let session = app.session().await.unwrap();

    // The test holds the turn: the change gets in (already counted as in flight) and waits in the queue.
    let turn = app.password_change.lock().await;
    let changing = tokio::spawn({
        let app = Arc::clone(&app);
        async move { app.change_password(secret("contraseña"), secret("nueva")).await }
    });
    while lock_usage(&session.usage).active.is_empty() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    app.lock().await.unwrap();
    assert!(!app.status().await.unlocked);
    assert!(app.closing_session().is_some(), "the session waits for the change before closing");
    drop(session);
    // Margin for the change to be queued (there is no await between counting the operation and asking for the turn).
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Releasing the turn hands it to the change, first in the queue; `shutdown` waits behind it.
    drop(turn);
    app.shutdown().await;
    let temporaries = std::fs::read_dir(&seed_dir)
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp"))
        .count();
    assert_eq!(temporaries, 0, "no temporary file is left");
    assert_ne!(std::fs::read(seed_dir.join(keys::SEED_FILE_NAME)).unwrap(), before);
    changing.await.unwrap().unwrap();
    assert!(keys::unlock(&seed_dir, "nueva").is_ok());
    assert_eq!(keys::unlock(&seed_dir, "contraseña").err(), Some(keys::KeyError::Locked));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_midnight_mail_still_works_and_chain_ops_fail_cleanly() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();

    assert_eq!(session.free_plan(1).await.unwrap_err(), AppError::Orch(OrchError::MidnightUnavailable));
    let plan = session.plan().await.unwrap();
    assert_eq!((plan.bonos.len(), plan.mailboxes, plan.aliases), (0, Quota { used: 0, limit: 0 }, Quota { used: 0, limit: 0 }));
    assert!(session.addresses().await.unwrap().is_empty());

    // The address exists (the message references it); the server does not, so sync fails harmlessly.
    let address = Address {
        addr_key: [7; 32],
        kind: SlotKind::Mailbox,
        n: 0,
        j: 0,
        display: "juan@nightmail.local".into(),
        name: Some("juan".into()),
        created_at: 1,
    };
    session.store.with(move |s| s.insert_address(&address)).await.unwrap();
    assert_eq!(session.addresses().await.unwrap()[0].display, "juan@nightmail.local");
    let new = NewMessage {
        addr_key: [7; 32],
        server_id: "m1".into(),
        received_at: 100,
        size_bucket: 1,
        raw: MIME.to_vec(),
        parsed: ParsedFields::default(),
    };
    let id = session.store.with(move |s| s.insert_message(&new)).await.unwrap().unwrap();
    let list = session.messages(MessageQuery::default()).await.unwrap();
    assert_eq!((list.len(), list[0].subject.as_deref()), (1, None));

    let detail = session.message(id).await.unwrap();
    assert_eq!(detail.summary.subject.as_deref(), Some("Pedido"));
    assert!(detail.text.as_deref().unwrap().contains("Gracias"));
    assert!(!detail.unreadable && !detail.truncated);
    // Stored without fields and read fine: the list now has them.
    let list = session.messages(MessageQuery::default()).await.unwrap();
    assert_eq!(list[0].subject.as_deref(), Some("Pedido"));

    session.set_flags(id, FlagsInput { is_read: Some(true), ..Default::default() }).await.unwrap();
    assert!(session.messages(MessageQuery::default()).await.unwrap()[0].is_read);
    assert_eq!(session.message(id + 1).await.unwrap_err(), AppError::Core(CoreError::NotFound));
    assert_eq!(session.set_flags(id + 1, FlagsInput::default()).await.unwrap_err(), AppError::Core(CoreError::NotFound));

    // In bulk: a missing id leaves nothing half-done; too many is `InvalidInput`; valid ones all change.
    let archive = || FlagsInput { archived: Some(true), ..Default::default() };
    assert_eq!(session.set_flags_many(vec![id, id + 1], archive()).await.unwrap_err(), AppError::Core(CoreError::NotFound));
    let inbox = || MessageQuery { archived: Some(false), ..Default::default() };
    assert_eq!(session.messages(inbox()).await.unwrap().len(), 1);
    let too_many = vec![id; MAX_BULK_IDS + 1];
    assert_eq!(session.set_flags_many(too_many, archive()).await.unwrap_err(), AppError::Core(CoreError::InvalidInput));
    session.set_flags_many(vec![id], archive()).await.unwrap();
    assert!(session.messages(inbox()).await.unwrap().is_empty());
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_midnight_the_sender_of_an_e2e_mail_is_looked_up_later() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();
    // "Unavailable", not "not registered": the mail waits instead of being marked unverified.
    let answer = SessionSenders(&session).resolve_sender(&[2; 32], "ana@nightmail.local").await;
    assert_eq!(answer, Err(DirectoryError::RegistryUnavailable));
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn abandon_address_hides_it_keeps_its_slot_and_stops_syncing_it() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();
    let address = |key: u8, kind, j| Address {
        addr_key: [key; 32],
        kind,
        n: 0,
        j,
        display: format!("a{key}@nightmail.local"),
        name: Some(format!("a{key}")),
        created_at: 1,
    };
    session.store.with(move |s| s.insert_address(&address(7, SlotKind::Mailbox, 0))).await.unwrap();
    session.store.with(move |s| s.insert_address(&address(8, SlotKind::Alias, 0))).await.unwrap();
    assert_eq!(session.addresses().await.unwrap().len(), 2);
    let key = hex::encode([7u8; 32]);

    session.abandon_address(key.clone()).await.unwrap();
    let left = session.addresses().await.unwrap();
    assert_eq!(left.iter().map(|a| a.display.as_str()).collect::<Vec<_>>(), ["a8@nightmail.local"]);
    let plan = session.plan().await.unwrap();
    assert_eq!((plan.mailboxes.used, plan.mailboxes_abandoned, plan.aliases.used, plan.aliases_abandoned), (1, 1, 1, 0));
    // Sync no longer requests it.
    let targets = session.targets().await.unwrap();
    assert_eq!(targets.len(), 1);
    let seen = wait_event(&events, |e| matches!(e, AppEvent::AddressesChanged)).await;
    assert_eq!(seen.iter().filter(|e| matches!(e, AppEvent::AddressesChanged)).count(), 1);

    // Repeating changes nothing and does not notify again. Missing or malformed: error.
    session.abandon_address(key).await.unwrap();
    assert_eq!(events.lock().unwrap().iter().filter(|e| matches!(e, AppEvent::AddressesChanged)).count(), 1);
    assert_eq!(session.abandon_address(hex::encode([9u8; 32])).await.unwrap_err(), AppError::Core(CoreError::NotFound));
    assert_eq!(session.abandon_address("zz".into()).await.unwrap_err(), AppError::Core(CoreError::InvalidInput));
    assert_eq!(session.abandon_address("11".repeat(33)).await.unwrap_err(), AppError::Core(CoreError::InvalidInput));
    assert_eq!(session.plan().await.unwrap().mailboxes_abandoned, 1);
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mail_of_an_abandoned_address_is_hidden_and_it_cannot_be_named() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();
    // A restored mailbox without a name (`used` slot) and an alias, each with an unread message.
    let mailbox = Address {
        addr_key: [7; 32],
        kind: SlotKind::Mailbox,
        n: 0,
        j: 0,
        display: String::new(),
        name: None,
        created_at: 1,
    };
    let alias = Address { addr_key: [8; 32], kind: SlotKind::Alias, display: "a8@nightmail.local".into(), ..mailbox.clone() };
    let key = crate::store::SlotKey { n: 0, kind: SlotKind::Mailbox, j: 0 };
    let used = crate::store::Slot {
        key,
        slot_nul: [5; 32],
        status: SlotStatus::Used,
        addr_key: Some([7; 32]),
        pending_name: None,
        attempts: 0,
        updated_at: 0,
    };
    session
        .store
        .with(move |s| {
            s.insert_address(&mailbox)?;
            s.insert_address(&alias)?;
            s.insert_slot(&used)
        })
        .await
        .unwrap();
    let message = |addr: u8, server_id: &str| NewMessage {
        addr_key: [addr; 32],
        server_id: server_id.into(),
        received_at: 100,
        size_bucket: 1,
        raw: MIME.to_vec(),
        parsed: ParsedFields::default(),
    };
    let (m7, m8) = (message(7, "m7"), message(8, "m8"));
    let hidden = session.store.with(move |s| s.insert_message(&m7)).await.unwrap().unwrap();
    session.store.with(move |s| s.insert_message(&m8)).await.unwrap();
    assert_eq!(session.messages(MessageQuery::default()).await.unwrap().len(), 2);

    session.abandon_address(hex::encode([7u8; 32])).await.unwrap();
    // Its mail no longer shows or counts as unread, and requesting it by its old id neither opens nor changes it.
    let list = session.messages(MessageQuery::default()).await.unwrap();
    assert_eq!(list.iter().map(|m| m.addr_key.as_str()).collect::<Vec<_>>(), [hex::encode([8u8; 32])]);
    assert_eq!(list.iter().filter(|m| !m.is_read).count(), 1);
    assert_eq!(session.message(hidden).await.unwrap_err(), AppError::Core(CoreError::NotFound));
    let read = || FlagsInput { is_read: Some(true), ..Default::default() };
    assert_eq!(session.set_flags(hidden, read()).await.unwrap_err(), AppError::Core(CoreError::NotFound));
    assert_eq!(session.set_flags_many(vec![hidden], read()).await.unwrap_err(), AppError::Core(CoreError::NotFound));
    // Nor can it be named (checked before touching Midnight, which is absent here).
    let named = session.provide_name(SlotId::from(key), "ana".into(), 1).await;
    assert_eq!(named.unwrap_err(), AppError::Core(CoreError::NotFound));
    app.shutdown().await;
}

/// Waits (at most 2 s) for an event matching `pred`.
async fn wait_event(events: &StdMutex<Vec<AppEvent>>, pred: impl Fn(&AppEvent) -> bool) -> Vec<AppEvent> {
    for _ in 0..100 {
        if events.lock().unwrap().iter().any(&pred) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    events.lock().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_leaves_recovery_pending_until_recover_succeeds() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    let phrase = app.create_seed_now(secret("uno")).await.unwrap();
    // A created profile is not marked as restored.
    assert_eq!(app.session().await.unwrap().restored().await.unwrap(), views::ProfileRestore::NotRestored);
    app.shutdown().await;

    let clean = private_tempdir();
    let (restored, events) = make_app(clean.path());
    let before = crate::orchestrator::ports::Env::now(&crate::orchestrator::ports::SystemEnv);
    restored.restore_seed(secret(&phrase.phrase), secret("dos")).await.unwrap();
    assert_eq!(restored.status().await, AppStatus { has_seed: true, network_chosen: true, unlocked: true });
    let session = restored.session().await.unwrap();
    // Restored: marked with the restore moment, before any mail is synced (sent mail and the read marks of older mail
    // depend on it).
    assert_ne!(session.restored().await.unwrap(), views::ProfileRestore::NotRestored);
    let at = session.store.with(|s| s.restored_at()).await.unwrap().unwrap();
    // No mail server here: the local clock, rounded down to the minute.
    assert_eq!(at % 60, 0);
    assert!(at >= before - 60 && at <= before + 60, "{at} vs {before}");
    // Not restored: no plan or addresses (slots already used on chain must not be spent).
    let pending = AppError::Core(CoreError::RecoveryPending);
    assert_eq!(session.free_plan(1).await.unwrap_err(), pending);
    assert_eq!(session.create_alias(2).await.unwrap_err(), pending);
    assert_eq!(session.create_mailbox("juan".into(), 3).await.unwrap_err(), pending);
    assert_eq!(restored.recover(4).await.unwrap_err(), AppError::Orch(OrchError::MidnightUnavailable));
    // Unlocking again retries the restore (not `resume`).
    restored.lock().await.unwrap();
    restored.unlock(secret("dos")).await.unwrap();
    // The mark is kept: unlocking does not change it.
    assert_eq!(restored.session().await.unwrap().store.with(|s| s.restored_at()).await.unwrap(), Some(at));
    let seen = wait_event(&events, |e| matches!(e, AppEvent::RecoverFailed { .. })).await;
    assert!(seen.contains(&AppEvent::RecoverFailed { error: OrchError::MidnightUnavailable }), "{seen:?}");
    assert!(!seen.iter().any(|e| matches!(e, AppEvent::ResumeFailed { .. })));
    restored.shutdown().await;

    let other = private_tempdir();
    let (bad, _) = make_app(other.path());
    let err = bad.restore_seed(secret("no es una frase"), secret("dos")).await.unwrap_err();
    assert_eq!(err, AppError::Core(CoreError::InvalidPhrase));
    assert_eq!(bad.status().await, AppStatus { has_seed: false, network_chosen: false, unlocked: false });
}

/// A sidecar over a registry that holds the free plan of whoever asks (the first leaf of its first bono) from the moment
/// the file named by its first argument exists: until then the indexer has not reached that block. It writes one byte
/// to that file's name plus `.searches` for each search of the chain (`Orchestrator::recover`).
const LATE_PLAN_SIDECAR: &str = r#"
import { createHash } from 'node:crypto';
import { createInterface } from 'node:readline';
import { appendFileSync, existsSync } from 'node:fs';
const [file, protocolVersion] = process.argv.slice(2);
const methods = ['contract.hashes', 'contract.snapshot', 'contract.findBonos', 'contract.proveCall', 'chain.head',
  'wallet.open', 'wallet.close', 'wallet.sync', 'wallet.faucet', 'wallet.buyBono', 'wallet.releasePurchase'];
const answer = (id, body) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, ...body }) + '\n');
const ops = new Map();
let secret;
const hash = (op) => {
  if (op.op === 'idK') secret ??= op.s;
  const value = createHash('sha256').update(JSON.stringify(op)).digest('hex');
  ops.set(value, op);
  return value;
};
const issued = (leaf) => {
  const { id, plan, validUntil } = ops.get(leaf);
  const { s, k } = ops.get(id);
  return s === secret && k === 0 && plan === 'free' && validUntil === 2;
};
createInterface({ input: process.stdin }).on('line', (line) => {
  const { id, method, params } = JSON.parse(line);
  if (id === undefined) return;
  const shown = existsSync(file);
  if (method === 'initialize') return answer(id, { result: { protocolVersion, sidecarVersion: '0.0.0-test', methods } });
  if (method === 'contract.hashes') {
    // How each search of the chain starts: the first leaf of many bonos.
    const [{ op, k }] = params.ops;
    if (op === 'idK' && k === 0 && params.ops.length > 2) appendFileSync(`${file}.searches`, '.');
    return answer(id, { result: { ctx: '00', results: params.ops.map(hash) } });
  }
  if (method === 'contract.findBonos') {
    const positions = params.leaves.map((leaf) => (shown && issued(leaf) ? 0 : null));
    return answer(id, { result: { blockHeight: 10, leafCount: shown ? 1 : 0, period: 1, positions } });
  }
  if (method === 'contract.snapshot') {
    return answer(id, { result: {
      blockHeight: 10, blockHash: '00'.repeat(32), blockTimestamp: Date.now(), price: '1', oldPrices: [],
      bonos: { leafCount: shown ? 1 : 0, root: '0' }, period: 1, totals: { slotNullifiers: 0, addresses: 0 },
      slotNullifiers: [], addresses: [], next: null,
    } });
  }
  answer(id, { error: { code: -32000, message: 'not here' } });
});
"#;

/// A profile restored seconds after its plan was issued elsewhere, on [`LATE_PLAN_SIDECAR`]: the restore ends well
/// without the plan, and the search that follows finds it and tells the UI, with no unlock in between. Locked before
/// that search and opened again, it still runs.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_restore_did_not_find_yet_is_found_soon_after_without_unlocking_again() {
    tokio::join!(plan_found_after_a_restore(false), plan_found_after_a_restore(true));
}

async fn plan_found_after_a_restore(locks: bool) {
    use crate::mail::test_server::{Reply, Request, TestServer};

    let events = Arc::new(StdMutex::new(Vec::new()));
    let announced = || events.lock().unwrap().iter().filter(|e| matches!(e, AppEvent::AddressesChanged)).count();
    let (dir, sidecar_dir) = (private_tempdir(), tempfile::tempdir().unwrap());
    let (script, plan) = (sidecar_dir.path().join("sidecar.mjs"), sidecar_dir.path().join("plan"));
    let searches = || std::fs::read(sidecar_dir.path().join("plan.searches")).map_or(0, |s| s.len());
    std::fs::write(&script, LATE_PLAN_SIDECAR).unwrap();
    let launch = crate::supervisor::SidecarConfig {
        program: "node".into(),
        args: vec![
            script.to_string_lossy().into_owned(),
            plan.to_string_lossy().into_owned(),
            crate::protocol::PROTOCOL_VERSION.into(),
        ],
        working_dir: sidecar_dir.path().to_path_buf(),
    };
    // It has no time to tell and no mail: only so that nothing waits for it.
    let server = TestServer::start(|_: &Request| Reply::new(404)).await;
    let times = [Duration::from_secs(5), Duration::from_secs(8)];
    let config = config_on(dir.path(), &format!("http://{}", server.base.host()));
    let config = AppConfig { search_again: times, ..config };
    let supervisor = Arc::new(SidecarSupervisor::new(Ok(launch), InitializeParams::new(config.network, false)));
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let seen = Arc::clone(&events);
    let app = App::new(config, supervisor, transport, Arc::new(move |e| seen.lock().unwrap().push(e)));

    let phrase = format!("{} art", ["abandon"; 23].join(" "));
    app.restore_seed(secret(&phrase), secret("uno")).await.unwrap();
    assert_eq!(app.recover(1).await.unwrap(), crate::recovery::RecoveryReport::default(), "nothing yet");
    assert_eq!(announced(), 1, "a finished restore: plan and addresses are read again");
    if locks {
        app.lock().await.unwrap();
        app.unlock(secret("uno")).await.unwrap();
        // The search of the unlock itself comes too soon as well.
        wait_long(|| searches() == 2).await;
    }
    assert!(app.session().await.unwrap().plan().await.unwrap().bonos.is_empty());
    std::fs::write(&plan, b"").unwrap();
    wait_long(|| announced() == 2).await;
    let session = app.session().await.unwrap();
    assert_eq!(session.plan().await.unwrap().bonos.len(), 1, "the plan, and no address");
    assert!(session.store.list_addresses().unwrap().is_empty());
    // The second search finds nothing new and says nothing; there is no third.
    if !locks {
        wait_long(|| searches() == 3).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!((searches(), announced()), (3, 2));
    }
    drop(session);
    app.shutdown().await;
}

fn resume_failures(events: &StdMutex<Vec<AppEvent>>) -> usize {
    events.lock().unwrap().iter().filter(|e| matches!(e, AppEvent::ResumeFailed { .. })).count()
}

/// Waits (at most 2 s) until `done` holds.
async fn wait_until(done: impl Fn() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Like [`wait_until`], up to 10 s: for nominal waits of hundreds of ms on a loaded machine. It only extends the
/// deadline; the tests' timing bounds are unchanged. Past 10 s it fails the test, saying so.
async fn wait_long(done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("wait_long: the condition did not hold within 10 s");
}

/// A half-done alias in the store (as if the app had closed midway).
async fn half_done_alias(session: &Session) {
    let slot = crate::store::Slot {
        key: crate::store::SlotKey { n: 0, kind: SlotKind::Alias, j: 0 },
        slot_nul: [7; 32],
        status: SlotStatus::Reserving,
        addr_key: None,
        pending_name: None,
        attempts: 0,
        updated_at: 0,
    };
    session.store.with(move |s| s.insert_slot(&slot)).await.unwrap();
}

/// With nothing half-done, the `resume` turn at unlock does not call Midnight and reports no failure. (The wallet
/// check at session open is apart: see `create_and_restore_start_the_wallet_check_and_say_nothing_without_midnight`.)
#[tokio::test(flavor = "multi_thread")]
async fn without_pending_work_the_resume_turn_does_not_call_midnight() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    app.lock().await.unwrap();
    app.unlock(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    // The requested turn (at unlock, or "Retry now") still yields an empty report: the UI clears the old notice and
    // the button does not stay on "Retrying…".
    let empty = AppEvent::Resumed { report: ResumeReport::default() };
    wait_until(|| events.lock().unwrap().contains(&empty)).await;
    wait_until(|| !session.resume_state().running).await;
    assert!(!session.resume_state().running, "nothing half-done: the loop ends");
    assert_eq!(resume_failures(&events), 0, "with no work, Midnight is not called and no failure is reported");
    assert_eq!(events.lock().unwrap().iter().filter(|e| **e == empty).count(), 1);
    session.resume_now();
    wait_until(|| events.lock().unwrap().iter().filter(|e| **e == empty).count() == 2).await;
    assert_eq!(events.lock().unwrap().iter().filter(|e| **e == empty).count(), 2, "'Retry now' with nothing to do");
    app.shutdown().await;
}

fn background_sync_events(events: &StdMutex<Vec<AppEvent>>) -> Vec<AppEvent> {
    let ours = |e: &&AppEvent| matches!(e, AppEvent::WalletBackgroundSync { .. } | AppEvent::WalletBackgroundSyncEnded);
    events.lock().unwrap().iter().filter(ours).cloned().collect()
}

/// The wallet sync at session open has its own events for the UI, apart from the operations the UI starts: its
/// percentage and its end. Its other stages are not shown; the other operations go through as before.
#[test]
fn the_wallet_sync_at_open_has_its_own_events() {
    let ours = |progress| OrchEvent::Progress(ProgressEvent { op: BACKGROUND_OP, progress });
    let syncing = |percent| Progress::WalletSyncing { percent };
    assert_eq!(app_event(ours(syncing(None))), Some(AppEvent::WalletBackgroundSync { percent: None }));
    assert_eq!(app_event(ours(syncing(Some(42)))), Some(AppEvent::WalletBackgroundSync { percent: Some(42) }));
    assert_eq!(app_event(ours(Progress::Retrying)), None, "only logged");
    assert_eq!(app_event(OrchEvent::Ended(BACKGROUND_OP)), Some(AppEvent::WalletBackgroundSyncEnded));
    assert_eq!(app_event(OrchEvent::Ended(7)), None);
    let user = ProgressEvent { op: 7, progress: syncing(Some(42)) };
    assert_eq!(app_event(OrchEvent::Progress(user)), Some(AppEvent::Progress { event: user }));
    assert_eq!(app_event(OrchEvent::PendingChanged), Some(AppEvent::PendingChanged));
}

/// A background sync that finished well gives the UI the balance it read (the payment token, and whether this network
/// has the faucet), so the wallet card fills in by itself. A failed one gives nothing.
#[test]
fn the_background_sync_hands_its_balance_to_the_ui() {
    use crate::protocol::TokenBalance;
    let token = TestToken { address: "aa".into(), color: "c0".into() };
    let balance = WalletBalance { synced: true, tokens: vec![TokenBalance { color: "C0".into(), amount: "40".into() }] };
    let wallet = |token: &str, faucet| AppEvent::WalletBackgroundSynced { wallet: WalletView { token: token.into(), faucet } };
    assert_eq!(background_wallet(&Ok(balance.clone()), Some(&token)), Some(wallet("40", true)));
    assert_eq!(background_wallet(&Ok(balance), None), Some(wallet("0", false)));
    assert_eq!(background_wallet(&Err(OrchError::MidnightUnavailable), Some(&token)), None);
}

/// A new or restored profile also starts the background wallet check (not only an unlock): here Midnight is asked
/// for (a sidecar that cannot start), and without it nothing is said to the UI.
#[tokio::test(flavor = "multi_thread")]
async fn create_and_restore_start_the_wallet_check_and_say_nothing_without_midnight() {
    use crate::supervisor::{SidecarConfig, SidecarStatus};

    let missing = SidecarConfig {
        program: "/nonexistent/nightmail-no-node".into(),
        args: vec![],
        working_dir: std::env::temp_dir(),
    };
    let created = private_tempdir();
    let (app, sidecar, events) = app_on_sidecar(created.path(), missing.clone());
    let phrase = app.create_seed_now(secret("uno")).await.unwrap();
    wait_until_async(|| async { sidecar.status().await != SidecarStatus::NotStarted }).await;
    assert_eq!(sidecar.status().await, SidecarStatus::Down { failures: 1 }, "create asks for Midnight");
    assert!(background_sync_events(&events).is_empty(), "without Midnight, silent");
    app.shutdown().await;

    let restored = private_tempdir();
    let (app, sidecar, events) = app_on_sidecar(restored.path(), missing);
    app.restore_seed(secret(&phrase.phrase), secret("dos")).await.unwrap();
    wait_until_async(|| async { sidecar.status().await != SidecarStatus::NotStarted }).await;
    assert_eq!(sidecar.status().await, SidecarStatus::Down { failures: 1 }, "restore asks for Midnight");
    assert!(background_sync_events(&events).is_empty(), "without Midnight, silent");
    app.shutdown().await;
}

/// With Midnight available (the real sidecar), creating and restoring a profile start the background wallet sync and
/// tell the UI. Every Midnight address is a closed local port: nothing leaves the machine and the wallet never syncs,
/// so only the start is checked.
#[tokio::test(flavor = "multi_thread")]
async fn create_and_restore_start_the_background_wallet_sync_with_midnight() {
    use crate::supervisor::SidecarConfig;

    let started = AppEvent::WalletBackgroundSync { percent: None };
    let created = private_tempdir();
    let (app, _, events) = app_on_sidecar(created.path(), SidecarConfig::dev());
    let phrase = app.create_seed_now(secret("uno")).await.unwrap();
    wait_for_sidecar(|| events.lock().unwrap().contains(&started)).await;
    assert_eq!(background_sync_events(&events).first(), Some(&started), "a new profile");
    app.shutdown().await;

    let restored = private_tempdir();
    let (app, _, events) = app_on_sidecar(restored.path(), SidecarConfig::dev());
    app.restore_seed(secret(&phrase.phrase), secret("dos")).await.unwrap();
    wait_for_sidecar(|| events.lock().unwrap().contains(&started)).await;
    assert_eq!(background_sync_events(&events).first(), Some(&started), "a restored profile");
    app.shutdown().await;
}

/// Like [`wait_long`], up to 60 s: the start of the real sidecar (Node loading the Midnight SDK) is what the tests
/// with Midnight wait for, and on a loaded machine it can take longer than 10 s. Only the deadline is longer; past it
/// the test fails, saying so.
async fn wait_for_sidecar(done: impl Fn() -> bool) {
    for _ in 0..3000 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("wait_for_sidecar: the condition did not hold within 60 s");
}

/// Locking while the background wallet sync runs (the real sidecar, whose Midnight never answers, so the sync is
/// still running): nothing is busy, so the lock is not refused and does not ask, and the UI is told no end of the sync
/// (it forgets the sync itself on lock, `clearSession` in `useCoreEvents.ts`).
#[tokio::test(flavor = "multi_thread")]
async fn locking_mid_background_sync_is_not_refused_and_sends_no_end() {
    use crate::supervisor::SidecarConfig;

    let dir = private_tempdir();
    let (app, _, events) = app_on_sidecar(dir.path(), SidecarConfig::dev());
    app.create_seed_now(secret("uno")).await.unwrap();
    let started = AppEvent::WalletBackgroundSync { percent: None };
    wait_for_sidecar(|| events.lock().unwrap().contains(&started)).await;
    assert_eq!(background_sync_events(&events), vec![started], "still running");
    assert_eq!((app.busy_kind(), app.session_busy()), (None, false), "the exit does not ask either");
    tokio::time::timeout(std::time::Duration::from_secs(30), app.lock()).await.expect("not stuck").unwrap();
    assert!(!app.status().await.unlocked);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!events.lock().unwrap().contains(&AppEvent::WalletBackgroundSyncEnded), "no end on lock");
    app.shutdown().await;
}

/// App on the local network (with contract and issuer key, so the orchestrator can start) on this sidecar, whose
/// Midnight addresses are all a closed local port.
pub(crate) fn app_on_sidecar(
    dir: &std::path::Path,
    launch: crate::supervisor::SidecarConfig,
) -> (App, Arc<SidecarSupervisor>, Arc<StdMutex<Vec<AppEvent>>>) {
    let env = |name: &str| match name {
        "NIGHTMAIL_REGISTRY_ADDRESS" => Some(R.to_string()),
        "NIGHTMAIL_ISSUER_RECEIPT_KEY" => Some(KEY.to_string()),
        "NIGHTMAIL_API_URL" | "NIGHTMAIL_RELAYER_URL" | "NIGHTMAIL_ISSUER_URL" => Some(CLOSED.to_string()),
        _ => None,
    };
    let config = AppConfig::new(Network::Undeployed, dir.to_path_buf(), env, None).unwrap();
    let mut init = InitializeParams::new(config.network, false);
    init.endpoints.proof_server = CLOSED.into();
    init.endpoints.indexer = CLOSED.into();
    init.endpoints.indexer_ws = CLOSED.replace("http:", "ws:");
    init.endpoints.node = CLOSED.replace("http:", "ws:");
    let sidecar = Arc::new(SidecarSupervisor::new(Ok(launch), init));
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let events = Arc::new(StdMutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    let app = App::new(config, Arc::clone(&sidecar), transport, Arc::new(move |e| seen.lock().unwrap().push(e)));
    (app, sidecar, events)
}

/// Like [`wait_long`], with an async condition.
async fn wait_until_async<F: std::future::Future<Output = bool>>(done: impl Fn() -> F) {
    for _ in 0..500 {
        if done().await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("wait_until_async: the condition did not hold within 10 s");
}

/// The end of the background wallet sync reaches the UI even if the check panics, so its percentage does not stay
/// on screen until the next lock.
#[tokio::test(flavor = "multi_thread")]
async fn the_background_sync_says_it_ended_even_if_it_panics() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let panicked = tokio::spawn(async move {
        let _ended = BackgroundSyncEnd(session);
        panic!("a check that panics");
    })
    .await;
    assert!(panicked.is_err_and(|e| e.is_panic()));
    wait_long(|| events.lock().unwrap().contains(&AppEvent::WalletBackgroundSyncEnded)).await;
    app.shutdown().await;
}

/// While the session is closing the end of the background sync is not sent (its task is aborted then, and the UI
/// forgets the sync on lock); otherwise it is. Events reach the UI in order, so a single end means the first was not
/// sent.
#[tokio::test(flavor = "multi_thread")]
async fn the_background_sync_end_is_not_sent_while_the_session_closes() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let ended = |events: &StdMutex<Vec<AppEvent>>| {
        events.lock().unwrap().iter().filter(|e| **e == AppEvent::WalletBackgroundSyncEnded).count()
    };
    session.stop.send_replace(true);
    drop(BackgroundSyncEnd(Arc::clone(&session)));
    session.stop.send_replace(false);
    drop(BackgroundSyncEnd(Arc::clone(&session)));
    wait_long(|| ended(&events) > 0).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(ended(&events), 1, "only the one dropped outside a close");
    app.shutdown().await;
}

/// If a failure notice is left with no work behind it (the user finished or abandoned the slot), the next turn
/// clears it with an empty report and the loop ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_resume_notice_is_cleared_when_nothing_is_left() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    half_done_alias(&session).await;
    session.resume_now();
    wait_until(|| resume_failures(&events) >= 1).await;
    let key = crate::store::SlotKey { n: 0, kind: SlotKind::Alias, j: 0 };
    assert!(session.store.with(move |s| s.abandon_reserving_slot(key, 0)).await.unwrap());
    wait_until(|| !session.resume_state().running).await;
    let seen = events.lock().unwrap().clone();
    assert_eq!(seen.last(), Some(&AppEvent::Resumed { report: ResumeReport::default() }), "{seen:?}");
    app.shutdown().await;
}

/// Every turn with a result announces itself first (`resumeStarted`), and each start notice is followed by its result
/// before the next one, so the UI knows when a turn is running, even one requested elsewhere (otherwise the notice
/// stayed unchanged after "Retry now" while the turn was already running).
#[tokio::test(flavor = "multi_thread")]
async fn every_resume_turn_announces_its_start_before_its_result() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    // With nothing unfinished, the requested turn still announces its start.
    session.resume_now();
    wait_until(|| !session.resume_state().running).await;
    half_done_alias(&session).await;
    session.resume_now();
    wait_until(|| resume_failures(&events) >= 1).await;
    let seen: Vec<AppEvent> = events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, AppEvent::ResumeStarted | AppEvent::Resumed { .. } | AppEvent::ResumeFailed { .. }))
        .cloned()
        .collect();
    assert!(seen.len() >= 4, "{seen:?}");
    let mut running = false;
    for e in &seen {
        let started = *e == AppEvent::ResumeStarted;
        assert_ne!(started, running, "start and result alternate, beginning with start: {seen:?}");
        running = started;
    }
    app.shutdown().await;
}

/// A turn cut short by a panic does not leave the UI on "Retrying…" (it sends a result). Cut short by the session
/// closing, it sends nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_cut_short_still_sends_a_result_unless_the_session_is_closing() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    wait_until(|| !session.resume_state().running).await;
    let cut = AppEvent::ResumeFailed { error: OrchError::Internal };
    let guard = |in_turn| ResumeRunning { session: Arc::clone(&session), armed: false, in_turn };
    drop(guard(false));
    assert!(!events.lock().unwrap().contains(&cut), "between rounds there is nothing to close");
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _running = guard(true);
        panic!("round cut short");
    }));
    assert!(panicked.is_err());
    assert_eq!(events.lock().unwrap().iter().filter(|e| **e == cut).count(), 1);
    session.stop.send_replace(true);
    drop(guard(true));
    assert_eq!(events.lock().unwrap().iter().filter(|e| **e == cut).count(), 1, "closing: nothing");
    app.shutdown().await;
}

/// The wait of ladder step `attempt` in tests.
fn step(attempt: usize) -> Duration {
    RESUME_SECOND * resume_retry_delay_s(attempt) as u32
}

/// Times of the `resumeFailed` events.
fn failure_times(events: &StdMutex<Vec<(Instant, AppEvent)>>) -> Vec<Instant> {
    let events = events.lock().unwrap();
    events.iter().filter(|(_, e)| matches!(e, AppEvent::ResumeFailed { .. })).map(|(t, _)| *t).collect()
}

/// A failed user operation starts the retry in waiting mode (first ladder step) and, with the loop already alive,
/// neither advances nor resets its ladder. Something that leaves nothing unfinished does not start it.
#[tokio::test(flavor = "multi_thread")]
async fn an_operation_failure_waits_for_the_ladder_and_never_advances_it() {
    let dir = private_tempdir();
    let (app, events) = make_timed_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    half_done_alias(&session).await;
    for error in [OrchError::Busy, OrchError::NameTaken] {
        session.retry_later_if_needed::<()>(&Err(AppError::Orch(error)));
    }
    assert!(!session.resume_state().running, "busy or a taken name leave nothing half-done");
    let start = Instant::now();
    session.retry_later_if_needed::<()>(&Err(AppError::Orch(OrchError::StillPending)));
    assert!(session.resume_state().running, "starts in the waiting state");
    wait_long(|| !failure_times(&events).is_empty()).await;
    let first = failure_times(&events)[0];
    assert!(first - start >= step(0), "no immediate round: {:?}", first - start);
    // Another failure while waiting for the second step: it does not advance it.
    session.retry_later_if_needed::<()>(&Err(AppError::Orch(OrchError::StillPending)));
    wait_long(|| failure_times(&events).len() >= 2).await;
    let times = failure_times(&events);
    assert!(times[1] - times[0] >= step(1), "{:?}", times[1] - times[0]);
    app.shutdown().await;
}

/// The loop climbs the ladder (each wait longer than the previous) and "Retry now" resets it.
#[tokio::test(flavor = "multi_thread")]
async fn the_loop_climbs_the_ladder_and_a_request_restarts_it() {
    let dir = private_tempdir();
    let (app, events) = make_timed_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    half_done_alias(&app.session().await.unwrap()).await;
    app.lock().await.unwrap();
    app.unlock(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    wait_long(|| failure_times(&events).len() >= 3).await;
    session.resume_now();
    wait_long(|| failure_times(&events).len() >= 5).await;
    let t = failure_times(&events);
    assert!(t.len() >= 5, "{t:?}");
    assert!(t[1] - t[0] >= step(0) && t[2] - t[1] >= step(1), "{:?} {:?}", t[1] - t[0], t[2] - t[1]);
    assert!(t[3] - t[2] < step(2), "the request does not wait for the step");
    let after = t[4] - t[3];
    assert!(after >= step(0) && after < step(2), "the backoff ladder goes back to the first step: {after:?}");
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unlock_resumes_in_background_and_retries_while_midnight_is_down() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    half_done_alias(&app.session().await.unwrap()).await;
    app.lock().await.unwrap();
    app.unlock(secret("clave")).await.unwrap();
    let seen = wait_event(&events, |e| matches!(e, AppEvent::ResumeFailed { .. })).await;
    assert!(seen.contains(&AppEvent::ResumeFailed { error: OrchError::MidnightUnavailable }), "{seen:?}");
    // Midnight may come back: the loop stays alive (waiting for its step) and "Retry now" advances it.
    let session = app.session().await.unwrap();
    assert!(session.resume_state().running, "retryable failure: the loop goes on");
    let before = resume_failures(&events);
    session.resume_now();
    wait_until(|| resume_failures(&events) > before).await;
    assert!(resume_failures(&events) > before, "one more round, without waiting for the ladder");
    assert!(session.resume_state().running);
    assert_eq!(session.pending_slots().await.unwrap_err(), AppError::Orch(OrchError::MidnightUnavailable));
    app.shutdown().await;
    wait_until(|| !session.resume_state().running).await;
    assert!(!session.resume_state().running, "the aborted task releases the flag");
    let closed = resume_failures(&events);
    session.resume_now();
    session.resume_later();
    tokio::time::sleep(step(0) + Duration::from_millis(100)).await;
    assert_eq!(resume_failures(&events), closed, "with the session closed nothing starts");
    assert!(!session.resume_state().running);
}

#[tokio::test(flavor = "multi_thread")]
async fn no_task_escapes_a_session_that_is_closing() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    half_done_alias(&session).await;
    // Race: `close` has already set `stop` (and aborted the tasks) but `usage.closed` is not visible yet.
    session.stop.send_replace(true);
    session.resume_now();
    assert!(!session.resume_state().running, "not launched: the guard cleared the flag");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(resume_failures(&events), 0);
    app.shutdown().await;
}

/// A relayer that is not serving (`503`) until `up`, then answers (`405`, as to a `GET`), and when it answered each
/// check: whether it was serving, and the moment, taken by the server itself (what the tests measure from).
async fn relayer_coming_back(
    up: &Arc<std::sync::atomic::AtomicBool>,
) -> (crate::mail::test_server::TestServer, Arc<StdMutex<Vec<(Instant, bool)>>>) {
    use crate::mail::test_server::{Reply, TestServer};
    let answered = Arc::new(StdMutex::new(Vec::new()));
    let (serving, log) = (Arc::clone(up), Arc::clone(&answered));
    let server = TestServer::start(move |r| {
        let serving = serving.load(std::sync::atomic::Ordering::SeqCst);
        if r.target == RELAYER_PING {
            log.lock().unwrap().push((Instant::now(), serving));
        }
        Reply::new(if serving { 405 } else { 503 })
    })
    .await;
    (server, answered)
}

/// When the relayer of [`relayer_coming_back`] first answered a check `serving` (or not).
fn first_answer(answered: &StdMutex<Vec<(Instant, bool)>>, serving: bool) -> Option<Instant> {
    answered.lock().unwrap().iter().find(|(_, up)| *up == serving).map(|(at, _)| *at)
}

/// While our server is not serving there are no turns (and no proofs), not even at ladder times; as soon as it
/// answers (the same check as the service status), one turn right away.
#[tokio::test(flavor = "multi_thread")]
async fn with_our_server_down_the_loop_waits_for_it_and_resumes_as_soon_as_it_answers() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let up = Arc::new(AtomicBool::new(false));
    let (server, answered) = relayer_coming_back(&up).await;
    let dir = private_tempdir();
    let (app, events) = make_quiet_timed_app_on(dir.path(), &format!("http://{}", server.base.host()));
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    half_done_alias(&session).await;
    session.retry_later_if_needed::<()>(&Err(AppError::Orch(OrchError::ServerUnreachable)));
    assert!(session.resume_state().running);
    // Several checks (one per `SERVER_POLL_S`) and longer than the second step: no turn.
    let polls = || server.requests().iter().filter(|r| r.target == RELAYER_PING).count();
    wait_long(|| polls() >= 4).await;
    tokio::time::sleep(step(0) + step(1)).await;
    assert!(polls() >= 4, "checks whether it answers: {}", polls());
    assert_eq!(failure_times(&events).len(), 0, "no rounds while the server is down");
    up.store(true, Ordering::SeqCst);
    wait_long(|| !failure_times(&events).is_empty()).await;
    let first = failure_times(&events)[0];
    let back = first_answer(&answered, true).unwrap();
    assert!(first - back < step(0), "once it answers, a round right away: {:?}", first - back);
    let others: Vec<String> = server.requests().into_iter().map(|r| r.target).filter(|t| t != RELAYER_PING).collect();
    assert!(others.is_empty(), "only the relayer is checked: {others:?}");
    app.shutdown().await;
}

/// An operation failing because the server is not serving, with the loop alive and waiting on a long step, switches
/// it to checking the server (every `SERVER_POLL_S`), and as soon as it answers, one turn right away.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_failure_moves_a_waiting_loop_from_the_ladder_to_the_server_check() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let up = Arc::new(AtomicBool::new(false));
    let (server, answered) = relayer_coming_back(&up).await;
    let dir = private_tempdir();
    let (app, events) = make_quiet_timed_app_on(dir.path(), &format!("http://{}", server.base.host()));
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    half_done_alias(&session).await;
    // A failure not caused by the server: the loop starts at the first step (without checking the server), runs its
    // turn (which fails: no Midnight) and waits for the second step.
    session.retry_later_if_needed::<()>(&Err(AppError::Orch(OrchError::StillPending)));
    wait_long(|| !failure_times(&events).is_empty()).await;
    let targets: Vec<String> = server.requests().into_iter().map(|r| r.target).collect();
    assert!(targets.is_empty(), "{targets:?}");
    let first = failure_times(&events)[0];
    session.retry_later_if_needed::<()>(&Err(AppError::Orch(OrchError::ServiceUnavailable)));
    wait_long(|| first_answer(&answered, false).is_some()).await;
    // The second step ends `step(1)` after the first turn at the soonest: a check before then did not wait for it.
    let checked = first_answer(&answered, false).unwrap() - first;
    assert!(checked < step(1), "switches to checking the server without waiting for the step: {checked:?}");
    up.store(true, Ordering::SeqCst);
    wait_long(|| failure_times(&events).len() >= 2).await;
    let second = failure_times(&events)[1];
    let back = first_answer(&answered, true).unwrap();
    assert!(second - back < step(0), "once it answers, a round right away: {:?}", second - back);
    app.shutdown().await;
}

/// With the server answering, repeated "server" failures of operations wake the loop but do not reset its step: the
/// turn comes on time.
#[tokio::test(flavor = "multi_thread")]
async fn repeated_server_failures_do_not_postpone_the_next_turn() {
    use crate::mail::test_server::{Reply, TestServer};
    let server = TestServer::start(|_| Reply::new(405)).await;
    let dir = private_tempdir();
    let (app, events) = make_timed_app_on(dir.path(), &format!("http://{}", server.base.host()));
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    half_done_alias(&session).await;
    session.retry_later_if_needed::<()>(&Err(AppError::Orch(OrchError::StillPending)));
    wait_long(|| !failure_times(&events).is_empty()).await;
    let first = failure_times(&events)[0];
    // For longer than the second step, a "server" failure every so often.
    while first.elapsed() < step(1) + step(0) {
        session.retry_later_if_needed::<()>(&Err(AppError::Orch(OrchError::ServiceUnavailable)));
        tokio::time::sleep(step(0) / 4).await;
    }
    let times = failure_times(&events);
    assert!(times.len() >= 2, "the second step's round arrived: {times:?}");
    assert!(times[1] - first < step(1) + step(0), "{:?}", times[1] - first);
    app.shutdown().await;
}

#[test]
fn resume_retry_waits_grow_slowly_and_stay_at_thirty_minutes() {
    let secs: Vec<u64> = (0..6).map(resume_retry_delay_s).collect();
    assert_eq!(secs, [120, 300, 900, 1800, 1800, 1800]);
}

#[test]
fn the_wait_respects_the_server_and_the_purchase_cleanup() {
    let hint = |not_before_s, due_in_s| RetryHint { pending: true, not_before_s, due_in_s, ..RetryHint::default() };
    assert_eq!(resume_wait_s(0, RetryHint::default()), 120);
    assert_eq!(resume_wait_s(0, hint(3600, None)), 3600, "what the relayer asked for");
    assert_eq!(resume_wait_s(3, hint(60, None)), 1800, "never before the step");
    assert_eq!(resume_wait_s(3, hint(0, Some(700))), 700, "the round that closes the purchase comes on time");
    assert_eq!(resume_wait_s(0, hint(0, Some(0))), 120, "already due (could not close): the ladder goes on (V1)");
}

/// An expired purchase the turn cannot close (here a payment in flight holds the bono lock) gives `due_in_s = 0`;
/// later turns follow the ladder instead of running once per second.
#[tokio::test(flavor = "multi_thread")]
async fn an_expired_purchase_that_cannot_close_does_not_spin_the_loop() {
    use crate::orchestrator::fakes::{PRICE, harness};
    use crate::rpc::RpcError;
    let h = harness().await;
    h.world.lock().unwrap().script_buy.extend([RpcError::Timeout, RpcError::Timeout, RpcError::Timeout]);
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    h.env.now.fetch_add(40 * 60, std::sync::atomic::Ordering::SeqCst);
    let _paying = h.orch.bono_lock(crate::orchestrator::BusyKind::Payment).unwrap();
    let report = h.orch.resume().await.unwrap();
    assert_eq!(report.bonos_error, Some(OrchError::Busy));
    assert_eq!(report.retry.due_in_s, Some(0), "due and not closed");
    let waits: Vec<u64> = (0..5).map(|attempt| resume_wait_s(attempt, report.retry)).collect();
    assert_eq!(waits, [120, 300, 900, 1800, 1800]);
}

/// A request found by the turn as it starts (the wait expired just as `resume_now` arrived) counts as requested,
/// exactly once; a `resume_later` notice does not.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_found_at_the_start_of_a_turn_counts_as_asked() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    session.resume_state().later = true;
    assert!(!session.clear_resume_marks(), "`later` is not a request");
    session.resume_state().requested = true;
    assert!(session.clear_resume_marks());
    assert!(!session.clear_resume_marks(), "handled");
    app.shutdown().await;
}

/// Locking is instant even with operations in flight (the reads a sync round sets off): the app is locked at once, no
/// operation gets in any more, and the session closes once those in flight end, its keys gone with it.
#[tokio::test(flavor = "multi_thread")]
async fn lock_is_instant_with_operations_in_flight_and_a_locked_session_is_not_reused() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let keys = Arc::downgrade(&session.keys);
    let reads = [session.enter("messages").unwrap(), session.enter("plan").unwrap()];
    let started = Instant::now();
    app.lock().await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(500), "not refused, not waited for: {:?}", started.elapsed());
    assert!(!app.status().await.unlocked);
    // A command that took the session before the lock no longer gets in.
    assert_eq!(session.plan().await.unwrap_err(), AppError::Core(CoreError::NotUnlocked));
    assert_eq!(session.free_plan(1).await.unwrap_err(), AppError::Core(CoreError::NotUnlocked));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!lock_usage(&session.usage).closed, "still letting the operations in flight finish");
    drop(reads);
    tokio::time::timeout(Duration::from_secs(5), app.wait_closed()).await.expect("closes once they end");
    assert!(lock_usage(&session.usage).closed);
    drop(session);
    assert!(eventually(|| keys.upgrade().is_none()).await, "the keys are gone");
    app.lock().await.unwrap(); // no session: nothing to do
    app.shutdown().await;
}

/// An operation held in flight on `session` (for tests outside this module).
pub(crate) fn in_flight<'a>(session: &'a Session, name: &'static str) -> OpGuard<'a> {
    session.enter(name).unwrap()
}

/// A payment in flight in `app`'s open session, held as `pay_shielded` holds it (the operation and the wallet's payment
/// lock, which needs a real sidecar), until the returned sender is used or dropped. Also returns whether that session's
/// keys are gone (for tests outside this module).
pub(crate) async fn payment_in_flight(
    app: &App,
) -> (tokio::sync::oneshot::Sender<()>, impl Fn() -> bool + Send + Sync + 'static) {
    let session = app.session().await.unwrap();
    let keys = Arc::downgrade(&session.keys);
    let orch = session.orchestrator().await.expect("the dev sidecar answers its handshake");
    let (end, ended) = tokio::sync::oneshot::channel::<()>();
    let (held, holding) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let paying = session.enter("pay_shielded").unwrap();
        let payment = orch.bono_lock(BusyKind::Payment).unwrap();
        let _ = held.send(());
        let _ = ended.await;
        drop((payment, paying));
    });
    holding.await.unwrap();
    (end, move || keys.upgrade().is_none())
}

/// Sets a flag when dropped: shows that a task was aborted.
struct DropFlag(Arc<std::sync::atomic::AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Once locked, nothing more reaches the UI from that session, through the real event forwarder (kept alive) or the
/// sink, and the background work is stopped at once: a task spawned to be aborted on lock is dropped, and a read
/// still running is dropped too. An unlock brings the session back and its events flow again.
#[tokio::test(flavor = "multi_thread")]
async fn a_locked_session_says_nothing_and_drops_its_background_work() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let changed = || events.lock().unwrap().iter().filter(|e| matches!(e, AppEvent::PendingChanged)).count();
    session.events.send(OrchEvent::PendingChanged).unwrap();
    wait_until(|| changed() == 1).await;
    let aborted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = DropFlag(Arc::clone(&aborted));
    session.spawn(async move {
        let _flag = flag;
        std::future::pending::<()>().await;
    });
    let op = in_flight(&session, "send_mail");
    let read = tokio::spawn({
        let session = Arc::clone(&session);
        async move { session.unless_locked(std::future::pending::<Result<()>>()).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    app.lock().await.unwrap();
    let dropped = tokio::time::timeout(Duration::from_secs(2), read).await.expect("dropped at once").unwrap();
    assert_eq!(dropped.unwrap_err(), AppError::Core(CoreError::NotUnlocked));
    assert!(eventually(|| aborted.load(std::sync::atomic::Ordering::SeqCst)).await, "background task aborted");
    // An operation finishing behind the lock screen tells the orchestrator's channel, and the forwarder is alive.
    session.events.send(OrchEvent::PendingChanged).expect("the forwarder is kept");
    (session.sink)(AppEvent::Synced { report: Default::default() });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(changed(), 1, "nothing after the lock");
    assert!(!events.lock().unwrap().iter().any(|e| matches!(e, AppEvent::Synced { .. })));
    // Back: the same session, and the same forwarder tells the UI again.
    app.unlock(secret("clave")).await.unwrap();
    assert!(Arc::ptr_eq(&app.session().await.unwrap(), &session));
    session.events.send(OrchEvent::PendingChanged).unwrap();
    wait_until(|| changed() == 2).await;
    drop(op);
    app.shutdown().await;
}

/// Unlocking the same profile while its session is still finishing an operation does not wait: with the right
/// password the same session comes back at once, the operation goes on, and it never closes behind the user's back.
/// A wrong password changes nothing: the session keeps closing.
#[tokio::test(flavor = "multi_thread")]
async fn unlocking_while_the_session_closes_brings_it_back_at_once() {
    let dir = private_tempdir();
    let app = Arc::new(make_app(dir.path()).0);
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let op = in_flight(&session, "send_mail");
    app.lock().await.unwrap();
    assert_eq!(app.unlock(secret("mala")).await.unwrap_err(), AppError::Core(CoreError::WrongPassword));
    assert!(app.previous_closing(), "still closing after a wrong password");
    let started = Instant::now();
    app.unlock(secret("clave")).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert!(app.status().await.unlocked);
    assert!(Arc::ptr_eq(&app.session().await.unwrap(), &session), "the same session, not a new one");
    assert!(!app.previous_closing());
    session.plan().await.unwrap();
    drop(op);
    tokio::time::sleep(WIND_DOWN_POLL * 5).await;
    assert!(!lock_usage(&session.usage).closed, "the wind-down of the lock ended without closing");
    assert!(!*session.done.borrow());
    // A later lock closes it as usual.
    app.lock().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), app.wait_closed()).await.unwrap();
    assert!(lock_usage(&session.usage).closed);
    app.shutdown().await;
}

/// An unlock and the wind-down deciding at the same moment: whichever takes the usage lock first wins and the other
/// backs off, so the session either comes back or closes, never both. Both orders, deterministically.
#[tokio::test(flavor = "multi_thread")]
async fn the_wind_down_and_a_revive_never_both_win() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();

    // The revive first (the operation still in flight): the wind-down then finds it back and closes nothing.
    let session = app.session().await.unwrap();
    let op = in_flight(&session, "send_mail");
    app.lock().await.unwrap();
    assert!(session.try_revive());
    drop(op);
    tokio::time::sleep(WIND_DOWN_POLL * 5).await;
    assert!(!lock_usage(&session.usage).closed && !*session.done.borrow(), "revived: nothing closed");
    app.unlock(secret("clave")).await.unwrap();
    assert!(Arc::ptr_eq(&app.session().await.unwrap(), &session), "the unlock brings the same one back");

    // The wind-down first (nothing in flight, the close begins): no revive any more, the unlock opens a new session.
    app.lock().await.unwrap();
    assert!(eventually(|| lock_usage(&session.usage).closed).await);
    assert!(!session.try_revive(), "a session closing for good does not come back");
    app.unlock(secret("clave")).await.unwrap();
    let new = app.session().await.unwrap();
    assert!(!Arc::ptr_eq(&new, &session));
    assert!(*session.done.borrow(), "the new one opened after the old one closed");
    app.shutdown().await;
}

/// The `resume` loop survives a lock and a revive that both happen during one of its turns (the turn is held at the
/// orchestrator's start): it does not end at its next wait, and its automatic retries go on.
#[tokio::test(flavor = "multi_thread")]
async fn the_resume_loop_survives_a_lock_and_a_revive_during_its_turn() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    wait_until(|| !session.resume_state().running).await;
    half_done_alias(&session).await;
    // Something the user started keeps the locked session from closing before the unlock.
    let op = in_flight(&session, "send_mail");
    let held = session.starting.lock().await;
    session.resume_now();
    wait_until(|| events.lock().unwrap().contains(&AppEvent::ResumeStarted)).await;
    app.lock().await.unwrap();
    app.unlock(secret("clave")).await.unwrap();
    assert!(Arc::ptr_eq(&app.session().await.unwrap(), &session));
    drop(held);
    // The held turn and the one asked by the unlock fail (no Midnight); then the ladder's turns keep coming.
    wait_long(|| resume_failures(&events) >= 4).await;
    assert!(session.resume_state().running, "the loop is still alive");
    drop(op);
    app.shutdown().await;
}

/// If the session has already begun closing for good (here its stuck mail round holds the close), an unlock waits
/// for it and opens a new one. Exit meanwhile wins: the waiting unlock opens nothing and no session outlives it.
#[tokio::test(flavor = "multi_thread")]
async fn an_unlock_after_the_close_began_waits_and_exit_meanwhile_wins() {
    let dir = private_tempdir();
    let app = Arc::new(make_app(dir.path()).0);
    app.create_seed_now(secret("clave")).await.unwrap();

    let old = app.session().await.unwrap();
    let round = old.sync.hold_round().await;
    app.lock().await.unwrap();
    assert!(eventually(|| lock_usage(&old.usage).closed).await, "nothing in flight: the close begins");
    app.unlock(secret("clave")).await.unwrap();
    let new = app.session().await.unwrap();
    assert!(!Arc::ptr_eq(&old, &new));
    assert!(*old.done.borrow(), "opened only after the old session closed");
    drop(round);
    drop((old, new));

    let old = app.session().await.unwrap();
    let round = old.sync.hold_round().await;
    app.lock().await.unwrap();
    assert!(eventually(|| lock_usage(&old.usage).closed).await);
    let unlocking = tokio::spawn({
        let app = Arc::clone(&app);
        async move { app.unlock(secret("clave")).await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    app.shutdown().await;
    let answer = tokio::time::timeout(Duration::from_secs(10), unlocking).await.unwrap().unwrap();
    assert_eq!(answer.unwrap_err(), AppError::Core(CoreError::NotUnlocked));
    assert!(!app.status().await.unlocked, "no session opened during the exit");
    assert!(app.session.lock().await.is_none());
    drop(round);
    // A profile being created is refused the same way once the app is exiting.
    assert_eq!(app.draft_seed().await.unwrap_err(), AppError::Core(CoreError::NotUnlocked));
}

/// While a locked session finishes an operation, deleting the open profile is refused (`sessionBusy`, checked with
/// `session_busy`) and the profile list can tell that opening another profile waits (`previous_closing`).
#[tokio::test(flavor = "multi_thread")]
async fn a_closing_session_still_counts_as_busy_for_deleting_the_profile() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let op = in_flight(&session, "send_mail");
    app.lock().await.unwrap();
    assert!(app.session_busy() && app.previous_closing());
    drop(op);
    tokio::time::timeout(Duration::from_secs(5), app.wait_closed()).await.unwrap();
    assert!(!app.session_busy() && !app.previous_closing());
    app.shutdown().await;
}

/// Deleting the open profile with the pace of the cover traffic running, as it always does in the app: refused while
/// something the user started is running, with the session still open; otherwise it locks, and nothing goes behind the
/// lock screen that would make the profile busy again. Any other lock with mail waiting still counts as finishing.
#[tokio::test(flavor = "multi_thread")]
async fn locking_to_delete_is_refused_only_by_what_was_running_and_leaves_nothing_running_behind() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    assert!(session.outbox.paced() && session.devices.enabled());
    let op = in_flight(&session, "pay_shielded");
    assert_eq!(app.lock_to_delete().await.unwrap_err(), AppError::Core(CoreError::SessionBusy));
    assert!(app.status().await.unlocked, "the UI is still in the mailbox, and so is the session");
    assert!(!lock_usage(&session.usage).closing && !*session.stop.borrow());
    session.plan().await.unwrap();
    drop(op);

    app.lock().await.unwrap();
    assert!(app.previous_closing(), "a lock that delivers what waited: a switch leaves it finishing");
    app.unlock(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    assert!(eventually(|| !session.user_work_running()).await);
    app.lock_to_delete().await.unwrap();
    assert!(!app.status().await.unlocked);
    assert!(!app.session_busy(), "nothing of its own lock");
    drop(session);
    let started = Instant::now();
    assert!(app.shutdown_released().await);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}

/// Exit while a locked session is still finishing an operation closes it now (as exit does with an open session).
#[tokio::test(flavor = "multi_thread")]
async fn exit_while_a_locked_session_closes_does_not_wait_for_it() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let in_flight = session.enter("send_mail").unwrap();
    app.lock().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), app.shutdown()).await.expect("exit does not wait for the operation");
    assert!(lock_usage(&session.usage).closed);
    drop(in_flight);
}

/// Locking during a payment (the real sidecar, so the orchestrator starts; the payment holds the payment lock as
/// `pay_shielded` does) returns at once. The payment goes on behind the lock screen, exit still asks about it, and
/// once it ends the session closes and its keys are gone.
#[tokio::test(flavor = "multi_thread")]
async fn locking_during_a_payment_returns_at_once_and_closes_after_it() {
    use crate::supervisor::SidecarConfig;

    let dir = private_tempdir();
    let (app, _, _) = app_on_sidecar(dir.path(), SidecarConfig::dev());
    app.create_seed_now(secret("uno")).await.unwrap();
    let session = app.session().await.unwrap();
    let keys = Arc::downgrade(&session.keys);
    let orch = session.orchestrator().await.expect("the dev sidecar answers its handshake");
    let paying = session.enter("pay_shielded").unwrap();
    let payment = orch.bono_lock(BusyKind::Payment).unwrap();
    let started = Instant::now();
    app.lock().await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
    assert!(!app.status().await.unlocked);
    assert_eq!(app.busy_kind(), Some(BusyKind::Payment), "the exit still asks while the payment finishes");
    assert!(app.session_busy());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!lock_usage(&session.usage).closed, "the payment is not cut off");
    drop((payment, paying));
    tokio::time::timeout(Duration::from_secs(30), app.wait_closed()).await.expect("closes once the payment ends");
    assert!(lock_usage(&session.usage).closed);
    assert_eq!(app.busy_kind(), None);
    drop((orch, session));
    assert!(eventually(|| keys.upgrade().is_none()).await, "the keys are gone");
    app.shutdown().await;
}

/// Unlocking the same profile during a payment behind the lock screen (real sidecar, the payment lock held as
/// `pay_shielded` does): the same session comes back at once with the payment still in progress, its events reach the
/// UI again, and when the payment ends the session stays open and usable (no close behind the user's back).
#[tokio::test(flavor = "multi_thread")]
async fn unlocking_during_a_payment_brings_the_session_back_with_it() {
    use crate::supervisor::SidecarConfig;

    let dir = private_tempdir();
    let (app, _, events) = app_on_sidecar(dir.path(), SidecarConfig::dev());
    app.create_seed_now(secret("uno")).await.unwrap();
    let session = app.session().await.unwrap();
    let orch = session.orchestrator().await.expect("the dev sidecar answers its handshake");
    let paying = session.enter("pay_shielded").unwrap();
    let payment = orch.bono_lock(BusyKind::Payment).unwrap();
    app.lock().await.unwrap();
    let started = Instant::now();
    app.unlock(secret("uno")).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert!(Arc::ptr_eq(&app.session().await.unwrap(), &session), "the same session");
    assert_eq!(app.busy_kind(), Some(BusyKind::Payment), "the payment is still in progress");
    let changed = || events.lock().unwrap().iter().filter(|e| matches!(e, AppEvent::PendingChanged)).count();
    session.events.send(OrchEvent::PendingChanged).unwrap();
    wait_until(|| changed() == 1).await;
    drop((payment, paying));
    tokio::time::sleep(WIND_DOWN_POLL * 5).await;
    assert!(!lock_usage(&session.usage).closed, "not closed once the payment ended");
    assert_eq!(app.busy_kind(), None);
    assert!(app.status().await.unlocked);
    session.plan().await.unwrap();
    drop(orch);
    app.shutdown().await;
}

/// Closing anyway during a wallet operation (`confirm_exit`) still closes the session for good: the keys go and no
/// command can use it any more. Only the wait for the orchestrator is skipped.
#[tokio::test(flavor = "multi_thread")]
async fn closing_anyway_still_closes_the_session() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let in_flight = session.enter("pay_shielded").unwrap(); // an operation still running when the user closes anyway
    app.lock().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), app.shutdown_with(WalletClose::BySidecar))
        .await
        .expect("closing does not wait for the operation");
    assert!(!app.status().await.unlocked);
    assert_eq!(session.plan().await.unwrap_err(), AppError::Core(CoreError::NotUnlocked));
    drop(in_flight);
    assert_eq!(session.free_plan(1).await.unwrap_err(), AppError::Core(CoreError::NotUnlocked), "still closed");
}

#[tokio::test(flavor = "multi_thread")]
async fn create_seed_saves_the_seed_even_if_the_session_cannot_open() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    // A database from another seed in the profile: the session does not open (wrong key).
    let (other, _) = make_app(dir.path());
    other.create_seed_now(secret("otra")).await.unwrap();
    other.shutdown().await;
    std::fs::remove_file(dir.path().join(keys::SEED_FILE_NAME)).unwrap();

    let draft = app.draft_seed().await.unwrap();
    app.create_seed(draft.id, secret("clave")).await.unwrap();
    assert_eq!(app.status().await, AppStatus { has_seed: true, network_chosen: true, unlocked: false });
    // The words shown are the ones saved: unlocking later reveals them.
    assert_eq!(app.reveal_seed(secret("clave")).await.unwrap().phrase, draft.phrase);
    app.shutdown().await;
}

/// The core copies only the phrase of this moment: the draft being shown, or any valid phrase with the
/// session open (Settings shows the profile's own). Never arbitrary text.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_phrase_being_shown_may_be_copied() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    let other = keys::Draft::new().phrase();
    assert!(!app.may_copy_phrase("hola"), "not a phrase");
    assert!(!app.may_copy_phrase(&other), "a phrase, but nothing is shown");
    let draft = app.draft_seed().await.unwrap();
    assert!(app.may_copy_phrase(&draft.phrase));
    assert!(app.may_copy_phrase(&draft.phrase.to_uppercase()), "the same words");
    assert!(!app.may_copy_phrase(&other), "another phrase than the draft");
    app.create_seed(draft.id, secret("clave")).await.unwrap();
    assert!(app.may_copy_phrase(&draft.phrase), "created: the session is open");
    app.lock().await.unwrap();
    app.wait_closed().await;
    assert!(!app.may_copy_phrase(&draft.phrase), "locked, and no draft any more");
    app.unlock(secret("clave")).await.unwrap();
    assert!(app.may_copy_phrase(&draft.phrase), "with the session open");
    assert!(!app.may_copy_phrase("https://example.com"), "still only a phrase");
    app.shutdown().await;
}

fn pinned_network(dir: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(dir.join(crate::accounts::NETWORK_FILE)).ok()
}

/// Creating or restoring writes the profile's network down with its seed, so it no longer depends on what a missing
/// `account-network` means (the first-run network may change one day).
#[tokio::test(flavor = "multi_thread")]
async fn creating_or_restoring_pins_the_profiles_network() {
    let created = private_tempdir();
    let config = AppConfig::from_spec(&UNPUBLISHED, created.path().to_path_buf(), |_| None, None).unwrap();
    let app = app_with(config, Arc::new(|_| {}));
    assert_eq!(pinned_network(created.path()), None);
    let phrase = app.create_seed_now(secret("uno")).await.unwrap();
    assert_eq!(pinned_network(created.path()).as_deref(), Some(UNPUBLISHED.network.id()));
    assert_eq!(crate::accounts::read_network(created.path()), Some(UNPUBLISHED.network));
    app.shutdown().await;

    let restored = private_tempdir();
    let (app, _) = make_app(restored.path());
    app.restore_seed(secret(&phrase.phrase), secret("dos")).await.unwrap();
    assert_eq!(pinned_network(restored.path()).as_deref(), Some(Network::Undeployed.id()));
    app.shutdown().await;
}

/// A save that fails (empty password, invalid phrase) leaves the profile as it was: no seed and no network.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_save_pins_no_network() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    let draft = app.draft_seed().await.unwrap();
    assert_eq!(app.create_seed(draft.id, secret("")).await.unwrap_err(), AppError::Core(CoreError::EmptyPassword));
    assert_eq!(pinned_network(dir.path()), None);
    let err = app.restore_seed(secret("no es una frase"), secret("dos")).await.unwrap_err();
    assert_eq!(err, AppError::Core(CoreError::InvalidPhrase));
    assert_eq!(pinned_network(dir.path()), None);
    assert!(!dir.path().join(keys::SEED_FILE_NAME).exists());
    app.shutdown().await;
}

/// A network already written for the profile (chosen on "Nuevo perfil") is kept as is, on create and on restore.
#[tokio::test(flavor = "multi_thread")]
async fn a_network_already_pinned_is_never_replaced() {
    let created = private_tempdir();
    std::fs::write(created.path().join(crate::accounts::NETWORK_FILE), "preprod").unwrap();
    let (app, _) = make_app(created.path());
    let phrase = app.create_seed_now(secret("uno")).await.unwrap();
    assert_eq!(pinned_network(created.path()).as_deref(), Some("preprod"));
    app.shutdown().await;

    let restored = private_tempdir();
    std::fs::write(restored.path().join(crate::accounts::NETWORK_FILE), "preprod").unwrap();
    let (app, _) = make_app(restored.path());
    app.restore_seed(secret(&phrase.phrase), secret("dos")).await.unwrap();
    assert_eq!(pinned_network(restored.path()).as_deref(), Some("preprod"));
    app.shutdown().await;
}

/// A profile from before `account-network` existed (a seed and no such file) is never given one: a create or restore
/// on it is refused because it has a seed, and it keeps reading as the local network.
#[tokio::test(flavor = "multi_thread")]
async fn a_legacy_profile_is_left_without_a_network_file() {
    let dir = private_tempdir();
    let (old, _) = make_app(dir.path());
    let phrase = old.create_seed_now(secret("uno")).await.unwrap();
    old.shutdown().await;
    std::fs::remove_file(dir.path().join(crate::accounts::NETWORK_FILE)).unwrap();

    let (app, _) = make_app(dir.path());
    let err = app.restore_seed(secret(&phrase.phrase), secret("dos")).await.unwrap_err();
    assert_eq!(err, AppError::Core(CoreError::SeedExists));
    assert_eq!(pinned_network(dir.path()), None);
    assert_eq!(crate::accounts::read_network(dir.path()), Some(crate::network::LEGACY));
    app.unlock(secret("uno")).await.unwrap();
    assert_eq!(pinned_network(dir.path()), None, "unlocking writes nothing either");
    app.shutdown().await;
}

/// Creating shows the words before the password exists: until `create_seed` nothing is on disk, asking again gives
/// the same words, and what is saved is exactly what was shown.
#[tokio::test(flavor = "multi_thread")]
async fn the_draft_is_only_in_memory_until_the_password_and_saves_the_words_shown() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    let draft = app.draft_seed().await.unwrap();
    assert_eq!(draft.phrase.split(' ').count(), 24);
    let again = app.draft_seed().await.unwrap();
    assert_eq!((again.id, &again.phrase), (draft.id, &draft.phrase), "a second ask gives the same words");
    assert_eq!(app.status().await, AppStatus { has_seed: false, network_chosen: false, unlocked: false });
    assert!(!dir.path().join(keys::SEED_FILE_NAME).exists(), "nothing saved before the password");

    // A failed save keeps the draft: the same words can be saved on the next try.
    assert_eq!(app.create_seed(draft.id, secret("")).await.unwrap_err(), AppError::Core(CoreError::EmptyPassword));
    assert!(!dir.path().join(keys::SEED_FILE_NAME).exists());
    // Another id never saves the current words.
    assert_eq!(app.create_seed(draft.id + 1, secret("clave")).await.unwrap_err(), AppError::Core(CoreError::NotFound));

    app.create_seed(draft.id, secret("clave")).await.unwrap();
    assert_eq!(app.status().await, AppStatus { has_seed: true, network_chosen: true, unlocked: true });
    assert_eq!(app.draft_seed().await.unwrap_err(), AppError::Core(CoreError::AlreadyUnlocked));
    app.lock().await.unwrap();
    // Once saved, the draft is gone and this profile has its seed.
    assert_eq!(app.create_seed(draft.id, secret("clave")).await.unwrap_err(), AppError::Core(CoreError::NotFound));
    assert_eq!(app.draft_seed().await.unwrap_err(), AppError::Core(CoreError::SeedExists));
    app.unlock(secret("clave")).await.unwrap();
    assert_eq!(app.reveal_seed(secret("clave")).await.unwrap().phrase, draft.phrase);
    app.shutdown().await;
}

/// Back from the words: they are dropped and the next draft has other words and another id. Discarding with another
/// id leaves the current draft alone.
#[tokio::test(flavor = "multi_thread")]
async fn discarding_the_draft_drops_its_words() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    let first = app.draft_seed().await.unwrap();
    app.discard_seed_draft(first.id + 1);
    assert_eq!(app.draft_seed().await.unwrap().id, first.id, "another id discards nothing");
    app.discard_seed_draft(first.id);
    assert_eq!(app.create_seed(first.id, secret("clave")).await.unwrap_err(), AppError::Core(CoreError::NotFound));
    let second = app.draft_seed().await.unwrap();
    assert_ne!(second.id, first.id);
    assert_ne!(second.phrase, first.phrase);
    assert!(!dir.path().join(keys::SEED_FILE_NAME).exists());
    // Restoring instead also drops a draft left behind.
    let restore_phrase = first.phrase.clone();
    app.restore_seed(secret(&restore_phrase), secret("clave")).await.unwrap();
    app.lock().await.unwrap();
    assert_eq!(app.create_seed(second.id, secret("clave")).await.unwrap_err(), AppError::Core(CoreError::NotFound));
    app.shutdown().await;
}

/// A draft of a profile that already existed, as if its words had just been recovered.
fn hold_draft_to_restore(app: &App, secret: &[u8; 32]) -> (u32, String) {
    let drafted = app.drafted(Origin::Existing, keys::Draft::from_passkey(secret));
    let (id, phrase) = (drafted.id, drafted.draft.phrase().to_string());
    *app.draft() = Some(drafted);
    (id, phrase)
}

/// Restoring from a draft does what restoring from typed words does: the same account, its network pinned and the
/// restore pending. A failed save writes nothing and keeps the draft for the next try.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_is_restored_as_typed_words_are() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    let (id, phrase) = hold_draft_to_restore(&app, &[7; 32]);
    assert_eq!(app.restore_draft(id, secret("")).await.unwrap_err(), AppError::Core(CoreError::EmptyPassword));
    assert_eq!(app.restore_draft(id + 1, secret("clave")).await.unwrap_err(), AppError::Core(CoreError::NotFound));
    assert_eq!(app.status().await, AppStatus { has_seed: false, network_chosen: false, unlocked: false });
    assert_eq!(pinned_network(dir.path()), None);

    app.restore_draft(id, secret("clave")).await.unwrap();
    assert_eq!(app.status().await, AppStatus { has_seed: true, network_chosen: true, unlocked: true });
    assert_eq!(pinned_network(dir.path()).as_deref(), Some(Network::Undeployed.id()));
    let session = app.session().await.unwrap();
    assert!(session.recovery_pending().await.unwrap(), "the chain is still to be read");
    drop(session);
    assert!(app.draft().is_none(), "saved: its words leave memory");
    assert_eq!(app.reveal_seed(secret("clave")).await.unwrap().phrase, phrase);
    app.lock().await.unwrap();
    assert_eq!(app.restore_draft(id, secret("clave")).await.unwrap_err(), AppError::Core(CoreError::SeedExists));
    app.shutdown().await;
}

/// New words are only created and recovered ones only restored: a restored profile saved as new would never look for its
/// addresses, and recovered words are never shown nor copied as if they were new.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_is_only_saved_the_way_it_came() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    let not_found = AppError::Core(CoreError::NotFound);
    let (old, phrase) = hold_draft_to_restore(&app, &[7; 32]);
    assert_eq!(app.create_seed(old, secret("clave")).await.unwrap_err(), not_found);
    assert!(!app.may_copy_phrase(&phrase));

    let new = app.draft_seed().await.unwrap();
    assert_ne!((new.id, &new.phrase), (old, &phrase), "other words");
    assert!(app.may_copy_phrase(&new.phrase));
    assert_eq!(app.restore_draft(old, secret("clave")).await.unwrap_err(), not_found, "replaced");
    assert_eq!(app.restore_draft(new.id, secret("clave")).await.unwrap_err(), not_found);

    let (old, _) = hold_draft_to_restore(&app, &[7; 32]);
    app.discard_seed_draft(old);
    assert_eq!(app.restore_draft(old, secret("clave")).await.unwrap_err(), not_found, "discarded");
    assert!(!dir.path().join(keys::SEED_FILE_NAME).exists());
    app.shutdown().await;
}

/// As with typed words, nothing is written while the network has no contract, and the draft stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_is_not_restored_while_the_network_has_no_contract() {
    let dir = private_tempdir();
    let config = AppConfig::from_spec(&UNPUBLISHED, dir.path().to_path_buf(), |_| None, None).unwrap();
    let app = app_with(config, Arc::new(|_| {}));
    let (id, _) = hold_draft_to_restore(&app, &[7; 32]);
    let err = app.restore_draft(id, secret("clave")).await.unwrap_err();
    assert_eq!(err, AppError::Orch(OrchError::ServerUnreachable));
    assert_eq!(app.status().await, AppStatus { has_seed: false, network_chosen: false, unlocked: false });
    assert!(!dir.path().join("networks").exists(), "no database, so no restore pending mark");
    assert!(app.draft().is_some());
    app.shutdown().await;
}

/// On exit the process ends without dropping the `App`: `shutdown` wipes the draft itself.
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_wipes_the_draft() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    let draft = app.draft_seed().await.unwrap();
    app.shutdown().await;
    assert!(app.draft().is_none(), "the words are wiped");
    // And nothing can be saved any more: the app is exiting.
    assert_eq!(app.create_seed(draft.id, secret("clave")).await.unwrap_err(), AppError::Core(CoreError::NotUnlocked));
    assert!(!dir.path().join(keys::SEED_FILE_NAME).exists());
}

/// Before another profile opens in this process, `shutdown_released` waits until nothing holds the closed one's
/// database (here a copy that a task drops a moment later, as an aborted task does).
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_released_waits_until_the_database_is_closed() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let held = Arc::clone(&app.session().await.unwrap().store);
    let store = Arc::downgrade(&held);
    app.lock().await.unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(held);
    });
    assert!(app.shutdown_released().await);
    assert_eq!(store.strong_count(), 0, "the database is closed");
}

#[tokio::test(flavor = "multi_thread")]
async fn inputs_are_bounded() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let invalid = AppError::Core(CoreError::InvalidInput);
    assert_eq!(session.check_name("a".repeat(MAX_NAME_BYTES + 1)).await.unwrap_err(), invalid);
    assert_eq!(session.pay_shielded("9".repeat(MAX_AMOUNT_CHARS + 1), 1).await.unwrap_err(), invalid);
    assert_eq!(FAUCET_AMOUNT, "1000", "the most the relayer accepts in one mint (MAX_MINT_AMOUNT)");
    // Without a `token` in the deployment there is no faucet (and Midnight is never reached).
    assert_eq!(session.faucet(1).await.unwrap_err(), AppError::Core(CoreError::NoTestToken));
    let bad = MessageQuery { addr_key: Some("zz".into()), ..Default::default() };
    assert_eq!(session.messages(bad).await.unwrap_err(), invalid);
    app.shutdown().await;
}

/// A round that never releases the store (a long parse on a blocking thread cannot be interrupted) does not leave
/// the session closing forever: after `SYNC_STOP_WAIT` closing goes on. The lock itself does not wait for it.
#[tokio::test(flavor = "multi_thread")]
async fn lock_does_not_wait_forever_for_a_stuck_sync_round() {
    let dir = private_tempdir();
    let (app, _) = make_app(dir.path());
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let round = session.sync.hold_round().await;
    let started = std::time::Instant::now();
    app.lock().await.unwrap();
    assert!(started.elapsed() < SYNC_STOP_WAIT, "{:?}", started.elapsed());
    assert!(!app.status().await.unlocked);
    app.wait_closed().await;
    let waited = started.elapsed();
    assert!(waited >= SYNC_STOP_WAIT && waited < SYNC_STOP_WAIT + std::time::Duration::from_secs(5), "{waited:?}");
    drop(round);
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn server_health_says_which_service_answers() {
    use crate::mail::test_server::{Reply, TestServer};
    let server = TestServer::start(|_| Reply::new(405)).await;
    // A port nobody listens on, rather than one just freed: another test's server may be given that one meanwhile.
    let closed = CLOSED.to_string();
    let up = format!("http://{}", server.base.host());
    let dir = private_tempdir();
    let env = |name: &str| match name {
        "NIGHTMAIL_REGISTRY_ADDRESS" => Some(R.to_string()),
        "NIGHTMAIL_ISSUER_RECEIPT_KEY" => Some(KEY.to_string()),
        "NIGHTMAIL_API_URL" | "NIGHTMAIL_RELAYER_URL" => Some(up.clone()),
        "NIGHTMAIL_ISSUER_URL" => Some(closed.clone()),
        _ => None,
    };
    let config = AppConfig::new(Network::Undeployed, dir.path().to_path_buf(), env, None).unwrap();
    let init = InitializeParams::new(Network::Undeployed, false);
    let sidecar = Arc::new(SidecarSupervisor::new(Err("no sidecar".into()), init));
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let app = App::new(config, sidecar, transport, Arc::new(|_| {}));
    // No session: the check does not need one.
    assert_eq!(app.server_health().await, ServerHealth { mailbox: true, relayer: true, issuer: false });
    let mut targets: Vec<String> = server.requests().into_iter().map(|r| r.target).collect();
    targets.sort();
    assert_eq!(targets, ["/v1/relay", "/v1/time"]);
}

/// Polls `done` for up to ~2 s.
async fn eventually(done: impl Fn() -> bool) -> bool {
    eventually_within(Duration::from_secs(2), done).await
}

/// [`eventually`] with a longer patience, for timing tests that the full suite's load can slow down.
async fn eventually_within(patience: Duration, done: impl Fn() -> bool) -> bool {
    let end = tokio::time::Instant::now() + patience;
    loop {
        if done() {
            return true;
        }
        if tokio::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// How long the timing tests below wait for what must happen, under the full suite's load.
const PATIENT: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread")]
async fn an_address_waiting_for_the_chain_keeps_waiting_without_midnight_and_a_lost_one_is_listed_until_closed() {
    use std::sync::atomic::Ordering;
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();
    let key = crate::store::SlotKey { n: 0, kind: SlotKind::Mailbox, j: 0 };
    let address = Address {
        addr_key: [7; 32],
        kind: SlotKind::Mailbox,
        n: 0,
        j: 0,
        display: "juan@nightmail.local".into(),
        name: Some("juan".into()),
        created_at: 1,
    };
    session
        .store
        .with(move |s| {
            let slot = crate::store::Slot {
                key,
                slot_nul: [1; 32],
                status: crate::store::SlotStatus::Reserving,
                addr_key: None,
                pending_name: Some("juan".into()),
                attempts: 1,
                updated_at: 1,
            };
            s.insert_slot(&slot)?;
            s.complete_slot_unconfirmed(key, &address, 100, 1)
        })
        .await
        .unwrap();

    // Without Midnight the loop keeps looking (with its pauses) and changes nothing.
    session.confirm_if_waiting().await;
    assert!(session.confirming.load(Ordering::SeqCst));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(session.confirming.load(Ordering::SeqCst), "still waiting");
    assert_eq!(session.addresses().await.unwrap()[0].display, "juan@nightmail.local", "shown meanwhile");
    assert!(session.lost_addresses().await.unwrap().is_empty());
    assert!(!events.lock().unwrap().iter().any(|e| matches!(e, AppEvent::AddressesChanged)));

    // Once nothing waits (here lost, as the orchestrator does it) the loop ends, and the notice stays until closed.
    session.store.with(|s| s.lose_unconfirmed_address(&[7; 32], false, 5).map(drop)).await.unwrap();
    assert!(eventually(|| !session.confirming.load(Ordering::SeqCst)).await, "the loop ended");
    assert!(session.addresses().await.unwrap().is_empty());
    let lost = session.lost_addresses().await.unwrap();
    let expected = LostAddressView {
        id: lost[0].id,
        display: "juan@nightmail.local".into(),
        kind: crate::protocol::AddressKind::Mailbox,
        retrying: true,
    };
    assert_eq!(lost, vec![expected]);
    assert_eq!(session.lost_addresses().await.unwrap().len(), 1, "reading it does not close it");
    let too_many = vec![0; MAX_BULK_IDS + 1];
    assert_eq!(session.dismiss_lost_addresses(too_many).await.unwrap_err(), AppError::Core(CoreError::InvalidInput));
    session.dismiss_lost_addresses(vec![lost[0].id]).await.unwrap();
    assert!(session.lost_addresses().await.unwrap().is_empty());

    // With nothing waiting, asking for the loop does not start it.
    session.confirm_if_waiting().await;
    assert!(!session.confirming.load(Ordering::SeqCst));
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_that_lost_addresses_refreshes_them_and_schedules_their_retry() {
    use crate::orchestrator::ConfirmReport;
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();
    // Let the unlock's own turn finish, so only the pass below can start the retry loop.
    assert!(eventually(|| !session.resume_state().running).await);
    let changed = || events.lock().unwrap().iter().filter(|e| matches!(e, AppEvent::AddressesChanged)).count();

    // Nothing lost: nothing to refresh and no retry.
    assert_eq!(session.after_confirm(ConfirmReport { lost: 0, next_check_s: Some(40) }), Some(40));
    assert_eq!(changed(), 0);
    assert!(!session.resume_state().running);

    // Lost: the list is read again and the automatic retry is scheduled (waiting first, not run at once).
    assert_eq!(session.after_confirm(ConfirmReport { lost: 1, next_check_s: None }), None);
    assert_eq!(changed(), 1);
    let (running, requested) = {
        let state = session.resume_state();
        (state.running, state.requested)
    };
    assert!(running && !requested, "a waiting retry, as after any unfinished operation");
    app.shutdown().await;
}

// ---------- The mail loop ----------

/// A mail server whose mailboxes are always empty.
async fn empty_mail_server() -> crate::mail::test_server::TestServer {
    use crate::mail::test_server::{Reply, TestServer};
    TestServer::start(|r| {
        if r.target.starts_with("/v1/bulletin") {
            // A server older than the bulletin of news: every mailbox is polled.
            return Reply::new(404);
        }
        if r.target == "/v1/time" {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            Reply::new(200).body(format!("{{\"time\":{now}}}"))
        } else {
            Reply::new(200).body("{\"messages\":[],\"next\":0}")
        }
    })
    .await
}

/// An unlocked app on `server` with short polling timings and mailboxes 7 and 8; its events are recorded.
async fn polling_app(
    dir: &std::path::Path,
    server: &crate::mail::test_server::TestServer,
) -> (App, Arc<Session>, Arc<StdMutex<Vec<AppEvent>>>) {
    polling_app_with(dir, server, |_| {}).await
}

/// [`polling_app`] with its configuration changed by `change` first.
async fn polling_app_with(
    dir: &std::path::Path,
    server: &crate::mail::test_server::TestServer,
    change: impl FnOnce(&mut AppConfig),
) -> (App, Arc<Session>, Arc<StdMutex<Vec<AppEvent>>>) {
    let mut config = polling_config(dir, server);
    change(&mut config);
    let events = Arc::new(StdMutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    let app = app_with(config, Arc::new(move |e| seen.lock().unwrap().push(e)));
    app.create_seed_now(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    // As these tests see the mail: without the boxes, read marks that go to the server and mail that stays there (the
    // app keeps the boxes on, the marks between its devices, and deletes what they all hold).
    session.set_private_boxes(false);
    session.store.set_marks_local(false).unwrap();
    session.store.set_holding_enabled(false).unwrap();
    for key in [7u8, 8] {
        let address = Address {
            addr_key: [key; 32],
            kind: SlotKind::Mailbox,
            n: 0,
            j: u32::from(key),
            display: format!("a{key}@nightmail.local"),
            name: Some(format!("a{key}")),
            created_at: 1,
        };
        session.store.with(move |s| s.insert_address(&address)).await.unwrap();
    }
    session.addresses_changed();
    (app, session, events)
}

/// The configuration of [`polling_app`]: short polling timings, on `server`.
pub(crate) fn polling_config(dir: &std::path::Path, server: &crate::mail::test_server::TestServer) -> AppConfig {
    use crate::mail::schedule::ScheduleConfig;
    let up = format!("http://{}", server.base.host());
    let env = |name: &str| match name {
        "NIGHTMAIL_REGISTRY_ADDRESS" => Some(R.to_string()),
        "NIGHTMAIL_ISSUER_RECEIPT_KEY" => Some(KEY.to_string()),
        "NIGHTMAIL_API_URL" | "NIGHTMAIL_RELAYER_URL" | "NIGHTMAIL_ISSUER_URL" => Some(up.clone()),
        _ => None,
    };
    let mut config = AppConfig::new(Network::Undeployed, dir.to_path_buf(), env, None).unwrap();
    let ms = Duration::from_millis;
    config.polling = ScheduleConfig {
        period_min: ms(100),
        period_max: ms(200),
        opening_min: ms(10),
        opening_max: ms(100),
        start_max: ms(100),
        gap_min: ms(10),
        gap_max: ms(30),
        bulletin_mean: ms(200),
        bulletin_min: ms(100),
        bulletin_max: ms(400),
        bulletin_retry_min: ms(20),
        bulletin_retry_max: ms(50),
        collect_min: ms(10),
        collect_max: ms(100),
        backlog_min: ms(10),
        backlog_max: ms(100),
        ..ScheduleConfig::DEFAULT
    };
    // A short pace between a mailbox's requests, so a round over several mailboxes takes well under a second.
    config.mail_client = crate::mail::client::ClientConfig {
        pace: ms(50),
        pace_jitter: ms(10),
        ..crate::mail::client::ClientConfig::default()
    };
    config
}

/// List requests the server got for mailbox `key`.
fn lists(server: &crate::mail::test_server::TestServer, key: u8) -> usize {
    let path = format!("/v1/box/{}/messages", hex::encode([key; 32]));
    server.requests().iter().filter(|r| r.target.starts_with(&path)).count()
}

/// The mail loop fetches every address again and again (short timings here); fetches that bring nothing new tell the
/// UI nothing; a lock ends the loop and not one request reaches the server after it; the unlock starts it again.
#[tokio::test(flavor = "multi_thread")]
async fn the_mail_loop_fetches_each_address_a_lock_ends_it_and_an_unlock_starts_it_again() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, events) = polling_app(dir.path(), &server).await;
    assert!(eventually(|| lists(&server, 7) >= 2 && lists(&server, 8) >= 2).await, "each fetched again and again");
    assert!(!events.lock().unwrap().iter().any(|e| matches!(e, AppEvent::Synced { .. })), "nothing new: no event");

    // Wait for the fetch in progress to end and hold the next ones, so no request is still on its way: from here on,
    // anything the server gets was sent after the lock.
    let held = session.sync.hold_round().await;
    let before = server.requests().len();
    app.lock().await.unwrap();
    drop(held);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(server.requests().len(), before, "not one request after the lock");
    assert_eq!(session.mail_loops.load(std::sync::atomic::Ordering::SeqCst), 0, "the loop ended");

    app.unlock(secret("clave")).await.unwrap();
    let (seven, eight) = (lists(&server, 7), lists(&server, 8));
    assert!(eventually(|| lists(&server, 7) > seven && lists(&server, 8) > eight).await, "the unlock starts it again");
    app.shutdown().await;
}

/// A mail server with a bulletin of news whose mailboxes are always empty: every listing carries the mailbox's tag key
/// (its address's first byte, repeated), and the bulletin holds the tags in `tagged` (mailbox byte and minute). Its
/// clock stands at the start of the minute in `minute`.
async fn bulletin_mail_server(
    minute: Arc<std::sync::atomic::AtomicU64>,
    tagged: Arc<StdMutex<Vec<(u8, u64)>>>,
) -> crate::mail::test_server::TestServer {
    use crate::mail::bulletin::{Bulletin, tag};
    use crate::mail::test_server::{Reply, TestServer};
    TestServer::start(move |r| {
        if r.target.starts_with("/v1/bulletin") {
            let span = if r.target.ends_with("/full") { 7 * 24 * 3600 } else { 7200 };
            // The minute and its tags are read together: a test changes both holding `tagged`.
            let tagged = tagged.lock().unwrap();
            let now = minute.load(std::sync::atomic::Ordering::SeqCst) * 60;
            let tags: Vec<_> = tagged.iter().map(|(of, minute)| tag(&[*of; 32], *minute)).collect();
            return Reply::new(200).body(Bulletin::of([9; 8], now, now - span, &tags).encode());
        }
        if r.target == "/v1/time" {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            return Reply::new(200).body(format!("{{\"time\":{now}}}"));
        }
        let of = r.target.strip_prefix("/v1/box/").and_then(|rest| rest.get(..2)).unwrap_or("00");
        let key = of.repeat(32);
        Reply::new(200).body(format!(
            "{{\"messages\":[],\"next\":0,\"bulletin\":{{\"id\":\"0909090909090909\",\"key\":\"{key}\"}}}}"
        ))
    })
    .await
}

/// The operator's notice «use the mailboxes for now» comes with the bulletin every app downloads: no
/// request of its own, and one signed by anybody else is as if it were not there.
#[tokio::test(flavor = "multi_thread")]
async fn the_operators_notice_comes_with_the_bulletin() {
    use crate::mail::detour::{RawNotice, signed};
    use crate::mail::test_server::{Reply, TestServer};
    let ms = Duration::from_millis;
    let operator = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let notice: Arc<StdMutex<Option<RawNotice>>> = Arc::default();
    let served = Arc::clone(&notice);
    let server = TestServer::start(move |r| {
        if r.target.starts_with("/v1/bulletin") {
            let mut bulletin = crate::mail::bulletin::Bulletin::of([9; 8], now, now / 60 * 60 - 7200, &[]);
            bulletin.detour = *served.lock().unwrap();
            return Reply::new(200).body(bulletin.encode());
        }
        Reply::new(200).body(r#"{"messages":[],"next":0}"#)
    })
    .await;
    let dir = private_tempdir();
    let (_app, session, _) = polling_app_with(dir.path(), &server, |config| {
        config.detour_key = Some(operator.verifying_key());
        config.polling.bulletin_mean = ms(50);
        config.polling.bulletin_min = ms(20);
        config.polling.bulletin_max = ms(100);
    })
    .await;
    let bulletins = || server.requests().iter().filter(|r| r.target.starts_with("/v1/bulletin")).count();
    let domain = session.config.mail_domain.clone();
    let other = ed25519_dalek::SigningKey::from_bytes(&[8; 32]);
    *notice.lock().unwrap() = Some(signed(&other, &domain, (true, 9, now, now + 3600)));
    let before = bulletins();
    assert!(eventually(|| bulletins() > before + 3).await);
    assert!(!session.mail_detoured());
    *notice.lock().unwrap() = Some(signed(&operator, &domain, (true, 1, now, now + 3600)));
    assert!(eventually(|| session.mail_detoured()).await);
    *notice.lock().unwrap() = Some(signed(&operator, &domain, (false, 2, now, now)));
    assert!(eventually(|| !session.mail_detoured()).await);
}

/// With a server that has the bulletin of news: each mailbox is asked once, which gives it its tag key,
/// and then not again while the bulletin has nothing for it; the bulletin goes on being downloaded, unsigned. A tag
/// of mailbox 7 has only mailbox 7 asked, once. A lock ends the downloads too.
#[tokio::test(flavor = "multi_thread")]
async fn with_the_bulletin_a_mailbox_is_asked_only_when_its_tag_is_there() {
    use std::sync::atomic::Ordering;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let minute = Arc::new(std::sync::atomic::AtomicU64::new(now / 60));
    let tagged = Arc::new(StdMutex::new(Vec::new()));
    let server = bulletin_mail_server(Arc::clone(&minute), Arc::clone(&tagged)).await;
    let dir = private_tempdir();
    let ms = Duration::from_millis;
    let (app, session, _) = polling_app_with(dir.path(), &server, |config| {
        config.polling.bulletin_mean = ms(100);
        config.polling.bulletin_min = ms(50);
        config.polling.bulletin_max = ms(150);
        config.polling.collect_min = ms(10);
        config.polling.collect_max = ms(40);
        config.polling.backlog_min = ms(10);
        config.polling.backlog_max = ms(40);
    })
    .await;
    let bulletins = || server.requests().iter().filter(|r| r.target.starts_with("/v1/bulletin")).count();
    let key_of = |of: u8| {
        let store = Arc::clone(&session.store);
        async move { store.with(move |s| s.bulletin_key(&[of; 32])).await.unwrap() }
    };
    // Each mailbox's first fetch (it had no key yet) brings its key.
    assert!(eventually(|| lists(&server, 7) >= 1 && lists(&server, 8) >= 1).await);
    tokio::time::sleep(ms(600)).await;
    assert_eq!(key_of(7).await.map(|k| (k.id, k.key)), Some(([9; 8], [7; 32])));
    assert_eq!(key_of(8).await.map(|k| (k.id, k.key)), Some(([9; 8], [8; 32])));
    let requests = server.requests();
    let first = requests.iter().position(|r| r.target.starts_with("/v1/bulletin")).unwrap();
    assert_eq!(requests[first].target, "/v1/bulletin/full", "the full bulletin first");
    assert!(requests[..first].iter().all(|r| !r.target.starts_with("/v1/box/")), "before any mailbox is asked");
    let unsigned = |r: &crate::mail::test_server::Request| {
        !r.headers.iter().any(|(name, _)| name.to_ascii_lowercase().starts_with("nightmail-"))
    };
    assert!(requests.iter().filter(|r| r.target.starts_with("/v1/bulletin")).all(unsigned), "unsigned");

    // From then on: bulletins, and no mailbox asked.
    let (seven, eight, before) = (lists(&server, 7), lists(&server, 8), bulletins());
    tokio::time::sleep(ms(1200)).await;
    assert_eq!((lists(&server, 7), lists(&server, 8)), (seven, eight), "no mailbox is asked without news");
    assert!(bulletins() >= before + 4, "the bulletin is downloaded again and again");
    // Only what is new: from the last whole 5 minutes before what the loop has read.
    let last = server.requests().into_iter().rfind(|r| r.target.starts_with("/v1/bulletin")).unwrap();
    let from: u64 = last.target.strip_prefix("/v1/bulletin?from=").expect("only what is new").parse().unwrap();
    assert_eq!(from, minute.load(Ordering::SeqCst) * 60 / 300 * 300);

    // Mail for 7 in the minute that just ended: only 7 is asked, and once that fetch is done, not again.
    // (The minute ends and its tag is there in one step: a bulletin between the two would be of a server that tags a
    // minute after closing it.)
    let at = {
        let mut tagged = tagged.lock().unwrap();
        let at = minute.fetch_add(1, Ordering::SeqCst);
        tagged.push((7, at));
        at
    };
    assert!(eventually(|| lists(&server, 7) > seven).await, "the mailbox with news is fetched");
    tokio::time::sleep(ms(600)).await;
    let after = lists(&server, 7);
    tokio::time::sleep(ms(800)).await;
    assert_eq!(lists(&server, 7), after, "collected: its tag is not news again");
    assert_eq!(lists(&server, 8), eight, "the other mailbox was never asked");
    assert!(key_of(7).await.unwrap().checked.is_some_and(|checked| checked > at), "settled past that minute");

    // A lock ends the bulletins as well.
    let held = session.sync.hold_round().await;
    app.lock().await.unwrap();
    drop(held);
    tokio::time::sleep(ms(300)).await;
    let before = server.requests().len();
    tokio::time::sleep(ms(600)).await;
    assert_eq!(server.requests().len(), before, "not one request after the lock");
    app.shutdown().await;
}

/// Opening and unlocking ask for the mail at once, as "Refresh" does, not at the random
/// moments of the opening's and the backlog's windows (an hour here, as are the waits between bulletins). At the
/// opening the mailboxes without a tag key yet are asked straight away; at the unlock, the mail that came while
/// locked is collected straight away, and only that mailbox is asked.
#[tokio::test(flavor = "multi_thread")]
async fn opening_and_unlocking_ask_for_the_mail_at_once() {
    use std::sync::atomic::Ordering;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let minute = Arc::new(std::sync::atomic::AtomicU64::new(now / 60));
    let tagged = Arc::new(StdMutex::new(Vec::new()));
    let server = bulletin_mail_server(Arc::clone(&minute), Arc::clone(&tagged)).await;
    let dir = private_tempdir();
    let (ms, hour) = (Duration::from_millis, Duration::from_secs(3600));
    let (app, session, _) = polling_app_with(dir.path(), &server, |config| {
        let p = &mut config.polling;
        (p.opening_min, p.opening_max, p.backlog_min, p.backlog_max) = (hour, hour, hour, hour);
        (p.bulletin_mean, p.bulletin_min, p.bulletin_max) = (hour, hour, hour);
        (p.collect_min, p.collect_max) = (ms(10), ms(40));
    })
    .await;
    assert!(eventually(|| lists(&server, 7) >= 1 && lists(&server, 8) >= 1).await, "asked at the opening");
    let key_of = |of: u8| {
        let store = Arc::clone(&session.store);
        async move { store.with(move |s| s.bulletin_key(&[of; 32])).await.unwrap() }
    };
    // Their first fetches gave them their tag keys: from now on they follow the bulletin.
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(key_of(7).await.is_some() && key_of(8).await.is_some()) {
        assert!(tokio::time::Instant::now() < end, "each mailbox has its tag key");
        tokio::time::sleep(ms(10)).await;
    }

    let held = session.sync.hold_round().await;
    app.lock().await.unwrap();
    drop(held);
    // Mail for 7 while locked, in a minute that has ended.
    {
        let mut tagged = tagged.lock().unwrap();
        tagged.push((7, minute.fetch_add(1, Ordering::SeqCst)));
    }
    tokio::time::sleep(ms(300)).await;
    let (seven, eight) = (lists(&server, 7), lists(&server, 8));
    app.unlock(secret("clave")).await.unwrap();
    assert!(eventually(|| lists(&server, 7) > seven).await, "collected at once after the unlock");
    assert_eq!(lists(&server, 8), eight, "the mailbox without news is not asked");
    app.shutdown().await;
}

/// A fetch whose moment comes after the lock sends nothing (the loop checks the session after reading the stop
/// generation; [`crate::mail::sync`] covers a lock in between).
#[tokio::test(flavor = "multi_thread")]
async fn a_fetch_due_after_the_lock_sends_nothing() {
    use crate::mail::schedule::Mailboxes;
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app(dir.path(), &server).await;
    let held = session.sync.hold_round().await;
    let opened = session.opened.load(std::sync::atomic::Ordering::SeqCst);
    let before = server.requests().len();
    session.start_closing();
    drop(held);
    SessionMailboxes::new(&session, opened).fetch([7; 32]).await;
    assert_eq!(server.requests().len(), before);
    app.shutdown().await;
}

/// Locking and unlocking straight away (the session comes back, as with an operation still running) leaves exactly
/// one mail loop, and it fetches.
#[tokio::test(flavor = "multi_thread")]
async fn a_quick_lock_and_unlock_leaves_one_mail_loop() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app(dir.path(), &server).await;
    let loops = || session.mail_loops.load(std::sync::atomic::Ordering::SeqCst);
    assert!(eventually(|| loops() == 1).await);
    // An operation in flight keeps the locked session from closing, so the unlock brings this one back.
    let running = session.enter("test").unwrap();
    for _ in 0..3 {
        app.lock().await.unwrap();
        app.unlock(secret("clave")).await.unwrap();
        assert!(Arc::ptr_eq(&app.session().await.unwrap(), &session), "the same session came back");
    }
    drop(running);
    assert!(eventually(|| loops() == 1).await, "the old loops end: {}", loops());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(loops(), 1, "and no other one comes back");
    let (seven, eight) = (lists(&server, 7), lists(&server, 8));
    assert!(eventually(|| lists(&server, 7) > seven && lists(&server, 8) > eight).await);
    app.shutdown().await;
}

/// Read marks timings for tests: `open` and `later` as given, the lock's pauses at most 10 ms, retries soon. Marks
/// still never go before they are 5 minutes old, as in the app.
fn read_marks_timings(open: Duration, later: Duration) -> crate::mail::read_marks::ReadMarksConfig {
    crate::mail::read_marks::ReadMarksConfig {
        min_age: crate::mail::read_marks::ReadMarksConfig::MAXIMUM.min_age,
        open_max: open,
        later_min: later,
        later_max: later,
        retry_min: Duration::from_millis(50),
        retry_max: Duration::from_millis(50),
        lock_first_max: Duration::from_millis(10),
        lock_gap_min: Duration::ZERO,
        lock_gap_max: Duration::from_millis(10),
    }
}

/// Stores a message for mailbox 7 and marks it read, as the user would; returns its server id.
async fn read_one_message(session: &Session) -> String {
    let server_id = "ab".repeat(16);
    let message = crate::store::NewMessage {
        addr_key: [7; 32],
        server_id: server_id.clone(),
        received_at: 1,
        size_bucket: 4096,
        raw: b"Subject: hola\r\n\r\nx".to_vec(),
        parsed: crate::store::ParsedFields::default(),
    };
    let id = session.store.with(move |s| s.insert_message(&message)).await.unwrap().unwrap();
    let read = crate::store::MessageFlags { is_read: Some(true), ..Default::default() };
    session.store.with(move |s| s.set_flags(id, &read)).await.unwrap();
    server_id
}

/// Read-marks requests the server got for mailbox 7.
fn read_marks_sent(server: &crate::mail::test_server::TestServer) -> Vec<String> {
    let path = format!("/v1/box/{}/flags?", hex::encode([7u8; 32]));
    server.requests().into_iter().filter(|r| r.method == "POST" && r.target.starts_with(&path)).map(|r| r.target).collect()
}

/// Read marks of mailbox 7 still waiting on this device (any age).
fn marks_waiting(session: &Session) -> bool {
    session.store.has_read_marks(&[7; 32], i64::MAX).unwrap()
}

/// A read mark goes up at its mailbox's turn once its random moment comes (here at once) and it is old enough, and
/// is then forgotten.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_mark_goes_up_at_its_mailboxs_turn() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.read_marks = read_marks_timings(Duration::ZERO, Duration::ZERO);
    })
    .await;
    let id = read_one_message(&session).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(read_marks_sent(&server).is_empty(), "not yet: it is not 5 minutes old");
    session.store.with(|s| s.age_read_marks(300)).await.unwrap();
    assert!(eventually(|| !read_marks_sent(&server).is_empty()).await, "it goes up");
    assert!(read_marks_sent(&server)[0].ends_with(&format!("flags?read={id}")));
    assert!(eventually(|| !marks_waiting(&session)).await, "and is forgotten");
    app.shutdown().await;
}

/// A sent copy's read mark set hours ahead does not draw its mailbox's moment, so a mark the user
/// sets later still waits its own random time instead of going at the next fetch.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_mark_set_ahead_does_not_draw_the_mailboxs_moment() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let later = Duration::from_millis(1500);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.read_marks = read_marks_timings(Duration::ZERO, later);
    })
    .await;
    let copy = crate::store::NewSentMessage {
        message_id: crate::crypto::random_bytes(),
        addr_key: [7; 32],
        from_addr: "a7@nightmail.local".into(),
        to_addr: "bob@nightmail.local".into(),
        subject: "Hola".into(),
        body: zeroize::Zeroizing::new("Hola, Bob.".into()),
        sent_at: 1_900_000_000,
        in_reply_to: None,
    };
    let ahead = crate::mail::client::local_now() + 3600;
    let copy_id = "cd".repeat(16);
    session.store.with(move |s| s.insert_sent_from_copy(&[7; 32], &copy_id, &copy, Some(ahead))).await.unwrap();
    // Long enough for a moment drawn at the first fetches to have passed.
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let id = read_one_message(&session).await;
    session.store.with(|s| s.age_read_marks(300)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(read_marks_sent(&server).is_empty(), "the user's mark waits its own moment, drawn now");
    assert!(eventually(|| !read_marks_sent(&server).is_empty()).await, "then it goes up");
    assert!(read_marks_sent(&server)[0].ends_with(&format!("flags?read={id}")), "alone: the copy's is not due");
    app.shutdown().await;
}

/// A mark old enough whose moment has not come yet goes up behind the lock screen, and the session closes
/// after.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_sends_the_read_marks_still_waiting_then_closes() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let hour = Duration::from_secs(3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.read_marks = read_marks_timings(hour, hour);
    })
    .await;
    let id = read_one_message(&session).await;
    session.store.with(|s| s.age_read_marks(600)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(read_marks_sent(&server).is_empty(), "not during the session: its moment is an hour away");
    let mut done = session.done.subscribe();
    app.lock().await.unwrap();
    assert!(eventually(|| !read_marks_sent(&server).is_empty()).await, "it goes up behind the lock screen");
    assert!(read_marks_sent(&server)[0].ends_with(&format!("flags?read={id}")));
    let closed = tokio::time::timeout(Duration::from_secs(5), done.wait_for(|d| *d)).await;
    assert!(closed.is_ok(), "then the session closes");
    app.shutdown().await;
}

/// Stores a message for mailbox 7 and deletes it, as the user would, its delete mark already old enough; returns its
/// local id and its server id.
async fn delete_one_message(session: &Session) -> (i64, String) {
    let server_id = "ef".repeat(16);
    let message = crate::store::NewMessage {
        addr_key: [7; 32],
        server_id: server_id.clone(),
        received_at: 1,
        size_bucket: 4096,
        raw: b"Subject: adios\r\n\r\nx".to_vec(),
        parsed: crate::store::ParsedFields { subject: Some("adios".into()), ..Default::default() },
    };
    let id = session.store.with(move |s| s.insert_message(&message)).await.unwrap().unwrap();
    let deleted = crate::store::MessageFlags { deleted: Some(true), ..Default::default() };
    session.store.with(move |s| s.set_flags(id, &deleted)).await.unwrap();
    session.store.with(|s| s.age_delete_marks(600)).await.unwrap();
    (id, server_id)
}

/// Delete requests the server got for mailbox 7.
fn deletes_sent(server: &crate::mail::test_server::TestServer) -> Vec<String> {
    let path = format!("/v1/box/{}/delete?ids=", hex::encode([7u8; 32]));
    let posts = server.requests().into_iter().filter(|r| r.method == "POST" && r.target.starts_with(&path));
    posts.map(|r| r.target).collect()
}

/// A deleted mail's delete mark goes up at its mailbox's turn like a read mark, on its own (no read mark waiting),
/// and once the server confirms, the mail's content is wiped here.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_mail_goes_from_the_server_at_its_mailboxs_turn_and_is_wiped_here() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.read_marks = read_marks_timings(Duration::ZERO, Duration::ZERO);
    })
    .await;
    let (id, server_id) = delete_one_message(&session).await;
    assert!(eventually(|| !deletes_sent(&server).is_empty()).await, "it goes up");
    assert!(deletes_sent(&server)[0].ends_with(&format!("delete?ids={server_id}")));
    let wiped = || session.store.get_message(id).unwrap().unwrap().raw.is_empty();
    assert!(eventually(wiped).await, "wiped once the server confirmed");
    assert!(!session.store.has_marks(&[7; 32], i64::MAX, true).unwrap());
    app.shutdown().await;
}

/// A delete mark whose moment has not come yet goes up behind the lock screen, like a read mark.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_sends_the_delete_marks_still_waiting() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let hour = Duration::from_secs(3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.read_marks = read_marks_timings(hour, hour);
    })
    .await;
    let (_, server_id) = delete_one_message(&session).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(deletes_sent(&server).is_empty(), "not during the session: its moment is an hour away");
    let mut done = session.done.subscribe();
    app.lock().await.unwrap();
    assert!(eventually(|| !deletes_sent(&server).is_empty()).await, "it goes up behind the lock screen");
    assert!(deletes_sent(&server)[0].ends_with(&format!("delete?ids={server_id}")));
    let closed = tokio::time::timeout(Duration::from_secs(5), done.wait_for(|d| *d)).await;
    assert!(closed.is_ok(), "then the session closes");
    app.shutdown().await;
}

/// A mail server that answers `/delete` with 404 (older than deletions) while `refuse` is set, and like
/// [`empty_mail_server`] otherwise.
async fn refusing_deletes_server(refuse: Arc<std::sync::atomic::AtomicBool>) -> crate::mail::test_server::TestServer {
    use crate::mail::test_server::{Reply, TestServer};
    TestServer::start(move |r| {
        if r.target.starts_with("/v1/bulletin") {
            // A server older than the bulletin of news: every mailbox is polled.
            return Reply::new(404);
        }
        if r.target == "/v1/time" {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            Reply::new(200).body(format!("{{\"time\":{now}}}"))
        } else if r.target.contains("/delete?") && refuse.load(std::sync::atomic::Ordering::SeqCst) {
            Reply::new(404)
        } else {
            Reply::new(200).body("{\"messages\":[],\"next\":0}")
        }
    })
    .await
}

/// After a server refused deletions, the delete marks left do not make the lock's work wait for a batch
/// of marks (here its first pause would be hours): with nothing else to do, the lock closes the session at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_after_deletes_were_refused_does_not_wait_for_them() {
    let server = refusing_deletes_server(Arc::new(std::sync::atomic::AtomicBool::new(true))).await;
    let dir = private_tempdir();
    let hours = Duration::from_secs(10 * 3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        let read_marks = read_marks_timings(Duration::ZERO, Duration::ZERO);
        c.privacy.private.read_marks = crate::mail::read_marks::ReadMarksConfig { lock_first_max: hours, ..read_marks };
    })
    .await;
    delete_one_message(&session).await;
    assert!(eventually_within(PATIENT, || session.sync.deletes_refused()).await, "the server refused it");
    assert!(session.store.has_delete_marks(&[7; 32], i64::MAX).unwrap(), "it stays here");
    let mut done = session.done.subscribe();
    app.lock().await.unwrap();
    let closed = tokio::time::timeout(PATIENT, done.wait_for(|d| *d)).await;
    assert!(closed.is_ok(), "nothing to wait for: the session closes");
    assert_eq!(deletes_sent(&server).len(), 1, "not asked again");
    app.shutdown().await;
}

/// An unlock asks again for the deletions a server refused in the session before the lock.
#[tokio::test(flavor = "multi_thread")]
async fn an_unlock_asks_again_for_the_deletes_a_server_refused() {
    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let server = refusing_deletes_server(Arc::clone(&refuse)).await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.read_marks = read_marks_timings(Duration::ZERO, Duration::ZERO);
    })
    .await;
    let (id, server_id) = delete_one_message(&session).await;
    assert!(eventually_within(PATIENT, || session.sync.deletes_refused()).await, "the server refused it");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(deletes_sent(&server).len(), 1, "not asked again in this session");
    refuse.store(false, std::sync::atomic::Ordering::SeqCst);
    let held = session.enter("test").unwrap();
    app.lock().await.unwrap();
    app.unlock(secret("clave")).await.unwrap();
    drop(held);
    assert!(eventually_within(PATIENT, || deletes_sent(&server).len() == 2).await, "asked again after the unlock");
    assert!(deletes_sent(&server)[1].ends_with(&format!("delete?ids={server_id}")));
    let wiped = || session.store.get_message(id).unwrap().unwrap().raw.is_empty();
    assert!(eventually_within(PATIENT, wiped).await, "and wiped once taken");
    app.shutdown().await;
}

/// A lock while mailbox 7's fetch hangs and mailbox 8 goes on beside it. The loop waits for both fetches (the lock
/// cuts the hanging one), then the lock's read marks of mailbox 7 still go up, and the session closes.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_during_a_stuck_fetch_waits_for_it_and_still_sends_the_read_marks() {
    use crate::mail::test_server::{Reply, TestServer};
    let list_7 = format!("/v1/box/{}/messages", hex::encode([7u8; 32]));
    let server = TestServer::start(move |r| {
        if r.target.starts_with("/v1/bulletin") {
            // A server older than the bulletin of news: every mailbox is polled.
            return Reply::new(404);
        }
        if r.target == "/v1/time" {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            Reply::new(200).body(format!("{{\"time\":{now}}}"))
        } else if r.method == "GET" && r.target.starts_with(&list_7) {
            Reply::hang()
        } else {
            Reply::new(200).body("{\"messages\":[],\"next\":0}")
        }
    })
    .await;
    let dir = private_tempdir();
    let hour = Duration::from_secs(3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.read_marks = read_marks_timings(hour, hour);
        c.polling.stuck_after = Duration::from_millis(200);
    })
    .await;
    let id = read_one_message(&session).await;
    session.store.with(|s| s.age_read_marks(600)).await.unwrap();
    assert!(eventually(|| lists(&server, 7) >= 1).await, "mailbox 7 hangs");
    let eight = lists(&server, 8);
    assert!(eventually(|| lists(&server, 8) >= eight + 3).await, "mailbox 8 goes on beside it");
    let mut done = session.done.subscribe();
    app.lock().await.unwrap();
    assert!(eventually(|| session.mail_loops.load(std::sync::atomic::Ordering::SeqCst) == 0).await, "the loop ended");
    assert!(eventually(|| !read_marks_sent(&server).is_empty()).await, "the lock's read marks still go up");
    assert!(read_marks_sent(&server)[0].ends_with(&format!("flags?read={id}")));
    let closed = tokio::time::timeout(Duration::from_secs(5), done.wait_for(|d| *d)).await;
    assert!(closed.is_ok(), "then the session closes");
    app.shutdown().await;
}

/// Reading and locking at once sends nothing (the mark is not 5 minutes old), and the lock closes right away; the
/// mark waits for the next opening.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_then_a_lock_at_once_sends_nothing() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.read_marks = read_marks_timings(Duration::ZERO, Duration::ZERO);
    })
    .await;
    read_one_message(&session).await;
    let mut done = session.done.subscribe();
    app.lock().await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(5), done.wait_for(|d| *d)).await;
    assert!(closed.is_ok(), "nothing to send: the session closes at once");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(read_marks_sent(&server).is_empty(), "nothing went up");
    assert!(marks_waiting(&session), "the mark waits for the next opening");
    app.shutdown().await;
}

/// Read marks going up behind the lock screen are not an operation: deleting the open profile is not refused
/// (`session_busy`), opening another one does not wait for them (`previous_closing`), and closing the profile for good
/// stops them at once, the marks staying on this device.
#[tokio::test(flavor = "multi_thread")]
async fn read_marks_behind_the_lock_never_hold_a_delete_or_a_switch() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let hours = Duration::from_secs(10 * 3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.read_marks = crate::mail::read_marks::ReadMarksConfig {
            lock_first_max: hours,
            ..read_marks_timings(hours, hours)
        }
    })
    .await;
    read_one_message(&session).await;
    session.store.with(|s| s.age_read_marks(600)).await.unwrap();
    app.lock().await.unwrap();
    let marks_at_lock = || session.marks_at_lock.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(marks_at_lock(), 1, "its marks wait behind the lock screen");
    assert!(!app.session_busy(), "deleting the profile is not refused");
    assert!(!app.previous_closing(), "another profile does not wait for them");
    let closing = tokio::time::timeout(Duration::from_secs(5), app.close_for_good(WalletClose::Orderly)).await;
    assert!(closing.is_ok(), "closing for good (as deleting it does) stops them at once");
    assert!(eventually(|| marks_at_lock() == 0).await);
    assert!(read_marks_sent(&server).is_empty());
    assert!(marks_waiting(&session), "the mark stays for the next opening");
    app.shutdown().await;
}

/// A lock waiting to send its read marks does not hold up creating or restoring on this profile
/// (it has its seed: said at once), and those marks are left alone.
#[tokio::test(flavor = "multi_thread")]
async fn read_marks_behind_the_lock_never_hold_a_create_or_a_restore() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let hours = Duration::from_secs(10 * 3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.read_marks = crate::mail::read_marks::ReadMarksConfig {
            lock_first_max: hours,
            ..read_marks_timings(hours, hours)
        }
    })
    .await;
    read_one_message(&session).await;
    session.store.with(|s| s.age_read_marks(600)).await.unwrap();
    app.lock().await.unwrap();
    let marks_at_lock = || session.marks_at_lock.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(marks_at_lock(), 1, "its marks wait behind the lock screen");
    let quick = Duration::from_secs(5);
    let draft = tokio::time::timeout(quick, app.draft_seed()).await.expect("drafting is not held");
    assert_eq!(draft.unwrap_err(), AppError::Core(CoreError::SeedExists));
    let restore = tokio::time::timeout(quick, app.restore_seed(secret("otras palabras"), secret("dos"))).await;
    assert_eq!(restore.expect("restoring is not held").unwrap_err(), AppError::Core(CoreError::SeedExists));
    let create = tokio::time::timeout(quick, app.create_seed(1, secret("dos"))).await.expect("creating is not held");
    assert_eq!(create.unwrap_err(), AppError::Core(CoreError::NotFound));
    assert_eq!(marks_at_lock(), 1, "the lock's marks are left alone");
    assert!(read_marks_sent(&server).is_empty());
    app.shutdown().await;
}

// ---------- Sent copies ----------

/// Sent-copy timings for tests («Privado»'s numbers, the mode a profile starts in): no wait at the opening, no gap,
/// the loop looking again every 20 ms. Copies still go at an opening only once a minute old, at most 3, and a lock
/// still sends only what is due within 10 minutes, as in the app.
fn sent_copy_timings() -> crate::mail::sent_copies::SentCopyConfig {
    crate::mail::sent_copies::SentCopyConfig {
        open_max: Duration::ZERO,
        gap_min: Duration::ZERO,
        gap_max: Duration::ZERO,
        poll: Duration::from_millis(20),
        ..crate::mail::sent_copies::SentCopyConfig::PRIVATE
    }
}

/// A mail sent from mailbox 7 and delivered, its copy queued `age` seconds ago and due `due_in` seconds from now.
async fn sent_with_copy(session: &Session, age: i64, due_in: i64) -> i64 {
    sent_with_copy_from(session, 7, age, due_in).await
}

/// One more mailbox of ours, `key`, besides 7 and 8.
async fn add_mailbox(session: &Session, key: u8) {
    let address = Address {
        addr_key: [key; 32],
        kind: SlotKind::Mailbox,
        n: 0,
        j: u32::from(key),
        display: format!("a{key}@nightmail.local"),
        name: Some(format!("a{key}")),
        created_at: 1,
    };
    session.store.with(move |s| s.insert_address(&address)).await.unwrap();
    session.addresses_changed();
}

/// Batches of sent copies the server got, of any mailbox (the tests here send no mail of their own).
fn batches_delivered(server: &crate::mail::test_server::TestServer) -> usize {
    server.requests().iter().filter(|r| r.method == "POST" && r.target.ends_with("/deliver")).count()
}

/// The moments of the copies waiting in mailbox `key`.
fn mailbox_moments(session: &Session, key: u8) -> Vec<i64> {
    session.store.batch_copies(&[key; 32], i64::MAX).unwrap().iter().map(|c| c.due_at).collect()
}

/// A mail sent from mailbox `key` and delivered, its copy queued `age` seconds ago and due `due_in` seconds from now
/// (queued alone, as before batches: the tests set each copy's moment themselves).
async fn sent_with_copy_from(session: &Session, key: u8, age: i64, due_in: i64) -> i64 {
    let sent = crate::store::NewSentMessage {
        message_id: crate::crypto::random_bytes(),
        addr_key: [key; 32],
        from_addr: format!("a{key}@nightmail.local"),
        to_addr: "bob@nightmail.local".into(),
        subject: "Hola".into(),
        body: zeroize::Zeroizing::new("Hola, Bob.".into()),
        sent_at: 1_900_000_000,
        in_reply_to: None,
    };
    let now = crate::mail::client::local_now();
    session
        .store
        .with(move |s| {
            let id = s.insert_sent(&sent)?.id();
            s.set_sent_state(id, crate::store::SentState::Sent)?;
            s.queue_sent_copy(id, &[0xb0; 32], now - age, now + due_in)?;
            Ok(id)
        })
        .await
        .unwrap()
}

/// Copies the server got for mailbox 7.
fn copies_delivered(server: &crate::mail::test_server::TestServer) -> usize {
    let path = format!("/v1/box/{}/deliver", hex::encode([7u8; 32]));
    server.requests().iter().filter(|r| r.method == "POST" && r.target == path).count()
}

/// A mailbox's copies go to its own address together, one envelope, once its moment comes, then are forgotten;
/// another mailbox whose moment is hours away waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_mailboxs_copies_go_to_its_own_address_as_one_batch_when_its_moment_comes() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        // An overdue copy the opening draws again gets a moment of 0 here, as one that is due.
        let none = Duration::ZERO;
        let timings = sent_copy_timings();
        let config = crate::mail::sent_copies::SentCopyConfig { min_delay: none, max_delay: none, ..timings };
        c.privacy.private.sent_copies = config;
    })
    .await;
    let later = sent_with_copy_from(&session, 8, 0, 3600).await;
    let due = [sent_with_copy(&session, 0, 0).await, sent_with_copy(&session, 0, 3600).await];
    assert!(eventually(|| copies_delivered(&server) == 1).await, "mailbox 7's batch goes");
    let gone = || due.iter().all(|&id| session.store.sent_copy(id).unwrap().is_none());
    assert!(eventually(gone).await, "both its copies in it, forgotten");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(batches_delivered(&server), 1, "one envelope for the two, and mailbox 8 waits for its moment");
    assert!(session.store.sent_copy(later).unwrap().is_some());
    app.shutdown().await;
}

/// Behind the lock screen a copy already scheduled goes at its own moment, never
/// earlier, and the session closes after; one due beyond the mode's window (a retry hours away here) waits for the next
/// opening.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_sends_each_scheduled_copy_at_its_moment_never_earlier_then_closes() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let hours = Duration::from_secs(10 * 3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        // The opening never picks them: only copies hours old.
        let timings = sent_copy_timings();
        c.privacy.private.sent_copies = crate::mail::sent_copies::SentCopyConfig { trigger_min_age: hours, ..timings };
        c.privacy.private.read_marks = read_marks_timings(hours, hours);
    })
    .await;
    // Old enough to leave in their batch (a minute), each in a mailbox of its own.
    let soon = sent_with_copy(&session, 120, 2).await;
    let failed = sent_with_copy_from(&session, 8, 120, 3600).await;
    session.store.retry_sent_copy(failed, crate::mail::client::local_now() + 3600).unwrap();
    let mut done = session.done.subscribe();
    app.lock().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(copies_delivered(&server), 0, "not early: its moment is still to come");
    let closed = tokio::time::timeout(Duration::from_secs(10), done.wait_for(|d| *d)).await;
    assert!(closed.is_ok(), "the session closes after the lock's work");
    assert_eq!(copies_delivered(&server), 1, "the scheduled one went, at its moment");
    assert!(session.store.sent_copy(soon).unwrap().is_none());
    assert!(session.store.sent_copy(failed).unwrap().is_some(), "the one an hour away waits for the next opening");
    app.shutdown().await;
}

/// In «Máxima privacidad» the lock's work stops at its limit (15 minutes in the app, 2
/// seconds here): read marks whose turn would come later and copies due later wait for the next opening, and the
/// session closes at the limit instead of waiting for them.
#[tokio::test(flavor = "multi_thread")]
async fn in_maximum_privacy_the_lock_work_stops_at_its_limit() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let hours = Duration::from_secs(10 * 3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.maximum = crate::mail::privacy::ModeTimings {
            sent_copies: crate::mail::sent_copies::SentCopyConfig {
                trigger_min_age: hours,
                ..sent_copy_timings()
            },
            read_marks: crate::mail::read_marks::ReadMarksConfig {
                lock_first_max: hours,
                ..read_marks_timings(hours, hours)
            },
            lock_work_max: Some(Duration::from_secs(3)),
            ..crate::mail::privacy::ModeTimings::MAXIMUM
        };
    })
    .await;
    session.set_privacy_mode(crate::mail::privacy::PrivacyMode::Maximum).await.unwrap();
    read_one_message(&session).await;
    session.store.with(|s| s.age_read_marks(600)).await.unwrap();
    // Old enough for «Máxima privacidad» (5 minutes), each in a mailbox of its own.
    let within = sent_with_copy(&session, 600, 1).await;
    let beyond = sent_with_copy_from(&session, 8, 600, 6).await;
    let started = std::time::Instant::now();
    let mut done = session.done.subscribe();
    app.lock().await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(10), done.wait_for(|d| *d)).await;
    assert!(closed.is_ok(), "the session closes");
    assert!(started.elapsed() < Duration::from_secs(5), "at the limit, not when the later copy is due");
    assert_eq!(copies_delivered(&server), 1, "the copy due within the limit went");
    assert!(session.store.sent_copy(within).unwrap().is_none());
    assert!(session.store.sent_copy(beyond).unwrap().is_some(), "the later one waits for the next opening");
    assert!(read_marks_sent(&server).is_empty(), "its turn would have come after the limit");
    assert!(marks_waiting(&session));
    app.shutdown().await;
}

/// The mode is kept in the profile's store and comes back with it; a switch sends nothing by itself and draws the
/// waiting copies again under the new numbers (into «Privado» a moment only comes closer).
#[tokio::test(flavor = "multi_thread")]
async fn a_privacy_mode_switch_is_kept_and_redraws_what_waits_without_sending() {
    use crate::mail::privacy::PrivacyMode;
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) =
        polling_app_with(dir.path(), &server, |c| c.privacy.private.sent_copies = sent_copy_timings()).await;
    assert_eq!(session.privacy_mode().unwrap(), PrivacyMode::Private, "a new profile is in «Privado»");
    let far = sent_with_copy(&session, 0, 5 * 3600).await;
    session.set_privacy_mode(PrivacyMode::Maximum).await.unwrap();
    assert_eq!(session.privacy_mode().unwrap(), PrivacyMode::Maximum);
    let now = crate::mail::client::local_now();
    let due = session.store.sent_copy(far).unwrap().unwrap().due_at;
    assert!((now + 300 - 5..=now + 6 * 3600).contains(&due), "drawn again in 5 minutes to 6 hours: {}", due - now);
    session.set_privacy_mode(PrivacyMode::Private).await.unwrap();
    let due = session.store.sent_copy(far).unwrap().unwrap().due_at;
    assert!((now + 60 - 5..=now + 600 + 5).contains(&due), "brought within 1 to 10 minutes: {}", due - now);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(copies_delivered(&server), 0, "nothing sent because of the switch");
    session.set_privacy_mode(PrivacyMode::Maximum).await.unwrap();
    let held = session.enter("test").unwrap();
    app.lock().await.unwrap();
    app.unlock(secret("clave")).await.unwrap();
    drop(held);
    let session = app.session().await.unwrap();
    assert_eq!(session.privacy_mode().unwrap(), PrivacyMode::Maximum, "kept across a lock");
    assert_eq!(session.store.privacy_mode().unwrap(), PrivacyMode::Maximum, "in the profile's store");
    app.shutdown().await;
}

/// Waits until the session's copies loop has made its opening look (after the first fetches) and gone to sleep, so a
/// copy stored now is not seen by it before `poll`.
async fn copies_loop_asleep(session: &Session) {
    let mut fetched = session.mail_first.subscribe();
    let opened = session.opened.load(std::sync::atomic::Ordering::SeqCst);
    let first = tokio::time::timeout(PATIENT, fetched.wait_for(|done| *done == Some(opened))).await;
    assert!(first.is_ok(), "the mailboxes are fetched");
    tokio::time::sleep(Duration::from_millis(200)).await;
}

/// The test timings of «Máxima privacidad»: no wait at the opening, no gap, marks hours away, and a lock that does
/// nothing (its limit is 0), so only an opening can send.
fn maximum_timings() -> crate::mail::privacy::ModeTimings {
    let hours = Duration::from_secs(10 * 3600);
    crate::mail::privacy::ModeTimings {
        sent_copies: crate::mail::sent_copies::SentCopyConfig {
            open_max: Duration::ZERO,
            gap_min: Duration::ZERO,
            gap_max: Duration::ZERO,
            poll: Duration::from_millis(20),
            ..crate::mail::sent_copies::SentCopyConfig::MAXIMUM
        },
        read_marks: crate::mail::read_marks::ReadMarksConfig {
            lock_first_max: hours,
            ..read_marks_timings(hours, hours)
        },
        lock_work_max: Some(Duration::ZERO),
        ..crate::mail::privacy::ModeTimings::MAXIMUM
    }
}

/// Five mailboxes: 7 and 8, and three more the tests add.
const FIVE: [u8; 5] = [7, 8, 10, 11, 12];

/// On batches: an opening with 5 mailboxes overdue sends the batches of the 3 with the oldest copies and
/// keeps the others' new moments in the store, one per mailbox (all its copies share it, whatever they had), so a
/// switch to «Privado» after it sends nothing before those moments.
#[tokio::test(flavor = "multi_thread")]
async fn an_opening_keeps_one_new_moment_per_mailbox_so_a_switch_after_it_sends_nothing_early() {
    use crate::mail::privacy::PrivacyMode;
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| c.privacy.maximum = maximum_timings()).await;
    for key in FIVE[2..].iter().copied() {
        add_mailbox(&session, key).await;
    }
    session.set_privacy_mode(PrivacyMode::Maximum).await.unwrap();
    let held = session.enter("test").unwrap();
    app.lock().await.unwrap();
    for key in FIVE {
        sent_with_copy_from(&session, key, 9000 - i64::from(key), -60).await;
    }
    // The two youngest mailboxes hold a second copy each, with a moment of its own.
    for key in [11, 12] {
        sent_with_copy_from(&session, key, 3600, -30).await;
    }
    app.unlock(secret("clave")).await.unwrap();
    drop(held);
    let delivered = || batches_delivered(&server) == 3;
    assert!(eventually_within(PATIENT, delivered).await, "the opening's 3 picks, one batch each");
    let left = || session.store.copy_batches().unwrap().len();
    assert!(eventually_within(PATIENT, || left() == 2).await, "and forgets them");
    assert!(session.store.copy_batches().unwrap().iter().all(|b| b.addr_key[0] >= 11), "the two youngest wait");
    let now = crate::mail::client::local_now();
    for key in [11, 12] {
        let moments = mailbox_moments(&session, key);
        assert_eq!(moments.len(), 2);
        assert_eq!(moments[0], moments[1], "one moment for the mailbox's batch: {moments:?}");
        assert!(moments[0] >= now + 250, "its new moment is in the store: {}", moments[0] - now);
    }
    session.set_privacy_mode(PrivacyMode::Private).await.unwrap();
    for key in [11, 12] {
        let moments = mailbox_moments(&session, key);
        assert_eq!(moments[0], moments[1], "the switch too: one moment per mailbox");
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(batches_delivered(&server), 3, "nothing before the new moments");
    app.shutdown().await;
}

/// On batches: a lock with 5 mailboxes already overdue sends the batches of at most 3 of them, one by
/// one; the rest wait for the next opening.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_sends_at_most_three_batches_already_overdue() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let hours = Duration::from_secs(10 * 3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.sent_copies = crate::mail::sent_copies::SentCopyConfig { poll: hours, ..sent_copy_timings() };
        c.privacy.private.read_marks = read_marks_timings(hours, hours);
    })
    .await;
    for key in FIVE[2..].iter().copied() {
        add_mailbox(&session, key).await;
    }
    copies_loop_asleep(&session).await;
    for key in FIVE {
        sent_with_copy_from(&session, key, 3600 + i64::from(key), -60).await;
        sent_with_copy_from(&session, key, 3600, -60).await;
    }
    let mut done = session.done.subscribe();
    app.lock().await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(10), done.wait_for(|d| *d)).await;
    assert!(closed.is_ok(), "the session closes after the lock's work");
    assert_eq!(batches_delivered(&server), 3, "three mailboxes at most, one envelope each");
    assert_eq!(session.store.pending_sent_copies().unwrap().len(), 4, "the rest wait for the next opening");
    app.shutdown().await;
}

/// A switch to «Máxima privacidad» while a copy waiting after a failure is already overdue draws it again
/// (no copy is left due in the past), and sends nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_switch_while_a_retry_is_overdue_draws_it_again() {
    use crate::mail::privacy::PrivacyMode;
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let hours = Duration::from_secs(10 * 3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.sent_copies = crate::mail::sent_copies::SentCopyConfig { poll: hours, ..sent_copy_timings() };
    })
    .await;
    copies_loop_asleep(&session).await;
    let retried = sent_with_copy(&session, 3600, 3600).await;
    session.store.retry_sent_copy(retried, crate::mail::client::local_now() - 60).unwrap();
    session.set_privacy_mode(PrivacyMode::Maximum).await.unwrap();
    let copy = session.store.sent_copy(retried).unwrap().unwrap();
    assert!(copy.due_at >= crate::mail::client::local_now() + 250, "drawn again in Máxima's window: {copy:?}");
    assert_eq!(copy.attempts, 1, "still a retry");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(copies_delivered(&server), 0);
    app.shutdown().await;
}

/// Two switches at once never leave the session and the store in different modes.
#[tokio::test(flavor = "multi_thread")]
async fn two_switches_at_once_leave_the_session_and_the_store_in_the_same_mode() {
    use crate::mail::privacy::PrivacyMode;
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app(dir.path(), &server).await;
    for _ in 0..20 {
        let (a, b) = tokio::join!(
            session.set_privacy_mode(PrivacyMode::Maximum),
            session.set_privacy_mode(PrivacyMode::Private)
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(session.privacy_mode().unwrap(), session.store.privacy_mode().unwrap());
    }
    app.shutdown().await;
}

/// An unlock while the lock's work waits for a copy's moment ends that work's copies: the copy goes from
/// the session's own loop, only once the mailboxes were fetched (one of them takes 5 seconds here).
#[tokio::test(flavor = "multi_thread")]
async fn an_unlock_within_the_lock_work_sends_the_copy_only_after_the_mail_is_fetched() {
    use crate::mail::test_server::{Reply, TestServer};
    use std::sync::atomic::{AtomicBool, Ordering};
    let slow = Arc::new(AtomicBool::new(false));
    let slowly = Arc::clone(&slow);
    let box8 = format!("/v1/box/{}/messages", hex::encode([8u8; 32]));
    let server = TestServer::start(move |r| {
        if r.target.starts_with("/v1/bulletin") {
            // A server older than the bulletin of news: every mailbox is polled.
            return Reply::new(404);
        }
        if r.target == "/v1/time" {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            return Reply::new(200).body(format!("{{\"time\":{now}}}"));
        }
        if slowly.load(Ordering::SeqCst) && r.target.starts_with(&box8) {
            std::thread::sleep(Duration::from_secs(5));
        }
        Reply::new(200).body("{\"messages\":[],\"next\":0}")
    })
    .await;
    let dir = private_tempdir();
    let hours = Duration::from_secs(10 * 3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        // Overdue at the opening, the copy draws a new moment: 0 here, so it goes as soon as the opening looks.
        let none = Duration::ZERO;
        let timings = crate::mail::sent_copies::SentCopyConfig { poll: hours, ..sent_copy_timings() };
        c.privacy.private.sent_copies =
            crate::mail::sent_copies::SentCopyConfig { min_delay: none, max_delay: none, ..timings };
        c.privacy.private.read_marks = read_marks_timings(hours, hours);
    })
    .await;
    copies_loop_asleep(&session).await;
    // Due in 3 seconds: the lock's work waits for it, and the unlock comes first.
    sent_with_copy(&session, 0, 3).await;
    app.lock().await.unwrap();
    slow.store(true, Ordering::SeqCst);
    app.unlock(secret("clave")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert_eq!(copies_delivered(&server), 0, "its moment came, but the mail is not fetched yet");
    let delivered = async {
        while copies_delivered(&server) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    assert!(tokio::time::timeout(PATIENT, delivered).await.is_ok(), "then it goes");
    assert_eq!(copies_delivered(&server), 1);
    app.shutdown().await;
}

/// At an unlock the mailboxes are fetched first, and the copies left from before go
/// after.
#[tokio::test(flavor = "multi_thread")]
async fn at_an_unlock_the_mail_is_fetched_before_the_copies_go() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let hours = Duration::from_secs(10 * 3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.sent_copies = sent_copy_timings();
        let read_marks = read_marks_timings(hours, hours);
        c.privacy.private.read_marks = crate::mail::read_marks::ReadMarksConfig { lock_first_max: hours, ..read_marks };
    })
    .await;
    let held = session.enter("test").unwrap();
    app.lock().await.unwrap();
    let old = sent_with_copy(&session, 3600, 3600).await;
    let before = server.requests().len();
    app.unlock(secret("clave")).await.unwrap();
    drop(held);
    assert!(eventually_within(PATIENT, || copies_delivered(&server) == 1).await);
    assert!(eventually_within(PATIENT, || session.store.sent_copy(old).unwrap().is_none()).await);
    let requests = server.requests();
    let deliver = format!("/v1/box/{}/deliver", hex::encode([7u8; 32]));
    let copy_at = requests.iter().skip(before).position(|r| r.method == "POST" && r.target == deliver).unwrap();
    for key in [7u8, 8] {
        let list = format!("/v1/box/{}/messages", hex::encode([key; 32]));
        let fetched = requests.iter().skip(before).take(copy_at).any(|r| r.target.starts_with(&list));
        assert!(fetched, "mailbox {key} was fetched before the copy went");
    }
    app.shutdown().await;
}

/// At an unlock, copies left from before (old enough) go within the opening's window, not at their own later
/// moment. (The lock's own work is held back for hours here, so only the unlock can send it.)
#[tokio::test(flavor = "multi_thread")]
async fn an_unlock_sends_the_copies_left_from_before() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let hours = Duration::from_secs(10 * 3600);
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.private.sent_copies = sent_copy_timings();
        let read_marks = read_marks_timings(hours, hours);
        c.privacy.private.read_marks = crate::mail::read_marks::ReadMarksConfig { lock_first_max: hours, ..read_marks };
    })
    .await;
    let held = session.enter("test").unwrap();
    app.lock().await.unwrap();
    // Queued while locked: only the unlock's opening can send it (its own moment is an hour away).
    let old = sent_with_copy(&session, 3600, 3600).await;
    app.unlock(secret("clave")).await.unwrap();
    drop(held);
    assert!(eventually(|| copies_delivered(&server) == 1).await, "drawn in the opening's window (0 here)");
    assert!(eventually(|| session.store.sent_copy(old).unwrap().is_none()).await);
    app.shutdown().await;
}

// ---------- «Subir todo ahora» ----------

/// A short window for «Subir todo ahora» in tests: `min` to `max` whole seconds after the press.
fn upload_window(min: u64, max: u64) -> super::backup::UploadWindow {
    super::backup::UploadWindow { min: Duration::from_secs(min), max: Duration::from_secs(max) }
}

/// Test timings where only «Subir todo ahora» sends: the copies loop and the marks wait for hours, and an opening never
/// picks a copy.
fn only_upload_all(c: &mut AppConfig, window: super::backup::UploadWindow) {
    let hours = Duration::from_secs(10 * 3600);
    let timings = sent_copy_timings();
    c.privacy.private.sent_copies =
        crate::mail::sent_copies::SentCopyConfig { poll: hours, trigger_min_age: hours, ..timings };
    c.privacy.private.read_marks = read_marks_timings(hours, hours);
    c.upload_all = window;
}

/// At the press each mailbox with anything waiting gets a moment of its own in the
/// window, kept in the store, never two the same; nothing goes at the press; then each mailbox uploads all its copies,
/// young ones too, and its marks; a second press meanwhile starts nothing new; at the end nothing is left.
#[tokio::test(flavor = "multi_thread")]
async fn upload_all_sends_each_mailbox_at_its_own_moment_young_copies_and_marks_too() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| only_upload_all(c, upload_window(1, 4))).await;
    add_mailbox(&session, 10).await;
    copies_loop_asleep(&session).await;
    // Queued this very second and due in an hour: far too young for their own batch.
    let mut copies = Vec::new();
    for key in [7, 8, 10] {
        copies.push(sent_with_copy_from(&session, key, 0, 3600).await);
    }
    read_one_message(&session).await;
    let before = session.upload_status().await.unwrap();
    assert_eq!(before, UploadStatus { sent: 3, changes: 1, addresses: 3, ..UploadStatus::default() });
    let now = local_now();
    let status = session.upload_all().await.unwrap();
    assert!(status.running);
    assert!(status.preparing, "its first turn has not come yet");
    assert_eq!((status.done, status.total), (0, 3));
    let plan = session.store.upload_plan().unwrap().expect("the moments are kept in the store");
    let mut keys: Vec<u8> = plan.moments.iter().map(|(key, _)| key[0]).collect();
    keys.sort_unstable();
    assert_eq!(keys, [7, 8, 10], "every mailbox with anything waiting");
    let mut moments: Vec<i64> = plan.moments.iter().map(|&(_, at)| at).collect();
    assert!(moments.iter().all(|at| (now + 1..=now + 5).contains(at)), "in the window: {moments:?}");
    moments.sort_unstable();
    moments.dedup();
    assert_eq!(moments.len(), 3, "never two at the same instant");
    assert_eq!(session.upload_all().await.unwrap().total, 3, "pressed again: nothing new");
    assert_eq!(session.store.upload_plan().unwrap(), Some(plan));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(batches_delivered(&server), 0, "nothing at the press itself");
    assert!(eventually_within(PATIENT, || batches_delivered(&server) == 3).await, "one batch per mailbox");
    assert!(eventually_within(PATIENT, || session.store.upload_plan().unwrap().is_none()).await);
    assert!(copies.iter().all(|&id| session.store.sent_copy(id).unwrap().is_none()), "the young copies went too");
    assert_eq!(read_marks_sent(&server).len(), 1, "and the read mark, young as it is");
    wait_until_async(|| async { !session.upload_status().await.unwrap().running }).await;
    let over = UploadStatus { done: 3, total: 3, ..UploadStatus::default() };
    assert_eq!(session.upload_status().await.unwrap(), over, "nothing left, nothing left behind");
    app.shutdown().await;
}

/// The button is refused while the profile is locked: nothing is planned and nothing goes.
#[tokio::test(flavor = "multi_thread")]
async fn upload_all_is_refused_while_the_profile_is_locked() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| only_upload_all(c, upload_window(1, 2))).await;
    copies_loop_asleep(&session).await;
    sent_with_copy(&session, 0, 3600).await;
    let held = session.enter("test").unwrap();
    app.lock().await.unwrap();
    assert_eq!(session.upload_all().await, Err(AppError::Core(CoreError::NotUnlocked)));
    assert_eq!(session.upload_status().await, Err(AppError::Core(CoreError::NotUnlocked)));
    assert!(session.store.upload_plan().unwrap().is_none(), "nothing planned");
    drop(held);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(batches_delivered(&server), 0);
    app.shutdown().await;
}

/// A lock right after the press does not lose it: the upload goes on behind the lock screen, each mailbox at its
/// moment, and the session closes after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_after_upload_all_waits_for_it_then_closes() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| only_upload_all(c, upload_window(1, 3))).await;
    copies_loop_asleep(&session).await;
    sent_with_copy_from(&session, 7, 0, 3600).await;
    sent_with_copy_from(&session, 8, 0, 3600).await;
    session.upload_all().await.unwrap();
    let mut done = session.done.subscribe();
    app.lock().await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(20), done.wait_for(|d| *d)).await;
    assert!(closed.is_ok(), "the session closes after it");
    assert_eq!(batches_delivered(&server), 2, "both mailboxes went behind the lock screen");
    assert!(session.store.upload_plan().unwrap().is_none());
    assert!(session.store.pending_sent_copies().unwrap().is_empty());
    app.shutdown().await;
}

/// An exit before the moments come does not lose them either: they stay in the store, and the next opening takes them
/// up again once the mailboxes were fetched, with new moments in the window.
#[tokio::test(flavor = "multi_thread")]
async fn upload_all_left_by_an_exit_goes_on_at_the_next_opening() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| only_upload_all(c, upload_window(30, 40))).await;
    copies_loop_asleep(&session).await;
    sent_with_copy_from(&session, 7, 0, 3600).await;
    sent_with_copy_from(&session, 8, 0, 3600).await;
    session.upload_all().await.unwrap();
    app.shutdown().await;
    let plan = session.store.upload_plan().unwrap().expect("kept in the store");
    assert_eq!(plan.moments.len(), 2);
    assert_eq!(batches_delivered(&server), 0, "its moments had not come");
    drop(session);

    let mut config = polling_config(dir.path(), &server);
    only_upload_all(&mut config, upload_window(1, 2));
    let app = app_with(config, Arc::new(|_| {}));
    app.unlock(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    session.set_private_boxes(false);
    assert!(session.upload_status().await.unwrap().running, "taken up again");
    assert!(eventually_within(PATIENT, || batches_delivered(&server) == 2).await, "each mailbox, at its new moment");
    assert!(eventually_within(PATIENT, || session.store.upload_plan().unwrap().is_none()).await);
    assert!(session.store.pending_sent_copies().unwrap().is_empty());
    app.shutdown().await;
}

use crate::mail::test_server::Request as TestRequest;

/// A mail server like [`empty_mail_server`] whose answers `answer` may replace (`None`: the usual one).
async fn mail_server_answering(
    answer: impl Fn(&TestRequest) -> Option<crate::mail::test_server::Reply> + Send + Sync + 'static,
) -> crate::mail::test_server::TestServer {
    use crate::mail::test_server::{Reply, TestServer};
    TestServer::start(move |r| {
        if let Some(reply) = answer(r) {
            return reply;
        }
        if r.target.starts_with("/v1/bulletin") {
            // A server older than the bulletin of news: every mailbox is polled.
            return Reply::new(404);
        }
        if r.target == "/v1/time" {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            Reply::new(200).body(format!("{{\"time\":{now}}}"))
        } else {
            Reply::new(200).body("{\"messages\":[],\"next\":0}")
        }
    })
    .await
}

/// Whether `r` is a delivery to our mailbox `key`.
fn delivery_to(r: &TestRequest, key: u8) -> bool {
    r.method == "POST" && r.target == format!("/v1/box/{}/deliver", hex::encode([key; 32]))
}

/// Waits until no «Subir todo ahora» runs, and returns the card's state.
async fn upload_over(session: &Session) -> UploadStatus {
    wait_until_async(|| async { !session.upload_status().await.unwrap().running }).await;
    session.upload_status().await.unwrap()
}

/// The plan's mailboxes are its own. The session's copies loop (awake, looking every 20 ms) does not send a
/// plan mailbox's batch that falls due, nor does the lock's work: it goes at the plan's moment, once.
#[tokio::test(flavor = "multi_thread")]
async fn the_copies_loop_and_the_lock_leave_the_plans_mailboxes_alone() {
    let hours = Duration::from_secs(10 * 3600);
    for lock in [false, true] {
        let server = empty_mail_server().await;
        let dir = private_tempdir();
        let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
            c.privacy.private.sent_copies = sent_copy_timings();
            c.privacy.private.read_marks = read_marks_timings(hours, hours);
            c.upload_all = upload_window(3, 4);
        })
        .await;
        copies_loop_asleep(&session).await;
        sent_with_copy(&session, 120, 3600).await;
        session.upload_all().await.unwrap();
        // Due now: the loop, or the lock's work, would send it at once.
        session.store.set_batch_due(&[7; 32], local_now() - 1).unwrap();
        let plan = session.store.upload_plan().unwrap().expect("the plan is kept");
        let moment = plan.moments.iter().find(|(key, _)| *key == [7; 32]).expect("mailbox 7 has its moment").1;
        let mut done = session.done.subscribe();
        if lock {
            app.lock().await.unwrap();
        }
        // Watched until the plan's moment itself (whole local seconds, 2 to 4 s after the press), not for a fixed
        // while that a slow lock could stretch past it. The count is read before the clock, so a copy seen while the
        // clock is still before the moment went early.
        loop {
            let delivered = copies_delivered(&server);
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
            if now >= Duration::from_secs(u64::try_from(moment).unwrap()) {
                break;
            }
            assert_eq!(delivered, 0, "not before the plan's moment (locked: {lock})");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if lock {
            let closed = tokio::time::timeout(Duration::from_secs(20), done.wait_for(|d| *d)).await;
            assert!(closed.is_ok(), "the session closes after the plan");
        } else {
            assert!(eventually_within(PATIENT, || copies_delivered(&server) == 1).await);
            upload_over(&session).await;
        }
        assert_eq!(copies_delivered(&server), 1, "once, at the plan's moment");
        assert!(session.store.pending_sent_copies().unwrap().is_empty());
        app.shutdown().await;
    }
}

/// A turn the server refuses counts as left behind, and only a `Retry-After` says the server asks to
/// wait; what was refused waits for its retry, as any batch.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_in_the_plan_is_left_behind_and_a_retry_after_says_the_server_asks_to_wait() {
    use crate::mail::test_server::Reply;
    use std::sync::atomic::{AtomicBool, Ordering};
    let busy = Arc::new(AtomicBool::new(false));
    let asked = Arc::clone(&busy);
    let server = mail_server_answering(move |r| {
        (delivery_to(r, 8)).then(|| match asked.load(Ordering::SeqCst) {
            true => Reply::new(429).header("Retry-After", "3600").body("{\"error\":\"rateLimited\"}"),
            false => Reply::new(503),
        })
    })
    .await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| only_upload_all(c, upload_window(1, 2))).await;
    copies_loop_asleep(&session).await;
    sent_with_copy_from(&session, 7, 0, 3600).await;
    sent_with_copy_from(&session, 8, 0, 3600).await;
    session.upload_all().await.unwrap();
    let status = upload_over(&session).await;
    assert_eq!((status.done, status.total, status.left, status.server_wait), (2, 2, 1, false), "a 5xx: left behind");
    assert_eq!((status.sent, status.addresses), (1, 1), "mailbox 8's copy still waits");
    let retry = session.store.copy_batches().unwrap();
    assert!(retry[0].attempts == 1 && retry[0].due_at > local_now() + 60, "it waits for its retry: {retry:?}");
    busy.store(true, Ordering::SeqCst);
    session.upload_all().await.unwrap();
    let status = upload_over(&session).await;
    assert_eq!((status.total, status.left, status.server_wait), (1, 1, true), "a Retry-After: the server asks to wait");
    let retry = session.store.copy_batches().unwrap();
    assert!(retry[0].due_at >= local_now() + 3500, "never before the server said: {retry:?}");
    app.shutdown().await;
}

/// A batch too large for the server is packed again and its pieces go in the same turn, and marks beyond
/// one `push_marks` (here a request each) go too: the turn leaves nothing behind.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_sends_the_whole_batch_piece_after_piece_and_all_its_marks() {
    use crate::mail::test_server::Reply;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let tries = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&tries);
    let server = mail_server_answering(move |r| {
        (delivery_to(r, 7) && counted.fetch_add(1, Ordering::SeqCst) == 0).then(|| Reply::new(413))
    })
    .await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        only_upload_all(c, upload_window(1, 1));
        c.sync.max_mark_requests = 1;
    })
    .await;
    copies_loop_asleep(&session).await;
    let copies = [sent_with_copy(&session, 0, 3600).await, sent_with_copy(&session, 0, 3600).await];
    read_one_message(&session).await;
    delete_one_message(&session).await;
    session.upload_all().await.unwrap();
    let status = upload_over(&session).await;
    assert_eq!(copies_delivered(&server), 3, "413 for both, then one piece each");
    assert!(copies.iter().all(|&id| session.store.sent_copy(id).unwrap().is_none()));
    assert_eq!((read_marks_sent(&server).len(), deletes_sent(&server).len()), (1, 1), "a request each, both went");
    assert_eq!((status.left, status.sent, status.changes), (0, 0, 0), "nothing left behind");
    app.shutdown().await;
}

/// A batch that releases a copy envelope (its live mail repacked) and the delete mark it frees go in the
/// same turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_repacked_batch_and_the_delete_mark_it_frees_go_in_the_same_turn() {
    use crate::store::{CopyEntry, NewSentMessage, SeenEnvelope};
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| only_upload_all(c, upload_window(1, 1))).await;
    copies_loop_asleep(&session).await;
    let mail = |id: u8| NewSentMessage {
        message_id: [id; 16],
        addr_key: [7; 32],
        from_addr: "a7@nightmail.local".into(),
        to_addr: "bob@nightmail.local".into(),
        subject: "Hola".into(),
        body: zeroize::Zeroizing::new("Hola, Bob.".into()),
        sent_at: 1_900_000_000,
        in_reply_to: None,
    };
    let envelope = "cd".repeat(16);
    let now = local_now();
    let gone = session
        .store
        .with({
            let envelope = envelope.clone();
            move |s| {
                let mut ids = Vec::new();
                for id in [1, 2] {
                    let sent = s.insert_sent(&mail(id))?.id();
                    s.set_sent_state(sent, crate::store::SentState::Sent)?;
                    ids.push(sent);
                }
                let entries = [1, 2].map(|id| CopyEntry { mail: mail(id), to_addr_key: [0xb0; 32], others: vec![] });
                let seen = SeenEnvelope {
                    addr_key: [7; 32],
                    server_id: &envelope,
                    entries: &entries,
                    opaque: false,
                    relink: false,
                };
                s.record_copy_envelope(&seen, None, now, now + 3600)?;
                Ok(ids[0])
            }
        })
        .await
        .unwrap();
    // The first mail deleted: the second is repacked, the envelope waits for it.
    session.store.with(move |s| s.delete_sent_with(gone, now, now + 3600)).await.unwrap();
    assert!(deletes_sent(&server).is_empty());
    session.upload_all().await.unwrap();
    let status = upload_over(&session).await;
    assert_eq!(copies_delivered(&server), 1, "the repacked mail");
    let deletes = deletes_sent(&server);
    assert_eq!(deletes.len(), 1, "then the old envelope, in the same turn");
    assert!(deletes[0].ends_with(&format!("delete?ids={envelope}")));
    assert_eq!((status.left, status.changes), (0, 0));
    app.shutdown().await;
}

/// «Subir todo ahora» in «Máxima privacidad» sends the young copies too.
#[tokio::test(flavor = "multi_thread")]
async fn upload_all_in_maximum_privacy_sends_the_young_copies_too() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.maximum = maximum_timings();
        c.upload_all = upload_window(1, 2);
    })
    .await;
    session.set_privacy_mode(crate::mail::privacy::PrivacyMode::Maximum).await.unwrap();
    copies_loop_asleep(&session).await;
    sent_with_copy_from(&session, 7, 0, 3 * 3600).await;
    sent_with_copy_from(&session, 8, 0, 3 * 3600).await;
    session.upload_all().await.unwrap();
    let status = upload_over(&session).await;
    assert_eq!(batches_delivered(&server), 2);
    assert_eq!((status.left, status.sent), (0, 0));
    app.shutdown().await;
}

/// Behind the lock in «Máxima privacidad» no turn starts after the lock's limit (1 second here): the
/// session closes, the rest stays in the plan and the next unlock sends it.
#[tokio::test(flavor = "multi_thread")]
async fn in_maximum_privacy_no_turn_starts_after_the_locks_limit() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| {
        c.privacy.maximum =
            crate::mail::privacy::ModeTimings { lock_work_max: Some(Duration::from_secs(1)), ..maximum_timings() };
        c.upload_all = upload_window(4, 5);
    })
    .await;
    session.set_privacy_mode(crate::mail::privacy::PrivacyMode::Maximum).await.unwrap();
    copies_loop_asleep(&session).await;
    sent_with_copy(&session, 0, 3 * 3600).await;
    session.upload_all().await.unwrap();
    let mut done = session.done.subscribe();
    app.lock().await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(10), done.wait_for(|d| *d)).await;
    assert!(closed.is_ok(), "the session closes at the limit");
    assert_eq!(copies_delivered(&server), 0, "its moment came after the limit");
    assert!(session.store.upload_plan().unwrap().is_some(), "it stays in the plan");
    drop(session);
    app.unlock(secret("clave")).await.unwrap();
    app.session().await.unwrap().set_private_boxes(false);
    assert!(eventually_within(PATIENT, || copies_delivered(&server) == 1).await, "the next unlock sends it");
    app.shutdown().await;
}

/// An unlock while the upload goes on behind the lock leaves one runner: the plan is not drawn again.
#[tokio::test(flavor = "multi_thread")]
async fn an_unlock_during_the_upload_behind_the_lock_leaves_one_runner() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| only_upload_all(c, upload_window(3, 4))).await;
    copies_loop_asleep(&session).await;
    sent_with_copy_from(&session, 7, 0, 3600).await;
    sent_with_copy_from(&session, 8, 0, 3600).await;
    session.upload_all().await.unwrap();
    let plan = session.store.upload_plan().unwrap();
    app.lock().await.unwrap();
    app.unlock(secret("clave")).await.unwrap();
    let again = app.session().await.unwrap();
    assert!(Arc::ptr_eq(&session, &again), "the same session came back");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(session.store.upload_plan().unwrap(), plan, "not taken up a second time");
    let status = upload_over(&session).await;
    assert_eq!(batches_delivered(&server), 2);
    assert_eq!((status.done, status.total, status.left), (2, 2, 0));
    app.shutdown().await;
}

/// A profile switch in the middle of a run (a lock, then the profile closed for good) stops it; the rest
/// stays in the plan and the next opening sends it.
#[tokio::test(flavor = "multi_thread")]
async fn a_profile_switch_in_the_middle_of_a_run_leaves_the_rest_for_the_next_opening() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| only_upload_all(c, upload_window(5, 6))).await;
    copies_loop_asleep(&session).await;
    sent_with_copy_from(&session, 7, 0, 3600).await;
    sent_with_copy_from(&session, 8, 0, 3600).await;
    session.upload_all().await.unwrap();
    // Before the first turn, the moments set by hand: mailbox 7 at once, mailbox 8 half a minute later.
    let now = local_now();
    let plan = crate::store::UploadPlan {
        total: 2,
        moments: vec![([7; 32], now), ([8; 32], now + 30)],
        ..Default::default()
    };
    session.store.set_upload_plan(&plan).unwrap();
    assert!(eventually_within(PATIENT, || batches_delivered(&server) == 1).await, "mailbox 7's turn");
    let recorded = || session.store.upload_plan().unwrap().is_some_and(|plan| plan.moments.len() == 1);
    assert!(eventually_within(PATIENT, recorded).await, "and the plan knows it");
    app.lock().await.unwrap();
    let plan = session.store.upload_plan().unwrap().expect("the rest stays");
    assert_eq!(plan.moments.iter().map(|(key, _)| key[0]).collect::<Vec<_>>(), [8]);
    assert_eq!(plan.total, 2);
    drop(session);
    assert!(app.shutdown_released().await, "the profile is closed for the switch");
    assert_eq!(batches_delivered(&server), 1, "the switch stopped the run");

    let mut config = polling_config(dir.path(), &server);
    only_upload_all(&mut config, upload_window(1, 2));
    let app = app_with(config, Arc::new(|_| {}));
    app.unlock(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    session.set_private_boxes(false);
    assert!(eventually_within(PATIENT, || batches_delivered(&server) == 2).await, "the next opening sends the rest");
    let status = upload_over(&session).await;
    assert_eq!((status.done, status.total, status.left), (2, 2, 0));
    assert_eq!(batches_delivered(&server), 2, "mailbox 7 not sent again");
    app.shutdown().await;
}

/// A plan in the store with nothing running it (a runner lost to a store error) is not «running», and a
/// press takes it up again.
#[tokio::test(flavor = "multi_thread")]
async fn a_press_takes_up_a_plan_nothing_runs() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| only_upload_all(c, upload_window(1, 2))).await;
    copies_loop_asleep(&session).await;
    sent_with_copy(&session, 0, 3600).await;
    let stuck = crate::store::UploadPlan { total: 1, moments: vec![([7; 32], local_now())], ..Default::default() };
    session.store.set_upload_plan(&stuck).unwrap();
    let status = session.upload_status().await.unwrap();
    assert!(!status.running, "nothing runs it");
    assert!(session.upload_all().await.unwrap().running, "the press takes it up");
    assert!(eventually_within(PATIENT, || copies_delivered(&server) == 1).await);
    assert_eq!(upload_over(&session).await.left, 0);
    app.shutdown().await;
}

/// Unlocking a profile that is not waiting for a restore looks for its new addresses on the chain quietly: without
/// Midnight it says nothing to the UI (no restore result or failure, no address change) and resumes work as usual.
#[tokio::test(flavor = "multi_thread")]
async fn unlocking_looks_for_new_addresses_quietly() {
    let dir = private_tempdir();
    let (app, events) = make_app(dir.path());
    app.create_seed_now(secret("uno")).await.unwrap();
    app.lock().await.unwrap();
    app.unlock(secret("uno")).await.unwrap();
    let seen = wait_event(&events, |e| matches!(e, AppEvent::ResumeStarted | AppEvent::ResumeFailed { .. } | AppEvent::Resumed { .. })).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let seen: Vec<_> = seen.into_iter().chain(events.lock().unwrap().clone()).collect();
    assert!(
        !seen.iter().any(|e| matches!(e, AppEvent::Recovered { .. } | AppEvent::RecoverFailed { .. } | AppEvent::AddressesChanged)),
        "{seen:?}"
    );
    app.shutdown().await;
}

/// The mail waiting for its turn ([`crate::mail::send::paced`]) outlives a lock, an unlock and a close: while the
/// registry cannot be read it neither goes nor fails, the lock still closes, and the next opening takes it up.
#[tokio::test(flavor = "multi_thread")]
async fn mail_waiting_for_its_turn_outlives_locks_and_closes() {
    use crate::store::{NewRecipient, NewSentMessage, SentState};
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let quick = |c: &mut AppConfig| c.cover.write_mean = Duration::from_millis(20);
    let (app, session, events) = polling_app_with(dir.path(), &server, quick).await;
    session.set_private_boxes(true);
    assert!(session.outbox.paced());
    let now = crate::mail::client::local_now();
    let mail = NewSentMessage {
        message_id: [3; 16],
        addr_key: [7; 32],
        from_addr: "a7@nightmail.local".into(),
        to_addr: "bob@nightmail.local".into(),
        subject: "Hola".into(),
        body: zeroize::Zeroizing::new("Hola, Bob.".into()),
        sent_at: 1_900_000_000,
        in_reply_to: None,
    };
    let to = NewRecipient { address: mail.to_addr.clone(), addr_key: [0xb0; 32], due_at: Some(now - 5), reply_hidden: false };
    let id = session.store.with(move |s| Ok(s.insert_sent_many(&mail, &[to])?.id())).await.unwrap();
    let due = |s: &Session| s.store.sent_recipients(id).unwrap()[0].due_at;
    let state = |s: &Session| s.store.sent_recipients(id).unwrap()[0].state;
    let view = session.get_sent(id).await.unwrap();
    assert!(view.summary.waiting_turn && view.summary.status == super::send::SentStatusView::Queued);

    // A lock while it waits: it is tried behind the lock screen (the registry does not answer: it keeps its place, for
    // later), and the session still closes.
    app.lock().await.unwrap();
    tokio::time::timeout(Duration::from_secs(90), app.wait_closed()).await.expect("the lock closes");
    assert_eq!(state(&session), SentState::Queued);
    assert!(due(&session).is_some_and(|at| at > now), "tried once, and again later");
    let store = Arc::clone(&session.store);
    store.set_recipient_due(id, 0, now - 5).unwrap();
    drop(session);

    // The next opening: the pace runs from the start and the loop takes it up.
    app.unlock(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    assert!(eventually_within(Duration::from_secs(20), || due(&session).is_some_and(|at| at > now)).await);
    assert_eq!(state(&session), SentState::Queued, "it never failed by itself");
    assert_eq!(batches_delivered(&server), 0);
    assert!(events.lock().unwrap().iter().any(|e| matches!(e, AppEvent::Synced { .. })), "the list is drawn again");

    app.shutdown().await;
}

/// A mail that failed while it waited for its turn: the notice lists it once none of its recipients waits, also after
/// the app was closed, and no more once seen.
#[tokio::test(flavor = "multi_thread")]
async fn a_failure_in_the_queue_is_told_at_the_next_opening_and_only_until_seen() {
    use crate::store::{NewRecipient, NewSentMessage, SendFailure, SentState};
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |_| {}).await;
    let later = crate::mail::client::local_now() + 100_000;
    let insert = |tag: u8| {
        let to = |name: &str, key: u8| NewRecipient {
            address: format!("{name}@nightmail.local"),
            addr_key: [key; 32],
            due_at: Some(later),
            reply_hidden: false,
        };
        let mail = NewSentMessage {
            message_id: [tag; 16],
            addr_key: [7; 32],
            from_addr: "a7@nightmail.local".into(),
            to_addr: "bob@nightmail.local".into(),
            subject: "Hola".into(),
            body: zeroize::Zeroizing::new("Hola.".into()),
            sent_at: 1_900_000_000,
            in_reply_to: None,
        };
        session.store.insert_sent_many(&mail, &[to("bob", 0xb0), to("carol", 0xc0)]).unwrap().id()
    };
    let (one, other) = (insert(3), insert(4));
    session.store.fail_in_queue(one, 0, SendFailure::Network).unwrap();
    assert!(session.queue_failures().await.unwrap().is_empty(), "the other recipient still waits");
    session.store.set_recipient_state(one, 1, SentState::Sent).unwrap();
    assert_eq!(session.queue_failures().await.unwrap(), [one]);
    for position in [0, 1] {
        session.store.fail_in_queue(other, position, SendFailure::DailyLimit).unwrap();
    }
    drop(session);
    app.lock().await.unwrap();
    app.unlock(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    assert_eq!(session.queue_failures().await.unwrap(), [one, other], "nobody saw them before the lock");
    let too_many = vec![0; super::MAX_BULK_IDS + 1];
    assert_eq!(session.dismiss_queue_failures(too_many).await.unwrap_err(), AppError::Core(CoreError::InvalidInput));
    session.dismiss_queue_failures(vec![one]).await.unwrap();
    assert_eq!(session.queue_failures().await.unwrap(), [other]);
    session.dismiss_queue_failures(vec![other]).await.unwrap();
    drop(session);
    app.lock().await.unwrap();
    app.unlock(secret("clave")).await.unwrap();
    assert!(app.session().await.unwrap().queue_failures().await.unwrap().is_empty());
    app.shutdown().await;
}

/// Closing the window asks while anything has not gone out (here a copy of «Enviados»
/// hours away, and a mail being sent at that very moment), and «Enviar ahora y cerrar» locks and sends it all at once,
/// without waiting for its moment; then nothing is left to ask about.
#[tokio::test(flavor = "multi_thread")]
async fn send_now_sends_what_has_not_gone_out_at_once_behind_the_lock() {
    let server = empty_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app_with(dir.path(), &server, |c| only_upload_all(c, upload_window(30, 40))).await;
    copies_loop_asleep(&session).await;
    assert!(!app.unsent_pending().await, "nothing waiting: the window just closes");
    {
        let _sending = in_flight(&session, "send_mail");
        assert!(app.unsent_pending().await, "a mail pressed a moment before closing counts before it is stored");
    }
    let copy = sent_with_copy_from(&session, 7, 0, 3600).await;
    assert!(app.unsent_pending().await, "a copy hours away counts too");
    let locked = std::sync::atomic::AtomicBool::new(false);
    let sent = app.send_now(|| locked.store(true, std::sync::atomic::Ordering::SeqCst));
    tokio::time::timeout(Duration::from_secs(20), sent).await.expect("at once, not at its moment");
    assert!(locked.load(std::sync::atomic::Ordering::SeqCst), "the profile was locked, and the UI told");
    assert!(!app.status().await.unlocked);
    assert_eq!(copies_delivered(&server), 1);
    assert!(session.store.sent_copy(copy).unwrap().is_none());
    assert!(!app.unsent_pending().await, "nothing left to ask about");
    app.shutdown().await;
}

// ---------- What the other installations are still to be told, at a lock ----------

/// A mail server with the private boxes of the profile's own channel (written once, read by id) and empty mailboxes.
async fn boxes_mail_server() -> crate::mail::test_server::TestServer {
    use crate::mail::test_server::{Reply, TestServer};
    let boxes = Arc::new(StdMutex::new(std::collections::HashMap::<String, Vec<u8>>::new()));
    TestServer::start(move |r| {
        if let Some(id) = r.target.strip_prefix("/v1/boxes/") {
            if id == "news" {
                return Reply::new(404);
            }
            let mut boxes = boxes.lock().unwrap();
            return match r.method.as_str() {
                "GET" => boxes.get(id).map_or_else(|| Reply::new(404), |record| Reply::new(200).body(record.clone())),
                "POST" if boxes.contains_key(id) => Reply::new(409).body(r#"{"error":"box_exists"}"#),
                _ => {
                    // A slow server: the round that writes takes a moment.
                    std::thread::sleep(Duration::from_millis(300));
                    boxes.insert(id.to_owned(), r.body.clone());
                    Reply::new(200).body(r#"{"status":"stored"}"#)
                }
            };
        }
        if r.target.starts_with("/v1/bulletin") {
            return Reply::new(404);
        }
        if r.target == "/v1/time" {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            Reply::new(200).body(format!("{{\"time\":{now}}}"))
        } else {
            Reply::new(200).body("{\"messages\":[],\"next\":0}")
        }
    })
    .await
}

/// A lock (and so a profile switch, which locks first) with something the other installation is still to be told:
/// the lock answers at once, the session tells it behind the lock screen as work of its own (a switch leaves it
/// finishing in the background, `previous_closing`, instead of waiting or cutting it), and then closes by itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_tells_the_other_installation_behind_the_lock_screen_without_making_anyone_wait() {
    use crate::mail::devices::{DeviceEvent, ProfileSync};
    let server = boxes_mail_server().await;
    let dir = private_tempdir();
    let (app, session, _) = polling_app(dir.path(), &server).await;
    session.devices.set_enabled(true);
    // The profile's other installation, on another computer: the same 24 words, a store of its own.
    let other_dir = private_tempdir();
    let scope = crate::store::StoreScope { network: "devnet".into(), contract: "c1".into() };
    let other_store = Arc::new(LocalStore::open(&other_dir.path().join("db"), &[5; 32], &scope).unwrap());
    let transport = Arc::new(crate::transport::Transport::direct(&TransportConfig::default()).unwrap());
    let client = MailboxClient::new(transport, server.base.clone(), session.config.mail_client);
    let other = ProfileSync::new(Arc::clone(&other_store), client, session.keys.devices_seed(), session.config.devices, true);
    session.devices.round().await;
    other.round().await;
    session.devices.round().await;
    assert_eq!(session.devices.peers().await.unwrap().1.len(), 1, "they know each other");
    // A mail read here a moment before locking, not told yet.
    let read = DeviceEvent::Read { addr_key: [7; 32], server_id: "0123456789abcdef0123456789abcdef".into(), is_read: true };
    session.store.queue_device_events(&[read.encode().unwrap()]).unwrap();
    assert!(session.devices.waiting_to_tell().await);
    let started = Instant::now();
    app.lock().await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1), "the lock never waits for it");
    // Told behind the lock screen; meanwhile a switch would leave the session finishing in the background.
    assert!(eventually(|| app.previous_closing()).await, "a switch now leaves it finishing in the background");
    tokio::time::timeout(Duration::from_secs(30), app.wait_closed()).await.expect("it closes by itself once told");
    assert!(session.store.device_queue(1).unwrap().is_empty(), "nothing left to tell");
    assert!(!session.devices.waiting_to_tell().await);
    other.round().await;
    assert_eq!(other_store.device_waiting_count().unwrap(), 1, "the other installation has it, for when the mail comes");
    app.shutdown().await;
}

// ---------- The private boxes at an unlock and at «Actualizar» ----------

/// A mail server with the news of the boxes (always empty, and slow: [`NEWS_TAKES`]) and rounds of an
/// hour, no box written: every request is noted with when it came.
async fn boxes_news_server() -> (crate::mail::test_server::TestServer, Arc<StdMutex<Vec<(Instant, String)>>>) {
    boxes_news_server_with(Arc::new(std::sync::atomic::AtomicBool::new(true))).await
}

/// [`boxes_news_server`], whose sealed list of conversations answers (there is none) once `list_open` is set.
async fn boxes_news_server_with(
    list_open: Arc<std::sync::atomic::AtomicBool>,
) -> (crate::mail::test_server::TestServer, Arc<StdMutex<Vec<(Instant, String)>>>) {
    use crate::mail::test_server::{Reply, TestServer};
    let seen: Arc<StdMutex<Vec<(Instant, String)>>> = Arc::default();
    let log = Arc::clone(&seen);
    let server = TestServer::start(move |r| {
        log.lock().unwrap().push((Instant::now(), format!("{} {}", r.method, r.target)));
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        if r.target == "/v1/boxes/news" {
            std::thread::sleep(NEWS_TAKES);
            return Reply::new(200).body(crate::mail::box_news::Tranche::body_of(now, now - now % 3600 - 3600, now, &[]));
        }
        if r.target.starts_with("/v1/lists/") && r.method == "GET" {
            return Reply::new(404).body(r#"{"error":"not_found"}"#).once(Arc::clone(&list_open));
        }
        if r.target.starts_with("/v1/boxes/") || r.target.starts_with("/v1/bulletin") {
            return Reply::new(404).body(r#"{"error":"not_found"}"#);
        }
        if r.target == "/v1/pow" {
            return Reply::new(200).body(r#"{"pow":null}"#);
        }
        if r.target == "/v1/time" {
            return Reply::new(200).body(format!(r#"{{"time":{now},"round":3600}}"#));
        }
        Reply::new(200).body(r#"{"messages":[],"next":0}"#)
    })
    .await;
    (server, seen)
}

/// How long a download of the news takes: refreshes asked meanwhile are that download's, whatever the load.
const NEWS_TAKES: Duration = Duration::from_millis(1500);

/// The box reads (not the news) the server saw from `from` on.
fn box_reads_since(seen: &StdMutex<Vec<(Instant, String)>>, from: Instant) -> Vec<Instant> {
    let is_box = |target: &str| target.strip_prefix("GET /v1/boxes/").is_some_and(|id| id.len() == 64);
    seen.lock().unwrap().iter().filter(|(at, target)| *at >= from && is_box(target)).map(|(at, _)| *at).collect()
}

/// An unlock asks for the mail at once, also what waits in a conversation's private
/// boxes. Here the cover's rounds are the server's hour and the boxes' loop would wait an hour as well: the unlock's
/// round downloads the news at once and the conversation's boxes are read within the window a refresh gives the
/// mailboxes, not at the round's pace. «Actualizar» then starts a round of its own at once, just one however often
/// it is pressed.
#[tokio::test(flavor = "multi_thread")]
async fn after_an_unlock_and_at_refresh_the_private_boxes_are_read_at_once_not_at_their_pace() {
    let (server, seen) = boxes_news_server().await;
    let dir = private_tempdir();
    let hour = Duration::from_secs(3600);
    let slow = |c: &mut AppConfig| {
        c.channels.poll = (hour, hour);
        c.devices.poll = (hour, hour);
    };
    let (app, session, _) = polling_app_with(dir.path(), &server, slow).await;
    let now = crate::mail::client::local_now();
    session.store.with(move |s| s.conversation_open(&[7; 32], &[0x55; 32], now)).await.unwrap();
    drop(session);
    app.lock().await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), app.wait_closed()).await.expect("the lock closes");

    let unlocked = Instant::now();
    app.unlock(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    // Generous for a loaded machine: without the refresh they would wait for a round of an hour.
    let patience = Duration::from_secs(30);
    assert!(
        eventually_within(patience, || !box_reads_since(&seen, unlocked).is_empty()).await,
        "the conversation's boxes are read right after the unlock"
    );
    assert_eq!(session.cover.round(), hour, "though a round of the cover lasts an hour");
    let news = |from: Instant| {
        seen.lock().unwrap().iter().filter(|(at, target)| *at >= from && target == "GET /v1/boxes/news").count()
    };
    assert_eq!(news(unlocked), 1, "the unlock's round downloads the news once");

    // «Actualizar»: a round now, its news and its reads at once. Pressed twice more while its news are on their way:
    // still that one round, not three.
    let pressed = Instant::now();
    session.sync_now();
    assert!(eventually_within(patience, || news(pressed) == 1).await, "a refresh downloads the news at once");
    session.sync_now();
    session.sync_now();
    assert!(
        eventually_within(patience, || !box_reads_since(&seen, pressed).is_empty()).await,
        "a refresh reads the boxes again at once"
    );
    tokio::time::sleep(NEWS_TAKES * 2).await;
    assert_eq!(news(pressed), 1, "the presses during the download are that round's");
    app.shutdown().await;
}

/// Just restored with the 24 words: the conversations are learned after the opening's turn of the boxes (from the
/// sealed list and the profile's channel), and their boxes are read as soon as one of those says so, not at the next
/// turn (an hour here). The inbox says «Buscando correo nuevo…» (`restoring`) until the boxes have been read after
/// every place conversations come from.
#[tokio::test(flavor = "multi_thread")]
async fn just_restored_the_boxes_of_conversations_learned_late_are_read_at_once() {
    let list_open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (server, _seen) = boxes_news_server_with(Arc::clone(&list_open)).await;
    let dir = private_tempdir();
    let hour = Duration::from_secs(3600);
    // Without the profile's channel and the cover traffic: the sealed list is then the only place conversations come
    // from, and the boxes' turn is a random moment of the hour (the channel's first reading, through a cover whose
    // round is the server's hour here, could take longer than the test waits).
    let slow = |c: &mut AppConfig| {
        c.channels.poll = (hour, hour);
        c.devices.poll = (hour, hour);
        c.boxes_off = true;
    };
    let (app, session, _) = polling_app_with(dir.path(), &server, slow).await;
    let now = crate::mail::client::local_now();
    session.store.with(move |s| s.mark_restored(now)).await.unwrap();
    drop(session);
    app.lock().await.unwrap();
    tokio::time::timeout(Duration::from_secs(60), app.wait_closed()).await.expect("the lock closes");

    app.unlock(secret("clave")).await.unwrap();
    let session = app.session().await.unwrap();
    let polls = || session.box_polls.load(std::sync::atomic::Ordering::SeqCst);
    // The opening's turn (its news first) finds no conversation yet.
    tokio::time::sleep(NEWS_TAKES * 2).await;
    assert_eq!(session.restored().await.unwrap(), views::ProfileRestore::Restoring);
    // A conversation is learned (as a round of the profile's channel does), and said.
    let before = polls();
    session.store.with(move |s| s.conversation_open(&[7; 32], &[0x55; 32], now)).await.unwrap();
    session.boxes_wake.notify_one();
    let patience = Duration::from_secs(40);
    let listed = || session.list_tried.load(std::sync::atomic::Ordering::SeqCst);
    let ok = eventually_within(patience, || polls() > before || listed()).await;
    assert!(
        ok && !listed(),
        "its boxes are read at once, before the sealed list has answered, and though a turn lasts an hour \
         (readings {} from {before}, list asked: {})",
        polls(),
        listed()
    );
    assert_eq!(session.restored().await.unwrap(), views::ProfileRestore::Restoring, "the list may bring more");
    // The list answers: the boxes are read once more, and the restore has brought what there was.
    let read = polls();
    list_open.store(true, std::sync::atomic::Ordering::SeqCst);
    let end = tokio::time::Instant::now() + patience;
    while session.restored().await.unwrap() == views::ProfileRestore::Restoring && tokio::time::Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(session.restored().await.unwrap(), views::ProfileRestore::Restored);
    assert!(polls() > read, "read again after the list");
    app.shutdown().await;
}
