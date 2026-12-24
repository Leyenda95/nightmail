//! Sent messages («Enviados»), stored inside the encrypted database like the received ones. Once delivered, each
//! also goes as a copy to the sender's own address ([`super::sent_copies`]), so a restore with the 24 words
//! brings it back; those sent before the copies existed stay on this device only.
//!
//! The types carry personal data: their `Debug` hides it and they are not `Serialize` (the UI gets its own DTO from
//! the command layer). The body is returned in a `Zeroizing` buffer, wiped on drop.
//!
//! Like received mail, messages of an abandoned address are hidden (not deleted): never listed, counted, opened,
//! changed or deleted. Deleting one is a real `DELETE` (`secure_delete` overwrites the freed pages); one that was sent
//! leaves only a tombstone of its Message-ID, so its copies never bring it back (`store::deletions`).

use rusqlite::{Row, params};
use zeroize::Zeroizing;

use super::receipts::{DELIVERY_COLUMN, PROGRESS_JOIN};
use super::{Bytes32, Delivery, LocalStore, Result, SendFailure, SentStatus, StoreError};

/// Bytes of a Message-ID.
pub const SENT_MESSAGE_ID_LENGTH: usize = 16;
/// Longest sender or recipient address, in bytes (mirrors the e2e mail format, one length byte).
pub const MAX_SENT_ADDRESS_LENGTH: usize = 255;
/// Longest subject, in bytes (mirrors `mail/e2e.rs`).
pub const MAX_SENT_SUBJECT_LENGTH: usize = 1024;
/// Longest body, in bytes: the 25 MiB a whole mail may take.
pub const MAX_SENT_BODY_LENGTH: usize = 25 * 1024 * 1024;
/// Latest `sent_at` (the e2e date range, which the TypeScript side can represent).
pub const MAX_SENT_AT: i64 = (1 << 53) - 1;

/// Delivery state of a sent message. `Queued` is saved but not yet confirmed by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentState {
    Queued,
    Sent,
    Failed(SendFailure),
}

impl SentState {
    fn status(self) -> SentStatus {
        match self {
            Self::Queued => SentStatus::Queued,
            Self::Sent => SentStatus::Sent,
            Self::Failed(_) => SentStatus::Failed,
        }
    }

    fn failure(self) -> Option<SendFailure> {
        match self {
            Self::Failed(reason) => Some(reason),
            _ => None,
        }
    }

    /// `queued → sent | failed`, `failed → queued` (retry) and `failed → failed` (another reason). Staying in the same
    /// state is harmless. `sent` has no way out.
    pub fn can_become(self, to: SentState) -> bool {
        use SentState::*;
        self == to || matches!((self, to), (Queued, Sent | Failed(_)) | (Failed(_), Queued | Failed(_)))
    }
}

/// A message to save, before delivery (it starts `Queued`).
#[derive(Clone, PartialEq, Eq)]
pub struct NewSentMessage {
    pub message_id: [u8; SENT_MESSAGE_ID_LENGTH],
    /// Our sending address; it must exist and not be abandoned.
    pub addr_key: Bytes32,
    /// Sender address as text, as written in the mail.
    pub from_addr: String,
    /// Recipient address as text.
    pub to_addr: String,
    pub subject: String,
    pub body: Zeroizing<String>,
    /// Unix seconds UTC: the date written in the mail, the sending address's server time when it was first sent
    /// (never the local clock, README §4.3). A retry sends the same date again.
    pub sent_at: i64,
    /// The `messageId` of the mail it answers (e2e `0x04`), signed into the mail: a retry and the copy repeat it.
    pub in_reply_to: Option<[u8; SENT_MESSAGE_ID_LENGTH]>,
}

opaque_debug!(NewSentMessage { sent_at });

/// Most recipients of one sent message (mirrors `mail::e2e::MAX_RECIPIENTS`).
pub const MAX_SENT_RECIPIENTS: usize = 10;

