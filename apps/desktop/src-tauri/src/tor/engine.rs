//! The Tor engine behind the bridge: arti in production ([`ArtiEngine`]), a fake in tests.
//!
//! Only what the rest of the module needs: bootstrap (with its progress), and one connection to a host name and port
//! on the circuits of an isolation token.

use std::path::Path;
use std::sync::Arc;

use arti_client::config::TorClientConfigBuilder;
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
    /// No answer in time.
    TimedOut,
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
}

/// arti inside the process, with its state in `<dir>/state` and its directory cache in `<dir>/cache`.
pub struct ArtiEngine {
    client: Arc<TorClient<PreferredRuntime>>,
    events: JoinHandle<()>,
}

impl ArtiEngine {
    /// Makes the client without joining the network yet (`bootstrap` does). Must run inside the tokio runtime.
    pub fn create(dir: &Path, progress: ProgressSink) -> Result<Self, String> {
        let config = TorClientConfigBuilder::from_directories(dir.join("state"), dir.join("cache"))
            .build()
            .map_err(|e| format!("Tor configuration: {e}"))?;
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
        Ok(Self { client, events })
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
                    Err(failure_of(e.kind()))
                }
            }
        })
    }
}

fn failure_of(kind: ErrorKind) -> ConnectFailure {
    match kind {
        ErrorKind::RemoteConnectionRefused => ConnectFailure::Refused,
        ErrorKind::RemoteHostNotFound | ErrorKind::RemoteHostResolutionFailed => ConnectFailure::NotFound,
        ErrorKind::RemoteNetworkTimeout | ErrorKind::TorNetworkTimeout | ErrorKind::ExitTimeout => {
            ConnectFailure::TimedOut
        }
        _ => ConnectFailure::Unreachable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arti_errors_become_the_bridge_failures() {
        assert_eq!(failure_of(ErrorKind::RemoteConnectionRefused), ConnectFailure::Refused);
        assert_eq!(failure_of(ErrorKind::RemoteHostNotFound), ConnectFailure::NotFound);
        assert_eq!(failure_of(ErrorKind::RemoteHostResolutionFailed), ConnectFailure::NotFound);
        assert_eq!(failure_of(ErrorKind::ExitTimeout), ConnectFailure::TimedOut);
        assert_eq!(failure_of(ErrorKind::TorNetworkTimeout), ConnectFailure::TimedOut);
        assert_eq!(failure_of(ErrorKind::BootstrapRequired), ConnectFailure::Unreachable);
    }
}
