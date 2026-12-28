//! The keys of our addresses at the level of the app: the same profile on two installations, a profile from before
//! the X-Wing keys, and the loop that hands the keys in.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::app::tests::{app_with, config_on, make_app, private_tempdir, secret};
use crate::app::{App, AppConfig, AppError, Session};
use crate::envelope::seal_envelope;
use crate::mail::fake_mailbox::{FakeMailbox, TestBox, kem_reply};
use crate::mail::inbox::tests::NoRegistry;
use crate::mail::kem::PublishTimes;
use crate::mail::send::SendError;
use crate::mail::sync::{MailSync, SyncConfig, SyncTarget};
use crate::mail::test_server::{Reply, Request, TestServer};
use crate::store::{Address, MessageFilter, SlotKind};

const MIME: &[u8] = b"From: Tienda <tienda@example.com>\r\nTo: juan@nightmail.local\r\nSubject: Pedido\r\n\
Date: Thu, 19 Nov 2026 10:00:00 +0000\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nGracias por tu compra.\r\n";

fn address(key: u8, kind: SlotKind, j: u32) -> Address {
    Address {
        addr_key: [key; 32],
        kind,
        n: 0,
        j,
        display: format!("a{key}@nightmail.local"),
        name: Some(format!("a{key}")),
        created_at: 1,
    }
}

const NO_WAIT: (Duration, Duration) = (Duration::ZERO, Duration::ZERO);

/// As the orchestrator leaves an address created `ago` seconds ago: stored, and with it that its key is to be handed
/// in, here `due` seconds from now.
async fn create(session: &Session, key: u8, kind: SlotKind, ago: i64, due: i64) {
    let now = crate::mail::client::local_now();
    let address = Address { created_at: now - ago, ..address(key, kind, u32::from(key)) };
    let store = move |s: &crate::store::LocalStore| {
        s.insert_address(&address)?;
        s.set_kem_published(&[key; 32], false, now + due)
    };
    session.store.with(store).await.unwrap();
}

async fn add(session: &Session, address: Address) {
    session.store.with(move |s| s.insert_address(&address)).await.unwrap();
}

async fn target(session: &Session, key: u8) -> SyncTarget {
    session.targets().await.unwrap().into_iter().find(|t| t.addr_key == [key; 32]).unwrap()
}

/// One round of mail for `target` against `server`, into the session's own store.
async fn round(session: &Session, server: &TestServer, target: SyncTarget) -> usize {
    let transport = Arc::new(crate::transport::Transport::direct(&crate::transport::TransportConfig::default()).unwrap());
    let client = crate::mail::client::MailboxClient::new(transport, server.base.clone(), session.config.mail_client);
    let sync = MailSync::new(client, Arc::clone(&session.store), SyncConfig::default(), "nightmail.local");
    sync.sync_all(&[target], &NoRegistry).await.unwrap().stored
}

async fn subjects(session: &Session) -> Vec<Option<String>> {
    let list = session.store.with(|s| s.list_messages(&MessageFilter::default())).await.unwrap();
    list.into_iter().map(|m| m.parsed.subject).collect()
}

