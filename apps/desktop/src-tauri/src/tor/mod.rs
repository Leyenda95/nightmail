//! Tor inside the app: arti, started with the app and stopped with it, and a local SOCKS5 bridge into it.
//!
//! - One Tor per app, shared by every profile, with its state in `<app data>/tor` (about 11 MB: the directory cache and
//!   the guards), made private like a profile folder ([`crate::fsutil`]: on Windows our own DACL, since arti's
//!   permission check accepts anything there).
//! - It starts when the app opens and connects by itself: nothing to set, and it cannot be turned off. If joining the
//!   Tor network fails, it tries again after a growing wait ([`Backoff`]: 15 s, 30 s, 1 min… up to 10 min), never in a
//!   tight loop. arti keeps its own, also gentle, retries within each attempt.
//! - [`TorState`] says where it is: connecting (with a percentage, and arti's words when it seems stuck), ready, failed
//!   (and when it tries again) or stopped. Every change reaches the UI as [`crate::app::AppEvent::Tor`], and the
//!   `tor_status` command reads it at any time, together with whether the open profile's network is local
//!   ([`TorView::local_direct`]): the local test network's servers are on this machine, so its traffic never goes
//!   through Tor even though Tor runs exactly the same.
//! - Nothing goes out without Tor: [`Tor::route`] only gives the bridge while Tor is ready, and the bridge itself
//!   holds every request until then (up to [`BRIDGE_WAIT`]; refused at once if Tor stops or a profile's user chooses
//!   to go without Tor, so that sidecar can try again directly). The one exception is the user's explicit choice,
//!   for one profile, to connect without Tor this time ([`Tor::connect_without_tor_this_time`], the button of 5.4),
//!   never taken by the app on its own. It only counts while Tor is not ready, only for that profile, and only in memory: once Tor is ready it is
//!   forgotten (that profile's traffic goes through Tor again), and it never outlives the app.
//! - The bridge ([`socks`]) listens on 127.0.0.1, on a port picked by the system, with a password drawn for each run.
//!   The SOCKS5 user name is the isolation key ([`IsolationKey`]): connections with the same key may share a circuit,
//!   with different keys they never do.

mod engine;
mod isolation;
mod socks;

use std::collections::HashSet;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use ts_rs::TS;
use zeroize::Zeroizing;

use crate::fsutil;
use crate::protocol::Network;
use engine::{ArtiEngine, Engine, Progress, ProgressSink};
pub use isolation::IsolationKey;
use isolation::IsolationTable;
use socks::{Bridge, Gate};

/// Folder, inside the app data folder, with Tor's state and directory cache.
pub const TOR_DIR: &str = "tor";

/// Where Tor is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum TorState {
    /// Joining the Tor network: `percent` 0-100, and `problem` in arti's words when it seems stuck (best effort).
    /// Also when Tor was ready and lost the network for a while.
    Connecting { percent: u8, problem: Option<String> },
    /// Connected: traffic can go out.
    Ready,
    /// The last attempt failed; the next one starts by itself in `retry_in_secs` seconds.
    Failed { error: String, retry_in_secs: u32 },
    /// Stopped (the app is closing), or it could not start at all.
    Stopped,
}

/// What the UI is told about Tor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct TorView {
    pub status: TorState,
    /// The open profile works on the local test network: its traffic stays on this machine and does not go through
    /// Tor, even though Tor runs the same as on any other network.
    pub local_direct: bool,
    /// The user chose to connect the open profile without Tor this time: until Tor is ready.
    pub without_tor: bool,
}

/// Whether every server of `network` is on this machine (the local test network): such traffic never goes through Tor.
pub fn local_direct(network: Network) -> bool {
    let spec = network.spec();
    let servers = [spec.servers.mail_api, spec.servers.issuer, spec.servers.relayer];
    let midnight = [spec.midnight.indexer, spec.midnight.indexer_ws, spec.midnight.node];
    servers.into_iter().flatten().map(|server| server.address).chain(midnight).all(is_loopback_url)
}

/// Whether `url` names this machine, by the same rule the core's HTTP follows ([`crate::transport::is_loopback`]:
/// literal loopback addresses only, never `localhost`), so the UI is never told "local" for traffic that goes
/// through Tor.
pub fn is_loopback_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| crate::transport::is_loopback(&url))
}

/// The bridge's address and the password of this run. The password never shows in `Debug` and is removed from every
/// log line ([`crate::redact`]).
#[derive(Clone, PartialEq, Eq)]
pub struct SocksEndpoint {
    port: u16,
    password: Arc<Zeroizing<String>>,
}

impl SocksEndpoint {
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, self.port))
    }

    /// For the sidecar, which receives it on stdin, never in its environment.
    pub fn password(&self) -> &str {
        &self.password
    }

    /// The proxy URL for an HTTP client: `socks5h` (names are resolved through Tor), the isolation key as user name.
    pub fn proxy_url(&self, key: &IsolationKey) -> String {
        format!("socks5h://{}:{}@{}", key.as_str(), self.password(), self.addr())
    }
}

impl fmt::Debug for SocksEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SocksEndpoint").field("addr", &self.addr()).field("password", &"***").finish()
    }
}

/// How a connection may go out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Through Tor, by the bridge.
    Tor(SocksEndpoint),
    /// Straight out: only while Tor is not ready, for a profile whose user chose to connect without Tor this time.
    Direct,
}

