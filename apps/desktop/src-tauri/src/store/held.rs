//! What this installation holds of the mail still on the server, and which of the profile's other installations said
//! they hold it too (migration v25). It is what lets mail leave the server before its
//! time is over: once every installation has it, or a week after the first one downloaded it (`mail::devices`,
//! [`DeleteRule`]). Nothing here is used unless the setting is on ([`LocalStore::holding_enabled`], off unless set).
//!
//! - A **unit** is what the server deletes in one piece: a message of a mailbox's list ([`MAIL`]), a tranche of its
//!   drawer ([`TRANCHE`]) or a message left in the boxes of a conversation ([`BOXED`], with the boxes it takes and the
//!   secret that collects each).
//! - `here`: stored on this installation **and read back**: a message's stored bytes are read again and compared with
//!   the digest taken of them in memory when they were stored ([`LocalStore::verify_message`]). Only then is it told
//!   to the others, and only then may this installation ask the server to delete it.
//! - `first_at`: when the first installation downloaded it, as far as this one knows, by the mail server's clock
//!   (`NULL` until one is heard): the week counts from it.
//!
//! **The marks that stay between the installations** ([`LocalStore::marks_local`], off unless set): read marks stop
//! going to the server.

use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

use super::{Bytes32, LocalStore, Result};

pub const MAIL: u8 = 1;
pub const TRANCHE: u8 = 2;
pub const BOXED: u8 = 3;

const HOLDING_KEY: &str = "delete_when_held";
const MARKS_LOCAL_KEY: &str = "marks_local";
/// A unit nobody deleted is forgotten after this long: the server's own time for it is over by then.
const KEEP: i64 = 75 * 24 * 3600;

/// One thing the server holds for an address of ours ([the module](self)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Unit {
    pub kind: u8,
    pub addr_key: Bytes32,
    pub id: [u8; 16],
}

impl Unit {
    /// The unit of a message or tranche the server names with 32 hex digits; `None` for any other name.
    pub fn named(kind: u8, addr_key: Bytes32, server_id: &str) -> Option<Self> {
        let id = hex::decode(server_id).ok()?.try_into().ok()?;
        Some(Self { kind, addr_key, id })
    }

    pub fn name(&self) -> String {
        hex::encode(self.id)
    }
}

/// When a unit may be deleted from the server, as the profile's own channel sees things now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteRule {
    /// Every other installation of the profile, if they are all known for sure: a unit they all said they hold may
    /// go. Empty: this is the only one. `None`: it cannot be known now, so only the week counts.
    pub everyone: Option<Vec<[u8; 16]>>,
    /// A unit first downloaded at this moment (the mail server's clock) or before may go whoever lacks it.
    pub before: i64,
}

/// The SHA-256 of a message's bytes as they are about to be stored.
pub(super) fn digest(raw: &[u8]) -> [u8; 32] {
    Sha256::digest(raw).into()
}

/// Notes the digest of the message just inserted (on the caller's connection or transaction). A database from before
/// v25 has nowhere to keep it (only tests write to one): the message is stored all the same, and never held.
pub(super) fn note_digest(conn: &rusqlite::Connection, message_id: i64, raw: &[u8]) -> Result<()> {
    match conn.execute("UPDATE messages SET raw_digest = ?2 WHERE id = ?1", params![message_id, digest(raw)]) {
        Err(rusqlite::Error::SqliteFailure(_, Some(text))) if text.contains("no such column") => Ok(()),
        other => Ok(other.map(drop)?),
    }
}

/// Whether the user's deletion of that message needs no request of its own to the server: the marks stay between the
/// installations and the message leaves the server by the rule (inside the caller's transaction).
pub(super) fn deletion_stays(tx: &Transaction<'_>, addr_key: &Bytes32, server_id: &str) -> Result<bool> {
    let on = |key: &str| -> Result<bool> {
        let value: Option<Vec<u8>> = tx.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).optional()?;
        Ok(value.as_deref() == Some(b"1"))
    };
    if !on(MARKS_LOCAL_KEY)? || !on(HOLDING_KEY)? {
        return Ok(false);
    }
    let Some(unit) = Unit::named(MAIL, *addr_key, server_id) else { return Ok(false) };
    let sql = "SELECT 1 FROM held_units WHERE kind = ?1 AND addr_key = ?2 AND unit = ?3 AND here = 1";
    Ok(tx.query_row(sql, params![unit.kind, unit.addr_key, unit.id], |r| r.get::<_, i64>(0)).optional()?.is_some())
}

