//! Parcels of long mail (migration v27; the format is `crate::parcel`, what the app does
//! with it `mail::send::parcels` and `mail::channels::parcels`).
//!
//! - **Going out** (`parcel_out`): one row per recipient of a sent mail whose parcel is going up: the seed of its
//!   ticket, the digest of what it carries and which pieces the server has. It is what lets an upload cut half way (the
//!   network, the app closed or locked) go on where it was, with the same names. The row goes when the ticket is
//!   delivered. One whose mail was deleted, or that was begun again, is `abandoned`: its pieces are erased from the
//!   server and then it is forgotten.
//! - **Coming in** (`parcel_in`): one row per ticket read from a conversation, with the boxes of that ticket and the
//!   secret that collects each, and (`parcel_piece`) the pieces already downloaded and opened, so a download goes on
//!   where it was too. `state`: `0` its pieces are still wanted, `1` the mail it carried was handed on, `2` its pieces
//!   are gone from the server.
//! - **Copies of long sent mail** (migration v31): a batch of sent copies to our own address carries, for a
//!   long mail, a parcel's ticket instead of the mail. Its row in `parcel_in` names the copy envelope (`copy_of`, its
//!   server id) and stands in our own conversation (`peer_key` is our address); `first_box` is the envelope's unit
//!   (16 bytes) and the mail's Message-ID. The installation that sent it notes it already handed on: nothing to
//!   fetch. Once the envelope has left the server (`state` `3`), its pieces are erased and the row forgotten.

use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use super::{Bytes32, LocalStore, Result};

/// A row of a ticket is forgotten after this long: the server's own time for its pieces is over by then.
const KEEP: i64 = 75 * 24 * 3600;

const WANTED: i64 = 0;
const HANDED_ON: i64 = 1;
const LOST: i64 = 2;
const TO_ERASE: i64 = 3;

/// A parcel going up.
pub struct ParcelOut {
    pub id: i64,
    pub seed: Zeroizing<[u8; 32]>,
    pub length: usize,
    /// SHA-256 of what it carries.
    pub digest: [u8; 32],
    /// One byte per piece: `1` once the server has it.
    pub done: Vec<u8>,
    pub begun_at: i64,
}

/// A ticket read, whose pieces are wanted.
pub struct ParcelIn {
    pub id: i64,
    pub addr_key: Bytes32,
    pub peer_key: Bytes32,
    pub first_box: Bytes32,
    /// `crate::parcel::Ticket::to_bytes`.
    pub ticket: Zeroizing<Vec<u8>>,
    /// The boxes of the ticket (id and collect secret of each); empty if they were not being noted.
    pub run: Zeroizing<Vec<u8>>,
    /// The mail server's time when the ticket was read, if it was known.
    pub server_at: Option<i64>,
    pub tries: u32,
    /// The pieces kept.
    pub have: Vec<u32>,
    /// The server id of the copy envelope whose batch holds this ticket, for the copy of a long sent mail.
    pub copy_of: Option<String>,
}

impl ParcelIn {
    /// The Message-ID of the copy it carries ([`ParcelIn::copy_of`]).
    pub fn copy_message_id(&self) -> Option<[u8; 16]> {
        self.copy_of.as_ref()?;
        self.first_box[16..].try_into().ok()
    }
}

fn parcel_out(r: &rusqlite::Row<'_>) -> rusqlite::Result<ParcelOut> {
    let length: i64 = r.get(2)?;
    Ok(ParcelOut {
        id: r.get(0)?,
        seed: Zeroizing::new(r.get(1)?),
        length: usize::try_from(length).unwrap_or(0),
        digest: r.get(3)?,
        done: r.get(4)?,
        begun_at: r.get(5)?,
    })
}

const OUT_COLUMNS: &str = "id, seed, length, digest, done, begun_at";

impl LocalStore {
    // ---------- Going out ----------

