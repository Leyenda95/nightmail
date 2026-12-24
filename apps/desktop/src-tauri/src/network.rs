//! The networks the app can work on: one record per network with everything that differs between them (Midnight
//! endpoints, the deployment, the NightMail servers). The only place where a network's addresses are written.
//!
//! A value that is not known yet is `None`, never a made-up placeholder: a profile on that network cannot reach the
//! server until the record is filled in. The local network leaves its deployment values empty on purpose, since each
//! local deployment brings its own (`contracts.json` and the environment, see `app::config`).

use crate::protocol::{Endpoints, Network};

/// Midnight endpoints of a network: the indexer (GraphQL over HTTP and WebSocket), the node and the proof server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidnightEndpoints {
    pub indexer: &'static str,
    pub indexer_ws: &'static str,
    pub node: &'static str,
    /// Always the local one: it receives the witnesses, including the bono secret (see `InitializeParams`).
    pub proof_server: &'static str,
    /// Whether the indexer and the node are served by Blockfrost and need the app's project key. The key is never
    /// written here: the sidecar receives it apart (`InitializeParams::blockfrost_key`) and adds it to the URLs.
    pub blockfrost_key: bool,
}

/// The three NightMail servers of a network: the Mailbox API, the issuer and the relayer (it creates addresses).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Servers {
    pub mail_api: Option<Server>,
    pub issuer: Option<Server>,
    pub relayer: Option<Server>,
}

/// Where one server is reached (`crate::transport::BaseUrl::with_clearnet`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Server {
    /// Its usual address: an onion address, only ever reached through Tor, or a literal loopback address (this
    /// machine, the local test network).
    pub address: &'static str,
    /// Its public `https://` name, for an onion server: used only by a profile whose user chose to connect without
    /// Tor this time, and never through Tor.
    pub clearnet: Option<&'static str>,
}

impl Server {
    /// A server with just its usual address.
    pub const fn at(address: &'static str) -> Self {
        Self { address, clearnet: None }
    }
}

/// Fixed words the issuer accepts while there is no real captcha or card payment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssuerTokens {
    pub captcha: &'static str,
    pub card: &'static str,
}

/// The private payment token of a network's deployment (`TestToken`): the paid plan is bought with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenSpec {
    /// Token contract address (32-byte hex): the faucet mints from it.
    pub address: &'static str,
    /// The token's colour (32-byte hex, `colorOf(address)` in `TestToken.compact`): what the balance counts.
    pub color: &'static str,
}

/// The issuer's demo words (`apps/server`).
const DEMO_ISSUER_TOKENS: IssuerTokens = IssuerTokens { captcha: "nightmail-demo-captcha", card: "tok_nightmail_demo" };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkSpec {
    pub network: Network,
    pub midnight: MidnightEndpoints,
    /// NightMailRegistry address (32-byte hex).
    pub registry: Option<&'static str>,
    /// The deployment's payment token. It belongs to [`Self::registry`] (the registry charges in it) and is only used
    /// with that registry.
    pub token: Option<TokenSpec>,
    /// Fingerprint of the issuer's receipt key (`sha256:<hex>`).
    pub issuer_receipt_key: Option<&'static str>,
    /// Public half (32-byte hex) of the key the operator signs «use the mailboxes for now» with
    /// (`crate::mail::detour`, `tools/detour.ts`). `None`: there is no such switch and that mail waits.
    pub detour_key: Option<&'static str>,
    pub mail_domain: Option<&'static str>,
    pub servers: Servers,
    /// What the issuer accepts as the free plan's captcha answer and as the simulated card payment.
    pub issuer_tokens: IssuerTokens,
    /// Whether debug builds may change the values from the environment and read the deployment's `contracts.json`
    /// from the repository (`app::config`). Only for the local network, whose deployment changes each time it is
    /// redeployed. Other networks only ever use what is written here, exactly as a release build would.
    pub dev_overrides: bool,
}

