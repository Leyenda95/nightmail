//! Delivery receipts of the conversations through private boxes (migration v24, `mail::channels::receipts`):
//! the mails received whose sender has not been told yet, the receipts read that still have to be checked, and what is
//! known of each mail we sent.
//!
//! What is known of a sent mail is kept by its Message-ID and recipient, apart from the mail itself: a receipt, or
//! what another installation of the profile tells, may come before the mail is in «Sent» here. Nothing here ever
//! changes the delivery state of a recipient (`store::sent`): it is shown on top of it ([`Delivery`]).

use rusqlite::{Transaction, params};
use zeroize::Zeroizing;

use super::{Bytes32, LocalStore, Result, SENT_MESSAGE_ID_LENGTH};

type MailId = [u8; SENT_MESSAGE_ID_LENGTH];

/// Rows nobody needs any more go after this long (seconds): longer than the server keeps a box.
const KEEP: i64 = 90 * 24 * 3600;

/// Receipts of one conversation waiting for the registry to answer, at most.
const UNCHECKED: u32 = 200;

/// What is known of a sent mail once the server took it for one recipient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Delivery {
    /// Nothing more: it went to a public mailbox, or before receipts existed.
    #[default]
    Unknown,
    /// It is in the private boxes the recipient reads.
    Boxed,
    /// The recipient's app confirmed that it has it stored.
    Received,
    /// Its time in the boxes is over, and the recipient, whose app sends receipts, sent none.
    Undelivered,
    /// Its time in the boxes is over and nothing can be said: the recipient's app was not known to send receipts, or
    /// one may have been missed here.
    Unconfirmed,
}

/// SQL: the [`Delivery`] of `sent_recipients r` of `sent_messages m`, with `sent_progress p` joined by
/// [`PROGRESS_JOIN`].
pub(super) const DELIVERY_COLUMN: &str = "CASE WHEN p.received_at IS NOT NULL THEN 'received'
    WHEN p.ended IS NOT NULL THEN p.ended WHEN p.boxed_at IS NOT NULL THEN 'boxed' END";
pub(super) const PROGRESS_JOIN: &str = "LEFT JOIN sent_progress p
    ON p.addr_key = m.addr_key AND p.peer_key = r.addr_key AND p.message_id = m.message_id";

impl Delivery {
    pub(super) fn from_column(code: Option<&str>) -> Self {
        match code {
            Some("boxed") => Self::Boxed,
            Some("received") => Self::Received,
            Some("undelivered") => Self::Undelivered,
            Some("unconfirmed") => Self::Unconfirmed,
            _ => Self::Unknown,
        }
    }
}

/// Everything known of a mail sent to one recipient, as a pack carries it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Progress {
    pub boxed_at: Option<i64>,
    pub expected: bool,
    pub received_at: Option<i64>,
    pub ended: Option<String>,
}

/// A mail left in a recipient's private boxes.
#[derive(Clone, PartialEq, Eq)]
pub struct Boxed {
    pub addr_key: Bytes32,
    pub peer_key: Bytes32,
    pub message_id: MailId,
    /// Unix seconds, the server's time.
    pub boxed_at: i64,
    /// The recipient's app was known to send receipts then.
    pub expected: bool,
}

opaque_debug!(Boxed { boxed_at, expected });

/// A receipt read from a conversation, not checked yet.
pub struct Unchecked {
    pub id: i64,
    pub addr_key: Bytes32,
    pub peer_key: Bytes32,
    pub block: Zeroizing<Vec<u8>>,
}

opaque_debug!(Unchecked { id });

/// A verified mail from `peer_key` has just been stored: if there is a conversation with it, it is to be told. Once per
/// mail, also if another installation told it first.
pub(super) fn owe(tx: &Transaction<'_>, addr_key: &Bytes32, peer_key: &Bytes32, message_id: &MailId, now: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO receipts_owed (addr_key, peer_key, message_id, at) SELECT ?1, ?2, ?3, ?4
         WHERE EXISTS(SELECT 1 FROM conversations WHERE addr_key = ?1 AND peer_key = ?2) ON CONFLICT DO NOTHING",
        params![addr_key, peer_key, message_id, now],
    )?;
    Ok(())
}

