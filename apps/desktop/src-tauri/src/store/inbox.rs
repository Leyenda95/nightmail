//! Received end-to-end mail (`nightmail:e2e`, `mail::inbox`): storing it with its sender check, deduplicating it,
//! and keeping aside the mail whose sender cannot be looked up yet (migration v4).
//!
//! Deduplication, per address of ours, by the sender's `addrKey` and the mail's `messageId`:
//! - only a **verified** mail stops another copy: a later copy of it, verified or not, is dropped, so the server
//!   cannot show the same mail twice and a deleted one (the `deleted` mark keeps the row) does not come back;
//! - an **unverified** mail stops nothing: anyone can write one claiming any sender and id. When the verified mail
//!   arrives, the unverified copies with that sender and id are removed (a real `DELETE`; `secure_delete` overwrites
//!   them) and it takes their place, whatever was done with them (read, deleted…). Unverified copies are all kept
//!   until then.
//!
//! An envelope that ends up as no message (dropped, or replaced) is remembered in `e2e_dropped`, and one waiting in
//! `e2e_pending` counts as known too ([`LocalStore::known_server_ids`]), so sync never downloads either again. Since
//! v12 such an envelope (a duplicate or a replaced copy) also gets a delete mark, so the server keeps one envelope per
//! stored message (`store::deletions`). A deleted mail keeps its row as the tombstone that drops a new delivery.
//!
//! A mail whose sender the registry did not have yet is stored unverified with a **sender check** (migration v7):
//! shown as "checking sender" and looked up again a few times. It counts as unverified for deduplication meanwhile.
//! If the sender then checks out it becomes verified in place ([`LocalStore::settle_sender_check`]), with the same
//! rules as a verified mail arriving: a verified copy already stored wins, and unverified copies give way to it.

use rusqlite::{OptionalExtension, Transaction, params};
use zeroize::Zeroizing;

use super::{Bytes32, LocalStore, NewMessage, Result, StoreError};
use crate::mail::e2e::{MAX_DATE, MAX_MAIL_LENGTH, MESSAGE_ID_LENGTH, SenderProblem};
use crate::mail::read_marks::mark_set_now;

/// What identifies a received e2e mail, besides its MIME.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct E2eMeta {
    pub sender_addr_key: Bytes32,
    pub sender_message_id: [u8; MESSAGE_ID_LENGTH],
    /// As the sender wrote it (Unix seconds, unverified): never shown as the arrival time.
    pub sender_date: u64,
    /// `None`: the sender checked out. Otherwise why not (migration v9).
    pub sender_problem: Option<SenderProblem>,
    /// The `messageId` of the mail it answers, as the sender wrote it (v13).
    pub in_reply_to: Option<[u8; MESSAGE_ID_LENGTH]>,
}

opaque_debug!(E2eMeta { sender_problem });

impl E2eMeta {
    pub fn sender_verified(&self) -> bool {
        self.sender_problem.is_none()
    }
}

/// What [`LocalStore::insert_e2e_message`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum E2eInsert {
    /// Stored with this id, after removing `replaced` unverified copies.
    Stored { id: i64, replaced: usize },
    /// A verified copy is already stored: dropped.
    Duplicate,
    /// This envelope was already stored or dropped: nothing changed.
    Known,
}

/// A mail waiting for its sender to be looked up. Its plaintext is wiped from memory when dropped.
pub struct PendingE2e {
    pub addr_key: Bytes32,
    pub server_id: String,
    /// Unix seconds UTC, from the server's list.
    pub received_at: i64,
    pub size_bucket: u32,
    pub plaintext: Zeroizing<Vec<u8>>,
}

opaque_debug!(PendingE2e { received_at, size_bucket });

/// A pending mail due for another try: its id and how many tries it already had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueE2e {
    pub server_id: String,
    pub attempts: u32,
}

/// The sender check a new mail is stored with: its signed plaintext and when to look its sender up again.
#[derive(Clone, Copy)]
pub struct NewSenderCheck<'a> {
    pub plaintext: &'a [u8],
    /// Unix seconds.
    pub next_at: i64,
}

