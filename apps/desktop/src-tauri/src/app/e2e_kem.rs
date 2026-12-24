//! End to end on the devnet: the encryption of the mail (`crate::envelope`, `crate::mail::kem`), with the server's send
//! stamps required and the private boxes on.
//!
//! Profiles A, B and C (temporary folders) each create a mailbox through the real Issuer and relayer, and B an alias
//! too. The keys of A and B reach the mail server, and the registry holds their hashes; C starts without a mail
//! server, so its key does not. Then:
//! - an envelope is refused without a stamp, with the stamp of another envelope and with a stamp already used, and
//!   taken with its own;
//! - A writes to B's mailbox and B answers through the private boxes;
//! - a mail to nobody is refused, and one to C waits for its key, fails as `keyUnavailable` and goes with a retry by
//!   hand once C has handed its key in;
//! - B closes, gets a mail in its alias and another in its boxes, and a profile restored from its 24 words reads both
//!   (what B had downloaded left the server once B had it, and B, with one installation, uploads no sent copies).
//!
//! Through Tor and the server's onion services: see [`super::e2e`] (`NIGHTMAIL_E2E_TOR`).
//!
//! Needs the devnet, the payer and the mail server with its Issuer and relayer running (`tools/dev/up.sh`,
//! `NIGHTMAIL_NETWORK=undeployed`), the server with `NIGHTMAIL_STAMP=required`, its stamp verifier
//! (`NIGHTMAIL_STAMP_VERIFIER`), `NIGHTMAIL_BOXES=on` and `NIGHTMAIL_STAMP_GROUP_CLOSE_MIN=1`; `node` 24 on the PATH
//! and `NIGHTMAIL_ISSUER_RECEIPT_KEY=sha256:…` (printed by the server). The Mailbox API is `NIGHTMAIL_API_URL` (default
//! `http://127.0.0.1:8787`). It takes the better part of an hour, nearly all of it the waits of the app. Run, in
//! `apps/desktop/src-tauri`: `cargo test --lib app::e2e_kem -- --ignored --nocapture`.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::e2e::{PASSWORD, create_mailbox_when_ready, fresh_name, real_app, real_app_with};
use super::send::{SentFailureView, SentQuery, SentStatusView, SentView};
use super::tests::{private_tempdir, secret};
use super::views::RecipientError;
use super::*;
use crate::envelope::{kem_key_hash, seal_envelope, seal_envelope_stamped, stamp_key};
use crate::mail::client::{ClientConfig, MailboxClient};
use crate::mail::send::{SendContext, SendError};
use crate::orchestrator::AddressView;

/// Deadline for each thing waited for: the app spaces out on purpose nearly all of them.
const WAIT: Duration = Duration::from_secs(40 * 60);

/// [`real_app`] whose mail server is a port where nobody listens: its keys never reach the real one.
fn app_without_server(profile: &Path) -> App {
    real_app_with(profile, |name| match name {
        "NIGHTMAIL_API_URL" => Some("http://127.0.0.1:9".into()),
        _ => std::env::var(name).ok(),
    })
}

/// The app of a new profile, with its 24 words.
async fn new_profile(app: App) -> (App, SeedPhrase) {
    let words = app.create_seed_now(secret(PASSWORD)).await.unwrap();
    (app, words)
}

/// Retries while the relayer asks to wait.
macro_rules! relayed {
    ($call:expr) => {{
        let mut tries = 0;
        loop {
            match $call.await {
                Err(AppError::Orch(OrchError::RateLimited { retry_after_s })) if tries < 8 => {
                    tries += 1;
                    eprintln!("the relayer asks to wait {retry_after_s} s");
                    tokio::time::sleep(Duration::from_secs(retry_after_s.min(600) + 1)).await;
                }
                other => break other.unwrap(),
            }
        }
    }};
}

fn key_of(address: &AddressView) -> [u8; 32] {
    hex::decode(&address.addr_key).unwrap().try_into().unwrap()
}

/// What the registry has to hold for `address`, one of the session's: the hash of its X-Wing key.
async fn key_hash(session: &Session, address: &AddressView) -> [u8; 32] {
    let key = key_of(address);
    let target = session.targets().await.unwrap().into_iter().find(|t| t.addr_key == key).expect("ours");
    kem_key_hash(target.keys.kem_public.as_slice()).unwrap()
}

