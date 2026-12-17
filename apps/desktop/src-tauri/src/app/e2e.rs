//! End to end on the devnet: the app layer with the real sidecar, Issuer, relayer and mail server.
//!
//! create seed → free plan → mailbox (two steps) + 2 aliases → the demo sends mail → MailSync downloads it → the list
//! shows it; restore the phrase on a clean profile → `recover` → same mailbox with its name, the aliases and the mail.
//!
//! Needs the devnet, the payer and the server running with `NIGHTMAIL_NETWORK=undeployed` (like
//! `apps/server/test-e2e/flow.e2e.ts`), `node` on the PATH (nvm) and `NIGHTMAIL_ISSUER_RECEIPT_KEY=sha256:…` (printed
//! by the server, started with `NIGHTMAIL_STAMP_GROUP_CLOSE_MIN=1`: [`create_mailbox_when_ready`]). Run: `cargo test app::e2e -- --ignored --nocapture`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::tests::private_tempdir;
use super::*;
use zeroize::Zeroizing;
use crate::protocol::{AddressKind, InitializeParams, Network};
use crate::supervisor::SidecarConfig;
use crate::transport::TransportConfig;

pub(super) const PASSWORD: &str = "contraseña de la demo";
/// Deadline for mail to reach each profile.
const MAIL_WAIT: Duration = Duration::from_secs(180);
/// Deadline for a new plan to create its first address.
const PLAN_WAIT: Duration = Duration::from_secs(40 * 60);

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

pub(super) fn real_app(profile: &std::path::Path) -> App {
    real_app_with(profile, |name| std::env::var(name).ok())
}

/// [`real_app`], its settings read from `env` instead of the environment.
pub(super) fn real_app_with(profile: &std::path::Path, env: impl Fn(&str) -> Option<String>) -> App {
    let deployment = std::fs::read_to_string(repo().join(".data/operator/undeployed/contracts.json")).ok();
    let local = Network::Undeployed;
    let config = AppConfig::new(local, profile.to_path_buf(), env, deployment.as_deref()).expect("config");
    let sidecar = Arc::new(SidecarSupervisor::new(Ok(SidecarConfig::dev()), InitializeParams::new(local, true)));
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let sink: EventSink = Arc::new(|event| {
        if let AppEvent::Progress { event } = &event {
            eprintln!("  · op {} {:?}", event.op, event.progress);
        } else {
            eprintln!("  · {event:?}");
        }
    });
    App::new(config, sidecar, transport, sink)
}

/// A new name on every run (the devnet chain keeps earlier ones): letters and digits, not alias-shaped.
pub(super) fn fresh_name() -> String {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).unwrap();
    format!("juan{}", hex::encode(bytes))
}