/// One recipient of a message to save with [`LocalStore::insert_sent_many`], in the order written.
#[derive(Clone, PartialEq, Eq)]
pub struct NewRecipient {
    pub address: String,
    pub addr_key: Bytes32,
    /// Local Unix seconds: when its envelope goes (a spread-out delivery); `None`: the caller delivers it now.
    pub due_at: Option<i64>,
    /// Its mail goes without `in_reply_to`: it did not have the mail answered.
    pub reply_hidden: bool,
}

opaque_debug!(NewRecipient { due_at, reply_hidden });

/// One recipient of a sent message, in the order written, with its own delivery state.
#[derive(Clone, PartialEq, Eq)]
pub struct SentRecipient {
    /// 0 is the first (`SentSummary::to_addr`).
    pub position: u8,
    pub address: String,
    /// Unknown only for a message sent before v12 whose copy never went.
    pub addr_key: Option<Bytes32>,
    pub state: SentState,
    /// Local Unix seconds: when its envelope goes, while it waits for its moment.
    pub due_at: Option<i64>,
    /// Its mail goes without `in_reply_to` ([`NewRecipient::reply_hidden`]).
    pub reply_hidden: bool,
    /// What is known since the server took it (`store::receipts`).
    pub delivery: Delivery,
}

opaque_debug!(SentRecipient { position, state, due_at, reply_hidden, delivery });

/// A recipient whose envelope's moment has come ([`LocalStore::due_deliveries`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DueDelivery {
    pub sent_id: i64,
    pub position: u8,
    pub due_at: i64,
}

/// Result of [`LocalStore::insert_sent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentInsert {
    New(i64),
    /// The same message (same Message-ID and content) was already stored.
    Existing(i64),
}

impl SentInsert {
    pub fn id(self) -> i64 {
        match self {
            Self::New(id) | Self::Existing(id) => id,
        }
    }
}

/// A sent message without its body.
#[derive(Clone, PartialEq, Eq)]
pub struct SentSummary {
    pub id: i64,
    pub message_id: [u8; SENT_MESSAGE_ID_LENGTH],
    pub addr_key: Bytes32,
    pub from_addr: String,
    pub to_addr: String,
    pub subject: String,
    pub sent_at: i64,
    pub state: SentState,
    pub in_reply_to: Option<[u8; SENT_MESSAGE_ID_LENGTH]>,
}

opaque_debug!(SentSummary { id, sent_at, state });

#[derive(Clone, PartialEq, Eq)]
pub struct SentMessage {
    pub summary: SentSummary,
    pub body: Zeroizing<String>,
}

opaque_debug!(SentMessage { summary });

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct SentFilter {
    /// Only the messages sent from this address.
    pub addr_key: Option<Bytes32>,
    pub limit: Option<u32>,
    pub offset: u32,
}

opaque_debug!(SentFilter { limit, offset });

const VISIBLE: &str = visible!();

const SUMMARY_COLUMNS: &str =
    "id, message_id, addr_key, from_addr, to_addr, subject, sent_at, status, failure, in_reply_to";

fn map_summary(row: &Row<'_>) -> rusqlite::Result<SentSummary> {
    let state = match (row.get::<_, SentStatus>(7)?, row.get::<_, Option<SendFailure>>(8)?) {
        (SentStatus::Queued, None) => SentState::Queued,
        (SentStatus::Sent, None) => SentState::Sent,
        (SentStatus::Failed, Some(reason)) => SentState::Failed(reason),
        _ => return Err(rusqlite::Error::InvalidColumnType(8, "failure".into(), rusqlite::types::Type::Text)),
    };
    Ok(SentSummary {
        id: row.get(0)?,
        message_id: row.get(1)?,
        addr_key: row.get(2)?,
        from_addr: row.get(3)?,
        to_addr: row.get(4)?,
        subject: row.get(5)?,
        sent_at: row.get(6)?,
        state,
        in_reply_to: row.get(9)?,
    })
}

