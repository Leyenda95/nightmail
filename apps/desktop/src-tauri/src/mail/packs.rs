//! The profile's backpack (server: `apps/server/src/boxes/packs.ts`): the sealed copy of
//! its history (`crate::pack`, `crate::store::PackItem`), made when the user asks, as a file of theirs or on the
//! server for a few days.
//!
//! **Name and keys** come from `H(seed, "packs")`: the server sees a random name that is no address's, some chunks of
//! one size, when they came and when they were read. Any device with the 24 words finds the pack and opens it, unless
//! it was made for a pairing (`super::devices`): then only the device approved on both screens can open it.
//!
//! **Going up**, the pack is first written whole in the profile's folder, sealed, and then sent chunk by chunk. Cut
//! half way (no network, the app closed), the next try asks the server what it misses and sends only that. The server
//! puts it in place of the one before at once, when it has it all. **Coming down** it is the same: what has come stays
//! in the folder, and the next try goes on from there. The chunks of one pack share one Tor circuit, as the server can
//! tell they are one pack anyway; nothing else goes on it.
//!
//! Not hidden: that a pack goes up or down, and its size roughly. The cover traffic does not cover it.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey};
use hkdf::Hkdf;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::client::{MailboxClient, PackOp, local_now};
use crate::crypto::random_bytes;
use crate::pack::{self, CHUNK, PackError, PackKey};
use crate::store::{CopyKind, Joined, LastCopy, LocalStore, PackItem, PackUpload, StoreError, Trim};
use crate::transport::{HttpResponse, TransportError};

const DOMAIN: &[u8] = b"nightmail/pack/v2";
/// What the time a signed order names is rounded down to (`PACK_OP_WINDOW_S` of the server): nothing finer of when
/// it was made, and good for some twenty minutes.
const ORDER_WINDOW: u64 = 600;
/// Our own files in the profile's folder: the pack going up, and what has come of one coming down.
const OUT_FILE: &str = "backpack-out.nmpack";
const IN_PREFIX: &str = "backpack-in-";
/// `meta` key: the file a copy is being written to, in a folder of the user's, until it has its name (a
/// copy cut by the app's end leaves it there, and [`Packs::tidy`] deletes it at the next opening).
const PART: &str = "packs.part";
const PART_SUFFIX: &str = ".part";
/// `meta` key: when the last pack this installation put on the server was made (decimal, as sealed in it). The
/// server's pack is never older than that.
const SERVER_MADE: &str = "packs.server-made";
/// Records joined in one transaction, and the bytes after which it ends sooner.
const BATCH_ITEMS: usize = 100;
const BATCH_BYTES: usize = 8 << 20;

/// Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacksConfig {
    /// Tries of one request before the whole thing is left for later.
    pub tries: u32,
    /// The wait after the first failed try; twice as long after each other one.
    pub retry: Duration,
    /// No wait is longer, whatever the server asks.
    pub max_wait: Duration,
    /// A pack made this long ago (seconds) and still not up is made again: the server forgets one half sent in 2 days.
    pub stale: i64,
}

