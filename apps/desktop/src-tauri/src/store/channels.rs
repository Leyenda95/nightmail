//! Private boxes (migration v19, `crate::boxes`, `mail::channels`): the experimental setting, the
//! channels of each conversation and what is still owed to the server (collects) or expected from it (receipts).
//!
//! The capabilities are stored as bytes; `mail::channels` reads and moves them. Every change of a channel's position
//! is one transaction together with what that step produced (the piece of mail read, the collect to send).

use rusqlite::params;

use super::{Bytes32, LocalStore, Result, StoreError};

/// `meta` key of the experimental setting «Casilleros privados»: present (`1`) when on.
pub const BOXES_SETTING_KEY: &str = "experimental.boxes";

/// The channel one of our addresses writes to a correspondent.
#[derive(Clone)]
pub struct OutChannel {
    /// The write capability at its current position (`boxes::WriteCap::to_bytes`).
    pub write_cap: zeroize::Zeroizing<Vec<u8>>,
    /// The read capability as offered: position 0.
    pub offer: zeroize::Zeroizing<Vec<u8>>,
    /// The correspondent said it holds the offer.
    pub acked: bool,
}

impl OutChannel {
    /// A box of it has been written: the offer no longer leads to its current position without reading them.
    pub fn written(&self) -> bool {
        self.write_cap[32..] != self.offer[..]
    }
}

/// A channel a correspondent offered one of our addresses.
#[derive(Clone)]
pub struct InChannel {
    pub id: i64,
    pub addr_key: [u8; 32],
    pub peer_key: [u8; 32],
    /// The read capability at its current position.
    pub read_cap: zeroize::Zeroizing<Vec<u8>>,
    /// The message being put together (`boxes::Partial`).
    pub partial: zeroize::Zeroizing<Vec<u8>>,
    /// The id of the first box of that message.
    pub first_box: Option<[u8; 32]>,
}

/// One step of reading a channel.
pub struct InStep<'a> {
    pub read_cap: &'a [u8],
    pub partial: &'a [u8],
    pub first_box: Option<[u8; 32]>,
    /// The box just read, to tell the server we have it: its id and collect secret.
    pub collect: Option<([u8; 32], [u8; 32])>,
}

/// The last box of a mail written to a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxReceipt {
    pub box_id: [u8; 32],
    pub addr_key: [u8; 32],
    pub peer_key: [u8; 32],
    pub sent_id: i64,
    pub position: u8,
    pub written_at: i64,
    /// The writer's signature that deletes the box early.
    pub tombstone: [u8; 64],
}

impl LocalStore {
    /// Whether the experimental setting «Casilleros privados» is on (off unless set).
    pub fn boxes_enabled(&self) -> Result<bool> {
        Ok(self.get_meta(BOXES_SETTING_KEY)?.as_deref() == Some(b"1"))
    }

    pub fn set_boxes_enabled(&self, on: bool) -> Result<()> {
        if on {
            self.set_meta(BOXES_SETTING_KEY, b"1")
        } else {
            self.exec("DELETE FROM meta WHERE key = ?1", [BOXES_SETTING_KEY])
        }
    }

    pub fn channel_out(&self, addr_key: &Bytes32, peer_key: &Bytes32) -> Result<Option<OutChannel>> {
        let sql = "SELECT write_cap, offer, acked FROM channels_out WHERE addr_key = ?1 AND peer_key = ?2";
        self.query_opt(sql, params![addr_key, peer_key], |r| {
            Ok(OutChannel {
                write_cap: zeroize::Zeroizing::new(r.get(0)?),
                offer: zeroize::Zeroizing::new(r.get(1)?),
                acked: r.get(2)?,
            })
        })
    }

    /// The channel `addr_key` writes to `peer_key`: the stored one, or `write_cap` (a new one, at position 0, whose
    /// read capability is `offer`) stored now. `NotFound` if the address is not ours any more.
    pub fn channel_out_or(
        &self,
        addr_key: &Bytes32,
        peer_key: &Bytes32,
        (write_cap, offer): (&[u8], &[u8]),
        now: i64,
    ) -> Result<OutChannel> {
        self.write(|tx| {
            let sql = "INSERT INTO channels_out (addr_key, peer_key, write_cap, offer, created_at)
                       VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(addr_key, peer_key) DO NOTHING";
            tx.execute(sql, params![addr_key, peer_key, write_cap, offer, now]).map_err(|e| match e {
                rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation => {
                    StoreError::NotFound
                }
                e => e.into(),
            })?;
            Ok(())
        })?;
        self.channel_out(addr_key, peer_key)?.ok_or(StoreError::NotFound)
    }

