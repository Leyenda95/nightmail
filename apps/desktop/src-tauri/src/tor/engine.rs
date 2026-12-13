//! The Tor engine behind the bridge: arti in production ([`ArtiEngine`]), a fake in tests.
//!
//! Only what the rest of the module needs: bootstrap (with its progress), and one connection to a host name and port
//! on the circuits of an isolation token.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arti_client::config::{Reconfigure, TorClientConfig, TorClientConfigBuilder};
use arti_client::status::{BlockageKind, BootstrapStatus};
use arti_client::{BootstrapBehavior, ErrorKind, HasKind, IsolationToken, StreamPrefs, TorClient};
use futures::StreamExt;
use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::JoinHandle;
use tor_rtcompat::PreferredRuntime;

/// A connection through Tor: what the bridge copies the local socket to and from.
pub trait TorStream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> TorStream for T {}

/// How far the engine is in joining the Tor network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// 0-100.
    pub percent: u8,
    /// Whether it can carry traffic right now.
    pub ready: bool,
    /// Why it seems stuck, when it says so (best effort, in arti's words).
    pub problem: Option<String>,
}

/// Where the engine reports its progress.
pub type ProgressSink = Arc<dyn Fn(Progress) + Send + Sync>;

/// Why a connection through Tor failed, as far as the bridge tells its caller (a SOCKS5 reply code).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectFailure {
    /// The destination refused the connection.
    Refused,
    /// The destination's name does not exist or could not be resolved (by the exit, never here).
    NotFound,
    /// No answer in time from the exit or the destination.
    TimedOut,
    /// Tor itself got nowhere: no circuit could be built, or our relays could not be reached or did not answer in
    /// time. It says nothing about the destination: what a machine without network sees (`super::reach`).
    NoNetwork,
    /// Anything else: the destination or the Tor network could not be reached.
    Unreachable,
}

/// The Tor client, as the bridge and the supervisor use it.
pub trait Engine: Send + Sync + 'static {
    /// Joins the Tor network. May take long; progress goes to the sink given when the engine was made.
    fn bootstrap(&self) -> BoxFuture<'_, Result<(), String>>;

    /// A connection to `host:port` through Tor, on circuits only shared with the same `isolation`. The name is resolved
    /// by the exit relay (or is an onion address), never on this machine.
    fn connect<'a>(
        &'a self,
        host: &'a str,
        port: u16,
        isolation: IsolationToken,
    ) -> BoxFuture<'a, Result<Box<dyn TorStream>, ConnectFailure>>;

    /// Reads its configuration again (the bridges, [`super::bridges`]) and applies it to the running client, all or
    /// nothing. `Err`: nothing changed, the new settings apply the next time the app opens.
    fn reconfigure(&self) -> Result<(), String> {
        Ok(())
    }
}

/// The consensus parameter for the lowest circuit build timeout arti may learn, and our value for it (ms).
///
/// arti waits for each step of an onion connection (the introduction, the rendezvous) for a time scaled from the
/// circuit build timeout it learns. On a fast line it learns about 330 ms (the network's floor is 10 ms), which gives
/// the introduction point about 0.2 s to answer: on preprod most onion openings failed after about 2 s for that
/// alone, while the service had no trouble. 3 s leaves about 2 s for that answer and about 10 s for the service to
/// reach our rendezvous point, still far inside our own deadline (`crate::deadlines::TOR_CONNECT`). It only makes
/// arti more patient with a slow circuit; nothing on the network sees it.
const CBT_MIN_TIMEOUT_PARAM: &str = "cbtmintimeout";
pub(super) const CBT_MIN_TIMEOUT_MS: i32 = 3000;

/// arti inside the process, with its state in `<dir>/state` and its directory cache in `<dir>/cache`.
pub struct ArtiEngine {
    client: Arc<TorClient<PreferredRuntime>>,
    events: JoinHandle<()>,
    dir: PathBuf,
}

/// arti's configuration: our state and cache folders, the patience of [`CBT_MIN_TIMEOUT_MS`], and the user's bridges
/// (`<dir>/bridges.v1`, with the transport programs next to the app).
fn config_for(dir: &Path) -> Result<TorClientConfig, String> {
    let mut builder = TorClientConfigBuilder::from_directories(dir.join("state"), dir.join("cache"));
    builder.override_net_params().insert(CBT_MIN_TIMEOUT_PARAM.to_owned(), CBT_MIN_TIMEOUT_MS);
    super::bridges::configure(&mut builder, &super::bridges::load(dir), super::bridges::pt_dir().as_deref())?;
    builder.build().map_err(|e| format!("Tor configuration: {e}"))
}

impl ArtiEngine {
    /// Makes the client without joining the network yet (`bootstrap` does). Must run inside the tokio runtime.
    pub fn create(dir: &Path, progress: ProgressSink) -> Result<Self, String> {
        let config = config_for(dir)?;
        // Manual: nothing connects to the network before the supervisor says so (and never by itself on a request).
        let client = TorClient::builder()
            .config(config)
            .bootstrap_behavior(BootstrapBehavior::Manual)
            .create_unbootstrapped()
            .map_err(|e| format!("Tor client: {e}"))?;
        let mut statuses = client.bootstrap_events();
        let events = tokio::spawn(async move {
            while let Some(status) = statuses.next().await {
                progress(progress_of(&status));
            }
        });
        Ok(Self { client, events, dir: dir.to_owned() })
    }
}

impl Drop for ArtiEngine {
    fn drop(&mut self) {
        self.events.abort();
    }
}

