//! Read marks waiting to reach the mail server (migration v10). When the user marks a message read or unread
//! ([`LocalStore::set_flags`]), the new value is kept here, with when it was set, until the server has it;
//! `mail::read_marks` sends them in batches at random moments, never as the user reads (only marks at least some
//! minutes old go: `queued_by`). A restore on another device then shows the same mail as read
//! ([`LocalStore::take_server_read_mark`]).
//!
//! The sent copies downloaded from our own address are marked read on the server the same way (`copy_read_marks`,
//! queued when a copy is first seen): they go in the same batches, so a copy is never the message left unread.

use rusqlite::params;

use super::{Bytes32, LocalStore, Result};
use crate::mail::read_marks::mark_set_now;

/// A read mark the server does not have yet: the message's id on the server and its latest value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadMark {
    pub server_id: String,
    pub is_read: bool,
}

/// Keeps the latest read state of message `id` for the server, set now (inside the caller's transaction).
pub(super) fn queue_read_mark(tx: &rusqlite::Transaction<'_>, id: i64, is_read: bool) -> Result<()> {
    tx.execute(
        "INSERT INTO read_marks (message_id, is_read, queued_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(message_id) DO UPDATE SET is_read = excluded.is_read, queued_at = excluded.queued_at",
        params![id, is_read, mark_set_now()],
    )?;
    Ok(())
}

impl LocalStore {
    /// Up to `limit` read marks of `addr_key` waiting for the server and set at `queued_by` (Unix seconds) or before,
    /// those of the messages and those of the sent copies (always read) together, in server-id order: the ids are
    /// random, so the order of a batch says nothing about which marks are of copies.
    ///
    /// None while the marks stay between the profile's installations ([`LocalStore::marks_local`]): whatever was
    /// queued meanwhile is forgotten, so it does not go if the setting is turned off later.
    pub fn pending_read_marks(&self, addr_key: &Bytes32, queued_by: i64, limit: u32) -> Result<Vec<ReadMark>> {
        if self.marks_local()? {
            self.forget_read_marks()?;
            return Ok(Vec::new());
        }
        let sql = "SELECT server_id, is_read FROM (
                     SELECT m.server_id, r.is_read FROM read_marks r JOIN messages m ON m.id = r.message_id
                      WHERE m.addr_key = ?1 AND r.queued_at <= ?2
                     UNION ALL
                     SELECT server_id, 1 FROM copy_read_marks WHERE addr_key = ?1 AND queued_at <= ?2)
                   ORDER BY server_id LIMIT ?3";
        let args = params![addr_key, queued_by, limit];
        self.query_all(sql, args, |r| Ok(ReadMark { server_id: r.get(0)?, is_read: r.get(1)? }))
    }

    /// Whether `addr_key` has read marks waiting for the server, set at `queued_by` or before.
    pub fn has_read_marks(&self, addr_key: &Bytes32, queued_by: i64) -> Result<bool> {
        if self.marks_local()? {
            return Ok(false);
        }
        let sql = "SELECT EXISTS(SELECT 1 FROM read_marks r JOIN messages m ON m.id = r.message_id
                   WHERE m.addr_key = ?1 AND r.queued_at <= ?2)
                   OR EXISTS(SELECT 1 FROM copy_read_marks WHERE addr_key = ?1 AND queued_at <= ?2)";
        Ok(self.query_opt(sql, params![addr_key, queued_by], |r| r.get(0))?.unwrap_or(false))
    }

    /// The server now has these marks (or they can never be sent): they are forgotten, except those changed again
    /// since they were read here (the new value still has to go).
    pub fn sent_read_marks(&self, addr_key: &Bytes32, sent: &[ReadMark]) -> Result<()> {
        self.write(|tx| {
            let mut forget = tx.prepare_cached(
                "DELETE FROM read_marks WHERE is_read = ?3
                   AND message_id = (SELECT id FROM messages WHERE addr_key = ?1 AND server_id = ?2)",
            )?;
            let mut copy = tx.prepare_cached("DELETE FROM copy_read_marks WHERE addr_key = ?1 AND server_id = ?2")?;
            for mark in sent {
                forget.execute(params![addr_key, mark.server_id, mark.is_read])?;
                if mark.is_read {
                    copy.execute(params![addr_key, mark.server_id])?;
                }
            }
            Ok(())
        })
    }

    /// The read state the server keeps for a message just downloaded (what its owner last said on any device).
    /// Not queued again: the server already has it.
    pub fn take_server_read_mark(&self, addr_key: &Bytes32, server_id: &str, is_read: bool) -> Result<()> {
        let sql = "UPDATE messages SET is_read = ?3 WHERE addr_key = ?1 AND server_id = ?2";
        self.exec(sql, params![addr_key, server_id, is_read])
    }

    /// Tests: gives a message another server id (one the server could never take).
    #[cfg(test)]
    pub fn rename_server_id(&self, addr_key: &Bytes32, server_id: &str, new: &str) -> Result<()> {
        let sql = "UPDATE messages SET server_id = ?3 WHERE addr_key = ?1 AND server_id = ?2";
        self.exec(sql, params![addr_key, server_id, new])
    }

    /// Tests: makes every waiting mark `seconds` older.
    #[cfg(test)]
    pub fn age_read_marks(&self, seconds: i64) -> Result<()> {
        self.exec("UPDATE read_marks SET queued_at = queued_at - ?1", [seconds])?;
        self.exec("UPDATE copy_read_marks SET queued_at = queued_at - ?1", [seconds])
    }
}
