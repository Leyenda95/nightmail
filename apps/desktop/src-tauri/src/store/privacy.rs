//! The profile's privacy mode (`meta` key `privacy_mode`, absent = «Privado»; `mail::privacy`) and what a switch
//! redraws in the store: the moments of the copies waiting to go and, into «Privado», the marks set ahead. Also the
//! moments an opening draws again for the copies it does not pick ([`LocalStore::set_sent_copy_due`]), so the store
//! always holds the moment each copy really goes at.

use std::collections::BTreeMap;

use rusqlite::params;

use super::{Bytes32, LocalStore, Result};
use crate::mail::privacy::{PRIVACY_MODE_KEY, PrivacyMode};

/// How a switch redraws what waits: `copy_due` gives the new moment of copies waiting for a moment (local Unix
/// seconds; `now` is now by that clock), `mark_at` (into «Privado» only) the new moment of a mark set ahead to it (the
/// marks' clock), and `marks_now` is now by the marks' clock.
pub struct Redraw<'a> {
    pub copy_due: &'a mut dyn FnMut(i64) -> i64,
    pub now: i64,
    pub mark_at: Option<&'a mut dyn FnMut(i64) -> i64>,
    pub marks_now: i64,
}

impl LocalStore {
    /// The profile's privacy mode: «Privado» unless «Máxima privacidad» was chosen.
    pub fn privacy_mode(&self) -> Result<PrivacyMode> {
        Ok(PrivacyMode::from_meta(self.get_meta(PRIVACY_MODE_KEY)?.as_deref()))
    }

