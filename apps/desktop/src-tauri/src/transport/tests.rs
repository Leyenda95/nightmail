use super::*;
use crate::mail::test_server::{Length, Reply, TestServer};
use crate::tor::testing::{self, LocalNetwork};

/// A well-formed version 3 onion name (56 base32 characters).
const ONION_HOST: &str = "nightmailtestonionaddressforthetransporttestsonlyaaaaaaa.onion";

fn transport() -> Transport {
    Transport::direct(&TransportConfig::default()).unwrap()
}

fn quick_transport() -> Transport {
    Transport::direct(&TransportConfig { total_timeout: Duration::from_millis(300), ..TransportConfig::default() })
        .unwrap()
}

#[test]
fn base_urls_accepted() {
    for (text, host) in [
        ("http://127.0.0.1:8080", "127.0.0.1:8080"),
        ("http://127.1.2.3:3000/", "127.1.2.3:3000"),
        ("https://localhost:3000/", "localhost:3000"),
        ("http://[::1]:8443", "[::1]:8443"),
        ("https://Mail.Example:443/", "mail.example"),
        // An onion address: `http://` is enough, Tor encrypts it end to end.
        (&format!("http://{ONION_HOST}"), ONION_HOST),
        (&format!("https://{}/", ONION_HOST.to_uppercase()), ONION_HOST),
    ] {
        assert_eq!(BaseUrl::parse(text).unwrap().host(), host, "{text}");
    }
}

#[test]
fn base_urls_rejected() {
    for text in [
        "http://mail.example",
        // `http://` only to literal loopback IPs: the name `localhost` is resolved by the OS.
        "http://localhost:3000",
        "http://LOCALHOST:3000",
        "http://localhost.:3000",
        "http://10.0.0.1:8080",
        "https://mail.example/api",
        "https://mail.example/?a=1",
        "https://mail.example/#x",
        "https://user@mail.example",
        "https://u:p@mail.example",
        "ftp://127.0.0.1",
        "http://mail_server:8080",
        "no es una url",
        "file:///etc/passwd",
        // Only well-formed version 3 onion names get `http://`: not short (v2) ones, nor a 1, nor subdomains.
        "http://expyuzz4wqqyqhjn.onion",
        "http://nightmailtestonionaddressforthetransporttestsonlyaaaaaa.onion",
        "http://nightmailtestonionaddressforthetransporttestsonlyaaaaa1.onion",
        "http://www.nightmailtestonionaddressforthetransporttestsonlyaaaaaaa.onion",
        "http://nightmailtestonionaddressforthetransporttestsonlyaaaaaaa.onion/api",
        // Nor https: anything in the onion domain that is not a v3 name is refused, never taken for clearnet (which,
        // without Tor by the user's choice, would go straight out and ask this machine's resolver for it).
        "https://www.nightmailtestonionaddressforthetransporttestsonlyaaaaaaa.onion",
        "https://nightmailtestonionaddressforthetransporttestsonlyaaaaaaa.onion.",
        "https://expyuzz4wqqyqhjn.onion",
        "https://malformed.ONION",
    ] {
        assert_eq!(BaseUrl::parse(text), Err(TransportError::BadUrl), "{text}");
    }
}

#[test]
fn paths_are_sent_exactly_or_rejected() {
    let base = BaseUrl::parse("http://127.0.0.1:8080").unwrap();
    assert_eq!(base.join("/v1/time?since=0").unwrap().as_str(), "http://127.0.0.1:8080/v1/time?since=0");
    for path in ["v1/time", "/a/../b", "/a/./b", "/a#b", "/a b", "", "@evil.example/"] {
        assert_eq!(base.join(path), Err(TransportError::BadUrl), "{path:?}");
    }
}

#[test]
fn tls_has_no_session_resumption_and_only_http1() {
    for verifier in [Verifier::Platform, Verifier::Bundled] {
        let config = tls_config(verifier).unwrap();
        assert_eq!(config.alpn_protocols, [b"http/1.1".to_vec()]);
        let resumption = format!("{:?}", config.resumption);
        assert!(resumption.contains("NoClientSessionStorage") && resumption.contains("Disabled"), "{resumption}");
    }
}

#[test]
fn the_bundled_roots_are_mozillas_list_inside_the_binary() {
    // Nothing to fetch, and nothing the system checks by itself over the network.
    assert!(bundled_roots().len() > 100, "{}", bundled_roots().len());
}

#[tokio::test]
async fn tor_clients_check_certificates_against_the_bundled_roots() {
    let (tor, _) = testing::tor("127.0.0.1:9".parse().unwrap(), true).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    let used = format!("{:?}", transport.tor.as_ref().unwrap().tls);
    assert_eq!(used, format!("{:?}", tls_config(Verifier::Bundled).unwrap()));
    assert_ne!(used, format!("{:?}", tls_config(Verifier::Platform).unwrap()), "not the system's verifier");
    tor.shutdown();
}

