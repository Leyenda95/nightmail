//! Conversations: which mails go together, by what each says it answers (`in_reply_to`, e2e `0x04`).
//!
//! Every mail starts in a thread of its own (`thread_id`, given by the v13 triggers). [`link`] then joins it with the
//! mail it answers and with the mails already stored that answer it (they may arrive first), merging their threads.
//! Links are only followed within **one address of ours and one correspondent**, so a thread never joins two of our
//! addresses (privacy) nor two people:
//! - a received mail counts only if it is end-to-end and its sender checked out (a forged sender cannot slip into a
//!   real conversation): its correspondent is its sender (`sender_addr_key`);
//! - a sent mail counts once its recipients' `addrKey` is known (`sent_recipients.addr_key`); each recipient is a
//!   correspondent of it (e2e `0x05`, several recipients): a reply from any of them joins it, and it joins what any of
//!   them wrote that it answers.
//!
//! - a received mail of someone on the list of a received mail to several (B answering A's mail to us both) joins it
//!   too: the list it was signed for is in our stored MIME's `To` (only when our address is on it), and the one who
//!   answers is the verified sender of the answer (its MIME `From`). Ids are random: only those who had the mail know
//!   its id (a reply carries it only to them, `mail::send`).
//!
//! Mail without a link (SMTP mail, e2e mail before `0x04`, a sender not checked yet) stays on its own: nothing is
//! grouped by subject. SMTP `In-Reply-To` is not followed yet: NightMail cannot answer outside
//! mail, and those headers can be forged by anyone.

use rusqlite::{Transaction, params};
use zeroize::Zeroizing;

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
    type Row = (Bytes32, Option<Bytes32>, MessageId, Option<MessageId>, i64);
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
            let sql = "SELECT addr_key, NULL, message_id, in_reply_to, thread_id FROM sent_messages WHERE id = ?1";
            super::first(tx, sql, [id], map)?
        }
    };
    let Some((addr_key, sender, own, answers, thread)) = row else { return Ok(()) };
    let peers: Vec<Bytes32> = match (mail, sender) {
        (Mail::Received(_), Some(sender)) => vec![sender],
        (Mail::Received(_), None) => return Ok(()),
        (Mail::Sent(id), _) => {
            let sql = "SELECT addr_key FROM sent_recipients WHERE sent_id = ?1 AND addr_key IS NOT NULL ORDER BY position";
            super::all(tx, sql, [id], |r| r.get(0))?
        }
    };
    let mut threads = vec![thread];
    let thread_of = |r: &rusqlite::Row<'_>| r.get::<_, i64>(0);
    // A sent mail one of whose recipients is `?2`.
    const TO_PEER: &str = "id IN (SELECT sent_id FROM sent_recipients WHERE addr_key = ?2)";
    for peer in peers {
        if let Some(answered) = answers {
            let received = format!(
                "SELECT thread_id FROM messages
                 WHERE addr_key = ?1 AND sender_addr_key = ?2 AND sender_message_id = ?3 AND {LINKABLE_RECEIVED}"
            );
            threads.extend(super::all(tx, &received, params![addr_key, peer, answered], thread_of)?);
            let sent = format!("SELECT thread_id FROM sent_messages WHERE addr_key = ?1 AND message_id = ?3 AND {TO_PEER}");
            threads.extend(super::all(tx, &sent, params![addr_key, peer, answered], thread_of)?);
        }
        let received = format!(
            "SELECT thread_id FROM messages
             WHERE addr_key = ?1 AND in_reply_to = ?3 AND sender_addr_key = ?2 AND {LINKABLE_RECEIVED}"
        );
        threads.extend(super::all(tx, &received, params![addr_key, peer, own], thread_of)?);
        let sent = format!("SELECT thread_id FROM sent_messages WHERE addr_key = ?1 AND in_reply_to = ?3 AND {TO_PEER}");
        threads.extend(super::all(tx, &sent, params![addr_key, peer, own], thread_of)?);
    }
    if let Mail::Received(id) = mail {
        threads.extend(listed(tx, id, &addr_key, answers, &own)?);
    }
    threads.sort_unstable();
    threads.dedup();
    let Some((&target, others)) = threads.split_first() else { return Ok(()) };
    for other in others {
        tx.execute("UPDATE messages SET thread_id = ?1 WHERE thread_id = ?2", params![target, other])?;
        tx.execute("UPDATE sent_messages SET thread_id = ?1 WHERE thread_id = ?2", params![target, other])?;
    }
    Ok(())
}

/// The threads that received mail `id` joins through the list of a mail to several: the received mail it answers
/// whose list has its sender (B answering A's mail to us both), and the received mails that answer it from someone
/// on its list (B's answer arrived first). Its own sender's links are already followed by [`link`].
fn listed(
    tx: &Transaction<'_>,
    id: i64,
    addr_key: &Bytes32,
    answers: Option<MessageId>,
    own: &MessageId,
) -> Result<Vec<i64>> {
    type Candidate = (i64, Zeroizing<Vec<u8>>);
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Candidate> { Ok((r.get(0)?, Zeroizing::new(r.get(1)?))) };
    let Some(raw) = super::first(tx, "SELECT raw FROM messages WHERE id = ?1", [id], |r| r.get::<_, Vec<u8>>(0))? else {
        return Ok(Vec::new());
    };
    let raw = Zeroizing::new(raw);
    let mut threads = Vec::new();
    // Only addresses: a forged display name never counts.
    let senders = |raw: &[u8]| crate::mail::parser::claimed_senders(raw);
    let others = format!("addr_key = ?1 AND id <> ?2 AND {LINKABLE_RECEIVED}");
    if let Some(answered) = answers {
        let from = senders(&raw);
        let sql = format!("SELECT thread_id, raw FROM messages WHERE {others} AND sender_message_id = ?3");
        for (thread, list) in super::all(tx, &sql, params![addr_key, id, answered], map)? {
            let list = crate::mail::parser::to_addresses(&list);
            if from.len() == 1 && list.contains(&from[0]) {
                threads.push(thread);
            }
        }
    }
    let list = crate::mail::parser::to_addresses(&raw);
    let sql = format!("SELECT thread_id, raw FROM messages WHERE {others} AND in_reply_to = ?3");
    for (thread, answer) in super::all(tx, &sql, params![addr_key, id, own], map)? {
        let from = senders(&answer);
        if from.len() == 1 && list.contains(&from[0]) {
            threads.push(thread);
        }
    }
    Ok(threads)
}

#[cfg(test)]
mod tests;