fn map_recipient(row: &Row<'_>) -> rusqlite::Result<SentRecipient> {
    let state = match (row.get::<_, SentStatus>(3)?, row.get::<_, Option<SendFailure>>(4)?) {
        (SentStatus::Queued, None) => SentState::Queued,
        (SentStatus::Sent, None) => SentState::Sent,
        (SentStatus::Failed, Some(reason)) => SentState::Failed(reason),
        _ => return Err(rusqlite::Error::InvalidColumnType(4, "failure".into(), rusqlite::types::Type::Text)),
    };
    Ok(SentRecipient {
        position: row.get(0)?,
        address: row.get(1)?,
        addr_key: row.get(2)?,
        state,
        due_at: row.get(5)?,
        reply_hidden: row.get(6)?,
        delivery: Delivery::from_column(row.get::<_, Option<String>>(7)?.as_deref()),
    })
}

fn map_message(row: &Row<'_>) -> rusqlite::Result<SentMessage> {
    Ok(SentMessage {
        summary: map_summary(row)?,
        // The `String` moves into the buffer without another copy.
        body: Zeroizing::new(row.get(10)?),
    })
}

/// Limits of the e2e mail format; outside them, `OutOfRange` and nothing is written.
pub(super) fn check_limits(m: &NewSentMessage) -> Result<()> {
    let address_ok = |a: &str| (1..=MAX_SENT_ADDRESS_LENGTH).contains(&a.len());
    let ok = address_ok(&m.from_addr)
        && address_ok(&m.to_addr)
        && m.subject.len() <= MAX_SENT_SUBJECT_LENGTH
        && m.body.len() <= MAX_SENT_BODY_LENGTH
        && (0..=MAX_SENT_AT).contains(&m.sent_at);
    if ok { Ok(()) } else { Err(StoreError::OutOfRange) }
}

impl LocalStore {
    /// Saves a message as `Queued`. Idempotent on the Message-ID: the same message again returns `Existing` with its
    /// id (whatever its state now); the same Message-ID with other content is `Conflict`. Limits: `OutOfRange`. The
    /// sending address must exist and not be abandoned: `NotFound` otherwise.
    pub fn insert_sent(&self, m: &NewSentMessage) -> Result<SentInsert> {
        self.insert_sent_to(m, None)
    }

    /// [`Self::insert_sent`] with the recipient's `addrKey` already known (`to_addr_key`), so the message joins its
    /// conversation right away (`store::threads`), before it goes out.
    pub fn insert_sent_to(&self, m: &NewSentMessage, to_addr_key: Option<&Bytes32>) -> Result<SentInsert> {
        check_limits(m)?;
        self.write(|tx| insert_in(tx, m, to_addr_key))
    }