/// Leaves the plaintext out of logs.
impl std::fmt::Debug for NewSenderCheck<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewSenderCheck").field("next_at", &self.next_at).finish_non_exhaustive()
    }
}

/// A stored mail whose sender check is due: its message id and how many lookups it already had since it arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DueSenderCheck {
    pub message_id: i64,
    pub attempts: u32,
}

/// What [`LocalStore::settle_sender_check`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SenderCheckSettled {
    /// The sender checked out: the mail is verified now, after removing `replaced` unverified copies.
    Verified { replaced: usize },
    /// The sender checked out, but a verified copy was already stored: this one was removed.
    Duplicate,
    /// The verdict stays unverified, for good, with its reason.
    Unverified,
    /// No check for that message (already settled, or the message was removed): nothing changed.
    Gone,
}

fn exists(tx: &Transaction<'_>, sql: &str, args: impl rusqlite::Params) -> Result<bool> {
    Ok(tx.query_row(sql, args, |_| Ok(())).optional()?.is_some())
}

fn drop_envelope(tx: &Transaction<'_>, addr_key: &Bytes32, server_id: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO e2e_dropped (addr_key, server_id) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
        params![addr_key, server_id],
    )?;
    Ok(())
}

/// [`drop_envelope`] for an envelope that is no message because another one holds the same mail (a duplicate, or an
/// unverified copy the verified one replaced): the server deletes it too, so it holds one envelope per stored message
/// and a deleted mail cannot come back through a second envelope.
fn drop_duplicate(tx: &Transaction<'_>, addr_key: &Bytes32, server_id: &str) -> Result<()> {
    drop_envelope(tx, addr_key, server_id)?;
    super::deletions::queue_delete_mark(tx, addr_key, server_id, mark_set_now())
}

/// What the server id of a mail that came by private boxes starts with, and not to the mailbox: no id of the server's
/// looks like it, and it is never told one. It would tie the mailbox to the box.
const BOXED_ID: &str = "bx";

/// What stands for the server id of a mail that came by private boxes: the start of its first box's id, as unique.
pub(crate) fn boxed_id(first_box: &[u8; 16]) -> String {
    format!("{BOXED_ID}{}", hex::encode(first_box))
}

/// Whether the mailbox never had it ([`boxed_id`]).
pub(crate) fn never_in_mailbox(server_id: &str) -> bool {
    server_id.starts_with(BOXED_ID)
}

/// (our address, sender `addrKey`, sender messageId): what deduplication goes by.
pub(super) type DedupKey = (Bytes32, Bytes32, [u8; MESSAGE_ID_LENGTH]);

/// Whether a verified mail with that key is stored.
pub(super) fn verified_exists(tx: &Transaction<'_>, key: &DedupKey) -> Result<bool> {
    let sql = "SELECT 1 FROM messages WHERE addr_key = ?1 AND sender_addr_key = ?2 AND sender_message_id = ?3
               AND sender_verified = 1";
    exists(tx, sql, params![key.0, key.1, key.2])
}