    /// The channel moved on to `write_cap` after a box was written. With `receipt`, that box was the last of a mail.
    pub fn channel_out_wrote(
        &self,
        addr_key: &Bytes32,
        peer_key: &Bytes32,
        write_cap: &[u8],
        receipt: Option<&BoxReceipt>,
    ) -> Result<()> {
        self.write(|tx| {
            let sql = "UPDATE channels_out SET write_cap = ?3 WHERE addr_key = ?1 AND peer_key = ?2";
            if tx.execute(sql, params![addr_key, peer_key, write_cap])? == 0 {
                return Err(StoreError::NotFound);
            }
            if let Some(r) = receipt {
                let sql = "INSERT INTO box_receipts
                             (box_id, addr_key, peer_key, sent_id, position, written_at, tombstone)
                           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(box_id) DO NOTHING";
                let values =
                    params![r.box_id, r.addr_key, r.peer_key, r.sent_id, r.position, r.written_at, r.tombstone];
                tx.execute(sql, values)?;
            }
            Ok(())
        })
    }

    /// Whether the correspondent holds the offer of that channel, as it last said.
    pub fn set_channel_out_acked(&self, addr_key: &Bytes32, peer_key: &Bytes32, acked: bool) -> Result<()> {
        let sql = "UPDATE channels_out SET acked = ?3 WHERE addr_key = ?1 AND peer_key = ?2";
        self.exec(sql, params![addr_key, peer_key, acked])
    }

    /// Forgets the channel written to that correspondent: the next mail offers a new one. The receipts of what was
    /// written to it stay open (an uncollected mail still goes to the public mailbox in time).
    pub fn drop_channel_out(&self, addr_key: &Bytes32, peer_key: &Bytes32) -> Result<()> {
        self.exec("DELETE FROM channels_out WHERE addr_key = ?1 AND peer_key = ?2", params![addr_key, peer_key])
    }

    /// The name (`cap_id`) of the capability `peer_key` last offered `addr_key`, if any: what we tell it we hold.
    pub fn channel_in_cap_id(&self, addr_key: &Bytes32, peer_key: &Bytes32) -> Result<Option<[u8; 32]>> {
        let sql = "SELECT cap_id FROM channels_in WHERE addr_key = ?1 AND peer_key = ?2 AND retired_at IS NULL";
        self.query_opt(sql, params![addr_key, peer_key], |r| r.get(0))
    }

    /// `peer_key` offered `addr_key` the channel named `cap_id`. Already known (current or retired): nothing changes.
    /// Otherwise it becomes the current one and the one before it is retired at `now`. `true` if it is new.
    pub fn channel_in_offered(
        &self,
        addr_key: &Bytes32,
        peer_key: &Bytes32,
        (read_cap, cap_id): (&[u8], &Bytes32),
        now: i64,
    ) -> Result<bool> {
        self.write(|tx| {
            let known = "SELECT 1 FROM channels_in WHERE addr_key = ?1 AND peer_key = ?2 AND cap_id = ?3";
            if super::first(tx, known, params![addr_key, peer_key, cap_id], |r| r.get::<_, i64>(0))?.is_some() {
                return Ok(false);
            }
            let retire = "UPDATE channels_in SET retired_at = ?3
                          WHERE addr_key = ?1 AND peer_key = ?2 AND retired_at IS NULL";
            tx.execute(retire, params![addr_key, peer_key, now])?;
            let sql = "INSERT INTO channels_in (addr_key, peer_key, read_cap, cap_id, created_at)
                       VALUES (?1, ?2, ?3, ?4, ?5)";
            tx.execute(sql, params![addr_key, peer_key, read_cap, cap_id, now])?;
            Ok(true)
        })
    }