#[tokio::test]
async fn get_returns_status_body_and_headers() {
    let server = TestServer::start(|_| {
        Reply::new(429).header("Date", "Sun, 06 Nov 1994 08:49:37 GMT").header("Retry-After", "7").body("busy")
    })
    .await;
    let response =
        transport().get(&server.base, "/x", &[("NightMail-Nonce", "ab")], 64, Isolation::Fresh).await.unwrap();
    assert_eq!(
        response,
        HttpResponse { status: 429, date: Some(784_111_777), retry_after: Some(7), body: b"busy".to_vec() }
    );
    let request = &server.requests()[0];
    assert_eq!((request.method.as_str(), request.target.as_str()), ("GET", "/x"));
    assert_eq!(request.header("nightmail-nonce"), Some("ab"));
    assert_eq!(request.header("user-agent"), Some(USER_AGENT));
}

#[tokio::test]
async fn answers_is_a_reply_below_500_in_time() {
    let within = Duration::from_millis(300);
    let server = TestServer::start(|r| match r.target.as_str() {
        "/lento" => Reply::hang(),
        "/proxy" => Reply::new(502),
        "/ocupado" => Reply::new(503),
        "/limite" => Reply::new(429),
        _ => Reply::new(405),
    })
    .await;
    assert!(transport().answers(&server.base, "/v1/relay", within).await, "a 405 also counts as answering");
    assert!(transport().answers(&server.base, "/limite", within).await, "a 429 is a live service");
    assert!(!transport().answers(&server.base, "/proxy", within).await, "a proxy with the service down");
    assert!(!transport().answers(&server.base, "/ocupado", within).await);
    assert!(!transport().answers(&server.base, "/lento", within).await, "no answer in time");
    assert!(!transport().answers(&server.base, "sin-barra", within).await);
    // A port nobody listens on, rather than one just freed: another test's server may be given that one meanwhile.
    let closed = BaseUrl::parse("http://127.0.0.1:9").unwrap();
    assert!(!transport().answers(&closed, "/v1/time", within).await, "connection refused");
    let request = &server.requests()[0];
    assert_eq!((request.method.as_str(), request.target.as_str()), ("GET", "/v1/relay"));
}

/// A server the network has no address for yet: nothing is ever sent, every request fails as `NoServer` and it never
/// answers, as a server that is down.
#[tokio::test]
async fn an_unset_server_sends_nothing_and_never_answers() {
    let unset = BaseUrl::unset();
    assert!(!unset.is_set() && unset.host().is_empty());
    assert!(BaseUrl::parse("https://mail.example").unwrap().is_set());
    let t = quick_transport();
    assert_eq!(t.get(&unset, "/v1/time", &[], 64, Isolation::Fresh).await, Err(TransportError::NoServer));
    assert_eq!(
        t.post_json(&unset, "/v1/relay", b"{}".to_vec(), 64, Isolation::Fresh, None).await,
        Err(TransportError::NoServer)
    );
    assert_eq!(t.post_bytes(&unset, "/v1/deliver", vec![1].into(), 64, &own_path(), None).await, Err(TransportError::NoServer));
    assert!(!t.answers(&unset, "/v1/time", Duration::from_secs(1)).await);
    assert_eq!(BaseUrl::unset(), unset);
}

#[tokio::test]
async fn post_json_sends_the_body() {
    let server = TestServer::start(|_| Reply::new(202).body("{}")).await;
    let response =
        transport().post_json(&server.base, "/v1/relay", b"{\"a\":1}".to_vec(), 64, Isolation::Fresh, None).await.unwrap();
    assert_eq!((response.status, response.body), (202, b"{}".to_vec()));
    let request = &server.requests()[0];
    assert_eq!((request.method.as_str(), request.body.as_slice()), ("POST", &b"{\"a\":1}"[..]));
    assert_eq!(request.header("content-type"), Some("application/json"));
    let bad = transport().post_json(&server.base, "relay", Vec::new(), 64, Isolation::Fresh, None).await;
    assert_eq!(bad, Err(TransportError::BadUrl));
}

#[tokio::test]
async fn retry_after_is_clamped_and_malformed_headers_ignored() {
    for (value, expected) in [
        ("18446744073709551615", Some(MAX_RETRY_AFTER)),
        ("99999999999999999999999", Some(MAX_RETRY_AFTER)),
        ("3601", Some(MAX_RETRY_AFTER)),
        ("pronto", None),
        ("-1", None),
        ("", None),
    ] {
        let server =
            TestServer::start(move |_| Reply::new(429).header("Date", "ayer").header("Retry-After", value)).await;
        let response = transport().get(&server.base, "/", &[], 64, Isolation::Fresh).await.unwrap();
        assert_eq!((response.date, response.retry_after), (None, expected), "{value:?}");
    }
}