/// A mail sealed while only the first installation exists is read by it, by a second installation restored from the
/// 24 words afterwards, and by neither with another profile's words: the key comes from the words alone, and the
/// registry's `encPk` of the address is the same on both.
#[tokio::test(flavor = "multi_thread")]
async fn a_profile_restored_from_its_words_reads_what_was_waiting_and_so_do_two_devices() {
    let first_dir = private_tempdir();
    let (first, _) = make_app(first_dir.path());
    let phrase = first.create_seed_now(secret("uno")).await.unwrap();
    let a = first.session().await.unwrap();
    add(&a, address(7, SlotKind::Mailbox, 0)).await;
    let mine = target(&a, 7).await;

    // What the sender had: the key the server handed out, checked against the registry's hash.
    let (fake, server) = FakeMailbox::serve(0).await;
    let tb = TestBox { addr_key: [7; 32], kem_seed: *mine.keys.kem_seed, auth_seed: *mine.keys.auth_seed };
    fake.add_box(&tb);
    assert!(crate::mail::kem::key_checks_out(mine.keys.kem_public.as_slice(), &mine.keys.enc_pk));
    fake.deliver_envelope(&tb, seal_envelope(&[7; 32], mine.keys.kem_public.as_slice(), MIME).unwrap());

    // The second installation, from the words, after the mail was sealed.
    let second_dir = private_tempdir();
    let (second, _) = make_app(second_dir.path());
    second.restore_seed(secret(&phrase.phrase), secret("dos")).await.unwrap();
    let b = second.session().await.unwrap();
    add(&b, address(7, SlotKind::Mailbox, 0)).await;
    let restored = target(&b, 7).await;
    assert_eq!(restored.keys.enc_pk, mine.keys.enc_pk, "the registry names the same key");
    assert_eq!(restored.keys.kem_public, mine.keys.kem_public);
    assert_eq!(round(&b, &server, restored).await, 1);
    assert_eq!(subjects(&b).await, [Some("Pedido".to_owned())]);
    // The first one reads it too: both installations have the mail.
    assert_eq!(round(&a, &server, mine).await, 1);
    assert_eq!(subjects(&a).await, [Some("Pedido".to_owned())]);

    // Other words: another key for the same slot, and the envelope does not open.
    let other_dir = private_tempdir();
    let (other, _) = make_app(other_dir.path());
    other.create_seed_now(secret("tres")).await.unwrap();
    let c = other.session().await.unwrap();
    add(&c, address(7, SlotKind::Mailbox, 0)).await;
    let stranger = target(&c, 7).await;
    assert_ne!(stranger.keys.enc_pk, tb.enc_pk());
    let envelope = seal_envelope(&[7; 32], &tb.kem_public(), MIME).unwrap();
    assert!(crate::envelope::open_envelope(&stranger.keys.kem_seed, &[7; 32], &envelope).is_err());
    // Another slot of the same profile has another key: two addresses share nothing.
    add(&a, address(8, SlotKind::Alias, 0)).await;
    assert_ne!(target(&a, 8).await.keys.enc_pk, tb.enc_pk());
    for app in [first, second, other] {
        app.shutdown().await;
    }
}

/// A profile whose address was registered with the encryption before this one (what migration v28 leaves): it
/// opens, its mail is there, the address is shown as no longer working, nothing is asked of the server for it and
/// nothing is sent from it. A new address works beside it.
#[tokio::test(flavor = "multi_thread")]
async fn a_profile_from_before_opens_with_its_mail_and_its_address_marked_as_no_longer_working() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&seen);
    let server = TestServer::start(move |request: &Request| {
        log.lock().unwrap().push(format!("{} {}", request.method, request.target));
        Reply::new(404)
    })
    .await;
    let dir = private_tempdir();
    let quick = (Duration::from_millis(20), Duration::from_millis(40));
    let times = PublishTimes { confirmed: quick, retry: quick, refused: quick, between: quick, new: quick };
    let config = || AppConfig { kem: times, ..config_on(dir.path(), &format!("http://{}", server.base.host())) };
    let app = app_with(config(), Arc::new(|_| {}));
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();
    add(&session, address(7, SlotKind::Mailbox, 0)).await;
    let new = crate::store::NewMessage {
        addr_key: [7; 32],
        server_id: "m1".into(),
        received_at: 100,
        size_bucket: 4096,
        raw: MIME.to_vec(),
        parsed: crate::store::ParsedFields::default(),
    };
    let id = session.store.with(move |s| s.insert_message(&new)).await.unwrap().unwrap();
    session.store.with(|s| s.mark_addresses_outdated()).await.unwrap();
    drop(session);
    app.shutdown().await;

    // Opened again, as after the update.
    let app: App = app_with(config(), Arc::new(|_| {}));
    app.unlock(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();
    let shown = session.addresses().await.unwrap();
    assert_eq!(shown.len(), 1, "still listed");
    assert!(shown[0].outdated && shown[0].display == "a7@nightmail.local");
    // Its mail is where it was and reads as before.
    let detail = session.message(id).await.unwrap();
    assert_eq!(detail.summary.subject.as_deref(), Some("Pedido"));
    assert!(detail.text.as_deref().unwrap().contains("Gracias"));
    // It is not read from the server any more, its key is not handed in, and nothing is sent from it.
    assert!(session.targets().await.unwrap().is_empty());
    let error = session
        .send_mail(hex::encode([7u8; 32]), vec!["b@nightmail.local".into()], "Hola".into(), secret("x"), None, 1)
        .await
        .unwrap_err();
    assert_eq!(error, AppError::Send(SendError::SenderOutdated));
    tokio::time::sleep(Duration::from_millis(400)).await;
    let about_it = |line: &String| line.contains(&hex::encode([7u8; 32])) || line.contains("/v1/kem");
    assert_eq!(seen.lock().unwrap().iter().filter(|line| about_it(line)).count(), 0, "{:?}", seen.lock().unwrap());

    // A new address beside it is a normal one.
    add(&session, address(8, SlotKind::Alias, 0)).await;
    let shown = session.addresses().await.unwrap();
    let outdated: Vec<bool> = shown.iter().map(|a| a.outdated).collect();
    assert_eq!(outdated.iter().filter(|o| **o).count(), 1);
    assert_eq!(session.targets().await.unwrap().iter().map(|t| t.addr_key).collect::<Vec<_>>(), [[8u8; 32]]);
    assert_eq!(session.message(id).await.unwrap().summary.id, id, "nothing was deleted");
    app.shutdown().await;
}