/// Tor is not ready and the user did not choose to go without it: nothing may go out. Carries where Tor is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorUnavailable(pub TorState);

impl fmt::Display for TorUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Tor is not connected")
    }
}

impl std::error::Error for TorUnavailable {}

/// Waits between failed attempts to join the Tor network: `first`, then doubling up to `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    pub first: Duration,
    pub max: Duration,
}

impl Backoff {
    pub const DEFAULT: Backoff = Backoff { first: Duration::from_secs(15), max: Duration::from_secs(10 * 60) };

    /// The wait after the failure number `failures` (0 for the first).
    pub fn delay(&self, failures: u32) -> Duration {
        self.first.saturating_mul(1u32.checked_shl(failures.min(31)).unwrap_or(u32::MAX)).min(self.max)
    }
}

/// What the supervisor, the bridge and the handle share.
struct Shared {
    state: watch::Sender<TorState>,
    /// The engine once made; the bridge only uses it while the state is ready.
    engine: Mutex<Option<Arc<dyn Engine>>>,
    /// Whether the first bootstrap finished: before it, "ready for traffic" from arti is not yet ready for us.
    bootstrapped: AtomicBool,
    /// The profiles (their text, as the transport gives it) whose user chose to connect without Tor this time. Memory
    /// only, and emptied whenever Tor becomes ready.
    without_tor: Mutex<HashSet<String>>,
    /// How many times a user chose to go without Tor: a request held by the bridge gives up when it changes.
    choices: AtomicU64,
    /// How long the bridge holds a request while Tor is not ready ([`BRIDGE_WAIT`]; shorter in tests), in ms.
    bridge_wait_ms: AtomicU64,
}

/// How long the bridge holds a request that arrives while Tor is not ready, as the core's own HTTP waits for it.
pub const BRIDGE_WAIT: Duration = Duration::from_secs(60);

impl Shared {
    fn new(state: TorState) -> Self {
        let (state, _) = watch::channel(state);
        Self {
            state,
            engine: Mutex::new(None),
            bootstrapped: false.into(),
            without_tor: Mutex::default(),
            choices: AtomicU64::new(0),
            bridge_wait_ms: AtomicU64::new(BRIDGE_WAIT.as_millis() as u64),
        }
    }

    /// The engine once Tor is ready, waiting for it up to the bridge's limit. `None` at once if Tor stops or a user
    /// chooses to go without Tor meanwhile: the bridge cannot tell which profile a SOCKS user belongs to, so every held
    /// request gives up; those of other profiles are simply asked again, and wait again.
    async fn engine_when_ready(&self) -> Option<Arc<dyn Engine>> {
        let mut states = self.state.subscribe();
        let choices = self.choices.load(Ordering::SeqCst);
        let limit = Duration::from_millis(self.bridge_wait_ms.load(Ordering::SeqCst));
        let wait = async {
            loop {
                // Marked as seen before looking, so a change right after it still wakes the wait below.
                let stopped = *states.borrow_and_update() == TorState::Stopped;
                if let Some(engine) = self.ready_engine() {
                    return Some(engine);
                }
                if stopped || self.choices.load(Ordering::SeqCst) != choices || states.changed().await.is_err() {
                    return None;
                }
            }
        };
        tokio::time::timeout(limit, wait).await.ok().flatten()
    }

    fn set(&self, state: TorState) {
        self.state.send_if_modified(|current| {
            if *current == state || *current == TorState::Stopped {
                return false;
            }
            *current = state;
            self.forget_choices_once_ready(current);
            true
        });
    }

    /// Tor is ready: every profile that chose to go without it goes through it again (and has to choose anew if Tor
    /// is lost later). Called while the new state is being sent, under its lock, so a choice cannot slip in between.
    fn forget_choices_once_ready(&self, state: &TorState) {
        if *state == TorState::Ready {
            let mut chosen = self.without_tor.lock().unwrap_or_else(|e| e.into_inner());
            if !chosen.is_empty() {
                log::info!("[tor] connected: every profile goes through Tor again");
                chosen.clear();
            }
        }
    }

    fn chose_without_tor(&self, profile: &str) -> bool {
        self.without_tor.lock().unwrap_or_else(|e| e.into_inner()).contains(profile)
    }

    /// Progress from the engine. Ignored while failed (the wait before the next attempt says more) and once stopped.
    fn progress(&self, progress: Progress) {
        let bootstrapped = self.bootstrapped.load(Ordering::SeqCst);
        let state = if bootstrapped && progress.ready {
            TorState::Ready
        } else {
            TorState::Connecting { percent: progress.percent, problem: progress.problem }
        };
        self.state.send_if_modified(|current| {
            let applies = matches!(current, TorState::Connecting { .. } | TorState::Ready);
            if !applies || *current == state {
                return false;
            }
            *current = state;
            self.forget_choices_once_ready(current);
            true
        });
    }