impl Default for PacksConfig {
    fn default() -> Self {
        Self { tries: 7, retry: Duration::from_secs(2), max_wait: Duration::from_secs(60), stale: 36 * 3600 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacksError {
    /// The server could not be reached, or went quiet half way: the next try goes on from there.
    Offline,
    /// The server is too busy, or keeps no packs.
    Refused,
    /// Larger than the server takes, in bytes.
    TooLarge { max: u64 },
    /// All the room the server has for packs is taken.
    ServerFull,
    /// There is none on the server.
    NoPack,
    /// The server gave a pack made before the last one this installation put there: not joined.
    Older,
    Pack(PackError),
    /// The local database.
    Storage,
    /// Told to stop ([`Packs::stop`]).
    Stopped,
}

impl From<PackError> for PacksError {
    fn from(error: PackError) -> Self {
        Self::Pack(error)
    }
}

impl From<StoreError> for PacksError {
    fn from(_: StoreError) -> Self {
        Self::Storage
    }
}

impl From<std::io::Error> for PacksError {
    fn from(_: std::io::Error) -> Self {
        Self::Pack(PackError::Io)
    }
}

type Result<T> = std::result::Result<T, PacksError>;

/// What a pack of the history takes, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackSize {
    pub whole: u64,
    pub without_attachments: u64,
}

/// A pack on the server.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerPack {
    /// Its name (hex).
    pub upload: String,
    pub chunks: u32,
    /// Server time (Unix seconds) at which it goes.
    pub expires: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Staged {
    upload: String,
    missing: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct ServerState {
    current: Option<ServerPack>,
    staged: Option<Staged>,
    max_chunks: u32,
}

/// Told how many chunks are done, and of how many.
pub type Progress = Arc<dyn Fn(u32, u32) + Send + Sync>;

/// The secret of a pairing, if the pack is for one.
pub type Pairing = Option<Zeroizing<[u8; 32]>>;

pub struct Packs {
    store: Arc<LocalStore>,
    client: MailboxClient,
    /// The server's mail domain, in lower case: named in every signed order.
    server: String,
    seed: Zeroizing<[u8; 32]>,
    signing: SigningKey,
    dir: PathBuf,
    config: PacksConfig,
    work: Work,
    /// When the last pack joined here was made, as sealed in it ([`Self::joined_made_at`]).
    joined_made: Arc<Mutex<Option<i64>>>,
}

/// The work on files, on threads of its own that an aborted task does not stop: one at a time (two would write the same
/// file), and each gives up by itself once told to.
#[derive(Clone, Default)]
struct Work {
    one: Arc<Mutex<()>>,
    /// Goes up at each [`Packs::stop`].
    stops: Arc<AtomicU64>,
}

impl Work {
    async fn run<T: Send + 'static>(&self, work: impl FnOnce(&dyn Fn() -> Result<()>) -> Result<T> + Send + 'static) -> Result<T> {
        let (this, begun) = (self.clone(), self.stops.load(Ordering::SeqCst));
        blocking(move || {
            let _one = this.one.lock().unwrap_or_else(|e| e.into_inner());
            let go_on = || if this.stops.load(Ordering::SeqCst) == begun { Ok(()) } else { Err(PacksError::Stopped) };
            go_on()?;
            work(&go_on)
        })
        .await
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|_| PacksError::Storage)?
}

/// Where the pack at `path` is written until it is whole: beside it, under a name nothing there has.
fn beside(path: &Path) -> PathBuf {
    let mut beside = path.as_os_str().to_owned();
    beside.push(format!(".{}{PART_SUFFIX}", hex::encode(random_bytes::<4>())));
    PathBuf::from(beside)
}

/// Writes what is here to a pack at `path`, made at `made_at`: first at `beside` ([`beside`]), then in its place at
/// once. Its number of chunks.
fn make(
    store: &LocalStore,
    (path, beside): (&Path, &Path),
    key: &PackKey,
    (attachments, made_at): (bool, i64),
    go_on: &dyn Fn() -> Result<()>,
) -> Result<u32> {
    let written = (|| {
        let trim: Option<Trim> = if attachments { None } else { Some(super::parser::without_attachments) };
        let mut writer = pack::Writer::new(BufWriter::new(File::create_new(beside)?), key, made_at)?;
        for entry in store.pack_entries()? {
            go_on()?;
            if let Some(item) = store.pack_item(entry, trim)? {
                writer.record(item.kind, &item.fields, &item.content)?;
            }
        }
        let (out, chunks) = writer.finish()?;
        let file = out.into_inner().map_err(|_| PacksError::Pack(PackError::Io))?;
        // On the stick, not only on its way there, before anyone is told the copy is made.
        file.sync_all()?;
        u32::try_from(chunks).map_err(|_| PacksError::Pack(PackError::Io))
    })();
    let done = written.and_then(|chunks| std::fs::rename(beside, path).map(|()| chunks).map_err(PacksError::from));
    if done.is_err() {
        let _ = std::fs::remove_file(beside);
    }
    done
}

/// Joins the pack at `path` with what is here, unless it was made before `not_before` ([`PacksError::Older`]). What
/// was joined, and when the pack was made.
fn join(
    store: &LocalStore,
    path: &Path,
    key: &PackKey,
    (not_before, trusted): (Option<i64>, bool),
    go_on: &dyn Fn() -> Result<()>,
) -> Result<(Joined, i64)> {
    let mut reader = pack::Reader::new(BufReader::new(File::open(path)?), key)?;
    let made_at = reader.made_at();
    if not_before.is_some_and(|floor| made_at < floor) {
        return Err(PacksError::Older);
    }
    let mut joined = Joined::default();
    let mut batch: Vec<PackItem> = Vec::new();
    let mut bytes = 0;
    loop {
        go_on()?;
        let record = reader.record()?;
        let ended = record.is_none();
        if let Some(record) = record {
            bytes += record.content.len();
            batch.push(PackItem { kind: record.kind, fields: record.fields, content: record.content });
        }
        if ended || batch.len() >= BATCH_ITEMS || bytes >= BATCH_BYTES {
            joined.add(store.join_pack(&batch, trusted, local_now()).map_err(|error| match error {
                StoreError::OutOfRange => PacksError::Pack(PackError::Damaged),
                _ => PacksError::Storage,
            })?);
            batch.clear();
            bytes = 0;
        }
        if ended {
            return Ok((joined, made_at));
        }
    }
}

fn read_chunk(path: &Path, position: u32) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(u64::from(position) * CHUNK as u64))?;
    let mut chunk = vec![0; CHUNK];
    file.read_exact(&mut chunk)?;
    Ok(chunk)
}