/// Local network (`infra/devnet` and `infra/backend`).
pub const LOCAL: NetworkSpec = NetworkSpec {
    network: Network::Undeployed,
    midnight: MidnightEndpoints {
        indexer: "http://127.0.0.1:8088/api/v4/graphql",
        indexer_ws: "ws://127.0.0.1:8088/api/v4/graphql/ws",
        node: "ws://127.0.0.1:9944",
        proof_server: "http://127.0.0.1:6300",
        blockfrost_key: false,
    },
    // Each local deployment has its own: `contracts.json` or `NIGHTMAIL_REGISTRY_ADDRESS`.
    registry: None,
    // Each local deployment has its own, next to its registry in `contracts.json`.
    token: None,
    // Each local server has its own: `NIGHTMAIL_ISSUER_RECEIPT_KEY` (`tools/dev/up.sh` keeps it in `run.env`).
    issuer_receipt_key: None,
    // Each developer has their own: `NIGHTMAIL_DETOUR_KEY` (`tools/dev/window.*` read it from `.data/dev/detour`).
    detour_key: None,
    mail_domain: Some("nightmail.local"),
    servers: Servers {
        mail_api: Some(Server::at("http://127.0.0.1:8787")),
        issuer: Some(Server::at("http://127.0.0.1:8788")),
        relayer: Some(Server::at("http://127.0.0.1:8789")),
    },
    issuer_tokens: DEMO_ISSUER_TOKENS,
    dev_overrides: true,
};

// The preprod server's onion addresses, as its Tor container prints them (`docker exec nightmail-preprod-tor onion`):
// the mail API's `correo`, the issuer's `emisor`, the relayer's `direcciones` (`infra/preprod/tor/torrc`). Their keys
// are kept in the server's onion volume and backed up (README, step 5); if they were ever lost these change and the
// app must be rebuilt. Never a clearnet name in their place: through Tor it would leave by an exit relay, and that
// server only answers on its LAN. The clearnet names ([`PREPROD_MAIL_API`] and the two next to it) are only for a
// profile whose user chose to connect without Tor this time.
pub const PREPROD_MAIL_API_ONION: &str = "http://iik2sqnxyfbnzq6jve76qolxsthm4vmugr2uzvqzlnoojhlhma5ghkid.onion";
pub const PREPROD_ISSUER_ONION: &str = "http://bx7kzpo2gxdumsbt2bbowjc23x2mmfjz36b3nw3gtwtl4shritn6qcqd.onion";
pub const PREPROD_RELAYER_ONION: &str = "http://k47i3jzyt3lqjh3jr24bg4xwvr35uqjkz5mr44jbtbgkegjdcht6syyd.onion";

/// The preprod server's three services (`infra/preprod`): each by its onion address through Tor and by its clearnet
/// name (Caddy, `infra/preprod/Caddyfile`) without Tor.
pub const PREPROD_MAIL_API: Server =
    Server { address: PREPROD_MAIL_API_ONION, clearnet: Some("https://correo.pruebas.nightmail-test.com") };
pub const PREPROD_ISSUER: Server =
    Server { address: PREPROD_ISSUER_ONION, clearnet: Some("https://emisor.pruebas.nightmail-test.com") };
pub const PREPROD_RELAYER: Server =
    Server { address: PREPROD_RELAYER_ONION, clearnet: Some("https://direcciones.pruebas.nightmail-test.com") };

/// Midnight preprod through Blockfrost. Base addresses only: the Blockfrost key is added elsewhere and never stored
/// here. The deployment and the servers are the preprod server's (`infra/preprod`): its registry and payment
/// token (`.data/operator/preprod/contracts.json`), the fingerprint of its issuer's receipt key (if the server ever
/// makes a new key, every app must be rebuilt) and its three onion addresses (see above).
pub const PREPROD: NetworkSpec = NetworkSpec {
    network: Network::Preprod,
    midnight: MidnightEndpoints {
        indexer: "https://midnight-preprod.blockfrost.io/api/v0",
        indexer_ws: "wss://midnight-preprod.blockfrost.io/api/v0/ws",
        node: "wss://rpc.midnight-preprod.blockfrost.io",
        proof_server: "http://127.0.0.1:6300",
        blockfrost_key: true,
    },
    registry: Some("e542c23883df32b115a200e6b4bc25c097f86b0c1853838f8cc739c46a35d2d1"),
    token: Some(TokenSpec {
        address: "041c456c4e0ed6ec34e622372e6f281c49dd3c69d2c500b3cbe42b23494c1ed3",
        color: "9537fd2a710bd368c33c1d89cd942cbf06ace44b0100cfff2984d87b8c206f25",
    }),
    issuer_receipt_key: Some("sha256:b59b683d613f5f71f4004876d28e9a25af51ca17a2e8041aca0b08d2237d63b4"),
    // Not made yet: the operator makes it off the server (`node tools/detour.ts clave <folder> <domain>`) and its public half
    // goes here. Until then these apps have no switch.
    detour_key: None,
    mail_domain: Some("nightmail-test.com"),
    servers: Servers {
        mail_api: Some(PREPROD_MAIL_API),
        issuer: Some(PREPROD_ISSUER),
        relayer: Some(PREPROD_RELAYER),
    },
    // Provisional: the same demo words as the local server, until the preprod server decides its own.
    issuer_tokens: DEMO_ISSUER_TOKENS,
    dev_overrides: false,
};

