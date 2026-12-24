//! The profile's own channel (migrations v20, v32 and v34, `mail::devices`): this installation's state of it,
//! and what another installation of the profile did, applied here.
//!
//! What comes from another installation is applied as the server's own read marks are ([`LocalStore::take_server_read_mark`]):
//! never queued for the server again (the installation that did it tells the server itself).

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, params};

use super::{Bytes32, LocalStore, NewSentMessage, Result, SentMessage, SentRecipient};
use crate::sds::{self, Hint, SenderId};

/// This installation's state of the profile's channel (migration v32, one table per piece): SDS's own
/// ([`sds::Saved`]), where it reads each day, the other installations it knows and what it told them. The marks taken
/// for each mail are not in it: they are asked and kept one by one ([`LocalStore::device_mark_newer`]).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DeviceState {
    pub sds: sds::Saved,
    /// This installation's bono lane (0: none chosen yet).
    pub lane: u8,
    /// Sent mails dated from here on are told to the others.
    pub sent_since: i64,
    pub hello_at: i64,
    /// When this installation last wrote something the server took.
    pub wrote_at: i64,
    /// The other installations.
    pub peers: Vec<(SenderId, DevicePeer)>,
    /// Installations that went silent or were taken off the list, and until when (the mail server's clock) each
    /// still counts as one that may come back.
    pub ghosts: Vec<(SenderId, i64)>,
    /// Installations signed out, and when plus [`crate::mail::devices`]'s old term (kept, no longer read): what
    /// they write is never taken again.
    pub signed_off: Vec<(SenderId, i64)>,
    pub days: Vec<DeviceDay>,
    /// Sent mails told to the others (or by them), oldest first.
    pub announced: Vec<[u8; 16]>,
}

/// Another installation, as this one knows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DevicePeer {
    pub lane: u8,
    pub last_seen: i64,
    /// Empty until it says it.
    pub name: String,
}

/// A day of the channel: the next box to read in it and, as the news of the boxes told it, the mail server's time at
/// which it had nothing left to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceDay {
    pub day: u32,
    pub next: u32,
    pub clean: Option<u64>,
}

/// [`DeviceState`]'s lane, last write and other installations, and how many may come back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceOverview {
    pub lane: u8,
    pub wrote_at: i64,
    pub peers: Vec<(SenderId, DevicePeer)>,
    pub ghosts: usize,
}

/// Which mark of a mail ([`LocalStore::device_mark_newer`]): each one goes by its own clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    /// Read or unread, or deleted.
    Read = 0,
    Starred = 1,
    Archived = 2,
}

/// An acknowledgement of one of our messages in `device_acks`: message, participant, surely, filter hits.
type Ack = ([u8; 16], SenderId, bool, u8);

