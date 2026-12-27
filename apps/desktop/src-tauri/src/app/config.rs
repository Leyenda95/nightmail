//! Core settings for one profile: its network's record (`crate::network`) and, on the local network in debug
//! builds, what the environment and the local deployment's `contracts.json` change (see `NetworkSpec::dev_overrides`).
//!
//! What a network's record does not have yet (its contract, the issuer's key, the servers' addresses: a network whose
//! NightMail is not published) stays absent and the profile opens all the same: its servers answer nothing
//! ([`BaseUrl::unset`]) and whatever needs the contract or the key answers "no connection with the server", the same
//! state as a server that is down. On a network whose values come from its deployment (`dev_overrides`, the local
//! one), a missing contract or key means the deployment is not there: an error, as before.

use std::path::{Path, PathBuf};
use crate::mail::privacy::PrivacyPresets;
use crate::mail::schedule::ScheduleConfig;
use crate::mail::sync::SyncConfig;
use crate::network::{NetworkSpec, Server, TokenSpec};
use crate::orchestrator::Pacing;
use crate::orchestrator::http::parse_fingerprint;
use crate::protocol::Network;
use crate::store::NO_CONTRACT;
use crate::transport::BaseUrl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    /// The local deployment has no registry address (`NIGHTMAIL_REGISTRY_ADDRESS` or its `contracts.json`).
    MissingContract,
    /// `NIGHTMAIL_REGISTRY_ADDRESS` (or the record) is not an address (32-byte hex).
    BadContract,
    /// The receipt key fingerprint is invalid, or missing on the local deployment
    /// (`NIGHTMAIL_ISSUER_RECEIPT_KEY=sha256:…`).
    IssuerKey,
    /// `NIGHTMAIL_DETOUR_KEY` (or the record's) is not an Ed25519 public key (32-byte hex).
    DetourKey,
    /// The record's payment token address or colour is not 32-byte hex.
    BadToken,
    /// Invalid URL (only `https` or loopback).
    BadUrl,
    /// The network's record has no mail domain yet.
    MissingMailDomain,
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    /// Profile directory: the seed and, per network and contract, the database and the wallet.
    pub profile_dir: PathBuf,
    pub network: Network,
    /// Registry address in lowercase hex. `None`: the network has no contract yet (see the module docs).
    pub contract: Option<String>,
    pub mail_domain: String,
    /// The servers. One the network has no address for yet is [`BaseUrl::unset`]: it never answers.
    pub mail_api: BaseUrl,
    pub issuer: BaseUrl,
    pub relayer: BaseUrl,
    /// `None`: the network's issuer key is not known yet, so no bono can be checked (see the module docs).
    pub issuer_key: Option<[u8; 32]>,
    /// The key of the operator's notices ([`crate::mail::detour`]). `None`: there is no such switch.
    pub detour_key: Option<ed25519_dalek::VerifyingKey>,
    pub captcha_token: String,
    pub card_token: String,
    pub pacing: Pacing,
    pub sync: SyncConfig,
    /// When the chain is searched again after a restore ([`crate::recovery::SEARCH_AGAIN`]; tests shorten it).
    pub search_again: [std::time::Duration; 2],
    /// When each address is fetched ([`crate::mail::schedule`]).
    pub polling: ScheduleConfig,
    /// The pace of each mailbox's requests in a round ([`crate::mail::client`]; tests shorten it).
    pub mail_client: crate::mail::client::ClientConfig,
    /// When read marks and the copies of sent mail go up to the mail server, in each privacy mode
    /// ([`crate::mail::privacy`]; the profile's mode is in its store).
    pub privacy: PrivacyPresets,
    /// How long the first recipient's envelope of a mail waits before it goes ([`crate::mail::send::FIRST_DELAY`];
    /// tests shorten it).
    pub first_send_delay: (std::time::Duration, std::time::Duration),
    /// When the conversations through private boxes are read and watched ([`crate::mail::channels`], experimental;
    /// used only while the profile has them on).
    pub channels: crate::mail::channels::ChannelConfig,
    /// When the profile's sealed list of conversations is asked for and written ([`crate::mail::conversations`]).
    pub conversations: crate::mail::conversations::ListConfig,
    /// When the profile's own channel is read ([`crate::mail::devices`], experimental; same setting as `channels`).
    pub devices: crate::mail::devices::DevicesConfig,
    /// How the copies of the history go to and from the server ([`crate::mail::packs`], experimental).
    pub packs: crate::mail::packs::PacksConfig,
    /// The cover traffic and the shape of the box reads ([`crate::mail::cover`], experimental;
    /// same setting as `channels`).
    pub cover: crate::mail::cover::CoverConfig,
    /// When each mailbox goes at a «Subir todo ahora» ([`super::backup`]): 10 seconds to 1 minute after the press.
    pub upload_all: super::backup::UploadWindow,
    /// When the keys of our addresses are handed in to the mail server and looked for again ([`super::kem`]).
    pub kem: crate::mail::kem::PublishTimes,
    /// TestToken of a test network (faucet and balance): the record's, or on the local network the deployment's.
    /// `None` means no faucet.
    pub test_token: Option<TestToken>,
    /// The tests only: the private boxes off from the opening on (the app keeps them always on), for tests that count
    /// every request the server gets.
    #[cfg(test)]
    pub boxes_off: bool,
}

