//! The only path for the core's outgoing HTTP traffic.
//!
//! - Only to base URLs set by the core configuration ([`BaseUrl`]); callers supply just the path.
//! - Through Tor ([`crate::tor`]), by the local SOCKS bridge, and never straight out without it: while Tor is not
//!   ready a request waits for it (up to its `tor_wait`) and then fails with [`TransportError::NoTor`], having
//!   sent nothing. The only exceptions: servers on this machine (a literal loopback address: the local test network),
//!   which are always reached directly, and the user's explicit choice to connect this profile without Tor this time
//!   ([`Transport::connect_without_tor_this_time`]), which lasts only until Tor is ready.
//! - An onion address is never reached without Tor, and a clearnet name never through it: an onion server is reached
//!   by its clearnet name ([`BaseUrl::with_clearnet`]) only when its profile goes without Tor, and not at all if it has
//!   none. Signed requests are signed for the name actually used ([`Transport::get_signed`]).
//! - Every request says which Tor circuit it may share ([`Isolation`]): one per profile and mailbox for its signed
//!   reads, a new one for each delivery (kept for the few requests of that one delivery: [`OwnPath`]), and so on. One HTTP client per isolation key (the key is the SOCKS user name,
//!   part of the client's proxy URL).
//! - One connection per request, so two addresses never share a connection. HTTP/1.1 only, with no redirects,
//!   cookies, `Referer`, environment proxies or decompression.
//! - TLS 1.2 and 1.3 with no session resumption (a reused ticket or session id would link connections made for
//!   different addresses). ALPN is `http/1.1` only. Through Tor the certificate is checked against the roots bundled
//!   with the app (`webpki-roots`): the platform verifier checks revocation by itself, outside the app and so outside
//!   Tor. The platform verifier only for direct connections (loopback, or without Tor by the user's choice).
//! - A total deadline per request, including the body, and a body cap checked before reading (`Content-Length`) and
//!   while reading (missing or lying length).
//! - A fixed `User-Agent`, identical across installs and versions. The only header a caller can add to an unsigned
//!   request is the proof of work ([`crate::pow::PowHeader`], made only by solving a server's challenge).

use std::collections::HashMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use reqwest::StatusCode;
use reqwest::header::{
    CONNECTION, CONTENT_TYPE, DATE, HeaderMap, HeaderName, ORIGIN, RETRY_AFTER, SEC_WEBSOCKET_ACCEPT,
    SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE,
};
use rustls_platform_verifier::BuilderVerifierExt;
use url::{Host, Position, Url};

use crate::crypto::canonical_host;
use crate::pow::{POW_HEADER, PowHeader};
use crate::stamp::{STAMP_FOR_HEADER, STAMP_HEADER, Stamp};
use crate::tor::{IsolationKey, Route, SocksEndpoint, Tor};

/// Fixed, generic value: it carries neither the app version nor the OS.
pub const USER_AGENT: &str = "Mozilla/5.0";
/// A larger `Retry-After` is clamped to this many seconds so a server cannot demand absurd waits.
pub const MAX_RETRY_AFTER: u64 = 3600;
/// Through Tor, the shortest wait for [`Transport::answers`]: the first contact with an onion service takes up to
/// ~20 s, far more than a direct check.
pub const TOR_ANSWER_WAIT: Duration = crate::deadlines::TOR_ANSWER_WAIT;
/// Most HTTP clients kept for scoped isolation keys (one per mailbox and function); the least recently used goes first.
const MAX_CLIENTS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    /// Base URL or path not allowed.
    BadUrl,
    /// No response: connection, TLS or malformed HTTP headers.
    Network,
    /// The total deadline expired before the response headers arrived.
    Timeout,
    /// The body exceeds the request's cap.
    TooLarge,
    /// The response started but the body was cut off (e.g. the server hit its own timeout) or did not finish
    /// within the total deadline. The server did answer.
    Interrupted,
    /// The network has no address for this server yet ([`BaseUrl::unset`]): nothing was sent.
    NoServer,
    /// Tor is not connected (and the user did not choose to go without it), or the server is an onion address with no
    /// clearnet name and the user chose to go without Tor: nothing was sent.
    NoTor,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BadUrl => "server address not allowed",
            Self::Network => "network error",
            Self::Timeout => "the server did not answer in time",
            Self::TooLarge => "response too large",
            Self::Interrupted => "response cut short",
            Self::NoServer => "no server address on this network yet",
            Self::NoTor => "not connected to Tor",
        })
    }
}

impl std::error::Error for TransportError {}

