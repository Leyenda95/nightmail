//! Backpacks (migration v22; the format is `crate::pack`): what of this installation's
//! history goes in one, and how one is joined with what is here.
//!
//! **What goes**: received mail (with its read, starred, archived and deleted marks), sent mail that went out or failed,
//! the tombstones of deleted sent mail and the conversations through private boxes. Not what this installation alone
//! knows how to finish (mail still going out, marks waiting for the server), nor addresses, plan or money: those come
//! from the 24 words and the chain. Mail of abandoned addresses stays hidden here and does not travel.
//!
//! **A deleted mail travels as its tombstone only**: which mail of which mailbox it was and, for
//! end-to-end mail, the sender's key and id that tell its other copies. Not when it came, its size, what it answered
//! nor anything else, and a tombstone joined here is linked to no conversation.
//!
//! **Who sent an end-to-end mail is checked again where a copy is joined**. A pack opened with the 24
//! words alone says nothing of who made it, so its word that a sender was verified is not taken: each such mail
//! travels with its signed text (`sender_proofs`, or `sender_checks` while it is still being checked), is stored as
//! not verified with a sender check, and becomes verified, and what its signed text says, only when the sync looks
//! its sender up and the signature checks (`mail::inbox::recheck`). One that travels without its signed text (verified
//! before they were kept) stays unverified. Only the pack of a pairing, which the device in front of the user sealed,
//! is taken at its word ([`LocalStore::join_pack`]'s `trusted`).
//!
//! **Joining only adds.** What is here is never replaced nor undone: a mail known here keeps its own marks, one
//! deleted here does not come back, and one deleted there is not stored. The one thing filled in is a mail that had
//! come without its attachments. So an old pack does no harm, and one cut half way can be opened again.

use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::receipts::Progress;
use super::{Bytes32, Conversation, LearnedFrom, LocalStore, Result, StoreError, first};

/// `meta` key: the last copy made here ([`LastCopy`], JSON).
const LAST_COPY: &str = "packs.last";
/// `meta` key: the upload under way ([`PackUpload`], JSON).
const UPLOAD: &str = "packs.upload";
/// `meta` key: the name the profile's other devices show for this one.
const DEVICE_NAME: &str = "devices.name";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "kebab-case")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum CopyKind {
    File,
    Server,
    Paired,
}

/// The last copy of the whole history made here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastCopy {
    pub at: i64,
    pub kind: CopyKind,
}

/// A pack made and not yet on the server whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackUpload {
    /// Its name on the server (hex).
    pub upload: String,
    pub chunks: u32,
    pub made_at: i64,
}

/// What a record holds (`crate::pack::Record::kind`).
const RECEIVED: u8 = 1;
const SENT: u8 = 2;
const SENT_DELETED: u8 = 3;
const CONVERSATION: u8 = 4;

/// One thing of the history, as a record of a pack.
pub struct PackItem {
    pub kind: u8,
    pub fields: Zeroizing<Vec<u8>>,
    pub content: Zeroizing<Vec<u8>>,
}

/// Takes the attachments out of a MIME; `None`: it has none.
pub type Trim = fn(&[u8]) -> Option<Vec<u8>>;

/// Where each thing of the history is, in the order it goes in a pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackEntry {
    Received(i64),
    Sent(i64),
    SentDeleted(i64),
    Conversation(i64),
}

/// What joining some records did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Joined {
    /// Mails that were not here, or not whole.
    pub added: u32,
    /// Mails already here.
    pub known: u32,
    /// Mails of addresses this installation does not have.
    pub no_address: u32,
}

impl Joined {
    pub fn add(&mut self, other: Self) {
        self.added += other.added;
        self.known += other.known;
        self.no_address += other.no_address;
    }
}

/// Keys and ids go as hex. What a later version adds is ignored, and what an earlier one lacks takes its default.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct ReceivedFields {
    addr_key: String,
    server_id: String,
    received_at: i64,
    size_bucket: u32,
    from_addr: Option<String>,
    subject: Option<String>,
    sent_at: Option<i64>,
    preview: Option<String>,
    is_read: bool,
    starred: bool,
    archived: bool,
    deleted: bool,
    e2e: bool,
    verified: bool,
    sender_addr_key: Option<String>,
    sender_message_id: Option<String>,
    sender_date: Option<i64>,
    sender_problem: Option<String>,
    in_reply_to: Option<String>,
    via_smtp: Option<bool>,
    trimmed: bool,
    /// Where the MIME ends in the content; after it, the signed mail whose sender was still being looked up.
    raw_length: usize,
}

#[derive(Serialize, Deserialize)]
struct RecipientFields {
    address: String,
    addr_key: Option<String>,
    status: String,
    failure: Option<String>,
    #[serde(default)]
    reply_hidden: bool,
    /// What is known since the server took it (`store::receipts`).
    #[serde(default)]
    progress: Option<Progress>,
}

#[derive(Serialize, Deserialize)]
struct SentFields {
    message_id: String,
    addr_key: String,
    from_addr: String,
    to_addr: String,
    subject: String,
    sent_at: i64,
    status: String,
    failure: Option<String>,
    to_addr_key: Option<String>,
    in_reply_to: Option<String>,
    recipients: Vec<RecipientFields>,
}

#[derive(Serialize, Deserialize)]
struct SentDeletedFields {
    message_id: String,
    addr_key: String,
}

#[derive(Serialize, Deserialize)]
struct ConversationFields {
    addr_key: String,
    peer_key: String,
    peer_offer: Option<String>,
}

fn to_hex(bytes: Option<Vec<u8>>) -> Option<String> {
    bytes.map(hex::encode)
}

