//! Sent copies (migration v11): each sent message, once delivered, also goes as a copy to the sender's own
//! address, so that a restore with the 24 words brings «Sent» back. This module keeps the copies waiting to go
//! (`mail::sent_copies` decides when and sends them) and stores the copy envelopes that come back from the server,
//! single copies and batches alike ([`LocalStore::record_copy_envelope`], the receive path): on the device that sent
//! them, the messages are already there and the envelope is only remembered as seen; on a restored one, they return
//! to «Sent», as `sent`. Either way a read mark is queued for the envelope (`copy_read_marks`, see
//! `store::read_marks`), unless the server already has one.
//!
//! A copy is queued in the same transaction that makes its message `sent` ([`LocalStore::mark_sent_with_copy`]).
//! Delivered, its row is deleted; given up for good, the row stays with `gave_up_at` set, as a trace.
//!
//! Since migration v12 copies go batched per mailbox. All the waiting copies of a mailbox share one moment and one
//! count of failed tries ([`LocalStore::mark_sent_with_batch_copy`], [`LocalStore::copy_batches`]); once a batch is on
//! the server its mails get `copied_at` ([`LocalStore::copies_delivered`]), and each copy envelope downloaded back is
//! recorded with the mails it holds ([`LocalStore::record_copy_envelope`]), so a deletion can find it
//! (`store::deletions`).

use rusqlite::params;

use super::{Bytes32, EnvelopeFate, LocalStore, NewSentMessage, Result, StoreError};
use crate::mail::read_marks::mark_set_now;

/// The copies of one mailbox waiting to go: one batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyBatch {
    /// Our sending address: the batch goes to it.
    pub addr_key: Bytes32,
    /// Local Unix seconds: when its oldest copy was queued.
    pub oldest_queued_at: i64,
    /// Local Unix seconds: the batch moment.
    pub due_at: i64,
    /// Failed tries so far.
    pub attempts: u32,
    /// How many copies wait.
    pub copies: u32,
}

/// One mail held by a copy envelope: the mail as it was signed for its recipient, and the recipient's `addrKey`.
#[derive(Clone, PartialEq, Eq)]
pub struct CopyEntry {
    pub mail: NewSentMessage,
    /// The first recipient's `addrKey` (`mail.to_addr` is its text).
    pub to_addr_key: Bytes32,
    /// The other recipients, in the order written (e2e `0x05`): a restore brings back the whole list.
    pub others: Vec<(String, Bytes32)>,
}

opaque_debug!(CopyEntry { mail });

/// The ticket of a parcel that carries a long mail of a batch of sent copies, and the mail's Message-ID.
#[derive(Clone, PartialEq, Eq)]
pub struct CopyParcel {
    pub message_id: [u8; super::SENT_MESSAGE_ID_LENGTH],
    /// `crate::parcel::Ticket::to_bytes`.
    pub ticket: zeroize::Zeroizing<Vec<u8>>,
}

opaque_debug!(CopyParcel {});

/// A copy envelope downloaded from our address `addr_key`, already opened: the mails taken from it, and whether it
/// held anything this app could not read (`opaque`: never repacked or deleted by this app).
#[derive(Debug, Clone, Copy)]
pub struct SeenEnvelope<'a> {
    pub addr_key: Bytes32,
    pub server_id: &'a str,
    pub entries: &'a [CopyEntry],
    pub opaque: bool,
    /// Downloaded again by the one-time relink (§9.2): this device saw it before v12, when every mail it holds was
    /// in «Sent», so a member missing from «Sent» now was deleted before the update and is tombstoned, not restored.
    /// Unless it could not have been stored then (an abandoned address, over the limits): that one is left unknown.
    pub relink: bool,
}

/// What [`LocalStore::record_copy_envelope`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvelopeInsert {
    /// The envelope was recorded before: nothing changed.
    Known,
    /// Recorded: the ids of the mails put back in «Sent» (a restore), and what the deletion rule did with it.
    Recorded { restored: Vec<i64>, fate: EnvelopeFate },
}