/// SDS's clocks are `u64`, SQLite's integers `i64`: a Lamport clock is milliseconds, far from either end.
fn to_sql(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn from_sql(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn hint(day: Option<u32>, index: Option<u32>) -> Option<Hint> {
    Some(Hint { day: day?, index: index? })
}

fn split(hint: Option<Hint>) -> (Option<u32>, Option<u32>) {
    (hint.map(|h| h.day), hint.map(|h| h.index))
}

fn peers(conn: &Connection) -> Result<Vec<(SenderId, DevicePeer)>> {
    let sql = "SELECT id, lane, last_seen, name FROM device_peers ORDER BY rowid";
    super::all(conn, sql, [], |r| Ok((r.get(0)?, DevicePeer { lane: r.get(1)?, last_seen: r.get(2)?, name: r.get(3)? })))
}

/// What changed from `old` to `new`, rows keyed by `key`: the keys gone, and the rows new or different (in `new`'s
/// order, so a table read by `rowid` keeps it).
fn changes<'a, R: PartialEq, K: Ord>(old: &'a [R], new: &'a [R], key: impl Fn(&R) -> K) -> (Vec<K>, Vec<&'a R>) {
    let before: BTreeMap<K, &R> = old.iter().map(|row| (key(row), row)).collect();
    let after: BTreeSet<K> = new.iter().map(&key).collect();
    let changed = new.iter().filter(|row| before.get(&key(row)).is_none_or(|was| *was != *row)).collect();
    let gone = before.into_keys().filter(|k| !after.contains(k)).collect();
    (gone, changed)
}

/// Writes what changed of the state ([`LocalStore::save_device_state`]).
fn save_state(tx: &Connection, old: Option<&DeviceState>, new: &DeviceState) -> Result<()> {
    let head = |s: &DeviceState| {
        (*s.sds.key, s.sds.lamport, s.sds.owes_ack, s.lane, s.sent_since, s.hello_at, s.wrote_at)
    };
    if old.is_none_or(|old| head(old) != head(new)) {
        tx.execute(
            "INSERT INTO device_sync (id, sign_key, lamport, owes_ack, lane, sent_since, hello_at, wrote_at)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET sign_key = excluded.sign_key, lamport = excluded.lamport,
               owes_ack = excluded.owes_ack, lane = excluded.lane, sent_since = excluded.sent_since,
               hello_at = excluded.hello_at, wrote_at = excluded.wrote_at",
            params![
                new.sds.key.as_slice(),
                to_sql(new.sds.lamport),
                new.sds.owes_ack,
                new.lane,
                new.sent_since,
                new.hello_at,
                new.wrote_at
            ],
        )?;
    }
    let empty = DeviceState::default();
    let old = old.unwrap_or(&empty);
    let delete = |table: &str, column: &str, keys: &[[u8; 16]]| -> Result<()> {
        let sql = format!("DELETE FROM {table} WHERE {column} = ?1");
        for key in keys {
            tx.execute(&sql, [key])?;
        }
        Ok(())
    };

    let (gone, changed) = changes(&old.sds.log, &new.sds.log, |e| e.id);
    delete("device_log", "id", &gone)?;
    for e in changed {
        let (day, index) = split(e.hint);
        tx.execute(
            "INSERT INTO device_log (id, sender, lamport, day, idx, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET sender = excluded.sender, lamport = excluded.lamport, day = excluded.day,
               idx = excluded.idx, at = excluded.at",
            params![e.id, e.sender, to_sql(e.lamport), day, index, e.at],
        )?;
    }

    let (gone, changed) = changes(&old.sds.pending, &new.sds.pending, |p| p.id);
    delete("device_pending", "id", &gone)?;
    for p in changed {
        let (day, index) = split(p.hint);
        tx.execute(
            "INSERT INTO device_pending (id, message, first_seen, day, idx) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET message = excluded.message, first_seen = excluded.first_seen,
               day = excluded.day, idx = excluded.idx",
            params![p.id, p.bytes.as_slice(), p.first_seen, day, index],
        )?;
    }

    // The acknowledgements first, then their messages (gone with theirs anyway, `ON DELETE CASCADE`).
    let acks = |state: &DeviceState| -> Vec<Ack> {
        let mut rows: Vec<Ack> = Vec::new();
        for out in &state.sds.outgoing {
            for peer in &out.acked_by {
                rows.push((out.id, *peer, true, 0));
            }
            for (peer, hits) in &out.bloom_hits {
                match rows.iter_mut().find(|(id, p, _, _)| *id == out.id && p == peer) {
                    Some(row) => row.3 = *hits,
                    None => rows.push((out.id, *peer, false, *hits)),
                }
            }
        }
        rows
    };
    let (old_acks, new_acks) = (acks(old), acks(new));
    let (gone_acks, changed_acks) = changes(&old_acks, &new_acks, |a| (a.0, a.1));
    for (id, peer) in gone_acks {
        tx.execute("DELETE FROM device_acks WHERE id = ?1 AND peer = ?2", params![id, peer])?;
    }
    let (gone, changed) = changes(&old.sds.outgoing, &new.sds.outgoing, |o| o.id);
    delete("device_outgoing", "id", &gone)?;
    for o in changed {
        tx.execute(
            "INSERT INTO device_outgoing (id, message, created_at, published_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET message = excluded.message, created_at = excluded.created_at,
               published_at = excluded.published_at",
            params![o.id, o.bytes.as_slice(), o.created_at, o.published_at],
        )?;
    }
    for (id, peer, acked, hits) in changed_acks {
        tx.execute(
            "INSERT INTO device_acks (id, peer, acked, hits) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id, peer) DO UPDATE SET acked = excluded.acked, hits = excluded.hits",
            params![id, peer, acked, hits],
        )?;
    }

    let (gone, changed) = changes(&old.sds.peers, &new.sds.peers, |p| p.id);
    delete("device_heard", "id", &gone)?;
    for p in changed {
        tx.execute(
            "INSERT INTO device_heard (id, last_seen) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET last_seen = excluded.last_seen",
            params![p.id, p.last_seen],
        )?;
    }

    let (gone, changed) = changes(&old.peers, &new.peers, |p| p.0);
    delete("device_peers", "id", &gone)?;
    for (id, p) in changed {
        tx.execute(
            "INSERT INTO device_peers (id, lane, last_seen, name) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET lane = excluded.lane, last_seen = excluded.last_seen, name = excluded.name",
            params![id, p.lane, p.last_seen, p.name],
        )?;
    }

    let (gone, changed) = changes(&old.ghosts, &new.ghosts, |g| g.0);
    delete("device_ghosts", "id", &gone)?;
    for (id, until) in changed {
        tx.execute(
            "INSERT INTO device_ghosts (id, until) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET until = excluded.until",
            params![id, until],
        )?;
    }

    let (gone, changed) = changes(&old.signed_off, &new.signed_off, |g| g.0);
    delete("device_signed_out", "id", &gone)?;
    for (id, until) in changed {
        tx.execute(
            "INSERT INTO device_signed_out (id, until) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET until = excluded.until",
            params![id, until],
        )?;
    }

    let (gone, changed) = changes(&old.days, &new.days, |d| d.day);
    for day in gone {
        tx.execute("DELETE FROM device_days WHERE day = ?1", [day])?;
    }
    for d in changed {
        tx.execute(
            "INSERT INTO device_days (day, next, clean) VALUES (?1, ?2, ?3)
             ON CONFLICT(day) DO UPDATE SET next = excluded.next, clean = excluded.clean",
            params![d.day, d.next, d.clean.map(to_sql)],
        )?;
    }

    let (gone, changed) = changes(&old.announced, &new.announced, |a| *a);
    delete("device_announced", "message_id", &gone)?;
    for id in changed {
        tx.execute("INSERT INTO device_announced (message_id) VALUES (?1) ON CONFLICT DO NOTHING", [id])?;
    }
    Ok(())
}

/// A mark of another installation for a mail not here yet ([`LocalStore::device_wait`]): what to change, each field
/// only if given.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WaitingMark {
    pub is_read: Option<bool>,
    pub deleted: bool,
    pub starred: Option<bool>,
    pub archived: Option<bool>,
}