/// What a commit names: SHA-256 of the SHA-256 of every chunk.
fn digest(path: &Path) -> Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut all = Sha256::new();
    let mut chunk = vec![0; CHUNK];
    for _ in 0..file.metadata()?.len() / CHUNK as u64 {
        file.read_exact(&mut chunk)?;
        all.update(Sha256::digest(&chunk));
    }
    Ok(all.finalize().into())
}

impl Packs {
    /// `seed`: `KeyManager::packs_seed`. `dir`: the profile's private folder, where its database is.
    /// `server`: the mail domain of the server, which every signed order names.
    pub fn new(
        store: Arc<LocalStore>,
        client: MailboxClient,
        server: &str,
        seed: Zeroizing<[u8; 32]>,
        dir: PathBuf,
        config: PacksConfig,
    ) -> Self {
        let mut sign = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(None, seed.as_ref()).expand(b"nightmail/pack/v1/sign", sign.as_mut()).expect("32 bytes");
        let signing = SigningKey::from_bytes(&sign);
        let server = server.to_ascii_lowercase();
        Self { store, client, server, signing, seed, dir, config, work: Work::default(), joined_made: Arc::default() }
    }

    /// Stops the work on files under way (the session locks, or the user cancels). What is on its way to or from the
    /// server stops with the task that awaits it.
    pub fn stop(&self) {
        self.work.stops.fetch_add(1, Ordering::SeqCst);
    }

    /// At an opening: deletes what a cut left here that no later try would use (a pack being written, or one for a
    /// pairing that ended with the session).
    pub async fn tidy(&self) -> Result<()> {
        let kept = self.unfinished().await?.is_some();
        if !kept {
            self.store.with(|s| s.set_pack_upload(None)).await?;
        }
        self.forget_part().await;
        let files = std::fs::read_dir(&self.dir)?;
        for file in files.flatten() {
            let name = file.file_name();
            let ours = name.to_str().is_some_and(|name| name.starts_with(OUT_FILE) && !(kept && name == OUT_FILE));
            if ours {
                let _ = std::fs::remove_file(file.path());
            }
        }
        Ok(())
    }

