//! Isolation keys: which Tor circuit a connection may share with others.
//!
//! A key travels as the SOCKS5 user name of a connection to the bridge (`socks`); the bridge turns it into an arti
//! [`IsolationToken`] through an [`IsolationTable`]. Connections with the same key may share a circuit, connections
//! with different keys never do. Two shapes:
//! - [`IsolationKey::scoped`]: the same parts give the same key for the whole run of the app (one path per profile and
//!   mailbox, for example). The parts never appear in it: it is a keyed hash with a secret drawn at startup, so a key
//!   seen in a log or a proxy URL says nothing about the mailbox, and keys from different runs never match.
//! - [`IsolationKey::fresh`]: random, for one use only (a new path for each delivery, for example).
//!
//! The table forgets a key that has not been used for [`IDLE_EXPIRY`], and keeps at most [`MAX_KEYS`] (the least
//! recently used goes first): it never grows without limit. A key used again after it was forgotten simply gets a new
//! token, that is, a new circuit, as arti closes idle circuits by itself well before that anyway.

use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use arti_client::IsolationToken;
use sha2::{Digest, Sha256};

use crate::crypto::random_bytes;

/// A key unused for this long is forgotten. Mailboxes are checked every 10-30 s, so their keys stay; arti closes idle
/// onion circuits after 9-22 minutes anyway.
pub const IDLE_EXPIRY: Duration = Duration::from_secs(30 * 60);
/// Most keys kept at once: the least recently used is forgotten first beyond this.
pub const MAX_KEYS: usize = 4096;

/// Prefixes that tell the two shapes apart (they never collide: the rest is hex of the same length).
const SCOPED: &str = "s-";
const FRESH: &str = "f-";
/// Hex characters after the prefix (128 bits).
const KEY_HEX: usize = 32;

/// The secret that keys [`IsolationKey::scoped`] for this run of the app.
fn run_secret() -> &'static [u8; 32] {
    static SECRET: OnceLock<[u8; 32]> = OnceLock::new();
    SECRET.get_or_init(random_bytes::<32>)
}

/// Which circuits a connection may share: the SOCKS5 user name given to the bridge. Always 34 ASCII characters, so it
/// fits a SOCKS5 user name (1-255 bytes) and a proxy URL without escaping.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct IsolationKey(String);

impl IsolationKey {
    /// The same key for the same `parts`, for the whole run (see the module docs). The parts are length-prefixed, so
    /// `["ab", "c"]` and `["a", "bc"]` differ.
    pub fn scoped(parts: &[&str]) -> Self {
        let mut hash = Sha256::new();
        hash.update(run_secret());
        for part in parts {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        let digest = hash.finalize();
        Self(format!("{SCOPED}{}", &hex::encode(digest)[..KEY_HEX]))
    }

    /// A new key that nothing else uses: a new circuit.
    pub fn fresh() -> Self {
        Self(format!("{FRESH}{}", hex::encode(random_bytes::<{ KEY_HEX / 2 }>())))
    }

    /// The SOCKS5 user name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Keys are not secret but tie connections together: shown shortened.
impl fmt::Debug for IsolationKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IsolationKey({}…)", &self.0[..8])
    }
}

/// SOCKS5 user name → arti isolation token, with expiry (see the module docs).
pub struct IsolationTable {
    entries: HashMap<Vec<u8>, Entry>,
    idle_expiry: Duration,
    max_keys: usize,
}

struct Entry {
    token: IsolationToken,
    last_used: Instant,
}

impl Default for IsolationTable {
    fn default() -> Self {
        Self::new(IDLE_EXPIRY, MAX_KEYS)
    }
}

impl IsolationTable {
    pub fn new(idle_expiry: Duration, max_keys: usize) -> Self {
        Self { entries: HashMap::new(), idle_expiry, max_keys: max_keys.max(1) }
    }

    /// The token for `user` at `now`: the one it had if it was used less than the expiry ago, otherwise a new one.
    /// Any user name works (the bridge already checked the password): keys made elsewhere are not refused.
    pub fn token(&mut self, user: &[u8], now: Instant) -> IsolationToken {
        let idle_expiry = self.idle_expiry;
        if let Some(entry) = self.entries.get_mut(user) {
            if now.saturating_duration_since(entry.last_used) < idle_expiry {
                entry.last_used = now;
                return entry.token;
            }
            self.entries.remove(user);
        }
        self.forget_expired(now);
        if self.entries.len() >= self.max_keys {
            self.forget_least_recent();
        }
        let token = IsolationToken::new();
        self.entries.insert(user.to_vec(), Entry { token, last_used: now });
        token
    }