/// The mark kept for the mail `server_id` of `addr_key`, forgotten here: the caller applies it. A database from
/// before v30 has none (only tests write to one).
pub(super) fn take_waiting(conn: &rusqlite::Connection, addr_key: &Bytes32, server_id: &str) -> Result<Option<WaitingMark>> {
    let sql = "SELECT is_read, deleted, starred, archived FROM device_waiting WHERE addr_key = ?1 AND server_id = ?2";
    let found = conn.query_row(sql, params![addr_key, server_id], |r| {
        Ok(WaitingMark { is_read: r.get(0)?, deleted: r.get(1)?, starred: r.get(2)?, archived: r.get(3)? })
    });
    let mark = match found {
        Ok(mark) => Some(mark),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(rusqlite::Error::SqliteFailure(_, Some(text))) if text.contains("no such table") => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if mark.is_some() {
        conn.execute("DELETE FROM device_waiting WHERE addr_key = ?1 AND server_id = ?2", params![addr_key, server_id])?;
    }
    Ok(mark)
}

/// Applies a kept mark to the message `id` just stored (or found), as [`LocalStore::device_mark`] and
/// [`LocalStore::device_flags`] do: nothing of it is queued for the server.
pub(super) fn apply_waiting(conn: &rusqlite::Connection, id: i64, mark: &WaitingMark) -> Result<()> {
    conn.execute(
        "UPDATE messages SET is_read = COALESCE(?2, is_read), deleted = CASE WHEN ?3 THEN 1 ELSE deleted END,
           starred = COALESCE(?4, starred), archived = COALESCE(?5, archived) WHERE id = ?1",
        params![id, mark.is_read, mark.deleted, mark.starred, mark.archived],
    )?;
    conn.execute("DELETE FROM read_marks WHERE message_id = ?1", [id])?;
    Ok(())
}

impl LocalStore {
    /// This installation's state of the profile's channel, as `mail::devices` keeps it; `None` before the first round.
    /// Read in one go, under one lock.
    pub fn device_state(&self) -> Result<Option<DeviceState>> {
        let conn = self.conn();
        let head = "SELECT sign_key, lamport, owes_ack, lane, sent_since, hello_at, wrote_at FROM device_sync WHERE id = 1";
        let Some(mut state) = super::first(&conn, head, [], |r| {
            Ok(DeviceState {
                sds: sds::Saved {
                    key: zeroize::Zeroizing::new(r.get(0)?),
                    lamport: from_sql(r.get(1)?),
                    owes_ack: r.get(2)?,
                    log: Vec::new(),
                    pending: Vec::new(),
                    outgoing: Vec::new(),
                    peers: Vec::new(),
                },
                lane: r.get(3)?,
                sent_since: r.get(4)?,
                hello_at: r.get(5)?,
                wrote_at: r.get(6)?,
                peers: Vec::new(),
                ghosts: Vec::new(),
                signed_off: Vec::new(),
                days: Vec::new(),
                announced: Vec::new(),
            })
        })?
        else {
            return Ok(None);
        };
        let sql = "SELECT id, sender, lamport, day, idx, at FROM device_log ORDER BY rowid";
        state.sds.log = super::all(&conn, sql, [], |r| {
            Ok(sds::LogEntry {
                id: r.get(0)?,
                sender: r.get(1)?,
                lamport: from_sql(r.get(2)?),
                hint: hint(r.get(3)?, r.get(4)?),
                at: r.get(5)?,
            })
        })?;
        let sql = "SELECT id, message, first_seen, day, idx FROM device_pending ORDER BY rowid";
        state.sds.pending = super::all(&conn, sql, [], |r| {
            Ok(sds::Pending {
                id: r.get(0)?,
                bytes: zeroize::Zeroizing::new(r.get(1)?),
                first_seen: r.get(2)?,
                hint: hint(r.get(3)?, r.get(4)?),
            })
        })?;
        let sql = "SELECT id, message, created_at, published_at FROM device_outgoing ORDER BY rowid";
        state.sds.outgoing = super::all(&conn, sql, [], |r| {
            Ok(sds::Outgoing {
                id: r.get(0)?,
                bytes: zeroize::Zeroizing::new(r.get(1)?),
                created_at: r.get(2)?,
                published_at: r.get(3)?,
                acked_by: Vec::new(),
                bloom_hits: Vec::new(),
            })
        })?;
        let sql = "SELECT id, peer, acked, hits FROM device_acks ORDER BY rowid";
        let acks: Vec<Ack> = super::all(&conn, sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for (id, peer, acked, hits) in acks {
            let Some(out) = state.sds.outgoing.iter_mut().find(|o| o.id == id) else { continue };
            if acked {
                out.acked_by.push(peer);
            }
            if hits > 0 {
                out.bloom_hits.push((peer, hits));
            }
        }
        let sql = "SELECT id, last_seen FROM device_heard ORDER BY rowid";
        state.sds.peers = super::all(&conn, sql, [], |r| Ok(sds::Peer { id: r.get(0)?, last_seen: r.get(1)? }))?;
        state.peers = peers(&conn)?;
        state.ghosts = super::all(&conn, "SELECT id, until FROM device_ghosts ORDER BY rowid", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let sql = "SELECT id, until FROM device_signed_out ORDER BY rowid";
        state.signed_off = super::all(&conn, sql, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let sql = "SELECT day, next, clean FROM device_days ORDER BY day";
        state.days = super::all(&conn, sql, [], |r| {
            Ok(DeviceDay { day: r.get(0)?, next: r.get(1)?, clean: r.get::<_, Option<i64>>(2)?.map(from_sql) })
        })?;
        state.announced = super::all(&conn, "SELECT message_id FROM device_announced ORDER BY rowid", [], |r| r.get(0))?;
        Ok(Some(state))
    }

    /// What the rest of the app asks of the channel's state, without reading it all ([`DeviceOverview`]).
    pub fn device_overview(&self) -> Result<DeviceOverview> {
        let conn = self.conn();
        let head = super::first(&conn, "SELECT lane, wrote_at FROM device_sync WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let (lane, wrote_at) = head.unwrap_or((0, 0));
        let ghosts: i64 = super::first(&conn, "SELECT COUNT(*) FROM device_ghosts", [], |r| r.get(0))?.unwrap_or(0);
        Ok(DeviceOverview { lane, wrote_at, peers: peers(&conn)?, ghosts: usize::try_from(ghosts).unwrap_or(0) })
    }

    /// Keeps the state: only what changed since `old` (as loaded; `None`: nothing kept yet) is written. In the same
    /// transaction, forgets the queued events up to `taken` (now in it) and the marks taken before `marks_before`.
    pub fn save_device_state(
        &self,
        old: Option<&DeviceState>,
        new: &DeviceState,
        taken: Option<i64>,
        marks_before: Option<i64>,
    ) -> Result<()> {
        self.write(|tx| {
            save_state(tx, old, new)?;
            if let Some(taken) = taken {
                tx.execute("DELETE FROM device_queue WHERE seq <= ?1", [taken])?;
            }
            if let Some(before) = marks_before {
                tx.execute("DELETE FROM device_marks WHERE at <= ?1", [before])?;
            }
            Ok(())
        })
    }

    /// Takes a mark of another installation for the mail `server_id` of our mailbox `addr_key` ([`MarkKind`]) if it is
    /// not older than the last one taken: `(lamport, sender)`, compared in that order. `true`: taken.
    pub fn device_mark_newer(
        &self,
        addr_key: &Bytes32,
        server_id: &str,
        kind: MarkKind,
        (lamport, sender): (u64, &SenderId),
        at: i64,
    ) -> Result<bool> {
        let sql = "INSERT INTO device_marks (addr_key, server_id, kind, lamport, sender, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                   ON CONFLICT(addr_key, server_id, kind) DO UPDATE SET lamport = excluded.lamport,
                     sender = excluded.sender, at = excluded.at
                   WHERE (excluded.lamport, excluded.sender) >= (device_marks.lamport, device_marks.sender)";
        Ok(self.run(sql, params![addr_key, server_id, kind as u8, to_sql(lamport), sender, at])? > 0)
    }

    /// Our own marks, in a message about to be created with `lamport`: an older one from another installation does
    /// not undo them.
    pub fn device_marks_own(&self, marks: &[(Bytes32, String, MarkKind)], (lamport, me): (u64, &SenderId), at: i64) -> Result<()> {
        self.write(|tx| {
            for (addr_key, server_id, kind) in marks {
                tx.execute(
                    "INSERT INTO device_marks (addr_key, server_id, kind, lamport, sender, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(addr_key, server_id, kind) DO UPDATE SET lamport = excluded.lamport,
                       sender = excluded.sender, at = excluded.at",
                    params![addr_key, server_id, *kind as u8, to_sql(lamport), me, at],
                )?;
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

    /// Keeps a mark of another installation for the message `server_id` of our mailbox `addr_key`, not here yet: it is
    /// applied the moment that mail is stored ([`take_waiting`]), or by [`Self::device_waiting_retry`]. Each field
    /// given replaces the one kept; a deletion stays.
    pub fn device_wait(&self, addr_key: &Bytes32, server_id: &str, mark: WaitingMark, at: i64) -> Result<()> {
        self.exec(
            "INSERT INTO device_waiting (addr_key, server_id, is_read, deleted, starred, archived, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(addr_key, server_id) DO UPDATE SET is_read = COALESCE(excluded.is_read, is_read),
               deleted = MAX(deleted, excluded.deleted), starred = COALESCE(excluded.starred, starred),
               archived = COALESCE(excluded.archived, archived), at = excluded.at",
            params![addr_key, server_id, mark.is_read, mark.deleted, mark.starred, mark.archived, at],
        )
    }

    /// Applies the kept marks whose mail is here by now (stored by a way that did not take them) and forgets those
    /// kept since before `forget_before`. Returns how many were applied.
    pub fn device_waiting_retry(&self, forget_before: i64) -> Result<usize> {
        self.write(|tx| {
            tx.execute("DELETE FROM device_waiting WHERE at < ?1", [forget_before])?;
            let sql = "SELECT w.addr_key, w.server_id, m.id FROM device_waiting w
                       JOIN messages m ON m.addr_key = w.addr_key AND m.server_id = w.server_id";
            let found: Vec<(Bytes32, String, i64)> = super::all(tx, sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            for (addr_key, server_id, id) in &found {
                if let Some(mark) = take_waiting(tx, addr_key, server_id)? {
                    apply_waiting(tx, *id, &mark)?;
                }
            }
            Ok(found.len())
        })
    }

    /// How many marks are kept for mail not here yet (tests).
    #[cfg(test)]
    pub fn device_waiting_count(&self) -> Result<usize> {
        let count: i64 = self.query_opt("SELECT COUNT(*) FROM device_waiting", [], |r| r.get(0))?.unwrap_or(0);
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Whether the message `server_id` of our mailbox `addr_key` is here, unread and not deleted: what counts as new
    /// mail when it has just been stored (`mail::sync`, `SyncReport::fresh`).
    pub fn message_unread(&self, addr_key: &Bytes32, server_id: &str) -> Result<bool> {
        let sql = "SELECT 1 FROM messages WHERE addr_key = ?1 AND server_id = ?2 AND is_read = 0 AND deleted = 0";
        Ok(self.query_opt(sql, params![addr_key, server_id], |r| r.get::<_, i64>(0))?.is_some())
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

#[cfg(test)]
mod tests;
