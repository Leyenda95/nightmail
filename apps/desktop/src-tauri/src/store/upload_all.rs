//! «Subir todo ahora»: the moment each mailbox uploads everything it has waiting
//! (its batch of sent copies, young ones too, and its read and delete marks), kept in `meta` key `upload_all` so a
//! lock, an exit or a reopen does not lose it. The plan is drawn by `app::backup` and each mailbox leaves it once its
//! turn is over, noting whether the turn left anything behind. With no mailbox left the run is over, and its result
//! stays until the next press.

use rusqlite::params;

use super::{Bytes32, LocalStore, Result};

/// The `meta` key of the plan.
pub const UPLOAD_PLAN_KEY: &str = "upload_all";

/// An «upload everything now»: how many mailboxes it had at the start, the moment (local Unix seconds) of each one
/// still to go, and what the turns already over could not do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadPlan {
    pub total: u32,
    /// Mailboxes whose turn left something behind (a refusal, no connection, more than one turn's worth).
    pub left: u32,
    /// The server asked to wait (`429`, `Retry-After`) in some turn.
    pub waited: bool,
    pub moments: Vec<(Bytes32, i64)>,
}

/// Bytes before the moments: `total`, `left` (u32 BE each), `waited` (one byte).
const HEADER: usize = 9;

impl UploadPlan {
    /// Whether mailbox `addr_key` still waits for its turn.
    pub fn holds(&self, addr_key: &Bytes32) -> bool {
        self.moments.iter().any(|(key, _)| key == addr_key)
    }

    /// Every turn is over.
    pub fn is_over(&self) -> bool {
        self.moments.is_empty()
    }

    /// The header, then each mailbox and its moment (i64 BE).
    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(HEADER + self.moments.len() * 40);
        bytes.extend_from_slice(&self.total.to_be_bytes());
        bytes.extend_from_slice(&self.left.to_be_bytes());
        bytes.push(u8::from(self.waited));
        for (addr_key, at) in &self.moments {
            bytes.extend_from_slice(addr_key);
            bytes.extend_from_slice(&at.to_be_bytes());
        }
        bytes
    }

    /// `None` for anything that is not a plan written by [`Self::encode`] (it is then dropped).
    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HEADER || !(bytes.len() - HEADER).is_multiple_of(40) || bytes[8] > 1 {
            return None;
        }
        let total = u32::from_be_bytes(bytes[0..4].try_into().ok()?);
        let left = u32::from_be_bytes(bytes[4..8].try_into().ok()?);
        let moments = bytes[HEADER..]
            .chunks_exact(40)
            .map(|chunk| {
                let (key, at) = chunk.split_at(32);
                Some((key.try_into().ok()?, i64::from_be_bytes(at.try_into().ok()?)))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { total, left, waited: bytes[8] == 1, moments })
    }
}

impl LocalStore {
    /// The «upload everything now» under way (some turn still to come), if any.
    pub fn upload_plan(&self) -> Result<Option<UploadPlan>> {
        Ok(self.last_upload()?.filter(|plan| !plan.is_over()))
    }

    /// The last «upload everything now», under way or over (its result). One left half-written is dropped.
    pub fn last_upload(&self) -> Result<Option<UploadPlan>> {
        let Some(bytes) = self.get_meta(UPLOAD_PLAN_KEY)? else { return Ok(None) };
        let plan = UploadPlan::decode(&bytes);
        if plan.is_none() {
            self.clear_upload_plan()?;
        }
        Ok(plan)
    }

    /// Keeps `plan` (a new one, or its moments drawn again), in place of the last one.
    pub fn set_upload_plan(&self, plan: &UploadPlan) -> Result<()> {
        self.set_meta(UPLOAD_PLAN_KEY, &plan.encode())
    }

    /// Forgets the plan and its result.
    pub fn clear_upload_plan(&self) -> Result<()> {
        self.exec("DELETE FROM meta WHERE key = ?1", [UPLOAD_PLAN_KEY])
    }

