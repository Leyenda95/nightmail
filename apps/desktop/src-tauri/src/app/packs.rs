//! «Tus equipos»: the copies of the history ([`crate::mail::packs`]) as work of the
//! session, and the pairing of two devices ([`crate::mail::devices`]), which is one copy more.
//!
//! - One copy job at a time, in the background: the UI asks how it goes ([`Session::copies`]).
//! - A lock stops it, and ends a pairing. An upload left half way is gone on with when the user asks, never by itself.
//! - The file, the server and the pairing work always (the boxes are always on).
//! - Nothing is joined nor paired until a restore has finished: the mail of addresses not here yet would stay out.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tokio::sync::Notify;
use ts_rs::TS;

use super::{AppError, AppEvent, CoreError, Result, Session, local_now};
use crate::mail::devices::pairing::{PairRole, PairWork, Phase};
use crate::mail::devices::{MAX_NAME, PairStatus, default_name};
use crate::mail::packs::{Packs, PacksError, Progress};
use crate::mail::sync::SyncReport;
use crate::pack::{CHUNK, PackError};
use crate::store::{CopyKind, Joined, LocalStore};

/// A copy older than this is worth a reminder, and so is one never made; a reminder already shown comes back after the
/// same time, and the first one comes after this much use of the profile.
const REMIND_AFTER: i64 = 30 * 24 * 3600;
/// `meta` key: when the reminder was last shown (Unix seconds, decimal). Set the first time the copies are read, so a
/// new profile gets its first reminder after 30 days of use, not as soon as it has mail.
const REMINDED: &str = "packs.reminded";

/// Why a copy could not be made, sent, brought or opened. Their codes share one table with every other error of the UI
/// (`src/errors.ts`): hence their names.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "code", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum CopyError {
    /// No connection. An upload or a download goes on later from where it was.
    CopyOffline,
    /// The server is too busy, or keeps no copies.
    CopyRefused,
    /// Larger than the server takes.
    CopyTooLarge {
        #[ts(type = "number")]
        max_bytes: u64,
    },
    /// The server has no room left for copies, anyone's.
    CopyServerFull,
    /// There is none on the server (any more).
    CopyMissing,
    /// The server gave a copy made before the last one this device put there: nothing was restored.
    CopyOlder,
    /// The file is not a copy of NightMail.
    CopyNotOne,
    /// Made by a later version of the app.
    CopyNewer,
    /// Made by an earlier version of the app: a format this one no longer opens.
    CopyOutdated,
    /// Of another profile, or made for a pairing.
    CopyOtherProfile,
    /// Cut or changed.
    CopyDamaged,
    /// The file could not be read or written.
    CopyDisk,
    /// This device's own database.
    CopyStorage,
    /// Stopped: by the user, or by locking.
    CopyStopped,
}

impl From<PacksError> for CopyError {
    fn from(error: PacksError) -> Self {
        match error {
            PacksError::Offline => Self::CopyOffline,
            PacksError::Refused => Self::CopyRefused,
            PacksError::TooLarge { max } => Self::CopyTooLarge { max_bytes: max },
            PacksError::ServerFull => Self::CopyServerFull,
            PacksError::NoPack => Self::CopyMissing,
            PacksError::Older => Self::CopyOlder,
            PacksError::Pack(PackError::NotAPack) => Self::CopyNotOne,
            PacksError::Pack(PackError::Newer) => Self::CopyNewer,
            PacksError::Pack(PackError::Older) => Self::CopyOutdated,
            PacksError::Pack(PackError::OtherProfile) => Self::CopyOtherProfile,
            PacksError::Pack(PackError::Damaged) => Self::CopyDamaged,
            PacksError::Pack(PackError::Io) => Self::CopyDisk,
            PacksError::Storage => Self::CopyStorage,
            PacksError::Stopped => Self::CopyStopped,
        }
    }
}

impl From<PacksError> for AppError {
    fn from(error: PacksError) -> Self {
        Self::Copy(error.into())
    }
}

/// What a copy job does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum CopyTask {
    Export,
    Import,
    Upload,
    Download,
    /// The history on its way to the device being paired.
    PairSend,
    PairFetch,
}

/// The job under way: chunks done and how many there are, `0` of `0` while the copy is being written or joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct CopyRun {
    pub task: CopyTask,
    pub done: u32,
    pub total: u32,
}

