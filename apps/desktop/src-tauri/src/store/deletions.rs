//! Real deletions (migration v12): what the user deletes also goes from the server.
//!
//! - A **delete mark** (`delete_marks`) names an envelope of one of our mailboxes to delete on the server: a received
//!   mail the user deleted, an envelope the store dropped as a duplicate or replaced copy (one envelope on the server
//!   per stored message), or a copy envelope with nothing alive left in it. Queuing one drops the read mark of the same
//!   envelope: it is not marked read just before it goes. The marks wait like read marks (`queued_at`, may be ahead).
//! - A deleted received mail keeps its row (`deleted = 1`): it is this device's tombstone, so the same mail delivered
//!   again is dropped and delete-marked too (`store::inbox`). Once the server confirms the delete, the row's content is
//!   wiped ([`LocalStore::deleted_on_server`]).
//! - A deleted sent mail leaves a **tombstone** (`deleted_sent`, by Message-ID) if it was ever sent. A member of a copy
//!   envelope is dead only when tombstoned: a mail merely missing from «Sent» is unknown, and its envelope is left
//!   alone, so a lost row never makes the app delete what it holds.
//! - A copy envelope with dead and live members is **repacked**: its live mails ride the mailbox's next batch
//!   (`repack_waits`), and only once they are on the server again does the envelope get its delete mark
//!   ([`LocalStore::copies_delivered`]). An **opaque** envelope (it holds something this app could not read) is never
//!   repacked or deleted.

use rusqlite::{Transaction, params};

use super::{Bytes32, LocalStore, Result};
use crate::mail::read_marks::mark_set_now;

/// What the deletion rule did with a copy envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeFate {
    /// Nothing to do: every member alive, opaque, a member unknown, not recorded, or already to be deleted.
    Untouched,
    /// Every member is dead: delete mark queued.
    Deleted,
    /// Dead and live members: the live ones wait to go up again in a batch.
    Repacking,
}

/// Queues the deletion of envelope `server_id` of our mailbox `addr_key`, set at `at` (the marks' clock), inside the
/// caller's transaction, and drops that envelope's waiting read mark (message or copy). Already queued: the earlier
/// mark stays.
pub(super) fn queue_delete_mark(tx: &Transaction<'_>, addr_key: &Bytes32, server_id: &str, at: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO delete_marks (addr_key, server_id, queued_at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
        params![addr_key, server_id, at],
    )?;
    tx.execute(
        "DELETE FROM read_marks WHERE message_id IN (SELECT id FROM messages WHERE addr_key = ?1 AND server_id = ?2)",
        params![addr_key, server_id],
    )?;
    tx.execute("DELETE FROM copy_read_marks WHERE addr_key = ?1 AND server_id = ?2", params![addr_key, server_id])?;
    Ok(())
}

/// Forgets the delete mark of an envelope (a received mail undeleted before the server was told).
pub(super) fn unqueue_delete_mark(tx: &Transaction<'_>, addr_key: &Bytes32, server_id: &str) -> Result<()> {
    tx.execute("DELETE FROM delete_marks WHERE addr_key = ?1 AND server_id = ?2", params![addr_key, server_id])?;
    Ok(())
}

/// A member of a copy envelope, as the deletion rule sees it.
enum Member {
    /// In «Sent», with its recipient known: it can go up again. Its `sent_messages` id.
    Live(i64),
    /// Tombstoned.
    Dead,
    /// Neither: never a reason to delete.
    Unknown,
}