    /// The channels to read: the current ones and those retired after `retired_since`. Older retired ones are
    /// forgotten here.
    pub fn channels_in(&self, retired_since: i64) -> Result<Vec<InChannel>> {
        self.exec("DELETE FROM channels_in WHERE retired_at IS NOT NULL AND retired_at < ?1", [retired_since])?;
        let sql = "SELECT id, addr_key, peer_key, read_cap, partial, first_box FROM channels_in ORDER BY id";
        self.query_all(sql, [], |r| {
            Ok(InChannel {
                id: r.get(0)?,
                addr_key: r.get(1)?,
                peer_key: r.get(2)?,
                read_cap: zeroize::Zeroizing::new(r.get(3)?),
                partial: zeroize::Zeroizing::new(r.get(4)?),
                first_box: r.get(5)?,
            })
        })
    }

    /// One step of reading channel `id`, all or nothing: its new position, what is put together so far and the
    /// collect owed for the box just read.
    pub fn channel_in_step(&self, id: i64, step: &InStep<'_>, now: i64) -> Result<()> {
        self.write(|tx| {
            let sql = "UPDATE channels_in SET read_cap = ?2, partial = ?3, first_box = ?4 WHERE id = ?1";
            if tx.execute(sql, params![id, step.read_cap, step.partial, step.first_box])? == 0 {
                return Err(StoreError::NotFound);
            }
            if let Some((box_id, secret)) = step.collect {
                let sql = "INSERT INTO box_collects (box_id, secret, queued_at) VALUES (?1, ?2, ?3)
                           ON CONFLICT(box_id) DO NOTHING";
                tx.execute(sql, params![box_id, secret, now])?;
            }
            Ok(())
        })
    }