/// Waits until `done`, looking every `every`.
async fn wait_until(what: &str, every: Duration, mut done: impl AsyncFnMut() -> bool) {
    let started = Instant::now();
    while !done().await {
        assert!(started.elapsed() < WAIT, "{what}: not in time");
        tokio::time::sleep(every).await;
    }
    eprintln!("{what}: {:.1?}", started.elapsed());
}

/// Waits until the server has the key of `address`.
async fn key_taken(label: &str, session: &Session, address: &AddressView) {
    let key = key_of(address);
    wait_until(&format!("{label}: key at the server"), Duration::from_millis(250), async || {
        session.store.with(move |s| s.kem_published(&key)).await.unwrap().is_some_and(|state| state.confirmed)
    })
    .await;
}

/// A plan and a mailbox for the session's new profile.
async fn mailbox(label: &str, session: &Session) -> AddressView {
    let started = Instant::now();
    relayed!(session.free_plan(1));
    let name = fresh_name();
    let made = loop {
        match create_mailbox_when_ready(session, &name).await {
            Ok(made) => break made,
            // The devnet's indexer hangs at times: the app would try again too.
            Err(error) => eprintln!("{label}: {error:?}, again"),
        }
        // The app's own retry in the background may have made it meanwhile.
        let addresses = session.addresses().await.unwrap();
        if let Some(made) = addresses.into_iter().find(|a| a.name.is_some() && !a.display.is_empty()) {
            break made;
        }
        assert!(started.elapsed() < WAIT, "{label}: no mailbox");
        tokio::time::sleep(Duration::from_secs(10)).await;
    };
    eprintln!("{label}: mailbox {} in {:.1?}", made.display, started.elapsed());
    made
}

/// Waits until the session has every stamp of today ready.
async fn stamps_ready(label: &str, session: &Session) {
    wait_until(&format!("{label}: stamps"), Duration::from_secs(2), async || {
        session.stamps.today().is_some_and(|day| session.stamps.missing(day) == 0)
    })
    .await;
}

/// The server has it: in a public mailbox or in private boxes.
fn went(view: &SentView) -> bool {
    matches!(view.status, SentStatusView::Sent | SentStatusView::Boxed | SentStatusView::Received)
}

async fn send(session: &Session, from: &AddressView, to: &str, subject: &str, body: &str, reply: Option<i64>) -> SentView {
    session.send_mail(from.addr_key.clone(), vec![to.into()], subject.into(), secret(body), reply, 0).await.unwrap()
}