/// Reads the stored message `server_id` of `addr_key` back ([`LocalStore::verify_message`]); `None`: no such message.
fn read_back(conn: &rusqlite::Connection, addr_key: &Bytes32, server_id: &str) -> Result<Option<bool>> {
    let sql = "SELECT raw_digest, deleted FROM messages WHERE addr_key = ?1 AND server_id = ?2";
    let row = super::first(conn, sql, params![addr_key, server_id], |r| {
        Ok((r.get::<_, Option<Vec<u8>>>(0)?, r.get::<_, bool>(1)?))
    })?;
    let Some((kept, deleted)) = row else { return Ok(None) };
    // Nothing to compare with (or nobody needs its bytes): the stored bytes are not read at all.
    let Some(kept) = kept.filter(|_| !deleted) else { return Ok(Some(deleted)) };
    let sql = "SELECT raw FROM messages WHERE addr_key = ?1 AND server_id = ?2";
    let raw = super::first(conn, sql, params![addr_key, server_id], |r| r.get::<_, Vec<u8>>(0))?;
    let Some(mut raw) = raw else { return Ok(None) };
    let same = kept.as_slice() == digest(&raw).as_slice();
    zeroize::Zeroize::zeroize(&mut raw);
    Ok(Some(same))
}

/// The units of `kind` (of `addr_key`, if given) that `rule` lets go, oldest first. A message is read back once more
/// before it is let go: one that no longer reads as stored stays on the server (a box that only brought a receipt
/// has no message to read).
fn due(tx: &Transaction<'_>, kind: u8, addr_key: Option<&Bytes32>, rule: &DeleteRule, limit: u32) -> Result<Vec<(Unit, Vec<u8>)>> {
    let sql = "SELECT addr_key, unit, first_at, boxes FROM held_units
               WHERE kind = ?1 AND here = 1 AND (?2 IS NULL OR addr_key = ?2) ORDER BY noted_at, unit";
    let rows = super::all(tx, sql, params![kind, addr_key], |r| {
        Ok((r.get::<_, Bytes32>(0)?, r.get::<_, [u8; 16]>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, Option<Vec<u8>>>(3)?))
    })?;
    let mut holder = tx.prepare_cached(
        "SELECT 1 FROM unit_holders WHERE kind = ?1 AND addr_key = ?2 AND unit = ?3 AND device = ?4",
    )?;
    let mut found = Vec::new();
    for (addr_key, id, first_at, boxes) in rows {
        if found.len() >= limit as usize {
            break;
        }
        let late = first_at.is_some_and(|at| at <= rule.before);
        let mut all = rule.everyone.is_some();
        for device in rule.everyone.iter().flatten() {
            all = all && holder.exists(params![kind, addr_key, id, device])?;
        }
        if !(late || all) {
            continue;
        }
        let unit = Unit { kind, addr_key, id };
        let stored = match kind {
            MAIL => read_back(tx, &addr_key, &unit.name())? == Some(true),
            BOXED => read_back(tx, &addr_key, &unit.name())? != Some(false),
            _ => true,
        };
        if stored {
            found.push((unit, boxes.unwrap_or_default()));
        } else {
            log::error!("a stored message no longer reads back as stored: it is left on the server");
        }
    }
    Ok(found)
}

impl LocalStore {
    /// Whether mail leaves the server once every installation holds it, or a week after the first download (off unless
    /// set).
    pub fn holding_enabled(&self) -> Result<bool> {
        Ok(self.get_meta(HOLDING_KEY)?.as_deref() == Some(b"1"))
    }

    pub fn set_holding_enabled(&self, on: bool) -> Result<()> {
        self.set_switch(HOLDING_KEY, on)
    }

    /// Whether read marks stay between the profile's installations and no longer go to the server (off unless set).
    pub fn marks_local(&self) -> Result<bool> {
        Ok(self.get_meta(MARKS_LOCAL_KEY)?.as_deref() == Some(b"1"))
    }

    /// Turned on, the read marks that were waiting for the server are forgotten: they never go.
    pub fn set_marks_local(&self, on: bool) -> Result<()> {
        self.set_switch(MARKS_LOCAL_KEY, on)?;
        if on {
            self.forget_read_marks()?;
        }
        Ok(())
    }

