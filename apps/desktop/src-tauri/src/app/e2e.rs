//! End to end on the devnet: the app layer with the real sidecar, Issuer, relayer and mail server.
//!
//! create seed → free plan → mailbox (two steps) + 2 aliases → the demo sends mail → MailSync downloads it → the list
//! shows it; restore the phrase on a clean profile → `recover` → same mailbox with its name and the aliases, and the
//! mail sent to them after (what the first profile downloaded leaves the server once it has it).
//!
//! Needs the devnet, the payer and the server running with `NIGHTMAIL_NETWORK=undeployed` (like
//! `apps/server/test-e2e/flow.e2e.ts`), `node` on the PATH (nvm) and `NIGHTMAIL_ISSUER_RECEIPT_KEY=sha256:…` (printed
//! by the server, started with `NIGHTMAIL_STAMP_GROUP_CLOSE_MIN=1` so the send stamps get their checkpoint soon). Run: `cargo test app::e2e -- --ignored --nocapture`.
//!
//! Through Tor (this module and the others built on [`real_app`]): `NIGHTMAIL_E2E_TOR=1`, and the server's three
//! services reached by their onion addresses (`NIGHTMAIL_API_URL`, `NIGHTMAIL_ISSUER_URL`, `NIGHTMAIL_RELAYER_URL`,
//! `http://<name>.onion`), the mail server started with `NIGHTMAIL_API_ONION_HOSTNAME_FILE` so it takes requests
//! signed for its onion name. The profiles of one run share one Tor (with its state in a temporary folder), each on
//! circuits of its own, as profiles of one app do. The sidecar still reaches the devnet directly.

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
    let transport = if std::env::var_os("NIGHTMAIL_E2E_TOR").is_some() {
        let name = profile.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Arc::new(Transport::tor(shared_tor(), &name, TransportConfig::TOR).unwrap())
    } else {
        Arc::new(Transport::direct(&TransportConfig::default()).unwrap())
    };
    let sink: EventSink = Arc::new(|event| {
        if let AppEvent::Progress { event } = &event {
            eprintln!("  · op {} {:?}", event.op, event.progress);
        } else {
            eprintln!("  · {event:?}");
        }
    });
    App::new(config, sidecar, transport, sink)
}

/// The Tor of this run, started at its first use (`NIGHTMAIL_E2E_TOR`), its state in a folder kept until the end.
fn shared_tor() -> Arc<crate::tor::Tor> {
    static TOR: std::sync::OnceLock<Arc<crate::tor::Tor>> = std::sync::OnceLock::new();
    TOR.get_or_init(|| {
        let dir = private_tempdir().keep();
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(crate::tor::Tor::start(dir.join(crate::tor::TOR_DIR)))
        })
    })
    .clone()
}

/// A new name on every run (the devnet chain keeps earlier ones): letters and digits, not alias-shaped.
pub(super) fn fresh_name() -> String {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).unwrap();
    format!("juan{}", hex::encode(bytes))
}

/// [`Session::create_mailbox`], waiting as the app does in the background for the relayer, which spaces out the
/// addresses created from one IP.
pub(super) async fn create_mailbox_when_ready(session: &Session, name: &str) -> Result<AddressView> {
    let start = Instant::now();
    loop {
        let wait = match session.create_mailbox(name.into(), 2).await {
            Err(AppError::Orch(OrchError::RateLimited { retry_after_s })) => retry_after_s.min(600) + 1,
            other => return other,
        };
        assert!(start.elapsed() < PLAN_WAIT, "the relayer never lets the mailbox through");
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
    // The mail downloaded before is gone from the server once the only installation had it (or soon will be): the
    // restored profile gets what is still there and, surely, what comes now.
    send_demo_mail(&[
        format!("{}=personal", mailbox.display),
        format!("{}=attachment", alias1.display),
        format!("{}=invoice", alias2.display),
    ]);
    let list = wait_for_mail(&session, 3).await;
    let mut restored_subjects = sorted_subjects(&list);
    restored_subjects.dedup();
    assert_eq!(restored_subjects, subjects);
    eprintln!("restored, {} message(s) ({:?})", list.len(), started.elapsed());
    restored.shutdown().await;
}

/// CPU time used so far (user + system, in clock ticks of 1/100 s) by this process and, apart, by its children (the
/// sidecar), and this process's context switches (how often it was woken).
fn cpu_now() -> (u64, u64, u64) {
    fn ticks(pid: &str) -> u64 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let after = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
        let fields: Vec<&str> = after.split_whitespace().collect();
        // utime and stime are fields 14 and 15 of the line; after the name, 12 and 13 (from 0).
        fields.get(11).and_then(|u| u.parse::<u64>().ok()).unwrap_or(0)
            + fields.get(12).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0)
    }
    let (mut children, mut switches) = (Vec::new(), 0);
    for task in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
        let list = std::fs::read_to_string(task.path().join("children")).unwrap_or_default();
        children.extend(list.split_whitespace().map(str::to_owned));
        // The threads alive now: those that ended since take their count with them (few: tokio keeps its own).
        let status = std::fs::read_to_string(task.path().join("status")).unwrap_or_default();
        switches += status
            .lines()
            .filter(|l| l.starts_with("voluntary_ctxt_switches") || l.starts_with("nonvoluntary_ctxt_switches"))
            .filter_map(|l| l.split_whitespace().last()?.parse::<u64>().ok())
            .sum::<u64>();
    }
    (ticks("self"), children.iter().map(|c| ticks(c)).sum(), switches)
}