/// What a restore on another device would still miss (the «Copia completa» card), in numbers only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackupCounts {
    /// Sent mails not known to be on the server whose copy waits to go.
    pub sent: u32,
    /// Read and delete marks waiting (those set ahead too).
    pub marks: u32,
    /// Copy envelopes waiting for a repack.
    pub repacks: u32,
    /// Over how many of our addresses.
    pub addresses: u32,
}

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
#[cfg(test)]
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

    /// The copy went: forgotten, and its mail is on the server now ([`Self::copies_delivered`]).
    pub fn forget_sent_copy(&self, sent_id: i64) -> Result<()> {
        self.copies_delivered(&[sent_id], crate::mail::client::local_now()).map(drop)
    }

    /// Makes the message `sent`, records its recipient and queues its copy in its mailbox's batch, in one transaction:
    /// the copy takes the batch moment (and failed tries) of the copies of that mailbox already waiting, or
    /// `due_if_first` if none waits. Returns the moment it took.
    pub fn mark_sent_with_batch_copy(
        &self,
        id: i64,
        to_addr_key: &Bytes32,
        queued_at: i64,
        due_if_first: i64,
    ) -> Result<i64> {
        self.write(|tx| {
            super::sent::set_state(tx, id, super::SentState::Sent)?;
            let addr_key: Bytes32 = tx.query_row("SELECT addr_key FROM sent_messages WHERE id = ?1", [id], |r| r.get(0))?;
            tx.execute("UPDATE sent_messages SET to_addr_key = ?2 WHERE id = ?1", params![id, to_addr_key])?;
            super::threads::link(tx, super::threads::Mail::Sent(id))?;
            queue_in_batch(tx, id, &addr_key, to_addr_key, queued_at, due_if_first)
        })
    }

    /// One entry per mailbox with copies waiting to go (not given up, address not abandoned), soonest moment first.
    pub fn copy_batches(&self) -> Result<Vec<CopyBatch>> {
        let sql = "SELECT s.addr_key, min(c.queued_at), min(c.due_at), max(c.attempts), count(*)
                   FROM sent_copies c JOIN sent_messages s ON s.id = c.sent_id
                   WHERE c.gave_up_at IS NULL
                     AND s.addr_key NOT IN (SELECT addr_key FROM addresses WHERE abandoned_at IS NOT NULL)
                   GROUP BY s.addr_key ORDER BY min(c.due_at), min(c.queued_at), s.addr_key";
        self.query_all(sql, [], |r| {
            Ok(CopyBatch {
                addr_key: r.get(0)?,
                oldest_queued_at: r.get(1)?,
                due_at: r.get(2)?,
                attempts: r.get(3)?,
                copies: r.get(4)?,
            })
        })
    }

    /// The copies of mailbox `addr_key` waiting to go and queued at `queued_by` or before, oldest first (the order
    /// they are packed in).
    pub fn batch_copies(&self, addr_key: &Bytes32, queued_by: i64) -> Result<Vec<PendingCopy>> {
        let sql = "SELECT c.sent_id, s.addr_key, c.to_addr_key, c.queued_at, c.due_at, c.attempts
                   FROM sent_copies c JOIN sent_messages s ON s.id = c.sent_id
                   WHERE s.addr_key = ?1 AND c.gave_up_at IS NULL AND c.queued_at <= ?2
                     AND s.addr_key NOT IN (SELECT addr_key FROM addresses WHERE abandoned_at IS NOT NULL)
                   ORDER BY c.queued_at, c.sent_id";
        self.query_all(sql, params![addr_key, queued_by], |r| {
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

    /// Moves the batch moment of mailbox `addr_key` (all its waiting copies) to `due_at`.
    pub fn set_batch_due(&self, addr_key: &Bytes32, due_at: i64) -> Result<()> {
        let sql = "UPDATE sent_copies SET due_at = ?2 WHERE gave_up_at IS NULL
                     AND sent_id IN (SELECT id FROM sent_messages WHERE addr_key = ?1)";
        self.exec(sql, params![addr_key, due_at])
    }

    /// Part of the batch of mailbox `addr_key` went: what is left goes at `due_at`, with no failed try counted.
    pub fn restart_batch(&self, addr_key: &Bytes32, due_at: i64) -> Result<()> {
        let sql = "UPDATE sent_copies SET attempts = 0, due_at = ?2 WHERE gave_up_at IS NULL
                     AND sent_id IN (SELECT id FROM sent_messages WHERE addr_key = ?1)";
        self.exec(sql, params![addr_key, due_at])
    }

    /// The batch of mailbox `addr_key` did not go: one more failed try for all its waiting copies, due again at
    /// `due_at`.
    pub fn retry_batch(&self, addr_key: &Bytes32, due_at: i64) -> Result<()> {
        let sql = "UPDATE sent_copies SET attempts = attempts + 1, due_at = ?2 WHERE gave_up_at IS NULL
                     AND sent_id IN (SELECT id FROM sent_messages WHERE addr_key = ?1)";
        self.exec(sql, params![addr_key, due_at])
    }

    /// The copies of these sent messages are on the server (their batch got a 200 at `at`, local Unix seconds), in one
    /// transaction: their rows go, their mails get `copied_at`, their repack waits go, and every copy envelope left
    /// with nothing to wait for gets its delete mark. Returns how many envelopes got one.
    pub fn copies_delivered(&self, sent_ids: &[i64], at: i64) -> Result<usize> {
        self.write(|tx| copies_settled(tx, sent_ids, Some(at)))
    }

    /// The copies of mailbox `addr_key` still waiting never go up (this is the profile's only installation: the mails
    /// here are enough to restore), in one transaction: their rows go, without `copied_at` (their mails are not on
    /// the server), and every copy envelope that waited for their repack gets its delete mark, as on a delivery.
    /// Those given up stay as a trace. Returns how many copies were dropped.
    pub fn skip_sent_copies(&self, addr_key: &Bytes32) -> Result<usize> {
        self.write(|tx| {
            let waiting = "SELECT c.sent_id FROM sent_copies c JOIN sent_messages s ON s.id = c.sent_id
                           WHERE s.addr_key = ?1 AND c.gave_up_at IS NULL";
            let ids: Vec<i64> = super::all(tx, waiting, [addr_key], |r| r.get(0))?;
            copies_settled(tx, &ids, None)?;
            Ok(ids.len())
        })
    }

    /// Records a copy envelope downloaded from our address (a single copy or a batch, opened and checked by the
    /// caller), in one transaction: remembered as seen (never downloaded again) and as a copy envelope with its
    /// members; each mail it holds gets its recipient and `copied_at` (`now`), or comes back to «Sent» as `sent` (a
    /// restore), unless it was deleted here (tombstone). Then the deletion rule runs on it (a dead member: repacked or
    /// delete-marked; repack copies at `due_if_first` when the mailbox has no batch moment). With `mark_at`, a read
    /// mark is queued for it as for any copy. An envelope already recorded: `Known`, nothing changes.
    pub fn record_copy_envelope(
        &self,
        envelope: &SeenEnvelope<'_>,
        mark_at: Option<i64>,
        now: i64,
        due_if_first: i64,
    ) -> Result<EnvelopeInsert> {
        self.record_copy_envelope_with(envelope, &[], mark_at, now, due_if_first)
    }

    /// [`Self::record_copy_envelope`] for a batch that also holds the tickets of parcels with long mails:
    /// each is a member of the envelope from now on, by its Message-ID, and its ticket is noted
    /// (`store::parcels`) to be fetched, unless its mail is already in «Enviados» or deleted here (the installation
    /// that sent it): then there is nothing to fetch, and the ticket is kept only to erase the parcel with the
    /// envelope. Until it is fetched the member is neither in «Enviados» nor deleted: the envelope is not held, never
    /// repacked nor delete-marked ([`LocalStore::copy_parcel_arrived`] ends that).
    pub fn record_copy_envelope_with(
        &self,
        envelope: &SeenEnvelope<'_>,
        parcels: &[CopyParcel],
        mark_at: Option<i64>,
        now: i64,
        due_if_first: i64,
    ) -> Result<EnvelopeInsert> {
        let addr_key = envelope.addr_key;
        if envelope.entries.iter().any(|e| e.mail.addr_key != addr_key) {
            return Err(StoreError::Conflict);
        }
        let server_id = envelope.server_id;
        let unit = super::held::Unit::named(super::held::SENT, addr_key, server_id);
        self.write(|tx| {
            let known = "SELECT 1 FROM copy_envelopes WHERE addr_key = ?1 AND server_id = ?2";
            if super::first(tx, known, params![addr_key, server_id], |r| r.get::<_, i64>(0))?.is_some() {
                return Ok(EnvelopeInsert::Known);
            }
            seen(tx, &addr_key, server_id)?;
            tx.execute("DELETE FROM relink_todo WHERE addr_key = ?1 AND server_id = ?2", params![addr_key, server_id])?;
            if let Some(at) = mark_at {
                tx.execute(
                    "INSERT INTO copy_read_marks (addr_key, server_id, queued_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT DO NOTHING",
                    params![addr_key, server_id, at],
                )?;
            }
            // An envelope whose server id is not a unit's cannot name its parcels: they are a part it cannot read.
            let opaque = envelope.opaque || (!parcels.is_empty() && unit.is_none());
            tx.execute(
                "INSERT INTO copy_envelopes (addr_key, server_id, opaque) VALUES (?1, ?2, ?3)",
                params![addr_key, server_id, opaque],
            )?;
            let active = "SELECT 1 FROM addresses WHERE addr_key = ?1 AND abandoned_at IS NULL";
            let active = super::first(tx, active, [addr_key], |r| r.get::<_, i64>(0))?.is_some();
            let mut restored = Vec::new();
            for entry in envelope.entries {
                restored.extend(restore_entry(tx, (&addr_key, server_id), active, entry, (now, envelope.relink))?);
            }
            if let Some(unit) = unit {
                for parcel in parcels {
                    tx.execute(
                        "INSERT INTO copy_members (addr_key, server_id, message_id) VALUES (?1, ?2, ?3)
                         ON CONFLICT DO NOTHING",
                        params![addr_key, server_id, parcel.message_id],
                    )?;
                    let here = "SELECT EXISTS(SELECT 1 FROM sent_messages WHERE message_id = ?1 AND addr_key = ?2)
                                OR EXISTS(SELECT 1 FROM deleted_sent WHERE message_id = ?1)";
                    let here: bool = tx.query_row(here, params![parcel.message_id, addr_key], |r| r.get(0))?;
                    super::parcels::note_copy(tx, &unit, server_id, parcel, !here, now)?;
                }
            }
            let fate = super::deletions::settle_envelope(tx, &addr_key, server_id, now, due_if_first)?;
            Ok(EnvelopeInsert::Recorded { restored, fate })
        })
    }

    /// The long mail of a copy envelope's parcel, fetched and checked (`mail::channels::parcels`): back in «Enviados»
    /// as any member of the envelope (unless it was deleted here meanwhile), and the deletion rule runs on the
    /// envelope again, now that the member is known. Returns the id of the mail put back in «Enviados», if it was.
    pub fn copy_parcel_arrived(
        &self,
        addr_key: &Bytes32,
        server_id: &str,
        entry: &CopyEntry,
        now: i64,
        due_if_first: i64,
    ) -> Result<Option<i64>> {
        if entry.mail.addr_key != *addr_key {
            return Err(StoreError::Conflict);
        }
        self.write(|tx| {
            let known = "SELECT 1 FROM copy_members WHERE addr_key = ?1 AND server_id = ?2 AND message_id = ?3";
            let member = params![addr_key, server_id, entry.mail.message_id];
            if super::first(tx, known, member, |r| r.get::<_, i64>(0))?.is_none() {
                // The envelope left the server and was forgotten here meanwhile, or it never held this mail.
                return Ok(None);
            }
            let active = "SELECT 1 FROM addresses WHERE addr_key = ?1 AND abandoned_at IS NULL";
            let active = super::first(tx, active, [addr_key], |r| r.get::<_, i64>(0))?.is_some();
            let restored = restore_entry(tx, (addr_key, server_id), active, entry, (now, false))?;
            super::deletions::settle_envelope(tx, addr_key, server_id, now, due_if_first)?;
            Ok(restored)
        })
    }

    /// What a restore on another device would still miss, in numbers only (the «Copia completa» card). Abandoned
    /// addresses do not count.
    pub fn backup_counts(&self) -> Result<BackupCounts> {
        self.backup_counts_of(true, true)
    }

    /// [`Self::backup_counts`], counting read marks only with `read_marks` and delete marks only with `deletes` (a
    /// server that does not take them this session: they cannot go now). A copy envelope's own read mark is not
    /// counted: a restore misses nothing without it. A deleted mail whose delete mark counts is counted once, not
    /// again for its read mark.
    pub fn backup_counts_of(&self, read_marks: bool, deletes: bool) -> Result<BackupCounts> {
        // Read marks that stay between the installations ([`LocalStore::marks_local`]) never go to the server.
        let read_marks = read_marks && !self.marks_local()?;
        let sql = "WITH active(addr_key) AS (SELECT addr_key FROM addresses WHERE abandoned_at IS NULL),
                   copies(addr_key) AS (
                     SELECT s.addr_key FROM sent_copies c JOIN sent_messages s ON s.id = c.sent_id
                     WHERE c.gave_up_at IS NULL AND s.copied_at IS NULL AND s.addr_key IN active),
                   marks(addr_key) AS (
                     SELECT m.addr_key FROM read_marks r JOIN messages m ON m.id = r.message_id
                     WHERE ?1 AND m.addr_key IN active AND NOT (?2 AND EXISTS (SELECT 1 FROM delete_marks d
                       WHERE d.addr_key = m.addr_key AND d.server_id = m.server_id))
                     UNION ALL SELECT addr_key FROM delete_marks WHERE ?2 AND addr_key IN active),
                   repacks(addr_key, server_id) AS (
                     SELECT DISTINCT addr_key, server_id FROM repack_waits WHERE addr_key IN active)
                   SELECT (SELECT count(*) FROM copies), (SELECT count(*) FROM marks), (SELECT count(*) FROM repacks),
                     (SELECT count(*) FROM (SELECT addr_key FROM copies UNION SELECT addr_key FROM marks
                                            UNION SELECT addr_key FROM repacks))";
        let counts = self.query_opt(sql, params![read_marks, deletes], |r| {
            Ok(BackupCounts { sent: r.get(0)?, marks: r.get(1)?, repacks: r.get(2)?, addresses: r.get(3)? })
        })?;
        Ok(counts.unwrap_or_default())
    }

    /// The copy can never go (refused for good at `at`, local Unix seconds): it stays as a trace and is never sent.
    /// Any copy envelope that was waiting for this mail to be repacked stops waiting altogether (all its waits go, so
    /// it is never delete-marked while it still holds the mail): it stays on the server as it is.
    pub fn give_up_sent_copy(&self, sent_id: i64, at: i64) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "DELETE FROM repack_waits WHERE (addr_key, server_id) IN
                   (SELECT addr_key, server_id FROM repack_waits WHERE sent_id = ?1)",
                [sent_id],
            )?;
            tx.execute("UPDATE sent_copies SET gave_up_at = ?2 WHERE sent_id = ?1", params![sent_id, at])?;
            Ok(())
        })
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
    /// Tests only: the app receives every copy envelope through [`Self::record_copy_envelope`].
    #[cfg(test)]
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
                "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status,
                   in_reply_to)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,'sent',?8)",
                params![
                    m.message_id,
                    m.addr_key,
                    m.from_addr,
                    m.to_addr,
                    m.subject,
                    m.body.as_str(),
                    m.sent_at,
                    m.in_reply_to
                ],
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