    fn set_switch(&self, key: &str, on: bool) -> Result<()> {
        if on { self.set_meta(key, b"1") } else { self.exec("DELETE FROM meta WHERE key = ?1", [key]) }
    }

    pub(super) fn forget_read_marks(&self) -> Result<()> {
        self.exec("DELETE FROM read_marks", [])?;
        self.exec("DELETE FROM copy_read_marks", [])
    }

    /// Reads the stored message `server_id` of `addr_key` back: `true` if its bytes are the ones it was stored with
    /// (or it is one the user deleted, whose bytes nobody needs). `false`: not here, stored before digests were kept
    /// (or brought by a copy), or not what was stored.
    pub fn verify_message(&self, addr_key: &Bytes32, server_id: &str) -> Result<bool> {
        Ok(read_back(&self.conn(), addr_key, server_id)? == Some(true))
    }

    /// This installation holds `unit`, read back, downloaded at `at` by the mail server's clock if it is known.
    /// `boxes`: for a message in boxes, each box's id and collect secret, one after the other.
    pub fn hold(&self, unit: &Unit, boxes: Option<&[u8]>, at: Option<i64>, now: i64) -> Result<()> {
        self.exec(
            "INSERT INTO held_units (kind, addr_key, unit, first_at, here, boxes, noted_at) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6)
             ON CONFLICT(kind, addr_key, unit) DO UPDATE SET here = 1, boxes = COALESCE(excluded.boxes, boxes),
               first_at = CASE WHEN first_at IS NULL OR excluded.first_at < first_at THEN COALESCE(excluded.first_at, first_at)
                               ELSE first_at END",
            params![unit.kind, unit.addr_key, unit.id, at, boxes, now],
        )
    }

    /// [`Self::hold`] for the messages `server_ids` of `addr_key`'s list that are stored here and not held yet, each
    /// read back first ([`Self::verify_message`]). Returns how many of them do not read back as stored (or were never
    /// stored with a digest): those stay on the server.
    pub fn hold_messages(&self, addr_key: &Bytes32, server_ids: &[String], at: Option<i64>, now: i64) -> Result<usize> {
        let mut unread = 0;
        for server_id in server_ids {
            let Some(unit) = Unit::named(MAIL, *addr_key, server_id) else { continue };
            if self.holds(&unit)? {
                continue;
            }
            if self.verify_message(addr_key, server_id)? {
                self.hold(&unit, None, at, now)?;
            } else {
                unread += 1;
            }
        }
        Ok(unread)
    }

    /// The units without a moment of first download get `at` (the mail server's clock, heard now): later than the
    /// true one, never earlier.
    pub fn date_held(&self, at: i64) -> Result<()> {
        self.exec("UPDATE held_units SET first_at = ?1 WHERE first_at IS NULL", [at])
    }

    /// Whether this installation holds `unit`, read back.
    pub fn holds(&self, unit: &Unit) -> Result<bool> {
        let sql = "SELECT 1 FROM held_units WHERE kind = ?1 AND addr_key = ?2 AND unit = ?3 AND here = 1";
        Ok(self.query_opt(sql, params![unit.kind, unit.addr_key, unit.id], |r| r.get::<_, i64>(0))?.is_some())
    }

    /// Up to `limit` units held here that the other installations have not been told of.
    pub fn held_untold(&self, limit: u32) -> Result<Vec<Unit>> {
        let sql = "SELECT kind, addr_key, unit FROM held_units WHERE here = 1 AND told = 0 ORDER BY kind, addr_key, unit LIMIT ?1";
        self.query_all(sql, [limit], |r| Ok(Unit { kind: r.get(0)?, addr_key: r.get(1)?, id: r.get(2)? }))
    }

    /// The others have been told of these.
    pub fn held_told(&self, units: &[Unit]) -> Result<()> {
        self.write(|tx| {
            for unit in units {
                let sql = "UPDATE held_units SET told = 1 WHERE kind = ?1 AND addr_key = ?2 AND unit = ?3";
                tx.execute(sql, params![unit.kind, unit.addr_key, unit.id])?;
            }
            Ok(())
        })
    }

    /// A new installation is there: it is told of everything held here again.
    pub fn held_tell_again(&self) -> Result<()> {
        self.exec("UPDATE held_units SET told = 0 WHERE here = 1", [])
    }

