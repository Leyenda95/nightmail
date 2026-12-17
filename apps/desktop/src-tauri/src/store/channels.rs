//! Conversations through private boxes (migration v21, `crate::boxes`, `mail::channels`): the
//! experimental setting, the conversations of the profile's addresses and how far each is read and written.

use rusqlite::params;
use zeroize::Zeroizing;

use super::{Bytes32, LocalStore, Result, StoreError};

/// `meta` key of the experimental setting «Casilleros privados»: present (`1`) when on.
pub const BOXES_SETTING_KEY: &str = "experimental.boxes";
/// `meta` key of the experimental setting of the fake writes of the cover traffic: present (`1`) when on.
pub const COVER_WRITES_KEY: &str = "experimental.cover_writes";
/// `meta` key: when (Unix seconds, text) this installation last had its list of conversations as the server does.
const LIST_SYNCED_KEY: &str = "conversations.synced";

/// A conversation of one of our addresses.
#[derive(Clone, PartialEq, Eq)]
pub struct Conversation {
    pub addr_key: [u8; 32],
    pub peer_key: [u8; 32],
    /// The channel the correspondent gave us to write to it (`boxes::WriteCap::offer`); none until its first mail.
    pub peer_offer: Option<Zeroizing<Vec<u8>>>,
}

/// Leaves who talks to whom out of logs.
impl std::fmt::Debug for Conversation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Conversation(…)")
    }
}

/// Where a conversation learned from somewhere else comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LearnedFrom {
    /// The profile's sealed list on the server.
    List,
    /// Another installation of the profile.
    Device,
}

/// How far one period of a channel has been read.
#[derive(Clone)]
pub struct Reading {
    /// The read capability at its current position (`boxes::ReadCap::to_bytes`).
    pub read_cap: Zeroizing<Vec<u8>>,
    /// The message being put together (`boxes::Partial`).
    pub partial: Zeroizing<Vec<u8>>,
    /// The id of the first box of that message.
    pub first_box: Option<[u8; 32]>,
    /// The boxes of that message read so far: the id and the collect secret of each, one after the other.
    pub run: Zeroizing<Vec<u8>>,
}

/// Where we write to a correspondent.
#[derive(Clone)]
pub struct Writing {
    pub peer_offer: Zeroizing<Vec<u8>>,
    /// The period last written and the write capability at its next free box.
    pub place: Option<(u32, Zeroizing<Vec<u8>>)>,
}

type Row<'a> = &'a rusqlite::Row<'a>;