    /// [`Self::insert_sent_to`] for a message to several: `recipients` in the order written (1 to
    /// [`MAX_SENT_RECIPIENTS`], none twice, the first one `m.to_addr`), each `queued` and, if it has one, with its
    /// moment. An existing message (`Existing`) is left as it is.
    pub fn insert_sent_many(&self, m: &NewSentMessage, recipients: &[NewRecipient]) -> Result<SentInsert> {
        check_limits(m)?;
        let fits = |r: &NewRecipient| (1..=MAX_SENT_ADDRESS_LENGTH).contains(&r.address.len());
        let first = recipients.first().filter(|first| first.address == m.to_addr).ok_or(StoreError::OutOfRange)?;
        if recipients.len() > MAX_SENT_RECIPIENTS || !recipients.iter().all(fits) {
            return Err(StoreError::OutOfRange);
        }
        self.write(|tx| {
            let inserted = insert_in(tx, m, Some(&first.addr_key))?;
            let SentInsert::New(id) = inserted else { return Ok(inserted) };
            tx.execute(
                "UPDATE sent_recipients SET due_at = ?2, reply_hidden = ?3 WHERE sent_id = ?1 AND position = 0",
                params![id, first.due_at, first.reply_hidden],
            )?;
            for (position, r) in recipients.iter().enumerate().skip(1) {
                let rows = tx.execute(
                    "INSERT INTO sent_recipients (sent_id, position, address, addr_key, status, due_at, reply_hidden)
                     VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6) ON CONFLICT DO NOTHING",
                    params![
                        id,
                        i64::try_from(position).unwrap_or(i64::MAX),
                        r.address,
                        r.addr_key,
                        r.due_at,
                        r.reply_hidden
                    ],
                )?;
                if rows == 0 {
                    return Err(StoreError::Conflict);
                }
            }
            // Its other recipients join its conversations too.
            super::threads::link(tx, super::threads::Mail::Sent(id))?;
            Ok(inserted)
        })
    }

    /// The recipients of a visible message, in the order written (one for every message sent before v14).
    pub fn sent_recipients(&self, id: i64) -> Result<Vec<SentRecipient>> {
        let sql = format!(
            "SELECT r.position, r.address, r.addr_key, r.status, r.failure, r.due_at, r.reply_hidden, {DELIVERY_COLUMN}
             FROM sent_recipients r JOIN sent_messages m ON m.id = r.sent_id {PROGRESS_JOIN}
             WHERE r.sent_id = ?1 AND m.{VISIBLE} ORDER BY r.position"
        );
        self.query_all(&sql, [id], map_recipient)
    }

    /// The recipients waiting for their moment (`queued` with one) at `now` or before, soonest first; those of
    /// abandoned addresses never.
    pub fn due_deliveries(&self, now: i64) -> Result<Vec<DueDelivery>> {
        let sql = format!(
            "SELECT sent_id, position, due_at FROM sent_recipients
             WHERE due_at IS NOT NULL AND due_at <= ?1 AND sent_id IN (SELECT id FROM sent_messages WHERE {VISIBLE})
             ORDER BY due_at, sent_id, position"
        );
        self.query_all(&sql, [now], |r| Ok(DueDelivery { sent_id: r.get(0)?, position: r.get(1)?, due_at: r.get(2)? }))
    }

    /// The soonest moment of a recipient waiting for one, if any.
    pub fn next_delivery_due(&self) -> Result<Option<i64>> {
        let sql = format!(
            "SELECT min(due_at) FROM sent_recipients
             WHERE due_at IS NOT NULL AND sent_id IN (SELECT id FROM sent_messages WHERE {VISIBLE})"
        );
        Ok(self.query_opt(&sql, [], |r| r.get::<_, Option<i64>>(0))?.flatten())
    }

    /// Moves the moment of a recipient that waits for one (an opening draws again those it missed).
    pub fn set_recipient_due(&self, id: i64, position: u8, due_at: i64) -> Result<()> {
        let sql = "UPDATE sent_recipients SET due_at = ?3 WHERE sent_id = ?1 AND position = ?2 AND due_at IS NOT NULL";
        self.exec(sql, params![id, position, due_at])
    }

    /// A recipient that did not get it waits again for a turn, from `due_at` on (local Unix seconds): `queued`, in one
    /// transaction. Missing or hidden: `NotFound`; one that has it: `InvalidTransition`.
    pub fn queue_recipient(&self, id: i64, position: u8, due_at: i64) -> Result<()> {
        self.write(|tx| {
            set_recipient_in(tx, id, position, SentState::Queued)?;
            tx.execute(
                "UPDATE sent_recipients SET due_at = ?3 WHERE sent_id = ?1 AND position = ?2",
                params![id, position, due_at],
            )?;
            Ok(())
        })
    }

    /// Changes one recipient's delivery state ([`SentState::can_become`]; otherwise `InvalidTransition`), clears its
    /// moment, and settles the message's state. Missing or hidden: `NotFound`.
    pub fn set_recipient_state(&self, id: i64, position: u8, to: SentState) -> Result<()> {
        self.write(|tx| set_recipient_in(tx, id, position, to))
    }

    /// One recipient got its envelope: it becomes `sent`, the message's state is settled and, if it is the first of
    /// its recipients to get it, the message's copy for the sender's own address is queued in its mailbox's batch
    /// (`due_if_first` if none waits there), all in one transaction. `due_if_first` `None`: no copy is queued (this
    /// is the profile's only installation, `Outbox::with_alone`: the copy here is enough). Missing or hidden: `NotFound`.
    ///
    /// `key`: the recipient's key it was sealed to. A first recipient stored without one (a message failed before v12)
    /// gets it now, and the message joins its conversation, as it did when it was sent.
    pub fn recipient_delivered(
        &self,
        id: i64,
        position: u8,
        key: &Bytes32,
        queued_at: i64,
        due_if_first: Option<i64>,
    ) -> Result<()> {
        self.write(|tx| {
            let any_sent = "SELECT 1 FROM sent_recipients WHERE sent_id = ?1 AND status = 'sent'";
            let first_delivery = super::first(tx, any_sent, [id], |r| r.get::<_, i64>(0))?.is_none();
            set_recipient_in(tx, id, position, SentState::Sent)?;
            let sql = "SELECT addr_key, to_addr_key FROM sent_messages WHERE id = ?1";
            let (addr_key, to_addr_key): (Bytes32, Option<Bytes32>) =
                tx.query_row(sql, [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let to = match to_addr_key {
                Some(to) => Some(to),
                None if position == 0 => {
                    // The trigger copies it to the first recipient's row.
                    tx.execute("UPDATE sent_messages SET to_addr_key = ?2 WHERE id = ?1", params![id, key])?;
                    super::threads::link(tx, super::threads::Mail::Sent(id))?;
                    Some(*key)
                }
                None => None,
            };
            if let (true, Some(due_if_first)) = (first_delivery, due_if_first) {
                // The copy goes to the first recipient's mailbox key: known by now unless only another one got it.
                let to = to.ok_or(StoreError::Conflict)?;
                super::sent_copies::queue_in_batch(tx, id, &addr_key, &to, queued_at, due_if_first)?;
            }
            Ok(())
        })
    }
}

/// Inserts `m` as `queued` (the trigger adds its first recipient), or finds it again. See [`LocalStore::insert_sent`].
fn insert_in(tx: &rusqlite::Transaction<'_>, m: &NewSentMessage, to_addr_key: Option<&Bytes32>) -> Result<SentInsert> {
    let sender = "SELECT 1 FROM addresses WHERE addr_key = ?1 AND abandoned_at IS NULL";
    if super::first(tx, sender, [m.addr_key], |r| r.get::<_, i64>(0))?.is_none() {
        return Err(StoreError::NotFound);
    }
    let rows = tx.execute(
        "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status,
           in_reply_to, to_addr_key)
         VALUES (?1,?2,?3,?4,?5,?6,?7,'queued',?8,?9) ON CONFLICT(message_id) DO NOTHING",
        params![
            m.message_id,
            m.addr_key,
            m.from_addr,
            m.to_addr,
            m.subject,
            m.body.as_str(),
            m.sent_at,
            m.in_reply_to,
            to_addr_key
        ],
    )?;
    if rows == 1 {
        let id = tx.last_insert_rowid();
        super::threads::link(tx, super::threads::Mail::Sent(id))?;
        return Ok(SentInsert::New(id));
    }
    // Compared in SQL, so the stored body is never copied out.
    let same = "SELECT id FROM sent_messages WHERE message_id = ?1 AND addr_key = ?2 AND from_addr = ?3
                AND to_addr = ?4 AND subject = ?5 AND body = ?6 AND sent_at = ?7 AND in_reply_to IS ?8";
    let body = m.body.as_str();
    let args =
        params![m.message_id, m.addr_key, m.from_addr, m.to_addr, m.subject, body, m.sent_at, m.in_reply_to];
    match super::first(tx, same, args, |r| r.get(0))? {
        Some(id) => Ok(SentInsert::Existing(id)),
        None => Err(StoreError::Conflict),
    }
}