/// Which Tor circuit a request may share with others. Ignored when the request does not go through Tor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Isolation<'a> {
    /// The circuit of this profile's `function` for `detail` (a mailbox, a bono, a ticket…), the same for the whole
    /// run of the app: never shared with another function, detail or profile.
    Path(&'static str, &'a str),
    /// A circuit of its own, for this request only.
    Fresh,
    /// A circuit of its own for the requests of one operation ([`Transport::own_path`]): a delivery's query of the
    /// proof of work, the delivery and its repetition with the work done. Nothing else shares it.
    Own(&'a OwnPath),
}

/// A new Tor circuit that only one operation uses, for as long as it holds it: a fresh isolation key that is never
/// stored or shown. A challenge from the server goes back on the path it came from, never on another: the path keeps
/// the route of its first request (Tor or, by the user's choice, without it), and a later request that would take the
/// other one fails instead ([`TransportError::NoTor`]), so a seed got with the computer's address never goes out
/// through Tor, nor the other way round.
#[derive(Debug)]
pub struct OwnPath(IsolationKey, std::sync::atomic::AtomicU8);

/// One path is only ever itself.
impl PartialEq for OwnPath {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for OwnPath {}

/// [`OwnPath`]'s route: not yet chosen, through Tor, or straight out.
const ROUTE_UNSET: u8 = 0;
const ROUTE_TOR: u8 = 1;
const ROUTE_DIRECT: u8 = 2;

impl OwnPath {
    fn new() -> Self {
        Self(IsolationKey::fresh(), std::sync::atomic::AtomicU8::new(ROUTE_UNSET))
    }

    /// Whether a request may take `route` (the first one sets it).
    fn keeps(&self, route: u8) -> bool {
        use std::sync::atomic::Ordering;
        match self.1.compare_exchange(ROUTE_UNSET, route, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => true,
            Err(taken) => taken == route,
        }
    }
}

impl Isolation<'static> {
    /// The checks of whether the servers answer ([`Transport::answers`]).
    pub const HEALTH: Self = Isolation::Path("health", "");
}

/// Where a server is, which decides how it is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// A literal loopback address: this machine, always reached directly.
    Loopback,
    /// An onion address: only through Tor.
    Onion,
    /// Anywhere else: through Tor, or directly if the user chose so for this profile until Tor is ready.
    Public,
}

/// One address of a server: `scheme://authority`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Origin {
    origin: String,
    /// Signable authority (the `host` in the signed message).
    host: String,
    place: Place,
}

/// Base URL of an operator service: `https://`, or `http://` only to the local machine (devnet) or to an onion
/// address (Tor encrypts it end to end). No user, path, query or fragment, and an authority that can be signed (it is
/// the `host` of signed requests). An onion server may also have a clearnet name ([`Self::with_clearnet`]). Or
/// [`BaseUrl::unset`]: a server the network has no address for yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseUrl {
    /// The usual address. `None`: unset.
    main: Option<Origin>,
    /// Only for an onion `main`: its public `https://` name, used only without Tor by the user's choice.
    clearnet: Option<Origin>,
}

/// This machine, for the whole core (also [`crate::tor::is_loopback_url`], what the UI is told): only literal loopback
/// IPs (`127.0.0.0/8`, `::1`). The name `localhost` is resolved by the OS (`hosts`, DNS), so it could send requests
/// over the network, without TLS and outside Tor; the local network's records only use literal addresses.
pub(crate) fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        Some(Host::Domain(_)) | None => false,
    }
}

/// A version 3 onion address (56 base32 characters, then `.onion`), the only kind Tor still serves.
pub fn is_onion_host(host: &str) -> bool {
    host.strip_suffix(".onion").is_some_and(|name| {
        name.len() == 56 && name.bytes().all(|c| c.is_ascii_lowercase() || (b'2'..=b'7').contains(&c))
    })
}

/// Whether `host` is in the onion domain: its last label (a trailing dot aside) is `onion`. Such a name only exists
/// inside Tor, whether or not it is well formed: it is never looked up or reached outside it.
fn in_onion_domain(host: &str) -> bool {
    host.strip_suffix('.').unwrap_or(host).rsplit('.').next().is_some_and(|label| label.eq_ignore_ascii_case("onion"))
}

fn is_bare(url: &Url) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
}

impl Origin {
    fn parse(text: &str) -> Result<Self, TransportError> {
        let url = Url::parse(text).map_err(|_| TransportError::BadUrl)?;
        let host = canonical_host(text).map_err(|_| TransportError::BadUrl)?;
        let place = match url.host() {
            _ if is_loopback(&url) => Place::Loopback,
            // Only a well-formed version 3 name: any other in the onion domain is refused, never taken for clearnet.
            Some(Host::Domain(name)) if in_onion_domain(name) && !is_onion_host(name) => {
                return Err(TransportError::BadUrl);
            }
            Some(Host::Domain(name)) if in_onion_domain(name) => Place::Onion,
            _ => Place::Public,
        };
        let secure_enough = url.scheme() == "https" || place != Place::Public;
        if !(secure_enough && is_bare(&url)) {
            return Err(TransportError::BadUrl);
        }
        Ok(Self { origin: format!("{}://{host}", url.scheme()), host, place })
    }

