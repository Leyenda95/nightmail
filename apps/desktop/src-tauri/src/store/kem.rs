//! X-Wing keys (`crate::envelope`, `mail::kem`): the ones the mail server handed out for other addresses, and what
//! the server is known to hold of our own.
//!
//! - `kem_keys`: a key is stored only after its hash was found equal to the `encPk` the registry holds for its
//!   address, and is read again without asking anybody. Whole groups are stored, as they came: the table holds at
//!   least 50 addresses for each one written to and no date or order, so it does not single out a correspondent.
//! - `kem_published`: one row per own address once this installation has dealt with its key.

use rusqlite::params;

use super::{Bytes32, LocalStore, Result};

/// What this installation knows of the mail server having the key of one of our addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KemPublished {
    /// The server said it has the key (it took it, or handed it out).
    pub confirmed: bool,
    /// When to look again (local Unix seconds).
    pub check_at: i64,
}

impl LocalStore {
    /// The stored X-Wing key of `addr_key`, if any.
    pub fn kem_key(&self, addr_key: &Bytes32) -> Result<Option<Vec<u8>>> {
        self.query_opt("SELECT public_key FROM kem_keys WHERE addr_key = ?1", [addr_key], |r| r.get(0))
    }

    /// Stores keys already checked against the registry. One already stored is left as it is: the key of an address
    /// never changes. One transaction.
    pub fn keep_kem_keys(&self, keys: &[(Bytes32, Vec<u8>)]) -> Result<()> {
        self.write(|tx| {
            for (addr_key, public_key) in keys {
                tx.execute(
                    "INSERT INTO kem_keys (addr_key, public_key) VALUES (?1, ?2) ON CONFLICT(addr_key) DO NOTHING",
                    params![addr_key, public_key],
                )?;
            }
            Ok(())
        })
    }

    /// How many keys are stored.
    pub fn kem_key_count(&self) -> Result<i64> {
        Ok(self.query_opt("SELECT COUNT(*) FROM kem_keys", [], |r| r.get(0))?.unwrap_or(0))
    }

    /// What is known of the mail server having the key of our address `addr_key`; `None` if this installation never
    /// dealt with it.
    pub fn kem_published(&self, addr_key: &Bytes32) -> Result<Option<KemPublished>> {
        self.query_opt("SELECT confirmed, check_at FROM kem_published WHERE addr_key = ?1", [addr_key], |r| {
            Ok(KemPublished { confirmed: r.get(0)?, check_at: r.get(1)? })
        })
    }

    /// Notes whether the server has the key of our address `addr_key`, and when to look again.
    pub fn set_kem_published(&self, addr_key: &Bytes32, confirmed: bool, check_at: i64) -> Result<()> {
        self.exec(
            "INSERT INTO kem_published (addr_key, confirmed, check_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(addr_key) DO UPDATE SET confirmed = excluded.confirmed, check_at = excluded.check_at",
            params![addr_key, confirmed, check_at],
        )
    }

    /// Whether `addr_key` is one of our addresses registered before the registry held the hash of an X-Wing key:
    /// nobody can write to it any more. A missing address is not.
    pub fn is_address_outdated(&self, addr_key: &Bytes32) -> Result<bool> {
        let sql = "SELECT 1 FROM addresses WHERE addr_key = ?1 AND outdated = 1";
        Ok(self.query_opt(sql, [addr_key], |_| Ok(()))?.is_some())
    }

    /// Every address becomes one registered before the X-Wing keys, as the migration leaves those of an older
    /// profile.
    #[cfg(test)]
    pub fn mark_addresses_outdated(&self) -> Result<()> {
        self.exec("UPDATE addresses SET outdated = 1", [])
    }

    /// Our outdated addresses ([`Self::is_address_outdated`]), abandoned or not.
    pub fn outdated_addresses(&self) -> Result<Vec<Bytes32>> {
        self.query_all("SELECT addr_key FROM addresses WHERE outdated = 1", [], |r| r.get(0))
    }
}