/// Applies the deletion rule to copy envelope `server_id` of our mailbox `addr_key` (inside the caller's transaction):
/// every member dead → delete mark (set now); dead and live → each live member gets a waiting copy if it has none
/// (queued `now`, at the mailbox's batch moment, or at `due_if_first` when the mailbox has none) and a repack wait.
/// Opaque, not recorded, already to be deleted, or with an unknown member: untouched.
pub(super) fn settle_envelope(
    tx: &Transaction<'_>,
    addr_key: &Bytes32,
    server_id: &str,
    now: i64,
    due_if_first: i64,
) -> Result<EnvelopeFate> {
    let envelope = (addr_key, server_id);
    let opaque = "SELECT opaque FROM copy_envelopes WHERE addr_key = ?1 AND server_id = ?2";
    match super::first(tx, opaque, params![envelope.0, envelope.1], |r| r.get::<_, bool>(0))? {
        Some(false) => {}
        Some(true) | None => return Ok(EnvelopeFate::Untouched),
    }
    let marked = "SELECT 1 FROM delete_marks WHERE addr_key = ?1 AND server_id = ?2";
    if super::first(tx, marked, params![envelope.0, envelope.1], |r| r.get::<_, i64>(0))?.is_some() {
        return Ok(EnvelopeFate::Untouched);
    }
    let sql = "SELECT EXISTS(SELECT 1 FROM deleted_sent d WHERE d.message_id = cm.message_id), s.id,
                      s.to_addr_key IS NOT NULL
               FROM copy_members cm LEFT JOIN sent_messages s ON s.message_id = cm.message_id AND s.addr_key = ?1
               WHERE cm.addr_key = ?1 AND cm.server_id = ?2";
    let members = super::all(tx, sql, params![envelope.0, envelope.1], |r| {
        Ok(match (r.get::<_, bool>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, Option<bool>>(2)?) {
            (true, _, _) => Member::Dead,
            (false, Some(id), Some(true)) => Member::Live(id),
            _ => Member::Unknown,
        })
    })?;
    if members.iter().any(|m| matches!(m, Member::Unknown)) {
        log::warn!("a copy envelope holds a mail that is neither in «Sent» nor deleted: left as it is");
        return Ok(EnvelopeFate::Untouched);
    }
    if !members.iter().any(|m| matches!(m, Member::Dead)) {
        return Ok(EnvelopeFate::Untouched);
    }
    let live: Vec<i64> = members.iter().filter_map(|m| if let Member::Live(id) = m { Some(*id) } else { None }).collect();
    if live.is_empty() {
        queue_delete_mark(tx, addr_key, server_id, mark_set_now())?;
        tx.execute("DELETE FROM repack_waits WHERE addr_key = ?1 AND server_id = ?2", params![addr_key, server_id])?;
        return Ok(EnvelopeFate::Deleted);
    }
    // A live mail whose copy was given up can never go up again: the envelope would wait for ever, so it is left as
    // it is (and waits nothing).
    let given_up = "SELECT 1 FROM sent_copies WHERE sent_id = ?1 AND gave_up_at IS NOT NULL";
    for sent_id in &live {
        if super::first(tx, given_up, [sent_id], |r| r.get::<_, i64>(0))?.is_some() {
            log::warn!("a copy envelope holds a mail whose copy was given up: not repacked, left as it is");
            tx.execute("DELETE FROM repack_waits WHERE addr_key = ?1 AND server_id = ?2", params![addr_key, server_id])?;
            return Ok(EnvelopeFate::Untouched);
        }
    }
    for sent_id in live {
        let to: Bytes32 = tx.query_row("SELECT to_addr_key FROM sent_messages WHERE id = ?1", [sent_id], |r| r.get(0))?;
        super::sent_copies::queue_in_batch(tx, sent_id, addr_key, &to, now, due_if_first)?;
        tx.execute(
            "INSERT INTO repack_waits (addr_key, server_id, sent_id) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
            params![addr_key, server_id, sent_id],
        )?;
    }
    Ok(EnvelopeFate::Repacking)
}

/// Deletes sent message `id` (visible) inside the caller's transaction: tombstone if any recipient got it, the row (its
/// waiting copy and repack waits cascade), then the deletion rule on every copy envelope that holds it. `false`: no
/// such visible message.
pub(super) fn delete_sent_in(tx: &Transaction<'_>, id: i64, now: i64, due_if_first: i64) -> Result<bool> {
    let sql = concat!(
        // Sent to anyone (the status is the sum of its recipients: one that got it is enough for its copy to exist).
        "SELECT message_id, addr_key, EXISTS(SELECT 1 FROM sent_recipients r WHERE r.sent_id = sent_messages.id
           AND r.status = 'sent') FROM sent_messages WHERE id = ?1 AND ",
        visible!()
    );
    let row = super::first(tx, sql, [id], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Bytes32>(1)?, r.get(2)?)));
    let Some((message_id, addr_key, was_sent)) = row? else { return Ok(false) };
    let was_sent: bool = was_sent;
    if was_sent {
        tx.execute(
            "INSERT INTO deleted_sent (message_id, addr_key) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            params![message_id, addr_key],
        )?;
    }
    let holders = "SELECT addr_key, server_id FROM copy_members WHERE message_id = ?1 AND addr_key = ?2";
    let envelopes = super::all(tx, holders, params![message_id, addr_key], |r| {
        Ok((r.get::<_, Bytes32>(0)?, r.get::<_, String>(1)?))
    })?;
    tx.execute("DELETE FROM sent_messages WHERE id = ?1", [id])?;
    for (addr_key, server_id) in envelopes {
        settle_envelope(tx, &addr_key, &server_id, now, due_if_first)?;
    }
    Ok(true)
}

impl LocalStore {
    /// Up to `limit` delete marks of `addr_key` set at `queued_by` (the marks' clock) or before, in server-id order.
    pub fn pending_delete_marks(&self, addr_key: &Bytes32, queued_by: i64, limit: u32) -> Result<Vec<String>> {
        let sql = "SELECT server_id FROM delete_marks WHERE addr_key = ?1 AND queued_at <= ?2
                   ORDER BY server_id LIMIT ?3";
        self.query_all(sql, params![addr_key, queued_by, limit], |r| r.get(0))
    }