    /// Deletes the file a copy cut by the app's end left in the user's folder, if it is still what it was: a plain
    /// file under the name it was given (never what a link there points to).
    async fn forget_part(&self) {
        let Ok(Some(kept)) = self.store.with(|s| s.get_meta(PART)).await else { return };
        if kept.is_empty() {
            return;
        }
        if let Ok(path) = String::from_utf8(kept).map(PathBuf::from) {
            let ours = path.to_str().is_some_and(|p| p.ends_with(PART_SUFFIX));
            if ours && std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                let _ = std::fs::remove_file(&path);
            }
        }
        let _ = self.store.with(|s| s.set_meta(PART, b"")).await;
    }

    /// When the pack last joined here (a file, the server's, a pairing's) was made, as sealed in it: the date to show.
    pub fn joined_made_at(&self) -> Option<i64> {
        *self.joined_made.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn note_joined(&self, joined: Result<(Joined, i64)>) -> Result<Joined> {
        let (joined, made_at) = joined?;
        *self.joined_made.lock().unwrap_or_else(|e| e.into_inner()) = Some(made_at);
        Ok(joined)
    }

    fn id(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    fn key(&self, pairing: Pairing) -> PackKey {
        PackKey::new(&self.seed, pairing)
    }

    /// The body of an order: upload ‖ argument ‖ time ‖ signature. Signed over the order, the pack's id, the server's
    /// name and the server's time `time` rounded down: one kept by whoever saw it is of no use on
    /// another server, nor on this one later.
    fn signed(&self, op: PackOp, upload: &[u8; 16], argument: &[u8], time: u64) -> Vec<u8> {
        let time = (time - time % ORDER_WINDOW).to_be_bytes();
        let body = [&upload[..], argument, &time[..]].concat();
        let server = self.server.as_bytes();
        let length = u8::try_from(server.len()).expect("a domain name: at most 253 bytes");
        let signature = self.signing.sign(&[DOMAIN, &[op.code()], &self.id(), &[length], server, &body].concat());
        [&body[..], &signature.to_bytes()].concat()
    }

    /// Sends an order signed for the server's time now. If the server finds that time out of date (the clock heard
    /// was old), the time is asked again and the order signed again, once.
    async fn order(&self, op: PackOp, upload: &[u8; 16], argument: &[u8]) -> Result<HttpResponse> {
        let id = self.id();
        let mut time = self.client.unlinked_time().await.map_err(|_| PacksError::Offline)?;
        for last in [false, true] {
            let body = self.signed(op, upload, argument, time);
            let response = self.ask(|| self.client.pack_op(&id, op, body.clone())).await?;
            let stale = response.status == 400
                && serde_json::from_slice::<serde_json::Value>(&response.body).is_ok_and(|said| said["error"] == "stale");
            if last || !stale {
                return Ok(response);
            }
            time = self.client.unlinked_time_again().await.map_err(|_| PacksError::Offline)?;
        }
        Err(PacksError::Refused)
    }

    /// The history is whole in the device paired with this one.
    pub async fn note_paired(&self) -> Result<()> {
        self.note_copy(CopyKind::Paired).await
    }

    async fn note_copy(&self, kind: CopyKind) -> Result<()> {
        Ok(self.store.with(move |s| s.set_last_copy(&LastCopy { at: local_now(), kind })).await?)
    }

    /// What a copy would take, so that the user knows before it is made.
    pub async fn size(&self) -> Result<PackSize> {
        let store = Arc::clone(&self.store);
        let stops = self.work.clone();
        let begun = stops.stops.load(Ordering::SeqCst);
        // Not one at a time with the rest: it writes nothing.
        blocking(move || {
            let (mut whole, mut short) = (Vec::new(), Vec::new());
            let bytes = |item: &PackItem| item.fields.len() + item.content.len();
            for entry in store.pack_entries()? {
                if stops.stops.load(Ordering::SeqCst) != begun {
                    return Err(PacksError::Stopped);
                }
                whole.extend(store.pack_item(entry, None)?.as_ref().map(bytes));
                short.extend(store.pack_item(entry, Some(super::parser::without_attachments))?.as_ref().map(bytes));
            }
            Ok(PackSize { whole: pack::sealed_length(whole), without_attachments: pack::sealed_length(short) })
        })
        .await
    }

    /// Writes the pack to a file the user chose.
    pub async fn export(&self, path: PathBuf, attachments: bool) -> Result<()> {
        let (store, key) = (Arc::clone(&self.store), self.key(None));
        let part = beside(&path);
        self.work
            .run(move |go_on| {
                // Noted before it exists: if the app ends half way, the next opening deletes it.
                if let Some(noted) = part.to_str() {
                    store.set_meta(PART, noted.as_bytes())?;
                }
                let made = make(&store, (&path, &part), &key, (attachments, local_now()), go_on);
                // Whole and under its name, or deleted by `make`.
                let _ = store.set_meta(PART, b"");
                made
            })
            .await?;
        self.note_copy(CopyKind::File).await
    }

    /// Joins the pack in a file with what is here.
    pub async fn import(&self, path: PathBuf) -> Result<Joined> {
        let (store, key) = (Arc::clone(&self.store), self.key(None));
        let joined = self.work.run(move |go_on| join(&store, &path, &key, (None, false), go_on)).await;
        self.note_joined(joined)
    }

    /// Asks until there is an answer worth reading: no network, a `429` and a failing server are waited out.
    async fn ask<F>(&self, request: impl FnMut() -> F) -> Result<HttpResponse>
    where
        F: Future<Output = std::result::Result<HttpResponse, TransportError>>,
    {
        self.ask_times(self.config.tries, request).await
    }

    async fn ask_times<F>(&self, tries: u32, mut request: impl FnMut() -> F) -> Result<HttpResponse>
    where
        F: Future<Output = std::result::Result<HttpResponse, TransportError>>,
    {
        let mut wait = self.config.retry;
        let mut failed = PacksError::Offline;
        for attempt in 0..tries {
            let asked = match request().await {
                Ok(response) if response.status != 429 && !(500..=504).contains(&response.status) => return Ok(response),
                Ok(response) => {
                    failed = PacksError::Refused;
                    response.retry_after.map(Duration::from_secs)
                }
                Err(_) => {
                    failed = PacksError::Offline;
                    None
                }
            };
            if attempt + 1 < tries {
                tokio::time::sleep(asked.unwrap_or(wait).max(wait).min(self.config.max_wait)).await;
                wait = wait.saturating_mul(2);
            }
        }
        Err(failed)
    }

    async fn state(&self) -> Result<ServerState> {
        self.state_within(self.config.tries).await
    }

    async fn state_within(&self, tries: u32) -> Result<ServerState> {
        let id = self.id();
        let response = self.ask_times(tries, || self.client.pack_state(&id)).await?;
        if response.status != 200 {
            return Err(PacksError::Refused);
        }
        serde_json::from_slice(&response.body).map_err(|_| PacksError::Refused)
    }

    /// The pack on the server, if there is one, and the largest it takes (bytes). Someone waits for the answer on the
    /// screen: asked twice at most.
    pub async fn on_server(&self) -> Result<(Option<ServerPack>, u64)> {
        let state = self.state_within(self.config.tries.min(2)).await?;
        Ok((state.current, u64::from(state.max_chunks) * CHUNK as u64))
    }

    /// An upload left half way, if it can still go on.
    pub async fn unfinished(&self) -> Result<Option<PackUpload>> {
        let kept = self.store.with(|s| s.pack_upload()).await?;
        let path = self.dir.join(OUT_FILE);
        Ok(kept.filter(|up| {
            let whole = |m: std::fs::Metadata| m.len() == u64::from(up.chunks) * CHUNK as u64;
            local_now().saturating_sub(up.made_at) < self.config.stale && std::fs::metadata(&path).is_ok_and(whole)
        }))
    }

    /// Gives up an upload left half way.
    pub async fn forget_unfinished(&self) -> Result<()> {
        self.store.with(|s| s.set_pack_upload(None)).await?;
        let _ = std::fs::remove_file(self.dir.join(OUT_FILE));
        Ok(())
    }

    /// Puts the pack on the server: the one left half way if there is one, or a new one. Its name.
    pub async fn upload(&self, attachments: bool, progress: &Progress) -> Result<String> {
        let up = match self.unfinished().await? {
            Some(up) => up,
            None => {
                let up = self.make_upload(attachments, None).await?;
                let kept = up.clone();
                self.store.with(move |s| s.set_pack_upload(Some(&kept))).await?;
                up
            }
        };
        self.send(&up, progress).await?;
        let made = up.made_at.to_string().into_bytes();
        self.store.with(move |s| s.set_meta(SERVER_MADE, &made)).await?;
        self.note_copy(CopyKind::Server).await?;
        Ok(up.upload)
    }

    /// Puts on the server a pack only the other device of a pairing can open. Its name. One left half way is given up:
    /// there is room for one, and the secret of another pairing is gone. It counts as a copy only once the other device
    /// says it has it ([`Self::note_paired`]).
    pub async fn upload_paired(&self, secret: Zeroizing<[u8; 32]>, progress: &Progress) -> Result<String> {
        self.forget_unfinished().await?;
        // Not noted as one to go on with later, however this ends: nobody would be able to open it.
        let up = self.make_upload(true, Some(secret)).await?;
        let sent = self.send(&up, progress).await;
        if sent.is_err() {
            self.forget_unfinished().await?;
        }
        sent.map(|()| up.upload)
    }

    async fn make_upload(&self, attachments: bool, pairing: Pairing) -> Result<PackUpload> {
        let (store, key, path) = (Arc::clone(&self.store), self.key(pairing), self.dir.join(OUT_FILE));
        self.store.with(|s| s.set_pack_upload(None)).await?;
        let (part, made_at) = (beside(&path), local_now());
        let chunks = self.work.run(move |go_on| make(&store, (&path, &part), &key, (attachments, made_at), go_on)).await?;
        Ok(PackUpload { upload: hex::encode(random_bytes::<16>()), chunks, made_at })
    }

    async fn send(&self, up: &PackUpload, progress: &Progress) -> Result<()> {
        let id = self.id();
        let path = self.dir.join(OUT_FILE);
        let name: [u8; 16] =
            hex::decode(&up.upload).ok().and_then(|b| b.try_into().ok()).ok_or(PacksError::Storage)?;
        let digest = {
            let path = path.clone();
            blocking(move || digest(&path)).await?
        };
        let chunks = up.chunks.to_be_bytes();
        // Twice at most: what was begun may have gone (two days, or another device began one meanwhile).
        for _ in 0..2 {
            let response = self.order(PackOp::Begin, &name, &chunks).await?;
            match response.status {
                200 => {}
                // Already committed, its answer lost.
                409 if self.state().await?.current.is_some_and(|current| current.upload == up.upload) => {
                    return self.forget_unfinished().await;
                }
                413 => {
                    let max = serde_json::from_slice::<serde_json::Value>(&response.body).ok();
                    let max = max.and_then(|v| v["max_chunks"].as_u64()).unwrap_or(0) * CHUNK as u64;
                    self.forget_unfinished().await?;
                    return Err(PacksError::TooLarge { max });
                }
                507 => return Err(PacksError::ServerFull),
                _ => return Err(PacksError::Refused),
            }
            let Some(staged) = self.state().await?.staged.filter(|staged| staged.upload == up.upload) else {
                // Begun again by a pack already in place, or pushed aside: the commit tells which.
                let response = self.order(PackOp::Commit, &name, &digest).await?;
                if response.status == 200 {
                    return self.forget_unfinished().await;
                }
                continue;
            };
            let circuit = self.client.pack_circuit();
            let total = up.chunks;
            let mut done = total.saturating_sub(u32::try_from(staged.missing.len()).unwrap_or(u32::MAX));
            progress(done, total);
            let mut whole = true;
            for position in staged.missing {
                let path = path.clone();
                let chunk = bytes::Bytes::from(blocking(move || read_chunk(&path, position)).await?);
                let put = || self.client.pack_put(&circuit, &id, &up.upload, position, chunk.clone());
                // A `429` (the places for chunks are taken, or this pack's writes are spent) is waited out and tried
                // again by `ask`, as a failing server is; what is up stays, and a later try goes on from there.
                match self.ask(put).await?.status {
                    200 => {}
                    // No room left for this chunk (`packs_full`): said as it is, not as a refusal.
                    507 => return Err(PacksError::ServerFull),
                    _ => {
                        whole = false;
                        break;
                    }
                }
                done += 1;
                progress(done, total);
            }
            if !whole {
                continue;
            }
            let response = self.order(PackOp::Commit, &name, &digest).await?;
            if response.status == 200 {
                return self.forget_unfinished().await;
            }
        }
        Err(PacksError::Refused)
    }

    /// Brings the pack on the server (`expected`, if given, or none) and joins it with what is here.
    pub async fn download(&self, expected: Option<&str>, pairing: Pairing, progress: &Progress) -> Result<Joined> {
        let id = self.id();
        let state = self.state().await?;
        let current = state.current.ok_or(PacksError::NoPack)?;
        if expected.is_some_and(|upload| upload != current.upload) {
            return Err(PacksError::NoPack);
        }
        // No more chunks than the server itself says it takes: a wrong answer does not fill the disk.
        if current.chunks == 0 || current.chunks > state.max_chunks {
            return Err(PacksError::Refused);
        }
        // The profile's own copy is never older than the last one this installation put there. The
        // pack of a pairing is its own: only the device in front of the user could seal it.
        let not_before = match pairing {
            Some(_) => None,
            None => {
                let kept = self.store.with(|s| s.get_meta(SERVER_MADE)).await?;
                kept.and_then(|at| String::from_utf8(at).ok()?.parse::<i64>().ok())
            }
        };
        // Only hexadecimal digits name a file.
        if current.upload.len() != 32 || !current.upload.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(PacksError::Refused);
        }
        let name = format!("{IN_PREFIX}{}", current.upload);
        let path = self.dir.join(&name);
        self.forget_downloads(Some(&name));
        // What came before, whole chunks only. Not opened to append: on Windows a file opened so cannot be cut
        // (`set_len` needs the right to write anywhere in it), and every download there ended at once.
        let mut file = File::options().create(true).write(true).truncate(false).open(&path)?;
        let have = (file.metadata()?.len() / CHUNK as u64).min(u64::from(current.chunks));
        file.set_len(have * CHUNK as u64)?;
        file.seek(SeekFrom::End(0))?;
        let circuit = self.client.pack_circuit();
        let mut position = u32::try_from(have).unwrap_or(0);
        while position < current.chunks {
            progress(position, current.chunks);
            let response = self.ask(|| self.client.pack_get(&circuit, &id, &current.upload, position)).await?;
            match response.status {
                200 if response.body.len() == CHUNK => file.write_all(&response.body)?,
                404 => return Err(PacksError::NoPack),
                _ => return Err(PacksError::Refused),
            }
            position += 1;
        }
        progress(current.chunks, current.chunks);
        drop(file);
        // Only the pack of a pairing is taken at its word on who sent each mail.
        let trusted = pairing.is_some();
        let (store, key) = (Arc::clone(&self.store), self.key(pairing));
        let joined = self.work.run(move |go_on| join(&store, &path, &key, (not_before, trusted), go_on)).await;
        // Joined, or not to be opened however many times it is asked for.
        if !matches!(joined, Err(PacksError::Storage | PacksError::Stopped | PacksError::Pack(PackError::Io))) {
            self.forget_downloads(None);
        }
        self.note_joined(joined)
    }

    /// Deletes what came of packs other than `keep`.
    fn forget_downloads(&self, keep: Option<&str>) {
        let Ok(files) = std::fs::read_dir(&self.dir) else { return };
        for file in files.flatten() {
            let name = file.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with(IN_PREFIX) && Some(name) != keep {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }

    /// Deletes the pack `upload` from the server.
    pub async fn delete(&self, upload: &str) -> Result<()> {
        let name: [u8; 16] = hex::decode(upload).ok().and_then(|b| b.try_into().ok()).ok_or(PacksError::NoPack)?;
        let response = self.order(PackOp::Delete, &name, &[]).await?;
        if response.status == 200 { Ok(()) } else { Err(PacksError::Refused) }
    }
}

#[cfg(test)]
pub(crate) mod tests;