    /// URL for a path, sent exactly as written: no normalisation, since this is what gets signed.
    fn join(&self, path: &str) -> Result<Url, TransportError> {
        let url = Url::parse(&format!("{}{path}", self.origin)).map_err(|_| TransportError::BadUrl)?;
        if path.starts_with('/') && url.fragment().is_none() && &url[Position::BeforePath..] == path {
            Ok(url)
        } else {
            Err(TransportError::BadUrl)
        }
    }
}

impl BaseUrl {
    pub fn parse(text: &str) -> Result<Self, TransportError> {
        Ok(Self { main: Some(Origin::parse(text)?), clearnet: None })
    }

    /// An onion server (`onion`) that also has a public `https://` name (`clearnet`): through Tor always the onion
    /// address; the clearnet name only when its profile goes without Tor by the user's choice. Refused unless `onion`
    /// is an onion address and `clearnet` an `https://` name that is neither an onion address nor this machine.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub fn with_clearnet(onion: &str, clearnet: &str) -> Result<Self, TransportError> {
        let (main, clearnet) = (Origin::parse(onion)?, Origin::parse(clearnet)?);
        if main.place != Place::Onion || clearnet.place != Place::Public || !clearnet.origin.starts_with("https://") {
            return Err(TransportError::BadUrl);
        }
        Ok(Self { main: Some(main), clearnet: Some(clearnet) })
    }

    /// A server of a network's record, with its clearnet name if it has one. Release builds do not configure the app
    /// yet (`lib.rs`), so nothing uses it there.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub fn of(server: &crate::network::Server) -> Result<Self, TransportError> {
        match server.clearnet {
            Some(clearnet) => Self::with_clearnet(server.address, clearnet),
            None => Self::parse(server.address),
        }
    }

    /// A server whose address the network does not have yet (`crate::network`): every request to it fails with
    /// `NoServer` before anything is sent, and it never answers ([`Transport::answers`]), exactly as a server that is
    /// down. Release builds do not configure the app yet (`lib.rs`), so nothing uses it there.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub fn unset() -> Self {
        Self { main: None, clearnet: None }
    }

    /// Whether it has an address (see [`Self::unset`]).
    #[cfg(test)]
    pub fn is_set(&self) -> bool {
        self.main.is_some()
    }

    /// Signable authority of the usual address (through Tor, or on this machine). Empty if unset. Only for tests:
    /// without Tor an onion server is reached by its clearnet name instead, so signed requests take the host they are
    /// sent to from [`Transport::get_signed`].
    #[cfg(test)]
    pub fn host(&self) -> &str {
        self.main.as_ref().map_or("", |main| &main.host)
    }

    /// The clearnet name's signable authority, if it has one.
    #[cfg(test)]
    pub fn clearnet_host(&self) -> Option<&str> {
        self.clearnet.as_ref().map(|clearnet| clearnet.host.as_str())
    }

    /// URL for a path on the usual address (see [`Origin::join`]).
    fn join(&self, path: &str) -> Result<Url, TransportError> {
        self.main.as_ref().ok_or(TransportError::NoServer)?.join(path)
    }
}

/// Per-request deadlines (the values: [`crate::deadlines`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportConfig {
    /// From sending until the last byte is read; through Tor, counted from the start of the wait for Tor.
    pub total_timeout: Duration,
    /// Until the connection is open. Through Tor that is the whole SOCKS exchange: the bridge answers once Tor has the
    /// stream, so it covers the circuits, the onion service and its proof of work when it is under attack.
    pub connect_timeout: Duration,
    /// Through Tor only: longest wait for Tor to be ready before failing with nothing sent.
    pub tor_wait: Duration,
}

impl TransportConfig {
    /// Through Tor: building a circuit and the first contact with an onion service take far longer than a direct
    /// connection (up to ~20 s seen), and an onion service under attack asks for a proof
    /// of work first (up to ~90 s).
    pub const TOR: TransportConfig = TransportConfig {
        total_timeout: crate::deadlines::TOR_TOTAL,
        connect_timeout: crate::deadlines::TOR_CONNECT,
        tor_wait: crate::deadlines::TOR_WAIT,
    };
}

/// Direct connections.
impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            total_timeout: crate::deadlines::DIRECT_TOTAL,
            connect_timeout: crate::deadlines::DIRECT_CONNECT,
            tor_wait: Duration::ZERO,
        }
    }
}