    /// Switches the profile to `mode`, in one transaction: the mode is kept, then the copies waiting for their moment
    /// draw a new one, once per mailbox (its batch keeps sharing one moment), and into «Privado» every read or delete
    /// mark set ahead of `marks_now` is pulled in. A copy waiting after a failure keeps its retry moment, unless that
    /// moment has already passed (none is left overdue). Given up: never. Nothing is sent. `false`: it already was in
    /// `mode`, nothing changed.
    pub fn switch_privacy_mode(&self, mode: PrivacyMode, redraw: Redraw<'_>) -> Result<bool> {
        let Redraw { copy_due, now, mut mark_at, marks_now } = redraw;
        self.write(|tx| {
            let sql = "SELECT value FROM meta WHERE key = ?1";
            let current = super::first(tx, sql, [PRIVACY_MODE_KEY], |r| r.get::<_, Vec<u8>>(0))?;
            if PrivacyMode::from_meta(current.as_deref()) == mode {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![PRIVACY_MODE_KEY, mode.meta_value()],
            )?;
            let sql = "SELECT c.sent_id, s.addr_key, c.due_at
                       FROM sent_copies c JOIN sent_messages s ON s.id = c.sent_id
                       WHERE c.gave_up_at IS NULL AND (c.attempts = 0 OR c.due_at <= ?1)";
            let rows = super::all(tx, sql, [now], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Bytes32>(1)?, r.get::<_, i64>(2)?))
            })?;
            // One moment per mailbox (its copies go as one batch), drawn from the soonest of its rows.
            let mut batches: BTreeMap<Bytes32, (i64, Vec<i64>)> = BTreeMap::new();
            for (sent_id, addr_key, due_at) in rows {
                let batch = batches.entry(addr_key).or_insert((due_at, Vec::new()));
                batch.0 = batch.0.min(due_at);
                batch.1.push(sent_id);
            }
            for (due_at, sent_ids) in batches.into_values() {
                let due = copy_due(due_at);
                for sent_id in sent_ids {
                    tx.execute("UPDATE sent_copies SET due_at = ?2 WHERE sent_id = ?1", params![sent_id, due])?;
                }
            }
            if let Some(mark_at) = mark_at.as_mut() {
                for table in ["copy_read_marks", "delete_marks"] {
                    let ahead = format!("SELECT addr_key, server_id, queued_at FROM {table} WHERE queued_at > ?1");
                    let marks = super::all(tx, &ahead, [marks_now], |r| {
                        Ok((r.get::<_, Bytes32>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
                    })?;
                    let set = format!("UPDATE {table} SET queued_at = ?3 WHERE addr_key = ?1 AND server_id = ?2");
                    for (addr_key, server_id, queued_at) in marks {
                        tx.execute(&set, params![addr_key, server_id, mark_at(queued_at)])?;
                    }
                }
            }
            Ok(true)
        })
    }

    /// The copy of `sent_id` goes at `due_at` instead (an opening drew it again): its failed tries stay as they are.
    pub fn set_sent_copy_due(&self, sent_id: i64, due_at: i64) -> Result<()> {
        let sql = "UPDATE sent_copies SET due_at = ?2 WHERE sent_id = ?1 AND gave_up_at IS NULL";
        self.exec(sql, params![sent_id, due_at])
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use zeroize::Zeroizing;

    use super::*;
    use crate::store::{Address, NewSentMessage, SentState, SlotKind, StoreScope};

    fn fresh() -> (TempDir, LocalStore) {
        let dir = TempDir::new().unwrap();
        let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
        let store = LocalStore::open(&dir.path().join("nightmail.db"), &[7; 32], &scope).unwrap();
        for b in [1u8, 2] {
            let address = Address {
                addr_key: [b; 32],
                kind: SlotKind::Alias,
                n: 0,
                j: u32::from(b),
                display: format!("a{b}@nightmail.local"),
                name: None,
                created_at: 100,
            };
            store.insert_address(&address).unwrap();
        }
        (dir, store)
    }

    /// A sent mail of our address `addr` whose copy waits for `due_at`.
    fn waiting_copy(store: &LocalStore, addr: u8, id: u8, due_at: i64) -> i64 {
        let sent = NewSentMessage {
            message_id: [id; 16],
            addr_key: [addr; 32],
            from_addr: format!("a{addr}@nightmail.local"),
            to_addr: "destino@nightmail.local".into(),
            subject: "asunto".into(),
            body: Zeroizing::new("cuerpo".into()),
            sent_at: 10,
            in_reply_to: None,
        };
        let sent_id = store.insert_sent(&sent).unwrap().id();
        store.set_sent_state(sent_id, SentState::Sent).unwrap();
        store.queue_sent_copy(sent_id, &[0xb0; 32], 0, due_at).unwrap();
        sent_id
    }

    fn due(store: &LocalStore, sent_id: i64) -> i64 {
        store.sent_copy(sent_id).unwrap().unwrap().due_at
    }

    fn mark_at(store: &LocalStore, table: &str, server_id: &str) -> i64 {
        let sql = format!("SELECT queued_at FROM {table} WHERE server_id = ?1");
        store.query_opt(&sql, [server_id], |r| r.get(0)).unwrap().unwrap()
    }

    #[test]
    fn a_profile_starts_private_and_keeps_the_mode_it_switches_to() {
        let (_dir, store) = fresh();
        assert_eq!(store.privacy_mode().unwrap(), PrivacyMode::Private);
        let redraw = Redraw { copy_due: &mut |due| due, now: 0, mark_at: None, marks_now: 0 };
        assert!(!store.switch_privacy_mode(PrivacyMode::Private, redraw).unwrap(), "already in it");
        let redraw = Redraw { copy_due: &mut |due| due, now: 0, mark_at: None, marks_now: 0 };
        assert!(store.switch_privacy_mode(PrivacyMode::Maximum, redraw).unwrap());
        assert_eq!(store.privacy_mode().unwrap(), PrivacyMode::Maximum);
        assert_eq!(store.get_meta(PRIVACY_MODE_KEY).unwrap().as_deref(), Some(&b"maximum"[..]));
    }

    /// Design test 11 (on today's single copies): the switch redraws the waiting moments, once per mailbox and
    /// moment, leaves a retry wait alone, and pulls the marks set ahead in when going to «Privado».
    #[test]
    fn a_switch_redraws_what_waits_and_leaves_retries_alone() {
        let (_dir, store) = fresh();
        let one = waiting_copy(&store, 1, 1, 5000);
        let batch = [waiting_copy(&store, 2, 2, 7000), waiting_copy(&store, 2, 3, 7000)];
        let retried = waiting_copy(&store, 1, 4, 9000);
        store.retry_sent_copy(retried, 9000).unwrap();
        let marks = [("copy_read_marks", "c1", 9000), ("delete_marks", "d1", 9000), ("delete_marks", "d2", 50)];
        for (table, server_id, at) in marks {
            let sql = format!("INSERT INTO {table} (addr_key, server_id, queued_at) VALUES (?1, ?2, ?3)");
            store.exec(&sql, params![[1u8; 32], server_id, at]).unwrap();
        }
        let mut draws = 0;
        let mut copy_due = |due: i64| {
            draws += 1;
            due.min(1000 + draws)
        };
        let mut pull = |at: i64| at.min(1500);
        let redraw = Redraw { copy_due: &mut copy_due, now: 100, mark_at: Some(&mut pull), marks_now: 100 };
        assert!(store.switch_privacy_mode(PrivacyMode::Maximum, redraw).unwrap());
        assert_eq!(draws, 2, "one draw per mailbox and moment");
        assert!(due(&store, one) <= 1002 && due(&store, one) > 1000);
        assert_eq!(due(&store, batch[0]), due(&store, batch[1]), "a batch keeps sharing its moment");
        assert_eq!(due(&store, retried), 9000, "a retry keeps its moment");
        assert_eq!(mark_at(&store, "copy_read_marks", "c1"), 1500, "a mark set ahead is pulled in");
        assert_eq!(mark_at(&store, "delete_marks", "d1"), 1500);
        assert_eq!(mark_at(&store, "delete_marks", "d2"), 50, "a mark not set ahead stays");
        let redraw = Redraw { copy_due: &mut |_| 1, now: 100, mark_at: None, marks_now: 100 };
        assert!(store.switch_privacy_mode(PrivacyMode::Private, redraw).unwrap());
        assert_eq!(due(&store, one), 1, "back: drawn again");
        assert_eq!(due(&store, retried), 9000, "a retry still to come keeps its moment");
        assert_eq!(mark_at(&store, "delete_marks", "d1"), 1500, "without a pull the marks keep their moment");
    }

    /// A mailbox's copies go as one batch, so a switch gives the mailbox one moment, drawn once from its
    /// soonest, even if its rows held different moments (copies queued one by one before batches).
    #[test]
    fn a_switch_draws_one_moment_per_mailbox_not_one_per_mail() {
        let (_dir, store) = fresh();
        let mails = [(1, 3000), (2, 4000), (3, 6000)].map(|(id, due_at)| waiting_copy(&store, 1, id, due_at));
        let other = waiting_copy(&store, 2, 4, 5000);
        let mut drawn_from = Vec::new();
        let mut copy_due = |due: i64| {
            drawn_from.push(due);
            due + 10
        };
        let redraw = Redraw { copy_due: &mut copy_due, now: 100, mark_at: None, marks_now: 100 };
        assert!(store.switch_privacy_mode(PrivacyMode::Maximum, redraw).unwrap());
        drawn_from.sort_unstable();
        assert_eq!(drawn_from, [3000, 5000], "one draw per mailbox, from its soonest moment");
        assert!(mails.iter().all(|&id| due(&store, id) == 3010), "the whole mailbox shares it");
        assert_eq!(due(&store, other), 5010);
        assert_eq!(store.copy_batches().unwrap().len(), 2);
    }

    /// A switch while a copy waiting after a failure is already overdue draws it again, so it does not go
    /// at once because of the switch; an opening's redraw is kept in the store.
    #[test]
    fn a_switch_redraws_a_retry_already_overdue_and_an_opening_redraw_is_stored() {
        let (_dir, store) = fresh();
        let retried = waiting_copy(&store, 1, 1, 50);
        store.retry_sent_copy(retried, 50).unwrap();
        let redraw = Redraw { copy_due: &mut |_| 5000, now: 100, mark_at: None, marks_now: 100 };
        assert!(store.switch_privacy_mode(PrivacyMode::Maximum, redraw).unwrap());
        assert_eq!(due(&store, retried), 5000, "overdue: drawn again");
        assert_eq!(store.sent_copy(retried).unwrap().unwrap().attempts, 1, "its failed tries stay");
        store.set_sent_copy_due(retried, 7000).unwrap();
        assert_eq!(due(&store, retried), 7000);
        assert_eq!(store.sent_copy(retried).unwrap().unwrap().attempts, 1);
    }
}
