//! What this device has seen in the registry, kept so a later read cannot take it back: the
//! contract only ever inserts addresses, so the record of an address (its kind, its keys, its slot nullifier and its
//! sealed name) never changes and never goes away. Every record a registry read showed is pinned here the first
//! time; `orchestrator::pins` refuses any later read that contradicts a pin, and writes down an alarm for the user
//! ([`KeyAlarm`]). One database per (network, contract), so the pins are those of one registry.

use rusqlite::params;
use serde::{Deserialize, Serialize};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};

use super::{Bytes32, LocalStore, Result, SlotKind};

/// The record of one address as the registry first showed it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RegistryPin {
    pub addr_key: Bytes32,
    pub kind: SlotKind,
    pub enc_pk: Bytes32,
    pub auth_pk: Bytes32,
    /// SHA-256 of the rest of the record (slot nullifier and sealed name), which never changes either.
    pub rest: Bytes32,
    /// Whether this device has used the address as a correspondent (written to it, or checked mail from it).
    pub used: bool,
}

/// The keys stay out of the logs.
impl std::fmt::Debug for RegistryPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryPin").field("kind", &self.kind).finish_non_exhaustive()
    }
}

sql_enum! {
    /// What went wrong with the keys of an address. `Changed`: a registry read showed another record (other keys)
    /// for an address already seen. `Missing`: a read at the same height or later no longer had an address already
    /// seen. `ServerSeal`: the mail server sealed mail for one of our mailboxes that its key does not open.
    /// `ServerAuth`: the mail server keeps refusing the signature of one of our mailboxes: it holds another key for
    /// it, or none.
    KeyAlarmKind {
        Changed => "registry-changed",
        Missing => "registry-missing",
        ServerSeal => "server-seal",
        ServerAuth => "server-auth",
    }
}

/// One alarm about the keys of an address, until the user closes its notice. `address` is personal data and hidden
/// from `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyAlarm {
    pub id: i64,
    pub kind: KeyAlarmKind,
    pub addr_key: Bytes32,
    /// The address as text, when this device knows it: one of ours, or one it has used as a correspondent.
    pub address: Option<String>,
    /// One of this profile's own addresses.
    pub own: bool,
    /// Unix seconds UTC.
    pub first_at: i64,
    pub last_at: i64,
}

opaque_debug!(KeyAlarm { id, kind, own, first_at, last_at });

const REGISTRY_HEIGHT_KEY: &str = "registry.height";
/// Alarms kept at most: a registry read that contradicts everything would otherwise fill the table.
pub const MAX_KEY_ALARMS: i64 = 200;

impl LocalStore {
    /// Every pinned record, and the highest block a pinned read was at.
    pub fn registry_pins(&self) -> Result<(Vec<RegistryPin>, u32)> {
        let pins = self.query_all(
            "SELECT addr_key, kind, enc_pk, auth_pk, rest, address IS NOT NULL FROM registry_pins",
            [],
            |r| {
                Ok(RegistryPin {
                    addr_key: r.get(0)?,
                    kind: r.get(1)?,
                    enc_pk: r.get(2)?,
                    auth_pk: r.get(3)?,
                    rest: r.get(4)?,
                    used: r.get(5)?,
                })
            },
        )?;
        let height = self
            .get_meta(REGISTRY_HEIGHT_KEY)?
            .and_then(|v| String::from_utf8(v).ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        Ok((pins, height))
    }

    /// Pins records seen for the first time (one already pinned is left as it is) and notes the height of the read,
    /// which never goes back. One transaction.
    pub fn pin_registry(&self, new: &[RegistryPin], height: u32, now: i64) -> Result<()> {
        self.write(|tx| {
            for pin in new {
                tx.execute(
                    "INSERT INTO registry_pins (addr_key, kind, enc_pk, auth_pk, rest, first_seen)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(addr_key) DO NOTHING",
                    params![pin.addr_key, pin.kind, pin.enc_pk, pin.auth_pk, pin.rest, now],
                )?;
            }
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value
                 WHERE CAST(CAST(meta.value AS TEXT) AS INTEGER) < ?3",
                params![REGISTRY_HEIGHT_KEY, height.to_string().as_bytes(), height],
            )?;
            Ok(())
        })
    }

    /// This device used the pinned address as a correspondent, written `address`: an alarm about it can name it.
    pub fn mark_pin_used(&self, addr_key: &Bytes32, address: &str) -> Result<()> {
        self.exec(
            "UPDATE registry_pins SET address = ?2 WHERE addr_key = ?1 AND address IS NULL",
            params![addr_key, address],
        )
    }

    /// Writes down an alarm about `addr_key`, naming the address if this device knows it (one of ours, or a
    /// correspondent's). The same alarm again only moves its last time: a closed notice stays closed. `true` if it is
    /// new. Past [`MAX_KEY_ALARMS`] nothing more is kept.
    pub fn raise_key_alarm(&self, kind: KeyAlarmKind, addr_key: &Bytes32, now: i64) -> Result<bool> {
        self.write(|tx| {
            let moved = tx.execute(
                "UPDATE key_alarms SET last_at = ?3 WHERE kind = ?1 AND addr_key = ?2",
                params![kind, addr_key, now],
            )?;
            if moved > 0 {
                return Ok(false);
            }
            let count: i64 = tx.query_row("SELECT count(*) FROM key_alarms", [], |r| r.get(0))?;
            if count >= MAX_KEY_ALARMS {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO key_alarms (kind, addr_key, address, own, first_at, last_at)
                 VALUES (?1, ?2,
                   coalesce((SELECT display FROM addresses WHERE addr_key = ?2),
                            (SELECT address FROM registry_pins WHERE addr_key = ?2)),
                   EXISTS(SELECT 1 FROM addresses WHERE addr_key = ?2), ?3, ?3)",
                params![kind, addr_key, now],
            )?;
            Ok(true)
        })
    }

    /// The alarms whose notice the user has not closed: our own addresses first, then correspondents, oldest first.
    pub fn key_alarms(&self) -> Result<Vec<KeyAlarm>> {
        self.query_all(
            "SELECT id, kind, addr_key, address, own, first_at, last_at FROM key_alarms WHERE dismissed = 0
             ORDER BY own DESC, address IS NULL, first_at, id",
            [],
            |r| {
                Ok(KeyAlarm {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    addr_key: r.get(2)?,
                    address: r.get(3)?,
                    own: r.get(4)?,
                    first_at: r.get(5)?,
                    last_at: r.get(6)?,
                })
            },
        )
    }

    /// The user closed the notice: the alarms it showed (`ids`) are not shown again. They stay in the table, so the
    /// same contradiction seen again does not open a new notice.
    pub fn dismiss_key_alarms(&self, ids: &[i64]) -> Result<()> {
        self.write(|tx| {
            for id in ids {
                tx.execute("UPDATE key_alarms SET dismissed = 1 WHERE id = ?1", [id])?;
            }
            Ok(())
        })
    }
}