/// A network whose NightMail is not published yet: preprod as it was before its record was filled in (no contract, no
/// payment token, no issuer key, no server addresses). Only for tests, which keep covering how such a profile behaves.
#[cfg(test)]
pub(crate) const UNPUBLISHED: NetworkSpec = NetworkSpec {
    registry: None,
    token: None,
    issuer_receipt_key: None,
    servers: Servers { mail_api: None, issuer: None, relayer: None },
    ..PREPROD
};

/// The network of a profile with a seed and no network saved: every profile created before profiles saved their
/// network. They always worked on the local one, and their data lives there: frozen, it must never change
/// (`accounts::read_network`).
pub const LEGACY: Network = Network::Undeployed;

/// The network of a profile with no seed and no network saved: account 1 of a first run, still empty, and release
/// builds, which have no profiles yet. Free to change, but only once `account-network` is written whenever a seed is
/// created or restored: until then a first-run profile that gets its seed reads as [`LEGACY`], so the two
/// must stay equal (pinned by a test).
pub const FIRST_RUN: Network = Network::Undeployed;

impl Network {
    /// Every network, in the order "Nuevo perfil" offers them.
    pub const ALL: [Network; 2] = [Network::Undeployed, Network::Preprod];

    /// The network with this [`Self::id`], if any.
    pub fn from_id(id: &str) -> Option<Network> {
        Self::ALL.into_iter().find(|n| n.id() == id)
    }

    /// The network's record.
    pub const fn spec(self) -> &'static NetworkSpec {
        match self {
            Network::Undeployed => &LOCAL,
            Network::Preprod => &PREPROD,
        }
    }

    /// Identifier, as the sidecar receives it and as profile folders and the database name it. Must match the
    /// serde `rename_all = "lowercase"` name of `Network`: the test
    /// `every_network_has_one_record_and_an_id_that_matches_the_wire` pins the two together.
    pub const fn id(self) -> &'static str {
        match self {
            Network::Undeployed => "undeployed",
            Network::Preprod => "preprod",
        }
    }
}

