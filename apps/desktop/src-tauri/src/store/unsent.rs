//! Sent mail that failed while it waited for its turn (`mail::send::paced`), minutes after the user went on to something
//! else: which ones the app still has to tell about. Kept with the setting «Casilleros privados» on only, and written
//! with the failure itself, so one that fails behind the lock screen or right before an exit is told at the next
//! opening.
//!
//! One loose value ([`UNSEEN`]) with the Message-IDs, one after the other: a row id may be used again by another mail.
//! A mail leaves it when the user saw or closed the notice, or when it waits to go again; what is no longer failed or
//! no longer here is left out when read, and forgotten with the next write.

use rusqlite::{Connection, params};

use super::sent::set_recipient_in;
use super::{LocalStore, Result, SENT_MESSAGE_ID_LENGTH, SendFailure, SentState, first};

const UNSEEN: &str = "sent.failed-unseen";

type MessageId = [u8; SENT_MESSAGE_ID_LENGTH];

fn read(conn: &Connection) -> Result<Vec<MessageId>> {
    let value: Option<Vec<u8>> = first(conn, "SELECT value FROM meta WHERE key = ?1", [UNSEEN], |r| r.get(0))?;
    Ok(value.unwrap_or_default().as_chunks().0.to_vec())
}

fn write(conn: &Connection, list: &[MessageId]) -> Result<()> {
    let sql = "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value";
    conn.execute(sql, params![UNSEEN, list.concat()])?;
    Ok(())
}

fn message_id(conn: &Connection, id: i64) -> Result<Option<MessageId>> {
    first(conn, "SELECT message_id FROM sent_messages WHERE id = ?1", [id], |r| r.get(0))
}

/// Message `id` needs no notice (any more). Writes only if it had one.
pub(super) fn forget(conn: &Connection, id: i64) -> Result<()> {
    let mut list = read(conn)?;
    let before = list.len();
    if before == 0 {
        return Ok(());
    }
    let Some(gone) = message_id(conn, id)? else { return Ok(()) };
    list.retain(|one| *one != gone);
    if list.len() < before { write(conn, &list) } else { Ok(()) }
}

impl LocalStore {
    /// [`set_recipient_state`](Self::set_recipient_state) to `failed` for a recipient that was waiting for its turn:
    /// its message is to be told about, in the same transaction.
    pub fn fail_in_queue(&self, id: i64, position: u8, reason: SendFailure) -> Result<()> {
        self.write(|tx| {
            set_recipient_in(tx, id, position, SentState::Failed(reason))?;
            let mut list = read(tx)?;
            let mut here = tx.prepare("SELECT EXISTS(SELECT 1 FROM sent_messages WHERE message_id = ?1)")?;
            let mut kept = Vec::with_capacity(list.len() + 1);
            for one in list.drain(..) {
                if here.query_row([one], |r| r.get(0))? {
                    kept.push(one);
                }
            }
            if let Some(new) = message_id(tx, id)?
                && !kept.contains(&new)
            {
                kept.push(new);
            }
            write(tx, &kept)
        })
    }

    /// The visible messages to be told about, oldest failure first. Whether each is failed now is for the caller to see:
    /// another recipient may still wait, or a receipt may have said that it arrived.
    pub fn failed_unseen(&self) -> Result<Vec<i64>> {
        let list = read(&self.conn())?;
        let ids = list.iter().map(|one| self.find_sent(one)).collect::<Result<Vec<_>>>()?;
        Ok(ids.into_iter().flatten().collect())
    }

    /// The user saw or closed the notice about these messages.
    pub fn forget_failed_unseen(&self, ids: &[i64]) -> Result<()> {
        self.write(|tx| ids.iter().try_for_each(|&id| forget(tx, id)))
    }
}