#[tokio::test]
async fn each_request_uses_its_own_connection_without_cookies_even_if_the_server_keeps_it_alive() {
    let server = TestServer::start(|_| Reply::new(200).header("Set-Cookie", "id=1").body("ok")).await;
    let transport = transport();
    for _ in 0..3 {
        transport.get(&server.base, "/", &[], 64, Isolation::Fresh).await.unwrap();
        transport.post_json(&server.base, "/", b"{}".to_vec(), 64, Isolation::Fresh, None).await.unwrap();
    }
    assert_eq!(server.connection_count(), 6);
    assert!(server.requests().iter().all(|r| r.header("cookie").is_none() && r.header("referer").is_none()));
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let server = TestServer::start(|_| Reply::new(302).header("Location", "/otra")).await;
    let response = transport().get(&server.base, "/", &[], 64, Isolation::Fresh).await.unwrap();
    assert_eq!(response.status, 302);
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn declared_length_above_the_limit_is_rejected_before_reading() {
    let server = TestServer::start(|_| Reply::new(200).length(Length::Declared(1 << 30))).await;
    assert_eq!(transport().get(&server.base, "/", &[], 1024, Isolation::Fresh).await, Err(TransportError::TooLarge));
}

#[tokio::test]
async fn streamed_body_above_the_limit_is_cut() {
    let server = TestServer::start(|_| Reply::new(200).body(vec![7u8; 5000]).length(Length::Missing)).await;
    let transport = transport();
    assert_eq!(transport.get(&server.base, "/", &[], 4999, Isolation::Fresh).await, Err(TransportError::TooLarge));
    assert_eq!(transport.get(&server.base, "/", &[], 5000, Isolation::Fresh).await.unwrap().body.len(), 5000);
}

#[tokio::test]
async fn total_timeout_applies_before_the_headers() {
    let server = TestServer::start(|_| Reply::hang()).await;
    assert_eq!(quick_transport().get(&server.base, "/", &[], 64, Isolation::Fresh).await, Err(TransportError::Timeout));
}

#[tokio::test]
async fn total_timeout_while_reading_the_body_is_an_interrupted_reply() {
    // Headers arrived, so the server answered: this is not a "no response" timeout.
    let server = TestServer::start(|_| Reply::new(200).body("abc").length(Length::Declared(100)).stall()).await;
    assert_eq!(
        quick_transport().get(&server.base, "/", &[], 1000, Isolation::Fresh).await,
        Err(TransportError::Interrupted)
    );
}

#[tokio::test]
async fn body_cut_by_the_server_is_interrupted() {
    let server = TestServer::start(|_| Reply::new(200).body("abc").length(Length::Declared(100))).await;
    assert_eq!(transport().get(&server.base, "/", &[], 1000, Isolation::Fresh).await, Err(TransportError::Interrupted));
}

#[tokio::test]
async fn connection_refused_is_a_network_error() {
    // A bound port with no `listen()`: the OS refuses the connection, and while the socket lives no parallel test
    // server can be handed the same ephemeral port (dropping a listener used to free it).
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let base = BaseUrl::parse(&format!("http://127.0.0.1:{}", reserved.local_addr().unwrap().port())).unwrap();
    assert_eq!(transport().get(&base, "/", &[], 64, Isolation::Fresh).await, Err(TransportError::Network));
    drop(reserved);
}

#[tokio::test]
async fn bad_path_never_reaches_the_network() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    assert_eq!(transport().get(&server.base, "/a/../b", &[], 64, Isolation::Fresh).await, Err(TransportError::BadUrl));
    assert_eq!(server.connection_count(), 0);
}

#[test]
fn errors_have_fixed_messages() {
    assert_eq!(TransportError::BadUrl.to_string(), "server address not allowed");
    assert_eq!(TransportError::Network.to_string(), "network error");
    assert_eq!(TransportError::Timeout.to_string(), "the server did not answer in time");
    assert_eq!(TransportError::TooLarge.to_string(), "response too large");
    assert_eq!(TransportError::Interrupted.to_string(), "response cut short");
}

/// Over `https` real TLS is spoken: against a server that does not speak it, the connection fails rather than
/// falling back to HTTP. A test with a real certificate would need a TLS test server (rcgen); not done yet.
#[tokio::test]
async fn https_really_uses_tls() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    let port = server.base.host().rsplit(':').next().unwrap().to_owned();
    let base = BaseUrl::parse(&format!("https://localhost:{port}")).unwrap();
    assert_eq!(transport().get(&base, "/", &[], 64, Isolation::Fresh).await, Err(TransportError::Network));
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn compressed_bodies_are_not_requested_nor_decoded() {
    let server = TestServer::start(|_| Reply::new(200).header("Content-Encoding", "gzip").body("no-gzip")).await;
    let response = transport().get(&server.base, "/", &[], 64, Isolation::Fresh).await.unwrap();
    assert_eq!(response.body, b"no-gzip");
    assert_eq!(server.requests()[0].header("accept-encoding"), None);
}

// --- Through Tor ---------------------------------------------------------------------------------------------------

/// The test server's address, for the stand-in Tor network to send every connection to.
fn address_of(server: &TestServer) -> std::net::SocketAddr {
    server.base.host().parse().unwrap()
}

/// The same server, named by an onion address (reached through the stand-in Tor network).
fn onion() -> BaseUrl {
    BaseUrl::parse(&format!("http://{ONION_HOST}")).unwrap()
}

/// Short deadlines: a Tor that never connects is given up on quickly.
const QUICK_TOR: TransportConfig = TransportConfig {
    total_timeout: Duration::from_secs(10),
    connect_timeout: Duration::from_millis(200),
    tor_wait: Duration::from_millis(200),
};

/// A path of its own, as `Transport::own_path` makes it (the transport is not needed for that).
fn own_path() -> OwnPath {
    OwnPath::new()
}