    /// Mailbox `addr_key` has had its turn: taken off the plan with what came of it (`complete`: nothing of it left
    /// behind; `waited`: the server asked to wait), in one transaction. Returns the plan as it is now.
    pub fn upload_done(&self, addr_key: &Bytes32, complete: bool, waited: bool) -> Result<UploadPlan> {
        self.write(|tx| {
            let sql = "SELECT value FROM meta WHERE key = ?1";
            let bytes = super::first(tx, sql, [UPLOAD_PLAN_KEY], |r| r.get::<_, Vec<u8>>(0))?;
            let mut plan = bytes.as_deref().and_then(UploadPlan::decode).unwrap_or_default();
            if plan.holds(addr_key) {
                plan.moments.retain(|(key, _)| key != addr_key);
                plan.left = plan.left.saturating_add(u32::from(!complete));
                plan.waited |= waited;
            }
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![UPLOAD_PLAN_KEY, plan.encode()],
            )?;
            Ok(plan)
        })
    }

    /// Our mailboxes (not abandoned) with anything waiting that a restore would miss: sent copies (whatever their age
    /// or moment, not given up), read marks (with `read_marks`) or delete marks (with `deletes`), those set ahead too.
    /// A copy envelope's own read mark does not count (as in [`LocalStore::backup_counts_of`]). In a stable order.
    /// Read marks that stay between the installations ([`LocalStore::marks_local`]) never count.
    pub fn mailboxes_to_upload(&self, read_marks: bool, deletes: bool) -> Result<Vec<Bytes32>> {
        let read_marks = read_marks && !self.marks_local()?;
        let sql = "WITH active(addr_key) AS (SELECT addr_key FROM addresses WHERE abandoned_at IS NULL)
                   SELECT s.addr_key FROM sent_copies c JOIN sent_messages s ON s.id = c.sent_id
                     WHERE c.gave_up_at IS NULL AND s.addr_key IN active
                   UNION SELECT m.addr_key FROM read_marks r JOIN messages m ON m.id = r.message_id
                     WHERE ?1 AND m.addr_key IN active
                   UNION SELECT addr_key FROM delete_marks WHERE ?2 AND addr_key IN active
                   ORDER BY 1";
        self.query_all(sql, params![read_marks, deletes], |r| r.get(0))
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::store::{Address, BackupCounts, MessageFlags, NewMessage, ParsedFields, SlotKind, StoreScope};

    fn fresh() -> (TempDir, LocalStore) {
        let dir = TempDir::new().unwrap();
        let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
        let store = LocalStore::open(&dir.path().join("sub").join("nightmail.db"), &[7; 32], &scope).unwrap();
        for b in 1..=4u8 {
            let display = format!("a{b}@nightmail.local");
            let (kind, j, name, created_at) = (SlotKind::Alias, u32::from(b), None, 100);
            let address = Address { addr_key: [b; 32], kind, n: 0, j, display, name, created_at };
            store.insert_address(&address).unwrap();
        }
        (dir, store)
    }

    #[test]
    fn the_plan_is_kept_taken_off_one_mailbox_at_a_time_and_its_result_stays_after_the_end() {
        let (_dir, s) = fresh();
        assert_eq!(s.upload_plan().unwrap(), None);
        let moments = vec![([1; 32], 1_000_010), ([2; 32], 1_000_042)];
        let plan = UploadPlan { total: 2, moments, ..UploadPlan::default() };
        s.set_upload_plan(&plan).unwrap();
        assert_eq!(s.upload_plan().unwrap(), Some(plan.clone()), "kept in the store");
        assert!(plan.holds(&[2; 32]) && !plan.holds(&[3; 32]));
        let left = s.upload_done(&[1; 32], false, true).unwrap();
        let expected = UploadPlan { total: 2, left: 1, waited: true, moments: vec![([2; 32], 1_000_042)] };
        assert_eq!(left, expected);
        assert_eq!(s.upload_plan().unwrap(), Some(left));
        let over = s.upload_done(&[2; 32], true, false).unwrap();
        assert!(over.is_over());
        assert_eq!((over.total, over.left, over.waited), (2, 1, true), "what the turns could not do");
        assert_eq!(s.upload_plan().unwrap(), None, "nothing under way");
        assert_eq!(s.last_upload().unwrap(), Some(over.clone()), "the result stays");
        assert_eq!(s.upload_done(&[2; 32], false, false).unwrap(), over, "a turn already over counts once");
        s.clear_upload_plan().unwrap();
        assert_eq!(s.last_upload().unwrap(), None);
        s.set_meta(UPLOAD_PLAN_KEY, &[0, 0, 0, 1, 9]).unwrap();
        assert_eq!(s.last_upload().unwrap(), None, "half-written: dropped");
        assert_eq!(s.get_meta(UPLOAD_PLAN_KEY).unwrap(), None);
    }

    #[test]
    fn every_mailbox_with_anything_a_restore_would_miss_is_to_upload_young_copies_and_marks_set_ahead_too() {
        let (_dir, s) = fresh();
        assert!(s.mailboxes_to_upload(true, true).unwrap().is_empty());
        let now = 1_900_000_000;
        // Mailbox 1: a copy queued this very second, due in hours.
        let sent = crate::store::NewSentMessage {
            message_id: [1; 16],
            addr_key: [1; 32],
            from_addr: "a1@nightmail.local".into(),
            to_addr: "b@nightmail.local".into(),
            subject: "s".into(),
            body: zeroize::Zeroizing::new("b".into()),
            sent_at: 10,
            in_reply_to: None,
        };
        let id = s.insert_sent(&sent).unwrap().id();
        s.queue_sent_copy(id, &[0xb0; 32], now, now + 6 * 3600).unwrap();
        // Mailbox 2: a delete mark set an hour ahead. Mailbox 3: only a copy's read mark. Mailbox 4: abandoned.
        let mark = "INSERT INTO delete_marks (addr_key, server_id, queued_at) VALUES (?1, ?2, ?3)";
        s.exec(mark, params![[2u8; 32], "d", now + 3600]).unwrap();
        s.exec(mark, params![[4u8; 32], "d", now]).unwrap();
        let mark = "INSERT INTO copy_read_marks (addr_key, server_id, queued_at) VALUES (?1, ?2, ?3)";
        s.exec(mark, params![[3u8; 32], "c", now]).unwrap();
        s.abandon_address(&[4; 32], now).unwrap();
        assert_eq!(s.mailboxes_to_upload(true, true).unwrap(), [[1; 32], [2; 32]], "a copy's read mark: nothing lost");
        assert_eq!(s.mailboxes_to_upload(true, false).unwrap(), [[1; 32]], "deletes refused: they cannot go now");
        s.give_up_sent_copy(id, now).unwrap();
        assert_eq!(s.mailboxes_to_upload(true, true).unwrap(), [[2; 32]], "a copy given up never goes");
    }

    #[test]
    fn the_card_counts_neither_a_copys_read_mark_nor_what_the_server_refuses_nor_a_deleted_mail_twice() {
        let (_dir, s) = fresh();
        let mark = "INSERT INTO copy_read_marks (addr_key, server_id, queued_at) VALUES (?1, ?2, ?3)";
        s.exec(mark, params![[3u8; 32], "c", 5]).unwrap();
        assert_eq!(s.backup_counts().unwrap(), BackupCounts::default(), "a copy's read mark: a restore misses nothing");
        let new = |server_id: &str| NewMessage {
            addr_key: [1; 32],
            server_id: server_id.into(),
            received_at: 1,
            size_bucket: 4096,
            raw: b"Subject: x\r\n\r\ny".to_vec(),
            parsed: ParsedFields::default(),
        };
        let read = s.insert_message(&new("r")).unwrap().unwrap();
        let gone = s.insert_message(&new("g")).unwrap().unwrap();
        s.set_flags(read, &MessageFlags { is_read: Some(true), ..Default::default() }).unwrap();
        s.set_flags(gone, &MessageFlags { deleted: Some(true), ..Default::default() }).unwrap();
        // Whatever the deletion did with the read mark of `g`, the deleted mail counts once.
        s.exec("INSERT OR IGNORE INTO read_marks (message_id, is_read, queued_at) VALUES (?1, 1, 5)", [gone]).unwrap();
        let counts = |read, deletes| s.backup_counts_of(read, deletes).unwrap().marks;
        assert_eq!(counts(true, true), 1, "the read mark stays between the installations: only the deleted one");
        s.set_marks_local(false).unwrap();
        s.exec("INSERT OR IGNORE INTO read_marks (message_id, is_read, queued_at) VALUES (?1, 1, 5)", [read]).unwrap();
        assert_eq!(counts(true, true), 2, "one read, one deleted");
        assert_eq!(counts(true, false), 2, "deletes refused: the deleted mail's read mark is all that can go");
        assert_eq!(counts(false, true), 1, "read marks refused");
        assert_eq!(counts(false, false), 0);
    }
}