fn conversation(r: Row<'_>) -> rusqlite::Result<Conversation> {
    let offer: Option<Vec<u8>> = r.get(2)?;
    Ok(Conversation { addr_key: r.get(0)?, peer_key: r.get(1)?, peer_offer: offer.map(Zeroizing::new) })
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

    /// Whether the fake writes of the cover traffic are on (`mail::cover`; off unless set).
    pub fn cover_writes(&self) -> Result<bool> {
        Ok(self.get_meta(COVER_WRITES_KEY)?.as_deref() == Some(b"1"))
    }

    pub fn set_cover_writes(&self, on: bool) -> Result<()> {
        if on {
            self.set_meta(COVER_WRITES_KEY, b"1")
        } else {
            self.exec("DELETE FROM meta WHERE key = ?1", [COVER_WRITES_KEY])
        }
    }

    /// We are about to write to `peer_key` from `addr_key`: the conversation is there from now on. What the
    /// correspondent gave us to write to it, if it did. `NotFound` if the address is not ours (any more).
    pub fn conversation_open(&self, addr_key: &Bytes32, peer_key: &Bytes32, now: i64) -> Result<Conversation> {
        self.write(|tx| {
            if super::first(tx, "SELECT 1 FROM addresses WHERE addr_key = ?1", [addr_key], |r| r.get::<_, i64>(0))?.is_none() {
                return Err(StoreError::NotFound);
            }
            let sql = "INSERT INTO conversations (addr_key, peer_key, last_used, wrote) VALUES (?1, ?2, ?3, 1)
                       ON CONFLICT DO UPDATE SET last_used = excluded.last_used, wrote = 1";
            tx.execute(sql, params![addr_key, peer_key, now])?;
            let sql = "SELECT addr_key, peer_key, peer_offer FROM conversations WHERE addr_key = ?1 AND peer_key = ?2";
            super::first(tx, sql, params![addr_key, peer_key], conversation)?.ok_or(StoreError::Db)
        })
    }

    /// `peer_key` gave `addr_key` a channel to write to it. The one we had already: nothing changes.
    pub fn conversation_offered(&self, addr_key: &Bytes32, peer_key: &Bytes32, offer: &[u8], now: i64) -> Result<()> {
        let sql = "INSERT INTO conversations (addr_key, peer_key, peer_offer, last_used) VALUES (?1, ?2, ?3, ?4)
                   ON CONFLICT DO UPDATE SET peer_offer = excluded.peer_offer, write_period = NULL, write_cap = NULL,
                     told = 0, listed = 0, last_used = excluded.last_used
                   WHERE peer_offer IS NOT excluded.peer_offer";
        self.exec(sql, params![addr_key, peer_key, offer, now])
    }

    /// Conversations learned from elsewhere: the ones missing here are added and the missing offers filled in; what
    /// is here is never replaced. Returns how many changed something.
    pub fn conversations_learned(&self, learned: &[Conversation], from: LearnedFrom) -> Result<usize> {
        self.write(|tx| {
            let mut changed = 0;
            for c in learned {
                let offer = c.peer_offer.as_ref().map(|o| o.as_slice());
                // Known to the others already, however it came (they read the list too); in the list only if it came
                // from there.
                let add = "INSERT INTO conversations (addr_key, peer_key, peer_offer, told) VALUES (?1, ?2, ?3, 1)
                           ON CONFLICT DO UPDATE SET peer_offer = excluded.peer_offer, told = 1, listed = 0
                           WHERE peer_offer IS NULL AND excluded.peer_offer IS NOT NULL";
                changed += tx.execute(add, params![c.addr_key, c.peer_key, offer])?;
                if from == LearnedFrom::List {
                    let same = "UPDATE conversations SET listed = 1
                                WHERE addr_key = ?1 AND peer_key = ?2 AND peer_offer IS ?3";
                    tx.execute(same, params![c.addr_key, c.peer_key, offer])?;
                }
            }
            Ok(changed)
        })
    }

    /// Every conversation, the last used first.
    pub fn conversations(&self) -> Result<Vec<Conversation>> {
        let sql = "SELECT addr_key, peer_key, peer_offer FROM conversations ORDER BY last_used DESC, addr_key, peer_key";
        self.query_all(sql, [], conversation)
    }

    /// The conversations to read (those of the addresses this installation has), each with its `read_since`.
    pub fn conversations_to_read(&self) -> Result<Vec<(Conversation, i64)>> {
        let sql = "SELECT c.addr_key, c.peer_key, c.peer_offer, c.read_since FROM conversations c
                   JOIN addresses a ON a.addr_key = c.addr_key ORDER BY c.last_used DESC, c.addr_key, c.peer_key";
        self.query_all(sql, [], |r| Ok((conversation(r)?, r.get(3)?)))
    }

    /// Conversations the profile's other installations have not been told of.
    pub fn conversations_untold(&self, limit: u32) -> Result<Vec<Conversation>> {
        let sql = "SELECT addr_key, peer_key, peer_offer FROM conversations WHERE told = 0
                   ORDER BY last_used DESC, addr_key, peer_key LIMIT ?1";
        self.query_all(sql, [limit], conversation)
    }

    /// Those conversations have been told, as they were then (one that changed since is still to be told).
    pub fn conversations_told(&self, told: &[Conversation]) -> Result<()> {
        self.mark_as_they_were("told", told)
    }

    /// Whether a conversation is missing from the profile's list on the server, as last known.
    pub fn conversations_unlisted(&self) -> Result<bool> {
        let sql = "SELECT 1 FROM conversations WHERE listed = 0 LIMIT 1";
        Ok(self.query_opt(sql, [], |r| r.get::<_, i64>(0))?.is_some())
    }

    /// The list on the server has those conversations, as they were then.
    pub fn conversations_listed(&self, listed: &[Conversation]) -> Result<()> {
        self.mark_as_they_were("listed", listed)
    }

    fn mark_as_they_were(&self, column: &'static str, conversations: &[Conversation]) -> Result<()> {
        self.write(|tx| {
            let sql = format!("UPDATE conversations SET {column} = 1 WHERE addr_key = ?1 AND peer_key = ?2 AND peer_offer IS ?3");
            for c in conversations {
                tx.execute(&sql, params![c.addr_key, c.peer_key, c.peer_offer.as_ref().map(|o| o.as_slice())])?;
            }
            Ok(())
        })
    }

    /// When this installation and the server last had the same list of conversations; `None`: never asked.
    pub fn conversations_synced_at(&self) -> Result<Option<i64>> {
        let kept = self.get_meta(LIST_SYNCED_KEY)?;
        Ok(kept.and_then(|b| std::str::from_utf8(&b).ok()?.parse().ok()))
    }

    pub fn set_conversations_synced_at(&self, at: i64) -> Result<()> {
        self.set_meta(LIST_SYNCED_KEY, at.to_string().as_bytes())
    }

    /// How far `period` of that conversation has been read; `None`: not begun.
    pub fn conversation_reading(&self, addr_key: &Bytes32, peer_key: &Bytes32, period: u32) -> Result<Option<Reading>> {
        let sql = "SELECT read_cap, partial, first_box, run FROM conversation_reads
                   WHERE addr_key = ?1 AND peer_key = ?2 AND period = ?3";
        self.query_opt(sql, params![addr_key, peer_key, period], |r| {
            Ok(Reading {
                read_cap: Zeroizing::new(r.get(0)?),
                partial: Zeroizing::new(r.get(1)?),
                first_box: r.get(2)?,
                run: Zeroizing::new(r.get::<_, Option<Vec<u8>>>(3)?.unwrap_or_default()),
            })
        })
    }

    /// One step of reading: the new position and what is put together so far.
    pub fn conversation_read_step(
        &self,
        addr_key: &Bytes32,
        peer_key: &Bytes32,
        period: u32,
        step: &Reading,
    ) -> Result<()> {
        let sql = "INSERT INTO conversation_reads (addr_key, peer_key, period, read_cap, partial, first_box, run)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                   ON CONFLICT DO UPDATE SET read_cap = excluded.read_cap, partial = excluded.partial,
                     first_box = excluded.first_box, run = excluded.run";
        let run = step.run.as_slice();
        let values = params![addr_key, peer_key, period, step.read_cap.as_slice(), step.partial.as_slice(), step.first_box, run];
        self.exec(sql, values)
    }

    /// The mail server's time at which each week of each conversation had nothing left to read, as the news of the
    /// boxes told it (`mail::box_news`); the weeks never marked are not there.
    pub fn conversation_news(&self) -> Result<Vec<(Bytes32, Bytes32, u32, u64)>> {
        let sql = "SELECT addr_key, peer_key, period, news_until FROM conversation_reads WHERE news_until > 0";
        self.query_all(sql, [], |r| {
            let until: i64 = r.get(3)?;
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, u64::try_from(until).unwrap_or(0)))
        })
    }

    /// `period` of that conversation had nothing left to read at `until` (the mail server's time). A week nothing
    /// was read of yet is kept at `read_cap`, its first box. Taken as given, also when earlier than the one kept.
    pub fn conversation_news_until(
        &self,
        addr_key: &Bytes32,
        peer_key: &Bytes32,
        period: u32,
        read_cap: &[u8],
        until: u64,
    ) -> Result<()> {
        let sql = "INSERT INTO conversation_reads (addr_key, peer_key, period, read_cap, news_until)
                   VALUES (?1, ?2, ?3, ?4, ?5)
                   ON CONFLICT DO UPDATE SET news_until = excluded.news_until";
        let until = i64::try_from(until).unwrap_or(0);
        self.exec(sql, params![addr_key, peer_key, period, read_cap, until])
    }

    /// Everything written to that conversation before `since` has been read: the places of the periods before
    /// `oldest_period` are not needed any more. `since` is taken as given, also when it is earlier than the one kept:
    /// a clock that was ahead and is put right must not leave a moment still to come here, which would stop the
    /// conversation from being read until then.
    pub fn conversation_read_until(
        &self,
        addr_key: &Bytes32,
        peer_key: &Bytes32,
        since: i64,
        oldest_period: u32,
    ) -> Result<()> {
        self.write(|tx| {
            let sql = "UPDATE conversations SET read_since = ?3 WHERE addr_key = ?1 AND peer_key = ?2";
            tx.execute(sql, params![addr_key, peer_key, since])?;
            let sql = "DELETE FROM conversation_reads WHERE addr_key = ?1 AND peer_key = ?2 AND period < ?3";
            tx.execute(sql, params![addr_key, peer_key, oldest_period])?;
            Ok(())
        })
    }

    /// Where we write to that correspondent; `None` while it has given us no channel.
    pub fn conversation_writing(&self, addr_key: &Bytes32, peer_key: &Bytes32) -> Result<Option<Writing>> {
        let sql = "SELECT peer_offer, write_period, write_cap FROM conversations
                   WHERE addr_key = ?1 AND peer_key = ?2 AND peer_offer IS NOT NULL";
        self.query_opt(sql, params![addr_key, peer_key], |r| {
            let (period, cap): (Option<u32>, Option<Vec<u8>>) = (r.get(1)?, r.get(2)?);
            Ok(Writing { peer_offer: Zeroizing::new(r.get(0)?), place: period.zip(cap.map(Zeroizing::new)) })
        })
    }

    /// The next free box of that conversation is at `write_cap`, in `period`.
    pub fn conversation_wrote(&self, addr_key: &Bytes32, peer_key: &Bytes32, period: u32, write_cap: &[u8]) -> Result<()> {
        let sql = "UPDATE conversations SET write_period = ?3, write_cap = ?4 WHERE addr_key = ?1 AND peer_key = ?2";
        self.run_found(sql, params![addr_key, peer_key, period, write_cap])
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

    fn known(addr_key: [u8; 32], peer_key: [u8; 32], offer: Option<u8>) -> Conversation {
        Conversation { addr_key, peer_key, peer_offer: offer.map(|b| Zeroizing::new(vec![b; 64])) }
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
    fn the_fake_writes_are_off_until_turned_on_apart_from_the_boxes() {
        let (_d, s) = store();
        s.set_boxes_enabled(true).unwrap();
        assert!(!s.cover_writes().unwrap(), "turning the boxes on does not turn them on");
        s.set_cover_writes(true).unwrap();
        assert!(s.cover_writes().unwrap());
        s.set_boxes_enabled(false).unwrap();
        assert!(s.cover_writes().unwrap());
        s.set_cover_writes(false).unwrap();
        assert!(!s.cover_writes().unwrap());
    }

    #[test]
    fn a_weeks_mark_keeps_its_place_and_goes_with_the_week() {
        let (_d, s) = store();
        s.conversation_open(&ME, &PEER, 10).unwrap();
        assert!(s.conversation_news().unwrap().is_empty());
        // A week nothing was read of: kept at its first box, as if not begun.
        s.conversation_news_until(&ME, &PEER, 7, &[1; 64], 500).unwrap();
        let kept = s.conversation_reading(&ME, &PEER, 7).unwrap().unwrap();
        assert!(kept.read_cap.as_slice() == [1; 64] && kept.partial.is_empty() && kept.first_box.is_none());
        // One being read: the mark changes nothing of where it is, and a step nothing of the mark.
        let step = Reading { read_cap: Zeroizing::new(vec![2; 64]), partial: Zeroizing::new(vec![9]), first_box: Some([4; 32]), run: Zeroizing::new(vec![]) };
        s.conversation_read_step(&ME, &PEER, 7, &step).unwrap();
        s.conversation_news_until(&ME, &PEER, 7, &[3; 64], 400).unwrap();
        let kept = s.conversation_reading(&ME, &PEER, 7).unwrap().unwrap();
        assert!(kept.read_cap.as_slice() == [2; 64] && kept.partial.as_slice() == [9]);
        assert_eq!(s.conversation_news().unwrap(), [(ME, PEER, 7, 400)], "taken as given, also when earlier");
        s.conversation_read_step(&ME, &PEER, 7, &step).unwrap();
        s.conversation_read_step(&ME, &PEER, 8, &step).unwrap();
        assert_eq!(s.conversation_news().unwrap(), [(ME, PEER, 7, 400)], "a week never marked is not there");
        // The weeks left behind take their marks with them.
        s.conversation_read_until(&ME, &PEER, 1000, 8).unwrap();
        assert!(s.conversation_news().unwrap().is_empty());
    }

    #[test]
    fn a_conversation_is_one_per_correspondent_and_a_new_offer_is_told_and_listed_again() {
        let (_d, s) = store();
        assert!(s.conversation_open(&[9; 32], &PEER, 10).is_err(), "not our address");
        assert_eq!(s.conversation_open(&ME, &PEER, 10).unwrap(), known(ME, PEER, None));
        assert!(s.conversation_writing(&ME, &PEER).unwrap().is_none());
        let first = s.conversations_untold(10).unwrap();
        // The offer comes while the conversation without it was being told: still to be told.
        s.conversation_offered(&ME, &PEER, &[3; 64], 11).unwrap();
        s.conversations_told(&first).unwrap();
        s.conversations_listed(&first).unwrap();
        assert_eq!(s.conversations_untold(10).unwrap(), [known(ME, PEER, Some(3))]);
        assert!(s.conversations_unlisted().unwrap());
        s.conversations_told(&s.conversations().unwrap()).unwrap();
        s.conversations_listed(&s.conversations().unwrap()).unwrap();
        assert!(s.conversations_untold(10).unwrap().is_empty() && !s.conversations_unlisted().unwrap());
        // Where we write is kept, and the same offer again changes nothing.
        s.conversation_wrote(&ME, &PEER, 5, &[8; 96]).unwrap();
        s.conversation_offered(&ME, &PEER, &[3; 64], 12).unwrap();
        let (period, cap) = s.conversation_writing(&ME, &PEER).unwrap().unwrap().place.unwrap();
        assert_eq!((period, &cap[..]), (5, &[8u8; 96][..]));
        assert!(!s.conversations_unlisted().unwrap());
        // Another one starts again.
        s.conversation_offered(&ME, &PEER, &[4; 64], 13).unwrap();
        assert!(s.conversation_writing(&ME, &PEER).unwrap().unwrap().place.is_none());
        assert!(s.conversations_unlisted().unwrap());
    }

    #[test]
    fn what_is_learned_adds_and_fills_in_but_never_replaces() {
        let (_d, s) = store();
        s.conversation_open(&ME, &PEER, 10).unwrap();
        // Before its address is recovered, a conversation waits without being read.
        let learned = [known(ME, PEER, Some(3)), known([5; 32], PEER, Some(4))];
        assert_eq!(s.conversations_learned(&learned, LearnedFrom::List).unwrap(), 2);
        assert_eq!(s.conversations_learned(&learned, LearnedFrom::List).unwrap(), 0);
        assert!(!s.conversations_unlisted().unwrap());
        assert_eq!(s.conversations().unwrap().len(), 2);
        assert_eq!(s.conversations_to_read().unwrap(), [(known(ME, PEER, Some(3)), 0)]);
        assert_eq!(s.conversations_learned(&[known(ME, PEER, Some(7)), known(ME, PEER, None)], LearnedFrom::Device).unwrap(), 0);
        assert_eq!(s.conversations_to_read().unwrap()[0].0, known(ME, PEER, Some(3)));
        // One told by another installation is not told again, but may not be in the list yet.
        s.conversations_learned(&[known(ME, [6; 32], None)], LearnedFrom::Device).unwrap();
        assert!(s.conversations_untold(10).unwrap().is_empty() && s.conversations_unlisted().unwrap());
    }

    #[test]
    fn reading_is_kept_by_period_until_everything_before_is_read() {
        let (_d, s) = store();
        s.conversation_open(&ME, &PEER, 10).unwrap();
        assert!(s.conversation_reading(&ME, &PEER, 4).unwrap().is_none());
        let step = |byte: u8| Reading {
            read_cap: Zeroizing::new(vec![byte; 64]),
            partial: Zeroizing::new(b"half".to_vec()),
            first_box: Some([7; 32]),
            run: Zeroizing::new(vec![byte; 64]),
        };
        s.conversation_read_step(&ME, &PEER, 4, &step(1)).unwrap();
        s.conversation_read_step(&ME, &PEER, 5, &step(2)).unwrap();
        s.conversation_read_step(&ME, &PEER, 5, &step(3)).unwrap();
        let five = s.conversation_reading(&ME, &PEER, 5).unwrap().unwrap();
        assert_eq!((&five.read_cap[..], &five.partial[..], five.first_box), (&[3u8; 64][..], &b"half"[..], Some([7; 32])));
        s.conversation_read_until(&ME, &PEER, 900, 5).unwrap();
        assert!(s.conversation_reading(&ME, &PEER, 4).unwrap().is_none());
        assert!(s.conversation_reading(&ME, &PEER, 5).unwrap().is_some());
        assert_eq!(s.conversations_to_read().unwrap()[0].1, 900);
        s.conversation_read_until(&ME, &PEER, 800, 5).unwrap();
        assert_eq!(s.conversations_to_read().unwrap()[0].1, 800, "a clock put right takes it back");
        // No place for a conversation that is not there.
        assert!(s.conversation_read_step(&ME, &[9; 32], 4, &step(1)).is_err());
        assert!(s.conversation_wrote(&ME, &[9; 32], 4, &[1; 96]).is_err());
    }
}