    /// The collects still owed to the server, oldest first: box id and secret.
    pub fn box_collects(&self) -> Result<Vec<([u8; 32], [u8; 32])>> {
        let sql = "SELECT box_id, secret FROM box_collects ORDER BY queued_at, box_id";
        self.query_all(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
    }

    pub fn box_collected(&self, box_id: &Bytes32) -> Result<()> {
        self.exec("DELETE FROM box_collects WHERE box_id = ?1", [box_id])
    }

    /// The receipts still open, oldest first.
    pub fn box_receipts(&self) -> Result<Vec<BoxReceipt>> {
        let sql = "SELECT box_id, addr_key, peer_key, sent_id, position, written_at, tombstone FROM box_receipts
                   ORDER BY written_at, box_id";
        self.query_all(sql, [], |r| {
            Ok(BoxReceipt {
                box_id: r.get(0)?,
                addr_key: r.get(1)?,
                peer_key: r.get(2)?,
                sent_id: r.get(3)?,
                position: r.get(4)?,
                written_at: r.get(5)?,
                tombstone: r.get(6)?,
            })
        })
    }

    pub fn box_receipt_done(&self, box_id: &Bytes32) -> Result<()> {
        self.exec("DELETE FROM box_receipts WHERE box_id = ?1", [box_id])
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::store::{Address, SlotKind, StoreScope};

    const ME: [u8; 32] = [1; 32];
    const PEER: [u8; 32] = [2; 32];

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

    #[test]
    fn the_setting_is_off_until_turned_on_and_survives_reopening() {
        let (dir, s) = store();
        assert!(!s.boxes_enabled().unwrap());
        s.set_boxes_enabled(true).unwrap();
        assert!(s.boxes_enabled().unwrap());
        drop(s);
        let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
        let s = LocalStore::open(&dir.path().join("db"), &[7; 32], &scope).unwrap();
        assert!(s.boxes_enabled().unwrap());
        s.set_boxes_enabled(false).unwrap();
        assert!(!s.boxes_enabled().unwrap());
    }

    #[test]
    fn the_written_channel_is_one_per_correspondent_until_dropped() {
        let (_d, s) = store();
        assert!(s.channel_out(&ME, &PEER).unwrap().is_none());
        // A write capability ends with its read capability (the offer) until a box is written.
        let first = s.channel_out_or(&ME, &PEER, (&[3; 96], &[3; 64]), 10).unwrap();
        assert!(!first.acked && !first.written());
        // Asked again with another new one: the stored one stays.
        let again = s.channel_out_or(&ME, &PEER, (&[5; 96], &[5; 64]), 11).unwrap();
        assert_eq!((&again.write_cap[..], &again.offer[..]), (&[3u8; 96][..], &[3u8; 64][..]));
        s.set_channel_out_acked(&ME, &PEER, true).unwrap();
        assert!(s.channel_out(&ME, &PEER).unwrap().unwrap().acked);
        s.channel_out_wrote(&ME, &PEER, &[8; 96], None).unwrap();
        let moved = s.channel_out(&ME, &PEER).unwrap().unwrap();
        assert!(moved.written() && moved.acked && moved.offer[..] == [3u8; 64][..]);
        s.drop_channel_out(&ME, &PEER).unwrap();
        assert!(s.channel_out(&ME, &PEER).unwrap().is_none());
        // Not for an address that is not ours.
        assert!(s.channel_out_or(&[9; 32], &PEER, (&[3; 96], &[4; 64]), 10).is_err());
        assert!(s.channel_out_wrote(&ME, &PEER, &[3; 96], None).is_err());
    }

    #[test]
    fn a_new_offer_retires_the_one_before_and_a_known_one_changes_nothing() {
        let (_d, s) = store();
        assert!(s.channel_in_offered(&ME, &PEER, (&[1; 64], &[0xa; 32]), 100).unwrap());
        assert!(!s.channel_in_offered(&ME, &PEER, (&[1; 64], &[0xa; 32]), 101).unwrap());
        assert_eq!(s.channel_in_cap_id(&ME, &PEER).unwrap(), Some([0xa; 32]));
        assert!(s.channel_in_offered(&ME, &PEER, (&[2; 64], &[0xb; 32]), 200).unwrap());
        assert_eq!(s.channel_in_cap_id(&ME, &PEER).unwrap(), Some([0xb; 32]));
        // The retired one is still read for a while; an old offer seen again does not come back as the current one.
        assert_eq!(s.channels_in(150).unwrap().len(), 2);
        assert!(!s.channel_in_offered(&ME, &PEER, (&[1; 64], &[0xa; 32]), 201).unwrap());
        assert_eq!(s.channel_in_cap_id(&ME, &PEER).unwrap(), Some([0xb; 32]));
        // Past its time it is forgotten.
        let left = s.channels_in(201).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(&left[0].read_cap[..], &[2u8; 64][..]);
    }

    #[test]
    fn a_reading_step_moves_the_channel_and_owes_the_collect_together() {
        let (_d, s) = store();
        s.channel_in_offered(&ME, &PEER, (&[1; 64], &[0xa; 32]), 100).unwrap();
        let id = s.channels_in(0).unwrap()[0].id;
        let step = InStep {
            read_cap: &[8; 64],
            partial: b"half",
            first_box: Some([7; 32]),
            collect: Some(([7; 32], [9; 32])),
        };
        s.channel_in_step(id, &step, 5).unwrap();
        let channel = &s.channels_in(0).unwrap()[0];
        assert_eq!((&channel.read_cap[..], &channel.partial[..]), (&[8u8; 64][..], &b"half"[..]));
        assert_eq!(channel.first_box, Some([7; 32]));
        assert_eq!(s.box_collects().unwrap(), [([7; 32], [9; 32])]);
        s.box_collected(&[7; 32]).unwrap();
        assert!(s.box_collects().unwrap().is_empty());
        // A channel that is gone moves nowhere, and owes nothing.
        assert!(s.channel_in_step(id + 1, &step, 6).is_err());
        assert!(s.box_collects().unwrap().is_empty());
    }

    #[test]
    fn an_abandoned_address_takes_its_channels_with_it() {
        let (_d, s) = store();
        s.channel_out_or(&ME, &PEER, (&[3; 96], &[4; 64]), 10).unwrap();
        s.channel_in_offered(&ME, &PEER, (&[1; 64], &[0xa; 32]), 100).unwrap();
        s.conn().execute("DELETE FROM addresses WHERE addr_key = ?1", [ME]).unwrap();
        assert!(s.channel_out(&ME, &PEER).unwrap().is_none());
        assert!(s.channels_in(0).unwrap().is_empty());
    }
}