/// arti's bootstrap status in our terms. "Waiting to be told to bootstrap" is not a problem: the supervisor tells it
/// right after making the client.
fn progress_of(status: &BootstrapStatus) -> Progress {
    let percent = (status.as_frac() * 100.0).round().clamp(0.0, 100.0) as u8;
    let problem = status.blocked().filter(|b| !matches!(b.kind(), BlockageKind::Disabled)).map(|b| b.to_string());
    Progress { percent, ready: status.ready_for_traffic(), problem }
}

impl Engine for ArtiEngine {
    fn bootstrap(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { self.client.bootstrap().await.map_err(|e| e.to_string()) })
    }

    fn connect<'a>(
        &'a self,
        host: &'a str,
        port: u16,
        isolation: IsolationToken,
    ) -> BoxFuture<'a, Result<Box<dyn TorStream>, ConnectFailure>> {
        Box::pin(async move {
            let mut prefs = StreamPrefs::new();
            prefs.set_isolation(isolation);
            match self.client.connect_with_prefs((host, port), &prefs).await {
                Ok(stream) => Ok(Box::new(stream) as Box<dyn TorStream>),
                Err(e) => {
                    log::warn!("[tor] connection failed: {:?}", e.kind());
                    Err(failure_of(e.kind(), is_onion(host)))
                }
            }
        })
    }

    fn reconfigure(&self) -> Result<(), String> {
        let config = config_for(&self.dir)?;
        self.client.reconfigure(&config, Reconfigure::AllOrNothing).map_err(|e| format!("Tor reconfiguration: {e}"))
    }
}

/// Whether `host` is an onion service.
pub(super) fn is_onion(host: &str) -> bool {
    host.to_ascii_lowercase().trim_end_matches('.').ends_with(".onion")
}

/// arti's error kind for a connection to a clearnet host or to an onion service (`onion`).
fn failure_of(kind: ErrorKind, onion: bool) -> ConnectFailure {
    match kind {
        ErrorKind::RemoteConnectionRefused => ConnectFailure::Refused,
        ErrorKind::RemoteHostNotFound | ErrorKind::RemoteHostResolutionFailed => ConnectFailure::NotFound,
        ErrorKind::RemoteNetworkTimeout | ErrorKind::ExitTimeout => ConnectFailure::TimedOut,
        // Our side of Tor, whatever the destination: no way to the guards, or a directory out of date.
        ErrorKind::LocalNetworkError | ErrorKind::TorAccessFailed | ErrorKind::DirectoryExpired => {
            ConnectFailure::NoNetwork
        }
        // The relays of a new circuit. For an onion service the same kinds also come from the service itself (its
        // introduction points or directories down or slow), so only a clearnet host says the network is gone.
        ErrorKind::TorNetworkTimeout
        | ErrorKind::CircuitCollapse
        | ErrorKind::TransientFailure
        | ErrorKind::TorDirectoryError
        | ErrorKind::TorDirectoryUnusable
            if !onion =>
        {
            ConnectFailure::NoNetwork
        }
        ErrorKind::TorNetworkTimeout => ConnectFailure::TimedOut,
        _ => ConnectFailure::Unreachable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arti_errors_become_the_bridge_failures() {
        for onion in [false, true] {
            assert_eq!(failure_of(ErrorKind::RemoteConnectionRefused, onion), ConnectFailure::Refused);
            assert_eq!(failure_of(ErrorKind::RemoteHostNotFound, onion), ConnectFailure::NotFound);
            assert_eq!(failure_of(ErrorKind::RemoteHostResolutionFailed, onion), ConnectFailure::NotFound);
            assert_eq!(failure_of(ErrorKind::ExitTimeout, onion), ConnectFailure::TimedOut);
            assert_eq!(failure_of(ErrorKind::RemoteNetworkTimeout, onion), ConnectFailure::TimedOut);
            assert_eq!(failure_of(ErrorKind::LocalNetworkError, onion), ConnectFailure::NoNetwork);
            assert_eq!(failure_of(ErrorKind::TorAccessFailed, onion), ConnectFailure::NoNetwork);
            assert_eq!(failure_of(ErrorKind::DirectoryExpired, onion), ConnectFailure::NoNetwork);
            assert_eq!(failure_of(ErrorKind::OnionServiceNotRunning, onion), ConnectFailure::Unreachable);
            assert_eq!(failure_of(ErrorKind::BootstrapRequired, onion), ConnectFailure::Unreachable);
        }
    }

    /// A circuit that times out says the network is gone on the clearnet. For an onion service it may be the service
    /// (down, or its introduction points slow): it does not count as no internet there.
    #[test]
    fn circuit_failures_say_no_network_only_on_the_clearnet() {
        for kind in [
            ErrorKind::TorNetworkTimeout,
            ErrorKind::CircuitCollapse,
            ErrorKind::TransientFailure,
            ErrorKind::TorDirectoryError,
            ErrorKind::TorDirectoryUnusable,
        ] {
            assert_eq!(failure_of(kind, false), ConnectFailure::NoNetwork, "{kind:?}");
            assert_ne!(failure_of(kind, true), ConnectFailure::NoNetwork, "{kind:?}");
        }
        assert_eq!(failure_of(ErrorKind::TorNetworkTimeout, true), ConnectFailure::TimedOut);
        assert!(is_onion("abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzab.ONION."));
        assert!(!is_onion("correo.pruebas.nightmail-test.com"));
        assert!(!is_onion("onion.example"));
    }
}
