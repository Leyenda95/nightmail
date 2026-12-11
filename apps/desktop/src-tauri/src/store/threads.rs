//! Conversations: which mails go together, by what each says it answers (`in_reply_to`, e2e `0x04`).
//!
//! Every mail starts in a thread of its own (`thread_id`, given by the v13 triggers). [`link`] then joins it with the
//! mail it answers and with the mails already stored that answer it (they may arrive first), merging their threads.
//! Links are only followed within **one address of ours and one correspondent**, so a thread never joins two of our
//! addresses (privacy) nor two people:
//! - a received mail counts only if it is end-to-end and its sender checked out (a forged sender cannot slip into a
//!   real conversation): its correspondent is its sender (`sender_addr_key`);
//! - a sent mail counts once its recipient's `addrKey` is known (`to_addr_key`).
//!
//! Mail without a link (SMTP mail, e2e mail before `0x04`, a sender not checked yet) stays on its own: nothing is
//! grouped by subject. SMTP `In-Reply-To` is not followed yet: NightMail cannot answer outside
//! mail, and those headers can be forged by anyone.

use rusqlite::{Transaction, params};

use super::{Bytes32, Result};
use crate::mail::e2e::MESSAGE_ID_LENGTH;

type MessageId = [u8; MESSAGE_ID_LENGTH];

/// A stored mail, received (`messages.id`) or sent (`sent_messages.id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mail {
    Received(i64),
    Sent(i64),
}

/// Received mail that can be part of a conversation: end to end, its sender checked out.
const LINKABLE_RECEIVED: &str = "e2e = 1 AND sender_verified = 1";

/// Joins `mail` with the mail it answers and with those that answer it, at the same address and with the same
/// correspondent. A mail that cannot be linked (see the module) is left as it is.
pub(super) fn link(tx: &Transaction<'_>, mail: Mail) -> Result<()> {
    type Row = (Bytes32, Bytes32, MessageId, Option<MessageId>, i64);
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Row> {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    };
    let row = match mail {
        Mail::Received(id) => {
            let sql = format!(
                "SELECT addr_key, sender_addr_key, sender_message_id, in_reply_to, thread_id FROM messages
                 WHERE id = ?1 AND {LINKABLE_RECEIVED}"
            );
            super::first(tx, &sql, [id], map)?
        }
        Mail::Sent(id) => {
            let sql = "SELECT addr_key, to_addr_key, message_id, in_reply_to, thread_id FROM sent_messages
                       WHERE id = ?1 AND to_addr_key IS NOT NULL";
            super::first(tx, sql, [id], map)?
        }
    };
    let Some((addr_key, peer, own, answers, thread)) = row else { return Ok(()) };
    let mut threads = vec![thread];
    let thread_of = |r: &rusqlite::Row<'_>| r.get::<_, i64>(0);
    if let Some(answered) = answers {
        let received = format!(
            "SELECT thread_id FROM messages
             WHERE addr_key = ?1 AND sender_addr_key = ?2 AND sender_message_id = ?3 AND {LINKABLE_RECEIVED}"
        );
        threads.extend(super::all(tx, &received, params![addr_key, peer, answered], thread_of)?);
        let sent = "SELECT thread_id FROM sent_messages WHERE addr_key = ?1 AND to_addr_key = ?2 AND message_id = ?3";
        threads.extend(super::all(tx, sent, params![addr_key, peer, answered], thread_of)?);
    }
    let received = format!(
        "SELECT thread_id FROM messages
         WHERE addr_key = ?1 AND in_reply_to = ?3 AND sender_addr_key = ?2 AND {LINKABLE_RECEIVED}"
    );
    threads.extend(super::all(tx, &received, params![addr_key, peer, own], thread_of)?);
    let sent = "SELECT thread_id FROM sent_messages WHERE addr_key = ?1 AND in_reply_to = ?3 AND to_addr_key = ?2";
    threads.extend(super::all(tx, sent, params![addr_key, peer, own], thread_of)?);
    threads.sort_unstable();
    threads.dedup();
    let Some((&target, others)) = threads.split_first() else { return Ok(()) };
    for other in others {
        tx.execute("UPDATE messages SET thread_id = ?1 WHERE thread_id = ?2", params![target, other])?;
        tx.execute("UPDATE sent_messages SET thread_id = ?1 WHERE thread_id = ?2", params![target, other])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