fn from_hex<const N: usize>(text: &str) -> Result<[u8; N]> {
    hex::decode(text).ok().and_then(|b| b.try_into().ok()).ok_or(StoreError::OutOfRange)
}

fn from_hex_opt<const N: usize>(text: Option<&String>) -> Result<Option<[u8; N]>> {
    text.map(|t| from_hex(t)).transpose()
}

fn item(kind: u8, fields: &impl Serialize, content: Vec<u8>) -> Result<PackItem> {
    let fields = Zeroizing::new(serde_json::to_vec(fields).map_err(|_| StoreError::Db)?);
    Ok(PackItem { kind, fields, content: Zeroizing::new(content) })
}

fn fields<T: for<'de> Deserialize<'de>>(item: &PackItem) -> Result<T> {
    serde_json::from_slice(&item.fields).map_err(|_| StoreError::OutOfRange)
}

fn exists(tx: &Transaction<'_>, sql: &str, args: impl rusqlite::Params) -> Result<bool> {
    Ok(tx.query_row(sql, args, |_| Ok(())).optional()?.is_some())
}

impl LocalStore {
    fn json<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Result<Option<T>> {
        Ok(self.get_meta(key)?.and_then(|bytes| serde_json::from_slice(&bytes).ok()))
    }

    pub fn last_copy(&self) -> Result<Option<LastCopy>> {
        self.json(LAST_COPY)
    }

    pub fn set_last_copy(&self, copy: &LastCopy) -> Result<()> {
        self.set_meta(LAST_COPY, &serde_json::to_vec(copy).map_err(|_| StoreError::Db)?)
    }

    pub fn pack_upload(&self) -> Result<Option<PackUpload>> {
        self.json(UPLOAD)
    }

    pub fn set_pack_upload(&self, upload: Option<&PackUpload>) -> Result<()> {
        match upload {
            Some(upload) => self.set_meta(UPLOAD, &serde_json::to_vec(upload).map_err(|_| StoreError::Db)?),
            None => self.exec("DELETE FROM meta WHERE key = ?1", [UPLOAD]),
        }
    }

    pub fn device_name(&self) -> Result<Option<String>> {
        Ok(self.get_meta(DEVICE_NAME)?.and_then(|bytes| String::from_utf8(bytes).ok()))
    }

    pub fn set_device_name(&self, name: &str) -> Result<()> {
        self.set_meta(DEVICE_NAME, name.as_bytes())
    }