    fn ready_engine(&self) -> Option<Arc<dyn Engine>> {
        if *self.state.borrow() != TorState::Ready {
            return None;
        }
        self.engine.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Makes the engine, reporting its progress to the sink. Called again after a failure until it works.
type Opener = Box<dyn FnMut(ProgressSink) -> Result<Arc<dyn Engine>, String> + Send>;

/// Tor for the whole app (see the module docs).
pub struct Tor {
    shared: Arc<Shared>,
    endpoint: Option<SocksEndpoint>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Tor {
    /// Starts Tor with its state in `dir` (`<app data>/tor`) and the bridge. Must run inside the tokio runtime.
    pub async fn start(dir: PathBuf) -> Arc<Tor> {
        let opener: Opener = Box::new(move |progress| {
            make_private(&dir)?;
            Ok(Arc::new(ArtiEngine::create(&dir, progress)?) as Arc<dyn Engine>)
        });
        Self::start_with(opener, Backoff::DEFAULT).await
    }

    /// A Tor that never starts, with `error` as the reason (no app data folder, for example): nothing goes out.
    pub fn unavailable(error: &str) -> Arc<Tor> {
        log::error!("[tor] cannot start: {error}");
        let shared = Shared::new(TorState::Stopped);
        Arc::new(Tor { shared: Arc::new(shared), endpoint: None, tasks: Mutex::new(Vec::new()) })
    }

    async fn start_with(opener: Opener, backoff: Backoff) -> Arc<Tor> {
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
            Ok(listener) => listener,
            Err(e) => return Self::unavailable(&format!("local bridge: {e}")),
        };
        let port = match listener.local_addr() {
            Ok(addr) => addr.port(),
            Err(e) => return Self::unavailable(&format!("local bridge: {e}")),
        };
        let password = Zeroizing::new(hex::encode(crate::crypto::random_bytes::<16>()));
        crate::redact::register(&password);
        let shared = Arc::new(Shared::new(TorState::Connecting { percent: 0, problem: None }));
        let gate_shared = Arc::clone(&shared);
        let gate: Gate = Arc::new(move || {
            let shared = Arc::clone(&gate_shared);
            Box::pin(async move { shared.engine_when_ready().await })
        });
        let bridge = Arc::new(Bridge::new(&password, IsolationTable::default(), gate));
        let tasks = vec![
            tokio::spawn(socks::serve(listener, bridge)),
            tokio::spawn(supervise(Arc::clone(&shared), opener, backoff)),
        ];
        log::info!("[tor] starting; bridge on 127.0.0.1:{port}");
        let endpoint = SocksEndpoint { port, password: Arc::new(password) };
        Arc::new(Tor { shared, endpoint: Some(endpoint), tasks: Mutex::new(tasks) })
    }

    /// Where Tor is now.
    pub fn state(&self) -> TorState {
        self.shared.state.borrow().clone()
    }

    /// Every change of [`Self::state`] from now on, and every choice to connect a profile without Tor.
    pub fn subscribe(&self) -> watch::Receiver<TorState> {
        self.shared.state.subscribe()
    }

    /// The bridge, for the sidecar (which connects to it itself, so it gets it whatever the state: the bridge refuses
    /// everything while Tor is not ready). `None` if Tor could not start at all.
    pub fn endpoint(&self) -> Option<SocksEndpoint> {
        self.endpoint.clone()
    }

    /// What the UI is told, for the open profile: on `network` (`None`: unknown), and whether it goes without Tor by
    /// the user's choice ([`crate::transport::Transport::without_tor`]; `false` with no profile open).
    pub fn view(&self, network: Option<Network>, without_tor: bool) -> TorView {
        TorView { status: self.state(), local_direct: network.is_some_and(local_direct), without_tor }
    }

    /// How a connection of `profile` may go out now: through the bridge while Tor is ready (always, whatever was
    /// chosen), straight out only while it is not and the user chose so for this profile, otherwise not at all.
    pub fn route(&self, profile: &str) -> Result<Route, TorUnavailable> {
        match (self.state(), &self.endpoint) {
            (TorState::Ready, Some(endpoint)) => Ok(Route::Tor(endpoint.clone())),
            _ if self.shared.chose_without_tor(profile) => Ok(Route::Direct),
            (state, _) => Err(TorUnavailable(state)),
        }
    }

    /// [`Self::route`], waiting up to `limit` for Tor to be ready (or for the user to go without it).
    pub async fn wait_route(&self, profile: &str, limit: Duration) -> Result<Route, TorUnavailable> {
        let mut states = self.subscribe();
        let wait = async {
            loop {
                // Marked as seen before looking, so a change right after it still wakes the wait below.
                let stopped = *states.borrow_and_update() == TorState::Stopped;
                let route = self.route(profile);
                if route.is_ok() || stopped || states.changed().await.is_err() {
                    return route;
                }
            }
        };
        tokio::time::timeout(limit, wait).await.unwrap_or_else(|_| self.route(profile))
    }

    /// The user's explicit choice for `profile`: connect it without Tor until Tor is ready. Only this profile,
    /// and in memory only. Never called by the app on its own. Does nothing while Tor is ready (`false`): there is
    /// nothing to wait for then.
    pub fn connect_without_tor_this_time(&self, profile: &str) -> bool {
        // Under the state's lock, so Tor cannot become ready (and forget the choices) between the look and the insert.
        let mut taken = false;
        self.shared.state.send_if_modified(|state| {
            if *state == TorState::Ready {
                return false;
            }
            self.shared.without_tor.lock().unwrap_or_else(|e| e.into_inner()).insert(profile.to_owned());
            self.shared.choices.fetch_add(1, Ordering::SeqCst);
            taken = true;
            // Wakes those waiting in `wait_route`, and the UI hears of it.
            true
        });
        if taken {
            log::warn!("[tor] the user chose to connect a profile without Tor until Tor is ready");
        }
        taken
    }

    /// Whether `profile` goes without Tor by the user's choice now (only until Tor is ready).
    pub fn without_tor(&self, profile: &str) -> bool {
        self.shared.chose_without_tor(profile)
    }

    /// Tests: how long the bridge holds a request while Tor is not ready.
    #[cfg(test)]
    pub(crate) fn hold_requests_for(&self, limit: Duration) {
        self.shared.bridge_wait_ms.store(limit.as_millis() as u64, Ordering::SeqCst);
    }

    /// Stops Tor and the bridge: every open connection through it ends. Idempotent.
    pub fn shutdown(&self) {
        for task in self.tasks.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            task.abort();
        }
        self.shared.engine.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.shared.state.send_replace(TorState::Stopped);
        log::info!("[tor] stopped");
    }
}

/// Creates Tor's folder if needed and makes it private (on Windows: our DACL, also on whatever is inside).
fn make_private(dir: &Path) -> Result<(), String> {
    fsutil::ensure_private_dir(dir).map_err(|e| format!("Tor folder: {e}"))
}

/// Makes the engine and joins the Tor network, trying again after each failure with a growing wait. Ends once ready:
/// from then on the engine's progress alone moves the state between ready and connecting.
async fn supervise(shared: Arc<Shared>, mut opener: Opener, backoff: Backoff) {
    let sink_shared = Arc::clone(&shared);
    let sink: ProgressSink = Arc::new(move |progress| sink_shared.progress(progress));
    let mut failures = 0;
    let mut engine: Option<Arc<dyn Engine>> = None;
    loop {
        let percent = match &*shared.state.borrow() {
            TorState::Connecting { percent, .. } => *percent,
            _ => 0,
        };
        shared.set(TorState::Connecting { percent, problem: None });
        let attempt = match &engine {
            Some(engine) => Ok(Arc::clone(engine)),
            None => opener(Arc::clone(&sink)),
        };
        let outcome = match attempt {
            Ok(made) => {
                engine = Some(Arc::clone(&made));
                *shared.engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&made));
                made.bootstrap().await
            }
            Err(e) => Err(e),
        };
        match outcome {
            Ok(()) => {
                shared.bootstrapped.store(true, Ordering::SeqCst);
                shared.set(TorState::Ready);
                log::info!("[tor] connected");
                return;
            }
            Err(error) => {
                let wait = backoff.delay(failures);
                failures = failures.saturating_add(1);
                log::warn!("[tor] could not connect (attempt {failures}), next in {} s: {error}", wait.as_secs());
                let retry_in_secs = u32::try_from(wait.as_secs()).unwrap_or(u32::MAX);
                shared.set(TorState::Failed { error, retry_in_secs });
                tokio::time::sleep(wait).await;
            }
        }
    }
}

