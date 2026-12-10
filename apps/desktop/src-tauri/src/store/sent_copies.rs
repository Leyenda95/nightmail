//! Sent copies (migration v11): each sent message, once delivered, also goes as a copy to the sender's own
//! address, so that a restore with the 24 words brings «Sent» back. This module keeps the copies waiting to go
//! (`mail::sent_copies` decides when and sends them) and stores the copies that come back from the server
//! ([`LocalStore::insert_sent_from_copy`]): on the device that sent them, the message is already there and the copy is
//! only remembered as seen; on a restored one, the message returns to «Sent», as `sent`. Either way a read mark is
//! queued for the copy's envelope (`copy_read_marks`, see `store::read_marks`), unless the server already has one.
//!
//! A copy is queued in the same transaction that makes its message `sent` ([`LocalStore::mark_sent_with_copy`]).
//! Delivered, its row is deleted; given up for good, the row stays with `gave_up_at` set, as a trace.

use rusqlite::params;

use super::{Bytes32, LocalStore, NewSentMessage, Result, StoreError};

/// A copy waiting to go: the sent message it is of, who sent it, the original recipient's `addrKey`, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingCopy {
    pub sent_id: i64,
    /// Our sending address: the copy goes to it.
    pub addr_key: Bytes32,
    pub to_addr_key: Bytes32,
    /// Local Unix seconds: when the message was delivered.
    pub queued_at: i64,
    /// Local Unix seconds: when the copy goes, at the latest.
    pub due_at: i64,
    /// Failed tries so far.
    pub attempts: u32,
}

/// What [`LocalStore::insert_sent_from_copy`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyInsert {
    /// Back in «Sent» with this id (a restore).
    New(i64),
    /// The message was already in «Sent» (the device that sent it), or the copy was seen before: nothing new.
    Known,
    /// Not kept: the address is abandoned, or another message has that Message-ID. The envelope is remembered as seen.
    Dropped,
}

impl LocalStore {
    /// Keeps the copy of sent message `sent_id`, delivered to `to_addr_key`, to go at `due_at`. Queued once: a second
    /// call changes nothing.
    pub fn queue_sent_copy(&self, sent_id: i64, to_addr_key: &Bytes32, queued_at: i64, due_at: i64) -> Result<()> {
        self.exec(
            "INSERT INTO sent_copies (sent_id, to_addr_key, queued_at, due_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(sent_id) DO NOTHING",
            params![sent_id, to_addr_key, queued_at, due_at],
        )
    }

    /// Every copy waiting to go, soonest first. Those of abandoned addresses, and those given up, never go.
    pub fn pending_sent_copies(&self) -> Result<Vec<PendingCopy>> {
        let sql = "SELECT c.sent_id, s.addr_key, c.to_addr_key, c.queued_at, c.due_at, c.attempts
                   FROM sent_copies c JOIN sent_messages s ON s.id = c.sent_id
                   WHERE c.gave_up_at IS NULL
                     AND s.addr_key NOT IN (SELECT addr_key FROM addresses WHERE abandoned_at IS NOT NULL)
                   ORDER BY c.due_at, c.sent_id";
        self.query_all(sql, [], |r| {
            Ok(PendingCopy {
                sent_id: r.get(0)?,
                addr_key: r.get(1)?,
                to_addr_key: r.get(2)?,
                queued_at: r.get(3)?,
                due_at: r.get(4)?,
                attempts: r.get(5)?,
            })
        })
    }

    /// The copy of `sent_id`, if it still waits.
    pub fn sent_copy(&self, sent_id: i64) -> Result<Option<PendingCopy>> {
        Ok(self.pending_sent_copies()?.into_iter().find(|copy| copy.sent_id == sent_id))
    }

    /// The copy went: forgotten.
    pub fn forget_sent_copy(&self, sent_id: i64) -> Result<()> {
        self.exec("DELETE FROM sent_copies WHERE sent_id = ?1", [sent_id])
    }

    /// The copy can never go (refused for good at `at`, local Unix seconds): it stays as a trace and is never sent.
    pub fn give_up_sent_copy(&self, sent_id: i64, at: i64) -> Result<()> {
        self.exec("UPDATE sent_copies SET gave_up_at = ?2 WHERE sent_id = ?1", params![sent_id, at])
    }