#[test]
fn an_own_path_keeps_the_route_of_its_first_request() {
    let path = own_path();
    assert!(path.keeps(ROUTE_DIRECT));
    assert!(path.keeps(ROUTE_DIRECT));
    assert!(!path.keeps(ROUTE_TOR), "a seed got straight out never goes through Tor");
    let path = own_path();
    assert!(path.keeps(ROUTE_TOR));
    assert!(!path.keeps(ROUTE_DIRECT));
}

fn tokens(network: &LocalNetwork) -> Vec<arti_client::IsolationToken> {
    network.connections.lock().unwrap().iter().map(|c| c.2).collect()
}

#[tokio::test]
async fn through_tor_an_own_path_is_one_circuit_for_its_requests_and_shared_with_nothing_else() {
    let server = TestServer::start(|_| Reply::new(200).body("{}")).await;
    let (tor, network) = testing::tor(address_of(&server), true).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    let base = onion();
    let (one, two) = (transport.own_path(), transport.own_path());
    transport.get(&base, "/v1/pow", &[], 64, Isolation::Own(&one)).await.unwrap();
    transport.post_bytes(&base, "/v1/deliver", vec![1].into(), 64, &one, None).await.unwrap();
    transport.post_bytes(&base, "/v1/deliver", vec![1].into(), 64, &two, None).await.unwrap();
    transport.post_json(&base, "/v1/relay", b"{}".to_vec(), 64, Isolation::Own(&one), None).await.unwrap();
    transport.get(&base, "/v1/time", &[], 64, Isolation::Fresh).await.unwrap();
    let t = tokens(&network);
    assert_eq!(t.len(), 5);
    assert_eq!((t[0], t[0]), (t[1], t[3]), "one path: the query, the delivery and anything else of it");
    assert_ne!(t[0], t[2], "another operation's path");
    assert!(t[4] != t[0] && t[4] != t[2], "a fresh request shares neither");
    tor.shutdown();
}

#[tokio::test]
async fn the_proof_of_work_header_is_the_only_one_a_caller_adds() {
    let server = TestServer::start(|_| Reply::new(200).body("{}")).await;
    let challenge = crate::pow::Challenge::parse(&serde_json::json!({ "v": 1, "seed": "01".repeat(32), "effort": 1, "ttlS": 600 }))
        .unwrap();
    let header = crate::pow::solve(challenge, Instant::now() + Duration::from_secs(30)).await.unwrap();
    let t = transport();
    t.post_bytes(&server.base, "/v1/deliver", vec![1].into(), 64, &own_path(), Some(&header)).await.unwrap();
    t.post_json(&server.base, "/v1/relay", b"{}".to_vec(), 64, Isolation::Fresh, Some(&header)).await.unwrap();
    t.post_bytes(&server.base, "/v1/deliver", vec![1].into(), 64, &own_path(), None).await.unwrap();
    let requests = server.requests();
    assert_eq!(requests[0].header("nightmail-pow"), Some(header.as_str()));
    assert_eq!(requests[1].header("nightmail-pow"), Some(header.as_str()));
    assert_eq!(requests[2].header("nightmail-pow"), None);
}

#[tokio::test]
async fn through_tor_each_mailbox_keeps_its_own_circuit_and_a_fresh_one_is_never_shared() {
    let server = TestServer::start(|_| Reply::new(200).body("ok")).await;
    let (tor, network) = testing::tor(address_of(&server), true).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    let base = onion();
    let mailbox = |detail| Isolation::Path("mailbox", detail);
    for isolation in [mailbox("a"), mailbox("b"), mailbox("a"), Isolation::Fresh, Isolation::Fresh] {
        let response = transport.get(&base, "/v1/time", &[], 64, isolation).await.unwrap();
        assert_eq!(response.body, b"ok");
    }
    transport.post_bytes(&base, "/v1/deliver", vec![1].into(), 64, &own_path(), None).await.unwrap();
    let t = tokens(&network);
    assert_eq!(t.len(), 6, "every request went through Tor");
    assert_eq!(t[0], t[2], "the same mailbox shares its circuit");
    assert_ne!(t[0], t[1], "another mailbox never does");
    for fresh in 3..6 {
        assert!(t.iter().enumerate().all(|(i, other)| i == fresh || *other != t[fresh]), "request {fresh} alone");
    }
    // Tor is asked for the onion name itself (resolved inside Tor), and the server sees it as the Host.
    let connections = network.connections.lock().unwrap().clone();
    assert!(connections.iter().all(|(host, port, _)| (host.as_str(), *port) == (ONION_HOST, 80)));
    assert!(server.requests().iter().all(|r| r.header("host") == Some(ONION_HOST)));
    tor.shutdown();
}

#[tokio::test]
async fn two_profiles_never_share_a_circuit_even_for_the_same_function() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    let (tor, network) = testing::tor(address_of(&server), true).await;
    for profile in ["profile-1", "profile-2"] {
        let transport = Transport::tor(Arc::clone(&tor), profile, QUICK_TOR).unwrap();
        assert!(transport.answers(&onion(), "/v1/time", Duration::from_secs(5)).await);
        assert!(transport.answers(&onion(), "/v1/relay", Duration::from_secs(5)).await);
    }
    let t = tokens(&network);
    assert_eq!(t[0], t[1], "one profile's health checks share their circuit");
    assert_ne!(t[0], t[2], "another profile has its own");
    tor.shutdown();
}