/// Waits until the sent message `id` is as `done` says.
async fn sent_until(session: &Session, id: i64, done: impl Fn(&SentView) -> bool) -> SentView {
    let started = Instant::now();
    loop {
        let view = session.get_sent(id).await.unwrap().summary.clone();
        if done(&view) {
            return view;
        }
        assert!(started.elapsed() < WAIT, "still {:?} {:?}", view.status, view.failure);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Waits until the mail with that subject is listed, sealed and signed by its sender.
async fn arrives(session: &Session, subject: &str) -> MessageView {
    let started = Instant::now();
    loop {
        session.sync_now();
        let list = session.messages(MessageQuery::default()).await.unwrap();
        if let Some(mail) = list.into_iter().find(|m| m.subject.as_deref() == Some(subject) && !m.sender_checking) {
            assert!(mail.e2e && mail.sender_verified, "sealed and signed by its sender");
            eprintln!("«{subject}» read after {:.1?}", started.elapsed());
            return mail;
        }
        assert!(started.elapsed() < WAIT, "«{subject}» did not arrive");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the devnet, the payer and the server with stamps required and private boxes (see the header)"]
async fn the_encryption_of_the_mail_from_the_registry_to_a_restored_profile_on_devnet() {
    let (dir_a, dir_b, dir_c) = (private_tempdir(), private_tempdir(), private_tempdir());
    let (app_a, _) = new_profile(real_app(dir_a.path())).await;
    let (app_b, words) = new_profile(real_app(dir_b.path())).await;
    let (app_c, _) = new_profile(app_without_server(dir_c.path())).await;
    let (a, b) = (app_a.session().await.unwrap(), app_b.session().await.unwrap());
    let c = app_c.session().await.unwrap();

    // 1. The addresses, and the keys of A's and B's at the server.
    let (a1, b1, c1) = tokio::join!(mailbox("A", &a), mailbox("B", &b), mailbox("C", &c));
    tokio::join!(key_taken("A", &a, &a1), key_taken("B", &b, &b1));
    let b2 = relayed!(b.create_alias(3));
    key_taken("B's alias", &b, &b2).await;

    // 2. The registry holds the hash of each key, as anybody else reads it.
    for (session, address) in [(&b, &b1), (&b, &b2), (&c, &c1)] {
        let found = SendContext::resolve_recipient(a.as_ref(), &address.display).await.unwrap();
        assert_eq!((found.addr_key, found.enc_pk), (key_of(address), key_hash(session, address).await));
    }

    // 3. The server takes nothing without a stamp, and a stamp only with the envelope it was made for, once.
    tokio::join!(stamps_ready("A", &a), stamps_ready("B", &b));
    let client = MailboxClient::new(Arc::clone(&app_a.transport), app_a.config.mail_api.clone(), ClientConfig::default());
    let to = SendContext::resolve_recipient(a.as_ref(), &b1.display).await.unwrap();
    let key = crate::mail::kem::recipient_key(&client, &a.store, &to).await.unwrap();
    let plain = seal_envelope(&to.addr_key, &key, b"no stamp").unwrap();
    assert_eq!(client.deliver(&to.addr_key, plain.clone()).await.unwrap().status, 429, "without a stamp");
    let stamp = a.stamps.take_needed(Duration::from_secs(60)).await.unwrap();
    let answer = client.deliver_stamped(&to.addr_key, plain.into(), Some(&stamp)).await.unwrap();
    assert_eq!(answer.status, 400, "the stamp of another envelope");
    let stamped = seal_envelope_stamped(&to.addr_key, &key, b"stamped", stamp.ephemeral()).unwrap();
    let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(*stamp.ephemeral()));
    assert_eq!(stamp_key(&stamped), Some(*public.as_bytes()));
    let answer = client.deliver_stamped(&to.addr_key, stamped.clone().into(), Some(&stamp)).await.unwrap();
    assert_eq!(answer.status, 200, "its own");
    let answer = client.deliver_stamped(&to.addr_key, stamped.into(), Some(&stamp)).await.unwrap();
    assert_eq!(answer.status, 409, "used twice");

    // 4. A writes to B's mailbox, and B answers through the private boxes.
    let first = send(&a, &a1, &b1.display, "primero", "Hola, B.", None).await;
    sent_until(&a, first.id, went).await;
    let got = arrives(&b, "primero").await;
    let answer = send(&b, &b1, &a1.display, "respuesta", "Hola, A.", Some(got.id)).await;
    sent_until(&b, answer.id, went).await;
    let answered = arrives(&a, "respuesta").await;
    assert_eq!(a.message(answered.id).await.unwrap().text.as_deref(), Some("Hola, A."));

    // 5. Nobody, and an address whose key never reached the server, until it does.
    let nobody = format!("{}@{}", fresh_name(), app_a.config.mail_domain);
    let error = a.send_mail(a1.addr_key.clone(), vec![nobody], "x".into(), secret("x"), None, 0).await.unwrap_err();
    assert_eq!(error, AppError::Recipient(RecipientError { position: 0, error: SendError::RecipientNotFound }));
    let early = send(&a, &a1, &c1.display, "sin clave", "Para C.", None).await;
    let view = sent_until(&a, early.id, |v| v.status == SentStatusView::Failed).await;
    assert_eq!(view.failure, Some(SentFailureView::KeyUnavailable));
    drop(c);
    app_c.shutdown().await;
    drop(app_c);
    let app_c = real_app(dir_c.path());
    app_c.unlock(secret(PASSWORD)).await.unwrap();
    let c = app_c.session().await.unwrap();
    key_taken("C", &c, &c1).await;
    a.retry_sent(early.id).await.unwrap();
    sent_until(&a, early.id, went).await;
    arrives(&c, "sin clave").await;
    app_c.shutdown().await;

    // 6. B closes once its list of conversations is at the server, and mail waits for it in a mailbox and in its
    //    boxes. With one installation its sent copies never go up: the copy on its computer is the one to restore.
    assert!(b.store.with(|s| s.pending_sent_copies()).await.unwrap().is_empty(), "no sent copy to upload");
    wait_until("B: list of conversations at the server", Duration::from_secs(2), async || {
        !b.store.with(|s| s.conversations_unlisted()).await.unwrap()
    })
    .await;
    app_b.shutdown().await;
    let boxed = send(&a, &a1, &b1.display, "pendiente casillero", "Por casillero.", Some(answered.id)).await;
    let public = send(&a, &a1, &b2.display, "pendiente buzón", "Por el buzón.", None).await;
    sent_until(&a, boxed.id, went).await;
    sent_until(&a, public.id, went).await;

    // 7. A profile restored from B's words has it all.
    let dir_r = private_tempdir();
    let app_r = real_app(dir_r.path());
    app_r.restore_seed(secret(&words.phrase), secret("otra")).await.unwrap();
    let report = app_r.recover(9).await.unwrap();
    assert_eq!((report.addresses, report.conflicts), (2, 0));
    let r = app_r.session().await.unwrap();
    // What came while B was closed is there. What B had downloaded leaves the server once its only installation has
    // it, at the moment its delete mark goes (it may not have gone yet). B uploads no sent copies (one installation),
    // but what it wrote through the boxes can be read back from them.
    for subject in ["pendiente buzón", "pendiente casillero"] {
        arrives(&r, subject).await;
    }
    let restored = r.messages(MessageQuery::default()).await.unwrap();
    eprintln!("restored: {:?}", restored.iter().map(|m| (m.subject.clone(), m.e2e, m.from.clone())).collect::<Vec<_>>());
    let sent = r.list_sent(SentQuery::default()).await.unwrap();
    eprintln!("sent, restored: {:?}", sent.iter().map(|m| (m.subject.clone(), m.status)).collect::<Vec<_>>());
    app_r.shutdown().await;
    app_a.shutdown().await;
}

/// By hand, once the registry holds more than 100 addresses with their keys at the server
/// (`NIGHTMAIL_MEASURE_ALIASES`: a JSON list of `{"address": …}`, written by whatever registered them): the key of one
/// of them comes with those of its group of at least 50, all checked against the registry and kept. Prints the group,
/// the time and what was kept. With `NIGHTMAIL_E2E_TOR`, through Tor.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the devnet, the server and a registry of over 100 addresses with keys (see the comment)"]
async fn a_key_comes_with_its_group_of_at_least_50_on_devnet() {
    #[derive(serde::Deserialize)]
    struct Listed {
        address: String,
    }
    let file = std::env::var("NIGHTMAIL_MEASURE_ALIASES").expect("NIGHTMAIL_MEASURE_ALIASES");
    let listed: Vec<Listed> = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let dir = private_tempdir();
    let (app, _) = new_profile(real_app(dir.path())).await;
    let session = app.session().await.unwrap();
    let client = MailboxClient::new(Arc::clone(&app.transport), app.config.mail_api.clone(), ClientConfig::default());
    for one in listed.iter().step_by(listed.len().div_ceil(3).max(1)).take(3) {
        let started = Instant::now();
        let to = SendContext::resolve_recipient(session.as_ref(), &one.address).await.unwrap();
        let resolved = started.elapsed();
        let before = session.store.with(|s| s.kem_key_count()).await.unwrap();
        let started = Instant::now();
        let key = crate::mail::kem::recipient_key(&client, &session.store, &to).await.unwrap();
        let took = started.elapsed();
        assert_eq!(kem_key_hash(&key).unwrap(), to.enc_pk, "the key the registry holds the hash of");
        let after = session.store.with(|s| s.kem_key_count()).await.unwrap();
        eprintln!(
            "group of {} bits, {} member(s) in the registry: looked up in {resolved:.1?}, keys in {took:.1?} ({} kept now, \
             {} before; about {} KB of keys)",
            to.group.bits,
            to.group.members.len(),
            after,
            before,
            to.group.members.len() * 1216 / 1000
        );
        assert!(to.group.members.len() >= 50, "at least 50");
    }
    app.shutdown().await;
}