/// A measurement, by hand: what an open app costs while nothing happens. A new profile with a mailbox
/// (`NIGHTMAIL_MEASURE_COVER=1`: and the cover writes on) stays open `NIGHTMAIL_MEASURE_MIN` minutes (default 10);
/// prints the CPU time it and its sidecar used meanwhile, and how often it was woken. With `NIGHTMAIL_E2E_TOR`,
/// through Tor. Run: `cargo test --lib app::e2e::idle -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the devnet, the payer and the server (see the header); a measurement"]
async fn idle_app_costs_this_much_on_devnet() {
    let minutes: u64 = std::env::var("NIGHTMAIL_MEASURE_MIN").ok().and_then(|m| m.parse().ok()).unwrap_or(10);
    let cover = std::env::var_os("NIGHTMAIL_MEASURE_COVER").is_some();
    let profile = private_tempdir();
    let app = real_app(profile.path());
    app.create_seed_now(Secret(Zeroizing::new(PASSWORD.into()))).await.unwrap();
    let session = app.session().await.unwrap();
    session.free_plan(1).await.expect("free plan");
    let mailbox = create_mailbox_when_ready(&session, &fresh_name()).await.expect("mailbox");
    session.set_cover_writes(cover).await.unwrap();
    // A minute for what follows the creation (the key, the first bulletins) to settle.
    tokio::time::sleep(Duration::from_secs(60)).await;
    let (app0, side0, woken0) = cpu_now();
    let started = Instant::now();
    tokio::time::sleep(Duration::from_secs(minutes * 60)).await;
    let (app1, side1, woken1) = cpu_now();
    let seconds = started.elapsed().as_secs_f64();
    let per_hour = |ticks: u64| ticks as f64 / 100.0 * 3600.0 / seconds;
    println!(
        "idle {:.0} s with {} (cover writes {}): app {:.1} s CPU an hour ({:.2} %), sidecar {:.1} s an hour, woken {:.0} times a second",
        seconds,
        mailbox.display,
        if cover { "on" } else { "off" },
        per_hour(app1 - app0),
        (app1 - app0) as f64 / seconds,
        per_hour(side1 - side0),
        (woken1 - woken0) as f64 / seconds,
    );
    app.shutdown().await;
}

/// A measurement, by hand: what Tor costs this process with nothing to do, and then with a request on a
/// circuit of its own every `NIGHTMAIL_MEASURE_EVERY_S` seconds (default 10) to the mail server's onion address
/// (`NIGHTMAIL_API_URL`, `http://<name>.onion`), as the bulletin and the news are asked. `NIGHTMAIL_MEASURE_MIN`
/// minutes each (default 5). Run: `cargo test --lib app::e2e::tor_circuits -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "joins the real Tor network; needs the server's onion service (see the comment)"]
async fn tor_circuits_cost_this_much() {
    use crate::transport::{BaseUrl, Isolation};
    let minutes: u64 = std::env::var("NIGHTMAIL_MEASURE_MIN").ok().and_then(|m| m.parse().ok()).unwrap_or(5);
    let every: u64 = std::env::var("NIGHTMAIL_MEASURE_EVERY_S").ok().and_then(|m| m.parse().ok()).unwrap_or(10);
    let base = BaseUrl::parse(&std::env::var("NIGHTMAIL_API_URL").expect("NIGHTMAIL_API_URL")).unwrap();
    let dir = private_tempdir();
    let tor = crate::tor::Tor::start(dir.path().join(crate::tor::TOR_DIR)).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", TransportConfig::TOR).unwrap();
    // Ready, with a first request through it, and five minutes for what follows the bootstrap to settle.
    let started = Instant::now();
    let first = transport.get(&base, "/v1/time", &[], 4096, Isolation::Fresh).await.unwrap();
    println!("first answer {} after {:.1?}", first.status, started.elapsed());
    tokio::time::sleep(Duration::from_secs(300)).await;
    let span = Duration::from_secs(minutes * 60);
    let (cpu0, _, woken0) = cpu_now();
    let quiet = Instant::now();
    tokio::time::sleep(span).await;
    let (cpu1, _, woken1) = cpu_now();
    let seconds = quiet.elapsed().as_secs_f64();
    println!(
        "Tor with nothing to do: {:.1} s CPU an hour, woken {:.0} times a second",
        (cpu1 - cpu0) as f64 / 100.0 * 3600.0 / seconds,
        (woken1 - woken0) as f64 / seconds
    );
    let (cpu0, _, woken0) = cpu_now();
    let busy = Instant::now();
    let (mut asked, mut took) = (0u32, Duration::ZERO);
    while busy.elapsed() < span {
        let one = Instant::now();
        if transport.get(&base, "/v1/time", &[], 4096, Isolation::Fresh).await.is_ok_and(|r| r.status == 200) {
            asked += 1;
            took += one.elapsed();
        }
        tokio::time::sleep(Duration::from_secs(every).saturating_sub(one.elapsed())).await;
    }
    let (cpu1, _, woken1) = cpu_now();
    let seconds = busy.elapsed().as_secs_f64();
    println!(
        "a circuit of its own every {every} s: {asked} answered, {:.2} s each on average; {:.1} s CPU an hour \
         ({:.0} ms a circuit), woken {:.0} times a second",
        took.as_secs_f64() / f64::from(asked.max(1)),
        (cpu1 - cpu0) as f64 / 100.0 * 3600.0 / seconds,
        (cpu1 - cpu0) as f64 * 10.0 / f64::from(asked.max(1)),
        (woken1 - woken0) as f64 / seconds
    );
    tor.shutdown();
}