pub(super) fn progress(tx: &rusqlite::Connection, addr_key: &Bytes32, peer_key: &Bytes32, message_id: &MailId) -> Result<Option<Progress>> {
    let sql = "SELECT boxed_at, expected, received_at, ended FROM sent_progress
               WHERE addr_key = ?1 AND peer_key = ?2 AND message_id = ?3";
    super::first(tx, sql, params![addr_key, peer_key, message_id], |r| {
        Ok(Progress { boxed_at: r.get(0)?, expected: r.get(1)?, received_at: r.get(2)?, ended: r.get(3)? })
    })
}

/// Adds what is known from elsewhere to what is known here. Nothing known here is forgotten, and nothing is kept of a
/// mail deleted from «Sent».
pub(super) fn learn(
    tx: &Transaction<'_>,
    (addr_key, peer_key, message_id): (&Bytes32, &Bytes32, &MailId),
    p: &Progress,
    now: i64,
) -> Result<bool> {
    // From a pack of a later version: what this one does not know says nothing.
    let ended = p.ended.as_deref().filter(|ended| matches!(*ended, "undelivered" | "unconfirmed"));
    let changed = tx.execute(
        "INSERT INTO sent_progress (addr_key, peer_key, message_id, at, boxed_at, expected, received_at, ended)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 WHERE NOT EXISTS(SELECT 1 FROM deleted_sent WHERE message_id = ?3)
         ON CONFLICT DO UPDATE SET
           expected = CASE WHEN boxed_at IS NULL THEN excluded.expected ELSE expected END,
           boxed_at = COALESCE(boxed_at, excluded.boxed_at),
           received_at = COALESCE(received_at, excluded.received_at),
           ended = COALESCE(ended, excluded.ended)
         WHERE (boxed_at IS NULL AND excluded.boxed_at IS NOT NULL)
            OR (received_at IS NULL AND excluded.received_at IS NOT NULL) OR (ended IS NULL AND excluded.ended IS NOT NULL)",
        params![addr_key, peer_key, message_id, now, p.boxed_at, p.expected, p.received_at, ended],
    )?;
    Ok(changed > 0)
}

impl LocalStore {
    // ---------- What we received, for its senders ----------

    /// An installation of ours wrote to `peer_key` before: a receipt may go to it on its own, not only with a mail.
    pub fn conversation_both_ways(&self, addr_key: &Bytes32, peer_key: &Bytes32) -> Result<()> {
        let sql = "UPDATE conversations SET wrote = 1 WHERE addr_key = ?1 AND peer_key = ?2 AND wrote = 0";
        self.exec(sql, params![addr_key, peer_key])
    }

    /// The mails of `peer_key` it has not been told of, oldest first.
    pub fn receipts_owed(&self, addr_key: &Bytes32, peer_key: &Bytes32, limit: usize) -> Result<Vec<MailId>> {
        let sql = "SELECT message_id FROM receipts_owed WHERE addr_key = ?1 AND peer_key = ?2 AND given = 0
                   ORDER BY at, rowid LIMIT ?3";
        self.query_all(sql, params![addr_key, peer_key, i64::try_from(limit).unwrap_or(i64::MAX)], |r| r.get(0))
    }