impl LocalStore {
    /// Summaries without the body, newest first (`sent_at`, then `id`), paginated, optionally only those sent from one
    /// address. Those of abandoned addresses never appear.
    pub fn list_sent(&self, filter: &SentFilter) -> Result<Vec<SentSummary>> {
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS} FROM sent_messages WHERE (?1 IS NULL OR addr_key = ?1) AND {VISIBLE}
             ORDER BY sent_at DESC, id DESC LIMIT ?2 OFFSET ?3"
        );
        let limit = filter.limit.map_or(-1, i64::from);
        self.query_all(&sql, params![filter.addr_key, limit, filter.offset], map_summary)
    }

    /// How many are listed with that filter (ignoring `limit` and `offset`).
    pub fn count_sent(&self, addr_key: Option<&Bytes32>) -> Result<u64> {
        let sql = format!("SELECT count(*) FROM sent_messages WHERE (?1 IS NULL OR addr_key = ?1) AND {VISIBLE}");
        let count: Option<i64> = self.query_opt(&sql, [addr_key], |r| r.get(0))?;
        u64::try_from(count.unwrap_or(0)).map_err(|_| StoreError::Db)
    }

    /// A full message with its body. One of an abandoned address does not exist.
    pub fn get_sent(&self, id: i64) -> Result<Option<SentMessage>> {
        let sql = format!("SELECT {SUMMARY_COLUMNS}, body FROM sent_messages WHERE id = ?1 AND {VISIBLE}");
        self.query_opt(&sql, [id], map_message)
    }

    /// The sent messages of conversation `thread_id` (`store::threads`), oldest first.
    pub fn sent_in_thread(&self, thread_id: i64) -> Result<Vec<SentSummary>> {
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS} FROM sent_messages WHERE thread_id = ?1 AND {VISIBLE} ORDER BY sent_at, id"
        );
        self.query_all(&sql, [thread_id], map_summary)
    }

    /// The id of the message with that Message-ID, if it is visible.
    pub fn find_sent(&self, message_id: &[u8; SENT_MESSAGE_ID_LENGTH]) -> Result<Option<i64>> {
        let sql = format!("SELECT id FROM sent_messages WHERE message_id = ?1 AND {VISIBLE}");
        self.query_opt(&sql, [message_id], |r| r.get(0))
    }

    /// Changes the delivery state ([`SentState::can_become`]); otherwise `InvalidTransition` and nothing changes.
    /// Missing or hidden: `NotFound`.
    pub fn set_sent_state(&self, id: i64, to: SentState) -> Result<()> {
        self.write(|tx| set_state(tx, id, to))
    }

    /// Makes the message `sent` and queues its copy for the sender's own address (delivered to `to_addr_key`,
    /// queued at `queued_at`, due at `due_at`), in one transaction: a sent message never lacks its copy.
    pub fn mark_sent_with_copy(&self, id: i64, to_addr_key: &Bytes32, queued_at: i64, due_at: i64) -> Result<()> {
        self.write(|tx| {
            set_state(tx, id, SentState::Sent)?;
            tx.execute("UPDATE sent_messages SET to_addr_key = ?2 WHERE id = ?1", params![id, to_addr_key])?;
            super::threads::link(tx, super::threads::Mail::Sent(id))?;
            tx.execute(
                "INSERT INTO sent_copies (sent_id, to_addr_key, queued_at, due_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(sent_id) DO NOTHING",
                params![id, to_addr_key, queued_at, due_at],
            )?;
            Ok(())
        })
    }

    /// Deletes the message from this device for good, and from the server: if it was ever sent it leaves a tombstone
    /// (it never comes back to «Sent»), and each copy envelope holding it is delete-marked or repacked
    /// (`store::deletions`). Missing or hidden: `NotFound`. `now` is local Unix seconds; a repack copy queued in a
    /// mailbox with no batch moment goes at `due_if_first`, which the caller draws with the privacy mode's window.
    pub fn delete_sent_with(&self, id: i64, now: i64, due_if_first: i64) -> Result<()> {
        self.write(|tx| match super::deletions::delete_sent_in(tx, id, now, due_if_first)? {
            true => Ok(()),
            false => Err(StoreError::NotFound),
        })
    }
}