/// Tor for tests elsewhere in the core: the bridge is real, the Tor network is this machine.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use arti_client::IsolationToken;
    use futures::future::BoxFuture;
    use tokio::sync::Notify;

    /// Stands in for the Tor network: every connection goes to `to` on this machine, whatever host it names, and is
    /// recorded with that host, its port and its isolation token. Ready at once, or only once `release` is notified.
    pub struct LocalNetwork {
        to: SocketAddr,
        release: Option<Arc<Notify>>,
        pub connections: Mutex<Vec<(String, u16, IsolationToken)>>,
    }

    impl Engine for LocalNetwork {
        fn bootstrap(&self) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                if let Some(release) = &self.release {
                    release.notified().await;
                }
                Ok(())
            })
        }

        fn connect<'a>(
            &'a self,
            host: &'a str,
            port: u16,
            isolation: IsolationToken,
        ) -> BoxFuture<'a, Result<Box<dyn engine::TorStream>, engine::ConnectFailure>> {
            Box::pin(async move {
                self.connections.lock().unwrap().push((host.to_owned(), port, isolation));
                let stream = tokio::net::TcpStream::connect(self.to).await;
                stream.map(|s| Box::new(s) as Box<dyn engine::TorStream>).map_err(|_| engine::ConnectFailure::Refused)
            })
        }
    }

    /// A Tor over a [`LocalNetwork`] to `to`: ready before it returns, or never ready.
    pub async fn tor(to: SocketAddr, ready: bool) -> (Arc<Tor>, Arc<LocalNetwork>) {
        let release = (!ready).then(|| Arc::new(Notify::new()));
        start(to, release).await
    }

    /// A Tor over a [`LocalNetwork`] to `to` that is ready only once `release` is notified.
    pub async fn tor_released_by(to: SocketAddr, release: Arc<Notify>) -> (Arc<Tor>, Arc<LocalNetwork>) {
        start(to, Some(release)).await
    }

    async fn start(to: SocketAddr, release: Option<Arc<Notify>>) -> (Arc<Tor>, Arc<LocalNetwork>) {
        let ready = release.is_none();
        let network = Arc::new(LocalNetwork { to, release, connections: Mutex::default() });
        let engine = Arc::clone(&network);
        let opener: Opener = Box::new(move |_| Ok(Arc::clone(&engine) as Arc<dyn Engine>));
        let tor = Tor::start_with(opener, Backoff::DEFAULT).await;
        if ready {
            let mut states = tor.subscribe();
            let wait = tokio::time::timeout(Duration::from_secs(5), states.wait_for(|s| *s == TorState::Ready));
            wait.await.expect("ready in time").expect("open");
        }
        (tor, network)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use socks::tests::FakeEngine;
    use std::sync::atomic::AtomicU32;
    use tokio::sync::Notify;

    /// A CONNECT through the bridge of `tor` to `x.example:443`, as `user`: the reply code and how long it took.
    async fn connect_through(tor: &Tor, user: &str) -> (u8, Duration) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let endpoint = tor.endpoint().unwrap();
        let started = std::time::Instant::now();
        let mut socket = tokio::net::TcpStream::connect(endpoint.addr()).await.unwrap();
        let host = b"x.example";
        let mut hello = vec![5, 1, 2, 1, user.len() as u8];
        hello.extend_from_slice(user.as_bytes());
        hello.push(endpoint.password().len() as u8);
        hello.extend_from_slice(endpoint.password().as_bytes());
        hello.extend_from_slice(&[5, 1, 0, 3, host.len() as u8]);
        hello.extend_from_slice(host);
        hello.extend_from_slice(&443u16.to_be_bytes());
        socket.write_all(&hello).await.unwrap();
        let mut answers = [0u8; 6];
        socket.read_exact(&mut answers).await.unwrap();
        (answers[5], started.elapsed())
    }

    /// The bridge holds a request while Tor connects and lets it through once ready, as the core's own HTTP waits.
    #[tokio::test]
    async fn the_bridge_holds_a_request_until_tor_is_ready() {
        let release = Arc::new(Notify::new());
        let (tor, network) = testing::tor_released_by("127.0.0.1:9".parse().unwrap(), Arc::clone(&release)).await;
        let held = tokio::spawn({
            let tor = Arc::clone(&tor);
            async move { connect_through(&tor, "sidecar-user").await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!held.is_finished(), "held while Tor connects");
        assert!(network.connections.lock().unwrap().is_empty(), "nothing went out meanwhile");
        release.notify_one();
        let (code, _) = held.await.unwrap();
        // The far end (port 9) refuses, so the reply is "connection refused": what matters is that Tor was asked.
        assert_ne!(code, 1, "not refused for want of Tor");
        assert_eq!(network.connections.lock().unwrap().len(), 1, "through Tor once ready");
        tor.shutdown();
    }

    /// A held request is refused at once when a user chooses to go without Tor (that sidecar then goes directly),
    /// and after the limit if Tor never gets ready. Nothing goes out either way.
    #[tokio::test]
    async fn a_held_request_gives_up_at_the_choice_to_go_without_tor_or_at_the_limit() {
        let (tor, network) = testing::tor("127.0.0.1:9".parse().unwrap(), false).await;
        let held = tokio::spawn({
            let tor = Arc::clone(&tor);
            async move { connect_through(&tor, "sidecar-user").await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!held.is_finished());
        assert!(tor.connect_without_tor_this_time(P));
        let (code, _) = tokio::time::timeout(Duration::from_secs(2), held).await.expect("at once").unwrap();
        assert_eq!(code, 1);
        tor.hold_requests_for(Duration::from_millis(400));
        let (code, took) = connect_through(&tor, "sidecar-user").await;
        assert_eq!(code, 1);
        assert!(took >= Duration::from_millis(400) && took < Duration::from_secs(3), "{took:?}");
        assert!(network.connections.lock().unwrap().is_empty());
        tor.shutdown();
    }

    /// A fake Tor whose bootstrap fails the first `failures` times and then waits for `release` (if any) before
    /// working.
    struct ScriptedEngine {
        failures: AtomicU32,
        release: Option<Arc<Notify>>,
        inner: FakeEngine,
    }

    impl Engine for ScriptedEngine {
        fn bootstrap(&self) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                if self.failures.load(Ordering::SeqCst) > 0 {
                    self.failures.fetch_sub(1, Ordering::SeqCst);
                    return Err("no network".to_owned());
                }
                if let Some(release) = &self.release {
                    release.notified().await;
                }
                Ok(())
            })
        }

        fn connect<'a>(
            &'a self,
            host: &'a str,
            port: u16,
            isolation: arti_client::IsolationToken,
        ) -> BoxFuture<'a, Result<Box<dyn engine::TorStream>, engine::ConnectFailure>> {
            self.inner.connect(host, port, isolation)
        }
    }

    const QUICK: Backoff = Backoff { first: Duration::from_millis(20), max: Duration::from_millis(40) };
    /// A profile, as the transport names it.
    const P: &str = "profile-1";

    /// Starts a Tor over a scripted engine; also returns how many times the engine was made and its progress sink.
    async fn start(
        failures: u32,
        release: Option<Arc<Notify>>,
        open_failures: u32,
    ) -> (Arc<Tor>, Arc<AtomicU32>, Arc<Mutex<Option<ProgressSink>>>) {
        let opened = Arc::new(AtomicU32::new(0));
        let sink_slot: Arc<Mutex<Option<ProgressSink>>> = Arc::default();
        let (count, slot) = (Arc::clone(&opened), Arc::clone(&sink_slot));
        let mut left_to_fail = open_failures;
        let opener: Opener = Box::new(move |sink| {
            count.fetch_add(1, Ordering::SeqCst);
            if left_to_fail > 0 {
                left_to_fail -= 1;
                return Err("Tor folder: insecure permissions".to_owned());
            }
            *slot.lock().unwrap() = Some(sink);
            let inner = FakeEngine::default();
            let engine = ScriptedEngine { failures: failures.into(), release: release.clone(), inner };
            Ok(Arc::new(engine) as Arc<dyn Engine>)
        });
        (Tor::start_with(opener, QUICK).await, opened, sink_slot)
    }

    async fn wait_for(tor: &Tor, wanted: impl Fn(&TorState) -> bool) -> TorState {
        let mut states = tor.subscribe();
        let state = tokio::time::timeout(Duration::from_secs(5), states.wait_for(|s| wanted(s))).await;
        state.expect("in time").expect("open").clone()
    }

    #[tokio::test]
    async fn it_connects_and_then_gives_the_bridge() {
        let release = Arc::new(Notify::new());
        let (tor, opened, _) = start(0, Some(Arc::clone(&release)), 0).await;
        assert!(matches!(tor.state(), TorState::Connecting { .. }));
        assert!(matches!(tor.route(P), Err(TorUnavailable(TorState::Connecting { .. }))), "nothing goes out yet");
        release.notify_one();
        wait_for(&tor, |s| *s == TorState::Ready).await;
        let Ok(Route::Tor(endpoint)) = tor.route(P) else { panic!("{:?}", tor.route(P)) };
        assert_eq!(endpoint.addr().ip(), Ipv4Addr::LOCALHOST);
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        tor.shutdown();
    }

    #[tokio::test]
    async fn a_failure_waits_longer_each_time_and_keeps_the_engine() {
        let (tor, opened, _) = start(2, None, 0).await;
        let failed = wait_for(&tor, |s| matches!(s, TorState::Failed { .. })).await;
        assert_eq!(failed, TorState::Failed { error: "no network".into(), retry_in_secs: 0 });
        assert!(tor.route(P).is_err());
        wait_for(&tor, |s| *s == TorState::Ready).await;
        assert_eq!(opened.load(Ordering::SeqCst), 1, "the same engine tries again");
        tor.shutdown();
    }

    /// The supervisor counts its failures: each attempt waits twice as long as the one before, up to the limit (the
    /// clock is paused, so the waits are exact and take no real time).
    #[tokio::test(start_paused = true)]
    async fn the_supervisor_waits_longer_after_each_failure_up_to_the_limit() {
        struct Failing {
            left: AtomicU32,
            attempts: Arc<Mutex<Vec<tokio::time::Instant>>>,
        }
        impl Engine for Failing {
            fn bootstrap(&self) -> BoxFuture<'_, Result<(), String>> {
                self.attempts.lock().unwrap().push(tokio::time::Instant::now());
                let failed = self.left.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
                Box::pin(async move { if failed { Err("no network".to_owned()) } else { Ok(()) } })
            }
            fn connect<'a>(
                &'a self,
                _: &'a str,
                _: u16,
                _: arti_client::IsolationToken,
            ) -> BoxFuture<'a, Result<Box<dyn engine::TorStream>, engine::ConnectFailure>> {
                Box::pin(async { Err(engine::ConnectFailure::Unreachable) })
            }
        }
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let engine = Arc::new(Failing { left: 5.into(), attempts: Arc::clone(&attempts) });
        let opener: Opener = Box::new(move |_| Ok(Arc::clone(&engine) as Arc<dyn Engine>));
        let backoff = Backoff { first: Duration::from_secs(1), max: Duration::from_secs(4) };
        let tor = Tor::start_with(opener, backoff).await;
        let mut states = tor.subscribe();
        tokio::time::timeout(Duration::from_secs(60), states.wait_for(|s| *s == TorState::Ready))
            .await
            .unwrap()
            .unwrap();
        let times = attempts.lock().unwrap().clone();
        let waits: Vec<u64> = times.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 4, 4], "five failures, then it connects");
        tor.shutdown();
    }

    #[test]
    fn the_wait_doubles_up_to_its_limit() {
        let backoff = Backoff::DEFAULT;
        let secs: Vec<u64> = (0..8).map(|n| backoff.delay(n).as_secs()).collect();
        assert_eq!(secs, [15, 30, 60, 120, 240, 480, 600, 600]);
        assert_eq!(backoff.delay(u32::MAX), Duration::from_secs(600));
    }

    #[tokio::test]
    async fn an_engine_that_cannot_be_made_is_tried_again_later() {
        let (tor, opened, _) = start(0, None, 1).await;
        wait_for(&tor, |s| *s == TorState::Ready).await;
        assert_eq!(opened.load(Ordering::SeqCst), 2);
        tor.shutdown();
    }

    #[tokio::test]
    async fn progress_moves_the_percentage_and_ready_only_counts_after_the_bootstrap() {
        let release = Arc::new(Notify::new());
        let (tor, _, sink) = start(0, Some(Arc::clone(&release)), 0).await;
        let sink = loop {
            if let Some(sink) = sink.lock().unwrap().clone() {
                break sink;
            }
            tokio::task::yield_now().await;
        };
        sink(Progress { percent: 40, ready: false, problem: Some("cannot reach the guards".into()) });
        let problem = Some("cannot reach the guards".to_owned());
        assert_eq!(tor.state(), TorState::Connecting { percent: 40, problem });
        sink(Progress { percent: 100, ready: true, problem: None });
        assert_eq!(tor.state(), TorState::Connecting { percent: 100, problem: None }, "not before the bootstrap ends");
        release.notify_one();
        wait_for(&tor, |s| *s == TorState::Ready).await;
        // Lost the network later: connecting again, and nothing goes out meanwhile.
        sink(Progress { percent: 85, ready: false, problem: None });
        assert_eq!(tor.state(), TorState::Connecting { percent: 85, problem: None });
        assert!(tor.route(P).is_err());
        sink(Progress { percent: 100, ready: true, problem: None });
        assert_eq!(tor.state(), TorState::Ready);
        tor.shutdown();
        sink(Progress { percent: 100, ready: true, problem: None });
        assert_eq!(tor.state(), TorState::Stopped, "nothing moves it once stopped");
    }

    #[tokio::test]
    async fn after_shutdown_nothing_goes_out_and_the_bridge_is_gone() {
        let (tor, _, _) = start(0, None, 0).await;
        wait_for(&tor, |s| *s == TorState::Ready).await;
        let Ok(Route::Tor(endpoint)) = tor.route(P) else { panic!() };
        tor.shutdown();
        tor.shutdown();
        assert_eq!(tor.route(P), Err(TorUnavailable(TorState::Stopped)));
        // The aborted accept loop lets go of the port.
        let mut refused = false;
        for _ in 0..50 {
            if tokio::net::TcpStream::connect(endpoint.addr()).await.is_err() {
                refused = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(refused);
    }

    #[tokio::test]
    async fn waiting_for_a_route_ends_when_tor_is_ready_or_the_limit_passes() {
        let release = Arc::new(Notify::new());
        let (tor, _, _) = start(0, Some(Arc::clone(&release)), 0).await;
        let early = tor.wait_route(P, Duration::from_millis(30)).await;
        assert!(matches!(early, Err(TorUnavailable(TorState::Connecting { .. }))));
        let tor2 = Arc::clone(&tor);
        let waiting = tokio::spawn(async move { tor2.wait_route(P, Duration::from_secs(5)).await });
        release.notify_one();
        assert!(matches!(waiting.await.unwrap(), Ok(Route::Tor(_))));
        tor.shutdown();
    }

    #[tokio::test]
    async fn only_the_users_choice_lets_traffic_go_without_tor() {
        let release = Arc::new(Notify::new());
        let (tor, _, _) = start(0, Some(release), 0).await;
        let tor2 = Arc::clone(&tor);
        let waiting = tokio::spawn(async move { tor2.wait_route(P, Duration::from_secs(5)).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(tor.route(P).is_err());
        assert!(!tor.without_tor(P));
        assert!(tor.connect_without_tor_this_time(P));
        assert_eq!(tor.route(P), Ok(Route::Direct));
        assert_eq!(waiting.await.unwrap(), Ok(Route::Direct), "the wait ends with the choice");
        assert!(tor.without_tor(P));
        tor.shutdown();
    }

    /// The choice belongs to the profile it was made in: another profile keeps waiting for Tor, and nothing of it
    /// goes out meanwhile.
    #[tokio::test]
    async fn going_without_tor_is_chosen_for_one_profile_only() {
        let release = Arc::new(Notify::new());
        let (tor, _, _) = start(0, Some(release), 0).await;
        assert!(tor.connect_without_tor_this_time("profile-a"));
        assert_eq!(tor.route("profile-a"), Ok(Route::Direct));
        assert!(matches!(tor.route("profile-b"), Err(TorUnavailable(TorState::Connecting { .. }))));
        assert!(tor.wait_route("profile-b", Duration::from_millis(30)).await.is_err(), "B still waits for Tor");
        assert_eq!((tor.without_tor("profile-a"), tor.without_tor("profile-b")), (true, false));
        tor.shutdown();
    }

    /// As soon as Tor is ready, the profile that chose to go without it goes through Tor again, its choice forgotten;
    /// if Tor is lost later, nothing goes out until the user chooses again. While Tor is ready there is nothing to
    /// choose.
    #[tokio::test]
    async fn once_tor_is_ready_the_choice_is_forgotten_and_traffic_goes_through_tor_again() {
        let release = Arc::new(Notify::new());
        let (tor, _, sink) = start(0, Some(Arc::clone(&release)), 0).await;
        let mut states = tor.subscribe();
        states.borrow_and_update();
        assert!(tor.connect_without_tor_this_time(P));
        tokio::time::timeout(Duration::from_secs(5), states.changed()).await.unwrap().unwrap();
        assert!(tor.without_tor(P), "the change woke the state watchers (the UI)");
        assert_eq!(tor.route(P), Ok(Route::Direct));
        release.notify_one();
        wait_for(&tor, |s| *s == TorState::Ready).await;
        assert!(matches!(tor.route(P), Ok(Route::Tor(_))), "through Tor again");
        assert!(!tor.without_tor(P), "the choice is gone");
        assert!(!tor.connect_without_tor_this_time(P), "Tor is ready: nothing to choose");
        assert!(matches!(tor.route(P), Ok(Route::Tor(_))));
        // Tor lost for a while: the old choice does not come back.
        let sink = sink.lock().unwrap().clone().unwrap();
        sink(Progress { percent: 85, ready: false, problem: None });
        assert!(tor.route(P).is_err(), "nothing goes out until the user chooses again");
        assert!(tor.connect_without_tor_this_time(P));
        assert_eq!(tor.route(P), Ok(Route::Direct));
        sink(Progress { percent: 100, ready: true, problem: None });
        assert!(matches!(tor.route(P), Ok(Route::Tor(_))));
        assert!(!tor.without_tor(P));
        tor.shutdown();
    }

    /// The choice lives in memory only: a new start of the app (a new Tor) knows nothing of it.
    #[tokio::test]
    async fn a_restart_forgets_the_choice() {
        let (tor, _, _) = start(0, Some(Arc::new(Notify::new())), 0).await;
        assert!(tor.connect_without_tor_this_time(P));
        tor.shutdown();
        let (again, _, _) = start(0, Some(Arc::new(Notify::new())), 0).await;
        assert!(!again.without_tor(P));
        assert!(matches!(again.route(P), Err(TorUnavailable(TorState::Connecting { .. }))));
        again.shutdown();
    }

    #[tokio::test]
    async fn the_password_never_shows_and_the_proxy_url_carries_the_key() {
        let (tor, _, _) = start(0, None, 0).await;
        let endpoint = tor.endpoint.clone().unwrap();
        assert_eq!(endpoint.password().len(), 32);
        assert!(!format!("{endpoint:?}").contains(endpoint.password()));
        assert!(!format!("{:?}", tor.route(P)).contains(endpoint.password()));
        let line = format!("proxy {}", endpoint.password());
        assert!(!crate::redact::redact(&line).contains(endpoint.password()), "removed from logs");
        let key = IsolationKey::fresh();
        let url = endpoint.proxy_url(&key);
        let port = endpoint.addr().port();
        assert_eq!(url, format!("socks5h://{}:{}@127.0.0.1:{port}", key.as_str(), endpoint.password()));
        let parsed = url::Url::parse(&url).unwrap();
        assert_eq!((parsed.username(), parsed.password()), (key.as_str(), Some(endpoint.password())));
        tor.shutdown();
    }

    /// The real thing, by hand only (it joins the Tor network): `cargo test real_tor -- --ignored --nocapture`.
    /// Starts arti in a temporary folder, waits until it is ready and opens one connection through the bridge.
    #[tokio::test]
    #[ignore = "joins the real Tor network"]
    async fn real_tor_starts_and_the_bridge_reaches_the_internet() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let tor = Tor::start(dir.path().join(TOR_DIR)).await;
        let mut states = tor.subscribe();
        let ready = tokio::time::timeout(Duration::from_secs(180), async {
            loop {
                let state = states.borrow_and_update().clone();
                println!("[{:6.2}s] {state:?}", started.elapsed().as_secs_f32());
                if state == TorState::Ready {
                    return;
                }
                states.changed().await.unwrap();
            }
        });
        ready.await.expect("ready in time");
        let Ok(Route::Tor(endpoint)) = tor.route(P) else { panic!() };
        let mut socket = tokio::net::TcpStream::connect(endpoint.addr()).await.unwrap();
        let user = IsolationKey::fresh();
        let host = "check.torproject.org";
        let mut hello = vec![5, 1, 2, 1, user.as_str().len() as u8];
        hello.extend_from_slice(user.as_str().as_bytes());
        hello.push(endpoint.password().len() as u8);
        hello.extend_from_slice(endpoint.password().as_bytes());
        hello.extend_from_slice(&[5, 1, 0, 3, host.len() as u8]);
        hello.extend_from_slice(host.as_bytes());
        hello.extend_from_slice(&443u16.to_be_bytes());
        socket.write_all(&hello).await.unwrap();
        let mut answers = [0u8; 14];
        socket.read_exact(&mut answers).await.unwrap();
        println!("[{:6.2}s] bridge answered {answers:?}", started.elapsed().as_secs_f32());
        assert_eq!(&answers[..6], &[5, 2, 1, 0, 5, 0], "connected through Tor");
        tor.shutdown();
    }

    #[test]
    fn a_tor_that_cannot_start_lets_nothing_out() {
        let tor = Tor::unavailable("no app data folder");
        assert_eq!(tor.state(), TorState::Stopped);
        assert_eq!(tor.route(P), Err(TorUnavailable(TorState::Stopped)));
    }

    #[test]
    fn only_the_local_network_says_its_traffic_skips_tor() {
        assert!(local_direct(Network::Undeployed));
        assert!(!local_direct(Network::Preprod));
        assert!(is_loopback_url("http://127.0.0.1:8787"));
        assert!(is_loopback_url("ws://127.0.0.1:9944"));
        assert!(!is_loopback_url("ws://localhost:9944"), "a name the OS resolves: not this machine for sure");
        assert!(is_loopback_url("http://[::1]:1"));
        assert!(!is_loopback_url("https://correo.pruebas.nightmail-test.com"));
        assert!(!is_loopback_url("http://abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzab.onion"));
        assert!(!is_loopback_url("not a url"));
    }

    #[test]
    fn the_view_serializes_as_the_ui_reads_it() {
        let view = TorView {
            status: TorState::Failed { error: "x".into(), retry_in_secs: 15 },
            local_direct: true,
            without_tor: false,
        };
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "status": { "state": "failed", "error": "x", "retryInSecs": 15 },
                "localDirect": true,
                "withoutTor": false,
            })
        );
        let connecting = serde_json::to_value(TorState::Connecting { percent: 5, problem: None }).unwrap();
        assert_eq!(connecting, serde_json::json!({ "state": "connecting", "percent": 5, "problem": null }));
    }
}