/// The app was closed right after two addresses were created, their keys still to be handed in. Once it opens again
/// each key goes up on a connection of its own, never one right after the other, again while the server does not know
/// the address yet, and not again once the server has it.
#[tokio::test(flavor = "multi_thread")]
async fn the_keys_left_pending_when_the_app_closed_go_up_apart_and_each_on_its_own_connection() {
    type Uploads = Vec<(Instant, [u8; 32], Vec<u8>)>;
    let uploads: Arc<Mutex<Uploads>> = Arc::default();
    let held: Arc<Mutex<std::collections::HashMap<[u8; 32], Vec<u8>>>> = Arc::default();
    let (seen, keys) = (Arc::clone(&uploads), Arc::clone(&held));
    let server = TestServer::start(move |request: &Request| {
        let Some(addr) = request.target.strip_prefix("/v1/kem/") else { return Reply::new(404) };
        let addr_key: [u8; 32] = hex::decode(addr).unwrap().try_into().unwrap();
        let mut seen = seen.lock().unwrap();
        seen.push((Instant::now(), addr_key, request.body.clone()));
        // The first try of the first address: the server has not seen its registration yet.
        if seen.len() == 1 {
            return Reply::new(404).header("Retry-After", "1").body(r#"{"error":"unknown_address"}"#);
        }
        kem_reply(&mut keys.lock().unwrap(), request).unwrap()
    })
    .await;
    let dir = private_tempdir();
    let long = (Duration::from_secs(3600), Duration::from_secs(3600));
    let between = (Duration::from_millis(700), Duration::from_millis(900));
    let times = PublishTimes { confirmed: long, retry: long, refused: long, between, new: NO_WAIT };
    let config = AppConfig { kem: times, ..config_on(dir.path(), &format!("http://{}", server.base.host())) };
    let app = app_with(config, Arc::new(|_| {}));
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();
    for (key, kind) in [(7u8, SlotKind::Mailbox), (8, SlotKind::Alias)] {
        // Both due in a moment, once the app has been closed.
        create(&session, key, kind, 5, 3).await;
    }
    drop(session);
    app.lock().await.unwrap();
    assert_eq!(uploads.lock().unwrap().len(), 0, "closed before either went");
    app.unlock(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();
    let done = || held.lock().unwrap().len() == 2;
    let started = Instant::now();
    while !done() && started.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(done(), "both keys handed in");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let uploads = uploads.lock().unwrap().clone();
    // One address twice (refused at first, taken later, no sooner than the 5 s the wait is held to) and the other
    // once, meanwhile or after.
    let order: Vec<[u8; 32]> = uploads.iter().map(|(_, addr_key, _)| *addr_key).collect();
    assert_eq!(order.len(), 3, "nothing is handed in again once the server has it");
    let again = order.iter().rposition(|addr_key| *addr_key == order[0]).unwrap();
    assert!(again > 0 && order.iter().filter(|addr_key| **addr_key != order[0]).count() == 1);
    assert!(uploads[again].0 - uploads[0].0 >= Duration::from_secs(5), "the wait before the same address again");
    for pair in uploads.windows(2).filter(|pair| pair[0].1 != pair[1].1) {
        let apart = pair[1].0 - pair[0].0;
        assert!(apart >= between.0, "never right after another address: {apart:?}");
    }
    // Each on a connection of its own: the server saw as many connections as requests, the session's other ones
    // (the mail of the two addresses) included.
    let (connections, requests) = server.one_request_each().await;
    let others: Vec<&str> =
        requests.iter().filter(|r| !r.target.starts_with("/v1/kem/")).map(|r| r.target.as_str()).collect();
    assert_eq!(connections, 3 + others.len(), "{others:?}");
    // What went up is each address's own key, the one its registry record names.
    for key in [7u8, 8] {
        let target = target(&session, key).await;
        assert_eq!(held.lock().unwrap()[&[key; 32]], target.keys.kem_public.to_vec());
        let state = session.store.with(move |s| s.kem_published(&[key; 32])).await.unwrap().unwrap();
        assert!(state.confirmed && state.check_at > crate::mail::client::local_now() + 3000);
    }
    for request in server.requests().iter().filter(|r| r.target.starts_with("/v1/kem/")) {
        for header in ["authorization", "cookie", "x-nightmail-signature"] {
            assert!(request.header(header).is_none(), "{header}: nothing says who hands it in");
        }
    }
    app.shutdown().await;
}

/// The uploads of keys a server saw: when, and of which address.
type Uploads = Arc<Mutex<Vec<(Instant, u8)>>>;

/// A server that takes the key of each address at its second try: at the first it has not seen the registration yet.
async fn taking_at_the_second_try() -> (Uploads, TestServer) {
    let uploads = Uploads::default();
    let seen = Arc::clone(&uploads);
    let server = TestServer::start(move |request: &Request| {
        let Some(addr) = request.target.strip_prefix("/v1/kem/") else { return Reply::new(404) };
        let key = hex::decode(addr).unwrap()[0];
        let mut seen = seen.lock().unwrap();
        seen.push((Instant::now(), key));
        if seen.iter().filter(|(_, of)| *of == key).count() == 1 {
            return Reply::new(404).header("Retry-After", "5").body(r#"{"error":"unknown_address"}"#);
        }
        Reply::new(200).body(r#"{"status":"stored"}"#)
    })
    .await;
    (uploads, server)
}

/// Addresses created one after the other: each key goes up as if it were the only one, at once and again when the
/// server asks for it, on a connection of its own.
#[tokio::test(flavor = "multi_thread")]
async fn the_keys_of_three_addresses_created_one_after_the_other_go_up_at_once() {
    each_new_key_goes_at_once(false).await;
}

/// The same while an address that is not new waits for its turn (here an hour).
#[tokio::test(flavor = "multi_thread")]
async fn the_key_of_a_new_address_does_not_wait_for_an_old_one() {
    each_new_key_goes_at_once(true).await;
}

async fn each_new_key_goes_at_once(with_an_old_one: bool) {
    let (uploads, server) = taking_at_the_second_try().await;
    let dir = private_tempdir();
    let long = (Duration::from_secs(3600), Duration::from_secs(3600));
    let times = PublishTimes { confirmed: long, retry: long, refused: long, between: long, new: NO_WAIT };
    let config = AppConfig { kem: times, ..config_on(dir.path(), &format!("http://{}", server.base.host())) };
    let app = app_with(config, Arc::new(|_| {}));
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();
    if with_an_old_one {
        // One this installation never dealt with: the loop is at its wait when the others come.
        add(&session, address(6, SlotKind::Mailbox, 0)).await;
        session.addresses_changed();
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let mut created = Vec::new();
    for (key, kind) in [(7u8, SlotKind::Mailbox), (8, SlotKind::Alias), (9, SlotKind::Alias)] {
        create(&session, key, kind, 0, 0).await;
        created.push((key, Instant::now()));
        session.addresses_changed();
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }
    let started = Instant::now();
    while uploads.lock().unwrap().len() < 6 && started.elapsed() < Duration::from_secs(15) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let uploads = uploads.lock().unwrap().clone();
    assert_eq!(uploads.len(), 6, "each one twice, and nothing for the old one: {uploads:?}");
    for (key, at) in created {
        let tries: Vec<Duration> = uploads.iter().filter(|(_, of)| *of == key).map(|(when, _)| *when - at).collect();
        assert!(tries[0] < Duration::from_secs(1), "{key}: at once: {tries:?}");
        let again = tries[1] - tries[0];
        assert!((Duration::from_secs(4)..Duration::from_secs(7)).contains(&again), "{key}: as asked: {again:?}");
    }
    let (connections, requests) = server.one_request_each().await;
    let others = requests.iter().filter(|r| !r.target.starts_with("/v1/kem/")).count();
    assert_eq!(connections, 6 + others, "each on a connection of its own");
    app.shutdown().await;
}

/// Two new addresses whose tries fall due in the same second do not go at the same instant.
#[test]
fn the_tries_of_new_addresses_have_a_random_moment_of_their_own() {
    let times = PublishTimes::default();
    assert_eq!(times.new, (Duration::ZERO, Duration::from_secs(5)));
    let draws: std::collections::HashSet<Duration> =
        (0..50).map(|_| crate::mail::random_between(times.new.0, times.new.1)).collect();
    assert!(draws.len() > 40, "not whole seconds: {}", draws.len());
}

/// A sidecar that says only what the registry holds: it answers the handshake, and `contract.snapshot` with the
/// addresses in the JSON file named by its first argument, as of now (an error while there is no such file). Every
/// other method is an error, as with Midnight out of reach.
const REGISTRY_ONLY_SIDECAR: &str = r#"
import { createInterface } from 'node:readline';
import { existsSync, readFileSync } from 'node:fs';
const [file, protocolVersion] = process.argv.slice(2);
const methods = ['contract.hashes', 'contract.snapshot', 'contract.findBonos', 'contract.proveCall', 'chain.head',
  'wallet.open', 'wallet.close', 'wallet.sync', 'wallet.faucet', 'wallet.buyBono', 'wallet.releasePurchase'];
const answer = (id, body) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, ...body }) + '\n');
createInterface({ input: process.stdin }).on('line', (line) => {
  const { id, method } = JSON.parse(line);
  if (id === undefined) return;
  if (method === 'initialize') return answer(id, { result: { protocolVersion, sidecarVersion: '0.0.0-test', methods } });
  if (method === 'contract.snapshot' && existsSync(file)) {
    const addresses = JSON.parse(readFileSync(file, 'utf8'));
    return answer(id, { result: {
      blockHeight: 10, blockHash: '00'.repeat(32), blockTimestamp: Date.now(), price: '1', oldPrices: [],
      bonos: { leafCount: 0, root: '0' }, period: 1, totals: { slotNullifiers: 0, addresses: addresses.length },
      slotNullifiers: [], addresses, next: null,
    } });
  }
  answer(id, { error: { code: -32000, message: 'not here' } });
});
"#;

/// The branch of the loop for an address this installation did not just create (a profile restored from its words,
/// another installation, a server that lost its keys), with the orchestrator running: the group comes from the
/// registry the orchestrator reads, the server is first asked for it as anybody would, and the key is handed in only
/// if the answer does not have it. While the registry cannot be read, nothing at all is asked about the key.
#[tokio::test(flavor = "multi_thread")]
async fn with_the_orchestrator_running_a_key_is_looked_for_in_its_group_first_and_handed_in_only_if_missing() {
    type Seen = Vec<(Instant, String, String)>;
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let held: Arc<Mutex<std::collections::HashMap<[u8; 32], Vec<u8>>>> = Arc::default();
    let (log, keys) = (Arc::clone(&seen), Arc::clone(&held));
    let server = TestServer::start(move |request: &Request| {
        if !request.target.starts_with("/v1/kem") {
            return Reply::new(404);
        }
        log.lock().unwrap().push((Instant::now(), request.method.clone(), request.target.clone()));
        kem_reply(&mut keys.lock().unwrap(), request).unwrap()
    })
    .await;

    // The app over the sidecar above, its mail server the one of this test.
    let dir = private_tempdir();
    let sidecar_dir = tempfile::tempdir().unwrap();
    let script = sidecar_dir.path().join("sidecar.mjs");
    let registry = sidecar_dir.path().join("registry.json");
    std::fs::write(&script, REGISTRY_ONLY_SIDECAR).unwrap();
    let launch = crate::supervisor::SidecarConfig {
        program: "node".into(),
        args: vec![
            script.to_string_lossy().into_owned(),
            registry.to_string_lossy().into_owned(),
            crate::protocol::PROTOCOL_VERSION.into(),
        ],
        working_dir: sidecar_dir.path().to_path_buf(),
    };
    let long = (Duration::from_secs(3600), Duration::from_secs(3600));
    let quick = (Duration::from_millis(30), Duration::from_millis(60));
    let between = (Duration::from_millis(500), Duration::from_millis(700));
    let times = PublishTimes { confirmed: long, retry: quick, refused: long, between, new: NO_WAIT };
    let config = AppConfig { kem: times, ..config_on(dir.path(), &format!("http://{}", server.base.host())) };
    let init = crate::protocol::InitializeParams::new(config.network, false);
    let supervisor = Arc::new(crate::supervisor::SidecarSupervisor::new(Ok(launch), init));
    let transport =
        Arc::new(crate::transport::Transport::direct(&crate::transport::TransportConfig::default()).unwrap());
    let app = App::new(config, supervisor, transport, Arc::new(|_| {}));
    app.create_seed_now(secret("contraseña")).await.unwrap();
    let session = app.session().await.unwrap();

    // Two addresses the profile has and this installation never dealt with: nothing is noted of their keys. The
    // server already has the key of the second (another installation handed it in), not the first's.
    for key in [7u8, 8] {
        add(&session, address(key, SlotKind::Mailbox, u32::from(key))).await;
    }
    let (first, second) = (target(&session, 7).await, target(&session, 8).await);
    held.lock().unwrap().insert([8; 32], second.keys.kem_public.to_vec());
    session.addresses_changed();

    // The orchestrator runs and the registry cannot be read yet: the loop turns, and asks the server nothing.
    session.orchestrator().await.expect("the sidecar answers its handshake");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(seen.lock().unwrap().len(), 0, "{:?}", seen.lock().unwrap());
    assert_eq!(held.lock().unwrap().len(), 1);

    // The registry is there, with both addresses and the hash of each one's key.
    let listed = |target: &SyncTarget, nul: u8| {
        serde_json::json!({
            "addrKey": hex::encode(target.addr_key),
            "encPk": hex::encode(target.keys.enc_pk),
            "authPk": hex::encode(target.keys.auth_public),
            "kind": "mailbox",
            "nameCipher": "00".repeat(104),
            "slotNul": hex::encode([nul; 32]),
        })
    };
    let partial = registry.with_extension("part");
    std::fs::write(&partial, serde_json::json!([listed(&first, 1), listed(&second, 2)]).to_string()).unwrap();
    std::fs::rename(&partial, &registry).unwrap();

    let settled = |session: &Arc<Session>| {
        let session = Arc::clone(session);
        async move {
            let soon = crate::mail::client::local_now() + 3000;
            let states =
                session.store.with(|s| Ok([s.kem_published(&[7; 32])?, s.kem_published(&[8; 32])?])).await.unwrap();
            states.iter().all(|state| state.is_some_and(|state| state.confirmed && state.check_at > soon))
        }
    };
    let started = Instant::now();
    while !settled(&session).await && started.elapsed() < Duration::from_secs(30) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(settled(&session).await, "both keys are known to be with the server: {:?}", seen.lock().unwrap());
    tokio::time::sleep(Duration::from_millis(1000)).await;

    let seen = seen.lock().unwrap().clone();
    let asks: Vec<(&str, &str)> = seen.iter().map(|(_, method, target)| (method.as_str(), target.as_str())).collect();
    // Few addresses in the registry: the group of each is all of them, asked for with no prefix, as a sender would.
    let group = ("GET", "/v1/kem?bits=0&prefix=");
    let upload = format!("/v1/kem/{}", hex::encode([7u8; 32]));
    let handed_in = asks.iter().position(|ask| *ask == ("POST", upload.as_str())).expect("the missing key is handed in");
    assert!(handed_in > 0 && asks[handed_in - 1] == group, "looked for first, then handed in: {asks:?}");
    assert_eq!(asks.iter().filter(|ask| ask.0 == "POST").count(), 1, "the key the server had is not handed in: {asks:?}");
    assert_eq!(asks.iter().filter(|ask| **ask == group).count(), 2, "one look for each address: {asks:?}");
    assert_eq!(asks.len(), 3, "and nothing more: {asks:?}");
    // The look of one address and that of the other are apart, each request on a connection of its own, unsigned.
    let looks: Vec<Instant> = seen.iter().filter(|(_, method, _)| method == "GET").map(|(at, _, _)| *at).collect();
    assert!(looks[1] - looks[0] >= between.0, "never right after another address: {:?}", looks[1] - looks[0]);
    server.one_request_each().await;
    for request in server.requests().iter().filter(|r| r.target.starts_with("/v1/kem")) {
        for header in ["authorization", "cookie", "x-nightmail-signature"] {
            assert!(request.header(header).is_none(), "{header}: nothing says who asks");
        }
    }
    // What the server holds now is each address's own key, the one the registry names.
    let held = held.lock().unwrap().clone();
    assert_eq!(held[&[7u8; 32]], first.keys.kem_public.to_vec());
    assert!(crate::mail::kem::key_checks_out(&held[&[7u8; 32]], &first.keys.enc_pk));
    assert_eq!(held[&[8u8; 32]], second.keys.kem_public.to_vec());
    app.shutdown().await;
}
