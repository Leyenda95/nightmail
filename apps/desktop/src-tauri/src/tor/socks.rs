//! The local SOCKS5 bridge into Tor: what the core's HTTP client and the sidecar connect through.
//!
//! Listens on 127.0.0.1 only, on a port the system picks at startup. Accepts exactly one shape of request
//! (RFC 1928 and RFC 1929):
//! - user name and password authentication only. The password is drawn at random for each run of the app, so no other
//!   program on this machine can use the bridge; the user name is the isolation key ([`super::IsolationKey`]), turned
//!   into an arti isolation token by the [`IsolationTable`].
//! - CONNECT to a host name only. An IP address is refused: it would mean the caller resolved the name itself, on this
//!   machine and outside Tor (a DNS leak). The name is resolved by the exit relay, or is an onion address.
//! - only once Tor is ready ([`Gate`]): a request that arrives before is held until then (up to a limit) or refused,
//!   and nothing leaves the machine meanwhile.
//!
//! The negotiation must finish within [`HANDSHAKE_LIMIT`], at most [`MAX_NEGOTIATING`] connections may be negotiating
//! at once and at most [`MAX_CONNECTIONS`] run at once, and a connection that carries nothing either way for
//! [`IDLE_LIMIT`] is closed: a stuck or hostile local client cannot pile up tasks. Neither the password nor the user
//! name is ever logged.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use zeroize::Zeroizing;

use super::engine::{ConnectFailure, Engine, is_onion};
use super::isolation::IsolationTable;

/// Longest the greeting, authentication and request may take together.
pub const HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);
/// Most connections served at once; further ones wait to be accepted.
pub const MAX_CONNECTIONS: usize = 512;
/// Most connections still negotiating (not yet authenticated) at once; further ones wait to be accepted. Our own
/// clients authenticate at once, so only a stuck or hostile local program ever fills it.
pub const MAX_NEGOTIATING: usize = 64;
/// A connection that carries no byte in either direction for this long is closed. Longer than any request the core
/// waits for (`deadlines::TOR_TOTAL`) and than the gaps of a live subscription; arti closes idle circuits after 9-22
/// minutes anyway.
pub const IDLE_LIMIT: Duration = Duration::from_secs(10 * 60);

const VERSION: u8 = 5;
const AUTH_VERSION: u8 = 1;
const METHOD_PASSWORD: u8 = 2;
const NO_METHOD: u8 = 0xff;
const CMD_CONNECT: u8 = 1;
const ATYP_IPV4: u8 = 1;
const ATYP_DOMAIN: u8 = 3;
const ATYP_IPV6: u8 = 4;

/// SOCKS5 reply codes (RFC 1928 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Reply {
    Succeeded = 0,
    GeneralFailure = 1,
    NetworkUnreachable = 3,
    HostUnreachable = 4,
    ConnectionRefused = 5,
    TtlExpired = 6,
    CommandNotSupported = 7,
    AddressTypeNotSupported = 8,
}

impl From<ConnectFailure> for Reply {
    fn from(failure: ConnectFailure) -> Self {
        match failure {
            ConnectFailure::Refused => Reply::ConnectionRefused,
            ConnectFailure::NotFound | ConnectFailure::Unreachable => Reply::HostUnreachable,
            ConnectFailure::TimedOut => Reply::TtlExpired,
            ConnectFailure::NoNetwork => Reply::NetworkUnreachable,
        }
    }
}

/// The engine to connect through once Tor is ready (it may wait for it); `None`: the request is refused.
pub type Gate = Arc<dyn Fn() -> BoxFuture<'static, Option<Arc<dyn Engine>>> + Send + Sync>;

/// What the bridge needs to serve a connection.
pub struct Bridge {
    password: Zeroizing<Vec<u8>>,
    table: Mutex<IsolationTable>,
    gate: Gate,
    max_negotiating: usize,
    idle_limit: Duration,
}

impl Bridge {
    pub fn new(password: &str, table: IsolationTable, gate: Gate) -> Self {
        Self {
            password: Zeroizing::new(password.as_bytes().to_vec()),
            table: Mutex::new(table),
            gate,
            max_negotiating: MAX_NEGOTIATING,
            idle_limit: IDLE_LIMIT,
        }
    }

