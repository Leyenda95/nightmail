//! Supervisor for the `midnight-sidecar` process.
//!
//! - Lazy start: the app works without Midnight (reading downloaded mail); the sidecar is spawned on the first call
//!   that needs it.
//! - Clean environment (`env_clear` plus an allowlist): no `NODE_OPTIONS`, `--inspect`, `--require` or endpoints from
//!   environment variables. The core sends the endpoints in `initialize`.
//! - `initialize` handshake with a protocol version and its own startup timeout.
//! - Restart with growing backoff if the process dies or the channel closes. Restarting is cheap because the sidecar
//!   holds no secrets.
//! - stderr is captured and only logged in debug builds, without the Blockfrost key (`crate::redact`).
//! - Through the app's Tor ([`SidecarNet`]): `initialize` brings the bridge (port, this run's password, a circuit per
//!   kind of traffic of this profile) and whether the profile goes without Tor by the user's choice; every change of
//!   that choice (made, or forgotten once Tor is ready) is sent with `network.route`. A sidecar that cannot be told is
//!   closed, so it never keeps an old route. Without a [`SidecarNet`] nothing of the sidecar leaves this machine.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use ts_rs::TS;

use crate::protocol::{self, InitializeParams, InitializeResult, NetworkRouteParams, SidecarCircuits, SidecarTor};
use crate::rpc::{RpcClient, RpcError, RpcOptions};
use crate::tor::{IsolationKey, Route, Tor, TorState};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// Time for the sidecar to take a change of route; past it, it is closed (it starts again with the route of then).
const ROUTE_TIMEOUT: Duration = Duration::from_secs(10);
/// Time for the sidecar to close the wallet and release its state, so a payment is not cut off.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(15);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const STDERR_LINE_MAX: usize = 8 * 1024;
/// A stderr line is kept this much longer than shown, so a key cut at the edge is still whole when redacted (a
/// Blockfrost key is at most 64 characters).
const REDACT_MARGIN: usize = 128;