/// The message's state as a whole ([`SentState::can_become`] from it): every recipient not yet `sent` takes it (all of
/// them for `sent`), with no moment left.
pub(super) fn set_state(tx: &rusqlite::Transaction<'_>, id: i64, to: SentState) -> Result<()> {
    let sql = format!("SELECT {SUMMARY_COLUMNS} FROM sent_messages WHERE id = ?1 AND {VISIBLE}");
    let current = super::first(tx, &sql, [id], map_summary)?.ok_or(StoreError::NotFound)?;
    if !current.state.can_become(to) {
        return Err(StoreError::InvalidTransition);
    }
    let sql = "UPDATE sent_recipients SET status = ?2, failure = ?3, due_at = NULL WHERE sent_id = ?1 AND status <> 'sent'";
    tx.execute(sql, params![id, to.status(), to.failure()])?;
    settle(tx, id)
}

pub(super) fn set_recipient_in(tx: &rusqlite::Transaction<'_>, id: i64, position: u8, to: SentState) -> Result<()> {
    let sql = format!(
        "SELECT position, address, addr_key, status, failure, due_at, reply_hidden, NULL FROM sent_recipients
         WHERE sent_id = ?1 AND position = ?2 AND sent_id IN (SELECT id FROM sent_messages WHERE {VISIBLE})"
    );
    let current = super::first(tx, &sql, params![id, position], map_recipient)?.ok_or(StoreError::NotFound)?;
    if !current.state.can_become(to) {
        return Err(StoreError::InvalidTransition);
    }
    let sql = "UPDATE sent_recipients SET status = ?3, failure = ?4, due_at = NULL WHERE sent_id = ?1 AND position = ?2";
    tx.execute(sql, params![id, position, to.status(), to.failure()])?;
    if to == SentState::Queued {
        // It goes again: how it ended before no longer needs a notice.
        super::unsent::forget(tx, id)?;
    }
    settle(tx, id)
}

