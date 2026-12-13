//! The app's Blockfrost project key, for networks served through Blockfrost (preprod).
//!
//! The network table holds base URLs only; the key reaches the sidecar in its own field of `initialize`
//! (`InitializeParams::blockfrost_key`), over the stdin pipe: neither the command line nor the environment, which
//! other processes of the user can read and which children inherit. The sidecar builds the authenticated URLs itself.
//!
//! The key never appears in a log: its `Debug` is redacted, and every key the core holds is registered in
//! [`crate::redact`], which masks it in every log line and in what arrives from the sidecar.

use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// The key file format, shared with `build.rs` (which includes the same file).
#[path = "blockfrost_key_file.rs"]
mod key_file;

/// A Blockfrost project id: 16 to 64 ASCII letters and digits, nothing else, as the sidecar checks too.
#[derive(Clone, PartialEq, Eq)]
pub struct ProjectKey(Zeroizing<String>);

impl ProjectKey {
    /// `None` if it does not look like a project id. The value is never part of an error.
    pub fn parse(text: &str) -> Option<Self> {
        if !key_file::is_project_id(text) {
            return None;
        }
        crate::redact::register(text);
        Some(Self(Zeroizing::new(text.to_owned())))
    }
}

impl fmt::Debug for ProjectKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProjectKey(<redacted>)")
    }
}

/// Writes the key itself, on purpose: it is how `initialize` carries it to the sidecar over the stdin pipe. So anything
/// that serialises a `ProjectKey` (or an `InitializeParams` holding one) must never go into a test vector, a log, a file
/// or the UI.
impl Serialize for ProjectKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ProjectKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Zeroizing::new(String::deserialize(deserializer)?);
        Self::parse(&text).ok_or_else(|| serde::de::Error::custom("invalid Blockfrost key"))
    }
}

/// The key embedded at build time by `build.rs`, from `NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID` in the repository's `.env` (outside git)
/// or in the file `NIGHTMAIL_BLOCKFROST_KEY_FILE` names. Empty when the build had none (CI, a fresh clone). It goes
/// through a file in `OUT_DIR`, not `cargo:rustc-env`, because `cargo -vv` prints a build script's output and the
/// environment it gives rustc. Anyone can extract it from the executable: accepted for testing.
const EMBEDDED: &str = include_str!(concat!(env!("OUT_DIR"), "/blockfrost-key"));