/// The copies of these sent messages are done with (inside the caller's transaction): their rows and repack waits go,
/// their mails get `copied_at` if they went up (`at`), and every copy envelope left with nothing to wait for gets its
/// delete mark. Returns how many envelopes got one.
fn copies_settled(tx: &rusqlite::Transaction<'_>, sent_ids: &[i64], at: Option<i64>) -> Result<usize> {
    let mut released = Vec::new();
    for sent_id in sent_ids {
        let waiting = "SELECT addr_key, server_id FROM repack_waits WHERE sent_id = ?1";
        released.extend(super::all(tx, waiting, [sent_id], |r| Ok((r.get::<_, Bytes32>(0)?, r.get::<_, String>(1)?)))?);
        tx.execute("DELETE FROM sent_copies WHERE sent_id = ?1", [sent_id])?;
        tx.execute("DELETE FROM repack_waits WHERE sent_id = ?1", [sent_id])?;
        if let Some(at) = at {
            tx.execute("UPDATE sent_messages SET copied_at = ?2 WHERE id = ?1 AND copied_at IS NULL", params![sent_id, at])?;
        }
    }
    released.sort();
    released.dedup();
    let mut marked = 0;
    for (addr_key, server_id) in released {
        let left = "SELECT 1 FROM repack_waits WHERE addr_key = ?1 AND server_id = ?2";
        if super::first(tx, left, params![addr_key, server_id], |r| r.get::<_, i64>(0))?.is_none() {
            super::deletions::queue_delete_mark(tx, &addr_key, &server_id, mark_set_now())?;
            marked += 1;
        }
    }
    Ok(marked)
}