    /// Whether there is any mail here that a copy would keep.
    pub fn has_history(&self) -> Result<bool> {
        let sql = concat!(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE deleted = 0 AND ", visible!(), ")
               OR EXISTS(SELECT 1 FROM sent_messages WHERE ", visible!(), ")"
        );
        Ok(self.query_opt(sql, [], |r| r.get(0))?.unwrap_or(false))
    }

    /// Whether this installation has a history of its own, so that it is no new device waiting for one: the profile
    /// was created here, a copy was made or a history brought here, or mail from before the restore is here.
    pub fn has_own_history(&self) -> Result<bool> {
        let Some(restored) = self.restored_at()? else { return Ok(true) };
        if self.last_copy()?.is_some() {
            return Ok(true);
        }
        let sql = "SELECT EXISTS(SELECT 1 FROM messages WHERE received_at < ?1)";
        Ok(self.query_opt(sql, [restored], |r| r.get(0))?.unwrap_or(false))
    }

    /// Everything that goes in a pack. What arrives while it is being made goes in the next one.
    pub fn pack_entries(&self) -> Result<Vec<PackEntry>> {
        let mut entries = Vec::new();
        let received = concat!("SELECT id FROM messages WHERE ", visible!(), " ORDER BY id");
        entries.extend(self.query_all(received, [], |r| Ok(PackEntry::Received(r.get(0)?)))?);
        let sent = concat!("SELECT id FROM sent_messages WHERE status <> 'queued' AND ", visible!(), " ORDER BY id");
        entries.extend(self.query_all(sent, [], |r| Ok(PackEntry::Sent(r.get(0)?)))?);
        let deleted = "SELECT rowid FROM deleted_sent ORDER BY rowid";
        entries.extend(self.query_all(deleted, [], |r| Ok(PackEntry::SentDeleted(r.get(0)?)))?);
        let conversations = "SELECT rowid FROM conversations ORDER BY rowid";
        entries.extend(self.query_all(conversations, [], |r| Ok(PackEntry::Conversation(r.get(0)?)))?);
        Ok(entries)
    }

    /// One of them, unless it went meanwhile. `trim` takes the attachments out of a MIME that is not end-to-end mail
    /// (`None`: it has none).
    pub fn pack_item(&self, entry: PackEntry, trim: Option<Trim>) -> Result<Option<PackItem>> {
        match entry {
            PackEntry::Received(id) => self.pack_received(id, trim),
            PackEntry::Sent(id) => self.pack_sent(id),
            PackEntry::SentDeleted(rowid) => {
                let sql = "SELECT message_id, addr_key FROM deleted_sent WHERE rowid = ?1";
                let row = self.query_opt(sql, [rowid], |r| {
                    Ok(SentDeletedFields {
                        message_id: hex::encode(r.get::<_, Vec<u8>>(0)?),
                        addr_key: hex::encode(r.get::<_, Vec<u8>>(1)?),
                    })
                })?;
                row.map(|fields| item(SENT_DELETED, &fields, Vec::new())).transpose()
            }
            PackEntry::Conversation(rowid) => {
                let sql = "SELECT addr_key, peer_key, peer_offer FROM conversations WHERE rowid = ?1";
                let row = self.query_opt(sql, [rowid], |r| {
                    Ok(ConversationFields {
                        addr_key: hex::encode(r.get::<_, Vec<u8>>(0)?),
                        peer_key: hex::encode(r.get::<_, Vec<u8>>(1)?),
                        peer_offer: to_hex(r.get(2)?),
                    })
                })?;
                row.map(|fields| item(CONVERSATION, &fields, Vec::new())).transpose()
            }
        }
    }

    fn pack_received(&self, id: i64, trim: Option<Trim>) -> Result<Option<PackItem>> {
        let sql = "SELECT addr_key, server_id, received_at, size_bucket, from_addr, subject, sent_at, preview, is_read,
                     starred, archived, deleted, e2e, sender_verified, sender_addr_key, sender_message_id, sender_date,
                     sender_problem, in_reply_to, via_smtp, trimmed, raw,
                     COALESCE((SELECT plaintext FROM sender_checks c WHERE c.message_id = messages.id),
                              (SELECT plaintext FROM sender_proofs p WHERE p.message_id = messages.id))
                   FROM messages WHERE id = ?1";
        let map = |r: &Row<'_>| -> rusqlite::Result<(ReceivedFields, Vec<u8>, Option<Vec<u8>>)> {
            let fields = ReceivedFields {
                addr_key: hex::encode(r.get::<_, Vec<u8>>(0)?),
                server_id: r.get(1)?,
                received_at: r.get(2)?,
                size_bucket: r.get(3)?,
                from_addr: r.get(4)?,
                subject: r.get(5)?,
                sent_at: r.get(6)?,
                preview: r.get(7)?,
                is_read: r.get(8)?,
                starred: r.get(9)?,
                archived: r.get(10)?,
                deleted: r.get(11)?,
                e2e: r.get(12)?,
                verified: r.get(13)?,
                sender_addr_key: to_hex(r.get(14)?),
                sender_message_id: to_hex(r.get(15)?),
                sender_date: r.get(16)?,
                sender_problem: r.get(17)?,
                in_reply_to: to_hex(r.get(18)?),
                via_smtp: r.get(19)?,
                trimmed: r.get(20)?,
                raw_length: 0,
            };
            Ok((fields, r.get(21)?, r.get(22)?))
        };
        let Some((mut fields, mut raw, check)) = self.query_opt(sql, [id], map)? else { return Ok(None) };
        if fields.deleted {
            // Only its tombstone: what was deleted is not copied anywhere, nor when it came, its size or whose it was.
            raw = Vec::new();
            fields = fields.tombstone();
        } else if !fields.e2e
            && let Some(short) = trim.and_then(|trim| trim(&raw))
        {
            raw = short;
            fields.trimmed = true;
        }
        fields.raw_length = raw.len();
        if let Some(check) = check.filter(|_| !fields.deleted) {
            raw.extend_from_slice(&check);
        }
        item(RECEIVED, &fields, raw).map(Some)
    }

    fn pack_sent(&self, id: i64) -> Result<Option<PackItem>> {
        let sql = "SELECT message_id, addr_key, from_addr, to_addr, subject, sent_at, status, failure, to_addr_key,
                     in_reply_to, body FROM sent_messages WHERE id = ?1 AND status <> 'queued'";
        let map = |r: &Row<'_>| -> rusqlite::Result<(SentFields, String)> {
            let fields = SentFields {
                message_id: hex::encode(r.get::<_, Vec<u8>>(0)?),
                addr_key: hex::encode(r.get::<_, Vec<u8>>(1)?),
                from_addr: r.get(2)?,
                to_addr: r.get(3)?,
                subject: r.get(4)?,
                sent_at: r.get(5)?,
                status: r.get(6)?,
                failure: r.get(7)?,
                to_addr_key: to_hex(r.get(8)?),
                in_reply_to: to_hex(r.get(9)?),
                recipients: Vec::new(),
            };
            Ok((fields, r.get(10)?))
        };
        let Some((mut fields, body)) = self.query_opt(sql, [id], map)? else { return Ok(None) };
        let sql = "SELECT address, addr_key, status, failure, reply_hidden FROM sent_recipients
                   WHERE sent_id = ?1 ORDER BY position";
        fields.recipients = self.query_all(sql, [id], |r| {
            Ok(RecipientFields {
                address: r.get(0)?,
                addr_key: to_hex(r.get(1)?),
                status: r.get(2)?,
                failure: r.get(3)?,
                reply_hidden: r.get(4)?,
                progress: None,
            })
        })?;
        for r in &mut fields.recipients {
            if let Some(peer) = from_hex_opt::<32>(r.addr_key.as_ref())? {
                let (me, message_id) = (from_hex(&fields.addr_key)?, from_hex(&fields.message_id)?);
                r.progress = super::receipts::progress(&self.conn(), &me, &peer, &message_id)?;
            }
        }
        item(SENT, &fields, body.into_bytes()).map(Some)
    }

    /// Joins some records of a pack with what is here, all or none (see the module). A kind this version does not know
    /// is left aside; one badly formed is `OutOfRange`. `trusted`: the pack of a pairing, whose word that a sender was
    /// verified is taken; any other pack's is not.
    pub fn join_pack(&self, items: &[PackItem], trusted: bool, now: i64) -> Result<Joined> {
        let mut joined = Joined::default();
        let mut conversations = Vec::new();
        self.write(|tx| {
            for item in items {
                match item.kind {
                    RECEIVED => joined.add(join_received(tx, fields(item)?, &item.content, trusted, now)?),
                    SENT => joined.add(join_sent(tx, &fields(item)?, &item.content, now)?),
                    SENT_DELETED => {
                        let f: SentDeletedFields = fields(item)?;
                        let (message_id, addr_key) = (from_hex::<16>(&f.message_id)?, from_hex::<32>(&f.addr_key)?);
                        tx.execute(
                            "INSERT INTO deleted_sent (message_id, addr_key) SELECT ?1, ?2
                             WHERE NOT EXISTS(SELECT 1 FROM sent_messages WHERE message_id = ?1) ON CONFLICT DO NOTHING",
                            params![message_id, addr_key],
                        )?;
                    }
                    CONVERSATION => {
                        let f: ConversationFields = fields(item)?;
                        let offer = from_hex_opt::<{ crate::boxes::OFFER_LENGTH }>(f.peer_offer.as_ref())?
                            .filter(|offer| crate::boxes::WriteCap::from_offer(offer).is_ok());
                        conversations.push(Conversation {
                            addr_key: from_hex(&f.addr_key)?,
                            peer_key: from_hex(&f.peer_key)?,
                            peer_offer: offer.map(|offer| Zeroizing::new(offer.to_vec())),
                        });
                    }
                    _ => {}
                }
            }
            Ok(())
        })?;
        self.conversations_learned(&conversations, LearnedFrom::Device)?;
        Ok(joined)
    }
}