/// Removes the unverified copies with that key (other than message `keep`), remembering their envelopes as dropped
/// (their sender checks go with them). Returns how many.
pub(super) fn remove_unverified_copies(tx: &Transaction<'_>, key: &DedupKey, keep: Option<i64>) -> Result<usize> {
    let copies: Vec<(i64, String)> = {
        let mut select = tx.prepare(
            "SELECT id, server_id FROM messages WHERE addr_key = ?1 AND sender_addr_key = ?2
             AND sender_message_id = ?3 AND e2e = 1 AND sender_verified = 0 AND (?4 IS NULL OR id != ?4)",
        )?;
        let rows = select.query_map(params![key.0, key.1, key.2, keep], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (copy, server_id) in &copies {
        drop_duplicate(tx, &key.0, server_id)?;
        tx.execute("DELETE FROM messages WHERE id = ?1", [copy])?;
    }
    Ok(copies.len())
}

/// Keeps the signed mail of the verified message `message_id` ([`LocalStore::keep_sender_proof`]).
pub(super) fn keep_proof(tx: &rusqlite::Transaction<'_>, message_id: i64, plaintext: &[u8]) -> Result<()> {
    tx.execute(
        "INSERT INTO sender_proofs (message_id, plaintext)
         SELECT id, ?2 FROM messages WHERE id = ?1 AND e2e = 1 AND sender_verified = 1 AND deleted = 0
         ON CONFLICT(message_id) DO UPDATE SET plaintext = excluded.plaintext",
        params![message_id, plaintext],
    )?;
    Ok(())
}

impl LocalStore {
    /// Keeps the signed mail (`plaintext`) of the end-to-end message `message_id`, whose sender was verified, so that
    /// a copy of the history carries it and the signature is checked again where the copy is restored.
    /// Nothing for a message that is not that (gone, deleted, not verified).
    pub fn keep_sender_proof(&self, message_id: i64, plaintext: &[u8]) -> Result<()> {
        if plaintext.len() > MAX_MAIL_LENGTH {
            return Err(StoreError::OutOfRange);
        }
        self.write(|tx| keep_proof(tx, message_id, plaintext))
    }

    /// The server's id and arrival time of the stored message `message_id`: what its synthesised MIME is made with.
    pub fn message_arrival(&self, message_id: i64) -> Result<Option<(String, i64)>> {
        self.query_opt("SELECT server_id, received_at FROM messages WHERE id = ?1", [message_id], |r| Ok((r.get(0)?, r.get(1)?)))
    }

    /// What a reply to our received message `id` may say it answers: the sender's `addrKey` and the mail's
    /// `messageId`, only for end-to-end mail received at `addr_key` (the address the reply goes from) and visible.
    /// `None` otherwise: the reply goes out answering nothing, never with an id of another address of ours.
    pub fn reply_link(&self, id: i64, addr_key: &Bytes32) -> Result<Option<(Bytes32, [u8; MESSAGE_ID_LENGTH])>> {
        let sql = concat!(
            "SELECT sender_addr_key, sender_message_id FROM messages WHERE id = ?1 AND addr_key = ?2 AND e2e = 1 AND ",
            visible!()
        );
        self.query_opt(sql, params![id, addr_key], |r| Ok((r.get(0)?, r.get(1)?)))
    }

    /// The stored MIME of the mail [`Self::reply_link`] names (same conditions), whose `To` is the list it was
    /// signed for when this address is in it.
    pub fn reply_mime(&self, id: i64, addr_key: &Bytes32) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let sql = concat!("SELECT raw FROM messages WHERE id = ?1 AND addr_key = ?2 AND e2e = 1 AND ", visible!());
        self.query_opt(sql, params![id, addr_key], |r| Ok(Zeroizing::new(r.get(0)?)))
    }

    /// Stores a received e2e mail (`m.raw` is its synthesised MIME) following the deduplication rules of this module,
    /// in one transaction that also forgets its pending copy and its failed attempts. The address must exist. In a
    /// restored profile, mail that arrived before the restore is stored as read ([`super::RESTORED_AT`]).
    pub fn insert_e2e_message(&self, m: &NewMessage, e2e: &E2eMeta) -> Result<E2eInsert> {
        self.insert_e2e(m, e2e, None)
    }

    /// [`Self::insert_e2e_message`] for an unverified mail whose sender the registry did not have yet: if it is
    /// stored, it is with a sender check due at `check.next_at` (no lookups done yet since it arrived).
    pub fn insert_e2e_checking(&self, m: &NewMessage, e2e: &E2eMeta, check: NewSenderCheck<'_>) -> Result<E2eInsert> {
        if e2e.sender_verified() {
            return Err(StoreError::Conflict);
        }
        if check.plaintext.len() > MAX_MAIL_LENGTH {
            return Err(StoreError::OutOfRange);
        }
        self.insert_e2e(m, e2e, Some(check))
    }

    fn insert_e2e(&self, m: &NewMessage, e2e: &E2eMeta, check: Option<NewSenderCheck<'_>>) -> Result<E2eInsert> {
        let sender_date = i64::try_from(e2e.sender_date).ok().filter(|&d| d <= MAX_DATE as i64);
        let sender_date = sender_date.ok_or(StoreError::OutOfRange)?;
        let key = (m.addr_key, e2e.sender_addr_key, e2e.sender_message_id);
        self.write(|tx| {
            let id = (&m.addr_key, &m.server_id);
            tx.execute("DELETE FROM e2e_pending WHERE addr_key = ?1 AND server_id = ?2", params![id.0, id.1])?;
            tx.execute("DELETE FROM skipped_messages WHERE addr_key = ?1 AND server_id = ?2", params![id.0, id.1])?;
            let known = "SELECT 1 FROM messages WHERE addr_key = ?1 AND server_id = ?2
                         UNION ALL SELECT 1 FROM e2e_dropped WHERE addr_key = ?1 AND server_id = ?2";
            if exists(tx, known, params![id.0, id.1])? {
                return Ok(E2eInsert::Known);
            }
            if verified_exists(tx, &key)? {
                drop_duplicate(tx, &m.addr_key, &m.server_id)?;
                return Ok(E2eInsert::Duplicate);
            }
            let replaced = if e2e.sender_verified() { remove_unverified_copies(tx, &key, None)? } else { 0 };
            // A mark another installation sent before the mail came: it is stored as that one left it.
            let waiting = super::devices::take_waiting(tx, &m.addr_key, &m.server_id)?;
            let is_read = super::cursors::read_before_restore(tx, m.received_at)?;
            tx.execute(
                "INSERT INTO messages (addr_key, server_id, received_at, size_bucket, raw, from_addr, subject, sent_at,
                   preview, e2e, sender_verified, sender_addr_key, sender_message_id, sender_date, sender_problem,
                   is_read, in_reply_to)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    m.addr_key,
                    m.server_id,
                    m.received_at,
                    m.size_bucket,
                    m.raw,
                    m.parsed.from_addr,
                    m.parsed.subject,
                    m.parsed.sent_at,
                    m.parsed.preview,
                    e2e.sender_verified(),
                    e2e.sender_addr_key,
                    e2e.sender_message_id,
                    sender_date,
                    e2e.sender_problem.map(SenderProblem::code),
                    is_read,
                    e2e.in_reply_to
                ],
            )?;
            let message_id = tx.last_insert_rowid();
            super::held::note_digest(tx, message_id, &m.raw)?;
            if let Some(mark) = waiting {
                super::devices::apply_waiting(tx, message_id, &mark)?;
            }
            if e2e.sender_verified() {
                super::threads::link(tx, super::threads::Mail::Received(message_id))?;
                super::receipts::owe(tx, &key.0, &key.1, &key.2, mark_set_now())?;
            }
            if let Some(check) = check {
                tx.execute(
                    "INSERT INTO sender_checks (message_id, plaintext, attempts, next_at) VALUES (?1, ?2, 0, ?3)",
                    params![message_id, check.plaintext, check.next_at],
                )?;
            }
            Ok(E2eInsert::Stored { id: message_id, replaced })
        })
    }

    /// At most `limit` sender checks of the messages of `addr_key` due at `now`, oldest due first.
    pub fn due_sender_checks(&self, addr_key: &Bytes32, now: i64, limit: u32) -> Result<Vec<DueSenderCheck>> {
        let sql = "SELECT c.message_id, c.attempts FROM sender_checks c JOIN messages m ON m.id = c.message_id
                   WHERE m.addr_key = ?1 AND c.next_at <= ?2 ORDER BY c.next_at, c.message_id LIMIT ?3";
        self.query_all(sql, params![addr_key, now, limit], |r| {
            Ok(DueSenderCheck { message_id: r.get(0)?, attempts: r.get(1)? })
        })
    }

    /// The signed plaintext of a message still being checked; `None` if it is not (any more).
    pub fn sender_check_plaintext(&self, message_id: i64) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let sql = "SELECT plaintext FROM sender_checks WHERE message_id = ?1";
        self.query_opt(sql, [message_id], |r| Ok(Zeroizing::new(r.get::<_, Vec<u8>>(0)?)))
    }

    /// Records another lookup that did not find the sender: `attempts` since it arrived, the next one due at
    /// `next_at`. `plaintext` is the one that was checked: if the message no longer holds it (removed, and its id
    /// reused), `NotFound`.
    pub fn delay_sender_check(&self, message_id: i64, plaintext: &[u8], attempts: u32, next_at: i64) -> Result<()> {
        self.run_found(
            "UPDATE sender_checks SET attempts = ?3, next_at = ?4 WHERE message_id = ?1 AND plaintext = ?2",
            params![message_id, plaintext, attempts, next_at],
        )
    }

    /// Ends the sender check of a message with its final verdict, in one transaction. `plaintext` is the mail that was
    /// checked: only the check holding exactly it is ended, so a verdict never lands on another mail that took a freed
    /// id. `problem` is `None` (verified) only from a real registry lookup whose key the mail's signature checked
    /// against; otherwise it is kept as the reason the mail stays unverified. Verified, it
    /// follows the deduplication rules of a verified mail arriving: a verified copy already stored wins (this one is
    /// removed and its envelope remembered as dropped), otherwise the unverified copies with the same sender and id are
    /// removed and this one becomes verified, keeping what was done with it (read, starred…).
    pub fn settle_sender_check(
        &self,
        message_id: i64,
        plaintext: &[u8],
        problem: Option<SenderProblem>,
    ) -> Result<SenderCheckSettled> {
        self.settle_sender_check_as(message_id, plaintext, problem, None)
    }

    /// [`Self::settle_sender_check`] with what the mail says once opened with its sender's key (`reopened`: its
    /// synthesised MIME, what the list shows of it and who signed it). Verified, the stored message becomes exactly
    /// that, whatever it was stored with: a mail that came in a copy of the history is what its signed text says, not
    /// what the copy said. The signed text is kept ([`Self::keep_sender_proof`]) for the next copy.
    pub fn settle_sender_check_as(
        &self,
        message_id: i64,
        plaintext: &[u8],
        problem: Option<SenderProblem>,
        reopened: Option<(&NewMessage, &E2eMeta)>,
    ) -> Result<SenderCheckSettled> {
        self.write(|tx| {
            let ended = "DELETE FROM sender_checks WHERE message_id = ?1 AND plaintext = ?2";
            if tx.execute(ended, params![message_id, plaintext])? == 0 {
                return Ok(SenderCheckSettled::Gone);
            }
            if let Some(problem) = problem {
                let sql = "UPDATE messages SET sender_problem = ?2 WHERE id = ?1 AND e2e = 1 AND sender_verified = 0";
                tx.execute(sql, params![message_id, problem.code()])?;
                return Ok(SenderCheckSettled::Unverified);
            }
            if let Some((m, meta)) = reopened {
                let sender_date = i64::try_from(meta.sender_date).ok().filter(|&d| d <= MAX_DATE as i64);
                tx.execute(
                    "UPDATE messages SET raw = ?2, from_addr = ?3, subject = ?4, sent_at = ?5, preview = ?6,
                       sender_addr_key = ?7, sender_message_id = ?8, sender_date = ?9, in_reply_to = ?10
                     WHERE id = ?1 AND e2e = 1 AND sender_verified = 0",
                    params![
                        message_id,
                        m.raw,
                        m.parsed.from_addr,
                        m.parsed.subject,
                        m.parsed.sent_at,
                        m.parsed.preview,
                        meta.sender_addr_key,
                        meta.sender_message_id,
                        sender_date.ok_or(StoreError::OutOfRange)?,
                        meta.in_reply_to
                    ],
                )?;
            }
            let sql = "SELECT addr_key, server_id, sender_addr_key, sender_message_id FROM messages
                       WHERE id = ?1 AND e2e = 1 AND sender_verified = 0";
            let row = tx.query_row(sql, [message_id], |r| {
                Ok(((r.get::<_, Bytes32>(0)?, r.get::<_, Bytes32>(2)?, r.get(3)?), r.get::<_, String>(1)?))
            });
            let Some((key, server_id)) = row.optional()? else { return Ok(SenderCheckSettled::Gone) };
            let key: DedupKey = key;
            if verified_exists(tx, &key)? {
                drop_duplicate(tx, &key.0, &server_id)?;
                tx.execute("DELETE FROM messages WHERE id = ?1", [message_id])?;
                return Ok(SenderCheckSettled::Duplicate);
            }
            let replaced = remove_unverified_copies(tx, &key, Some(message_id))?;
            tx.execute("UPDATE messages SET sender_verified = 1, sender_problem = NULL WHERE id = ?1", [message_id])?;
            keep_proof(tx, message_id, plaintext)?;
            super::threads::link(tx, super::threads::Mail::Received(message_id))?;
            super::receipts::owe(tx, &key.0, &key.1, &key.2, mark_set_now())?;
            Ok(SenderCheckSettled::Verified { replaced })
        })
    }

    /// Keeps a mail aside until its sender can be looked up, with its first try counted and the next one due at
    /// `next_at` (Unix seconds). Already pending: nothing changes. The address must exist.
    pub fn add_e2e_pending(&self, p: &PendingE2e, next_at: i64) -> Result<()> {
        if p.plaintext.len() > MAX_MAIL_LENGTH {
            return Err(StoreError::OutOfRange);
        }
        self.write(|tx| {
            tx.execute(
                "INSERT INTO e2e_pending (addr_key, server_id, received_at, size_bucket, plaintext, attempts, next_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6) ON CONFLICT(addr_key, server_id) DO NOTHING",
                params![p.addr_key, p.server_id, p.received_at, p.size_bucket, &p.plaintext[..], next_at],
            )?;
            // It is no longer a failed download.
            tx.execute(
                "DELETE FROM skipped_messages WHERE addr_key = ?1 AND server_id = ?2",
                params![p.addr_key, p.server_id],
            )?;
            Ok(())
        })
    }

    /// The pending mail of `addr_key` due at `now` with fewer than `max_attempts` tries, oldest first.
    pub fn due_e2e_pending(&self, addr_key: &Bytes32, now: i64, max_attempts: u32) -> Result<Vec<DueE2e>> {
        let sql = "SELECT server_id, attempts FROM e2e_pending WHERE addr_key = ?1 AND next_at <= ?2 AND attempts < ?3
                   ORDER BY received_at, server_id";
        self.query_all(sql, params![addr_key, now, max_attempts], |r| {
            Ok(DueE2e { server_id: r.get(0)?, attempts: r.get(1)? })
        })
    }

    /// One pending mail, with its plaintext.
    pub fn get_e2e_pending(&self, addr_key: &Bytes32, server_id: &str) -> Result<Option<PendingE2e>> {
        let sql = "SELECT received_at, size_bucket, plaintext FROM e2e_pending WHERE addr_key = ?1 AND server_id = ?2";
        let row = self.conn().query_row(sql, params![addr_key, server_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?, Zeroizing::new(r.get::<_, Vec<u8>>(2)?)))
        });
        Ok(row.optional()?.map(|(received_at, size_bucket, plaintext)| PendingE2e {
            addr_key: *addr_key,
            server_id: server_id.to_owned(),
            received_at,
            size_bucket,
            plaintext,
        }))
    }

    /// Records another failed try of a pending mail: `attempts` in total, the next one due at `next_at`.
    pub fn retry_e2e_pending(&self, addr_key: &Bytes32, server_id: &str, attempts: u32, next_at: i64) -> Result<()> {
        self.run_found(
            "UPDATE e2e_pending SET attempts = ?3, next_at = ?4 WHERE addr_key = ?1 AND server_id = ?2",
            params![addr_key, server_id, attempts, next_at],
        )
    }

    /// Gives the pending mail of `addr_key` its tries back, due now: once per app session, so mail that ran out of
    /// tries in an earlier one is looked at again.
    pub fn rearm_e2e_pending(&self, addr_key: &Bytes32) -> Result<()> {
        self.exec("UPDATE e2e_pending SET attempts = 0, next_at = 0 WHERE addr_key = ?1", [addr_key])
    }

    /// Takes a pending mail out without storing it (its plaintext is no mail after all): it is remembered as dropped
    /// so it is not downloaded again.
    pub fn drop_e2e_pending(&self, addr_key: &Bytes32, server_id: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM e2e_pending WHERE addr_key = ?1 AND server_id = ?2", params![addr_key, server_id])?;
            drop_envelope(tx, addr_key, server_id)
        })
    }
}

#[cfg(test)]
mod tests;