/// How the last job of this session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct CopyEnd {
    pub task: CopyTask,
    pub error: Option<CopyError>,
    /// Of a copy joined here: mails that were not here, those that were, and those of addresses this device does not
    /// have.
    pub added: u32,
    pub known: u32,
    pub no_address: u32,
    /// Of a copy joined here: when it was made (Unix seconds, its maker's clock), as sealed in it (not
    /// what the server says).
    #[ts(type = "number | null")]
    pub made_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct LastCopyView {
    #[ts(type = "number")]
    pub at: i64,
    pub kind: CopyKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct CopiesView {
    pub running: Option<CopyRun>,
    pub last: Option<CopyEnd>,
    /// The last copy made here (Unix seconds, this device's clock).
    pub last_copy: Option<LastCopyView>,
    pub has_history: bool,
    /// There is mail, no copy of the last 30 days, and no reminder in them (nor 30 days of use yet).
    pub remind: bool,
    /// An upload left half way can go on.
    pub unfinished: bool,
}

/// What a copy of the history would take, sealed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct CopySize {
    #[ts(type = "number")]
    pub whole: u64,
    #[ts(type = "number")]
    pub without_attachments: u64,
}

/// The copy on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct ServerCopy {
    /// Its name, to delete that one and no other.
    pub upload: String,
    #[ts(type = "number")]
    pub bytes: u64,
    /// When it goes (Unix seconds, the server's clock).
    #[ts(type = "number")]
    pub expires: i64,
    /// When it was put there: the time this device noted if it put it there, otherwise the start of the hour it was
    /// put there in (the server keeps one [`PACK_RETENTION`] from then and says only when it goes, rounded up to the
    /// hour), never later than it was.
    #[ts(type = "number")]
    pub since: i64,
}

/// How long the server keeps a copy (`apps/server/src/boxes/packs.ts`, `DEFAULT_PACK_RETENTION_S`).
const PACK_RETENTION: i64 = 7 * 24 * 3600;
const HOUR: i64 = 3600;