/// Tor not connected: nothing leaves, not even a name lookup, and the caller learns why. The clock is paused, so the
/// health check's longer wait through Tor takes no real time.
#[tokio::test(start_paused = true)]
async fn while_tor_is_not_ready_nothing_goes_out() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    let (tor, network) = testing::tor(address_of(&server), false).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    for base in [onion(), BaseUrl::parse("https://mail.example").unwrap()] {
        assert_eq!(transport.get(&base, "/v1/time", &[], 64, Isolation::Fresh).await, Err(TransportError::NoTor));
        let posted = transport.post_json(&base, "/v1/relay", b"{}".to_vec(), 64, Isolation::Fresh, None).await;
        assert_eq!(posted, Err(TransportError::NoTor));
        assert_eq!(transport.post_bytes(&base, "/v1/deliver", vec![1].into(), 64, &own_path(), None).await, Err(TransportError::NoTor));
        assert!(!transport.answers(&base, "/v1/time", Duration::from_secs(5)).await);
    }
    assert!(network.connections.lock().unwrap().is_empty());
    assert_eq!(server.connection_count(), 0);
    tor.shutdown();
}

#[tokio::test]
async fn a_request_made_while_tor_connects_goes_through_tor_once_it_is_ready() {
    let server = TestServer::start(|_| Reply::new(200).body("ok")).await;
    let release = Arc::new(tokio::sync::Notify::new());
    let (tor, network) = testing::tor_released_by(address_of(&server), Arc::clone(&release)).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", TransportConfig::TOR).unwrap();
    let request = tokio::spawn(async move { transport.get(&onion(), "/v1/time", &[], 64, Isolation::Fresh).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!request.is_finished(), "waiting for Tor");
    assert_eq!(server.connection_count(), 0);
    release.notify_one();
    assert_eq!(request.await.unwrap().unwrap().body, b"ok");
    assert_eq!(network.connections.lock().unwrap().len(), 1, "through Tor");
    tor.shutdown();
}

/// The total deadline counts the wait for Tor: one deadline for the whole request.
#[tokio::test]
async fn the_wait_for_tor_counts_against_the_total_deadline() {
    let server = TestServer::start(|_| Reply::hang()).await;
    let release = Arc::new(tokio::sync::Notify::new());
    let (tor, _) = testing::tor_released_by(address_of(&server), Arc::clone(&release)).await;
    let config = TransportConfig {
        total_timeout: Duration::from_millis(1000),
        connect_timeout: Duration::from_secs(5),
        tor_wait: Duration::from_secs(5),
    };
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", config).unwrap();
    let started = Instant::now();
    let request = tokio::spawn(async move { transport.get(&onion(), "/v1/time", &[], 64, Isolation::Fresh).await });
    tokio::time::sleep(Duration::from_millis(600)).await;
    release.notify_one();
    assert_eq!(request.await.unwrap(), Err(TransportError::Timeout));
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(1400), "{elapsed:?}: not 600 ms more than the total");
    tor.shutdown();
}

/// An onion service under attack asks for a proof of work before the connection opens; the bridge answers only then.
/// The connect deadline covers it, the (shorter) wait for Tor to be ready does not.
#[tokio::test]
async fn a_slow_onion_connection_is_not_cut_by_the_wait_for_tor() {
    let server = TestServer::start(|_| Reply::new(200).body("ok")).await;
    let (tor, network) = testing::tor(address_of(&server), true).await;
    *network.connect_delay.lock().unwrap() = Duration::from_millis(800);
    let config = TransportConfig {
        total_timeout: Duration::from_secs(10),
        connect_timeout: Duration::from_secs(5),
        tor_wait: Duration::from_millis(200),
    };
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", config).unwrap();
    let response = transport.get(&onion(), "/v1/time", &[], 64, Isolation::Fresh).await;
    assert_eq!(response.unwrap().body, b"ok");
    tor.shutdown();
}

/// A connection that takes longer than the connect deadline fails at the deadline: nothing waits for ever.
#[tokio::test]
async fn a_connection_slower_than_the_connect_deadline_fails_in_time() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    let (tor, network) = testing::tor(address_of(&server), true).await;
    *network.connect_delay.lock().unwrap() = Duration::from_secs(5);
    let config = TransportConfig {
        total_timeout: Duration::from_secs(10),
        connect_timeout: Duration::from_millis(300),
        tor_wait: Duration::from_millis(200),
    };
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", config).unwrap();
    let started = Instant::now();
    let response = transport.get(&onion(), "/v1/time", &[], 64, Isolation::Fresh).await;
    assert_eq!(response, Err(TransportError::Timeout));
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    tor.shutdown();
}