const ADDED: Joined = Joined { added: 1, known: 0, no_address: 0 };
const KNOWN: Joined = Joined { added: 0, known: 1, no_address: 0 };
const NO_ADDRESS: Joined = Joined { added: 0, known: 0, no_address: 1 };

fn has_address(tx: &Transaction<'_>, addr_key: &Bytes32) -> Result<bool> {
    exists(tx, "SELECT 1 FROM addresses WHERE addr_key = ?1", [addr_key])
}

impl ReceivedFields {
    /// What travels of a deleted mail: which one it was, and for end-to-end mail what tells its other
    /// copies. Everything else as if it had never been known.
    fn tombstone(self) -> Self {
        let e2e = self.e2e;
        Self {
            addr_key: self.addr_key,
            server_id: self.server_id,
            deleted: true,
            e2e,
            sender_addr_key: self.sender_addr_key.filter(|_| e2e),
            sender_message_id: self.sender_message_id.filter(|_| e2e),
            // The store wants one for end-to-end mail: none of its own.
            sender_date: e2e.then_some(0),
            ..Self::default()
        }
    }
}

fn join_received(tx: &Transaction<'_>, f: ReceivedFields, content: &[u8], trusted: bool, now: i64) -> Result<Joined> {
    // A tombstone is taken for no more than one, whatever else its pack says of it.
    let f = if f.deleted { ReceivedFields { raw_length: 0, ..f.tombstone() } } else { f };
    let content = if f.deleted { &[][..] } else { content };
    let addr_key: Bytes32 = from_hex(&f.addr_key)?;
    if !has_address(tx, &addr_key)? {
        // A tombstone of an address that is not here hides nothing here either.
        return Ok(if f.deleted { Joined::default() } else { NO_ADDRESS });
    }
    let (raw, check) = content.split_at_checked(f.raw_length).ok_or(StoreError::OutOfRange)?;
    let known = if f.deleted { Joined::default() } else { KNOWN };
    let here = "SELECT trimmed = 1 AND deleted = 0 FROM messages WHERE addr_key = ?1 AND server_id = ?2";
    if let Some(short) = first(tx, here, params![addr_key, f.server_id], |r| r.get::<_, bool>(0))? {
        if short && !f.trimmed && !f.deleted {
            let sql = "UPDATE messages SET raw = ?3, trimmed = 0 WHERE addr_key = ?1 AND server_id = ?2";
            tx.execute(sql, params![addr_key, f.server_id, raw])?;
            return Ok(ADDED);
        }
        return Ok(known);
    }
    let dropped = "SELECT 1 FROM e2e_dropped WHERE addr_key = ?1 AND server_id = ?2";
    if exists(tx, dropped, params![addr_key, f.server_id])? {
        return Ok(known);
    }
    let sender_addr_key = from_hex_opt::<32>(f.sender_addr_key.as_ref())?;
    let sender_message_id = from_hex_opt::<16>(f.sender_message_id.as_ref())?;
    let in_reply_to = from_hex_opt::<16>(f.in_reply_to.as_ref())?;
    // Verified by the pack's word only if it is a pairing's; otherwise by its signed text, later (see the module).
    let verified = f.e2e && f.verified && trusted;
    let rechecked = f.e2e && !f.deleted && !verified && !check.is_empty();
    // Said to be verified, with nothing to check it by: it stays unverified, as one whose sender was never found.
    let unproven = f.e2e && f.verified && !verified && !rechecked;
    let sender_problem = match (rechecked || unproven, f.sender_problem) {
        (true, None) => Some("sender-not-found".to_owned()),
        (_, problem) => problem.filter(|_| !verified),
    };
    if let (true, Some(sender), Some(message)) = (f.e2e, sender_addr_key, sender_message_id) {
        let key = (addr_key, sender, message);
        if super::inbox::verified_exists(tx, &key)? {
            return Ok(known);
        }
        if verified {
            super::inbox::remove_unverified_copies(tx, &key, None)?;
        }
    }
    for table in ["e2e_pending", "skipped_messages"] {
        let sql = format!("DELETE FROM {table} WHERE addr_key = ?1 AND server_id = ?2");
        tx.execute(&sql, params![addr_key, f.server_id])?;
    }
    tx.execute(
        "INSERT INTO messages (addr_key, server_id, received_at, size_bucket, raw, from_addr, subject, sent_at, preview,
           is_read, starred, archived, deleted, e2e, sender_verified, sender_addr_key, sender_message_id, sender_date,
           sender_problem, in_reply_to, via_smtp, trimmed)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
        params![
            addr_key,
            f.server_id,
            f.received_at,
            f.size_bucket,
            raw,
            f.from_addr,
            f.subject,
            f.sent_at,
            f.preview,
            f.is_read,
            f.starred,
            f.archived,
            f.deleted,
            f.e2e,
            verified,
            sender_addr_key,
            sender_message_id,
            f.sender_date,
            sender_problem,
            in_reply_to,
            f.via_smtp,
            f.trimmed
        ],
    )?;
    let id = tx.last_insert_rowid();
    if rechecked {
        let sql = "INSERT INTO sender_checks (message_id, plaintext, attempts, next_at) VALUES (?1, ?2, 0, ?3)";
        tx.execute(sql, params![id, check, now])?;
    } else if verified && !check.is_empty() {
        super::inbox::keep_proof(tx, id, check)?;
    }
    if !f.deleted {
        super::threads::link(tx, super::threads::Mail::Received(id))?;
    }
    Ok(if f.deleted { Joined::default() } else { ADDED })
}