impl MidnightEndpoints {
    pub fn endpoints(&self) -> Endpoints {
        Endpoints {
            proof_server: self.proof_server.into(),
            indexer: self.indexer.into(),
            indexer_ws: self.indexer_ws.into(),
            node: self.node.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::http::parse_fingerprint;
    use crate::transport::BaseUrl;

    const NETWORKS: [&NetworkSpec; 2] = [&LOCAL, &PREPROD];

    #[test]
    fn every_network_has_one_record_and_an_id_that_matches_the_wire() {
        for spec in NETWORKS {
            assert_eq!(spec.network.spec(), spec);
            let wire = serde_json::to_value(spec.network).unwrap();
            assert_eq!(wire.as_str(), Some(spec.network.id()), "the id is what the sidecar receives");
            assert_eq!(Network::from_id(spec.network.id()), Some(spec.network), "and what a profile saves");
        }
        assert_eq!(Network::ALL.map(|n| n.spec().network), Network::ALL, "every network is in ALL, once");
        assert_eq!(NETWORKS.map(|s| s.network), Network::ALL);
        for unknown in ["", "mainnet", "Preprod", " preprod", "local"] {
            assert_eq!(Network::from_id(unknown), None, "{unknown:?}");
        }
    }

    #[test]
    fn profiles_from_before_saving_the_network_stay_local_forever() {
        assert_eq!(LEGACY, Network::Undeployed, "profiles from before saving the network were all local");
        // A first-run profile that gets its seed reads as legacy until the seed writes `account-network`.
        assert_eq!(FIRST_RUN, LEGACY, "write account-network at seed creation before changing FIRST_RUN");
    }

    #[test]
    fn the_local_network_is_the_devnet_as_today() {
        let local = Network::Undeployed.spec();
        assert_eq!(local.midnight.indexer, "http://127.0.0.1:8088/api/v4/graphql");
        assert_eq!(local.midnight.indexer_ws, "ws://127.0.0.1:8088/api/v4/graphql/ws");
        assert_eq!(local.midnight.node, "ws://127.0.0.1:9944");
        assert_eq!(local.midnight.proof_server, "http://127.0.0.1:6300");
        assert_eq!(local.mail_domain, Some("nightmail.local"));
        let servers = local.servers;
        assert_eq!(
            (servers.mail_api, servers.issuer, servers.relayer),
            (
                Some(Server::at("http://127.0.0.1:8787")),
                Some(Server::at("http://127.0.0.1:8788")),
                Some(Server::at("http://127.0.0.1:8789"))
            ),
            "on this machine, with no other name"
        );
        assert_eq!((local.registry, local.issuer_receipt_key), (None, None), "each local deployment brings its own");
        assert_eq!(local.token, None, "the local token comes with its deployment (contracts.json)");
        let tokens = (local.issuer_tokens.captcha, local.issuer_tokens.card);
        assert_eq!(tokens, ("nightmail-demo-captcha", "tok_nightmail_demo"), "the local server's demo words");
        assert!(local.dev_overrides);
        assert!(!local.midnight.blockfrost_key, "no key on the local network");
    }

    #[test]
    fn preprod_uses_blockfrost_without_a_key_and_a_local_prover() {
        let preprod = Network::Preprod.spec();
        assert_eq!(preprod.midnight.indexer, "https://midnight-preprod.blockfrost.io/api/v0");
        assert_eq!(preprod.midnight.indexer_ws, "wss://midnight-preprod.blockfrost.io/api/v0/ws");
        assert_eq!(preprod.midnight.node, "wss://rpc.midnight-preprod.blockfrost.io");
        assert_eq!(preprod.midnight.proof_server, LOCAL.midnight.proof_server, "the witnesses never leave the machine");
        for url in [preprod.midnight.indexer, preprod.midnight.indexer_ws, preprod.midnight.node] {
            assert!(!url.contains("project_id") && !url.contains('?'), "no Blockfrost key in the table: {url}");
        }
        assert!(preprod.midnight.blockfrost_key, "the sidecar adds the key apart");
        assert!(!preprod.dev_overrides, "preprod only uses its record, as a release build would");
    }

    #[test]
    fn preprod_points_to_the_published_deployment_and_servers() {
        let preprod = Network::Preprod.spec();
        assert_eq!(preprod.registry, Some("e542c23883df32b115a200e6b4bc25c097f86b0c1853838f8cc739c46a35d2d1"));
        // The TestToken deployed with that registry, and its colour (`colorOf`, as `apps/server/src/chain/deploy.ts`).
        let token = preprod.token.expect("the paid plan's token");
        assert_eq!(token.address, "041c456c4e0ed6ec34e622372e6f281c49dd3c69d2c500b3cbe42b23494c1ed3");
        assert_eq!(token.color, "9537fd2a710bd368c33c1d89cd942cbf06ace44b0100cfff2984d87b8c206f25");
        assert_eq!(
            preprod.issuer_receipt_key,
            Some("sha256:b59b683d613f5f71f4004876d28e9a25af51ca17a2e8041aca0b08d2237d63b4")
        );
        assert_eq!(preprod.mail_domain, Some("nightmail-test.com"));
        let servers = preprod.servers;
        // Through Tor by their onion addresses; their clearnet names (as before Tor) only without Tor.
        let server = |address, clearnet| Some(Server { address, clearnet: Some(clearnet) });
        let mail_api = server(PREPROD_MAIL_API_ONION, "https://correo.pruebas.nightmail-test.com");
        let issuer = server(PREPROD_ISSUER_ONION, "https://emisor.pruebas.nightmail-test.com");
        let relayer = server(PREPROD_RELAYER_ONION, "https://direcciones.pruebas.nightmail-test.com");
        assert_eq!(servers.mail_api, mail_api, "the mailbox API");
        assert_eq!(servers.issuer, issuer, "the issuer");
        assert_eq!(servers.relayer, relayer, "the relayer");
        let tokens = (preprod.issuer_tokens.captcha, preprod.issuer_tokens.card);
        assert_eq!(tokens, ("nightmail-demo-captcha", "tok_nightmail_demo"), "the preprod server keeps the demo words");
    }

    /// Every server outside this machine is an onion address: reached only through Tor, never by a name that could
    /// leave through an exit relay. Its clearnet name, if any, is a public `https://` name (never an onion, never this
    /// machine), only for the profiles that chose to go without Tor; a server on this machine has none.
    #[test]
    fn servers_off_this_machine_are_onion_addresses() {
        for spec in NETWORKS {
            let servers = spec.servers;
            for server in [servers.mail_api, servers.issuer, servers.relayer].into_iter().flatten() {
                let url = server.address;
                let host = url::Url::parse(url).unwrap().host_str().unwrap().to_owned();
                let local = crate::tor::is_loopback_url(url);
                assert!(local || crate::transport::is_onion_host(&host), "{url}");
                assert!(local || url.starts_with("http://"), "{url}: Tor already encrypts end to end");
                assert!(!local || server.clearnet.is_none(), "{url}: this machine has no other name");
                if let Some(clearnet) = server.clearnet {
                    let parsed = url::Url::parse(clearnet).unwrap();
                    assert_eq!(parsed.scheme(), "https", "{clearnet}");
                    assert!(!crate::tor::is_loopback_url(clearnet), "{clearnet}");
                    assert!(!parsed.host_str().unwrap().ends_with(".onion"), "{clearnet}");
                }
            }
        }
        assert!(
            [PREPROD_MAIL_API, PREPROD_ISSUER, PREPROD_RELAYER].iter().all(|s| s.clearnet.is_some()),
            "every preprod server can be reached without Tor by the user's choice"
        );
        let onions = [PREPROD_MAIL_API_ONION, PREPROD_ISSUER_ONION, PREPROD_RELAYER_ONION];
        for url in onions {
            let host = url::Url::parse(url).unwrap().host_str().unwrap().to_owned();
            let name = host.strip_suffix(".onion").unwrap();
            assert_eq!(name.len(), 56, "{url}: a v3 onion address");
            assert!(name.bytes().all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b)), "{url}: base32");
        }
        assert!(onions[0] != onions[1] && onions[1] != onions[2] && onions[0] != onions[2], "one address per service");
    }