    /// Installation `device` says it holds these units of `addr_key`, heard at `at` by the mail server's clock if
    /// known: for one not known here, that is when it was first downloaded. Nothing is kept with the setting off.
    pub fn held_by(&self, kind: u8, addr_key: &Bytes32, ids: &[[u8; 16]], device: &[u8; 16], at: Option<i64>, now: i64) -> Result<()> {
        if ![MAIL, TRANCHE, BOXED].contains(&kind) || !self.holding_enabled()? {
            return Ok(());
        }
        self.write(|tx| {
            for id in ids {
                tx.execute(
                    "INSERT INTO held_units (kind, addr_key, unit, first_at, here, noted_at) VALUES (?1, ?2, ?3, ?4, 0, ?5)
                     ON CONFLICT(kind, addr_key, unit) DO UPDATE SET
                       first_at = CASE WHEN first_at IS NULL OR excluded.first_at < first_at
                                       THEN COALESCE(excluded.first_at, first_at) ELSE first_at END",
                    params![kind, addr_key, id, at, now],
                )?;
                tx.execute(
                    "INSERT INTO unit_holders (kind, addr_key, unit, device) VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
                    params![kind, addr_key, id, device],
                )?;
            }
            Ok(())
        })
    }

    /// Up to `limit` units of `kind` (of `addr_key`, if given) that `rule` lets go from the server, each with its boxes.
    pub fn held_due(&self, kind: u8, addr_key: Option<&Bytes32>, rule: &DeleteRule, limit: u32) -> Result<Vec<(Unit, Vec<u8>)>> {
        self.write(|tx| due(tx, kind, addr_key, rule, limit))
    }

    /// Queues the deletion on the server of the messages of `addr_key`'s list that `rule` lets go: they leave with the
    /// mailbox's next batch of marks, like the ones the user deletes. Returns how many are waiting to go.
    pub fn release_mail(&self, addr_key: &Bytes32, rule: &DeleteRule, at: i64) -> Result<usize> {
        self.write(|tx| {
            let units = due(tx, MAIL, Some(addr_key), rule, u32::MAX)?;
            for (unit, _) in &units {
                super::deletions::queue_delete_mark(tx, addr_key, &unit.name(), at)?;
            }
            Ok(units.len())
        })
    }

    /// The server no longer has these units: nothing is kept about them.
    pub fn held_gone(&self, units: &[Unit]) -> Result<()> {
        self.write(|tx| {
            for unit in units {
                forget(tx, unit)?;
            }
            Ok(())
        })
    }

    /// Forgets the units noted longer ago than the server keeps anything.
    pub fn prune_held(&self, now: i64) -> Result<()> {
        self.write(|tx| {
            let old = now.saturating_sub(KEEP);
            tx.execute(
                "DELETE FROM unit_holders WHERE (kind, addr_key, unit) IN
                   (SELECT kind, addr_key, unit FROM held_units WHERE noted_at < ?1)",
                [old],
            )?;
            tx.execute("DELETE FROM held_units WHERE noted_at < ?1", [old])?;
            Ok(())
        })
    }

    /// Tests: makes every unit's first download `seconds` older.
    #[cfg(test)]
    pub fn age_held(&self, seconds: i64) -> Result<()> {
        self.exec("UPDATE held_units SET first_at = first_at - ?1", [seconds])
    }

    /// Tests: the units held here (read back), and those only known from other installations.
    #[cfg(test)]
    pub fn held_counts(&self) -> Result<(i64, i64)> {
        let count = |here: i64| -> Result<i64> {
            Ok(self.query_opt("SELECT count(*) FROM held_units WHERE here = ?1", [here], |r| r.get(0))?.unwrap_or(0))
        };
        Ok((count(1)?, count(0)?))
    }

    /// Tests: changes the stored bytes of a message, as a damaged disk would.
    #[cfg(test)]
    pub fn damage_message(&self, addr_key: &Bytes32, server_id: &str) -> Result<()> {
        let sql = "UPDATE messages SET raw = CAST(X'00' || raw AS BLOB) WHERE addr_key = ?1 AND server_id = ?2";
        self.run_found(sql, params![addr_key, server_id])
    }
}