/// A test network's payment token: its contract (for the faucet) and its colour (for the balance), in lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestToken {
    pub address: String,
    pub color: String,
}

fn hex32_at(value: &serde_json::Value, object: &str, field: &str) -> Option<String> {
    let text = value.get(object)?.get(field)?.as_str()?;
    is_hex32(text).then(|| text.to_ascii_lowercase())
}

/// `registry.address` from a deployment `contracts.json`.
pub fn contract_from_deployment(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    hex32_at(&value, "registry", "address")
}

/// `token` from a `contracts.json`, only if that deployment belongs to registry `contract` (another registry charges
/// in another token).
pub fn token_from_deployment(json: &str, contract: &str) -> Option<TestToken> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    if hex32_at(&value, "registry", "address")? != contract {
        return None;
    }
    Some(TestToken { address: hex32_at(&value, "token", "address")?, color: hex32_at(&value, "token", "color")? })
}

/// The record's token, in lowercase. Malformed: an error, never a guess.
fn written_token(token: TokenSpec) -> Result<TestToken, ConfigError> {
    let hex = |text: &str| is_hex32(text).then(|| text.to_ascii_lowercase()).ok_or(ConfigError::BadToken);
    Ok(TestToken { address: hex(token.address)?, color: hex(token.color)? })
}

