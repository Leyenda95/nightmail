//! End to end on the devnet: two profiles write to each other through NightMail.
//!
//! Profiles A and B (temporary folders) each get a free plan and a mailbox through the real Issuer and relayer. A
//! sends to B; B syncs and sees it sealed end to end with the sender checked (first as "checking sender" if A's new
//! mailbox is not final yet), subject and body intact, and A has it
//! in «Sent» as `sent`. B answers A the same way. Then the refusals: an address that does not exist, a mail over
//! 25 MiB, an envelope over the server's largest one, a box the server does not know, and the same mail (same
//! Message-ID) delivered twice, which B keeps once. Times are printed for the address creation, the sending and the
//! receiving.
//!
//! Needs the devnet, the payer and the mail server running (`NIGHTMAIL_NETWORK=undeployed`), with the delivery route
//! (`POST /v1/box/<addrKey>/deliver`), `node` 24 on the PATH and `NIGHTMAIL_ISSUER_RECEIPT_KEY`. The Mailbox API is
//! `NIGHTMAIL_API_URL` (default `http://127.0.0.1:8787`). `tools/dev/e2e-send.sh` sets all of that up and runs:
//! `cargo test --lib app::e2e_send -- --ignored --nocapture`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::e2e::{PASSWORD, create_mailbox_when_ready, fresh_name, real_app};
use super::send::{SentQuery, SentStatusView};
use super::tests::private_tempdir;
use super::views::RecipientError;
use super::*;
use crate::mail::client::{ClientConfig, MailboxClient};
use crate::mail::e2e::{self as mail_e2e, MAX_MAIL_LENGTH, OutgoingMail, Party};
use crate::mail::send::{SendContext, SendError, outcome};
use crate::store::{SendFailure, SentState};
use crate::transport::BaseUrl;

/// Deadline for a mail to reach the other profile.
const MAIL_WAIT: Duration = Duration::from_secs(180);

/// One profile: its app, session and mailbox.
struct Profile {
    _dir: Option<tempfile::TempDir>,
    app: App,
    session: Arc<Session>,
    mailbox: AddressView,
}

/// The profile's folder: `$NIGHTMAIL_E2E_PROFILES/<label>` (kept, reused on the next run), or a temporary one.
fn profile_dir(label: &str) -> (Option<tempfile::TempDir>, std::path::PathBuf) {
    match std::env::var_os("NIGHTMAIL_E2E_PROFILES") {
        Some(root) => {
            let path = std::path::PathBuf::from(root).join(label);
            std::fs::create_dir_all(&path).unwrap();
            fsutil::ensure_private_dir(&path).unwrap();
            (None, path)
        }
        None => {
            let dir = private_tempdir();
            let path = dir.path().to_path_buf();
            (Some(dir), path)
        }
    }
}

/// A profile with a mailbox: a kept one that already has it, or a new seed with a plan and a new mailbox. Returns it
/// and how long the address took (`None`: reused). The plan is the free one; once the Issuer's free plans for this
/// IP are used up for the day, the simulated card.
async fn profile(label: &str) -> (Profile, Option<Duration>) {
    let (dir, path) = profile_dir(label);
    let app = real_app(&path);
    let password = || Secret(Zeroizing::new(PASSWORD.into()));
    if app.status().await.has_seed {
        app.unlock(password()).await.unwrap_or_else(|e| panic!("{label}: unlock: {e:?}"));
    } else {
        app.create_seed_now(password()).await.unwrap();
    }
    let session = app.session().await.unwrap();
    let kept = session.addresses().await.unwrap().into_iter().find(|a| a.name.is_some() && !a.display.is_empty());
    if let Some(mailbox) = kept {
        eprintln!("{label}: reusing mailbox {}", mailbox.display);
        return (Profile { _dir: dir, app, session, mailbox }, None);
    }

    let started = Instant::now();
    // A kept profile may have its plan already (a run stopped before the mailbox).
    if session.plan().await.unwrap().bonos.is_empty() {
        match session.free_plan(1).await {
            Ok(_) => {}
            Err(AppError::Orch(OrchError::RateLimited { .. })) => {
                eprintln!("{label}: no free plan left for this IP today, paying with the simulated card");
                session.pay_fiat(1).await.unwrap_or_else(|e| panic!("{label}: card: {e:?}"));
            }
            Err(e) => panic!("{label}: free plan: {e:?}"),
        }
    }
    let name = fresh_name();
    let mailbox = create_mailbox_when_ready(&session, &name).await.unwrap_or_else(|e| panic!("{label}: mailbox: {e:?}"));
    let took = started.elapsed();
    eprintln!("{label}: mailbox {} ready in {took:.1?}", mailbox.display);
    (Profile { _dir: dir, app, session, mailbox }, Some(took))
}