    /// The parcel going up for recipient `position` of the sent mail `sent_id`, if one was begun.
    pub fn parcel_out(&self, sent_id: i64, position: u8) -> Result<Option<ParcelOut>> {
        let sql = format!("SELECT {OUT_COLUMNS} FROM parcel_out WHERE sent_id = ?1 AND position = ?2 AND abandoned = 0");
        self.query_opt(&sql, params![sent_id, position], parcel_out)
    }

    /// A parcel of `pieces` pieces begins for that recipient; one begun before is abandoned.
    pub fn parcel_out_begin(
        &self,
        (sent_id, position): (i64, u8),
        seed: &[u8; 32],
        length: usize,
        digest: &[u8; 32],
        pieces: u32,
        now: i64,
    ) -> Result<i64> {
        self.write(|tx| {
            abandon(tx, sent_id, position)?;
            tx.execute(
                "INSERT INTO parcel_out (sent_id, position, seed, length, digest, done, begun_at) VALUES (?1, ?2, ?3, ?4, ?5, zeroblob(?6), ?7)",
                params![sent_id, position, seed, i64::try_from(length).unwrap_or(i64::MAX), digest, pieces, now],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }

    /// The server has piece `index` of that parcel.
    pub fn parcel_out_done(&self, id: i64, index: u32) -> Result<()> {
        self.write(|tx| {
            let done: Option<Vec<u8>> = tx.query_row("SELECT done FROM parcel_out WHERE id = ?1", [id], |r| r.get(0)).optional()?;
            let Some(mut done) = done else { return Ok(()) };
            if let Some(piece) = done.get_mut(index as usize) {
                *piece = 1;
                tx.execute("UPDATE parcel_out SET done = ?2 WHERE id = ?1", params![id, done])?;
            }
            Ok(())
        })
    }

    /// Its ticket was delivered: nothing more to remember of it.
    pub fn parcel_out_finish(&self, id: i64) -> Result<()> {
        self.exec("DELETE FROM parcel_out WHERE id = ?1", [id])
    }

    /// The parcel going up for that recipient will not go on: what the server has of it is to be erased.
    pub fn parcel_out_abandon(&self, sent_id: i64, position: u8) -> Result<()> {
        self.write(|tx| abandon(tx, sent_id, position))
    }

    /// Up to `limit` abandoned parcels with pieces on the server.
    pub fn parcels_abandoned(&self, limit: u32) -> Result<Vec<ParcelOut>> {
        let sql = format!("SELECT {OUT_COLUMNS} FROM parcel_out WHERE abandoned = 1 ORDER BY id LIMIT ?1");
        self.query_all(&sql, [limit], parcel_out)
    }

    /// Tests: how many parcels are going up, and how many wait to be erased.
    #[cfg(test)]
    pub fn parcel_out_counts(&self) -> Result<(i64, i64)> {
        let count = |abandoned: i64| -> Result<i64> {
            Ok(self.query_opt("SELECT count(*) FROM parcel_out WHERE abandoned = ?1", [abandoned], |r| r.get(0))?.unwrap_or(0))
        };
        Ok((count(0)?, count(1)?))
    }

    /// Tests: every parcel going up began `seconds` earlier.
    #[cfg(test)]
    pub fn age_parcels_out(&self, seconds: i64) -> Result<()> {
        self.exec("UPDATE parcel_out SET begun_at = begun_at - ?1", [seconds])
    }

    // ---------- Coming in ----------

    /// A ticket read at the box `first_box` of the conversation of `addr_key` with `peer_key`. `false`: known already.
    pub fn parcel_note(
        &self,
        (addr_key, peer_key): (&Bytes32, &Bytes32),
        first_box: &Bytes32,
        ticket: &[u8],
        run: &[u8],
        server_at: Option<i64>,
        now: i64,
    ) -> Result<bool> {
        let sql = "INSERT OR IGNORE INTO parcel_in (addr_key, peer_key, first_box, ticket, run, server_at, noted_at)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
        Ok(self.run(sql, params![addr_key, peer_key, first_box, ticket, run, server_at, now])? == 1)
    }

    /// Up to `limit` tickets whose pieces are wanted and may be asked for at `now`: first those that have failed the
    /// fewest times, the conversations by turns, and the oldest of each. A pile of tickets of one correspondent, or whose
    /// pieces are not there, does not hold back the rest.
    pub fn parcels_wanted(&self, now: i64, limit: u32) -> Result<Vec<ParcelIn>> {
        let conn = self.conn();
        let mut rows = conn.prepare(
            "SELECT id, addr_key, peer_key, first_box, ticket, run, server_at, tries, copy_of FROM parcel_in
             WHERE state = ?1 AND next_try <= ?2
             ORDER BY tries, ROW_NUMBER() OVER (PARTITION BY addr_key, peer_key, tries ORDER BY id), id LIMIT ?3",
        )?;
        let mut have = conn.prepare("SELECT position FROM parcel_piece WHERE parcel = ?1 ORDER BY position")?;
        let found = rows.query_map(params![WANTED, now, limit], |r| {
            Ok(ParcelIn {
                id: r.get(0)?,
                addr_key: r.get(1)?,
                peer_key: r.get(2)?,
                first_box: r.get(3)?,
                ticket: Zeroizing::new(r.get(4)?),
                run: Zeroizing::new(r.get(5)?),
                server_at: r.get(6)?,
                tries: r.get(7)?,
                have: Vec::new(),
                copy_of: r.get(8)?,
            })
        })?;
        let mut parcels = found.collect::<rusqlite::Result<Vec<_>>>()?;
        for parcel in &mut parcels {
            parcel.have = have.query_map([parcel.id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        }
        Ok(parcels)
    }

    /// Whether any ticket's pieces are still wanted, whenever they may be asked for.
    pub fn parcels_pending(&self) -> Result<bool> {
        Ok(self.query_opt("SELECT 1 FROM parcel_in WHERE state = ?1 LIMIT 1", [WANTED], |r| r.get::<_, i64>(0))?.is_some())
    }

    /// Keeps piece `position` of that parcel, opened.
    pub fn parcel_piece_keep(&self, id: i64, position: u32, bytes: &[u8]) -> Result<()> {
        self.exec("INSERT OR REPLACE INTO parcel_piece (parcel, position, bytes) VALUES (?1, ?2, ?3)", params![id, position, bytes])
    }

    /// What the pieces kept of that parcel carry, in order: the whole of it once they are all there.
    pub fn parcel_whole(&self, id: i64, length: usize) -> Result<Zeroizing<Vec<u8>>> {
        let conn = self.conn();
        let mut whole = Zeroizing::new(Vec::with_capacity(length));
        let mut rows = conn.prepare("SELECT bytes FROM parcel_piece WHERE parcel = ?1 ORDER BY position")?;
        let mut rows = rows.query([id])?;
        while let Some(row) = rows.next()? {
            whole.extend_from_slice(row.get_ref(0)?.as_blob().map_err(rusqlite::Error::from)?);
        }
        Ok(whole)
    }

    /// The mail that parcel carried was handed on: its pieces are not kept twice.
    pub fn parcel_handed_on(&self, id: i64) -> Result<()> {
        self.settle_parcel(id, HANDED_ON)
    }

    /// Its pieces are gone from the server: nothing more to ask.
    pub fn parcel_lost(&self, id: i64) -> Result<()> {
        self.settle_parcel(id, LOST)
    }

    fn settle_parcel(&self, id: i64, state: i64) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM parcel_piece WHERE parcel = ?1", [id])?;
            tx.execute("UPDATE parcel_in SET state = ?2 WHERE id = ?1", params![id, state])?;
            Ok(())
        })
    }

    /// Its pieces could not all be had: asked again from `next_try` on.
    pub fn parcel_later(&self, id: i64, next_try: i64) -> Result<()> {
        self.exec("UPDATE parcel_in SET tries = tries + 1, next_try = ?2 WHERE id = ?1", params![id, next_try])
    }

    /// The ticket that came at the box whose id begins with `unit` (a held unit's name), if its mail was handed on.
    pub fn parcel_of_unit(&self, addr_key: &Bytes32, unit: &[u8; 16]) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let sql = "SELECT ticket FROM parcel_in
                   WHERE addr_key = ?1 AND substr(first_box, 1, 16) = ?2 AND state = ?3 AND copy_of IS NULL";
        let found: Option<Vec<u8>> =
            self.conn().query_row(sql, params![addr_key, &unit[..], HANDED_ON], |r| r.get(0)).optional()?;
        Ok(found.map(Zeroizing::new))
    }

    // ---------- Copies of long sent mail ----------

    /// Up to `limit` parcels of copy envelopes that left the server, whose pieces are to be erased: id and ticket.
    pub fn copy_parcels_to_erase(&self, limit: u32) -> Result<Vec<(i64, Zeroizing<Vec<u8>>)>> {
        let sql = "SELECT id, ticket FROM parcel_in WHERE state = ?1 ORDER BY id LIMIT ?2";
        self.query_all(sql, params![TO_ERASE, limit], |r| Ok((r.get(0)?, Zeroizing::new(r.get(1)?))))
    }

    /// The pieces of that parcel are erased (or were gone): nothing more to remember of it.
    pub fn copy_parcel_erased(&self, id: i64) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM parcel_piece WHERE parcel = ?1", [id])?;
            tx.execute("DELETE FROM parcel_in WHERE id = ?1 AND state = ?2", params![id, TO_ERASE])?;
            Ok(())
        })
    }

    /// Tests: the copy parcels noted, as (Message-ID, state), by envelope.
    #[cfg(test)]
    pub fn copy_parcels(&self, addr_key: &Bytes32, server_id: &str) -> Result<Vec<([u8; 16], i64)>> {
        let sql = "SELECT substr(first_box, 17, 16), state FROM parcel_in WHERE addr_key = ?1 AND copy_of = ?2 ORDER BY id";
        self.query_all(sql, params![addr_key, server_id], |r| Ok((r.get(0)?, r.get(1)?)))
    }

    /// Forgets the tickets noted longer ago than the server keeps anything, with what was kept of their pieces.
    pub fn prune_parcels(&self, now: i64) -> Result<()> {
        self.write(|tx| {
            let old = now.saturating_sub(KEEP);
            tx.execute("DELETE FROM parcel_piece WHERE parcel IN (SELECT id FROM parcel_in WHERE noted_at < ?1)", [old])?;
            tx.execute("DELETE FROM parcel_in WHERE noted_at < ?1", [old])?;
            tx.execute("DELETE FROM parcel_out WHERE begun_at < ?1", [old])?;
            Ok(())
        })
    }

    /// Tests: tickets whose pieces are wanted, handed on and lost, and the pieces kept.
    #[cfg(test)]
    pub fn parcel_in_counts(&self) -> Result<(i64, i64, i64, i64)> {
        let count = |sql: &str| -> Result<i64> { Ok(self.query_opt(sql, [], |r| r.get(0))?.unwrap_or(0)) };
        Ok((
            count("SELECT count(*) FROM parcel_in WHERE state = 0")?,
            count("SELECT count(*) FROM parcel_in WHERE state = 1")?,
            count("SELECT count(*) FROM parcel_in WHERE state = 2")?,
            count("SELECT count(*) FROM parcel_piece")?,
        ))
    }
}