/// A response read in full (within the cap).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    /// `Date` header, in Unix seconds.
    pub date: Option<u64>,
    /// `Retry-After` in seconds, at most [`MAX_RETRY_AFTER`] (the HTTP-date form is not used).
    pub retry_after: Option<u64>,
    pub body: Vec<u8>,
}

/// How a server certificate is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verifier {
    /// The operating system's: only for direct connections.
    Platform,
    /// The roots bundled with the app: through Tor (no check reaches the network by itself).
    Bundled,
}

/// rustls with `ring`, TLS 1.2/1.3, no resumption and ALPN `http/1.1`.
fn tls_config(verifier: Verifier) -> Result<rustls::ClientConfig, TransportError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|_| TransportError::Network)?;
    let builder = match verifier {
        Verifier::Platform => builder.with_platform_verifier().map_err(|_| TransportError::Network)?,
        Verifier::Bundled => builder.with_root_certificates(bundled_roots()),
    };
    let mut config = builder.with_no_client_auth();
    config.resumption = rustls::client::Resumption::disabled();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// Mozilla's root certificates, as shipped in this build.
fn bundled_roots() -> rustls::RootCertStore {
    rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() }
}

/// An HTTP client with our settings; through `proxy` if given, never through an environment proxy.
fn http_client(
    tls: rustls::ClientConfig,
    config: &TransportConfig,
    proxy: Option<reqwest::Proxy>,
) -> Result<reqwest::Client, TransportError> {
    let builder = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .http1_only()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .pool_max_idle_per_host(0)
        .timeout(config.total_timeout)
        .connect_timeout(config.connect_timeout);
    // `proxy` also turns off the environment's proxies, as `no_proxy` does.
    let builder = match proxy {
        Some(proxy) => builder.proxy(proxy),
        None => builder.no_proxy(),
    };
    builder.build().map_err(|_| TransportError::Network)
}

/// The Tor side of a [`Transport`]: the bridge and one client per isolation key.
struct TorPaths {
    tor: Arc<Tor>,
    /// Tells this profile's circuits from another's: part of every scoped key, never shown.
    profile: String,
    config: TransportConfig,
    tls: rustls::ClientConfig,
    /// Clients for scoped keys, with when each was last used. A fresh key's client is used once and not kept.
    clients: Mutex<HashMap<IsolationKey, (reqwest::Client, Instant)>>,
}

impl TorPaths {
    /// The client whose connections go through the bridge with `isolation`'s key as SOCKS user name.
    fn client(&self, endpoint: &SocksEndpoint, isolation: Isolation<'_>) -> Result<reqwest::Client, TransportError> {
        let key = match isolation {
            Isolation::Path(function, detail) => IsolationKey::scoped(&[&self.profile, function, detail]),
            Isolation::Fresh => return self.make(endpoint, &IsolationKey::fresh()),
            // Not kept either: a new client with the same SOCKS user name, so the same circuit (the bridge's table).
            Isolation::Own(OwnPath(key, _)) => return self.make(endpoint, key),
        };
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((client, used)) = clients.get_mut(&key) {
            *used = Instant::now();
            return Ok(client.clone());
        }
        if clients.len() >= MAX_CLIENTS {
            let oldest = clients.iter().min_by_key(|(_, (_, used))| *used).map(|(key, _)| key.clone());
            oldest.map(|key| clients.remove(&key));
        }
        let client = self.make(endpoint, &key)?;
        clients.insert(key, (client.clone(), Instant::now()));
        Ok(client)
    }

    fn make(&self, endpoint: &SocksEndpoint, key: &IsolationKey) -> Result<reqwest::Client, TransportError> {
        let proxy = reqwest::Proxy::all(endpoint.proxy_url(key)).map_err(|_| TransportError::Network)?;
        http_client(self.tls.clone(), &self.config, Some(proxy))
    }
}

/// How the core's HTTP traffic goes out (see the module docs). The HTTP clients never leave this module.
pub struct Transport {
    /// No proxy, platform verifier: servers on this machine, and the rest once the user chose to go without Tor.
    direct: reqwest::Client,
    /// `None` only in tests ([`Transport::direct`]): everything goes straight out.
    tor: Option<TorPaths>,
}

impl Transport {
    /// Through `tor`, for the profile `profile` (any text that tells it from the others), with `config`'s deadlines
    /// ([`TransportConfig::TOR`]).
    pub fn tor(tor: Arc<Tor>, profile: &str, config: TransportConfig) -> Result<Self, TransportError> {
        let direct = http_client(tls_config(Verifier::Platform)?, &TransportConfig::default(), None)?;
        let paths = TorPaths {
            tor,
            profile: profile.to_owned(),
            config,
            tls: tls_config(Verifier::Bundled)?,
            clients: Mutex::new(HashMap::new()),
        };
        Ok(Self { direct, tor: Some(paths) })
    }