    /// Smaller limits, so tests do not need dozens of sockets or minutes.
    #[cfg(test)]
    fn with_limits(mut self, max_negotiating: usize, idle_limit: Duration) -> Self {
        (self.max_negotiating, self.idle_limit) = (max_negotiating, idle_limit);
        self
    }
}

/// Serves `listener` until the task running it is aborted: aborting it also ends every connection it serves (they
/// live in its [`JoinSet`]).
pub async fn serve(listener: TcpListener, bridge: Arc<Bridge>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let negotiating = Arc::new(Semaphore::new(bridge.max_negotiating));
    let mut connections = JoinSet::new();
    loop {
        let Ok(slot) = Arc::clone(&slots).acquire_owned().await else { return };
        // Reaping goes on meanwhile: a negotiation that ends gives its permit back without needing the accept below.
        let pending = loop {
            tokio::select! {
                permit = Arc::clone(&negotiating).acquire_owned() => break permit,
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
            }
        };
        let Ok(pending) = pending else { return };
        let accepted = loop {
            tokio::select! {
                accepted = listener.accept() => break accepted,
                // Reap the connections that ended, so the set does not grow.
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
            }
        };
        match accepted {
            Ok((socket, _)) => {
                let bridge = Arc::clone(&bridge);
                connections.spawn(async move {
                    let _slot = slot;
                    let _ = serve_one(socket, &bridge, pending).await;
                });
            }
            Err(e) => {
                // Out of descriptors and the like: wait a little instead of spinning.
                log::warn!("[tor] bridge accept: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

/// One connection: negotiation (holding `pending`, one of the [`MAX_NEGOTIATING`] permits, until it ends), then the
/// copy in both directions until either side closes or nothing moves for the idle limit.
pub async fn serve_one<S: AsyncRead + AsyncWrite + Unpin>(
    mut socket: S,
    bridge: &Bridge,
    pending: OwnedSemaphorePermit,
) -> io::Result<()> {
    let target = tokio::time::timeout(HANDSHAKE_LIMIT, negotiate(&mut socket, bridge)).await;
    drop(pending);
    let target = target.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let Some(Target { host, port, user }) = target else { return Ok(()) };
    let Some(engine) = (bridge.gate)().await else {
        return reply(&mut socket, Reply::GeneralFailure).await;
    };
    let table = || bridge.table.lock().unwrap_or_else(|e| e.into_inner());
    let mut isolation = table().token(&user, Instant::now());
    let first = Instant::now();
    let mut attempt = 1;
    let opened = loop {
        let started = Instant::now();
        let opened = engine.connect(&host, port, isolation).await;
        let took = started.elapsed();
        log_opening(&host, took, opened.is_ok());
        match opened {
            Err(ConnectFailure::TimedOut) if !is_onion(&host) => {
                // The exit of this key's circuit did not answer: this key goes on a new circuit from now on.
                isolation = table().renew(&user, Instant::now());
                if attempt >= CLEARNET_ATTEMPTS {
                    break Err(ConnectFailure::TimedOut);
                }
                log::info!("[tor] clearnet connection tried again on a new circuit");
                attempt += 1;
            }
            Err(failure) if retry_opening(&host, failure, took, first.elapsed(), attempt) => {
                tokio::time::sleep(ONION_RETRY_PAUSE).await;
                attempt += 1;
            }
            opened => break opened,
        }
    };
    // An onion service that ended in a timeout: this key's next connection goes on a new circuit too (and so arti looks
    // the service up again). Otherwise a key kept alive by regular use (the health check every 30 s) stays on what it
    // knew of the service before it restarted, and times out until the app is closed, while new keys reach it.
    if is_onion(&host) && matches!(opened, Err(ConnectFailure::TimedOut)) {
        table().renew(&user, Instant::now());
    }
    match opened {
        Ok(mut tor) => {
            reply(&mut socket, Reply::Succeeded).await?;
            copy_until_idle(&mut socket, &mut tor, bridge.idle_limit).await;
            Ok(())
        }
        Err(failure) => reply(&mut socket, failure.into()).await,
    }
}

/// Most tries of one clearnet opening (the first one included). A clearnet timeout comes from the exit of the circuit
/// (`RemoteNetworkTimeout`, arti's 10 s): a machine without network sees other kinds (`ConnectFailure::NoNetwork`).
/// arti keeps using that circuit for the same isolation, so the sidecar's fixed keys (one per kind of traffic) would
/// hit the same dead exit on every retry for up to the table's expiry: each timeout moves the key to a new circuit,
/// and the first one is tried again there at once.
const CLEARNET_ATTEMPTS: u32 = 2;

/// Most tries of one onion opening (the first one included).
const ONION_ATTEMPTS: u32 = 4;
/// A timed out onion opening is tried again only if it failed faster than this. arti cuts an onion opening by itself
/// on timeouts scaled from the circuit build timeout it learns (`super::engine::CBT_MIN_TIMEOUT_MS` keeps them from
/// getting tiny): about 2 s for the introduction, about 10 s for the service to reach our rendezvous point. Both are
/// well before ours (`crate::deadlines::TOR_CONNECT`), and the next try on fresh circuits nearly always opens. A
/// failure slower than this is a real one: its caller hears it at once.
const ONION_FAST_FAILURE: Duration = Duration::from_secs(15);
/// No new try once this long has gone by since the first one (up to 4 tries of about 10 s), far inside `TOR_CONNECT`.
const ONION_RETRY_WINDOW: Duration = Duration::from_secs(40);
/// Pause before the next try.
const ONION_RETRY_PAUSE: Duration = Duration::from_millis(500);

/// Whether a failed opening (try number `attempt`, which took `took`, `since_first` after the first try began) is tried
/// again: only an onion service that timed out fast (a clearnet timeout has its own rule, [`CLEARNET_ATTEMPTS`]). The
/// other failures are answers, or our own network gone (`ConnectFailure::NoNetwork`).
fn retry_opening(host: &str, failure: ConnectFailure, took: Duration, since_first: Duration, attempt: u32) -> bool {
    is_onion(host)
        && failure == ConnectFailure::TimedOut
        && took < ONION_FAST_FAILURE
        && since_first < ONION_RETRY_WINDOW
        && attempt < ONION_ATTEMPTS
}

/// Openings at least this slow are logged (with every failure): what the deadlines through Tor must allow for
/// (`crate::deadlines`), measured on real use. The fast ones (a circuit already built) are not, to keep the log short.
const SLOW_OPENING: Duration = Duration::from_secs(2);

/// One log line for a slow or failed opening: how long Tor took and whether it was an onion service (its proof of work
/// falls inside), never the host, the port or the isolation.
fn log_opening(host: &str, took: Duration, ok: bool) {
    let kind = if is_onion(host) { "onion" } else { "clearnet" };
    let ms = took.as_millis();
    if !ok {
        log::warn!("[tor] {kind} connection failed after {ms} ms");
    } else if took >= SLOW_OPENING {
        log::info!("[tor] {kind} connection opened in {ms} ms");
    }
}

/// Copies both ways until either side closes (or resets: nothing to do about it) or no byte moves for `idle`.
async fn copy_until_idle<A, B>(a: &mut A, b: &mut B, idle: Duration)
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let last = Mutex::new(tokio::time::Instant::now());
    let (mut a, mut b) = (Watched { inner: a, last: &last }, Watched { inner: b, last: &last });
    let copy = tokio::io::copy_bidirectional(&mut a, &mut b);
    tokio::pin!(copy);
    loop {
        let deadline = *last.lock().unwrap_or_else(|e| e.into_inner()) + idle;
        tokio::select! {
            _ = &mut copy => return,
            () = tokio::time::sleep_until(deadline) => {
                if *last.lock().unwrap_or_else(|e| e.into_inner()) + idle <= tokio::time::Instant::now() {
                    return;
                }
            }
        }
    }
}

/// A stream that notes in `last` when it last received bytes (whatever is written was received on the other side).
struct Watched<'a, S> {
    inner: &'a mut S,
    last: &'a Mutex<tokio::time::Instant>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Watched<'_, S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut *self.inner).poll_read(cx, buf);
        if matches!(polled, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            *self.last.lock().unwrap_or_else(|e| e.into_inner()) = tokio::time::Instant::now();
        }
        polled
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Watched<'_, S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_shutdown(cx)
    }
}

/// What a well-formed request asks for.
struct Target {
    host: String,
    port: u16,
    user: Vec<u8>,
}

/// Greeting, authentication and request. `None`: the request was refused and the refusal already sent.
async fn negotiate<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut S, bridge: &Bridge) -> io::Result<Option<Target>> {
    // Greeting: version and the methods offered. Only user name and password is accepted.
    let [version, count] = read_array(socket).await?;
    if version != VERSION {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let methods = read_vec(socket, count as usize).await?;
    if !methods.contains(&METHOD_PASSWORD) {
        socket.write_all(&[VERSION, NO_METHOD]).await?;
        return Ok(None);
    }
    socket.write_all(&[VERSION, METHOD_PASSWORD]).await?;

    // Authentication (RFC 1929): a user name of 1-255 bytes and the password of this run.
    let [auth_version, user_len] = read_array(socket).await?;
    let user = read_vec(socket, user_len as usize).await?;
    let [pass_len] = read_array(socket).await?;
    let pass = Zeroizing::new(read_vec(socket, pass_len as usize).await?);
    if auth_version != AUTH_VERSION || user.is_empty() || !same_secret(&pass, &bridge.password) {
        socket.write_all(&[AUTH_VERSION, 1]).await?;
        return Ok(None);
    }
    socket.write_all(&[AUTH_VERSION, 0]).await?;

    // Request: CONNECT to a host name.
    let [version, command, _reserved, address_type] = read_array(socket).await?;
    if version != VERSION {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let host = match address_type {
        ATYP_DOMAIN => {
            let [len] = read_array(socket).await?;
            String::from_utf8(read_vec(socket, len as usize).await?).ok().filter(|host| !host.is_empty())
        }
        // Read to the end so the refusal is a proper reply, not a cut connection.
        ATYP_IPV4 => read_vec(socket, 4).await.map(|_| None)?,
        ATYP_IPV6 => read_vec(socket, 16).await.map(|_| None)?,
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    let port = u16::from_be_bytes(read_array(socket).await?);
    if command != CMD_CONNECT {
        reply(socket, Reply::CommandNotSupported).await?;
        return Ok(None);
    }
    let Some(host) = host else {
        reply(socket, Reply::AddressTypeNotSupported).await?;
        return Ok(None);
    };
    Ok(Some(Target { host, port, user }))
}

/// A reply with an empty bound address (0.0.0.0:0): callers never need it.
async fn reply<S: AsyncWrite + Unpin>(socket: &mut S, code: Reply) -> io::Result<()> {
    socket.write_all(&[VERSION, code as u8, 0, ATYP_IPV4, 0, 0, 0, 0, 0, 0]).await?;
    socket.flush().await
}

async fn read_array<S: AsyncRead + Unpin, const N: usize>(socket: &mut S) -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    socket.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn read_vec<S: AsyncRead + Unpin>(socket: &mut S, len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    socket.read_exact(&mut bytes).await?;
    Ok(bytes)
}

/// Compares two secrets in a time that does not depend on where they differ.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tor::engine::TorStream;
    use arti_client::IsolationToken;
    use futures::future::BoxFuture;
    use tokio::io::DuplexStream;
    use tokio::net::TcpStream;

    /// A fake Tor: records each connection (host, port, isolation token) and answers with the other end of an in-memory
    /// pipe that echoes back what it receives, or with the failure it was told to give.
    #[derive(Default)]
    pub struct FakeEngine {
        pub connections: Mutex<Vec<(String, u16, IsolationToken)>>,
        pub fail_with: Mutex<Option<ConnectFailure>>,
        /// Failures given first, one per connection and in order, before `fail_with`.
        pub fail_first: Mutex<std::collections::VecDeque<ConnectFailure>>,
    }

    impl Engine for FakeEngine {
        fn bootstrap(&self) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn connect<'a>(
            &'a self,
            host: &'a str,
            port: u16,
            isolation: IsolationToken,
        ) -> BoxFuture<'a, Result<Box<dyn TorStream>, ConnectFailure>> {
            Box::pin(async move {
                self.connections.lock().unwrap().push((host.to_owned(), port, isolation));
                if let Some(failure) = self.fail_first.lock().unwrap().pop_front() {
                    return Err(failure);
                }
                if let Some(failure) = *self.fail_with.lock().unwrap() {
                    return Err(failure);
                }
                let (ours, mut theirs): (DuplexStream, DuplexStream) = tokio::io::duplex(1024);
                tokio::spawn(async move {
                    let mut buffer = [0u8; 1024];
                    while let Ok(n) = theirs.read(&mut buffer).await {
                        if n == 0 || theirs.write_all(&buffer[..n]).await.is_err() {
                            break;
                        }
                    }
                });
                Ok(Box::new(ours) as Box<dyn TorStream>)
            })
        }
    }

    const PASSWORD: &str = "the-password-of-this-run";

    /// A bridge on a random local port over `engine`, ready or not.
    async fn bridge(engine: Arc<FakeEngine>, ready: bool) -> (u16, tokio::task::JoinHandle<()>) {
        bridge_with(engine, ready, MAX_NEGOTIATING, IDLE_LIMIT).await
    }

    /// [`bridge`] with other limits.
    async fn bridge_with(
        engine: Arc<FakeEngine>,
        ready: bool,
        max_negotiating: usize,
        idle_limit: Duration,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        let engine: Arc<dyn Engine> = engine;
        let gate: Gate = Arc::new(move || {
            let engine = ready.then(|| Arc::clone(&engine));
            Box::pin(async move { engine })
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let bridge = Bridge::new(PASSWORD, IsolationTable::default(), gate).with_limits(max_negotiating, idle_limit);
        (port, tokio::spawn(serve(listener, Arc::new(bridge))))
    }

    /// Runs the client side of the negotiation; returns the socket and the bytes of each answer.
    async fn client(port: u16, methods: &[u8], user: &str, password: &str, request: &[u8]) -> (TcpStream, Vec<u8>) {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut greeting = vec![VERSION, methods.len() as u8];
        greeting.extend_from_slice(methods);
        socket.write_all(&greeting).await.unwrap();
        let mut answers = read_vec(&mut socket, 2).await.unwrap();
        if answers[1] != METHOD_PASSWORD {
            return (socket, answers);
        }
        let mut auth = vec![AUTH_VERSION, user.len() as u8];
        auth.extend_from_slice(user.as_bytes());
        auth.push(password.len() as u8);
        auth.extend_from_slice(password.as_bytes());
        socket.write_all(&auth).await.unwrap();
        let status = read_vec(&mut socket, 2).await.unwrap();
        answers.extend_from_slice(&status);
        if status[1] != 0 {
            return (socket, answers);
        }
        socket.write_all(request).await.unwrap();
        answers.extend_from_slice(&read_vec(&mut socket, 10).await.unwrap());
        (socket, answers)
    }

    fn connect_to(host: &str, port: u16) -> Vec<u8> {
        let mut request = vec![VERSION, CMD_CONNECT, 0, ATYP_DOMAIN, host.len() as u8];
        request.extend_from_slice(host.as_bytes());
        request.extend_from_slice(&port.to_be_bytes());
        request
    }

    /// The reply code in the answers of a negotiation that reached the request.
    fn reply_code(answers: &[u8]) -> u8 {
        assert_eq!(answers.len(), 14, "{answers:?}");
        answers[5]
    }

    #[tokio::test]
    async fn a_host_name_goes_through_tor_and_the_bytes_flow_both_ways() {
        let engine = Arc::new(FakeEngine::default());
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        let (mut socket, answers) =
            client(port, &[0, METHOD_PASSWORD], "s-key", PASSWORD, &connect_to("abc.onion", 80)).await;
        assert_eq!(&answers[..4], &[VERSION, METHOD_PASSWORD, AUTH_VERSION, 0]);
        assert_eq!(reply_code(&answers), Reply::Succeeded as u8);
        socket.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        let echoed = read_vec(&mut socket, 18).await.unwrap();
        assert_eq!(echoed, b"GET / HTTP/1.1\r\n\r\n");
        let connections = engine.connections.lock().unwrap();
        assert_eq!((connections[0].0.as_str(), connections[0].1), ("abc.onion", 80));
    }

    #[tokio::test]
    async fn the_same_user_shares_a_circuit_and_another_user_does_not() {
        let engine = Arc::new(FakeEngine::default());
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        for user in ["mailbox-a", "mailbox-b", "mailbox-a"] {
            let request = connect_to("x.example", 443);
            let (_socket, answers) = client(port, &[METHOD_PASSWORD], user, PASSWORD, &request).await;
            assert_eq!(reply_code(&answers), 0);
        }
        let tokens: Vec<_> = engine.connections.lock().unwrap().iter().map(|c| c.2).collect();
        assert_eq!(tokens[0], tokens[2], "same user, same isolation");
        assert_ne!(tokens[0], tokens[1], "another user, another isolation");
    }

    #[tokio::test]
    async fn without_the_password_of_this_run_nothing_goes_out() {
        let engine = Arc::new(FakeEngine::default());
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        // Only "no authentication" offered.
        let (_socket, answers) = client(port, &[0], "u", PASSWORD, &[]).await;
        assert_eq!(answers, [VERSION, NO_METHOD]);
        // Wrong password, a password one byte short, an empty user name.
        for (user, password) in [("u", "wrong"), ("u", &PASSWORD[1..]), ("", PASSWORD)] {
            let (_socket, answers) = client(port, &[METHOD_PASSWORD], user, password, &[]).await;
            assert_eq!(answers, [VERSION, METHOD_PASSWORD, AUTH_VERSION, 1]);
        }
        assert!(engine.connections.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn ip_addresses_and_other_commands_are_refused() {
        let engine = Arc::new(FakeEngine::default());
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        let ipv4 = [VERSION, CMD_CONNECT, 0, ATYP_IPV4, 93, 184, 216, 34, 0, 80];
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &ipv4).await;
        assert_eq!(reply_code(&answers), Reply::AddressTypeNotSupported as u8);
        let mut ipv6 = vec![VERSION, CMD_CONNECT, 0, ATYP_IPV6];
        ipv6.extend_from_slice(&[0u8; 16]);
        ipv6.extend_from_slice(&443u16.to_be_bytes());
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &ipv6).await;
        assert_eq!(reply_code(&answers), Reply::AddressTypeNotSupported as u8);
        let mut bind = connect_to("x.example", 443);
        bind[1] = 2;
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &bind).await;
        assert_eq!(reply_code(&answers), Reply::CommandNotSupported as u8);
        assert!(engine.connections.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn while_tor_is_not_ready_nothing_goes_out() {
        let engine = Arc::new(FakeEngine::default());
        let (port, _server) = bridge(Arc::clone(&engine), false).await;
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("x.example", 443)).await;
        assert_eq!(reply_code(&answers), Reply::GeneralFailure as u8);
        assert!(engine.connections.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failure_in_tor_reaches_the_caller_as_a_socks_reply() {
        let engine = Arc::new(FakeEngine::default());
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        for (failure, code) in [
            (ConnectFailure::Refused, Reply::ConnectionRefused),
            (ConnectFailure::NotFound, Reply::HostUnreachable),
            (ConnectFailure::TimedOut, Reply::TtlExpired),
            (ConnectFailure::NoNetwork, Reply::NetworkUnreachable),
            (ConnectFailure::Unreachable, Reply::HostUnreachable),
        ] {
            *engine.fail_with.lock().unwrap() = Some(failure);
            let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("x.example", 1)).await;
            assert_eq!(reply_code(&answers), code as u8, "{failure:?}");
        }
    }

    #[tokio::test]
    async fn an_onion_that_times_out_fast_is_tried_again_on_the_same_isolation() {
        let engine = Arc::new(FakeEngine::default());
        engine.fail_first.lock().unwrap().extend([ConnectFailure::TimedOut, ConnectFailure::TimedOut]);
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("abc.onion", 80)).await;
        assert_eq!(reply_code(&answers), Reply::Succeeded as u8);
        let connections = engine.connections.lock().unwrap();
        assert_eq!(connections.len(), 3);
        assert!(connections.iter().all(|c| c.0 == "abc.onion" && c.2 == connections[0].2));
    }

    #[tokio::test]
    async fn an_onion_that_keeps_timing_out_fails_after_the_last_try() {
        let engine = Arc::new(FakeEngine::default());
        *engine.fail_with.lock().unwrap() = Some(ConnectFailure::TimedOut);
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("abc.onion", 80)).await;
        assert_eq!(reply_code(&answers), Reply::TtlExpired as u8);
        assert_eq!(engine.connections.lock().unwrap().len(), ONION_ATTEMPTS as usize);
    }

    #[tokio::test]
    async fn an_onion_that_timed_out_gets_a_new_circuit_on_its_next_connection() {
        let engine = Arc::new(FakeEngine::default());
        *engine.fail_with.lock().unwrap() = Some(ConnectFailure::TimedOut);
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("abc.onion", 80)).await;
        assert_eq!(reply_code(&answers), Reply::TtlExpired as u8);
        *engine.fail_with.lock().unwrap() = None;
        for _ in 0..2 {
            let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("abc.onion", 80)).await;
            assert_eq!(reply_code(&answers), Reply::Succeeded as u8);
        }
        let tokens: Vec<_> = engine.connections.lock().unwrap().iter().map(|c| c.2).collect();
        let tries = ONION_ATTEMPTS as usize;
        assert!(tokens[..tries].iter().all(|t| *t == tokens[0]), "the tries of one opening share the circuit");
        assert_ne!(tokens[tries], tokens[0], "after the timeout, a new circuit");
        assert_eq!(tokens[tries], tokens[tries + 1], "which the key then keeps");
    }

    #[tokio::test]
    async fn a_clearnet_timeout_is_tried_again_once_on_a_new_circuit_that_the_key_keeps() {
        let engine = Arc::new(FakeEngine::default());
        engine.fail_first.lock().unwrap().push_back(ConnectFailure::TimedOut);
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("x.example", 443)).await;
        assert_eq!(reply_code(&answers), Reply::Succeeded as u8);
        let (_later, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("x.example", 443)).await;
        assert_eq!(reply_code(&answers), Reply::Succeeded as u8);
        let connections = engine.connections.lock().unwrap();
        assert_eq!(connections.len(), 3);
        assert_ne!(connections[0].2, connections[1].2, "the retry goes on a new circuit");
        assert_eq!(connections[1].2, connections[2].2, "and the key stays on it");
    }

    #[tokio::test]
    async fn a_clearnet_host_that_keeps_timing_out_fails_and_its_key_moves_on() {
        let engine = Arc::new(FakeEngine::default());
        engine.fail_first.lock().unwrap().extend([ConnectFailure::TimedOut, ConnectFailure::TimedOut]);
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("x.example", 443)).await;
        assert_eq!(reply_code(&answers), Reply::TtlExpired as u8);
        let (_later, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("x.example", 443)).await;
        assert_eq!(reply_code(&answers), Reply::Succeeded as u8);
        let connections = engine.connections.lock().unwrap();
        assert_eq!(connections.len(), CLEARNET_ATTEMPTS as usize + 1);
        let tokens: Vec<_> = connections.iter().map(|c| c.2).collect();
        assert!(tokens[0] != tokens[1] && tokens[1] != tokens[2], "a new circuit after each timeout");
    }

    #[tokio::test]
    async fn only_a_timeout_is_tried_again() {
        for (host, failure) in [
            ("x.example", ConnectFailure::Refused),
            ("x.example", ConnectFailure::NoNetwork),
            ("abc.onion", ConnectFailure::Unreachable),
            ("abc.onion", ConnectFailure::Refused),
            ("abc.onion", ConnectFailure::NotFound),
        ] {
            let engine = Arc::new(FakeEngine::default());
            engine.fail_first.lock().unwrap().push_back(failure);
            let (port, _server) = bridge(Arc::clone(&engine), true).await;
            let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to(host, 80)).await;
            assert_eq!(reply_code(&answers), Reply::from(failure) as u8, "{host} {failure:?}");
            assert_eq!(engine.connections.lock().unwrap().len(), 1, "{host} {failure:?}");
        }
    }

    #[test]
    fn a_slow_failure_or_one_late_in_the_window_is_not_tried_again() {
        let (fast, rendezvous, slow) = (Duration::from_secs(2), Duration::from_secs(10), ONION_FAST_FAILURE);
        let timed_out = ConnectFailure::TimedOut;
        assert!(retry_opening("abc.onion", timed_out, fast, Duration::ZERO, 1));
        assert!(retry_opening("ABC.onion.", timed_out, fast, Duration::ZERO, 1));
        assert!(retry_opening("abc.onion", timed_out, rendezvous, Duration::from_secs(21), 3));
        assert!(!retry_opening("abc.onion", timed_out, slow, slow, 1));
        assert!(!retry_opening("abc.onion", timed_out, fast, ONION_RETRY_WINDOW, 2));
        assert!(!retry_opening("abc.onion", timed_out, fast, Duration::ZERO, ONION_ATTEMPTS));
    }

    #[tokio::test]
    async fn a_client_that_stops_halfway_is_dropped_and_others_still_get_through() {
        let engine = Arc::new(FakeEngine::default());
        let (port, _server) = bridge(Arc::clone(&engine), true).await;
        // Not SOCKS5 at all: the connection is closed.
        let mut wrong = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        wrong.write_all(&[4, 1]).await.unwrap();
        let mut buffer = [0u8; 1];
        assert_eq!(wrong.read(&mut buffer).await.unwrap(), 0);
        // Half a greeting, left hanging: does not block the next one.
        let mut hanging = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        hanging.write_all(&[VERSION]).await.unwrap();
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("x.example", 443)).await;
        assert_eq!(reply_code(&answers), 0);
    }

    #[tokio::test]
    async fn stopping_the_bridge_ends_its_connections_and_its_port() {
        let engine = Arc::new(FakeEngine::default());
        let (port, server) = bridge(Arc::clone(&engine), true).await;
        let (mut socket, answers) =
            client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("x.example", 443)).await;
        assert_eq!(reply_code(&answers), 0);
        server.abort();
        let _ = server.await;
        let mut buffer = [0u8; 1];
        let read = socket.read(&mut buffer).await;
        assert!(matches!(read, Ok(0) | Err(_)), "the open connection ended");
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err(), "nobody listens any more");
    }

    #[tokio::test]
    async fn clients_stuck_before_authenticating_cannot_take_more_than_their_share() {
        let engine = Arc::new(FakeEngine::default());
        let (port, _server) = bridge_with(Arc::clone(&engine), true, 2, IDLE_LIMIT).await;
        // Two local programs that greet and never authenticate: they hold both negotiation permits. Each waits for the
        // answer to its greeting, so it is known to be accepted: a connection that returned from `connect` may still be
        // accepted after one made later, and the third could take a permit first.
        let mut stuck = Vec::new();
        for _ in 0..2 {
            let mut socket = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            socket.write_all(&[VERSION, 1, METHOD_PASSWORD]).await.unwrap();
            assert_eq!(read_vec(&mut socket, 2).await.unwrap(), [VERSION, METHOD_PASSWORD]);
            stuck.push(socket);
        }
        // A third is not served while they hang...
        let request = connect_to("x.example", 443);
        let late = tokio::spawn(async move { client(port, &[METHOD_PASSWORD], "u", PASSWORD, &request).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!late.is_finished(), "no negotiation slot is free");
        // ...and is as soon as one of them goes away.
        drop(stuck.pop());
        let (_socket, answers) = tokio::time::timeout(Duration::from_secs(5), late).await.unwrap().unwrap();
        assert_eq!(reply_code(&answers), 0);
        // Authenticated connections no longer count: the next one gets in although one is still stuck.
        let (_socket, answers) = client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("x.example", 443)).await;
        assert_eq!(reply_code(&answers), 0);
    }

    #[tokio::test]
    async fn a_connection_that_carries_nothing_for_the_idle_limit_is_closed() {
        let engine = Arc::new(FakeEngine::default());
        let idle = Duration::from_millis(300);
        let (port, _server) = bridge_with(Arc::clone(&engine), true, MAX_NEGOTIATING, idle).await;
        let (mut socket, answers) =
            client(port, &[METHOD_PASSWORD], "u", PASSWORD, &connect_to("x.example", 443)).await;
        assert_eq!(reply_code(&answers), 0);
        // Traffic more often than the limit keeps it open well past it.
        for _ in 0..6 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            socket.write_all(b"ping").await.unwrap();
            assert_eq!(read_vec(&mut socket, 4).await.unwrap(), b"ping");
        }
        // Then silence: closed once the limit passes.
        let mut buffer = [0u8; 1];
        let read =
            tokio::time::timeout(Duration::from_secs(5), socket.read(&mut buffer)).await.expect("closed in time");
        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
    }

    #[test]
    fn secrets_compare_whole() {
        assert!(same_secret(b"abc", b"abc"));
        assert!(!same_secret(b"abc", b"abd"));
        assert!(!same_secret(b"abc", b"ab"));
        assert!(!same_secret(b"", b"a"));
    }
}