/// Notes the ticket of a copy envelope's parcel (inside the caller's transaction), `wanted` if its mail is not here.
pub(super) fn note_copy(
    tx: &rusqlite::Transaction<'_>,
    unit: &super::held::Unit,
    server_id: &str,
    parcel: &super::CopyParcel,
    wanted: bool,
    now: i64,
) -> Result<()> {
    let first_box = [&unit.id[..], &parcel.message_id[..]].concat();
    tx.execute(
        "INSERT OR IGNORE INTO parcel_in (addr_key, peer_key, first_box, ticket, run, noted_at, state, copy_of)
         VALUES (?1, ?1, ?2, ?3, X'', ?4, ?5, ?6)",
        params![unit.addr_key, first_box, parcel.ticket.as_slice(), now, if wanted { WANTED } else { HANDED_ON }, server_id],
    )?;
    Ok(())
}

/// Copy envelope `server_id` of `addr_key` left the server (inside the caller's transaction): the pieces of its
/// parcels are to be erased, and what was downloaded of them goes.
pub(super) fn copy_envelope_gone(tx: &rusqlite::Transaction<'_>, addr_key: &Bytes32, server_id: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM parcel_piece WHERE parcel IN (SELECT id FROM parcel_in WHERE addr_key = ?1 AND copy_of = ?2)",
        params![addr_key, server_id],
    )?;
    tx.execute("UPDATE parcel_in SET state = ?3 WHERE addr_key = ?1 AND copy_of = ?2", params![addr_key, server_id, TO_ERASE])?;
    Ok(())
}