/// The message's state from its recipients': `queued` while one is, else `failed` (the first failed one's reason)
/// while one is, else `sent`. `daily-limit` is `rate-limited` here, and the two failures about the recipient's key
/// (v28) are `recipient-key`, and `cannot-store` (v31) is `chain-unavailable`: `sent_messages.failure` (v3) does not know them.
pub(super) fn settle(tx: &rusqlite::Transaction<'_>, id: i64) -> Result<()> {
    let sql = "UPDATE sent_messages SET
                 status = CASE
                   WHEN EXISTS(SELECT 1 FROM sent_recipients WHERE sent_id = ?1 AND status = 'queued') THEN 'queued'
                   WHEN EXISTS(SELECT 1 FROM sent_recipients WHERE sent_id = ?1 AND status = 'failed') THEN 'failed'
                   ELSE 'sent' END,
                 failure = CASE
                   WHEN EXISTS(SELECT 1 FROM sent_recipients WHERE sent_id = ?1 AND status = 'queued') THEN NULL
                   ELSE (SELECT CASE failure WHEN 'daily-limit' THEN 'rate-limited'
                                           WHEN 'key-unavailable' THEN 'recipient-key'
                                           WHEN 'key-mismatch' THEN 'recipient-key'
                                           WHEN 'cannot-store' THEN 'chain-unavailable' ELSE failure END
                         FROM sent_recipients WHERE sent_id = ?1 AND status = 'failed'
                         ORDER BY position LIMIT 1) END
               WHERE id = ?1";
    tx.execute(sql, [id])?;
    Ok(())
}

#[cfg(test)]
mod tests;