/// Forgets `unit` (inside the caller's transaction).
pub(super) fn forget(tx: &Transaction<'_>, unit: &Unit) -> Result<()> {
    let args = params![unit.kind, unit.addr_key, unit.id];
    tx.execute("DELETE FROM unit_holders WHERE kind = ?1 AND addr_key = ?2 AND unit = ?3", args)?;
    tx.execute("DELETE FROM held_units WHERE kind = ?1 AND addr_key = ?2 AND unit = ?3", args)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::store::{Address, MessageFlags, NewMessage, ParsedFields, SlotKind, StoreScope};

    const ME: [u8; 32] = [1; 32];
    const A: &str = "000102030405060708090a0b0c0d0e0f";
    const B: &str = "101112131415161718191a1b1c1d1e1f";

    fn store() -> (TempDir, LocalStore) {
        let dir = TempDir::new().unwrap();
        let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
        let store = LocalStore::open(&dir.path().join("db"), &[7; 32], &scope).unwrap();
        let me = Address {
            addr_key: ME,
            kind: SlotKind::Mailbox,
            n: 0,
            j: 0,
            display: "me@nightmail.local".into(),
            name: Some("me".into()),
            created_at: 1,
        };
        store.insert_address(&me).unwrap();
        (dir, store)
    }

    fn mail(s: &LocalStore, server_id: &str) -> i64 {
        let message = NewMessage {
            addr_key: ME,
            server_id: server_id.into(),
            received_at: 100,
            size_bucket: 4096,
            raw: b"Subject: x\r\n\r\nhola".to_vec(),
            parsed: ParsedFields::default(),
        };
        s.insert_message(&message).unwrap().unwrap()
    }

    fn unit(server_id: &str) -> Unit {
        Unit::named(MAIL, ME, server_id).unwrap()
    }

    const NOBODY_ELSE: DeleteRule = DeleteRule { everyone: Some(Vec::new()), before: i64::MIN };

    #[test]
    fn both_settings_are_off_until_turned_on() {
        let (_d, s) = store();
        assert!(!s.holding_enabled().unwrap() && !s.marks_local().unwrap());
        s.set_holding_enabled(true).unwrap();
        s.set_marks_local(true).unwrap();
        assert!(s.holding_enabled().unwrap() && s.marks_local().unwrap());
        s.set_holding_enabled(false).unwrap();
        s.set_marks_local(false).unwrap();
        assert!(!s.holding_enabled().unwrap() && !s.marks_local().unwrap());
    }

    #[test]
    fn a_message_is_held_only_if_it_reads_back_as_it_was_stored() {
        let (_d, s) = store();
        mail(&s, A);
        mail(&s, B);
        s.damage_message(&ME, B).unwrap();
        assert!(s.verify_message(&ME, A).unwrap() && !s.verify_message(&ME, B).unwrap());
        assert!(!s.verify_message(&ME, "ffffffffffffffffffffffffffffffff").unwrap(), "not here");
        assert_eq!(s.hold_messages(&ME, &[A.into(), B.into(), "not an id".into()], Some(50), 60).unwrap(), 1);
        assert!(s.holds(&unit(A)).unwrap() && !s.holds(&unit(B)).unwrap());
        // Damaged after it was noted: read back once more before it is let go.
        assert_eq!(s.held_due(MAIL, Some(&ME), &NOBODY_ELSE, 10).unwrap().len(), 1);
        s.damage_message(&ME, A).unwrap();
        assert!(s.held_due(MAIL, Some(&ME), &NOBODY_ELSE, 10).unwrap().is_empty());
        assert_eq!(s.release_mail(&ME, &NOBODY_ELSE, 0).unwrap(), 0);
        assert!(s.pending_delete_marks(&ME, i64::MAX, 10).unwrap().is_empty());
    }

    #[test]
    fn it_goes_when_every_other_installation_has_it_or_a_week_after_the_first_download() {
        let (_d, s) = store();
        s.set_holding_enabled(true).unwrap();
        mail(&s, A);
        let (one, two) = ([1; 16], [2; 16]);
        let rule = |everyone: Option<Vec<[u8; 16]>>, before| DeleteRule { everyone, before };
        let due = |rule: &DeleteRule| s.held_due(MAIL, Some(&ME), rule, 10).unwrap().len();
        // Another one has it and this one does not: never this one's to delete.
        s.held_by(MAIL, &ME, &[unit(A).id], &one, Some(1000), 1000).unwrap();
        assert_eq!(due(&rule(Some(vec![]), i64::MAX)), 0);
        s.hold(&unit(A), None, Some(2000), 2000).unwrap();
        assert_eq!(due(&rule(None, 999)), 0, "the week counts from the first download, and it is not over");
        assert_eq!(due(&rule(None, 1000)), 1, "over, whoever lacks it");
        assert_eq!(due(&rule(Some(vec![one, two]), 0)), 0, "one of them has not said so");
        assert_eq!(due(&rule(Some(vec![one]), 0)), 1);
        s.held_by(MAIL, &ME, &[unit(A).id], &two, Some(5000), 5000).unwrap();
        assert_eq!(due(&rule(Some(vec![one, two]), 0)), 1);
        // Asked of the server with the mailbox's marks, and forgotten once the server has deleted it.
        assert_eq!(s.release_mail(&ME, &rule(Some(vec![one, two]), 0), 7).unwrap(), 1);
        assert_eq!(s.pending_delete_marks(&ME, 7, 10).unwrap(), [A]);
        s.deleted_on_server(&ME, &[A.into()]).unwrap();
        assert_eq!(s.held_counts().unwrap(), (0, 0));
        assert!(s.verify_message(&ME, A).unwrap(), "the mail stays here, whole");
    }

    #[test]
    fn a_unit_without_a_trusted_moment_never_goes_by_the_week_until_it_gets_one() {
        let (_d, s) = store();
        mail(&s, A);
        s.hold(&unit(A), None, None, 10).unwrap();
        let week = DeleteRule { everyone: None, before: i64::MAX };
        assert!(s.held_due(MAIL, None, &week, 10).unwrap().is_empty());
        s.date_held(500).unwrap();
        assert_eq!(s.held_due(MAIL, None, &DeleteRule { everyone: None, before: 499 }, 10).unwrap().len(), 0);
        assert_eq!(s.held_due(MAIL, None, &DeleteRule { everyone: None, before: 500 }, 10).unwrap().len(), 1);
        // A later download never moves it forward; an earlier one known moves it back.
        s.hold(&unit(A), None, Some(900), 10).unwrap();
        s.held_by(MAIL, &ME, &[unit(A).id], &[1; 16], Some(100), 10).unwrap();
        assert!(s.held_due(MAIL, None, &DeleteRule { everyone: None, before: 500 }, 10).unwrap().len() == 1);
        s.set_holding_enabled(true).unwrap();
        s.held_by(MAIL, &ME, &[unit(A).id], &[1; 16], Some(100), 10).unwrap();
        assert_eq!(s.held_due(MAIL, None, &DeleteRule { everyone: None, before: 100 }, 10).unwrap().len(), 1);
    }

    #[test]
    fn with_the_marks_kept_between_installations_no_read_mark_waits_for_the_server() {
        let (_d, s) = store();
        let id = mail(&s, A);
        let read = MessageFlags { is_read: Some(true), ..MessageFlags::default() };
        let delete = MessageFlags { deleted: Some(true), ..MessageFlags::default() };
        s.set_flags(id, &read).unwrap();
        assert!(s.has_read_marks(&ME, i64::MAX).unwrap(), "as ever with the setting off");
        s.set_marks_local(true).unwrap();
        assert!(!s.has_read_marks(&ME, i64::MAX).unwrap() && s.pending_read_marks(&ME, i64::MAX, 10).unwrap().is_empty());
        s.set_flags(id, &MessageFlags { is_read: Some(false), ..MessageFlags::default() }).unwrap();
        assert!(!s.has_marks(&ME, i64::MAX, true).unwrap());
        assert!(s.pending_read_marks(&ME, i64::MAX, 10).unwrap().is_empty());
        // Turned off again, what was marked meanwhile does not go: only what is marked from then on.
        s.set_marks_local(false).unwrap();
        assert!(!s.has_read_marks(&ME, i64::MAX).unwrap());
        s.set_marks_local(true).unwrap();
        // A deletion still reaches the server, unless the mail is held and leaves it by the rule.
        s.set_flags(id, &delete).unwrap();
        assert_eq!(s.pending_delete_marks(&ME, i64::MAX, 10).unwrap(), [A]);
        let other = mail(&s, B);
        s.set_holding_enabled(true).unwrap();
        s.hold(&unit(B), None, Some(1), 1).unwrap();
        s.set_flags(other, &delete).unwrap();
        assert_eq!(s.pending_delete_marks(&ME, i64::MAX, 10).unwrap(), [A], "nothing asked because of what the user did");
        assert_eq!(s.release_mail(&ME, &NOBODY_ELSE, 0).unwrap(), 1);
        assert_eq!(s.pending_delete_marks(&ME, i64::MAX, 10).unwrap(), [A, B]);
    }
}