/// The parcel going up for that recipient is abandoned.
fn abandon(tx: &rusqlite::Transaction<'_>, sent_id: i64, position: u8) -> Result<()> {
    tx.execute("UPDATE parcel_out SET abandoned = 1 WHERE sent_id = ?1 AND position = ?2 AND abandoned = 0", params![sent_id, position])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::super::StoreScope;
    use super::*;

    fn store() -> (TempDir, LocalStore) {
        let dir = TempDir::new().unwrap();
        let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
        let store = LocalStore::open(&dir.path().join("db"), &[5; 32], &scope).unwrap();
        (dir, store)
    }

    #[test]
    fn an_upload_goes_on_where_it_was_and_one_begun_again_leaves_its_pieces_to_be_erased() {
        let (_dir, s) = store();
        assert!(s.parcel_out(7, 0).unwrap().is_none());
        let first = s.parcel_out_begin((7, 0), &[1; 32], 5_000_000, &[9; 32], 3, 100).unwrap();
        s.parcel_out_done(first, 2).unwrap();
        s.parcel_out_done(first, 3).unwrap();
        let kept = s.parcel_out(7, 0).unwrap().unwrap();
        assert_eq!((kept.id, *kept.seed, kept.length, kept.digest, kept.done, kept.begun_at), (first, [1; 32], 5_000_000, [9; 32], vec![0, 0, 1], 100));
        // Another recipient of the same mail has its own.
        let other = s.parcel_out_begin((7, 1), &[2; 32], 5_000_000, &[9; 32], 3, 100).unwrap();
        // Begun again, or given up: the old ones wait to be erased from the server.
        let second = s.parcel_out_begin((7, 0), &[3; 32], 5_000_000, &[9; 32], 3, 200).unwrap();
        s.parcel_out_abandon(7, 1).unwrap();
        assert_eq!(s.parcel_out_counts().unwrap(), (1, 2));
        let abandoned = s.parcels_abandoned(10).unwrap();
        assert_eq!((abandoned.len(), abandoned[0].id, abandoned[0].done.clone()), (2, first, vec![0, 0, 1]));
        assert!(abandoned[1].id == other && s.parcel_out(7, 1).unwrap().is_none());
        for id in [first, other, second] {
            s.parcel_out_finish(id).unwrap();
        }
        assert_eq!(s.parcel_out_counts().unwrap(), (0, 0));
    }

    #[test]
    fn a_pile_of_tickets_does_not_hold_back_the_rest() {
        let (_dir, s) = store();
        let me = [1; 32];
        let ticket = |n: u32| [&n.to_be_bytes()[..], &[7; 33]].concat();
        let first_box = |n: u32| -> [u8; 32] { [&n.to_be_bytes()[..], &[3; 28]].concat().try_into().unwrap() };
        let note = |peer: u8, n: u32| {
            s.parcel_note((&me, &[peer; 32]), &first_box(n), &ticket(n), &[8; 64], None, 100).unwrap()
        };
        assert!((0..100).all(|n| note(2, n)) && note(9, 1000));
        let turn =
            |s: &LocalStore| s.parcels_wanted(100, 2).unwrap().into_iter().map(|p| p.peer_key[0]).collect::<Vec<_>>();
        assert_eq!(turn(&s), [2, 9], "by turns, not after the pile");
        // Those whose pieces are not there go behind.
        let wanted = s.parcels_wanted(100, 200).unwrap();
        wanted[..50].iter().for_each(|parcel| s.parcel_later(parcel.id, 100).unwrap());
        assert!(s.parcels_wanted(100, 10).unwrap().iter().all(|parcel| parcel.tries == 0));
    }

    #[test]
    fn a_ticket_is_noted_once_and_its_pieces_are_kept_until_the_mail_is_handed_on() {
        let (_dir, s) = store();
        let (me, peer, first_box) = ([1; 32], [2; 32], [3; 32]);
        assert!(s.parcel_note((&me, &peer), &first_box, &[7; 37], &[8; 64], Some(50), 100).unwrap());
        assert!(!s.parcel_note((&me, &peer), &first_box, &[9; 37], &[], None, 200).unwrap(), "read again: the same");
        let wanted = s.parcels_wanted(100, 10).unwrap();
        assert_eq!(wanted.len(), 1);
        let parcel = &wanted[0];
        assert_eq!((parcel.addr_key, parcel.peer_key, parcel.first_box, parcel.server_at, parcel.tries), (me, peer, first_box, Some(50), 0));
        assert_eq!((parcel.ticket.to_vec(), parcel.run.to_vec(), parcel.have.clone()), (vec![7; 37], vec![8; 64], vec![]));
        s.parcel_piece_keep(parcel.id, 1, b"world").unwrap();
        s.parcel_piece_keep(parcel.id, 0, b"hello ").unwrap();
        assert_eq!(s.parcels_wanted(100, 10).unwrap()[0].have, [0, 1]);
        assert_eq!(s.parcel_whole(parcel.id, 11).unwrap().as_slice(), b"hello world");
        // Not now: asked again later.
        s.parcel_later(parcel.id, 500).unwrap();
        assert!(s.parcels_wanted(499, 10).unwrap().is_empty() && s.parcels_pending().unwrap());
        assert_eq!(s.parcels_wanted(500, 10).unwrap()[0].tries, 1);
        // Only a parcel whose mail was handed on is found for its box, by the name of the held unit.
        let unit: [u8; 16] = first_box[..16].try_into().unwrap();
        assert!(s.parcel_of_unit(&me, &unit).unwrap().is_none());
        s.parcel_handed_on(parcel.id).unwrap();
        assert_eq!(s.parcel_of_unit(&me, &unit).unwrap().unwrap().to_vec(), vec![7; 37]);
        assert!(s.parcel_of_unit(&peer, &unit).unwrap().is_none());
        assert_eq!(s.parcel_in_counts().unwrap(), (0, 1, 0, 0));
        assert!(!s.parcels_pending().unwrap());
        // And forgotten once the server's time for it is over.
        s.prune_parcels(100 + KEEP).unwrap();
        assert_eq!(s.parcel_in_counts().unwrap().1, 1);
        s.prune_parcels(101 + KEEP).unwrap();
        assert_eq!(s.parcel_in_counts().unwrap(), (0, 0, 0, 0));
    }
}