/// The app's key: the one embedded at build time, the same in debug and release builds (no runtime override, as in
/// production). `None` without one: preprod then works offline.
pub fn project_key() -> Option<ProjectKey> {
    if EMBEDDED.is_empty() {
        return None;
    }
    // build.rs refuses a malformed key, so this always parses (and registers it for redaction).
    ProjectKey::parse(EMBEDDED)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "preprodFAKEfakeFAKEfake0123456789abcd";

    #[test]
    fn only_project_ids_are_keys() {
        assert!(ProjectKey::parse(KEY).is_some());
        for bad in ["", "short", "preprod key with spaces 012345", "preprodFAKE&project_id=x0123", &"a".repeat(65), "ñññññññññññññññññ"] {
            assert!(ProjectKey::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_key_file_is_read_like_the_server_reads_it() {
        use key_file::{KeyFileError, key_from_env_file as read};
        assert_eq!(read(""), Ok(None));
        assert_eq!(read("# no key here\nOTHER=1\n"), Ok(None));
        assert_eq!(read("NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID=\n"), Ok(None), "the empty template line means no key");
        assert_eq!(read(&format!("NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID={KEY}\n")), Ok(Some(KEY)));
        // Spaces, CRLF, `export`, quotes and a trailing comment, as Node's parseEnv accepts them.
        for line in [
            format!("  NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID = {KEY}  \r\n"),
            format!("export NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID={KEY}"),
            format!("NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID=\"{KEY}\""),
            format!("NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID='{KEY}'"),
            format!("NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID=\"{KEY}\" # preprod"),
            format!("NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID={KEY} # preprod"),
        ] {
            assert_eq!(read(&format!("A=1\n{line}\nB=2")), Ok(Some(KEY)), "{line:?}");
        }
        // The last line wins, as in Node; a commented-out line or another variable never counts.
        let other = "preprodOTHERotherOTHER0123456789abcd";
        let var = "NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID";
        assert_eq!(read(&format!("{var}={other}\n{var}={KEY}")), Ok(Some(KEY)));
        assert_eq!(read(&format!("# {var}={other}\nX{var}={other}")), Ok(None));
        // The server's own key in the same .env is never the app's.
        assert_eq!(read(&format!("BLOCKFROST_PROJECT_ID={KEY}\n")), Ok(None));
        assert_eq!(read(&format!("BLOCKFROST_PROJECT_ID={other}\n{var}={KEY}\n")), Ok(Some(KEY)));
        // Not a project id: refused, naming the line but never the value.
        let err = read("A=1\nNIGHTMAIL_APP_BLOCKFROST_PROJECT_ID=preprod key with spaces 0123456789\n").unwrap_err();
        assert_eq!(err, KeyFileError::NotAProjectId { line: 2 });
        assert!(!err.to_string().contains("spaces"), "{err}");
        assert!(err.to_string().contains("NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID"), "{err}");
    }

    #[test]
    fn the_core_and_the_build_agree_on_what_a_key_is() {
        assert!(key_file::is_project_id(KEY));
        for bad in ["", "short", "preprodFAKE&project_id=x0123", &"a".repeat(65)] {
            assert_eq!(key_file::is_project_id(bad), ProjectKey::parse(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn the_app_key_is_the_one_embedded_at_build_time() {
        // build.rs wrote it (or nothing) for this very build: with a key in .env the core has it, else none.
        // Plain asserts with fixed messages: a failure must never print the real key.
        match project_key() {
            Some(key) => assert!(serde_json::to_value(&key).unwrap() == EMBEDDED, "the key is not the embedded one"),
            None => assert!(EMBEDDED.is_empty(), "an embedded key was not returned"),
        }
        assert!(EMBEDDED.is_empty() || key_file::is_project_id(EMBEDDED), "build.rs validated it");
    }

    /// Live, by hand: the core's own preprod `initialize`, with the key embedded in this build, reaches Blockfrost's
    /// indexer and node through the real sidecar. Needs the key when building and internet:
    /// `cargo test --lib blockfrost::tests::live_preprod -- --ignored`.
    #[tokio::test]
    #[ignore = "needs the Blockfrost key at build time and internet"]
    async fn live_preprod_with_the_embedded_key() {
        use crate::protocol::{ChainHead, InitializeParams, Network, PingResult};
        use crate::supervisor::{SidecarConfig, SidecarSupervisor};
        use std::time::Duration;

        let init = InitializeParams::new(Network::Preprod, true);
        assert!(init.blockfrost_key.is_some(), "no key embedded: NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID in .env, then rebuild");
        let sup = SidecarSupervisor::new(Ok(SidecarConfig::dev()), init);
        let client = sup.client().await.expect("initialize on preprod");
        let none = serde_json::Value::Null;
        let ping: PingResult = client.call("ping", &none, Duration::from_secs(60)).await.unwrap();
        assert!(ping.indexer, "Blockfrost's indexer accepts the key");
        let head: ChainHead = client.call("chain.head", &none, Duration::from_secs(60)).await.unwrap();
        assert!(head.timestamp > 1_700_000_000_000, "the node answers with its latest block time");
        sup.shutdown().await;
    }

    #[test]
    fn the_key_never_shows_in_debug_nor_in_errors() {
        let key = ProjectKey::parse(KEY).unwrap();
        assert_eq!(format!("{key:?}"), "ProjectKey(<redacted>)");
        assert_eq!(serde_json::to_value(&key).unwrap(), serde_json::json!(KEY), "it must reach the sidecar");
        let err = serde_json::from_str::<ProjectKey>("\"preprod key with spaces 0123456789\"").unwrap_err();
        assert!(!err.to_string().contains("spaces"), "{err}");
        // Once the core holds a key, the log masks it.
        assert!(!crate::redact::redact(&format!("x {KEY} y")).contains(KEY));
    }
}