    /// `peer_key` has been told of those mails, by this installation or (`rest_due` `None`) another: never again from
    /// here, also if they are not here yet. If some are left to tell, their moment is `rest_due`.
    pub fn receipts_given(
        &self,
        addr_key: &Bytes32,
        peer_key: &Bytes32,
        given: &[MailId],
        rest_due: Option<i64>,
        now: i64,
    ) -> Result<()> {
        self.write(|tx| {
            for message_id in given {
                tx.execute(
                    "INSERT INTO receipts_owed (addr_key, peer_key, message_id, at, given) VALUES (?1, ?2, ?3, ?4, 1)
                     ON CONFLICT DO UPDATE SET given = 1",
                    params![addr_key, peer_key, message_id, now],
                )?;
            }
            tx.execute(
                "UPDATE conversations SET receipt_due = CASE WHEN EXISTS(SELECT 1 FROM receipts_owed o
                   WHERE o.addr_key = ?1 AND o.peer_key = ?2 AND o.given = 0) THEN COALESCE(?3, receipt_due) END
                 WHERE addr_key = ?1 AND peer_key = ?2 AND receipt_due IS NOT NULL",
                params![addr_key, peer_key, rest_due],
            )?;
            Ok(())
        })
    }

    /// The conversations with something to tell that may be told on its own, each with its moment if it has one: those
    /// an installation of ours has written in, from an address still in use, whose correspondent gave us a channel.
    pub fn receipts_waiting(&self) -> Result<Vec<(Bytes32, Bytes32, Option<i64>)>> {
        let sql = "SELECT c.addr_key, c.peer_key, c.receipt_due FROM conversations c
                   JOIN addresses a ON a.addr_key = c.addr_key AND a.abandoned_at IS NULL
                   WHERE c.wrote = 1 AND c.peer_offer IS NOT NULL AND EXISTS(SELECT 1 FROM receipts_owed o
                     WHERE o.addr_key = c.addr_key AND o.peer_key = c.peer_key AND o.given = 0)";
        self.query_all(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    }

    /// Whether a mail from `addr_key` to `peer_key` waits to go (queued, its moment come or not).
    pub fn mail_queued_to(&self, addr_key: &Bytes32, peer_key: &Bytes32) -> Result<bool> {
        let sql = "SELECT 1 FROM sent_recipients r JOIN sent_messages s ON s.id = r.sent_id
                   WHERE s.addr_key = ?1 AND r.addr_key = ?2 AND r.status = 'queued' LIMIT 1";
        Ok(self.query_opt(sql, params![addr_key, peer_key], |r| r.get::<_, i64>(0))?.is_some())
    }

    pub fn set_receipt_due(&self, addr_key: &Bytes32, peer_key: &Bytes32, due: i64) -> Result<()> {
        let sql = "UPDATE conversations SET receipt_due = ?3 WHERE addr_key = ?1 AND peer_key = ?2";
        self.exec(sql, params![addr_key, peer_key, due])
    }

    // ---------- What we sent ----------

    /// Keeps a receipt read from the conversation until its signature can be checked. No more than [`UNCHECKED`] of one
    /// conversation: what the rest say is only not known.
    pub fn add_unchecked_receipt(&self, addr_key: &Bytes32, peer_key: &Bytes32, block: &[u8], now: i64) -> Result<()> {
        let sql = "INSERT INTO receipts_unchecked (addr_key, peer_key, block, at) SELECT ?1, ?2, ?3, ?4
                   WHERE (SELECT COUNT(*) FROM receipts_unchecked WHERE addr_key = ?1 AND peer_key = ?2) < ?5";
        self.exec(sql, params![addr_key, peer_key, block, now, UNCHECKED])
    }

    pub fn unchecked_receipts(&self) -> Result<Vec<Unchecked>> {
        let sql = "SELECT id, addr_key, peer_key, block FROM receipts_unchecked ORDER BY id";
        self.query_all(sql, [], |r| {
            Ok(Unchecked { id: r.get(0)?, addr_key: r.get(1)?, peer_key: r.get(2)?, block: Zeroizing::new(r.get(3)?) })
        })
    }

    /// Whether that correspondent's app is known to send receipts.
    pub fn peer_gives_receipts(&self, addr_key: &Bytes32, peer_key: &Bytes32) -> Result<bool> {
        let sql = "SELECT 1 FROM conversations WHERE addr_key = ?1 AND peer_key = ?2 AND peer_receipts = 1";
        Ok(self.query_opt(sql, params![addr_key, peer_key], |r| r.get::<_, i64>(0))?.is_some())
    }

    /// The receipt `unchecked` is settled: forgotten, after taking the mails it names if it is its correspondent's
    /// (`received`). Returns how many mails in «Sent» it changed. One that names a mail not here waits for it.
    pub fn settle_receipt(&self, unchecked: &Unchecked, received: Option<&[MailId]>, now: i64) -> Result<usize> {
        let (me, peer) = (&unchecked.addr_key, &unchecked.peer_key);
        self.write(|tx| {
            let mut changed = 0;
            if let Some(received) = received {
                let sql = "UPDATE conversations SET peer_receipts = 1 WHERE addr_key = ?1 AND peer_key = ?2";
                tx.execute(sql, params![me, peer])?;
                let here = "SELECT 1 FROM sent_messages WHERE message_id = ?1 AND addr_key = ?2";
                for message_id in received {
                    let known = Progress { received_at: Some(now), ..Progress::default() };
                    let news = learn(tx, (me, peer, message_id), &known, now)?;
                    let shown = super::first(tx, here, params![message_id, me], |r| r.get::<_, i64>(0))?.is_some();
                    changed += usize::from(news && shown);
                }
            }
            tx.execute("DELETE FROM receipts_unchecked WHERE id = ?1", [unchecked.id])?;
            Ok(changed)
        })
    }

    /// The server took a mail of ours for the boxes of `peer_key`'s channel, at its time `boxed_at`.
    pub fn sent_boxed(&self, addr_key: &Bytes32, peer_key: &Bytes32, message_id: &MailId, boxed_at: i64, now: i64) -> Result<Boxed> {
        let expected = self.peer_gives_receipts(addr_key, peer_key)?;
        let boxed = Boxed { addr_key: *addr_key, peer_key: *peer_key, message_id: *message_id, boxed_at, expected };
        self.learn_boxed(&boxed, now)?;
        Ok(boxed)
    }

    /// [`Self::sent_boxed`], as another installation of the profile told it. `true` if it was news.
    pub fn learn_boxed(&self, b: &Boxed, now: i64) -> Result<bool> {
        let known = Progress { boxed_at: Some(b.boxed_at), expected: b.expected, ..Progress::default() };
        self.write(|tx| learn(tx, (&b.addr_key, &b.peer_key, &b.message_id), &known, now))
    }

    /// This installation did not read that conversation for `gap` seconds before `now`, so receipts may have expired
    /// unread: nothing can be said any more of the mails left in boxes longer ago than that. Nothing if it did read it.
    pub fn receipts_missed(&self, addr_key: &Bytes32, peer_key: &Bytes32, gap: i64, now: i64) -> Result<usize> {
        self.run(
            "UPDATE sent_progress SET ended = 'unconfirmed'
             WHERE addr_key = ?1 AND peer_key = ?2 AND received_at IS NULL AND ended IS NULL AND boxed_at < ?3
               AND EXISTS(SELECT 1 FROM conversations WHERE addr_key = ?1 AND peer_key = ?2 AND read_since < ?3)",
            params![addr_key, peer_key, now.saturating_sub(gap)],
        )
    }

    /// The mails left in that correspondent's boxes before `until` (the server's time) without a receipt: undelivered
    /// if it was known to send them, unconfirmed otherwise. Only once everything it wrote has been read. Returns how
    /// many.
    pub fn end_waiting(&self, addr_key: &Bytes32, peer_key: &Bytes32, until: i64) -> Result<usize> {
        self.run(
            "UPDATE sent_progress SET ended = CASE WHEN expected THEN 'undelivered' ELSE 'unconfirmed' END
             WHERE addr_key = ?1 AND peer_key = ?2 AND received_at IS NULL AND ended IS NULL AND boxed_at < ?3
               AND NOT EXISTS(SELECT 1 FROM receipts_unchecked WHERE addr_key = ?1 AND peer_key = ?2)",
            params![addr_key, peer_key, until],
        )
    }

    /// Forgets what nobody needs any more: receipts long given (or that never could be), ones never checked, and what
    /// was said of mails that never came to be here.
    pub fn prune_receipts(&self, now: i64) -> Result<()> {
        let old = now.saturating_sub(KEEP);
        self.write(|tx| {
            tx.execute("DELETE FROM receipts_owed WHERE at < ?1", [old])?;
            tx.execute("DELETE FROM receipts_unchecked WHERE at < ?1", [old])?;
            tx.execute(
                "DELETE FROM sent_progress WHERE at < ?1 AND NOT EXISTS(SELECT 1 FROM sent_messages s
                   WHERE s.message_id = sent_progress.message_id AND s.addr_key = sent_progress.addr_key)",
                [old],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::store::{Address, NewRecipient, NewSentMessage, SentState, SlotKind, StoreScope};

    const ME: Bytes32 = [1; 32];
    const BOB: Bytes32 = [2; 32];
    const EVE: Bytes32 = [3; 32];
    const ID: MailId = [7; 16];

    fn store() -> (TempDir, LocalStore) {
        let dir = TempDir::new().unwrap();
        let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
        let store = LocalStore::open(&dir.path().join("db"), &[7; 32], &scope).unwrap();
        let me = Address {
            addr_key: ME,
            kind: SlotKind::Mailbox,
            n: 0,
            j: 0,
            display: "me@nightmail.local".into(),
            name: Some("me".into()),
            created_at: 1,
        };
        store.insert_address(&me).unwrap();
        (dir, store)
    }

    /// A mail to Bob and Eve that the server took for both.
    fn send(s: &LocalStore) -> i64 {
        let to = |address: &str, addr_key| NewRecipient { address: address.into(), addr_key, due_at: None, reply_hidden: false };
        let mail = NewSentMessage {
            message_id: ID,
            addr_key: ME,
            from_addr: "me@nightmail.local".into(),
            to_addr: "bob@nightmail.local".into(),
            subject: "s".into(),
            body: Zeroizing::new("b".into()),
            sent_at: 100,
            in_reply_to: None,
        };
        let list = [to("bob@nightmail.local", BOB), to("eve@nightmail.local", EVE)];
        let id = s.insert_sent_many(&mail, &list).unwrap().id();
        s.set_sent_state(id, SentState::Sent).unwrap();
        id
    }

    fn receipt(s: &LocalStore, peer: &Bytes32, ids: Option<&[MailId]>) -> usize {
        s.add_unchecked_receipt(&ME, peer, b"block", 100).unwrap();
        let unchecked = s.unchecked_receipts().unwrap().remove(0);
        let changed = s.settle_receipt(&unchecked, ids, 100).unwrap();
        assert!(s.unchecked_receipts().unwrap().is_empty());
        changed
    }

    #[test]
    fn receipts_waiting_to_be_checked_do_not_pile_up() {
        let (_dir, s) = store();
        (0..500).for_each(|_| s.add_unchecked_receipt(&ME, &BOB, b"block", 1).unwrap());
        s.add_unchecked_receipt(&ME, &EVE, b"block", 1).unwrap();
        let count: u32 = s.conn().query_row("SELECT COUNT(*) FROM receipts_unchecked", [], |r| r.get(0)).unwrap();
        assert_eq!(count, UNCHECKED + 1);
    }

    #[test]
    fn each_recipient_has_its_own_and_mail_from_before_claims_nothing() {
        let (_d, s) = store();
        let id = send(&s);
        s.conversation_open(&ME, &BOB, 1).unwrap();
        s.conversation_open(&ME, &EVE, 1).unwrap();
        let shown = |s: &LocalStore| s.sent_recipients(id).unwrap().into_iter().map(|r| r.delivery).collect::<Vec<_>>();
        // Sent before receipts existed, or to a public mailbox: no wait to end, however long ago.
        assert_eq!(s.end_waiting(&ME, &BOB, i64::MAX).unwrap() + s.receipts_missed(&ME, &BOB, 1, i64::MAX).unwrap(), 0);
        assert_eq!(shown(&s), [Delivery::Unknown; 2]);
        // Bob's app sends receipts when the mail goes; Eve's not yet, though it does later.
        assert_eq!(receipt(&s, &BOB, Some(&[])), 0);
        assert!(s.sent_boxed(&ME, &BOB, &ID, 100, 100).unwrap().expected);
        assert!(!s.sent_boxed(&ME, &EVE, &ID, 100, 100).unwrap().expected);
        receipt(&s, &EVE, Some(&[]));
        assert_eq!(shown(&s), [Delivery::Boxed; 2]);
        assert_eq!(s.end_waiting(&ME, &BOB, 100).unwrap(), 0, "not yet");
        // A receipt still to be checked may be the one awaited.
        s.add_unchecked_receipt(&ME, &BOB, b"block", 100).unwrap();
        assert_eq!(s.end_waiting(&ME, &BOB, 101).unwrap(), 0);
        s.settle_receipt(&s.unchecked_receipts().unwrap()[0], None, 100).unwrap();
        assert_eq!(s.end_waiting(&ME, &BOB, 101).unwrap() + s.end_waiting(&ME, &EVE, 101).unwrap(), 2);
        assert_eq!(shown(&s), [Delivery::Undelivered, Delivery::Unconfirmed]);
        // Late, twice, and one that names a mail that is not here.
        assert_eq!(receipt(&s, &BOB, Some(&[ID, [8; 16]])), 1);
        assert_eq!(receipt(&s, &BOB, Some(&[ID])), 0);
        assert_eq!(shown(&s), [Delivery::Received, Delivery::Unconfirmed]);
    }

    #[test]
    fn what_comes_before_the_mail_waits_for_it_and_goes_with_it() {
        let (_d, s) = store();
        s.conversation_open(&ME, &BOB, 1).unwrap();
        assert_eq!(receipt(&s, &BOB, Some(&[ID])), 0, "nothing to show yet");
        let id = send(&s);
        assert_eq!(s.sent_recipients(id).unwrap()[0].delivery, Delivery::Received);
        s.delete_sent_with(id, 200, 200).unwrap();
        let left = |s: &LocalStore| progress(&s.conn(), &ME, &BOB, &ID).unwrap();
        assert!(left(&s).is_none());
        receipt(&s, &BOB, Some(&[ID]));
        assert!(left(&s).is_none(), "deleted: nothing is kept of it");
        // One for a mail that never came to be here goes in the end.
        receipt(&s, &BOB, Some(&[[8; 16]]));
        s.prune_receipts(100 + KEEP).unwrap();
        assert!(progress(&s.conn(), &ME, &BOB, &[8; 16]).unwrap().is_some());
        s.prune_receipts(101 + KEEP).unwrap();
        assert!(progress(&s.conn(), &ME, &BOB, &[8; 16]).unwrap().is_none());
    }

    /// A receipt waits for the next mail rather than spend a stamp. What a mail had no room for keeps the
    /// moment drawn for it; and a mail waiting for its turn is seen, so the receipt rides it.
    #[test]
    fn what_a_mail_had_no_room_for_keeps_its_moment_and_a_mail_waiting_is_seen() {
        let (_d, s) = store();
        s.conversation_open(&ME, &BOB, 1).unwrap();
        s.write(|tx| [[1; 16], [2; 16], [3; 16]].iter().try_for_each(|id| owe(tx, &ME, &BOB, id, 5))).unwrap();
        s.set_receipt_due(&ME, &BOB, 4 * 86_400).unwrap();
        let due = |s: &LocalStore| -> Option<i64> {
            s.query_opt("SELECT receipt_due FROM conversations WHERE addr_key = ?1 AND peer_key = ?2", params![ME, BOB], |r| r.get(0))
                .unwrap()
                .flatten()
        };
        // A mail took two of them: the third keeps the moment it had, days away, instead of one minutes away.
        s.receipts_given(&ME, &BOB, &[[1; 16], [2; 16]], None, 10).unwrap();
        assert_eq!((s.receipts_owed(&ME, &BOB, 10).unwrap(), due(&s)), (vec![[3; 16]], Some(4 * 86_400)));
        // The last one given: nothing left to tell, no moment.
        s.receipts_given(&ME, &BOB, &[[3; 16]], None, 11).unwrap();
        assert_eq!(due(&s), None);

        // A mail to Bob waiting for its turn, then gone out: only while it waits.
        assert!(!s.mail_queued_to(&ME, &BOB).unwrap());
        let id = send(&s);
        assert!(!s.mail_queued_to(&ME, &BOB).unwrap(), "sent");
        s.conn().execute("UPDATE sent_recipients SET status = 'queued', failure = NULL WHERE sent_id = ?1 AND position = 0", [id]).unwrap();
        assert!(s.mail_queued_to(&ME, &BOB).unwrap());
        assert!(!s.mail_queued_to(&ME, &EVE).unwrap() && !s.mail_queued_to(&BOB, &ME).unwrap(), "only that conversation");
    }
}