/// [`Session::create_mailbox`], waiting as the app does in the background: for the plan's group of 16 leaves to be
/// complete ([`crate::orchestrator::Pacing`]; on a quiet devnet the server completes it: start it with
/// `NIGHTMAIL_STAMP_GROUP_CLOSE_MIN=1`) and the plan's own random wait after that, and for the relayer, which spaces
/// out the addresses created from one IP.
pub(super) async fn create_mailbox_when_ready(session: &Session, name: &str) -> Result<AddressView> {
    let start = Instant::now();
    loop {
        let wait = match session.create_mailbox(name.into(), 2).await {
            Err(AppError::Orch(OrchError::BonoNotReady)) => 5,
            Err(AppError::Orch(OrchError::RateLimited { retry_after_s })) => retry_after_s.min(600) + 1,
            other => return other,
        };
        assert!(start.elapsed() < PLAN_WAIT, "the plan never becomes usable (NIGHTMAIL_STAMP_GROUP_CLOSE_MIN=1?)");
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

/// Sends with `tools/demo-mailer` (the server's SMTP, 127.0.0.1:2525). Addresses just created are shown as ready
/// some 15 s before the server sees them (it reads finalized blocks); meanwhile it answers `451`, which the tool
/// retries like a mail server would (`--retry-for`, two minutes by default).
fn send_demo_mail(targets: &[String]) {
    let mut cmd = std::process::Command::new("node");
    cmd.current_dir(repo()).arg("tools/demo-mailer/src/cli.ts").args(["--name", "Juan"]);
    for t in targets {
        cmd.args(["--to", t]);
    }
    let out = cmd.output().expect("node");
    eprintln!("{}", String::from_utf8_lossy(&out.stdout));
    assert!(out.status.success(), "demo-mailer: {}", String::from_utf8_lossy(&out.stderr));
}

/// Waits until the list has at least `count` messages (requesting MailSync rounds).
async fn wait_for_mail(session: &Session, count: usize) -> Vec<MessageView> {
    let start = Instant::now();
    loop {
        session.sync_now();
        let list = session.messages(MessageQuery::default()).await.unwrap();
        if list.len() >= count {
            return list;
        }
        assert!(start.elapsed() < MAIL_WAIT, "only {} of {count} messages", list.len());
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

fn sorted_subjects(list: &[MessageView]) -> Vec<String> {
    let mut subjects: Vec<String> = list.iter().map(|m| m.subject.clone().unwrap_or_default()).collect();
    subjects.sort();
    subjects
}

fn by_slot(mut list: Vec<AddressView>) -> Vec<(u32, AddressKind, u32, String, Option<String>)> {
    list.sort_by_key(|a| (a.slot.n, a.slot.kind == AddressKind::Alias, a.slot.j));
    list.into_iter().map(|a| (a.slot.n, a.slot.kind, a.slot.j, a.display, a.name)).collect()
}

/// Repeats `wallet` until `ready` (the balance takes a few seconds to show after a transaction).
async fn wallet_until(session: &Session, ready: impl Fn(&WalletView) -> bool) -> WalletView {
    let start = Instant::now();
    loop {
        let wallet = session.wallet(0).await.expect("wallet");
        if ready(&wallet) {
            return wallet;
        }
        assert!(start.elapsed() < Duration::from_secs(300), "the wallet never reaches the expected state: {wallet:?}");
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// The whole shielded payment through the UI commands: view the wallet → faucet → price → pay → paid plan (5 + 20).
/// The wallet holds no NIGHT or DUST: the mint and the purchase are sealed by it and relayed, and the relayer's payer
/// pays their fees. Needs the devnet, the payer and the server (the relayer). Run:
/// `cargo test app::e2e::shielded -- --ignored --nocapture`.
/// Like the rest of this module, it needs `NIGHTMAIL_ISSUER_RECEIPT_KEY=sha256:…` in the environment.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the devnet, the payer and the server (see the comment)"]
async fn shielded_payment_on_devnet() {
    let started = Instant::now();
    let profile = private_tempdir();
    let app = real_app(profile.path());
    app.create_seed_now(Secret(Zeroizing::new(PASSWORD.into()))).await.unwrap();
    let session = app.session().await.unwrap();

    let wallet = session.wallet(1).await.expect("wallet");
    assert!(wallet.faucet, "the devnet contracts.json includes the TestToken");
    assert_eq!(wallet.token.as_str(), "0");

    let price = session.price().await.expect("price");
    session.faucet(2).await.expect("faucet");
    let wallet = wallet_until(&session, |w| w.token == FAUCET_AMOUNT).await;
    eprintln!("TestToken {} from the faucet ({:?})", wallet.token, started.elapsed());

    let left = FAUCET_AMOUNT.parse::<u128>().unwrap() - price.parse::<u128>().unwrap();
    let bono = session.pay_shielded(price, 3).await.expect("shielded payment");
    assert!(bono.plan == crate::protocol::Plan::Paid);
    let plan = session.plan().await.unwrap();
    assert_eq!((plan.mailboxes.limit, plan.aliases.limit), (5, 20), "{plan:?}");
    assert!(plan.bonos.iter().any(|b| b.paid && b.included));
    let wallet = session.wallet(4).await.unwrap();
    assert_eq!(wallet.token, left.to_string(), "paid exactly the price");
    eprintln!("paid plan ({:?})", started.elapsed());
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the devnet, the payer and the server (see the header)"]
async fn create_receive_and_restore_on_devnet() {
    let started = Instant::now();
    let first = private_tempdir();
    let app = real_app(first.path());

    // 1. Seed, free plan, mailbox and two aliases.
    let phrase = app.create_seed_now(Secret(Zeroizing::new(PASSWORD.into()))).await.unwrap();
    let session = app.session().await.unwrap();
    let bono = session.free_plan(1).await.expect("free plan");
    eprintln!("bono {} ready ({:?})", bono.n, started.elapsed());
    let name = fresh_name();
    assert!(session.check_name(name.clone()).await.unwrap().available);
    let mailbox = create_mailbox_when_ready(&session, &name).await.expect("mailbox");
    assert_eq!(mailbox.name.as_deref(), Some(name.as_str()));
    assert!(mailbox.display.starts_with(&format!("{name}@")));
    let alias1 = session.create_alias(3).await.expect("alias 1");
    let alias2 = session.create_alias(4).await.expect("alias 2");
    let plan = session.plan().await.unwrap();
    assert_eq!((plan.mailboxes, plan.aliases), (Quota { used: 1, limit: 1 }, Quota { used: 2, limit: 2 }));
    assert_eq!(session.create_alias(5).await.unwrap_err(), AppError::Orch(OrchError::NoFreeSlot));
    eprintln!("addresses ready ({:?})", started.elapsed());

    // 2. The demo sends; the list shows it (and it can be opened).
    send_demo_mail(&[
        format!("{}=personal", mailbox.display),
        format!("{}=attachment", alias1.display),
        format!("{}=invoice", alias2.display),
    ]);
    let list = wait_for_mail(&session, 3).await;
    for m in &list {
        let detail = session.message(m.id).await.unwrap();
        assert!(!detail.unreadable && detail.summary.subject.is_some() && detail.summary.from.is_some());
    }
    let subjects = sorted_subjects(&list);
    let addresses = by_slot(session.addresses().await.unwrap());
    eprintln!("mail received: {subjects:?} ({:?})", started.elapsed());
    app.shutdown().await;

    // 3. Restore on a clean profile: everything comes back.
    let clean = private_tempdir();
    let restored = real_app(clean.path());
    let phrase = Secret(Zeroizing::new(phrase.phrase.clone()));
    restored.restore_seed(phrase, Secret(Zeroizing::new("otra".into()))).await.expect("restore");
    let report = restored.recover(9).await.expect("recover");
    assert_eq!((report.bonos, report.addresses, report.burned, report.conflicts), (1, 3, 0, 0), "{report:?}");
    assert!(report.needs_name.is_empty());
    let session = restored.session().await.unwrap();
    assert_eq!(by_slot(session.addresses().await.unwrap()), addresses);
    let list = wait_for_mail(&session, 3).await;
    assert_eq!(sorted_subjects(&list), subjects);
    eprintln!("restored ({:?})", started.elapsed());
    restored.shutdown().await;
}