/// "Connect without Tor this time" (the user's choice): a public server is reached by the direct client, never
/// through the bridge. `.invalid` never resolves, so the direct attempt fails on this machine with a network error.
#[tokio::test]
async fn without_tor_by_the_users_choice_a_public_server_is_reached_directly() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    let (tor, network) = testing::tor(address_of(&server), false).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    assert!(transport.connect_without_tor_this_time());
    let base = BaseUrl::parse("https://nightmail.invalid").unwrap();
    assert_eq!(transport.get(&base, "/v1/time", &[], 64, Isolation::Fresh).await, Err(TransportError::Network));
    assert!(network.connections.lock().unwrap().is_empty(), "not through Tor");
    tor.shutdown();
}

#[tokio::test]
async fn a_request_waiting_for_tor_never_reaches_an_onion_directly_even_by_the_users_choice() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    let (tor, network) = testing::tor(address_of(&server), false).await;
    let transport = Arc::new(Transport::tor(Arc::clone(&tor), "profile-1", TransportConfig::TOR).unwrap());
    let waiting = Arc::clone(&transport);
    let request = tokio::spawn(async move { waiting.get(&onion(), "/v1/time", &[], 64, Isolation::Fresh).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!request.is_finished(), "waiting for Tor");
    // Only the user's choice moves it on here (this stand-in never connects): an onion with no clearnet name still
    // never goes out directly.
    assert!(transport.connect_without_tor_this_time());
    assert_eq!(request.await.unwrap(), Err(TransportError::NoTor));
    assert!(network.connections.lock().unwrap().is_empty());
    assert_eq!(server.connection_count(), 0);
    tor.shutdown();
}

/// A clearnet name that never resolves (`.invalid`): a direct attempt to it fails on this machine.
const CLEARNET: &str = "https://correo.nightmail.invalid";

/// The same onion server as [`onion`], with a clearnet name for when its profile goes without Tor.
fn onion_with_clearnet() -> BaseUrl {
    BaseUrl::with_clearnet(&format!("http://{ONION_HOST}"), CLEARNET).unwrap()
}

/// The host a signed request was signed for, and the request's outcome.
async fn signed_get(transport: &Transport, base: &BaseUrl) -> (Option<String>, Result<HttpResponse, TransportError>) {
    let signed_for = Mutex::new(None);
    let sign = |host: &str| {
        *signed_for.lock().unwrap() = Some(host.to_owned());
        Ok::<_, TransportError>(vec![("NightMail-Signature", format!("for {host}"))])
    };
    let outcome = transport.get_signed(base, "/v1/box/x", sign, 64, Isolation::Path("mailbox", "x")).await;
    (signed_for.into_inner().unwrap(), outcome)
}

#[test]
fn only_an_onion_server_has_a_clearnet_name_and_it_is_a_public_https_name() {
    let onion = format!("http://{ONION_HOST}");
    let base = BaseUrl::with_clearnet(&onion, "https://Correo.Example").unwrap();
    assert_eq!((base.host(), base.clearnet_host()), (ONION_HOST, Some("correo.example")));
    for (main, clearnet) in [
        // The usual address must be an onion address.
        ("https://mail.example", "https://correo.example"),
        ("http://127.0.0.1:8787", "https://correo.example"),
        // The clearnet name: `https://`, never an onion address, never this machine.
        (onion.as_str(), "http://correo.example"),
        (onion.as_str(), onion.as_str()),
        (onion.as_str(), "https://127.0.0.1"),
        (onion.as_str(), "https://correo.example/api"),
    ] {
        assert_eq!(BaseUrl::with_clearnet(main, clearnet), Err(TransportError::BadUrl), "{main} {clearnet}");
    }
    let records = [
        crate::network::Server::at("http://127.0.0.1:8787"),
        crate::network::Server { address: crate::network::PREPROD_MAIL_API_ONION, clearnet: Some(CLEARNET) },
    ];
    assert_eq!(BaseUrl::of(&records[0]).unwrap().clearnet_host(), None);
    assert_eq!(BaseUrl::of(&records[1]).unwrap().clearnet_host(), Some("correo.nightmail.invalid"));
}

/// Which address is used, and how: through Tor always the onion address (never the clearnet name); without Tor by the
/// user's choice the clearnet name, by the direct client; neither, nothing.
#[tokio::test]
async fn the_clearnet_name_is_used_only_without_tor_and_the_onion_only_through_it() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    let base = onion_with_clearnet();
    // Tor ready: the onion address through Tor, even if the profile had chosen to go without Tor before.
    let (tor, _) = testing::tor(address_of(&server), true).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    assert!(!transport.connect_without_tor_this_time(), "Tor is ready: nothing to choose");
    let (_, origin, _) = transport.target(&base, Isolation::Fresh, Duration::ZERO).await.unwrap();
    assert_eq!(origin.host, ONION_HOST);
    tor.shutdown();
    // Tor not ready: nothing, until the user chooses; then the clearnet name.
    let (tor, _) = testing::tor(address_of(&server), false).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    let nothing = transport.target(&base, Isolation::Fresh, Duration::from_millis(30)).await;
    assert_eq!(nothing.map(|(_, origin, _)| origin.host.clone()), Err(TransportError::NoTor));
    assert!(transport.connect_without_tor_this_time());
    let (_, origin, _) = transport.target(&base, Isolation::Fresh, Duration::ZERO).await.unwrap();
    assert_eq!((origin.host.as_str(), origin.place), ("correo.nightmail.invalid", Place::Public));
    tor.shutdown();
}

