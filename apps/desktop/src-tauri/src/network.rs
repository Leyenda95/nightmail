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
    pub mail_api: Option<&'static str>,
    pub issuer: Option<&'static str>,
    pub relayer: Option<&'static str>,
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
    pub mail_domain: Option<&'static str>,
    pub servers: Servers,
    /// What the issuer accepts as the free plan's captcha answer and as the simulated card payment.
    pub issuer_tokens: IssuerTokens,
    /// Whether the server gives out test NIGHT (`request_night`).
    pub night_faucet: bool,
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
    mail_domain: Some("nightmail.local"),
    servers: Servers {
        mail_api: Some("http://127.0.0.1:8787"),
        issuer: Some("http://127.0.0.1:8788"),
        relayer: Some("http://127.0.0.1:8789"),
    },
    issuer_tokens: DEMO_ISSUER_TOKENS,
    night_faucet: true,
    dev_overrides: true,
};

/// Midnight preprod through Blockfrost. Base addresses only: the Blockfrost key is added elsewhere and never stored
/// here. The deployment and the servers are the preprod server's (`infra/preprod`): its registry and payment
/// token (`.data/operator/preprod/contracts.json`), the fingerprint of its issuer's receipt key (if the server ever
/// makes a new key, every app must be rebuilt) and the three names its Caddyfile serves.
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
    mail_domain: Some("nightmail-test.com"),
    servers: Servers {
        mail_api: Some("https://correo.pruebas.nightmail-test.com"),
        issuer: Some("https://emisor.pruebas.nightmail-test.com"),
        relayer: Some("https://direcciones.pruebas.nightmail-test.com"),
    },
    // Provisional: the same demo words as the local server, until the preprod server decides its own.
    issuer_tokens: DEMO_ISSUER_TOKENS,
    night_faucet: false,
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

    /// Whether `address` is an unshielded Midnight address of this network. Addresses are Bech32m and carry the
    /// network in their prefix (`mn_addr_<network>1...`), so one of another network (a local address on preprod) is
    /// no good here. The wallet derives them from the network it was opened with: this is the core's own check.
    pub fn owns_address(self, address: &str) -> bool {
        address.strip_prefix("mn_addr_").and_then(|rest| rest.strip_prefix(self.id())).is_some_and(|rest| rest.starts_with('1'))
    }

    /// `address` only if it belongs to this network.
    pub fn own_address(self, address: Option<String>) -> Option<String> {
        address.filter(|a| self.owns_address(a))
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
    fn an_address_belongs_to_the_network_that_names_it() {
        // Midnight addresses are Bech32m and carry the network in their prefix: `mn_addr_<network>1...`.
        assert!(Network::Undeployed.owns_address("mn_addr_undeployed1qq"));
        assert!(Network::Preprod.owns_address("mn_addr_preprod1qq"));
        assert!(!Network::Preprod.owns_address("mn_addr_undeployed1qq"), "a local address is no good on preprod");
        assert!(!Network::Undeployed.owns_address("mn_addr_preprod1qq"));
        assert!(!Network::Preprod.owns_address("mn_addr1qq"), "mainnet has no network in its prefix");
        assert!(!Network::Preprod.owns_address("mn_addr_preprodx1qq"), "the name must be exactly the network");
        assert!(!Network::Preprod.owns_address("mn_shield-addr_preprod1qq"), "not an unshielded address");
        assert!(!Network::Preprod.owns_address(""));
        assert_eq!(Network::Preprod.own_address(Some("mn_addr_undeployed1qq".into())), None);
        assert_eq!(
            Network::Preprod.own_address(Some("mn_addr_preprod1qq".into())).as_deref(),
            Some("mn_addr_preprod1qq")
        );
        assert_eq!(Network::Preprod.own_address(None), None);
    }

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
            (Some("http://127.0.0.1:8787"), Some("http://127.0.0.1:8788"), Some("http://127.0.0.1:8789"))
        );
        assert_eq!((local.registry, local.issuer_receipt_key), (None, None), "each local deployment brings its own");
        assert_eq!(local.token, None, "the local token comes with its deployment (contracts.json)");
        let tokens = (local.issuer_tokens.captcha, local.issuer_tokens.card);
        assert_eq!(tokens, ("nightmail-demo-captcha", "tok_nightmail_demo"), "the local server's demo words");
        assert!(local.night_faucet && local.dev_overrides);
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
        assert!(!preprod.night_faucet, "no test NIGHT button outside the local network");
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
        assert_eq!(servers.mail_api, Some("https://correo.pruebas.nightmail-test.com"), "the mailbox API");
        assert_eq!(servers.issuer, Some("https://emisor.pruebas.nightmail-test.com"), "the issuer");
        assert_eq!(servers.relayer, Some("https://direcciones.pruebas.nightmail-test.com"), "the relayer");
        let tokens = (preprod.issuer_tokens.captcha, preprod.issuer_tokens.card);
        assert_eq!(tokens, ("nightmail-demo-captcha", "tok_nightmail_demo"), "the preprod server keeps the demo words");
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
            for url in [servers.mail_api, servers.issuer, servers.relayer].into_iter().flatten() {
                assert!(BaseUrl::parse(url).is_ok(), "{url}");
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
            let m = spec.midnight;
            for url in [m.indexer, m.indexer_ws, m.node, m.proof_server] {
                assert!(url::Url::parse(url).is_ok(), "{url}");
            }
        }
    }
}