/// Queues the copy of sent message `sent_id` (of our mailbox `addr_key`, to `to_addr_key`) in its mailbox's batch,
/// inside the caller's transaction: it takes the moment and failed tries of the mailbox's copies already waiting, or
/// `due_if_first` and none. A message that already has a copy row keeps it. Returns the copy's moment.
pub(super) fn queue_in_batch(
    tx: &rusqlite::Transaction<'_>,
    sent_id: i64,
    addr_key: &Bytes32,
    to_addr_key: &Bytes32,
    queued_at: i64,
    due_if_first: i64,
) -> Result<i64> {
    let own = "SELECT due_at FROM sent_copies WHERE sent_id = ?1";
    if let Some(due) = super::first(tx, own, [sent_id], |r| r.get::<_, i64>(0))? {
        return Ok(due);
    }
    let batch = "SELECT c.due_at, c.attempts FROM sent_copies c JOIN sent_messages s ON s.id = c.sent_id
                 WHERE s.addr_key = ?1 AND c.gave_up_at IS NULL ORDER BY c.queued_at, c.sent_id LIMIT 1";
    let (due_at, attempts) =
        super::first(tx, batch, [addr_key], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?)))?.unwrap_or((due_if_first, 0));
    tx.execute(
        "INSERT INTO sent_copies (sent_id, to_addr_key, queued_at, due_at, attempts) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![sent_id, to_addr_key, queued_at, due_at, attempts],
    )?;
    Ok(due_at)
}