    /// Everything straight out, without Tor: tests of what goes on the wire, against servers on this machine.
    #[cfg(test)]
    pub fn direct(config: &TransportConfig) -> Result<Self, TransportError> {
        Ok(Self { direct: http_client(tls_config(Verifier::Platform)?, config, None)?, tor: None })
    }

    /// The user's explicit choice (the button of 5.4) for this profile only: connect without Tor until Tor is ready.
    /// From then on its requests go through Tor again by themselves. Memory only: never saved, gone when the app
    /// closes. Never called by the app on its own. `false` (nothing changes) while Tor is ready.
    pub fn connect_without_tor_this_time(&self) -> bool {
        self.tor.as_ref().is_some_and(|paths| paths.tor.connect_without_tor_this_time(&paths.profile))
    }

    /// Whether this profile goes without Tor now, by the user's choice (only until Tor is ready).
    pub fn without_tor(&self) -> bool {
        self.tor.as_ref().is_some_and(|paths| paths.tor.without_tor(&paths.profile))
    }

    /// The client for a request to `base`, and which of its addresses to use, waiting up to `wait` for Tor if it is
    /// not ready. The last value is whether it goes through Tor.
    async fn target<'b>(
        &self,
        base: &'b BaseUrl,
        isolation: Isolation<'_>,
        wait: Duration,
    ) -> Result<(reqwest::Client, &'b Origin, bool), TransportError> {
        let (client, origin, through_tor) = self.route(base, isolation, wait).await?;
        if let Isolation::Own(own) = isolation
            && !own.keeps(if through_tor { ROUTE_TOR } else { ROUTE_DIRECT })
        {
            log::info!("transport: the route changed within one operation; its request is not sent");
            return Err(TransportError::NoTor);
        }
        Ok((client, origin, through_tor))
    }

    /// [`Self::target`], whatever route its path took before.
    async fn route<'b>(
        &self,
        base: &'b BaseUrl,
        isolation: Isolation<'_>,
        wait: Duration,
    ) -> Result<(reqwest::Client, &'b Origin, bool), TransportError> {
        let main = base.main.as_ref().ok_or(TransportError::NoServer)?;
        let Some(paths) = &self.tor else { return Ok((self.direct.clone(), main, false)) };
        if main.place == Place::Loopback {
            return Ok((self.direct.clone(), main, false));
        }
        match paths.tor.wait_route(&paths.profile, wait).await {
            // Through Tor always the usual address: never the clearnet name.
            Ok(Route::Tor(endpoint)) => Ok((paths.client(&endpoint, isolation)?, main, true)),
            // An onion address only exists inside Tor: without it, the server's clearnet name or nothing.
            Ok(Route::Direct) if main.place == Place::Onion => match &base.clearnet {
                Some(clearnet) if clearnet.place == Place::Public => Ok((self.direct.clone(), clearnet, false)),
                _ => Err(TransportError::NoTor),
            },
            Ok(Route::Direct) => Ok((self.direct.clone(), main, false)),
            Err(_) => Err(TransportError::NoTor),
        }
    }

    /// Whether a request to `base` would go out now: Tor is ready, or is not needed. Sends nothing.
    pub async fn reachable(&self, base: &BaseUrl) -> bool {
        let Some(main) = base.main.as_ref() else { return false };
        match &self.tor {
            Some(paths) if main.place != Place::Loopback => {
                paths.tor.wait_route(&paths.profile, Duration::ZERO).await.is_ok()
            }
            _ => true,
        }
    }

    /// Returns once a request to `base` would go out (Tor is ready, or is not needed), however long that takes; also
    /// once Tor will never be ready (it stopped, or could not start), or with no server address: then a request fails
    /// at once, as before. Sends nothing.
    pub async fn until_reachable(&self, base: &BaseUrl) {
        let Some(main) = base.main.as_ref() else { return };
        match &self.tor {
            Some(paths) if main.place != Place::Loopback => {
                let _ = paths.tor.wait_route(&paths.profile, Duration::MAX).await;
            }
            _ => {}
        }
    }

    /// A Tor circuit for one operation's requests only ([`Isolation::Own`]).
    pub fn own_path(&self) -> OwnPath {
        OwnPath::new()
    }

    /// How long a request may wait for Tor to be ready.
    fn tor_wait(&self) -> Duration {
        self.tor.as_ref().map_or(Duration::ZERO, |paths| paths.config.tor_wait)
    }

    /// Everything a request to `base ‖ path` needs: the client, the URL on the address chosen, that address's host,
    /// and (with Tor) what is left of the total deadline after waiting for Tor: one deadline for the whole request,
    /// the wait included. A bad path or an unset server fail before any wait.
    async fn prepare<'b>(
        &self,
        base: &'b BaseUrl,
        path: &str,
        isolation: Isolation<'_>,
    ) -> Result<Prepared<'b>, TransportError> {
        base.join(path)?;
        let started = Instant::now();
        let (client, origin, through_tor) = self.target(base, isolation, self.tor_wait()).await?;
        let left = self.tor.as_ref().map(|paths| paths.config.total_timeout.saturating_sub(started.elapsed()));
        Ok(Prepared { client, url: origin.join(path)?, host: &origin.host, left, through_tor })
    }

    /// `GET base ‖ path` with these headers, on `isolation`'s circuit; the body may not exceed `max_body` bytes.
    pub async fn get(
        &self,
        base: &BaseUrl,
        path: &str,
        headers: &[(&str, &str)],
        max_body: usize,
        isolation: Isolation<'_>,
    ) -> Result<HttpResponse, TransportError> {
        let p = self.prepare(base, path, isolation).await?;
        let request = headers.iter().fold(p.client.get(p.url), |r, (k, v)| r.header(*k, *v));
        send(request, p.left, max_body).await
    }

    /// [`Self::get`] with headers made by `sign` for the host the request actually goes to: the usual address's, or
    /// the clearnet name's when this profile goes without Tor. Signed once the route is chosen, so the signature
    /// always names the server that receives it.
    pub async fn get_signed<E: From<TransportError>>(
        &self,
        base: &BaseUrl,
        path: &str,
        sign: impl FnOnce(&str) -> Result<Vec<(&'static str, String)>, E>,
        max_body: usize,
        isolation: Isolation<'_>,
    ) -> Result<HttpResponse, E> {
        self.signed(reqwest::Method::GET, base, path, sign, max_body, isolation).await
    }

    /// [`Self::get_signed`] as a `POST` without a body: the signed path carries all of it (a mailbox's read marks).
    pub async fn post_signed<E: From<TransportError>>(
        &self,
        base: &BaseUrl,
        path: &str,
        sign: impl FnOnce(&str) -> Result<Vec<(&'static str, String)>, E>,
        max_body: usize,
        isolation: Isolation<'_>,
    ) -> Result<HttpResponse, E> {
        self.signed(reqwest::Method::POST, base, path, sign, max_body, isolation).await
    }

    async fn signed<E: From<TransportError>>(
        &self,
        method: reqwest::Method,
        base: &BaseUrl,
        path: &str,
        sign: impl FnOnce(&str) -> Result<Vec<(&'static str, String)>, E>,
        max_body: usize,
        isolation: Isolation<'_>,
    ) -> Result<HttpResponse, E> {
        let Prepared { client, url, host, left, .. } = self.prepare(base, path, isolation).await?;
        let headers = sign(host)?;
        let request = headers.into_iter().fold(client.request(method, url), |r, (k, v)| r.header(k, v));
        send(request, left, max_body).await.map_err(E::from)
    }

    /// `POST base ‖ path` with an already serialised JSON body (Issuer and relayer), on `isolation`'s circuit, with
    /// the proof of work if one was asked; the response may not exceed `max_body` bytes.
    pub async fn post_json(
        &self,
        base: &BaseUrl,
        path: &str,
        body: Vec<u8>,
        max_body: usize,
        isolation: Isolation<'_>,
        pow: Option<&PowHeader>,
    ) -> Result<HttpResponse, TransportError> {
        let p = self.prepare(base, path, isolation).await?;
        let request = with_pow(p.client.post(p.url).header(CONTENT_TYPE, "application/json").body(body), pow);
        send(request, p.left, max_body).await
    }

    /// `POST base ‖ path` with a short binary body (`application/octet-stream`) and nothing else, on `isolation`'s
    /// circuit: what tells the server a private box was collected, or deletes it (`mail::channels`).
    pub async fn post_octets(
        &self,
        base: &BaseUrl,
        path: &str,
        body: impl Into<reqwest::Body>,
        max_body: usize,
        isolation: Isolation<'_>,
    ) -> Result<HttpResponse, TransportError> {
        self.post_octets_pow(base, path, body, max_body, isolation, None).await
    }

    /// [`Self::post_octets`] with the proof of work, if one was asked (a removal past the server's free cap).
    pub async fn post_octets_pow(
        &self,
        base: &BaseUrl,
        path: &str,
        body: impl Into<reqwest::Body>,
        max_body: usize,
        isolation: Isolation<'_>,
        pow: Option<&PowHeader>,
    ) -> Result<HttpResponse, TransportError> {
        let p = self.prepare(base, path, isolation).await?;
        let request = with_pow(p.client.post(p.url).header(CONTENT_TYPE, "application/octet-stream").body(body), pow);
        send(request, p.left, max_body).await
    }

    /// [`Self::post_delivery`] without a stamp.
    #[cfg(test)]
    pub async fn post_bytes(
        &self,
        base: &BaseUrl,
        path: &str,
        body: bytes::Bytes,
        max_body: usize,
        own: &OwnPath,
        pow: Option<&PowHeader>,
    ) -> Result<HttpResponse, TransportError> {
        self.post_delivery(base, path, body, max_body, own, pow, None).await
    }

    /// `POST base ‖ path` with a binary body (`application/octet-stream`) and no header from the caller but the proof
    /// of work and the send stamp ([`STAMP_HEADER`], and with it for a private box the stamp key's signature for that
    /// box, [`STAMP_FOR_HEADER`]), each if there is one: the request carries only what every
    /// request of every install carries (the fixed `User-Agent`, `Accept`, `Host` and the length). For an anonymous
    /// delivery, so always on a circuit of its own (`path`, the delivery's). The body is shared, not copied, if it has
    /// to go again. The response may not exceed `max_body`.
    #[allow(clippy::too_many_arguments)]
    pub async fn post_delivery(
        &self,
        base: &BaseUrl,
        path: &str,
        body: bytes::Bytes,
        max_body: usize,
        own: &OwnPath,
        pow: Option<&PowHeader>,
        stamp: Option<(&Stamp, Option<&str>)>,
    ) -> Result<HttpResponse, TransportError> {
        let p = self.prepare(base, path, Isolation::Own(own)).await?;
        let request = with_pow(p.client.post(p.url).header(CONTENT_TYPE, "application/octet-stream").body(body), pow);
        let request = match stamp {
            Some((stamp, None)) => request.header(STAMP_HEADER, stamp.header()),
            Some((stamp, Some(stamp_for))) => {
                request.header(STAMP_HEADER, stamp.header()).header(STAMP_FOR_HEADER, stamp_for)
            }
            None => request,
        };
        send(request, p.left, max_body).await
    }

    /// A fake write of the cover traffic (`crate::mail::cover`): sent exactly as
    /// [`Self::post_delivery`] sends a real one, on the operation's own path, with header values given as text (a fake
    /// stamp and, for a box, its fake signature) instead of a stamp, or the proof of work a real one without a stamp
    /// brings.
    #[allow(clippy::too_many_arguments)]
    pub async fn post_cover(
        &self,
        base: &BaseUrl,
        path: &str,
        body: bytes::Bytes,
        max_body: usize,
        own: &OwnPath,
        pow: Option<&PowHeader>,
        stamp: Option<(&str, Option<&str>)>,
    ) -> Result<HttpResponse, TransportError> {
        let p = self.prepare(base, path, Isolation::Own(own)).await?;
        let request = with_pow(p.client.post(p.url).header(CONTENT_TYPE, "application/octet-stream").body(body), pow);
        let request = match stamp {
            Some((stamp, None)) => request.header(STAMP_HEADER, stamp),
            Some((stamp, Some(stamp_for))) => request.header(STAMP_HEADER, stamp).header(STAMP_FOR_HEADER, stamp_for),
            None => request,
        };
        send(request, p.left, max_body).await
    }

    /// Opens a WebSocket (RFC 6455) of `protocol` to `base ‖ path`, on `isolation`'s circuit, and gives the connection
    /// once the server has accepted it. The frames are the caller's.
    pub async fn websocket(
        &self,
        base: &BaseUrl,
        path: &str,
        protocol: &'static str,
        isolation: Isolation<'_>,
    ) -> Result<reqwest::Upgraded, TransportError> {
        let p = self.prepare(base, path, isolation).await?;
        let started = Instant::now();
        let key = tokio_tungstenite::tungstenite::handshake::client::generate_key();
        let request = p
            .client
            .get(p.url)
            .header(ORIGIN, format!("wss://{}", p.host))
            .header(CONNECTION, "Upgrade")
            .header(UPGRADE, "websocket")
            .header(SEC_WEBSOCKET_VERSION, "13")
            .header(SEC_WEBSOCKET_KEY, &key)
            .header(SEC_WEBSOCKET_PROTOCOL, protocol);
        let opened = async {
            let response = request.send().await.map_err(|e| classify(&e))?;
            if !accepts_websocket(response.status(), response.headers(), &key, protocol) {
                log::warn!("transport: the server did not open the WebSocket (HTTP {})", response.status().as_u16());
                return Err(TransportError::Network);
            }
            response.upgrade().await.map_err(|_| TransportError::Network)
        };
        let opened = match p.left {
            Some(left) => tokio::time::timeout(left, opened).await.unwrap_or(Err(TransportError::Timeout)),
            None => opened.await,
        };
        let way = if p.through_tor { "through Tor" } else { "without Tor" };
        let how = opened.as_ref().map_or_else(ToString::to_string, |_| "open".into());
        log::info!("transport: WebSocket to {} {way}: {how} in {} ms", p.host, started.elapsed().as_millis());
        opened
    }

    /// Whether the server answers `GET base ‖ path` within `within` (through Tor, at least [`TOR_ANSWER_WAIT`],
    /// including the wait for Tor). Any status below 500 counts (404, 405 and 429 too). A 5xx does not: a proxy in
    /// front of a dead service answers 502 or 503. The body is not read. On the circuit of the health checks.
    pub async fn answers(&self, base: &BaseUrl, path: &str, within: Duration) -> bool {
        if base.join(path).is_err() {
            return false;
        }
        let Some(main) = &base.main else { return false };
        let within =
            if self.tor.is_some() && main.place != Place::Loopback { within.max(TOR_ANSWER_WAIT) } else { within };
        let started = Instant::now();
        let Ok((client, origin, _)) = self.target(base, Isolation::HEALTH, within).await else { return false };
        let Ok(url) = origin.join(path) else { return false };
        let left = within.saturating_sub(started.elapsed());
        client.get(url).timeout(left).send().await.is_ok_and(|r| r.status().as_u16() < 500)
    }
}

/// See [`Transport::prepare`].
struct Prepared<'b> {
    client: reqwest::Client,
    url: Url,
    host: &'b str,
    left: Option<Duration>,
    through_tor: bool,
}

/// Adds the proof-of-work header when there is one.
fn with_pow(request: reqwest::RequestBuilder, pow: Option<&PowHeader>) -> reqwest::RequestBuilder {
    match pow {
        Some(pow) => request.header(POW_HEADER, pow.as_str()),
        None => request,
    }
}

/// Sends `request`, within `left` if given (else the client's own total deadline).
async fn send(
    request: reqwest::RequestBuilder,
    left: Option<Duration>,
    max_body: usize,
) -> Result<HttpResponse, TransportError> {
    let request = match left {
        Some(left) => request.timeout(left),
        None => request,
    };
    let response = request.send().await.map_err(|e| classify(&e))?;
    read_response(response, max_body).await
}

/// Before headers arrive: deadline expired or network failure.
fn classify(error: &reqwest::Error) -> TransportError {
    if error.is_timeout() { TransportError::Timeout } else { TransportError::Network }
}

/// Whether the server took the WebSocket asked for with `key` (RFC 6455 §4.1), with that protocol.
fn accepts_websocket(status: StatusCode, headers: &HeaderMap, key: &str, protocol: &str) -> bool {
    let says = |name: &HeaderName, value: &str| {
        let mut words = header_text(headers, name).unwrap_or_default().split(',');
        words.any(|word| word.trim().eq_ignore_ascii_case(value))
    };
    let accepted = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
    status == StatusCode::SWITCHING_PROTOCOLS
        && says(&UPGRADE, "websocket")
        && says(&CONNECTION, "upgrade")
        && header_text(headers, &SEC_WEBSOCKET_ACCEPT) == Some(accepted.as_str())
        && header_text(headers, &SEC_WEBSOCKET_PROTOCOL) == Some(protocol)
}

fn header_text<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn header_date(headers: &HeaderMap) -> Option<u64> {
    let time = httpdate::parse_http_date(header_text(headers, &DATE)?).ok()?;
    time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// `Retry-After` seconds; a huge value is clamped to [`MAX_RETRY_AFTER`].
fn header_retry_after(headers: &HeaderMap) -> Option<u64> {
    let text = header_text(headers, &RETRY_AFTER)?;
    let all_digits = !text.is_empty() && text.bytes().all(|c| c.is_ascii_digit());
    all_digits.then(|| text.parse().unwrap_or(u64::MAX).min(MAX_RETRY_AFTER))
}

async fn read_response(mut response: reqwest::Response, max_body: usize) -> Result<HttpResponse, TransportError> {
    if response.content_length().is_some_and(|n| n > max_body as u64) {
        return Err(TransportError::TooLarge);
    }
    let (date, retry_after) = (header_date(response.headers()), header_retry_after(response.headers()));
    let status = response.status().as_u16();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| TransportError::Interrupted)? {
        if chunk.len() > max_body - body.len() {
            return Err(TransportError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(HttpResponse { status, date, retry_after, body })
}

#[cfg(test)]
mod tests;