/// A word that makes this run's subjects unique (kept profiles keep earlier runs' mail).
fn run_tag() -> String {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).unwrap();
    hex::encode(bytes)
}

/// How many listed mails have that subject.
fn with_subject(list: &[MessageView], subject: &str) -> usize {
    list.iter().filter(|m| m.subject.as_deref() == Some(subject)).count()
}

/// Waits until the profile's list passes `done` (asking MailSync for rounds); returns it.
async fn wait_until(session: &Session, done: impl Fn(&[MessageView]) -> bool) -> Vec<MessageView> {
    let start = Instant::now();
    loop {
        session.sync_now();
        let list = session.messages(MessageQuery::default()).await.unwrap();
        if done(&list) {
            return list;
        }
        assert!(start.elapsed() < MAIL_WAIT, "the mail did not arrive in time ({} listed)", list.len());
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn wait_for_subject(session: &Session, subject: &str) -> Vec<MessageView> {
    wait_until(session, |list| list.iter().any(|m| m.subject.as_deref() == Some(subject))).await
}

/// Waits until the mail with that subject is listed with a final sender verdict, and says whether it was seen as
/// "checking sender" first. A mailbox just created is shown as ready once its transaction is in a block, some 15 s
/// before the other profile's registry read (finalized blocks) has it, so its first mail usually arrives while the
/// sender cannot be found yet: it is listed at once as checking, and becomes verified on a later lookup.
async fn wait_for_verdict(session: &Session, subject: &str) -> (Vec<MessageView>, bool) {
    let seen_checking = std::sync::atomic::AtomicBool::new(false);
    let list = wait_until(session, |list| {
        let Some(mail) = list.iter().find(|m| m.subject.as_deref() == Some(subject)) else { return false };
        if mail.sender_checking {
            seen_checking.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        !mail.sender_checking
    })
    .await;
    (list, seen_checking.into_inner())
}

/// Sends, checks the stored state, and returns how long `send_mail` took.
async fn send(from: &Profile, to: &str, subject: &str, body: &str) -> (SentView, Duration) {
    let started = Instant::now();
    let sent = from
        .session
        .send_mail(
            from.mailbox.addr_key.clone(),
            vec![to.into()],
            subject.into(),
            Secret(Zeroizing::new(body.into())),
            None,
            0,
        )
        .await
        .expect("send_mail");
    // It waits its turn first (the app spaces out what it sends): until the server has it.
    loop {
        let view = from.session.get_sent(sent.id).await.unwrap().summary.clone();
        if view.status != SentStatusView::Queued {
            return (view, started.elapsed());
        }
        assert!(started.elapsed() < MAIL_WAIT, "still queued");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The server has it: in a public mailbox or in private boxes, and maybe already confirmed as received.
fn went(status: SentStatusView) -> bool {
    matches!(status, SentStatusView::Sent | SentStatusView::Boxed | SentStatusView::Received)
}

/// The newest received mail with that subject, opened: it is sealed end to end by `from`, with the sender checked,
/// for `to`, with exactly that body.
async fn check_received(to: &Profile, from: &Profile, list: &[MessageView], subject: &str, body: &str) {
    let view = list.iter().find(|m| m.subject.as_deref() == Some(subject)).expect("the mail is listed");
    assert!(view.e2e, "sealed end to end by the sender");
    assert!(view.sender_verified && !view.sender_checking, "sender checked against the registry");
    assert_eq!(view.addr_key, to.mailbox.addr_key, "in the recipient's mailbox");
    assert!(view.from.as_deref().is_some_and(|f| f.contains(&from.mailbox.display)), "from the sender's address");
    let detail = to.session.message(view.id).await.unwrap();
    assert!(!detail.unreadable && !detail.truncated);
    assert_eq!(detail.text.as_deref(), Some(body), "body intact");
    // The parser writes an address without a display name as `<address>`.
    assert_eq!(detail.to, [format!("<{}>", to.mailbox.display)]);
}

/// The sent message with that subject: in «Sent» as `sent`, from and to the right addresses.
async fn check_sent(from: &Profile, to: &Profile, subject: &str, body: &str) {
    let list = from.session.list_sent(SentQuery::default()).await.unwrap();
    let sent = list.iter().find(|m| m.subject == subject).expect("in Sent");
    assert!(went(sent.status) && sent.failure.is_none(), "{:?} {:?}", sent.status, sent.failure);
    assert_eq!((sent.from.as_str(), sent.to[0].address.as_str()), (from.mailbox.display.as_str(), to.mailbox.display.as_str()));
    assert_eq!(sent.addr_key, from.mailbox.addr_key);
    assert_eq!(from.session.get_sent(sent.id).await.unwrap().body, body);
}

fn mailbox_client(app: &App) -> MailboxClient {
    MailboxClient::new(Arc::clone(&app.transport), app.config.mail_api.clone(), ClientConfig::default())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the devnet, the payer and the server with the delivery route (see the header)"]
async fn two_addresses_write_to_each_other_on_devnet() {
    let started = Instant::now();
    let base = std::env::var("NIGHTMAIL_API_URL").unwrap_or_else(|_| "http://127.0.0.1:8787".into());
    eprintln!("Mailbox API {base}");
    assert!(BaseUrl::parse(&base).is_ok(), "NIGHTMAIL_API_URL");

    // 1. Two profiles, one mailbox each, created at the same time.
    let ((a, a_took), (b, b_took)) = tokio::join!(profile("A"), profile("B"));

    // 2. A writes to B.
    let tag = run_tag();
    let subject = format!("Hola desde A {tag}");
    let body = "Hola, B.\r\nEsto va cifrado de punta a punta.\r\nA.";
    let (sent, send_took) = send(&a, &b.mailbox.display, &subject, body).await;
    assert!(went(sent.status) && sent.failure.is_none(), "the server took it: {:?} {:?}", sent.status, sent.failure);
    let receiving = Instant::now();
    let (list, checked_late) = wait_for_verdict(&b.session, &subject).await;
    let receive_took = receiving.elapsed();
    assert_eq!(with_subject(&list, &subject), 1);
    check_received(&b, &a, &list, &subject, body).await;
    check_sent(&a, &b, &subject, body).await;
    eprintln!("A → B: sent in {send_took:.1?}, received and verified in {receive_took:.1?} (shown as checking first: {checked_late})");

    // 3. B answers A, written as the user would (other case, spaces around).
    let reply_subject = format!("Re: {subject}");
    let reply_body = "Recibido, A.\r\nUn saludo.";
    let to_a = format!("  {}  ", a.mailbox.display.to_uppercase());
    let (reply, reply_send_took) = send(&b, &to_a, &reply_subject, reply_body).await;
    assert!(went(reply.status), "{:?}", reply.status);
    let receiving = Instant::now();
    let (list, reply_checked_late) = wait_for_verdict(&a.session, &reply_subject).await;
    let reply_receive_took = receiving.elapsed();
    check_received(&a, &b, &list, &reply_subject, reply_body).await;
    check_sent(&b, &a, &reply_subject, reply_body).await;
    eprintln!(
        "B → A: sent in {reply_send_took:.1?}, received and verified in {reply_receive_took:.1?} (shown as checking \
         first: {reply_checked_late})"
    );

    // 4. An address that does not exist: refused before anything is stored or sent (after looking it up again for
    //    half a minute, in case it had just been created).
    let sent_before = a.session.count_sent(None).await.unwrap();
    let nobody = format!("{}@{}", fresh_name(), a.app.config.mail_domain);
    let error = a
        .session
        .send_mail(a.mailbox.addr_key.clone(), vec![nobody], "Hola".into(), Secret(Zeroizing::new("x".into())), None, 0)
        .await
        .unwrap_err();
    assert_eq!(error, AppError::Recipient(RecipientError { position: 0, error: SendError::RecipientNotFound }));
    // A mail over 25 MiB: refused the same way.
    let huge = "a".repeat(MAX_MAIL_LENGTH + 1);
    let error = a
        .session
        .send_mail(
            a.mailbox.addr_key.clone(),
            vec![b.mailbox.display.clone()],
            "Grande".into(),
            Secret(Zeroizing::new(huge)),
            None,
            0,
        )
        .await
        .unwrap_err();
    assert_eq!(error, AppError::Send(SendError::MessageTooLarge));
    assert_eq!(a.session.count_sent(None).await.unwrap(), sent_before, "nothing stored");

    // 5. The server's own refusals, through the delivery route: a box it does not know, and an envelope longer than
    //    the largest one.
    let client = mailbox_client(&a.app);
    let b_key: [u8; 32] = hex::decode(&b.mailbox.addr_key).unwrap().try_into().unwrap();
    let mut unknown = [0u8; 32];
    getrandom::fill(&mut unknown).unwrap();
    let stray = crate::envelope::seal_envelope(&unknown, &crate::envelope::kem_public_key(&[0x42; 32])[..], b"x").unwrap();
    // For a minute after a relayed transaction is included, the server cannot tell yet whether a box exists
    // (apps/server/src/registry/settling.ts): `503`, and `404` once that minute is over.
    let mut state = outcome(client.deliver(&unknown, stray.clone()).await).0;
    if state == SentState::Failed(SendFailure::ChainUnavailable) {
        eprintln!("unknown box: the server is still settling a recent inclusion, asking again in a minute");
        tokio::time::sleep(Duration::from_secs(61)).await;
        state = outcome(client.deliver(&unknown, stray).await).0;
    }
    assert_eq!(state, SentState::Failed(SendFailure::NoRecipient));
    let oversized = vec![1u8; 32 * 1024 * 1024 + 64 * 1024];
    let (state, _) = outcome(client.deliver(&b_key, oversized).await);
    eprintln!("oversized envelope: {state:?}");
    // The server answers `413` from the headers and closes without reading the body, on purpose (deliver.ts): a
    // client still sending may lose that answer (it does on Windows) and see the connection cut instead.
    assert!(
        matches!(state, SentState::Failed(SendFailure::TooLarge | SendFailure::Network)),
        "refused as too large, or cut while still sending: {state:?}"
    );

    // 6. The same mail (same Message-ID and date) delivered again, as a retry or a server that replays it: B keeps
    //    one. A later mail shows when B has gone past the copy.
    let first = a.session.list_sent(SentQuery::default()).await.unwrap();
    let first = first.iter().find(|m| m.subject == subject).unwrap();
    let stored = a.session.store.get_sent(first.id).unwrap().unwrap();
    let a_address = a.session.store.get_address(&stored.summary.addr_key).unwrap().unwrap();
    let auth_seed = SendContext::auth_seed(a.session.as_ref(), &a_address).unwrap();
    let recipient = SendContext::resolve_recipient(a.session.as_ref(), &stored.summary.to_addr).await.unwrap();
    let recipients = [Party { addr_key: recipient.addr_key, address: &recipient.address }];
    let again = OutgoingMail {
        message_id: stored.summary.message_id,
        date: u64::try_from(stored.summary.sent_at).unwrap(),
        sender: Party { addr_key: stored.summary.addr_key, address: &stored.summary.from_addr },
        recipients: &recipients,
        in_reply_to: None,
        subject: &stored.summary.subject,
        body: &stored.body,
    };
    let key = crate::mail::kem::recipient_key(&client, &a.session.store, &recipient).await.unwrap();
    let envelope = mail_e2e::seal_mail(&auth_seed, &recipient.addr_key, &key, &again).unwrap();
    assert_eq!(outcome(client.deliver(&recipient.addr_key, envelope).await).0, SentState::Sent, "the server takes it");
    // A retry of a message already sent sends nothing.
    assert!(went(a.session.retry_sent(first.id).await.unwrap().status));
    let marker = format!("Marca {tag}");
    send(&a, &b.mailbox.display, &marker, "Después de la copia.").await;
    let list = wait_for_subject(&b.session, &marker).await;
    assert_eq!((with_subject(&list, &subject), with_subject(&list, &marker)), (1, 1), "the copy is not shown twice");

    eprintln!(
        "times: mailbox A {a_took:.1?}, mailbox B {b_took:.1?} (in parallel, None: reused); A → B sent {send_took:.1?}, received \
         {receive_took:.1?}; B → A sent {reply_send_took:.1?}, received {reply_receive_took:.1?}; total {:.1?}",
        started.elapsed()
    );
    a.app.shutdown().await;
    b.app.shutdown().await;
}