/// Environment variables passed to the sidecar; everything else is dropped.
// Never HTTP(S)_PROXY, NODE_USE_ENV_PROXY or NODE_OPTIONS: they would divert requests to the local proof server,
// which carry the witnesses, to the outside (a test enforces this).
const ENV_ALLOWLIST: &[&str] = &["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "SystemRoot", "TEMP", "USERPROFILE"];

/// How to launch the sidecar.
#[derive(Debug, Clone)]
pub struct SidecarConfig {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
}

impl SidecarConfig {
    /// Development: `node src/index.ts` in `apps/midnight-sidecar` (Node ≥ 24 runs TS directly).
    /// `NIGHTMAIL_NODE` and `NIGHTMAIL_SIDECAR_DIR` are only honoured in debug builds.
    #[cfg(debug_assertions)]
    pub fn dev() -> Self {
        let program = std::env::var_os("NIGHTMAIL_NODE").map(PathBuf::from).unwrap_or_else(|| "node".into());
        let working_dir = std::env::var_os("NIGHTMAIL_SIDECAR_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../midnight-sidecar"));
        Self { program, args: vec!["src/index.ts".into()], working_dir }
    }

    /// Packaged layout next to the app's executable: `<dir>/node/node(.exe)` runs `<dir>/sidecar/index.mjs` (the
    /// sidecar bundled into plain JavaScript, its dependencies in `<dir>/sidecar/node_modules`). Absolute paths only,
    /// nothing read from the environment. `None` if either file is missing.
    pub fn packaged(dir: &Path) -> Option<Self> {
        let program = dir.join("node").join(if cfg!(windows) { "node.exe" } else { "node" });
        let working_dir = dir.join("sidecar");
        let entry = working_dir.join("index.mjs");
        if !dir.is_absolute() || !program.is_file() || !entry.is_file() {
            return None;
        }
        Some(Self { program, args: vec![entry.to_string_lossy().into_owned()], working_dir })
    }

    /// Configuration for the current build type: the packaged layout next to the executable if there is one (the
    /// portable kit, and later the installed app), else in debug builds the development one ([`Self::dev`]).
    pub fn resolve() -> Result<Self, String> {
        let exe_dir = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
        if let Some(packaged) = exe_dir.as_deref().and_then(Self::packaged) {
            return Ok(packaged);
        }
        #[cfg(debug_assertions)]
        {
            Ok(Self::dev())
        }
        #[cfg(not(debug_assertions))]
        {
            // The installer (resources folder) is not done yet: a release build only starts the sidecar from the
            // packaged layout next to the executable.
            Err("no packaged sidecar next to the executable".into())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidecarError {
    /// There is no way to launch the sidecar in this build.
    NotAvailable(String),
    /// The process could not be spawned.
    Spawn(String),
    /// Incompatible protocol version.
    ProtocolMismatch { ours: String, theirs: String },
    /// Must wait before retrying.
    Backoff { retry_in: Duration },
    Rpc(RpcError),
}

impl std::fmt::Display for SidecarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SidecarError::NotAvailable(e) => write!(f, "sidecar not available: {e}"),
            SidecarError::Spawn(e) => write!(f, "cannot spawn sidecar: {e}"),
            SidecarError::ProtocolMismatch { ours, theirs } => write!(f, "protocol mismatch: core {ours}, sidecar {theirs}"),
            SidecarError::Backoff { retry_in } => write!(f, "sidecar restarting, retry in {retry_in:?}"),
            SidecarError::Rpc(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SidecarError {}

impl From<RpcError> for SidecarError {
    fn from(e: RpcError) -> Self {
        SidecarError::Rpc(e)
    }
}

/// State visible to the UI.
#[derive(Serialize, TS, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "state")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum SidecarStatus {
    NotStarted,
    // The enum's `rename_all` only renames variants; fields are renamed one by one.
    Ready {
        #[serde(rename = "sidecarVersion")]
        sidecar_version: String,
    },
    Down {
        failures: u32,
    },
    Unavailable,
}

/// The app's Tor and the profile the sidecar works for: the profile's text names its circuits and its choice to go
/// without Tor, exactly as for the core's own HTTP (`Transport::tor`).
pub struct SidecarNet {
    tor: Arc<Tor>,
    profile: String,
}

impl SidecarNet {
    pub fn new(tor: Arc<Tor>, profile: String) -> Self {
        Self { tor, profile }
    }

    /// Whether the profile goes without Tor now: only by the user's choice, and only while Tor is not ready.
    fn without_tor(&self) -> bool {
        without_tor(&self.tor, &self.profile)
    }

    /// The bridge for the sidecar, with a circuit per kind of traffic of this profile (never shared with the core's
    /// circuits: their parts differ). `None` if Tor could not start at all.
    ///
    /// The indexer's key is only the root of the sidecar's indexer circuits: the sidecar appends a part
    /// of its own to it per operation or per use (`indexerCircuits` in `apps/midnight-sidecar/src/egress.ts`), and
    /// the bridge takes any user name as an isolation key, so the registry reads of a profile do not share a circuit.
    fn bridge(&self) -> Option<SidecarTor> {
        let endpoint = self.tor.endpoint()?;
        let circuit = |kind: &str| IsolationKey::scoped(&[&self.profile, "sidecar", kind]).as_str().to_owned();
        Some(SidecarTor {
            port: endpoint.addr().port(),
            password: endpoint.password().to_owned(),
            circuits: SidecarCircuits {
                wallet: circuit("wallet"),
                indexer: circuit("indexer"),
                node: circuit("node"),
                health: circuit("health"),
            },
        })
    }
}

fn without_tor(tor: &Tor, profile: &str) -> bool {
    matches!(tor.route(profile), Ok(Route::Direct))
}

/// Aborts the task when dropped (with the sidecar it serves).
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Running {
    client: Arc<RpcClient>,
    child: Child,
    sidecar_version: String,
    // Full handshake (version and methods): the orchestrator requires `wallet.*` at startup.
    init: InitializeResult,
    /// Tells this sidecar every change of route ([`follow_route`]).
    _route: Option<AbortOnDrop>,
}

#[derive(Default)]
struct Inner {
    running: Option<Running>,
    failures: u32,
    last_attempt: Option<Instant>,
    /// After `shutdown` nothing is relaunched (a command in flight at exit must not start another sidecar).
    shut_down: bool,
}

pub struct SidecarSupervisor {
    launch: Result<SidecarConfig, String>,
    init: InitializeParams,
    net: Option<SidecarNet>,
    inner: Mutex<Inner>,
    /// Set by [`SidecarSupervisor::kill`]: a start in progress stops at once (it holds `inner` meanwhile).
    killed: tokio::sync::watch::Sender<bool>,
}

impl SidecarSupervisor {
    /// The proof server the sidecar is told to use (`initialize`), for the core's check of who listens there
    /// (`crate::prover_guard`).
    pub fn proof_server(&self) -> &str {
        &self.init.endpoints.proof_server
    }
}

fn backoff(failures: u32) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let secs = 1u64 << (failures - 1).min(5); // 1, 2, 4, 8, 16, 32…
    Duration::from_secs(secs).min(MAX_BACKOFF)
}

impl SidecarSupervisor {
    pub fn new(launch: Result<SidecarConfig, String>, init: InitializeParams) -> Self {
        Self { launch, init, net: None, inner: Mutex::new(Inner::default()), killed: watch::Sender::new(false) }
    }

    /// The sidecar's connections off this machine go through the app's Tor, as `net`'s profile.
    pub fn through_tor(mut self, net: SidecarNet) -> Self {
        self.net = Some(net);
        self
    }

    /// Client ready to use; spawns or respawns the sidecar if needed.
    pub async fn client(&self) -> Result<Arc<RpcClient>, SidecarError> {
        let mut inner = self.inner.lock().await;
        if inner.shut_down {
            return Err(SidecarError::NotAvailable("shut down".into()));
        }

        if let Some(running) = inner.running.as_mut() {
            let alive = matches!(running.child.try_wait(), Ok(None));
            if alive && !running.client.is_closed() {
                return Ok(running.client.clone());
            }
            log::warn!("[sidecar] process down or channel closed: restarting");
            running.client.close();
            let _ = running.child.start_kill();
            inner.running = None;
        }

        if let Some(last) = inner.last_attempt {
            let wait = backoff(inner.failures);
            let elapsed = last.elapsed();
            if elapsed < wait {
                return Err(SidecarError::Backoff { retry_in: wait - elapsed });
            }
        }
        inner.last_attempt = Some(Instant::now());

        // A start can take up to `STARTUP_TIMEOUT` with `inner` held: `kill` interrupts it (dropping the start drops
        // its child, which is killed on drop).
        let mut killed = self.killed.subscribe();
        let started = tokio::select! {
            started = self.start() => started,
            _ = killed.wait_for(|k| *k) => return Err(SidecarError::NotAvailable("shut down".into())),
        };
        match started {
            Ok(running) => {
                inner.failures = 0;
                let client = running.client.clone();
                inner.running = Some(running);
                Ok(client)
            }
            Err(e) => {
                inner.failures = inner.failures.saturating_add(1);
                log::warn!("[sidecar] start failed ({} in a row): {e}", inner.failures);
                Err(e)
            }
        }
    }

    async fn start(&self) -> Result<Running, SidecarError> {
        let cfg = self.launch.as_ref().map_err(|e| SidecarError::NotAvailable(e.clone()))?;

        let mut cmd = Command::new(&cfg.program);
        cmd.args(&cfg.args)
            .current_dir(&cfg.working_dir)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for key in ENV_ALLOWLIST {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|e| SidecarError::Spawn(e.to_string()))?;
        let stdin = child.stdin.take().ok_or_else(|| SidecarError::Spawn("no stdin".into()))?;
        let stdout = child.stdout.take().ok_or_else(|| SidecarError::Spawn("no stdout".into()))?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(drain_stderr(stderr));
        }

        // The route as it is now; watched from before reading it, so no change in between is missed.
        let mut params = self.init.clone();
        let mut states = None;
        if let Some(net) = &self.net {
            let mut watching = net.tor.subscribe();
            watching.borrow_and_update();
            params.tor = net.bridge();
            params.without_tor = net.without_tor();
            states = Some(watching);
        }

        let client = Arc::new(RpcClient::new(stdout, stdin, RpcOptions::default()));
        let result: InitializeResult = match client.call("initialize", &params, STARTUP_TIMEOUT).await {
            Ok(r) => r,
            Err(e) => {
                client.close();
                let _ = child.start_kill();
                return Err(e.into());
            }
        };
        if !protocol::compatible(&result.protocol_version, protocol::PROTOCOL_VERSION) {
            client.close();
            let _ = child.start_kill();
            return Err(SidecarError::ProtocolMismatch {
                ours: protocol::PROTOCOL_VERSION.into(),
                theirs: result.protocol_version,
            });
        }
        log::info!("[sidecar] ready (v{}, protocol {})", result.sidecar_version, result.protocol_version);
        let route = self.net.as_ref().zip(states).map(|(net, states)| {
            let (tor, profile) = (Arc::clone(&net.tor), net.profile.clone());
            let told = params.without_tor;
            AbortOnDrop(tokio::spawn(follow_route(Arc::downgrade(&client), tor, profile, states, told, ROUTE_TIMEOUT)))
        });
        Ok(Running { client, child, sidecar_version: result.sidecar_version.clone(), init: result, _route: route })
    }

    /// `initialize` handshake of the running sidecar (spawned if needed): protocol version and methods.
    pub async fn handshake(&self) -> Result<InitializeResult, SidecarError> {
        self.client().await?;
        let inner = self.inner.lock().await;
        inner.running.as_ref().map(|r| r.init.clone()).ok_or(SidecarError::Rpc(RpcError::Closed))
    }

    pub async fn status(&self) -> SidecarStatus {
        if self.launch.is_err() {
            return SidecarStatus::Unavailable;
        }
        let mut inner = self.inner.lock().await;
        let failures = inner.failures;
        match inner.running.as_mut() {
            Some(r) => {
                let alive = matches!(r.child.try_wait(), Ok(None)) && !r.client.is_closed();
                if alive {
                    SidecarStatus::Ready { sidecar_version: r.sidecar_version.clone() }
                } else {
                    SidecarStatus::Down { failures }
                }
            }
            None if failures > 0 => SidecarStatus::Down { failures },
            None => SidecarStatus::NotStarted,
        }
    }

    /// Immediate stop, for switching profiles: the process is killed at once (also while it is still starting) and
    /// nothing is relaunched. Only once nothing of the profile is open in it any more (session and wallet closed),
    /// which is what ending the app's process did before.
    pub async fn kill(&self) {
        self.killed.send_replace(true);
        let running = {
            let mut inner = self.inner.lock().await;
            inner.shut_down = true;
            inner.running.take()
        };
        if let Some(mut r) = running {
            r.client.close();
            let _ = r.child.kill().await;
            log::info!("[sidecar] killed");
        }
    }

    /// Orderly shutdown: EOF on stdin, a short wait, then kill if it has not exited.
    pub async fn shutdown(&self) {
        let running = {
            let mut inner = self.inner.lock().await;
            inner.shut_down = true;
            inner.running.take()
        };
        if let Some(mut r) = running {
            r.client.close();
            match tokio::time::timeout(SHUTDOWN_GRACE, r.child.wait()).await {
                Ok(_) => log::info!("[sidecar] closed"),
                Err(_) => {
                    log::warn!("[sidecar] did not exit within {SHUTDOWN_GRACE:?}: killing it");
                    let _ = r.child.kill().await;
                }
            }
        }
    }
}

/// Tells the sidecar whenever the profile's route changes: the user chose to go without Tor while it is not ready, or
/// Tor became ready and that choice was forgotten. `told`: what the sidecar was told in `initialize`; `wait`: how long
/// it has to take each change ([`ROUTE_TIMEOUT`]).
/// - Back to Tor is the change that matters (a sidecar left going straight out would bypass Tor): if it is not taken,
///   it is asked once more, and then the sidecar is closed: the next call starts another one with the route of that
///   moment. Closing cuts whatever it was doing (a purchase is retried with the same id, as after a crash).
/// - Going without Tor is not: a sidecar that did not take it stays on Tor, which lets nothing out until Tor is ready.
///   It is logged, the sidecar stays, and the next change is told as usual.
async fn follow_route(
    client: Weak<RpcClient>,
    tor: Arc<Tor>,
    profile: String,
    mut states: watch::Receiver<TorState>,
    mut told: bool,
    wait: Duration,
) {
    while states.changed().await.is_ok() {
        let now = without_tor(&tor, &profile);
        if now == told {
            continue;
        }
        let Some(client) = client.upgrade().filter(|client| !client.is_closed()) else { return };
        let params = NetworkRouteParams { without_tor: now };
        let attempts = if now { 1 } else { 2 };
        let mut result = Ok(serde_json::Value::Null);
        for _ in 0..attempts {
            result = client.call::<_, serde_json::Value>("network.route", &params, wait).await;
            if result.is_ok() {
                break;
            }
        }
        match result {
            Ok(_) => {
                told = now;
                let how = if now { "goes without Tor (the user's choice)" } else { "goes through Tor" };
                log::info!("[sidecar] {how}");
            }
            Err(e) if now => log::warn!("[sidecar] could not tell it to go without Tor ({e}): it stays on Tor"),
            Err(e) => {
                log::warn!("[sidecar] could not tell it to go back to Tor ({e}): closing it");
                client.close();
                return;
            }
        }
    }
}

/// A stderr line as it may be logged: without the Blockfrost key, even if the sidecar wrote it outside its own redaction
/// (Node prints an uncaught exception straight to the file descriptor).
/// Redacted first, then cut to `STDERR_LINE_MAX`.
fn stderr_line(line: &[u8]) -> String {
    // A line that hit the cap may end in a key cut short, which no longer matches: that trailing run of letters and
    // digits is dropped first (redacting earlier keys shortens the text and would bring it under the cut).
    let line = if line.len() >= STDERR_LINE_MAX + REDACT_MARGIN {
        let end = line.iter().rposition(|b| !b.is_ascii_alphanumeric()).map_or(0, |i| i + 1);
        &line[..end]
    } else {
        line
    };
    let mut shown = crate::redact::redact(&String::from_utf8_lossy(line)).into_owned();
    if shown.len() > STDERR_LINE_MAX {
        let mut end = STDERR_LINE_MAX;
        while !shown.is_char_boundary(end) {
            end -= 1;
        }
        shown.truncate(end);
    }
    shown
}

/// Reads the sidecar's stderr. Logged (truncated, redacted) in debug builds; discarded in release, since it may
/// contain library error details.
async fn drain_stderr(mut stderr: tokio::process::ChildStderr) {
    let mut buf = vec![0u8; 4096];
    let mut line: Vec<u8> = Vec::new();
    loop {
        match stderr.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if !cfg!(debug_assertions) {
                    continue;
                }
                for &b in &buf[..n] {
                    if b == b'\n' {
                        log::info!("[sidecar stderr] {}", stderr_line(&line));
                        line.clear();
                    } else if line.len() < STDERR_LINE_MAX + REDACT_MARGIN {
                        line.push(b);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{InitializeParams, Network, PingResult};

    fn supervisor() -> SidecarSupervisor {
        // Endpoints on closed ports: tests do not depend on the devnet.
        let mut init = InitializeParams::new(Network::Undeployed, false);
        init.endpoints.proof_server = "http://127.0.0.1:9".into();
        init.endpoints.indexer = "http://127.0.0.1:9/graphql".into();
        SidecarSupervisor::new(Ok(SidecarConfig::dev()), init)
    }

    #[tokio::test]
    async fn starts_greets_and_answers_ping() {
        let sup = supervisor();
        assert_eq!(sup.status().await, SidecarStatus::NotStarted);
        let client = sup.client().await.expect("client");
        let ping: PingResult = client.call("ping", &serde_json::Value::Null, Duration::from_secs(10)).await.unwrap();
        assert!(ping.pong);
        assert!(!ping.proof_server, "port 9 is closed");
        assert!(matches!(sup.status().await, SidecarStatus::Ready { .. }));
        sup.shutdown().await;
    }

    #[tokio::test]
    async fn restarts_if_the_process_dies() {
        let sup = supervisor();
        let first = sup.client().await.unwrap();
        // Kill the process forcibly.
        sup.inner.lock().await.running.as_mut().unwrap().child.kill().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(first.is_closed());
        let second = sup.client().await.expect("restarted");
        assert!(!Arc::ptr_eq(&first, &second));
        let ping: PingResult = second.call("ping", &serde_json::Value::Null, Duration::from_secs(10)).await.unwrap();
        assert!(ping.pong);
        sup.shutdown().await;
    }

    #[tokio::test]
    async fn missing_program_errors_and_waits_before_retrying() {
        let cfg = SidecarConfig { program: "/no/existe/node".into(), args: vec![], working_dir: std::env::temp_dir() };
        let sup = SidecarSupervisor::new(Ok(cfg), InitializeParams::new(Network::Undeployed, false));
        assert!(matches!(sup.client().await, Err(SidecarError::Spawn(_))));
        assert!(matches!(sup.client().await, Err(SidecarError::Backoff { .. })));
        assert_eq!(sup.status().await, SidecarStatus::Down { failures: 1 });
    }

    #[tokio::test]
    async fn no_config_means_no_sidecar() {
        let sup = SidecarSupervisor::new(Err("no".into()), InitializeParams::new(Network::Undeployed, false));
        assert_eq!(sup.status().await, SidecarStatus::Unavailable);
        assert!(matches!(sup.client().await, Err(SidecarError::NotAvailable(_))));
    }

    #[tokio::test]
    async fn different_major_version_is_rejected() {
        let mut init = InitializeParams::new(Network::Undeployed, false);
        init.protocol_version = "99.0".into();
        let sup = SidecarSupervisor::new(Ok(SidecarConfig::dev()), init);
        // The sidecar rejects the version in initialize: remote PROTOCOL_MISMATCH error.
        match sup.client().await {
            Err(SidecarError::Rpc(RpcError::Remote { code, .. })) => assert_eq!(code, protocol::codes::PROTOCOL_MISMATCH),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_environment_is_not_inherited() {
        // With a poisoned NODE_OPTIONS the sidecar would start with --require; env_clear prevents it.
        // SAFETY: the test only modifies a variable of its own process.
        unsafe { std::env::set_var("NODE_OPTIONS", "--require /no/existe.js") };
        let sup = supervisor();
        let res = sup.client().await;
        unsafe { std::env::remove_var("NODE_OPTIONS") };
        assert!(res.is_ok(), "{res:?}");
        sup.shutdown().await;
    }

    /// The sidecar sends witnesses to the local proof server with `fetch`. With NODE_USE_ENV_PROXY, Node would route
    /// those requests through HTTP(S)_PROXY, so none of those variables may be on the allowlist (nor NODE_OPTIONS,
    /// which allows the same).
    #[test]
    fn the_allowlist_lets_no_proxies_through() {
        let forbidden = ["NODE_USE_ENV_PROXY", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "NODE_OPTIONS", "NODE_EXTRA_CA_CERTS"];
        for key in ENV_ALLOWLIST {
            assert!(!forbidden.iter().any(|f| f.eq_ignore_ascii_case(key)), "{key} must not be in the allowlist");
        }
    }

    #[tokio::test]
    async fn environment_proxies_do_not_reach_the_sidecar() {
        // The sidecar refuses to initialise if it sees NODE_USE_ENV_PROXY (net.ts): if it starts, env_clear and the
        // allowlist kept it out.
        // SAFETY: the test only modifies variables of its own process.
        unsafe {
            std::env::set_var("NODE_USE_ENV_PROXY", "1");
            std::env::set_var("HTTP_PROXY", "http://127.0.0.1:9");
            std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:9");
        }
        let sup = supervisor();
        let res = sup.client().await;
        unsafe {
            std::env::remove_var("NODE_USE_ENV_PROXY");
            std::env::remove_var("HTTP_PROXY");
            std::env::remove_var("HTTPS_PROXY");
        }
        assert!(res.is_ok(), "{res:?}");
        sup.shutdown().await;
    }

    /// Switching profiles kills the sidecar at once, without the orderly shutdown's grace period.
    #[tokio::test]
    async fn kill_stops_a_running_sidecar_at_once() {
        let sup = supervisor();
        let client = sup.client().await.expect("client");
        let started = std::time::Instant::now();
        sup.kill().await;
        let took = started.elapsed();
        eprintln!("[timing] kill of a running sidecar: {} ms", took.as_millis());
        assert!(client.is_closed());
        assert!(took < Duration::from_secs(2), "{took:?}");
        assert!(matches!(sup.client().await, Err(SidecarError::NotAvailable(_))), "nothing is relaunched");
        // For comparison: the orderly shutdown that exiting the app keeps.
        let other = supervisor();
        other.client().await.expect("client");
        let started = std::time::Instant::now();
        other.shutdown().await;
        eprintln!("[timing] orderly shutdown of a running sidecar: {} ms", started.elapsed().as_millis());
    }

    /// A start in progress (it holds the supervisor's lock until the handshake ends) does not hold up the kill.
    #[tokio::test]
    async fn kill_interrupts_a_start_in_progress() {
        let sup = Arc::new(supervisor());
        let starting = tokio::spawn({
            let sup = Arc::clone(&sup);
            async move { sup.client().await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = std::time::Instant::now();
        sup.kill().await;
        let took = started.elapsed();
        eprintln!("[timing] kill during start-up: {} ms", took.as_millis());
        assert!(took < Duration::from_secs(2), "{took:?}");
        assert!(starting.await.unwrap().is_err(), "the start was cut off");
    }

    #[test]
    fn stderr_lines_are_logged_without_the_blockfrost_key() {
        const KEY: &str = "preprodFAKEfakeFAKEfake0123456789abcd";
        crate::redact::register(KEY);
        let line = format!("Uncaught TypeError: fetch failed wss://rpc.midnight-preprod.blockfrost.io/?project_id={KEY} ({KEY})");
        let shown = stderr_line(line.as_bytes());
        assert!(!shown.contains(KEY), "{shown}");
        assert!(shown.starts_with("Uncaught TypeError: fetch failed"));
        // A key cut by the length limit: redacted while whole, then cut.
        for pad in [STDERR_LINE_MAX - 30, STDERR_LINE_MAX - 1, STDERR_LINE_MAX] {
            let long = format!("{} {KEY} tail", "x".repeat(pad));
            let kept = &long.as_bytes()[..long.len().min(STDERR_LINE_MAX + REDACT_MARGIN)];
            let shown = stderr_line(kept);
            assert!(shown.len() <= STDERR_LINE_MAX && !shown.contains(&KEY[..8]), "pad {pad}");
        }
        // A capped line full of keys ending in one cut short: redacting the whole ones shortens the text, so the cut
        // one would land under the limit if it were not dropped.
        let many = format!("{KEY} ").repeat((STDERR_LINE_MAX + REDACT_MARGIN) / (KEY.len() + 1) + 2);
        let kept = &many.as_bytes()[..STDERR_LINE_MAX + REDACT_MARGIN];
        assert!(!kept.ends_with(b" "), "the kept part ends inside a key");
        let shown = stderr_line(kept);
        assert!(!shown.contains(&KEY[..8]), "{}", &shown[shown.len().saturating_sub(60)..]);
        assert!(shown.starts_with("*** *** "));
    }

    /// Creates `<dir>/node/node(.exe)` and/or `<dir>/sidecar/index.mjs`.
    fn packaged_layout(node: bool, entry: bool) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        if node {
            std::fs::create_dir_all(dir.path().join("node")).unwrap();
            std::fs::write(dir.path().join("node").join(if cfg!(windows) { "node.exe" } else { "node" }), b"").unwrap();
        }
        if entry {
            std::fs::create_dir_all(dir.path().join("sidecar")).unwrap();
            std::fs::write(dir.path().join("sidecar").join("index.mjs"), b"").unwrap();
        }
        dir
    }

    #[test]
    fn the_packaged_layout_runs_the_bundle_with_the_bundled_node() {
        let dir = packaged_layout(true, true);
        let cfg = SidecarConfig::packaged(dir.path()).expect("packaged layout");
        let node = dir.path().join("node").join(if cfg!(windows) { "node.exe" } else { "node" });
        assert_eq!(cfg.program, node);
        assert!(cfg.program.is_absolute());
        assert_eq!(cfg.args, vec![dir.path().join("sidecar").join("index.mjs").to_string_lossy().into_owned()]);
        assert!(Path::new(&cfg.args[0]).is_absolute());
        assert_eq!(cfg.working_dir, dir.path().join("sidecar"));
    }

    #[test]
    fn an_incomplete_packaged_layout_is_not_used() {
        for (node, entry) in [(false, true), (true, false), (false, false)] {
            let dir = packaged_layout(node, entry);
            assert!(SidecarConfig::packaged(dir.path()).is_none(), "node {node}, entry {entry}");
        }
        // Folders with those names are not the files.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("node").join(if cfg!(windows) { "node.exe" } else { "node" })).unwrap();
        std::fs::create_dir_all(dir.path().join("sidecar").join("index.mjs")).unwrap();
        assert!(SidecarConfig::packaged(dir.path()).is_none());
    }

    #[test]
    fn a_relative_folder_is_never_a_packaged_layout() {
        let dir = packaged_layout(true, true);
        let relative = dir.path().strip_prefix(dir.path().parent().unwrap()).unwrap();
        assert!(relative.is_relative());
        assert!(SidecarConfig::packaged(relative).is_none());
    }

    /// Next to the test executable there is no packaged layout: debug builds fall back to the development one.
    #[cfg(debug_assertions)]
    #[test]
    fn without_a_packaged_layout_debug_builds_use_the_development_one() {
        let cfg = SidecarConfig::resolve().expect("debug build");
        assert_eq!(cfg.args, SidecarConfig::dev().args);
        assert_eq!(cfg.working_dir, SidecarConfig::dev().working_dir);
    }

    /// A far end on this machine standing in for the indexer and the node: answers `ping`'s GraphQL and `chain.head`'s
    /// JSON-RPC, one request per connection, and counts them.
    async fn far_end() -> (std::net::SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&served);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let count = Arc::clone(&count);
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0u8; 4096];
                    // Headers, then the body by its length.
                    loop {
                        let Ok(n) = socket.read(&mut buf).await else { return };
                        if n == 0 {
                            return;
                        }
                        request.extend_from_slice(&buf[..n]);
                        let text = String::from_utf8_lossy(&request).to_string();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let header =
                                |l: &str| l.to_ascii_lowercase().strip_prefix("content-length:").map(str::to_owned);
                            let length = text[..end].lines().find_map(header);
                            let length = length.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
                            if request.len() >= end + 4 + length {
                                break;
                            }
                        }
                    }
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let text = String::from_utf8_lossy(&request);
                    let body = if text.contains("state_getStorage") {
                        let now = hex::encode(1_700_000_000_000u64.to_le_bytes());
                        format!(r#"{{"jsonrpc":"2.0","id":1,"result":"0x{now}"}}"#)
                    } else {
                        r#"{"data":{"block":{"height":1}}}"#.to_owned()
                    };
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close";
                    let answer = format!("{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                    let _ = socket.write_all(answer.as_bytes()).await;
                });
            }
        });
        (addr, served)
    }

    /// The local network's parameters with the indexer and the node at `indexer` and `node`.
    fn params_at(indexer: &str, node: &str) -> InitializeParams {
        let mut init = InitializeParams::new(Network::Undeployed, false);
        init.endpoints.proof_server = "http://127.0.0.1:9".into();
        init.endpoints.indexer = format!("{indexer}/graphql");
        init.endpoints.indexer_ws = format!("{}/graphql/ws", indexer.replacen("http", "ws", 1));
        init.endpoints.node = node.into();
        init
    }

    async fn ping(client: &RpcClient) -> PingResult {
        client.call("ping", &serde_json::Value::Null, Duration::from_secs(20)).await.unwrap()
    }

    /// Asks `ping` until the indexer answers as `wanted` (the route changes reach the sidecar a moment later).
    async fn ping_until(sup: &SidecarSupervisor, wanted: bool) {
        for _ in 0..50 {
            let client = sup.client().await.unwrap();
            if ping(&client).await.indexer == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the indexer never became {wanted}");
    }

    #[tokio::test]
    async fn through_tor_the_sidecar_reaches_names_with_a_circuit_per_kind_of_traffic_and_profile() {
        use crate::protocol::ChainHead;
        let (far, served) = far_end().await;
        let (tor, network) = crate::tor::testing::tor(far, true).await;
        let init = params_at("http://indexer.nightmail.invalid", "ws://node.nightmail.invalid:9944");
        let through = |profile: &str| {
            SidecarSupervisor::new(Ok(SidecarConfig::dev()), init.clone())
                .through_tor(SidecarNet::new(Arc::clone(&tor), profile.into()))
        };
        let sup = through("profile-1");
        let client = sup.client().await.expect("client");
        let pong = ping(&client).await;
        assert!(pong.indexer, "the indexer answered through Tor");
        assert!(!pong.proof_server, "the local prover (closed port) is never asked through Tor");
        let null = serde_json::Value::Null;
        let head: ChainHead = client.call("chain.head", &null, Duration::from_secs(20)).await.unwrap();
        assert_eq!(head.timestamp, 1_700_000_000_000);
        let seen = network.connections.lock().unwrap().clone();
        assert_eq!(
            seen.iter().map(|(host, port, _)| (host.as_str(), *port)).collect::<Vec<_>>(),
            [("indexer.nightmail.invalid", 80), ("node.nightmail.invalid", 9944)],
            "Tor got the names, the sidecar resolved nothing"
        );
        assert_ne!(seen[0].2, seen[1].2, "health check and node: different circuits");
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 2);
        // Another profile: the same kind of traffic on another circuit.
        let other = through("profile-2");
        assert!(ping(&other.client().await.unwrap()).await.indexer);
        let seen = network.connections.lock().unwrap().clone();
        assert_eq!(seen.len(), 3);
        assert_ne!(seen[2].2, seen[0].2, "two profiles never share a circuit");
        // Again for profile 1: its health circuit is kept.
        assert!(ping(&client).await.indexer);
        assert_eq!(network.connections.lock().unwrap()[3].2, seen[0].2);
        sup.shutdown().await;
        other.shutdown().await;
        tor.shutdown();
    }

    #[tokio::test]
    async fn without_tor_nothing_leaves_until_the_user_chooses_and_tor_takes_over_once_ready() {
        let (far, served) = far_end().await;
        let release = Arc::new(tokio::sync::Notify::new());
        let (tor, network) = crate::tor::testing::tor_released_by(far, Arc::clone(&release)).await;
        // `localhost` stands for a server off this machine: it is a name, so never "this machine" to the sidecar.
        let server = format!("http://localhost:{}", far.port());
        let sup = SidecarSupervisor::new(Ok(SidecarConfig::dev()), params_at(&server, &server))
            .through_tor(SidecarNet::new(Arc::clone(&tor), "profile-1".into()));
        let client = sup.client().await.expect("client");
        assert!(!ping(&client).await.indexer, "Tor is not ready: nothing gets out");
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 0, "not even directly");
        assert!(network.connections.lock().unwrap().is_empty());
        // The user chooses to go without Tor for this profile: the sidecar is told and goes straight out.
        assert!(tor.connect_without_tor_this_time("profile-1"));
        ping_until(&sup, true).await;
        assert!(served.load(std::sync::atomic::Ordering::SeqCst) >= 1);
        assert!(network.connections.lock().unwrap().is_empty(), "directly, not through Tor");
        // Tor becomes ready: the choice is forgotten and the same request goes through Tor.
        release.notify_one();
        for _ in 0..50 {
            if !network.connections.lock().unwrap().is_empty() {
                break;
            }
            ping(&client).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let seen = network.connections.lock().unwrap().clone();
        assert!(!seen.is_empty(), "through Tor once it is ready");
        assert!(seen.iter().all(|(host, _, _)| host == "localhost"));
        assert!(Arc::ptr_eq(&client, &sup.client().await.unwrap()), "the same sidecar, told, not restarted");
        sup.shutdown().await;
        tor.shutdown();
    }

    #[tokio::test]
    async fn a_sidecar_without_the_bridge_lets_nothing_off_this_machine() {
        let (far, served) = far_end().await;
        let server = format!("http://localhost:{}", far.port());
        let sup = SidecarSupervisor::new(Ok(SidecarConfig::dev()), params_at(&server, &server));
        let client = sup.client().await.expect("client");
        assert!(!ping(&client).await.indexer);
        let head: Result<serde_json::Value, _> =
            client.call("chain.head", &serde_json::Value::Null, Duration::from_secs(10)).await;
        assert!(
            matches!(head, Err(RpcError::Remote { code, .. }) if code == protocol::codes::UPSTREAM_UNAVAILABLE),
            "{head:?}"
        );
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 0);
        sup.shutdown().await;
    }

    /// A sidecar played by the test that never answers: the `network.route` requests it receives, as they arrive.
    fn stuck_sidecar() -> (Arc<RpcClient>, tokio::sync::mpsc::UnboundedReceiver<bool>) {
        use tokio::io::AsyncBufReadExt;
        let (core_side, peer_side) = tokio::io::duplex(64 * 1024);
        let (core_read, core_write) = tokio::io::split(core_side);
        let client = Arc::new(RpcClient::new(core_read, core_write, RpcOptions::default()));
        let (seen, routes) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (peer_read, _peer_write) = tokio::io::split(peer_side);
            let mut lines = tokio::io::BufReader::new(peer_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let message: serde_json::Value = serde_json::from_str(&line).unwrap();
                if message["method"] == "network.route" {
                    let _ = seen.send(message["params"]["withoutTor"].as_bool().unwrap());
                }
            }
        });
        (client, routes)
    }

    const WAIT: Duration = Duration::from_millis(200);

    /// A sidecar that does not take "go without Tor" is left as it is: it stays on Tor, which lets nothing out.
    #[tokio::test]
    async fn a_sidecar_that_misses_going_without_tor_stays_open_on_tor() {
        let (tor, _) = crate::tor::testing::tor("127.0.0.1:9".parse().unwrap(), false).await;
        let (client, mut routes) = stuck_sidecar();
        let mut states = tor.subscribe();
        states.borrow_and_update();
        let follow = follow_route(Arc::downgrade(&client), Arc::clone(&tor), "p".into(), states, false, WAIT);
        let task = tokio::spawn(follow);
        assert!(tor.connect_without_tor_this_time("p"));
        assert_eq!(routes.recv().await, Some(true));
        tokio::time::sleep(WAIT * 4).await;
        assert!(routes.try_recv().is_err(), "asked once");
        assert!(!client.is_closed(), "not closed: it stays on Tor");
        assert!(!task.is_finished(), "it keeps following the route");
        task.abort();
        tor.shutdown();
    }

    /// A sidecar that does not take "back to Tor" is asked once more and then closed: never left going straight out.
    #[tokio::test]
    async fn a_sidecar_that_misses_going_back_to_tor_is_asked_again_and_then_closed() {
        let release = Arc::new(tokio::sync::Notify::new());
        let (tor, _) = crate::tor::testing::tor_released_by("127.0.0.1:9".parse().unwrap(), Arc::clone(&release)).await;
        assert!(tor.connect_without_tor_this_time("p"));
        let (client, mut routes) = stuck_sidecar();
        let mut states = tor.subscribe();
        states.borrow_and_update();
        let follow = follow_route(Arc::downgrade(&client), Arc::clone(&tor), "p".into(), states, true, WAIT);
        let task = tokio::spawn(follow);
        release.notify_one();
        assert_eq!(routes.recv().await, Some(false));
        assert_eq!(routes.recv().await, Some(false), "asked a second time");
        tokio::time::timeout(Duration::from_secs(3), task).await.expect("it ends").unwrap();
        assert!(client.is_closed(), "closed: the next call starts a sidecar on Tor");
        tor.shutdown();
    }

    /// What the sidecar is given: the bridge's port and password and a user name per kind of traffic, the same for
    /// the same profile, different between profiles; the password never in `Debug`.
    #[tokio::test]
    async fn the_bridge_is_given_with_a_circuit_per_kind_of_traffic_and_its_password_hidden() {
        let (tor, _) = crate::tor::testing::tor("127.0.0.1:9".parse().unwrap(), true).await;
        let net = SidecarNet::new(Arc::clone(&tor), "profile-1".into());
        let bridge = net.bridge().expect("bridge");
        let endpoint = tor.endpoint().unwrap();
        assert_eq!((bridge.port, bridge.password.as_str()), (endpoint.addr().port(), endpoint.password()));
        let c = &bridge.circuits;
        let users = [&c.wallet, &c.indexer, &c.node, &c.health];
        assert_eq!(users.iter().collect::<std::collections::HashSet<_>>().len(), 4, "a circuit per kind");
        assert_eq!(net.bridge().unwrap(), bridge, "stable for the run");
        let o = SidecarNet::new(Arc::clone(&tor), "profile-2".into()).bridge().unwrap().circuits;
        let others = [&o.wallet, &o.indexer, &o.node, &o.health];
        assert!(users.iter().all(|u| !others.contains(u)), "never shared between profiles");
        let mut params = InitializeParams::new(Network::Undeployed, false);
        params.tor = Some(bridge.clone());
        assert!(!format!("{params:?} {params:#?}").contains(&bridge.password));
        assert!(!net.without_tor());
        tor.shutdown();
        assert!(SidecarNet::new(Tor::unavailable("test"), "p".into()).bridge().is_none(), "no Tor, no bridge");
    }

    /// By hand: the real sidecar reaches Blockfrost (preprod's indexer over HTTPS and node) through the real Tor
    /// (arti in a temporary folder). Two read-only requests on the project's quota. The key comes from the
    /// environment, never printed: `NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID=… cargo test real_tor_sidecar -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "joins the real Tor network and uses the Blockfrost quota"]
    async fn real_tor_sidecar_reaches_blockfrost_through_tor() {
        use crate::protocol::ChainHead;
        let key = std::env::var("NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID").ok().and_then(|k| crate::blockfrost::ProjectKey::parse(&k));
        let key = key.expect("NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID with a project id");
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let tor = Tor::start(dir.path().join(crate::tor::TOR_DIR)).await;
        let mut states = tor.subscribe();
        tokio::time::timeout(Duration::from_secs(180), states.wait_for(|s| *s == TorState::Ready))
            .await
            .expect("Tor ready in time")
            .unwrap();
        println!("[{:6.2}s] Tor ready", started.elapsed().as_secs_f32());
        let init = InitializeParams::with_key(Network::Preprod, true, Some(key));
        let sup = SidecarSupervisor::new(Ok(SidecarConfig::dev()), init)
            .through_tor(SidecarNet::new(Arc::clone(&tor), "profile-real".into()));
        let client = sup.client().await.expect("client");
        let pong: PingResult = client.call("ping", &serde_json::Value::Null, Duration::from_secs(60)).await.unwrap();
        println!("[{:6.2}s] ping: indexer {}", started.elapsed().as_secs_f32(), pong.indexer);
        let null = serde_json::Value::Null;
        let head: ChainHead = client.call("chain.head", &null, Duration::from_secs(60)).await.unwrap();
        println!("[{:6.2}s] chain.head: block time {}", started.elapsed().as_secs_f32(), head.timestamp);
        // Ping's own deadline is 3 s: a cold circuit may miss it, so it is reported, and the node read must work.
        assert!(head.timestamp > 1_700_000_000_000);
        sup.shutdown().await;
        tor.shutdown();
    }

    #[test]
    fn growing_wait() {
        assert_eq!(backoff(0), Duration::ZERO);
        assert_eq!(backoff(1), Duration::from_secs(1));
        assert_eq!(backoff(3), Duration::from_secs(4));
        assert_eq!(backoff(20), MAX_BACKOFF);
    }
}