    /// A new token for `user` from now on, in place of the one it had: its next connections go on a new circuit (with
    /// another exit). For a circuit whose exit stopped answering: arti would otherwise keep using it for that key.
    pub fn renew(&mut self, user: &[u8], now: Instant) -> IsolationToken {
        self.entries.remove(user);
        self.token(user, now)
    }

    /// How many keys it remembers now.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    fn forget_expired(&mut self, now: Instant) {
        let idle_expiry = self.idle_expiry;
        self.entries.retain(|_, entry| now.saturating_duration_since(entry.last_used) < idle_expiry);
    }

    fn forget_least_recent(&mut self) {
        let oldest = self.entries.iter().min_by_key(|(_, entry)| entry.last_used).map(|(user, _)| user.clone());
        if let Some(user) = oldest {
            self.entries.remove(&user);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_keys_repeat_within_the_run_and_hide_their_parts() {
        let a = IsolationKey::scoped(&["profile-1", "mailbox", "alice@nightmail.local"]);
        assert_eq!(a, IsolationKey::scoped(&["profile-1", "mailbox", "alice@nightmail.local"]));
        assert_ne!(a, IsolationKey::scoped(&["profile-1", "mailbox", "bob@nightmail.local"]));
        assert_ne!(a, IsolationKey::scoped(&["profile-2", "mailbox", "alice@nightmail.local"]));
        assert_ne!(IsolationKey::scoped(&["ab", "c"]), IsolationKey::scoped(&["a", "bc"]), "parts are length-prefixed");
        assert!(!a.as_str().contains("alice"));
        assert!(a.as_str().starts_with(SCOPED));
        assert_eq!(a.as_str().len(), SCOPED.len() + KEY_HEX);
        assert!(!format!("{a:?}").contains(&a.as_str()[8..]), "Debug shortens it");
    }

    #[test]
    fn fresh_keys_never_repeat_and_never_look_scoped() {
        let (one, two) = (IsolationKey::fresh(), IsolationKey::fresh());
        assert_ne!(one, two);
        for key in [&one, &two] {
            assert!(key.as_str().starts_with(FRESH));
            assert_eq!(key.as_str().len(), FRESH.len() + KEY_HEX);
            assert!(key.as_str().bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "fits a proxy URL as is");
        }
    }

    #[test]
    fn the_same_user_keeps_its_token_and_another_user_gets_another() {
        let mut table = IsolationTable::default();
        let now = Instant::now();
        let a = table.token(b"user-a", now);
        let b = table.token(b"user-b", now);
        assert_ne!(a, b);
        assert_eq!(table.token(b"user-a", now + Duration::from_secs(60)), a);
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn an_idle_user_is_forgotten_and_comes_back_on_a_new_circuit() {
        let mut table = IsolationTable::new(Duration::from_secs(100), 10);
        let start = Instant::now();
        let a = table.token(b"a", start);
        // Used again before the expiry: same token, and the expiry starts over.
        assert_eq!(table.token(b"a", start + Duration::from_secs(99)), a);
        assert_eq!(table.token(b"a", start + Duration::from_secs(198)), a);
        // Idle for the whole expiry: a new token.
        let later = start + Duration::from_secs(298);
        assert_ne!(table.token(b"a", later), a);
        // Any insertion forgets the others that expired meanwhile.
        table.token(b"b", later);
        table.token(b"c", later + Duration::from_secs(150));
        assert_eq!(table.len(), 1, "a and b expired when c came");
    }

    #[test]
    fn a_renewed_user_gets_a_new_token_and_keeps_it() {
        let mut table = IsolationTable::default();
        let now = Instant::now();
        let old = table.token(b"a", now);
        let other = table.token(b"b", now);
        let new = table.renew(b"a", now);
        assert_ne!(new, old);
        assert_eq!(table.token(b"a", now + Duration::from_secs(1)), new);
        assert_eq!(table.token(b"b", now + Duration::from_secs(1)), other, "the others keep theirs");
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn the_table_never_grows_beyond_its_limit() {
        let mut table = IsolationTable::new(IDLE_EXPIRY, 3);
        let start = Instant::now();
        let first = table.token(b"1", start);
        let second = table.token(b"2", start + Duration::from_secs(1));
        table.token(b"3", start + Duration::from_secs(2));
        // "1" is used again: now "2" is the least recent and goes when "4" comes.
        assert_eq!(table.token(b"1", start + Duration::from_secs(3)), first);
        table.token(b"4", start + Duration::from_secs(4));
        assert_eq!(table.len(), 3);
        assert_eq!(table.token(b"1", start + Duration::from_secs(5)), first, "kept");
        assert_ne!(table.token(b"2", start + Duration::from_secs(6)), second, "forgotten: a new circuit");
        assert_eq!(table.len(), 3);
    }
}