    /// The sent messages whose copy was given up (diagnostics).
    pub fn given_up_sent_copies(&self) -> Result<Vec<i64>> {
        let sql = "SELECT sent_id FROM sent_copies WHERE gave_up_at IS NOT NULL ORDER BY sent_id";
        self.query_all(sql, [], |r| r.get(0))
    }

    /// The copy did not go: one more failed try, and it goes again at `due_at`.
    pub fn retry_sent_copy(&self, sent_id: i64, due_at: i64) -> Result<()> {
        let sql = "UPDATE sent_copies SET attempts = attempts + 1, due_at = ?2 WHERE sent_id = ?1";
        self.exec(sql, params![sent_id, due_at])
    }

    /// Stores a sent copy downloaded from our address `addr_key` (server id `server_id`) as a `sent` message, in one
    /// transaction that also remembers the envelope as seen (`e2e_dropped`), so it is never downloaded again, and
    /// forgets its failed attempts. Deduplicated by Message-ID with the messages already in «Sent». The first time the
    /// envelope is seen, and with `mark_at` given (the caller leaves it out when the server already has it read), a
    /// read mark is queued for it as set at `mark_at` (local Unix seconds, may be ahead: it waits until then).
    pub fn insert_sent_from_copy(
        &self,
        addr_key: &Bytes32,
        server_id: &str,
        m: &NewSentMessage,
        mark_at: Option<i64>,
    ) -> Result<CopyInsert> {
        if m.addr_key != *addr_key {
            return Err(StoreError::Conflict);
        }
        let fits = super::sent::check_limits(m).is_ok();
        self.write(|tx| {
            let known = "SELECT 1 FROM e2e_dropped WHERE addr_key = ?1 AND server_id = ?2";
            if super::first(tx, known, params![addr_key, server_id], |r| r.get::<_, i64>(0))?.is_some() {
                return Ok(CopyInsert::Known);
            }
            seen(tx, addr_key, server_id)?;
            if let Some(at) = mark_at {
                tx.execute(
                    "INSERT INTO copy_read_marks (addr_key, server_id, queued_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT DO NOTHING",
                    params![addr_key, server_id, at],
                )?;
            }
            if !fits {
                return Ok(CopyInsert::Dropped);
            }
            let sender = "SELECT 1 FROM addresses WHERE addr_key = ?1 AND abandoned_at IS NULL";
            if super::first(tx, sender, [addr_key], |r| r.get::<_, i64>(0))?.is_none() {
                return Ok(CopyInsert::Dropped);
            }
            if super::first(tx, "SELECT id FROM sent_messages WHERE message_id = ?1", [m.message_id], |r| {
                r.get::<_, i64>(0)
            })?
            .is_some()
            {
                // The same message (the device that sent it), or, if its content differs, one we keep as it is.
                return Ok(CopyInsert::Known);
            }
            // A copy is only made of a delivered mail: it comes back as `sent`.
            tx.execute(
                "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,'sent')",
                params![m.message_id, m.addr_key, m.from_addr, m.to_addr, m.subject, m.body.as_str(), m.sent_at],
            )?;
            Ok(CopyInsert::New(tx.last_insert_rowid()))
        })
    }

    /// Tests: makes every waiting copy `seconds` older (queued and due earlier).
    #[cfg(test)]
    pub fn age_sent_copies(&self, seconds: i64) -> Result<()> {
        self.exec("UPDATE sent_copies SET queued_at = queued_at - ?1, due_at = due_at - ?1", [seconds])
    }
}

fn seen(tx: &rusqlite::Transaction<'_>, addr_key: &Bytes32, server_id: &str) -> Result<()> {
    tx.execute("DELETE FROM e2e_pending WHERE addr_key = ?1 AND server_id = ?2", params![addr_key, server_id])?;
    tx.execute("DELETE FROM skipped_messages WHERE addr_key = ?1 AND server_id = ?2", params![addr_key, server_id])?;
    tx.execute(
        "INSERT INTO e2e_dropped (addr_key, server_id) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
        params![addr_key, server_id],
    )?;
    Ok(())
}