/// Without Tor, a signed request is signed for the clearnet name it goes to, straight from this machine; never through
/// Tor and never to the onion address.
#[tokio::test]
async fn without_tor_a_signed_request_names_the_clearnet_host_it_goes_to() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    let (tor, network) = testing::tor(address_of(&server), false).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    assert!(transport.connect_without_tor_this_time());
    let (signed_for, outcome) = signed_get(&transport, &onion_with_clearnet()).await;
    assert_eq!(signed_for.as_deref(), Some("correo.nightmail.invalid"));
    assert_eq!(outcome, Err(TransportError::Network), "tried directly: the name does not resolve");
    assert!(network.connections.lock().unwrap().is_empty(), "not through Tor");
    assert_eq!(server.connection_count(), 0);
    tor.shutdown();
}

/// The choice belongs to the profile that made it: another profile on the same Tor keeps waiting for Tor, sends
/// nothing, and is never told it goes without Tor.
#[tokio::test]
async fn going_without_tor_in_one_profile_leaves_the_others_on_tor() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    let (tor, network) = testing::tor(address_of(&server), false).await;
    let a = Transport::tor(Arc::clone(&tor), "profile-a", QUICK_TOR).unwrap();
    let b = Transport::tor(Arc::clone(&tor), "profile-b", QUICK_TOR).unwrap();
    assert!(a.connect_without_tor_this_time());
    assert_eq!((a.without_tor(), b.without_tor()), (true, false));
    let (signed_for, outcome) = signed_get(&a, &onion_with_clearnet()).await;
    assert_eq!((signed_for.as_deref(), outcome), (Some("correo.nightmail.invalid"), Err(TransportError::Network)));
    let (signed_for, outcome) = signed_get(&b, &onion_with_clearnet()).await;
    assert_eq!((signed_for, outcome), (None, Err(TransportError::NoTor)), "B is not even signed: nothing to send");
    let public = BaseUrl::parse(CLEARNET).unwrap();
    assert_eq!(b.get(&public, "/", &[], 64, Isolation::Fresh).await, Err(TransportError::NoTor), "nor a public name");
    assert!(network.connections.lock().unwrap().is_empty());
    assert_eq!(server.connection_count(), 0);
    tor.shutdown();
}

/// As soon as Tor is ready, the profile that went without it goes through Tor again by itself: the next request
/// goes to the onion address through Tor, signed for it, and the choice is gone.
#[tokio::test]
async fn once_tor_is_ready_a_profile_without_tor_goes_through_tor_again() {
    let server = TestServer::start(|_| Reply::new(200).body("ok")).await;
    let release = Arc::new(tokio::sync::Notify::new());
    let (tor, network) = testing::tor_released_by(address_of(&server), Arc::clone(&release)).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    assert!(transport.connect_without_tor_this_time());
    let (signed_for, _) = signed_get(&transport, &onion_with_clearnet()).await;
    assert_eq!(signed_for.as_deref(), Some("correo.nightmail.invalid"), "without Tor meanwhile");
    release.notify_one();
    let mut states = tor.subscribe();
    let ready = states.wait_for(|s| *s == crate::tor::TorState::Ready);
    tokio::time::timeout(Duration::from_secs(5), ready).await.unwrap().unwrap();
    assert!(!transport.without_tor(), "the choice is gone");
    let (signed_for, outcome) = signed_get(&transport, &onion_with_clearnet()).await;
    assert_eq!(signed_for.as_deref(), Some(ONION_HOST), "signed for the onion address");
    assert_eq!(outcome.unwrap().body, b"ok");
    let connections = network.connections.lock().unwrap().clone();
    assert_eq!(connections.len(), 1, "through Tor");
    assert_eq!((connections[0].0.as_str(), connections[0].1), (ONION_HOST, 80));
    let request = &server.requests()[0];
    assert_eq!(request.header("host"), Some(ONION_HOST));
    assert_eq!(request.header("nightmail-signature"), Some(format!("for {ONION_HOST}").as_str()));
    tor.shutdown();
}

/// The choice is never saved: a new start of the app (a new Tor, new transports) goes through Tor, or waits for it.
#[tokio::test]
async fn a_restart_forgets_going_without_tor() {
    let server = TestServer::start(|_| Reply::new(200)).await;
    let (tor, _) = testing::tor(address_of(&server), false).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    assert!(transport.connect_without_tor_this_time());
    tor.shutdown();
    drop(transport);
    let (tor, network) = testing::tor(address_of(&server), false).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    assert!(!transport.without_tor());
    let (signed_for, outcome) = signed_get(&transport, &onion_with_clearnet()).await;
    assert_eq!((signed_for, outcome), (None, Err(TransportError::NoTor)));
    assert!(network.connections.lock().unwrap().is_empty());
    assert_eq!(server.connection_count(), 0);
    tor.shutdown();
}

