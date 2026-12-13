//! What each mailbox needs to read the server's bulletin of news (`mail::bulletin`): its tag key, the id of the
//! server secret that key comes from, and up to which minute its news are known to be here.

use rusqlite::params;

use super::{Bytes32, LocalStore, Result};

/// A mailbox's tag key as the server gave it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BulletinKey {
    /// Names the server secret the key comes from: a bulletin with another id is not for this key.
    pub id: [u8; 8],
    pub key: Bytes32,
    /// Every minute (Unix minutes) before this one is settled: its mail, if any, is already here. `None`: unknown.
    pub checked: Option<u64>,
}

/// The key stays out of the logs.
impl std::fmt::Debug for BulletinKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BulletinKey").field("checked", &self.checked).finish_non_exhaustive()
    }
}

impl LocalStore {
    /// The tag key of `addr_key`, if its server ever gave one.
    pub fn bulletin_key(&self, addr_key: &Bytes32) -> Result<Option<BulletinKey>> {
        self.query_opt("SELECT key_id, key, checked FROM bulletin_keys WHERE addr_key = ?1", [addr_key], |r| {
            let checked: Option<i64> = r.get(2)?;
            Ok(BulletinKey { id: r.get(0)?, key: r.get(1)?, checked: checked.and_then(|m| u64::try_from(m).ok()) })
        })
    }

    /// Keeps the tag key the server gave `addr_key`. A key or an id that differs from the stored one starts afresh
    /// (nothing is known to be settled under it); the same one changes nothing.
    pub fn set_bulletin_key(&self, addr_key: &Bytes32, id: &[u8; 8], key: &Bytes32) -> Result<()> {
        self.exec(
            "INSERT INTO bulletin_keys (addr_key, key_id, key, checked) VALUES (?1, ?2, ?3, NULL)
             ON CONFLICT(addr_key) DO UPDATE SET key_id = excluded.key_id, key = excluded.key, checked = NULL
             WHERE key_id <> excluded.key_id OR key <> excluded.key",
            params![addr_key, id, key],
        )
    }

    /// Every minute before `minute` is settled for `addr_key`, as told by the bulletin of the secret `id`. Never
    /// moves back, and does nothing if the mailbox's key is of another secret by now.
    pub fn set_bulletin_checked(&self, addr_key: &Bytes32, id: &[u8; 8], minute: u64) -> Result<()> {
        let minute = i64::try_from(minute).unwrap_or(i64::MAX);
        self.exec(
            "UPDATE bulletin_keys SET checked = ?3
             WHERE addr_key = ?1 AND key_id = ?2 AND (checked IS NULL OR checked < ?3)",
            params![addr_key, id, minute],
        )
    }
}