    #[test]
    fn the_unpublished_test_network_is_preprod_without_its_deployment() {
        assert_eq!(UNPUBLISHED.network, Network::Preprod);
        assert_eq!((UNPUBLISHED.registry, UNPUBLISHED.issuer_receipt_key, UNPUBLISHED.token), (None, None, None));
        assert_eq!(UNPUBLISHED.servers, Servers { mail_api: None, issuer: None, relayer: None });
        assert_eq!(UNPUBLISHED.midnight, PREPROD.midnight);
        assert_eq!(UNPUBLISHED.mail_domain, PREPROD.mail_domain);
    }

    #[test]
    fn written_values_are_valid() {
        for spec in NETWORKS {
            let servers = spec.servers;
            for server in [servers.mail_api, servers.issuer, servers.relayer].into_iter().flatten() {
                assert!(BaseUrl::parse(server.address).is_ok(), "{server:?}");
                assert!(BaseUrl::of(&server).is_ok(), "{server:?}");
            }
            let hex32 = |text: &str| text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit());
            if let Some(registry) = spec.registry {
                assert!(hex32(registry), "{registry}");
            }
            if let Some(token) = spec.token {
                assert!(hex32(token.address) && hex32(token.color), "{token:?}");
                assert!(spec.registry.is_some(), "a token only comes with the registry that charges in it");
            }
            if let Some(key) = spec.issuer_receipt_key {
                assert!(parse_fingerprint(key).is_some(), "{key}");
            }
            if let Some(key) = spec.detour_key {
                assert!(crate::app::config::detour_key(key).is_ok(), "{key}");
            }
            let m = spec.midnight;
            for url in [m.indexer, m.indexer_ws, m.node, m.proof_server] {
                assert!(url::Url::parse(url).is_ok(), "{url}");
            }
        }
    }
}
