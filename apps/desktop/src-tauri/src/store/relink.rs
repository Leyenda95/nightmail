//! The one-time relink: the envelopes this device set aside before v12 (`e2e_dropped`: copies of
//! our own sent mail, duplicates of received mail) were never recorded with what they hold, so a deletion cannot find
//! them. Migration v12 listed them in `relink_todo`; each mailbox's relist downloads each of them once more
//! (`mail::sync`) and settles it:
//!
//! - a copy or batch of our sent mail is recorded like any copy envelope, as a relink
//!   ([`LocalStore::record_copy_envelope`], `SeenEnvelope::relink`): a mail it holds that is no longer in «Sent» was
//!   deleted before the update, so it is tombstoned and the envelope deleted or repacked;
//! - an e2e mail with the sender and `messageId` of a verified mail stored here (deleted or not) is a duplicate and
//!   gets a delete mark ([`LocalStore::relink_duplicate`]), as one dropped since v12 does (`store::inbox`);
//! - anything else is left alone.
//!
//! Either way its row goes ([`LocalStore::forget_relink`]), and when a mailbox's relist ends clean the rows still left
//! for it go too ([`LocalStore::end_relink`]): those envelopes are no longer on the server. The job resumes across
//! rounds and sessions, and ends on its own.

use std::collections::HashSet;

use rusqlite::params;

use super::{Bytes32, LocalStore, Result};
use crate::mail::e2e::MESSAGE_ID_LENGTH;
use crate::mail::read_marks::mark_set_now;

impl LocalStore {
    /// Of `ids` (listed for our mailbox `addr_key`), those still to relink.
    pub fn relink_ids(&self, addr_key: &Bytes32, ids: &[String]) -> Result<HashSet<String>> {
        // Few rows, and only from before v12: all of the mailbox's at once.
        let sql = "SELECT server_id FROM relink_todo WHERE addr_key = ?1";
        let todo: HashSet<String> = self.query_all(sql, [addr_key], |r| r.get(0))?.into_iter().collect();
        Ok(ids.iter().filter(|id| todo.contains(*id)).cloned().collect())
    }

    /// The relink of envelope `server_id` of `addr_key` is over (settled, or given up): its row goes, and so do the
    /// failed attempts counted on it while it was downloaded again.
    pub fn forget_relink(&self, addr_key: &Bytes32, server_id: &str) -> Result<()> {
        self.write(|tx| {
            let args = params![addr_key, server_id];
            tx.execute("DELETE FROM relink_todo WHERE addr_key = ?1 AND server_id = ?2", args)?;
            tx.execute("DELETE FROM skipped_messages WHERE addr_key = ?1 AND server_id = ?2 AND reason IS NULL", args)?;
            Ok(())
        })
    }

    /// The relist of `addr_key` ended clean: what is left to relink is no longer on the server. Returns how many rows
    /// went.
    pub fn end_relink(&self, addr_key: &Bytes32) -> Result<usize> {
        self.write(|tx| Ok(tx.execute("DELETE FROM relink_todo WHERE addr_key = ?1", [addr_key])?))
    }

    /// Envelope `server_id` of `addr_key`, to relink, holds an e2e mail that declares sender `sender_addr_key` and
    /// `message_id`. If a verified mail with that sender and id is stored at that address (deleted or not), and the
    /// envelope is not itself a stored message, it is a duplicate: a delete mark is queued for it (set now). Its relink
    /// row goes either way. Returns whether it was marked.
    pub fn relink_duplicate(
        &self,
        addr_key: &Bytes32,
        server_id: &str,
        sender_addr_key: &Bytes32,
        message_id: &[u8; MESSAGE_ID_LENGTH],
    ) -> Result<bool> {
        self.write(|tx| {
            tx.execute("DELETE FROM relink_todo WHERE addr_key = ?1 AND server_id = ?2", params![addr_key, server_id])?;
            let stored = "SELECT 1 FROM messages WHERE addr_key = ?1 AND server_id = ?2";
            if super::first(tx, stored, params![addr_key, server_id], |r| r.get::<_, i64>(0))?.is_some() {
                return Ok(false);
            }
            let verified = "SELECT 1 FROM messages WHERE addr_key = ?1 AND sender_addr_key = ?2
                            AND sender_message_id = ?3 AND sender_verified = 1";
            let args = params![addr_key, sender_addr_key, message_id];
            if super::first(tx, verified, args, |r| r.get::<_, i64>(0))?.is_none() {
                return Ok(false);
            }
            super::deletions::queue_delete_mark(tx, addr_key, server_id, mark_set_now())?;
            Ok(true)
        })
    }

    /// Tests: envelope `server_id` of `addr_key` as a store from before v12 left it: set aside (`e2e_dropped`) with no
    /// delete mark, and to relink.
    #[cfg(test)]
    pub fn set_aside_before_v12(&self, addr_key: &Bytes32, server_id: &str) -> Result<()> {
        self.write(|tx| {
            let args = params![addr_key, server_id];
            tx.execute("INSERT INTO e2e_dropped (addr_key, server_id) VALUES (?1, ?2) ON CONFLICT DO NOTHING", args)?;
            tx.execute("DELETE FROM delete_marks WHERE addr_key = ?1 AND server_id = ?2", args)?;
            tx.execute("INSERT INTO relink_todo (addr_key, server_id) VALUES (?1, ?2) ON CONFLICT DO NOTHING", args)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