/// The local test network: its servers are on this machine and are reached directly, even with Tor not connected
/// (Tor still runs, exactly as on any other network).
#[tokio::test]
async fn servers_on_this_machine_are_reached_directly() {
    let server = TestServer::start(|_| Reply::new(200).body("local")).await;
    let (tor, network) = testing::tor(address_of(&server), false).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    let response = transport.get(&server.base, "/v1/time", &[], 64, Isolation::Fresh).await.unwrap();
    assert_eq!(response.body, b"local");
    assert!(transport.answers(&server.base, "/v1/time", Duration::from_secs(5)).await);
    assert!(network.connections.lock().unwrap().is_empty(), "not through Tor");
    tor.shutdown();
}

/// The real thing, by hand only (it joins the Tor network):
/// `cargo test real_tor_transport -- --ignored --nocapture`. An HTTPS request through Tor, checked against the
/// bundled roots, to the Tor Project's own check.
#[tokio::test]
#[ignore = "joins the real Tor network"]
async fn real_tor_transport_reaches_https_through_tor() {
    let dir = tempfile::tempdir().unwrap();
    let tor = crate::tor::Tor::start(dir.path().join(crate::tor::TOR_DIR)).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", TransportConfig::TOR).unwrap();
    let base = BaseUrl::parse("https://check.torproject.org").unwrap();
    let started = Instant::now();
    let response = transport.get(&base, "/api/ip", &[], 4096, Isolation::Fresh).await.unwrap();
    let body = String::from_utf8_lossy(&response.body);
    println!("[{:6.2}s] {} {body}", started.elapsed().as_secs_f32(), response.status);
    assert_eq!(response.status, 200);
    assert!(body.contains(r#""IsTor":true"#), "{body}");
    tor.shutdown();
}

/// A server on this machine that answers `reply` to one request, with `{accept}` as the key that goes with it, and
/// then sends back whatever it gets. Gives the request it got.
async fn websocket_server(reply: String) -> (std::net::SocketAddr, tokio::task::JoinHandle<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let request = String::from_utf8(request).unwrap();
        let key = request.lines().find_map(|line| {
            let (name, value) = line.split_once(": ")?;
            name.eq_ignore_ascii_case("sec-websocket-key").then_some(value)
        });
        let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.unwrap().as_bytes());
        socket.write_all(reply.replace("{accept}", &accept).as_bytes()).await.unwrap();
        let (mut reader, mut writer) = socket.split();
        let _ = tokio::io::copy(&mut reader, &mut writer).await;
        request
    });
    (address, task)
}

const WEBSOCKET_OPEN: &str = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: WebSocket\r\n\
    Connection: keep-alive, Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: some.kind\r\n\r\n";

async fn echoes(stream: &mut reqwest::Upgraded) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    stream.write_all(b"hello").await.unwrap();
    let mut back = [0; 5];
    stream.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"hello");
}

/// The deadline is for opening it: once open it lasts as long as its user wants.
#[tokio::test]
async fn a_websocket_opens_and_outlives_the_deadline_of_its_request() {
    let (address, server) = websocket_server(WEBSOCKET_OPEN.into()).await;
    let base = BaseUrl::parse(&format!("http://{address}")).unwrap();
    let mut stream = quick_transport().websocket(&base, "/a/b", "some.kind", Isolation::Fresh).await.unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    echoes(&mut stream).await;
    drop(stream);
    let request = server.await.unwrap();
    assert!(request.starts_with("GET /a/b HTTP/1.1\r\n"), "{request}");
    assert!(request.to_ascii_lowercase().contains("sec-websocket-protocol: some.kind\r\n"), "{request}");
}

/// It goes through Tor as every other request, and not at all while Tor is not ready.
#[tokio::test]
async fn a_websocket_goes_through_tor() {
    let (address, _server) = websocket_server(WEBSOCKET_OPEN.into()).await;
    let base = BaseUrl::parse(&format!("http://{ONION_HOST}")).unwrap();
    let (tor, network) = testing::tor(address, false).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    let refused = transport.websocket(&base, "/", "some.kind", Isolation::Fresh).await.err();
    assert_eq!(refused, Some(TransportError::NoTor));
    assert!(network.connections.lock().unwrap().is_empty());
    tor.shutdown();

    let (tor, network) = testing::tor(address, true).await;
    let transport = Transport::tor(Arc::clone(&tor), "profile-1", QUICK_TOR).unwrap();
    echoes(&mut transport.websocket(&base, "/", "some.kind", Isolation::Fresh).await.unwrap()).await;
    assert_eq!(network.connections.lock().unwrap().len(), 1);
    tor.shutdown();
}

#[tokio::test]
async fn a_server_that_does_not_accept_the_websocket_is_refused() {
    for reply in [
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_owned(),
        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_owned(),
        "HTTP/1.1 302 Found\r\nLocation: https://example.com/\r\nContent-Length: 0\r\n\r\n".to_owned(),
        WEBSOCKET_OPEN.replace("{accept}", "AAAA"),
        WEBSOCKET_OPEN.replace("some.kind", "other"),
        WEBSOCKET_OPEN.replace("Upgrade: WebSocket\r\n", ""),
    ] {
        let (address, _server) = websocket_server(reply.clone()).await;
        let base = BaseUrl::parse(&format!("http://{address}")).unwrap();
        let refused = transport().websocket(&base, "/", "some.kind", Isolation::Fresh).await.err();
        assert_eq!(refused, Some(TransportError::Network), "{reply}");
    }
}