fn is_hex32(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A server's address (from the environment, only on a network with `dev_overrides`, or as written in the record with
/// its clearnet name if any), or [`BaseUrl::unset`] if there is none yet.
fn url(text: Option<String>, written: Option<Server>) -> Result<BaseUrl, ConfigError> {
    let base = match (text, written) {
        (Some(text), _) => BaseUrl::parse(&text),
        (None, Some(server)) => BaseUrl::of(&server),
        (None, None) => return Ok(BaseUrl::unset()),
    };
    base.map_err(|_| ConfigError::BadUrl)
}

fn registry(text: &str) -> Result<String, ConfigError> {
    is_hex32(text).then(|| text.to_ascii_lowercase()).ok_or(ConfigError::BadContract)
}

/// The public key of the operator's notices, as written.
pub(crate) fn detour_key(text: &str) -> Result<ed25519_dalek::VerifyingKey, ConfigError> {
    let mut key = [0u8; 32];
    hex::decode_to_slice(text, &mut key).map_err(|_| ConfigError::DetourKey)?;
    ed25519_dalek::VerifyingKey::from_bytes(&key).ok().filter(|key| !key.is_weak()).ok_or(ConfigError::DetourKey)
}

impl AppConfig {
    /// Settings for a profile on `network`. `env` reads a variable; `deployment` is the local deployment's
    /// `contracts.json` text, if any. Both only count on a network with `dev_overrides`.
    pub fn new(
        network: Network,
        profile_dir: PathBuf,
        env: impl Fn(&str) -> Option<String>,
        deployment: Option<&str>,
    ) -> Result<Self, ConfigError> {
        Self::from_spec(network.spec(), profile_dir, env, deployment)
    }

    /// Precedence, for each value: the environment, then `contracts.json` (registry and test token), then the
    /// record (its token only when the registry in use is the record's). A value missing from all three is never
    /// made up: it stays absent (see the module docs), or it is an error on a network whose values come from its
    /// deployment. A value that is there but malformed is always an error.
    pub(crate) fn from_spec(
        spec: &NetworkSpec,
        profile_dir: PathBuf,
        env: impl Fn(&str) -> Option<String>,
        deployment: Option<&str>,
    ) -> Result<Self, ConfigError> {
        let env = |name: &str| if spec.dev_overrides { env(name) } else { None };
        let deployment = deployment.filter(|_| spec.dev_overrides);
        let written_registry = spec.registry.map(registry).transpose()?;
        let written_token = spec.token.map(written_token).transpose()?;
        let contract = match env("NIGHTMAIL_REGISTRY_ADDRESS") {
            Some(a) => Some(registry(&a)?),
            None => match deployment.and_then(contract_from_deployment) {
                Some(a) => Some(a),
                None => written_registry.clone(),
            },
        };
        let issuer_key = match env("NIGHTMAIL_ISSUER_RECEIPT_KEY").as_deref().or(spec.issuer_receipt_key) {
            Some(text) => Some(parse_fingerprint(text).ok_or(ConfigError::IssuerKey)?),
            None => None,
        };
        let detour_key = env("NIGHTMAIL_DETOUR_KEY").as_deref().or(spec.detour_key).map(detour_key).transpose()?;
        if spec.dev_overrides {
            contract.as_ref().ok_or(ConfigError::MissingContract)?;
            issuer_key.ok_or(ConfigError::IssuerKey)?;
        }
        // Each token only with the registry it belongs to (another registry charges in another token).
        let deployed_token = contract.as_deref().and_then(|c| deployment.and_then(|d| token_from_deployment(d, c)));
        let test_token =
            deployed_token.or_else(|| written_token.filter(|_| contract.is_some() && contract == written_registry));
        let servers = spec.servers;
        Ok(Self {
            profile_dir,
            network: spec.network,
            contract,
            mail_domain: env("NIGHTMAIL_MAIL_DOMAIN")
                .or_else(|| spec.mail_domain.map(str::to_owned))
                .ok_or(ConfigError::MissingMailDomain)?,
            mail_api: url(env("NIGHTMAIL_API_URL"), servers.mail_api)?,
            issuer: url(env("NIGHTMAIL_ISSUER_URL"), servers.issuer)?,
            relayer: url(env("NIGHTMAIL_RELAYER_URL"), servers.relayer)?,
            issuer_key,
            detour_key,
            captcha_token: env("NIGHTMAIL_ISSUER_CAPTCHA_TOKEN").unwrap_or_else(|| spec.issuer_tokens.captcha.into()),
            card_token: env("NIGHTMAIL_ISSUER_CARD_TOKEN").unwrap_or_else(|| spec.issuer_tokens.card.into()),
            // Pacing and sync timings are shared by every network on purpose: one set for
            // all. Sync talks to our mail server, never to the chain, so a slower network
            // does not change it. Provisional.
            pacing: Pacing::default(),
            sync: SyncConfig::default(),
            search_again: crate::recovery::SEARCH_AGAIN,
            // Each address at its own random moment: the same on every network, the local
            // devnet included.
            polling: ScheduleConfig::DEFAULT,
            mail_client: crate::mail::client::ClientConfig::default(),
            // Random moments, never as the user acts, in the windows of each privacy mode; the same on every
            // network.
            privacy: PrivacyPresets::DEFAULT,
            first_send_delay: crate::mail::send::FIRST_DELAY,
            channels: crate::mail::channels::ChannelConfig::default(),
            conversations: crate::mail::conversations::ListConfig::default(),
            devices: crate::mail::devices::DevicesConfig::default(),
            packs: crate::mail::packs::PacksConfig::default(),
            cover: crate::mail::cover::CoverConfig::default(),
            upload_all: super::backup::UploadWindow::DEFAULT,
            kem: crate::mail::kem::PublishTimes::default(),
            test_token,
            #[cfg(test)]
            boxes_off: false,
        })
    }

    /// The contract part of the database's scope and folder: the registry address, or [`NO_CONTRACT`] while the
    /// network has none (never mixed with a real one, which is hex).
    pub fn scope_contract(&self) -> &str {
        self.contract.as_deref().unwrap_or(NO_CONTRACT)
    }

    /// Directory for the network and contract, so another deployment's database and wallet never mix.
    pub fn scope_dir(&self) -> PathBuf {
        self.profile_dir.join(crate::accounts::NETWORKS_DIR).join(self.network.id()).join(self.scope_contract())
    }

    pub fn store_path(&self) -> PathBuf {
        self.scope_dir().join(crate::accounts::DATABASE_FILE)
    }

    pub fn wallet_dir(&self) -> PathBuf {
        self.scope_dir().join("wallet")
    }

    pub fn seed_dir(&self) -> &Path {
        &self.profile_dir
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::network::{Servers, UNPUBLISHED};

    const R: &str = "0a739f66e79db0e112edf84dd6569ad674f2c60f6f116d72d2de37f14bf41587";
    const KEY: &str = "sha256:2fbf047edf2f486015d47830036fdf78399dee92327208228329e63403590892";
    /// An example payment token (address in uppercase, as a record could write it) and its colour.
    const TOKEN_UPPER: &str = "1A652961D6E647EE5577E1D7418E7F7B807921877C3075818DD3F8E192EA1E26";
    const COLOR: &str = "0358e4093215dd04e251882f4385a7eecfc34675dd5ae4c073f0a525d6cd0906";

    fn example_token() -> TestToken {
        TestToken { address: TOKEN_UPPER.to_ascii_lowercase(), color: COLOR.into() }
    }

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
    }

    #[test]
    fn reads_the_contract_from_the_deployment_file() {
        let json = format!(r#"{{"network":"undeployed","registry":{{"address":"{}"}}}}"#, R.to_uppercase());
        assert_eq!(contract_from_deployment(&json).as_deref(), Some(R));
        assert_eq!(contract_from_deployment(r#"{"registry":{"address":"0a"}}"#), None);
        assert_eq!(contract_from_deployment("no es json"), None);
    }

    #[test]
    fn the_test_token_comes_only_with_its_own_registry() {
        const T: &str = "1a652961d6e647ee5577e1d7418e7f7b807921877c3075818dd3f8e192ea1e26";
        const C: &str = "0358e4093215dd04e251882f4385a7eecfc34675dd5ae4c073f0a525d6cd0906";
        let json = format!(r#"{{"token":{{"address":"{}","color":"{C}"}},"registry":{{"address":"{R}"}}}}"#, T.to_uppercase());
        let token = TestToken { address: T.into(), color: C.into() };
        assert_eq!(token_from_deployment(&json, R), Some(token.clone()));
        assert_eq!(token_from_deployment(&json, &"0".repeat(64)), None, "another registry: no faucet");
        assert_eq!(token_from_deployment(&format!(r#"{{"registry":{{"address":"{R}"}}}}"#), R), None);
        let bad_color = format!(r#"{{"token":{{"address":"{T}","color":"0a"}},"registry":{{"address":"{R}"}}}}"#);
        assert_eq!(token_from_deployment(&bad_color, R), None);
        assert_eq!(token_from_deployment("no es json", R), None);
        let key = env_of(&[("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY)]);
        assert_eq!(local(key, Some(&json)).unwrap().test_token, Some(token));
        let other = env_of(&[("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY), ("NIGHTMAIL_REGISTRY_ADDRESS", C)]);
        assert_eq!(local(other, Some(&json)).unwrap().test_token, None);
    }

    fn local(env: impl Fn(&str) -> Option<String>, deployment: Option<&str>) -> Result<AppConfig, ConfigError> {
        AppConfig::new(Network::Undeployed, "/p".into(), env, deployment)
    }

    fn deployment(registry: &str) -> String {
        format!(r#"{{"registry":{{"address":"{registry}"}}}}"#)
    }

    #[test]
    fn local_takes_the_table_and_the_deployment() {
        let config = local(env_of(&[("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY)]), Some(&deployment(R))).unwrap();
        assert_eq!(config.network, Network::Undeployed);
        assert_eq!(config.contract.as_deref(), Some(R));
        assert_eq!(config.mail_domain, "nightmail.local");
        assert_eq!(config.mail_api.host(), "127.0.0.1:8787");
        assert_eq!(config.issuer.host(), "127.0.0.1:8788");
        assert_eq!(config.relayer.host(), "127.0.0.1:8789");
        assert_eq!(config.mail_api.clearnet_host(), None, "this machine has no other name");
        assert_eq!(config.issuer_key, parse_fingerprint(KEY));
        assert_eq!(config.store_path(), PathBuf::from(format!("/p/networks/undeployed/{R}/mail.db")));
        assert_eq!(config.wallet_dir(), PathBuf::from(format!("/p/networks/undeployed/{R}/wallet")));
        let env = env_of(&[("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY), ("NIGHTMAIL_REGISTRY_ADDRESS", R)]);
        assert_eq!(local(env, None).unwrap().contract.as_deref(), Some(R));
    }

    #[test]
    fn on_local_the_environment_wins_over_the_deployment_and_the_table() {
        const OTHER: &str = "0358e4093215dd04e251882f4385a7eecfc34675dd5ae4c073f0a525d6cd0906";
        let env = env_of(&[
            ("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY),
            ("NIGHTMAIL_REGISTRY_ADDRESS", OTHER),
            ("NIGHTMAIL_API_URL", "http://127.0.0.1:1001"),
            ("NIGHTMAIL_ISSUER_URL", "http://127.0.0.1:1002"),
            ("NIGHTMAIL_RELAYER_URL", "https://relayer.example"),
            ("NIGHTMAIL_MAIL_DOMAIN", "example.org"),
            ("NIGHTMAIL_ISSUER_CAPTCHA_TOKEN", "captcha"),
            ("NIGHTMAIL_ISSUER_CARD_TOKEN", "card"),
        ]);
        let config = local(env, Some(&deployment(R))).unwrap();
        assert_eq!(config.contract.as_deref(), Some(OTHER), "the environment wins over contracts.json");
        assert_eq!(config.mail_api.host(), "127.0.0.1:1001");
        assert_eq!(config.issuer.host(), "127.0.0.1:1002");
        assert_eq!(config.relayer.host(), "relayer.example");
        assert_eq!(config.mail_domain, "example.org");
        assert_eq!((config.captcha_token.as_str(), config.card_token.as_str()), ("captcha", "card"));
    }

    /// A network whose record is complete, with example values (not the real preprod ones).
    pub(crate) const FILLED: NetworkSpec = NetworkSpec {
        network: Network::Preprod,
        registry: Some("0A739F66E79DB0E112EDF84DD6569AD674F2C60F6F116D72D2DE37F14BF41587"),
        token: Some(TokenSpec { address: TOKEN_UPPER, color: COLOR }),
        issuer_receipt_key: Some(KEY),
        mail_domain: Some("mail.example"),
        servers: Servers {
            mail_api: Some(Server::at("https://api.mail.example")),
            issuer: Some(Server::at("https://issuer.mail.example")),
            relayer: Some(Server::at("https://relayer.mail.example")),
        },
        ..*Network::Preprod.spec()
    };

    #[test]
    fn other_networks_only_use_their_record() {
        let everything = env_of(&[
            ("NIGHTMAIL_ISSUER_RECEIPT_KEY", "sha256:00"),
            ("NIGHTMAIL_REGISTRY_ADDRESS", "0a"),
            ("NIGHTMAIL_API_URL", "http://example.com"),
            ("NIGHTMAIL_ISSUER_URL", "http://127.0.0.1:1002"),
            ("NIGHTMAIL_RELAYER_URL", "http://127.0.0.1:1003"),
            ("NIGHTMAIL_MAIL_DOMAIN", "nightmail.local"),
        ]);
        let other = "1a652961d6e647ee5577e1d7418e7f7b807921877c3075818dd3f8e192ea1e26";
        let config = AppConfig::from_spec(&FILLED, "/p".into(), everything, Some(&deployment(other))).unwrap();
        assert_eq!(config.network, Network::Preprod);
        let why = "the record, in lowercase, never the environment or contracts.json";
        assert_eq!(config.contract.as_deref(), Some(R), "{why}");
        assert_eq!(config.issuer_key, parse_fingerprint(KEY));
        assert_eq!(config.mail_domain, "mail.example");
        let hosts = (config.mail_api.host(), config.issuer.host(), config.relayer.host());
        assert_eq!(hosts, ("api.mail.example", "issuer.mail.example", "relayer.mail.example"));
        assert_eq!(config.test_token, Some(example_token()), "{why}");
        assert_eq!(config.store_path(), PathBuf::from(format!("/p/networks/preprod/{R}/mail.db")));
    }

    fn fails(spec: &NetworkSpec) -> ConfigError {
        AppConfig::from_spec(spec, "/p".into(), |_| None, None).unwrap_err()
    }

    #[test]
    fn preprod_opens_with_its_published_record() {
        // Even with the local deployment in the environment (the development scripts put it there): never mixed in.
        let key = env_of(&[("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY), ("NIGHTMAIL_REGISTRY_ADDRESS", R)]);
        let config = AppConfig::new(Network::Preprod, "/p".into(), key, Some(&deployment(R))).unwrap();
        assert_eq!(config.network, Network::Preprod);
        let preprod = Network::Preprod.spec();
        assert_eq!(config.contract.as_deref(), preprod.registry);
        assert_eq!(config.issuer_key, preprod.issuer_receipt_key.and_then(parse_fingerprint));
        let hosts = (config.mail_api.host(), config.issuer.host(), config.relayer.host());
        let host = |server: Option<Server>| server.unwrap().address.strip_prefix("http://").unwrap().to_owned();
        let servers = preprod.servers;
        let names = (host(servers.mail_api), host(servers.issuer), host(servers.relayer));
        let names = (names.0.as_str(), names.1.as_str(), names.2.as_str());
        assert_eq!(hosts, names, "the mailbox API, the issuer and the relayer, by their onion addresses");
        let clearnet = (config.mail_api.clearnet_host(), config.issuer.clearnet_host(), config.relayer.clearnet_host());
        let expected = (
            Some("correo.pruebas.nightmail-test.com"),
            Some("emisor.pruebas.nightmail-test.com"),
            Some("direcciones.pruebas.nightmail-test.com"),
        );
        assert_eq!(clearnet, expected, "and their names without Tor");
        assert_eq!(config.mail_domain, "nightmail-test.com");
        let token = preprod.token.unwrap();
        let expected = TestToken { address: token.address.into(), color: token.color.into() };
        assert_eq!(config.test_token, Some(expected), "the preprod token, never the local deployment's");
        let contract = preprod.registry.unwrap();
        assert_eq!(config.store_path(), PathBuf::from(format!("/p/networks/preprod/{contract}/mail.db")));
    }

    #[test]
    fn a_network_opens_without_what_is_not_published_yet() {
        // Even with the local deployment in the environment (the development scripts put it there): never mixed in.
        let key = env_of(&[("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY), ("NIGHTMAIL_REGISTRY_ADDRESS", R)]);
        let config = AppConfig::from_spec(&UNPUBLISHED, "/p".into(), key, Some(&deployment(R))).unwrap();
        assert_eq!(config.network, Network::Preprod);
        assert_eq!((config.contract.as_deref(), config.issuer_key), (None, None), "no contract and no issuer key yet");
        for server in [&config.mail_api, &config.issuer, &config.relayer] {
            assert!(!server.is_set(), "no server address yet: it never answers");
        }
        assert_eq!(config.mail_domain, "nightmail-test.com");
        assert_eq!(config.test_token, None);
        // Its database and wallet go apart, under a folder that no real contract (hex) can name.
        assert_eq!(config.scope_contract(), NO_CONTRACT);
        assert_eq!(config.store_path(), PathBuf::from(format!("/p/networks/preprod/{NO_CONTRACT}/mail.db")));
        assert_eq!(config.wallet_dir(), PathBuf::from(format!("/p/networks/preprod/{NO_CONTRACT}/wallet")));
        assert!(!is_hex32(NO_CONTRACT) && !NO_CONTRACT.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn a_record_filled_in_part_keeps_what_it_has_and_leaves_the_rest_absent() {
        let spec = NetworkSpec { issuer_receipt_key: None, ..FILLED };
        let no_key = AppConfig::from_spec(&spec, "/p".into(), |_| None, None).unwrap();
        assert_eq!((no_key.contract.as_deref(), no_key.issuer_key), (Some(R), None));
        let no_contract = NetworkSpec { registry: None, ..FILLED };
        let config = AppConfig::from_spec(&no_contract, "/p".into(), |_| None, None).unwrap();
        assert_eq!((config.contract.as_deref(), config.issuer_key), (None, parse_fingerprint(KEY)));
        for (servers, which) in [
            (Servers { mail_api: None, ..FILLED.servers }, 0),
            (Servers { issuer: None, ..FILLED.servers }, 1),
            (Servers { relayer: None, ..FILLED.servers }, 2),
        ] {
            let config = AppConfig::from_spec(&NetworkSpec { servers, ..FILLED }, "/p".into(), |_| None, None).unwrap();
            let set = [config.mail_api.is_set(), config.issuer.is_set(), config.relayer.is_set()];
            assert_eq!(set.iter().filter(|s| !**s).count(), 1);
            assert!(!set[which], "only the missing one is unset");
        }
    }

    #[test]
    fn the_record_token_comes_only_with_the_record_registry() {
        let no_registry = NetworkSpec { registry: None, ..FILLED };
        let config = AppConfig::from_spec(&no_registry, "/p".into(), |_| None, None).unwrap();
        assert_eq!(config.test_token, None, "no registry to charge in it");
        // A network with `dev_overrides` and a written deployment: another registry from the environment or
        // `contracts.json` charges in another token, so the record's is not used with it.
        const OTHER: &str = "0358e4093215dd04e251882f4385a7eecfc34675dd5ae4c073f0a525d6cd0906";
        let spec = NetworkSpec { dev_overrides: true, ..FILLED };
        let open = |env: &'static [(&'static str, &'static str)], deployment: Option<&str>| {
            AppConfig::from_spec(&spec, "/p".into(), env_of(env), deployment).unwrap().test_token
        };
        assert_eq!(open(&[], None), Some(example_token()), "its own registry");
        assert_eq!(open(&[("NIGHTMAIL_REGISTRY_ADDRESS", OTHER)], None), None, "the environment's registry");
        assert_eq!(open(&[], Some(&deployment(OTHER))), None, "the deployment's registry, without a token");
        let token = format!(r#""token":{{"address":"{OTHER}","color":"{OTHER}"}}"#);
        let own = format!(r#"{{{token},"registry":{{"address":"{OTHER}"}}}}"#);
        let theirs = TestToken { address: OTHER.into(), color: OTHER.into() };
        assert_eq!(open(&[], Some(&own)), Some(theirs), "the deployment's registry with its own token");
    }

    #[test]
    fn what_is_written_but_malformed_is_an_error_not_a_guess() {
        let no_domain = NetworkSpec { mail_domain: None, ..FILLED };
        assert_eq!(fails(&no_domain), ConfigError::MissingMailDomain);
        let bad_registry = NetworkSpec { registry: Some("0a"), ..FILLED };
        assert_eq!(fails(&bad_registry), ConfigError::BadContract);
        let bad_key = NetworkSpec { issuer_receipt_key: Some("sha256:00"), ..FILLED };
        assert_eq!(fails(&bad_key), ConfigError::IssuerKey);
        let bad_detour = NetworkSpec { detour_key: Some("0a"), ..FILLED };
        assert_eq!(fails(&bad_detour), ConfigError::DetourKey);
        let bad_address = NetworkSpec { token: Some(TokenSpec { address: "0a", color: COLOR }), ..FILLED };
        assert_eq!(fails(&bad_address), ConfigError::BadToken);
        let bad_color = NetworkSpec { token: Some(TokenSpec { address: TOKEN_UPPER, color: "0a" }), ..FILLED };
        assert_eq!(fails(&bad_color), ConfigError::BadToken);
        let servers = Servers { relayer: Some(Server::at("http://example.com")), ..FILLED.servers };
        let bad_url = NetworkSpec { servers, ..FILLED };
        assert_eq!(fails(&bad_url), ConfigError::BadUrl);
    }

    #[test]
    fn on_local_a_missing_deployment_is_still_an_error() {
        // Its contract and key come from the local deployment: without them, the deployment is not there.
        let only_key = env_of(&[("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY)]);
        assert_eq!(local(only_key, None).unwrap_err(), ConfigError::MissingContract);
        let only_contract = env_of(&[("NIGHTMAIL_REGISTRY_ADDRESS", R)]);
        assert_eq!(local(only_contract, None).unwrap_err(), ConfigError::IssuerKey);
        assert_eq!(local(|_| None, Some(&deployment(R))).unwrap_err(), ConfigError::IssuerKey);
    }

    #[test]
    fn missing_or_bad_settings_are_errors() {
        let only_key = env_of(&[("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY)]);
        assert_eq!(local(only_key, None).unwrap_err(), ConfigError::MissingContract);
        let bad_key = env_of(&[("NIGHTMAIL_ISSUER_RECEIPT_KEY", "sha256:00"), ("NIGHTMAIL_REGISTRY_ADDRESS", R)]);
        assert_eq!(local(bad_key, None).unwrap_err(), ConfigError::IssuerKey);
        let bad_contract = env_of(&[("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY), ("NIGHTMAIL_REGISTRY_ADDRESS", "0a")]);
        let deployment = format!(r#"{{"registry":{{"address":"{R}"}}}}"#);
        let err = local(bad_contract, Some(&deployment)).unwrap_err();
        assert_eq!(err, ConfigError::BadContract, "does not silently fall back to contracts.json");
        let bad_url = env_of(&[
            ("NIGHTMAIL_ISSUER_RECEIPT_KEY", KEY),
            ("NIGHTMAIL_REGISTRY_ADDRESS", R),
            ("NIGHTMAIL_API_URL", "http://example.com"),
        ]);
        assert_eq!(local(bad_url, None).unwrap_err(), ConfigError::BadUrl);
    }
}