/// One mail of copy envelope `server_id` (inside the caller's transaction): a member of it, and back in «Enviados» as
/// `sent` if it is not there and was not deleted here. Returns its new id if it came back. With `relink` (§9.2), a
/// mail missing from «Enviados» was deleted before the update: tombstoned instead.
fn restore_entry(
    tx: &rusqlite::Transaction<'_>,
    (addr_key, server_id): (&Bytes32, &str),
    active: bool,
    entry: &CopyEntry,
    (now, relink): (i64, bool),
) -> Result<Option<i64>> {
    let m = &entry.mail;
    tx.execute(
        "INSERT INTO copy_members (addr_key, server_id, message_id) VALUES (?1, ?2, ?3)
         ON CONFLICT DO NOTHING",
        params![addr_key, server_id, m.message_id],
    )?;
    let dead = "SELECT 1 FROM deleted_sent WHERE message_id = ?1";
    if super::first(tx, dead, [m.message_id], |r| r.get::<_, i64>(0))?.is_some() {
        return Ok(None);
    }
    tx.execute(
        "UPDATE sent_messages SET to_addr_key = COALESCE(to_addr_key, ?3), copied_at = COALESCE(copied_at, ?4)
         WHERE message_id = ?1 AND addr_key = ?2",
        params![m.message_id, addr_key, entry.to_addr_key, now],
    )?;
    // Already in «Sent» (the device that sent it, or an earlier copy): it is kept as it is.
    let exists = "SELECT 1 FROM sent_messages WHERE message_id = ?1";
    let exists = super::first(tx, exists, [m.message_id], |r| r.get::<_, i64>(0))?.is_some();
    let storable = active && super::sent::check_limits(m).is_ok();
    if !exists && storable && relink {
        // Seen here before v12, so its mail was in «Sent» then: missing now means deleted before the
        // update. Tombstoned, never brought back. One the app could not have stored then (an abandoned
        // address, over the limits) is unknown, not dead: its envelope is left alone.
        tx.execute(
            "INSERT INTO deleted_sent (message_id, addr_key) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            params![m.message_id, addr_key],
        )?;
        return Ok(None);
    }
    if exists || !storable {
        return Ok(None);
    }
    tx.execute(
        "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status,
           to_addr_key, copied_at, in_reply_to)
         VALUES (?1,?2,?3,?4,?5,?6,?7,'sent',?8,?9,?10)",
        params![
            m.message_id,
            m.addr_key,
            m.from_addr,
            m.to_addr,
            m.subject,
            m.body.as_str(),
            m.sent_at,
            entry.to_addr_key,
            now,
            m.in_reply_to
        ],
    )?;
    let id = tx.last_insert_rowid();
    for (position, (address, key)) in (1_i64..).zip(&entry.others) {
        tx.execute(
            "INSERT INTO sent_recipients (sent_id, position, address, addr_key, status)
             VALUES (?1, ?2, ?3, ?4, 'sent') ON CONFLICT DO NOTHING",
            params![id, position, address, key],
        )?;
    }
    super::threads::link(tx, super::threads::Mail::Sent(id))?;
    Ok(Some(id))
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