/// When a copy that goes at `expires` was put on the server: in the hour before `expires` less [`PACK_RETENTION`]
/// (the server rounds up), so the start of that hour unless this device noted the moment it put one there (`made_here`)
/// within it.
fn copy_since(expires: i64, made_here: Option<i64>) -> i64 {
    let latest = expires.saturating_sub(PACK_RETENTION);
    let earliest = latest.saturating_sub(HOUR);
    made_here.filter(|at| (earliest..=latest).contains(at)).unwrap_or(earliest)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct ServerCopyView {
    pub copy: Option<ServerCopy>,
    /// The largest the server takes.
    #[ts(type = "number")]
    pub max_bytes: u64,
}

/// Another device of the profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct DeviceView {
    pub id: String,
    /// As it calls itself; empty until it says it.
    pub name: String,
    #[ts(type = "number")]
    pub last_seen: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum PairPhase {
    /// For the other device.
    Waiting,
    /// The user compares the codes.
    Compare,
    Copying,
    Done,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct PairingView {
    pub role: PairRole,
    pub phase: PairPhase,
    /// Six digits, only to compare.
    pub code: Option<String>,
    /// The other device's user said the codes are the same.
    pub peer_confirmed: bool,
    /// The history is on the server.
    pub uploaded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct DevicesView {
    /// This device's name.
    pub name: String,
    /// The others, the last seen first.
    pub others: Vec<DeviceView>,
    pub pairing: Option<PairingView>,
    /// This installation has a history of its own ([`crate::store::LocalStore::has_own_history`]): it is no new
    /// device, and passing the history to it is not offered.
    pub own_history: bool,
}

/// The session's copy work.
pub(super) struct Copies {
    packs: Packs,
    state: std::sync::Mutex<State>,
    /// Ends the devices loop's wait: something has to be told to the others, or the pairing has work.
    pub(super) wake: Notify,
}

#[derive(Default)]
struct State {
    running: Option<Running>,
    last: Option<CopyEnd>,
    /// The pack on the server for the pairing under way, to be deleted when it ends.
    paired: Option<String>,
}

struct Running {
    run: CopyRun,
    cancel: Arc<Notify>,
}

impl Copies {
    pub(super) fn new(packs: Packs) -> Self {
        Self { packs, state: Default::default(), wake: Notify::new() }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The job under way; dropped without an end (its task aborted by a lock), it was stopped.
struct Job {
    session: Arc<Session>,
    task: CopyTask,
    end: Option<CopyEnd>,
}

impl Job {
    fn end(mut self, result: std::result::Result<Joined, PacksError>) {
        let joins = matches!(self.task, CopyTask::Import | CopyTask::Download | CopyTask::PairFetch);
        let made_at = if joins && result.is_ok() { self.session.copies.packs.joined_made_at() } else { None };
        let error = result.err().map(CopyError::from);
        let Joined { added, known, no_address } = result.unwrap_or_default();
        if let Some(error) = error {
            log::info!("copies: {:?} did not end well: {error:?}", self.task);
        }
        self.end = Some(CopyEnd { task: self.task, error, added, known, no_address, made_at });
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let stopped =
            CopyEnd { task: self.task, error: Some(CopyError::CopyStopped), added: 0, known: 0, no_address: 0, made_at: None };
        let mut state = self.session.copies.state();
        state.running = None;
        state.last = Some(self.end.take().unwrap_or(stopped));
        drop(state);
        self.session.copies.wake.notify_one();
    }
}

const NO_MAIL: Joined = Joined { added: 0, known: 0, no_address: 0 };

impl Session {
    /// Starts a copy job in the background, unless there is one: `SessionBusy`.
    fn start_copy<F>(self: &Arc<Self>, task: CopyTask, work: impl FnOnce(Arc<Self>, Progress) -> F) -> Result<()>
    where
        F: Future<Output = std::result::Result<Joined, PacksError>> + Send + 'static,
    {
        let cancel = Arc::new(Notify::new());
        {
            let mut state = self.copies.state();
            if state.running.is_some() {
                return Err(AppError::Core(CoreError::SessionBusy));
            }
            state.running = Some(Running { run: CopyRun { task, done: 0, total: 0 }, cancel: Arc::clone(&cancel) });
            state.last = None;
        }
        let job = Job { session: Arc::clone(self), task, end: None };
        let told = Arc::clone(self);
        let progress: Progress = Arc::new(move |done, total| {
            if let Some(running) = told.copies.state().running.as_mut() {
                (running.run.done, running.run.total) = (done, total);
            }
        });
        let work = work(Arc::clone(self), progress);
        self.spawn(async move {
            tokio::select! {
                result = work => job.end(result),
                () = cancel.notified() => {
                    job.session.copies.packs.stop();
                    drop(job);
                }
            }
        });
        Ok(())
    }

    /// A lock or the close of the session: the files under way stop, and so does a pairing.
    pub(super) fn stop_copies(&self) {
        self.copies.packs.stop();
        self.devices.pair_cancel();
    }

    pub(super) async fn tidy_copies(&self) {
        if self.copies.packs.tidy().await.is_err() {
            log::warn!("copies: what an earlier copy left could not be cleaned");
        }
    }

    fn require_boxes(&self) -> Result<()> {
        if self.devices.enabled() { Ok(()) } else { Err(AppError::Core(CoreError::InvalidInput)) }
    }

    /// Mail joined, or part of it before a failure: the lists are read again.
    fn lists_changed(&self, joined: &std::result::Result<Joined, PacksError>) {
        let stored = joined.as_ref().map_or(0, |joined| joined.added as usize);
        (self.sink)(AppEvent::Synced { report: SyncReport { stored, ..SyncReport::default() }.into() });
    }

    pub async fn copies(&self) -> Result<CopiesView> {
        let _op = self.enter("copies")?;
        let now = local_now();
        let read = move |s: &LocalStore| {
            let reminded = match s.get_meta(REMINDED)? {
                Some(bytes) => std::str::from_utf8(&bytes).ok().and_then(|text| text.parse().ok()),
                None => {
                    s.set_meta(REMINDED, now.to_string().as_bytes())?;
                    Some(now)
                }
            };
            Ok((s.last_copy()?, s.has_history()?, reminded))
        };
        let (last_copy, has_history, reminded) = self.store.with(read).await?;
        let old = |at: Option<i64>| at.is_none_or(|at| now.saturating_sub(at) > REMIND_AFTER);
        let unfinished = self.copies.packs.unfinished().await?.is_some();
        let state = self.copies.state();
        Ok(CopiesView {
            running: state.running.as_ref().map(|running| running.run),
            last: state.last,
            last_copy: last_copy.map(|copy| LastCopyView { at: copy.at, kind: copy.kind }),
            has_history,
            remind: has_history && old(last_copy.map(|copy| copy.at)) && old(reminded),
            unfinished,
        })
    }

    /// The reminder was shown: not again for 30 days. The UI calls it as soon as it shows it, so it comes at most once a
    /// month whether it is closed or not.
    pub async fn dismiss_copy_reminder(&self) -> Result<()> {
        let _op = self.enter("dismiss_copy_reminder")?;
        let now = local_now().to_string();
        Ok(self.store.with(move |s| s.set_meta(REMINDED, now.as_bytes())).await?)
    }

    /// What a copy would take. Reads the whole history: asked only when the user is about to make one.
    pub async fn copy_size(&self) -> Result<CopySize> {
        let _op = self.enter("copy_size")?;
        let size = self.unless_locked(async { Ok(self.copies.packs.size().await?) }).await?;
        Ok(CopySize { whole: size.whole, without_attachments: size.without_attachments })
    }

    /// Writes a copy to the file the user chose.
    pub fn export_copy(self: &Arc<Self>, path: PathBuf, attachments: bool) -> Result<()> {
        let _op = self.enter("export_copy")?;
        self.start_copy(CopyTask::Export, |session, _| async move {
            session.copies.packs.export(path, attachments).await.map(|()| NO_MAIL)
        })
    }

    /// Whether mail could be joined now.
    pub async fn may_join(&self) -> Result<()> {
        let _op = self.enter("may_join")?;
        self.require_recovered().await
    }

    /// Joins the copy in a file the user chose with what is here.
    pub async fn import_copy(self: &Arc<Self>, path: PathBuf) -> Result<()> {
        let _op = self.enter("import_copy")?;
        self.require_recovered().await?;
        self.start_copy(CopyTask::Import, |session, _| async move {
            let joined = session.copies.packs.import(path).await;
            session.lists_changed(&joined);
            joined
        })
    }

    /// The copy on the server.
    pub async fn server_copy(&self) -> Result<ServerCopyView> {
        let _op = self.enter("server_copy")?;
        self.require_boxes()?;
        let (copy, max_bytes) = self.unless_locked(async { Ok(self.copies.packs.on_server().await?) }).await?;
        let made_here = self.store.with(|s| s.last_copy()).await?.filter(|last| last.kind == CopyKind::Server).map(|last| last.at);
        let copy = copy.map(|c| ServerCopy {
            upload: c.upload,
            bytes: u64::from(c.chunks) * CHUNK as u64,
            expires: c.expires,
            since: copy_since(c.expires, made_here),
        });
        Ok(ServerCopyView { copy, max_bytes })
    }

    /// Puts a copy on the server, or goes on with the one left half way (then `attachments` is what that one was).
    pub fn upload_copy(self: &Arc<Self>, attachments: bool) -> Result<()> {
        let _op = self.enter("upload_copy")?;
        self.require_boxes()?;
        self.start_copy(CopyTask::Upload, |session, progress| async move {
            session.copies.packs.upload(attachments, &progress).await.map(|_| NO_MAIL)
        })
    }

    /// Gives up an upload left half way.
    pub async fn forget_copy_upload(&self) -> Result<()> {
        let _op = self.enter("forget_copy_upload")?;
        if self.copies.state().running.is_some() {
            return Err(AppError::Core(CoreError::SessionBusy));
        }
        Ok(self.copies.packs.forget_unfinished().await?)
    }

    /// Brings the copy on the server and joins it with what is here.
    pub async fn download_copy(self: &Arc<Self>) -> Result<()> {
        let _op = self.enter("download_copy")?;
        self.require_boxes()?;
        self.require_recovered().await?;
        self.start_copy(CopyTask::Download, |session, progress| async move {
            let joined = session.copies.packs.download(None, None, &progress).await;
            session.lists_changed(&joined);
            joined
        })
    }

    pub async fn delete_server_copy(&self, upload: String) -> Result<()> {
        let _op = self.enter("delete_server_copy")?;
        self.require_boxes()?;
        self.unless_locked(async { Ok(self.copies.packs.delete(&upload).await?) }).await
    }

    /// Stops the job under way, if there is one. One of a pairing ends it.
    pub fn cancel_copy(&self) -> Result<()> {
        let _op = self.enter("cancel_copy")?;
        if self.pair_job() {
            self.devices.pair_cancel();
        }
        self.cancel_job();
        Ok(())
    }

    fn cancel_job(&self) {
        if let Some(running) = &self.copies.state().running {
            running.cancel.notify_one();
        }
    }

    fn pair_job(&self) -> bool {
        let state = self.copies.state();
        state.running.as_ref().is_some_and(|r| matches!(r.run.task, CopyTask::PairSend | CopyTask::PairFetch))
    }

    // ---------- The profile's devices ----------

    /// Also tells the channel the user is looking at their devices ([`crate::mail::devices::ProfileSync::watch`]):
    /// the screen asks for this every few seconds while it is open.
    pub async fn devices(&self) -> Result<DevicesView> {
        let _op = self.enter("devices")?;
        if self.devices.enabled() && self.devices.watch() {
            self.copies.wake.notify_one();
        }
        let (name, own_history) = self.store.with(|s| Ok((s.device_name()?, s.has_own_history()?))).await?;
        let name = name.unwrap_or_else(default_name);
        let (_, peers) = self.devices.peers().await?;
        let mut others: Vec<_> =
            peers.into_iter().map(|(id, peer)| DeviceView { id, name: peer.name, last_seen: peer.last_seen }).collect();
        others.sort_by_key(|device| std::cmp::Reverse(device.last_seen));
        let pairing = self.devices.pairing().map(|PairStatus { role, phase, peer_confirmed, uploaded }| {
            let (phase, code) = match phase {
                Phase::Waiting => (PairPhase::Waiting, None),
                Phase::Compare(code) => (PairPhase::Compare, Some(code)),
                Phase::Copying => (PairPhase::Copying, None),
                Phase::Done => (PairPhase::Done, None),
                Phase::Cancelled => (PairPhase::Cancelled, None),
                Phase::Failed => (PairPhase::Failed, None),
            };
            PairingView { role, phase, code, peer_confirmed, uploaded }
        });
        Ok(DevicesView { name, others, pairing, own_history })
    }

    /// The name the profile's other devices show for this one; empty, the automatic one again. `InvalidInput` if it is
    /// longer than [`MAX_NAME`] bytes.
    pub async fn set_device_name(&self, name: String) -> Result<()> {
        let _op = self.enter("set_device_name")?;
        let name = crate::mail::devices::shown_name(&name);
        let name = match name.trim() {
            "" => default_name(),
            name if name.len() > MAX_NAME => return Err(AppError::Core(CoreError::InvalidInput)),
            name => name.to_owned(),
        };
        self.store.with(move |s| s.set_device_name(&name)).await?;
        self.devices.renamed();
        self.copies.wake.notify_one();
        Ok(())
    }

    /// Takes a device off the list, here and in the others ([`crate::mail::devices::ProfileSync::forget`]).
    pub async fn forget_device(&self, id: String) -> Result<()> {
        let _op = self.enter("forget_device")?;
        self.require_boxes()?;
        let id = hex::decode(&id).ok().and_then(|b| b.try_into().ok()).ok_or(AppError::Core(CoreError::InvalidInput))?;
        let known = self.unless_locked(async { Ok(self.devices.forget(&id).await?) }).await?;
        self.copies.wake.notify_one();
        if known { Ok(()) } else { Err(AppError::Core(CoreError::NotFound)) }
    }

    /// «Cerrar las demás sesiones»: every other installation of the profile is signed out, as [`Self::forget_device`]
    /// does with one.
    pub async fn forget_other_devices(&self) -> Result<()> {
        let _op = self.enter("forget_other_devices")?;
        self.require_boxes()?;
        self.unless_locked(async { Ok(self.devices.forget_others().await?) }).await?;
        self.copies.wake.notify_one();
        Ok(())
    }

    /// Starts pairing this device with another of the profile, as the one that gets the history or the one that has it.
    pub async fn start_pairing(&self, role: PairRole) -> Result<()> {
        let _op = self.enter("start_pairing")?;
        self.require_boxes()?;
        self.require_recovered().await?;
        if self.pair_job() {
            self.cancel_job();
        }
        self.unless_locked(async { Ok(self.devices.pair(role).await?) }).await?;
        self.copies.wake.notify_one();
        Ok(())
    }

    /// The code being compared now and which of the two devices this one is. `NotFound` with nothing to compare.
    pub fn pairing_to_confirm(&self) -> Result<(PairRole, String)> {
        let _op = self.enter("pairing_to_confirm")?;
        self.devices.pair_comparing().ok_or(AppError::Core(CoreError::NotFound))
    }

    /// The user says both screens show the same code, `code` ([`Self::pairing_to_confirm`]). `NotFound` if that is
    /// not what is being compared any more.
    pub fn confirm_pairing(&self, code: &str) -> Result<()> {
        let _op = self.enter("confirm_pairing")?;
        if !self.devices.pair_confirm_code(code) {
            return Err(AppError::Core(CoreError::NotFound));
        }
        self.copies.wake.notify_one();
        Ok(())
    }

    /// Cancels the pairing (the codes differ, or the user changed their mind), or closes the one that ended.
    pub fn cancel_pairing(&self) -> Result<()> {
        let _op = self.enter("cancel_pairing")?;
        self.devices.pair_cancel();
        if self.pair_job() {
            self.cancel_job();
        }
        self.copies.wake.notify_one();
        Ok(())
    }

    /// After each round of the devices' channel: starts what the pairing needs now, and clears up after one that ended.
    pub(super) fn pair_turn(self: &Arc<Self>) {
        let phase = self.devices.pairing().map(|status| status.phase);
        if phase != Some(Phase::Copying) {
            if self.pair_job() {
                // The other device gave up.
                self.cancel_job();
            }
            let paired = self.copies.state().paired.take();
            if let Some(upload) = paired {
                let (session, whole) = (Arc::clone(self), phase == Some(Phase::Done));
                self.spawn(async move {
                    if whole && session.copies.packs.note_paired().await.is_err() {
                        log::warn!("copies: the date of the copy could not be kept");
                    }
                    // Nobody can open it any more. The new device has already deleted it if it has it.
                    if session.copies.packs.delete(&upload).await.is_err() {
                        log::info!("copies: the copy of a pairing stays on the server until it expires");
                    }
                });
            }
            return;
        }
        if self.copies.state().running.is_some() {
            // The user's own copy ends first.
            return;
        }
        let started = match self.devices.pair_work() {
            None => return,
            Some(PairWork::Send { secret }) => self.start_copy(CopyTask::PairSend, |session, progress| async move {
                log::info!("pairing: uploading the history");
                let sent = session.copies.packs.upload_paired(secret, &progress).await;
                if let Err(error) = &sent {
                    log::info!("pairing: the history could not be uploaded: {error:?}");
                }
                match &sent {
                    Ok(upload) => {
                        session.copies.state().paired = Some(upload.clone());
                        match hex::decode(upload).ok().and_then(|name| name.try_into().ok()) {
                            Some(name) => session.devices.pair_sent(name),
                            None => session.devices.pair_finished(false),
                        }
                    }
                    Err(_) => session.devices.pair_finished(false),
                }
                sent.map(|_| NO_MAIL)
            }),
            Some(PairWork::Fetch { secret, upload }) => self.start_copy(CopyTask::PairFetch, |session, progress| async move {
                log::info!("pairing: bringing the history");
                let joined = session.copies.packs.download(Some(&upload), Some(secret), &progress).await;
                match &joined {
                    Ok(joined) => log::info!("pairing: history joined ({} new, {} known)", joined.added, joined.known),
                    Err(error) => log::info!("pairing: the history could not be brought: {error:?}"),
                }
                session.lists_changed(&joined);
                if joined.is_ok() {
                    // The same history is whole in the other device: for this one's copy it counts as made today, so
                    // what came does not show as mail without a copy.
                    if session.copies.packs.note_paired().await.is_err() {
                        log::warn!("copies: the date of the copy could not be kept");
                    }
                    if session.copies.packs.delete(&upload).await.is_err() {
                        // The history is here: the other device deletes it too once it knows.
                        log::info!("copies: the copy of the pairing could not be deleted from here");
                    }
                }
                session.devices.pair_finished(joined.is_ok());
                joined
            }),
        };
        if started.is_err() {
            log::info!("pairing: another copy job is running; this pairing cannot go on");
            // Another job got in between: this pairing cannot go on.
            self.devices.pair_finished(false);
        }
    }
}

#[cfg(test)]
mod tests;