fn join_sent(tx: &Transaction<'_>, f: &SentFields, body: &[u8], now: i64) -> Result<Joined> {
    let addr_key: Bytes32 = from_hex(&f.addr_key)?;
    let message_id: [u8; 16] = from_hex(&f.message_id)?;
    let here = "SELECT 1 FROM sent_messages WHERE message_id = ?1 UNION ALL SELECT 1 FROM deleted_sent WHERE message_id = ?1";
    let known = exists(tx, here, [message_id])?;
    if !known && !has_address(tx, &addr_key)? {
        return Ok(NO_ADDRESS);
    }
    for r in &f.recipients {
        if let (Some(peer), Some(p)) = (from_hex_opt::<32>(r.addr_key.as_ref())?, &r.progress) {
            super::receipts::learn(tx, (&addr_key, &peer, &message_id), p, now)?;
        }
    }
    if known {
        return Ok(KNOWN);
    }
    // One still going out never travels: two devices would send it.
    let settled = |status: &str| matches!(status, "sent" | "failed");
    let (first, others) = f.recipients.split_first().ok_or(StoreError::OutOfRange)?;
    if !settled(&f.status) || others.len() >= super::MAX_SENT_RECIPIENTS || !f.recipients.iter().all(|r| settled(&r.status)) {
        return Err(StoreError::OutOfRange);
    }
    let body = std::str::from_utf8(body).map_err(|_| StoreError::OutOfRange)?;
    tx.execute(
        "INSERT INTO sent_messages (message_id, addr_key, from_addr, to_addr, subject, body, sent_at, status, failure,
           to_addr_key, in_reply_to) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            message_id,
            addr_key,
            f.from_addr,
            f.to_addr,
            f.subject,
            body,
            f.sent_at,
            f.status,
            f.failure,
            from_hex_opt::<32>(f.to_addr_key.as_ref())?,
            from_hex_opt::<16>(f.in_reply_to.as_ref())?
        ],
    )?;
    let id = tx.last_insert_rowid();
    // The trigger wrote the first recipient as the message's; its own state may be another.
    tx.execute(
        "UPDATE sent_recipients SET addr_key = ?2, status = ?3, failure = ?4, reply_hidden = ?5
         WHERE sent_id = ?1 AND position = 0",
        params![id, from_hex_opt::<32>(first.addr_key.as_ref())?, first.status, first.failure, first.reply_hidden],
    )?;
    for (position, r) in (1_i64..).zip(others) {
        tx.execute(
            "INSERT INTO sent_recipients (sent_id, position, address, addr_key, status, failure, reply_hidden)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, position, r.address, from_hex_opt::<32>(r.addr_key.as_ref())?, r.status, r.failure, r.reply_hidden],
        )?;
    }
    super::threads::link(tx, super::threads::Mail::Sent(id))?;
    Ok(ADDED)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::store::{
        Address, MessageFilter, MessageFlags, NewMessage, NewRecipient, NewSentMessage, ParsedFields, SentFilter, SentState,
        SlotKind, StoreScope,
    };

    const ME: [u8; 32] = [1; 32];
    const BOB: [u8; 32] = [2; 32];
    const EVE: [u8; 32] = [3; 32];
    const NOW: i64 = 1_900_000_000;

    fn store(addresses: &[[u8; 32]]) -> (TempDir, LocalStore) {
        let dir = TempDir::new().unwrap();
        let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
        let store = LocalStore::open(&dir.path().join("db"), &[7; 32], &scope).unwrap();
        for (n, addr_key) in (0..).zip(addresses) {
            let address = Address {
                addr_key: *addr_key,
                kind: SlotKind::Mailbox,
                n,
                j: 0,
                display: format!("me{n}@nightmail.local"),
                name: None,
                created_at: 1,
            };
            store.insert_address(&address).unwrap();
        }
        (dir, store)
    }

    fn mail(server_id: &str, raw: &[u8]) -> NewMessage {
        NewMessage {
            addr_key: ME,
            server_id: server_id.into(),
            received_at: NOW,
            size_bucket: 4096,
            raw: raw.to_vec(),
            parsed: ParsedFields { subject: Some(format!("s-{server_id}")), ..ParsedFields::default() },
        }
    }

    fn e2e(id: u8, problem: Option<crate::mail::e2e::SenderProblem>, answers: Option<u8>) -> super::super::E2eMeta {
        super::super::E2eMeta {
            sender_addr_key: BOB,
            sender_message_id: [id; 16],
            sender_date: 5,
            sender_problem: problem,
            in_reply_to: answers.map(|b| [b; 16]),
        }
    }

    fn sent(id: u8) -> NewSentMessage {
        NewSentMessage {
            message_id: [id; 16],
            addr_key: ME,
            from_addr: "me0@nightmail.local".into(),
            to_addr: "bob@nightmail.local".into(),
            subject: format!("sent {id}"),
            body: Zeroizing::new("hola".into()),
            sent_at: NOW,
            in_reply_to: None,
        }
    }

    fn all_items(store: &LocalStore, trim: Option<Trim>) -> Vec<PackItem> {
        let entries = store.pack_entries().unwrap();
        entries.into_iter().filter_map(|e| store.pack_item(e, trim).unwrap()).collect()
    }

    fn subjects(store: &LocalStore) -> Vec<String> {
        let mut all: Vec<_> =
            store.list_messages(&MessageFilter::default()).unwrap().into_iter().filter_map(|m| m.parsed.subject).collect();
        all.sort();
        all
    }

    /// Created here, or restored with a copy made, a history brought or mail from before the restore: no new device.
    #[test]
    fn only_a_restored_installation_with_nothing_from_before_has_no_history_of_its_own() {
        let (_a, s) = store(&[ME]);
        assert!(s.has_own_history().unwrap(), "created here");
        s.mark_restored(NOW + 60).unwrap();
        assert!(!s.has_own_history().unwrap(), "restored, nothing here");
        let mut later = mail("later", b"MIME later");
        later.received_at = NOW + 120;
        s.insert_message(&later).unwrap();
        assert!(!s.has_own_history().unwrap(), "only mail that came after the restore");
        s.insert_message(&mail("before", b"MIME before")).unwrap();
        assert!(s.has_own_history().unwrap(), "mail from before the restore");
        let (_b, paired) = store(&[ME]);
        paired.mark_restored(NOW).unwrap();
        paired.set_last_copy(&LastCopy { at: NOW, kind: CopyKind::Paired }).unwrap();
        assert!(paired.has_own_history().unwrap(), "the history was brought here");
    }

    #[test]
    fn a_whole_history_arrives_with_its_marks_threads_and_tombstones() {
        use crate::mail::e2e::SenderProblem;
        let (_a, old) = store(&[ME]);
        let one = old.insert_message(&mail("one", b"MIME one")).unwrap().unwrap();
        old.set_flags(one, &MessageFlags { is_read: Some(true), starred: Some(true), ..Default::default() }).unwrap();
        let gone = old.insert_message(&mail("gone", b"secret")).unwrap().unwrap();
        old.set_flags(gone, &MessageFlags { deleted: Some(true), ..Default::default() }).unwrap();
        // A conversation: we wrote 9 to two people, Bob answered.
        let to = |address: &str, addr_key| NewRecipient { address: address.into(), addr_key, due_at: None, reply_hidden: false };
        let id = old.insert_sent_many(&sent(9), &[to("bob@nightmail.local", BOB), to("eve@nightmail.local", EVE)]).unwrap().id();
        old.set_recipient_state(id, 0, SentState::Sent).unwrap();
        old.set_recipient_state(id, 1, SentState::Failed(super::super::SendFailure::Network)).unwrap();
        old.insert_e2e_message(&mail("reply", b"MIME reply"), &e2e(4, None, Some(9))).unwrap();
        let check = super::super::NewSenderCheck { plaintext: b"signed", next_at: NOW };
        old.insert_e2e_checking(&mail("new", b"MIME new"), &e2e(5, Some(SenderProblem::SenderNotFound), None), check).unwrap();
        // One still going out stays, and one deleted leaves its tombstone.
        old.insert_sent(&sent(10)).unwrap();
        old.device_sent_deleted(&[11; 16], &ME, NOW, NOW).unwrap();
        old.conversation_offered(&ME, &BOB, crate::boxes::WriteCap::from_seed(&[8; 32]).offer().as_slice(), NOW).unwrap();

        old.sent_boxed(&ME, &BOB, &[9; 16], NOW, NOW).unwrap();

        let items = all_items(&old, None);
        assert!(items.iter().all(|i| !i.content.windows(6).any(|w| w == b"secret")), "what was deleted is not copied");
        let (_b, new) = store(&[ME]);
        assert_eq!(new.join_pack(&items, true, NOW).unwrap(), Joined { added: 4, known: 0, no_address: 0 });
        assert_eq!(subjects(&new), ["s-new", "s-one", "s-reply"]);
        let messages = new.list_messages(&MessageFilter::default()).unwrap();
        let find = |id: &str| messages.iter().find(|m| m.server_id == id).unwrap();
        assert!(find("one").is_read && find("one").starred && !find("reply").is_read);
        assert!(find("reply").sender_verified && find("new").sender_checking);
        assert_eq!(new.sender_check_plaintext(find("new").id).unwrap().unwrap().as_slice(), b"signed");
        assert_eq!(new.get_message(find("one").id).unwrap().unwrap().raw, b"MIME one");
        assert!(new.known_server_ids(&ME, &["gone".into()]).unwrap().contains("gone"), "not downloaded again");
        let there = new.list_sent(&SentFilter::default()).unwrap();
        assert_eq!(there.len(), 1);
        let states: Vec<_> = new.sent_recipients(there[0].id).unwrap().into_iter().map(|r| r.state).collect();
        assert_eq!(states, [SentState::Sent, SentState::Failed(super::super::SendFailure::Network)]);
        // Where it was left comes too, and a later copy adds what was learned since.
        let delivery = |s: &LocalStore| s.sent_recipients(s.find_sent(&[9; 16]).unwrap().unwrap()).unwrap()[0].delivery;
        assert_eq!(delivery(&new), super::super::Delivery::Boxed);
        old.add_unchecked_receipt(&ME, &BOB, b"block", NOW).unwrap();
        old.settle_receipt(&old.unchecked_receipts().unwrap()[0], Some(&[[9; 16]]), NOW).unwrap();
        let later: Vec<_> = all_items(&old, None).into_iter().filter(|i| i.kind == SENT).collect();
        assert_eq!(new.join_pack(&later, true, NOW).unwrap(), Joined { added: 0, known: 1, no_address: 0 });
        assert_eq!(delivery(&new), super::super::Delivery::Received);
        assert!(new.is_deleted_sent(&[11; 16]).unwrap());
        // The answer is in the conversation of what it answers.
        let (_, received) = new.messages_in_thread_of(find("reply").id).unwrap().unwrap();
        assert_eq!(received.len(), 1);
        let thread: i64 = new.query_opt("SELECT thread_id FROM sent_messages", [], |r| r.get(0)).unwrap().unwrap();
        assert_eq!(thread, find("reply").thread_id);
        assert_eq!(new.conversations().unwrap(), old.conversations().unwrap());
        assert!(!new.has_read_marks(&ME, i64::MAX).unwrap(), "nothing to tell the server");
        // Again: nothing changes.
        assert_eq!(new.join_pack(&items, true, NOW).unwrap(), Joined { added: 0, known: 4, no_address: 0 });
        assert_eq!(subjects(&new).len(), 3);
    }

    #[test]
    fn joining_never_undoes_what_was_done_here() {
        let (_a, old) = store(&[ME]);
        for id in ["a", "b"] {
            old.insert_message(&mail(id, b"x")).unwrap();
        }
        old.insert_sent(&sent(1)).unwrap();
        old.set_recipient_state(1, 0, SentState::Sent).unwrap();
        let items = all_items(&old, None);
        let (_b, here) = store(&[ME]);
        assert_eq!(here.join_pack(&items, true, NOW).unwrap().added, 3);
        let id_of = |s: &str| here.list_messages(&MessageFilter::default()).unwrap().iter().find(|m| m.server_id == s).unwrap().id;
        here.set_flags(id_of("a"), &MessageFlags { is_read: Some(true), archived: Some(true), ..Default::default() }).unwrap();
        here.set_flags(id_of("b"), &MessageFlags { deleted: Some(true), ..Default::default() }).unwrap();
        here.device_sent_deleted(&[1; 16], &ME, NOW, NOW).unwrap();
        assert_eq!(here.join_pack(&items, true, NOW).unwrap().added, 0);
        let left = here.list_messages(&MessageFilter::default()).unwrap();
        assert_eq!(left.len(), 1);
        assert!(left[0].is_read && left[0].archived);
        assert!(here.list_sent(&SentFilter::default()).unwrap().is_empty());
        // The other way round: deleted there, kept here.
        let theirs = all_items(&here, None);
        assert_eq!(old.join_pack(&theirs, true, NOW).unwrap().added, 0);
        assert_eq!(subjects(&old), ["s-a", "s-b"]);
        assert_eq!(old.list_sent(&SentFilter::default()).unwrap().len(), 1);
    }

    #[test]
    fn a_pack_without_attachments_is_filled_in_by_a_whole_one_and_never_the_other_way() {
        let (_a, old) = store(&[ME]);
        old.insert_message(&mail("a", b"text and attachment")).unwrap();
        let short = all_items(&old, Some(|raw| Some(raw[..4].to_vec())));
        let whole = all_items(&old, None);
        let (_b, new) = store(&[ME]);
        let raw = |s: &LocalStore| s.get_message(1).unwrap().unwrap().raw;
        assert_eq!(new.join_pack(&short, true, NOW).unwrap().added, 1);
        assert_eq!(raw(&new), b"text");
        assert_eq!(new.join_pack(&whole, true, NOW).unwrap().added, 1);
        assert_eq!(raw(&new), b"text and attachment");
        assert_eq!(new.join_pack(&short, true, NOW).unwrap().added, 0);
        assert_eq!(raw(&new), b"text and attachment");
    }

    #[test]
    fn mail_of_an_address_that_is_not_here_is_counted_and_an_odd_record_stores_nothing() {
        let (_a, old) = store(&[ME]);
        old.insert_message(&mail("a", b"x")).unwrap();
        let mut items = all_items(&old, None);
        let (_b, new) = store(&[EVE]);
        assert_eq!(new.join_pack(&items, true, NOW).unwrap(), Joined { added: 0, known: 0, no_address: 1 });
        let (_c, new) = store(&[ME]);
        // One of a later version is left aside; one that makes no sense undoes the whole batch.
        items.push(PackItem { kind: 200, fields: Zeroizing::new(b"?".to_vec()), content: Zeroizing::default() });
        assert_eq!(new.join_pack(&items, true, NOW).unwrap().added, 1);
        let (_d, new) = store(&[ME]);
        items.push(PackItem { kind: RECEIVED, fields: Zeroizing::new(b"?".to_vec()), content: Zeroizing::default() });
        assert!(new.join_pack(&items, true, NOW).is_err());
        assert!(subjects(&new).is_empty());
    }

    /// A pack opened with the 24 words alone is not taken at its word on who sent a mail.
    #[test]
    fn a_copy_is_not_taken_at_its_word_that_a_sender_was_verified() {
        let (_a, old) = store(&[ME]);
        // One verified with its signed text kept, one verified before they were kept.
        let super::super::E2eInsert::Stored { id: proven, .. } =
            old.insert_e2e_message(&mail("proven", b"MIME proven"), &e2e(4, None, None)).unwrap()
        else {
            panic!("stored")
        };
        old.keep_sender_proof(proven, b"signed proven").unwrap();
        old.insert_e2e_message(&mail("bare", b"MIME bare"), &e2e(5, None, None)).unwrap();
        let mut items = all_items(&old, None);
        // What someone with the 24 words could write: a mail said to be verified, with any text.
        let forged = ReceivedFields {
            addr_key: hex::encode(ME),
            server_id: "forged".into(),
            received_at: NOW,
            size_bucket: 4096,
            subject: Some("s-forged".into()),
            e2e: true,
            verified: true,
            sender_addr_key: Some(hex::encode(BOB)),
            sender_message_id: Some(hex::encode([6; 16])),
            sender_date: Some(5),
            raw_length: 4,
            ..ReceivedFields::default()
        };
        items.push(item(RECEIVED, &forged, b"fake".to_vec()).unwrap());

        let (_b, new) = store(&[ME]);
        assert_eq!(new.join_pack(&items, false, NOW).unwrap().added, 3);
        let messages = new.list_messages(&MessageFilter::default()).unwrap();
        let find = |id: &str| messages.iter().find(|m| m.server_id == id).unwrap();
        assert!(messages.iter().all(|m| !m.sender_verified), "none by the copy's word");
        assert!(find("proven").sender_checking, "checked again, by its signed text");
        assert_eq!(new.sender_check_plaintext(find("proven").id).unwrap().unwrap().as_slice(), b"signed proven");
        for bare in ["bare", "forged"] {
            assert!(!find(bare).sender_checking, "{bare}: nothing to check it by");
            assert_eq!(find(bare).sender_problem, Some(crate::mail::e2e::SenderProblem::SenderNotFound), "{bare}");
        }
        // Its sender found and its signature good: it becomes what its signed text says, and that text is kept.
        let id = find("proven").id;
        let (says, signed_by) = (mail("proven", b"MIME as signed"), e2e(4, None, None));
        let settled = new.settle_sender_check_as(id, b"signed proven", None, Some((&says, &signed_by))).unwrap();
        assert_eq!(settled, super::super::SenderCheckSettled::Verified { replaced: 0 });
        let now = new.get_message(id).unwrap().unwrap();
        assert!(now.summary.sender_verified);
        assert_eq!(now.raw, b"MIME as signed");
        let again = all_items(&new, None);
        assert!(again.iter().any(|i| i.content.ends_with(b"signed proven")), "it travels in the next copy");

        // The pack of a pairing is taken at its word, and the signed text comes along.
        let (_c, paired) = store(&[ME]);
        assert_eq!(paired.join_pack(&all_items(&old, None), true, NOW).unwrap().added, 2);
        assert!(paired.list_messages(&MessageFilter::default()).unwrap().iter().all(|m| m.sender_verified));
        assert!(all_items(&paired, None).iter().any(|i| i.content.ends_with(b"signed proven")));
    }

    /// Of a deleted mail only what names it travels, and a tombstone joined is in no conversation.
    #[test]
    fn a_tombstone_travels_with_nothing_but_what_names_it() {
        let (_a, old) = store(&[ME]);
        let to = |address: &str, addr_key| NewRecipient { address: address.into(), addr_key, due_at: None, reply_hidden: false };
        old.insert_sent_many(&sent(9), &[to("bob@nightmail.local", BOB)]).unwrap();
        let super::super::E2eInsert::Stored { id, .. } =
            old.insert_e2e_message(&mail("answer", b"MIME answer"), &e2e(4, None, Some(9))).unwrap()
        else {
            panic!("stored")
        };
        old.keep_sender_proof(id, b"signed answer").unwrap();
        old.set_flags(id, &MessageFlags { deleted: Some(true), starred: Some(true), ..Default::default() }).unwrap();
        let plain = old.insert_message(&mail("plain", b"MIME plain")).unwrap().unwrap();
        old.set_flags(plain, &MessageFlags { deleted: Some(true), ..Default::default() }).unwrap();
        let items: Vec<_> = all_items(&old, None).into_iter().filter(|i| i.kind == RECEIVED).collect();
        assert_eq!(items.len(), 2);
        for item in &items {
            assert!(item.content.is_empty(), "neither its text nor its signed text");
            let f: serde_json::Value = serde_json::from_slice(&item.fields).unwrap();
            let e2e = f["e2e"] == true;
            for (field, value) in f.as_object().unwrap() {
                let names = matches!(field.as_str(), "addr_key" | "server_id" | "deleted" | "e2e")
                    || (e2e && matches!(field.as_str(), "sender_addr_key" | "sender_message_id"));
                let empty = value.is_null() || value == false || value == 0;
                assert!(names || empty, "{field} = {value}");
            }
        }
        // Whatever a pack says of a deleted mail, only its tombstone is taken.
        let mut loud: ReceivedFields = serde_json::from_slice(&items[0].fields).unwrap();
        (loud.received_at, loud.size_bucket, loud.in_reply_to) = (NOW, 4096, Some(hex::encode([9; 16])));
        (loud.subject, loud.raw_length) = (Some("s-loud".into()), 3);
        let (_b, new) = store(&[ME]);
        let loud = [item(RECEIVED, &loud, b"raw".to_vec()).unwrap()];
        assert_eq!(new.join_pack(&loud, true, NOW).unwrap(), Joined::default());
        assert_eq!(new.join_pack(&items, true, NOW).unwrap(), Joined::default());
        let kept = "SELECT COUNT(*), SUM(length(raw)), SUM(received_at), SUM(size_bucket), COUNT(subject), COUNT(in_reply_to),
                      SUM(starred), SUM(sender_date) FROM messages WHERE deleted = 1";
        let row: (i64, i64, i64, i64, i64, i64, i64, i64) = new
            .query_opt(kept, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)))
            .unwrap()
            .unwrap();
        assert_eq!(row, (2, 0, 0, 0, 0, 0, 0, 0), "and with nothing it answers, it is in no conversation");
        assert!(new.known_server_ids(&ME, &["answer".into(), "plain".into()]).unwrap().len() == 2, "not downloaded again");
    }
}