    /// Whether `addr_key` has delete marks set at `queued_by` or before.
    pub fn has_delete_marks(&self, addr_key: &Bytes32, queued_by: i64) -> Result<bool> {
        let sql = "SELECT EXISTS(SELECT 1 FROM delete_marks WHERE addr_key = ?1 AND queued_at <= ?2)";
        Ok(self.query_opt(sql, params![addr_key, queued_by], |r| r.get(0))?.unwrap_or(false))
    }

    /// Whether `addr_key` has marks of either kind (read or delete) set at `queued_by` or before: what makes its next
    /// batch of marks due.
    /// With `deletes` false (the server does not take deletions: `MailSync::deletes_refused`), read marks only, so
    /// delete marks that cannot go never make a batch due.
    pub fn has_marks(&self, addr_key: &Bytes32, queued_by: i64, deletes: bool) -> Result<bool> {
        Ok(self.has_read_marks(addr_key, queued_by)? || (deletes && self.has_delete_marks(addr_key, queued_by)?))
    }

    /// The server deleted these envelopes of `addr_key`: their marks go, and for copy envelopes what was kept about
    /// them (members, repack waits, read mark). A received mail the user deleted keeps its row as this device's
    /// tombstone, wiped: its MIME, subject, sender, date and preview go, and its sender check (which holds the signed
    /// plaintext). What deduplication needs stays (server id, sender `addrKey`, Message-ID and date, the `deleted`
    /// mark), so the same mail delivered again is still dropped. A row not marked deleted (undeleted meanwhile) is not
    /// wiped; a wiped row can no longer be undeleted ([`LocalStore::set_flags_many`]).
    pub fn deleted_on_server(&self, addr_key: &Bytes32, server_ids: &[String]) -> Result<()> {
        self.write(|tx| {
            for server_id in server_ids {
                let args = params![addr_key, server_id];
                tx.execute("DELETE FROM delete_marks WHERE addr_key = ?1 AND server_id = ?2", args)?;
                for kind in [super::held::MAIL, super::held::SENT] {
                    if let Some(unit) = super::held::Unit::named(kind, *addr_key, server_id) {
                        super::held::forget(tx, &unit)?;
                    }
                }
                tx.execute("DELETE FROM copy_envelopes WHERE addr_key = ?1 AND server_id = ?2", args)?;
                super::parcels::copy_envelope_gone(tx, addr_key, server_id)?;
                tx.execute("DELETE FROM repack_waits WHERE addr_key = ?1 AND server_id = ?2", args)?;
                tx.execute("DELETE FROM copy_read_marks WHERE addr_key = ?1 AND server_id = ?2", args)?;
                for table in ["sender_checks", "sender_proofs"] {
                    let sql = format!(
                        "DELETE FROM {table} WHERE message_id IN
                           (SELECT id FROM messages WHERE addr_key = ?1 AND server_id = ?2 AND deleted = 1)"
                    );
                    tx.execute(&sql, args)?;
                }
                tx.execute(
                    "UPDATE messages SET raw = X'', from_addr = NULL, subject = NULL, sent_at = NULL, preview = NULL
                     WHERE addr_key = ?1 AND server_id = ?2 AND deleted = 1",
                    args,
                )?;
            }
            Ok(())
        })
    }

    /// Whether sent mail with that Message-ID was deleted here after it was sent.
    pub fn is_deleted_sent(&self, message_id: &[u8; 16]) -> Result<bool> {
        let sql = "SELECT EXISTS(SELECT 1 FROM deleted_sent WHERE message_id = ?1)";
        Ok(self.query_opt(sql, [message_id], |r| r.get(0))?.unwrap_or(false))
    }

    /// Tests: what is kept about the copy envelopes of `addr_key`: (envelopes, members, read marks).
    #[cfg(test)]
    pub fn copy_envelope_rows(&self, addr_key: &Bytes32) -> Result<(i64, i64, i64)> {
        let count = |table: &str| -> Result<i64> {
            let sql = format!("SELECT count(*) FROM {table} WHERE addr_key = ?1");
            Ok(self.query_opt(&sql, [addr_key], |r| r.get(0))?.unwrap_or(0))
        };
        Ok((count("copy_envelopes")?, count("copy_members")?, count("copy_read_marks")?))
    }

    /// Tests: makes every delete mark `seconds` older.
    #[cfg(test)]
    pub fn age_delete_marks(&self, seconds: i64) -> Result<()> {
        self.exec("UPDATE delete_marks SET queued_at = queued_at - ?1", [seconds])
    }
}

#[cfg(test)]
mod tests;
