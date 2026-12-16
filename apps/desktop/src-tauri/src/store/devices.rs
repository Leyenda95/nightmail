//! The profile's own channel (migration v20, `mail::devices`): this installation's state of it,
//! and what another installation of the profile did, applied here.
//!
//! What comes from another installation is applied as the server's own read marks are ([`LocalStore::take_server_read_mark`]):
//! never queued for the server again (the installation that did it tells the server itself).

use rusqlite::params;

use super::{Bytes32, LocalStore, NewSentMessage, Result, SentMessage, SentRecipient};

impl LocalStore {
    /// This installation's state of the profile's channel, as `mail::devices` keeps it.
    pub fn device_sync_state(&self) -> Result<Option<Vec<u8>>> {
        self.query_opt("SELECT state FROM device_sync WHERE id = 1", [], |r| r.get(0))
    }

    /// Keeps the state and, in the same transaction, forgets the queued events up to `taken` (now in it).
    pub fn save_device_sync(&self, state: &[u8], taken: Option<i64>) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO device_sync (id, state) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET state = excluded.state",
                [state],
            )?;
            if let Some(taken) = taken {
                tx.execute("DELETE FROM device_queue WHERE seq <= ?1", [taken])?;
            }
            Ok(())
        })
    }

    /// Queues events for the other installations, in order.
    pub fn queue_device_events(&self, events: &[zeroize::Zeroizing<Vec<u8>>]) -> Result<()> {
        self.write(|tx| {
            for event in events {
                tx.execute("INSERT INTO device_queue (event) VALUES (?1)", [event.as_slice()])?;
            }
            Ok(())
        })
    }

    /// The first `limit` queued events, with their place in the queue.
    pub fn device_queue(&self, limit: u32) -> Result<Vec<(i64, zeroize::Zeroizing<Vec<u8>>)>> {
        let sql = "SELECT seq, event FROM device_queue ORDER BY seq LIMIT ?1";
        self.query_all(sql, [limit], |r| Ok((r.get(0)?, zeroize::Zeroizing::new(r.get(1)?))))
    }

    /// The mailbox and server id of each of these received messages (those that exist): how another installation
    /// names them.
    pub fn message_keys(&self, ids: &[i64]) -> Result<Vec<(Bytes32, String)>> {
        let mut keys = Vec::with_capacity(ids.len());
        for id in ids {
            let sql = "SELECT addr_key, server_id FROM messages WHERE id = ?1";
            if let Some(key) = self.query_opt(sql, [id], |r| Ok((r.get(0)?, r.get(1)?)))? {
                keys.push(key);
            }
        }
        Ok(keys)
    }

    /// Another installation marked the message `server_id` of our mailbox `addr_key` read or unread (`is_read`) or
    /// deleted it. A read mark of ours still waiting for the server is dropped (the newer state is the other one's).
    /// `false`: no such message here (yet).
    pub fn device_mark(&self, addr_key: &Bytes32, server_id: &str, is_read: Option<bool>, deleted: bool) -> Result<bool> {
        self.write(|tx| {
            let changed = tx.execute(
                "UPDATE messages SET is_read = COALESCE(?3, is_read), deleted = CASE WHEN ?4 THEN 1 ELSE deleted END
                 WHERE addr_key = ?1 AND server_id = ?2",
                params![addr_key, server_id, is_read, deleted],
            )?;
            tx.execute(
                "DELETE FROM read_marks WHERE message_id IN
                   (SELECT id FROM messages WHERE addr_key = ?1 AND server_id = ?2)",
                params![addr_key, server_id],
            )?;
            Ok(changed > 0)
        })
    }

    /// Another installation starred or archived (or the opposite) the message `server_id` of our mailbox `addr_key`.
    /// `false`: no such message here (yet).
    pub fn device_flags(&self, addr_key: &Bytes32, server_id: &str, starred: Option<bool>, archived: Option<bool>) -> Result<bool> {
        let sql = "UPDATE messages SET starred = COALESCE(?3, starred), archived = COALESCE(?4, archived)
                   WHERE addr_key = ?1 AND server_id = ?2";
        Ok(self.run(sql, params![addr_key, server_id, starred, archived])? > 0)
    }

    /// A mail another installation sent, stored in «Sent» as a copy downloaded from the mailbox would be (`sent`, its
    /// recipients known, in its conversation). `false`: already here, deleted here, from an address abandoned (or not
    /// known) here, or out of the limits. The copy that comes later through the mailbox finds it and keeps it.
    pub fn device_sent(&self, m: &NewSentMessage, to_addr_key: Option<&Bytes32>, others: &[(String, Option<Bytes32>)]) -> Result<bool> {
        if super::sent::check_limits(m).is_err() {
            return Ok(false);
        }
        self.write(|tx| {
            let active = "SELECT 1 FROM addresses WHERE addr_key = ?1 AND abandoned_at IS NULL";
            let dead = "SELECT 1 FROM deleted_sent WHERE message_id = ?1";
            let exists = "SELECT 1 FROM sent_messages WHERE message_id = ?1";
            if super::first(tx, active, [m.addr_key], |r| r.get::<_, i64>(0))?.is_none()
                || super::first(tx, dead, [m.message_id], |r| r.get::<_, i64>(0))?.is_some()
                || super::first(tx, exists, [m.message_id], |r| r.get::<_, i64>(0))?.is_some()
            {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status,
                   to_addr_key, in_reply_to)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,'sent',?8,?9)",
                params![
                    m.message_id,
                    m.addr_key,
                    m.from_addr,
                    m.to_addr,
                    m.subject,
                    m.body.as_str(),
                    m.sent_at,
                    to_addr_key,
                    m.in_reply_to
                ],
            )?;
            let id = tx.last_insert_rowid();
            for (position, (address, key)) in (1_i64..).zip(others) {
                tx.execute(
                    "INSERT INTO sent_recipients (sent_id, position, address, addr_key, status)
                     VALUES (?1, ?2, ?3, ?4, 'sent') ON CONFLICT DO NOTHING",
                    params![id, position, address, key],
                )?;
            }
            super::threads::link(tx, super::threads::Mail::Sent(id))?;
            Ok(true)
        })
    }

    /// Another installation deleted the sent mail `message_id` of our address `addr_key`: deleted here as if the user
    /// had (`now` and `due_if_first` as for [`Self::delete_sent_with`]). Not here: only its tombstone is kept, so a copy
    /// downloaded later does not bring it back. `true` if a mail was deleted here.
    pub fn device_sent_deleted(&self, message_id: &[u8; 16], addr_key: &Bytes32, now: i64, due_if_first: i64) -> Result<bool> {
        self.write(|tx| {
            let sql = "SELECT id FROM sent_messages WHERE message_id = ?1 AND addr_key = ?2";
            match super::first(tx, sql, params![message_id, addr_key], |r| r.get::<_, i64>(0))? {
                Some(id) => super::deletions::delete_sent_in(tx, id, now, due_if_first),
                None => {
                    tx.execute(
                        "INSERT INTO deleted_sent (message_id, addr_key) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
                        params![message_id, addr_key],
                    )?;
                    Ok(false)
                }
            }
        })
    }

    /// The mails in «Sent» that went out (`sent`), dated `since` or later (Unix seconds), each with its recipients:
    /// what this installation tells the others it sent.
    pub fn sent_since(&self, since: i64, limit: u32) -> Result<Vec<(SentMessage, Vec<SentRecipient>)>> {
        let sql = concat!("SELECT id FROM sent_messages WHERE status = 'sent' AND sent_at >= ?1 AND ", visible!(), " ORDER BY id LIMIT ?2");
        let ids: Vec<i64> = self.query_all(sql, params![since, limit], |r| r.get(0))?;
        let mut found = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(message) = self.get_sent(id)? {
                found.push((message, self.sent_recipients(id)?));
            }
        }
        Ok(found)
    }
}
