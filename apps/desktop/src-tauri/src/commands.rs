//! Tauri commands (core ↔ UI). Thin wrappers: all logic lives in `crate::app`.
//!
//! Errors reaching the UI are enums with fixed codes ([`AppError`], [`CommandError`]); sidecar and library messages
//! are never forwarded. Long operations take an `op` chosen by the UI, which their progress events carry (Tauri
//! event `nightmail`, type `AppEvent`).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::Serialize;
use ts_rs::TS;

use crate::accounts::{self, AccountId, AccountView, Accounts, DeleteError, Deletion, NewAccount};
use crate::app::{
    App, AppError, AppStatus, CoreError, FlagsInput, LostAddressView, MessageDetail, MessageQuery, MessageView,
    PlanView, Secret, SeedDraft, SeedPhrase, SentDetail, SentQuery, SentView, ServerHealth, WalletClose, WalletView,
};
use crate::instance::ProfileLock;
use crate::keys;
use crate::native_confirm::Lang;
use crate::passkey::{Device, Devices};
use crate::link::LinkInfo;
use crate::orchestrator::{AddressView, BonoInfo, BusyKind, NameCheck, PendingSlot, SlotId};
use crate::protocol::{Network, PingResult};
use crate::recovery::RecoveryReport;
use crate::rpc::RpcError;
use crate::supervisor::{SidecarError, SidecarStatus, SidecarSupervisor};

/// What belongs to the open profile. Replaced whole when another one opens in this same window (see
/// [`AppState::profile`] and `open_chosen`).
pub struct Profile {
    /// Midnight for this profile: a sidecar of its own, so nothing of the previous profile (an open wallet, its keys)
    /// can reach the next one.
    pub sidecar: Arc<SidecarSupervisor>,
    /// The core, or why it did not open (every command answers with that code): `badConfig` when settings are
    /// missing, `profileInUse` when another instance holds the profile.
    pub app: Result<Arc<App>, CoreError>,
    /// The accounts of this installation and the one open now (`crate::accounts`). `None` without a profile folder
    /// (the system gave no data folder).
    pub accounts: Option<Accounts>,
    /// The network the open account opened on (`crate::opening_network`): its saved one, or for account 1 of a first
    /// run the first one available here. `None`: its saved network cannot be read.
    pub network: Option<Network>,
    /// Single-instance profile lock (`crate::instance`), held as long as the profile is open. `Some` exactly when the
    /// core opened the account (it is the open account's lock).
    pub profile_lock: Option<ProfileLock>,
}

impl Profile {
    fn app(&self) -> Reply<&Arc<App>> {
        self.app.as_ref().map_err(|e| AppError::Core(*e))
    }

    fn accounts(&self) -> Reply<&Accounts> {
        self.accounts.as_ref().ok_or(AppError::Core(CoreError::BadConfig))
    }

    /// Accounts are only switched with the session locked. A session locked a moment ago that is still finishing a
    /// payment or a send does not hold the switch up: that profile is left to finish in the background ([`Parked`]).
    /// Without a core (account in use by another window, incomplete settings) there is no session either. Once the app
    /// is exiting, no other profile is chosen or opened.
    async fn ensure_locked(&self) -> Reply<()> {
        if let Ok(core) = &self.app {
            if core.is_ending() {
                return Err(AppError::Core(CoreError::NotUnlocked));
            }
            if core.status().await.unlocked {
                return Err(AppError::Core(CoreError::SessionBusy));
            }
        }
        Ok(())
    }
}

/// How long exit waits for a parked profile that is being closed right then to release its files.
const PARKED_EXIT_WAIT: Duration = Duration::from_secs(15);

/// Profiles left in the background when the user moved to another one while their locked session was still finishing
/// what the user started (a purchase, a send, a new address, a password change): each keeps its own core, Midnight
/// and profile lock until that session has closed, and is then closed as any profile ([`close_profile`]). Nothing of
/// it reaches the UI (a locked session is silent, and no command reaches it). Chosen again before that, it is taken
/// back as it is, and unlocking it brings its session back. Several can wait at once.
#[derive(Clone, Default)]
pub struct Parked(Arc<std::sync::Mutex<ParkedState>>);

#[derive(Default)]
struct ParkedState {
    /// Waiting for their session to close, with the task that closes them then.
    waiting: Vec<(AccountId, Profile, tokio::task::JoinHandle<()>)>,
    /// Being closed right now: their profile lock is released when the receiver says `true`.
    closing: Vec<(AccountId, tokio::sync::watch::Receiver<bool>)>,
}

impl Parked {
    fn state(&self) -> std::sync::MutexGuard<'_, ParkedState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Leaves `profile` (account `id`) in the background until its locked session has closed, then closes it.
    fn park(&self, id: AccountId, profile: Profile) {
        let core = profile.app.as_ref().ok().map(Arc::clone);
        let (parked, key) = (self.clone(), id.clone());
        let mut state = self.state();
        let closer = tokio::spawn(async move {
            if let Some(core) = core {
                core.wait_closed().await;
            }
            parked.close(&key).await;
        });
        state.waiting.push((id, profile, closer));
    }

    /// Closes parked account `id` for good, unless it was taken back meanwhile.
    async fn close(&self, id: &AccountId) {
        let (released, receiver) = tokio::sync::watch::channel(false);
        let profile = {
            let mut state = self.state();
            let Some(i) = state.waiting.iter().position(|(k, ..)| k == id) else { return };
            let (_, profile, _closer) = state.waiting.swap_remove(i);
            state.closing.push((id.clone(), receiver));
            profile
        };
        close_profile(&profile).await;
        drop(profile);
        self.state().closing.retain(|(k, _)| k != id);
        released.send_replace(true);
        log::info!("[accounts] a profile left in the background has closed");
    }

    /// Takes parked account `id` back, as it is, to be the open profile. One being closed right then is waited for
    /// (until its profile lock is released) and `None` is answered, as for any other: it opens anew.
    async fn take(&self, id: &AccountId) -> Option<Profile> {
        let pending = {
            let mut state = self.state();
            if let Some(i) = state.waiting.iter().position(|(k, ..)| k == id) {
                let (_, profile, closer) = state.waiting.swap_remove(i);
                closer.abort();
                return Some(profile);
            }
            state.closing.iter().find(|(k, _)| k == id).map(|(_, receiver)| receiver.clone())
        };
        if let Some(mut released) = pending {
            let _ = released.wait_for(|done| *done).await;
        }
        None
    }

    /// Is account `id` still finishing in the background (or being closed)?
    fn holds(&self, id: &AccountId) -> bool {
        let state = self.state();
        state.waiting.iter().any(|(k, ..)| k == id) || state.closing.iter().any(|(k, _)| k == id)
    }

    /// What keeps a parked profile's wallet busy (a payment finishing in the background), if anything.
    fn busy_kind(&self) -> Option<BusyKind> {
        self.state().waiting.iter().find_map(|(_, profile, _)| profile.app.as_ref().ok().and_then(|c| c.busy_kind()))
    }

    /// On exit: every parked profile closes now, all at once (each closes its session as exit does, capped, then its
    /// Midnight), and those being closed right then are waited for (capped).
    async fn shutdown_all(&self, wallet: WalletClose) {
        let (waiting, closing) = {
            let mut state = self.state();
            let closing: Vec<_> = state.closing.iter().map(|(_, receiver)| receiver.clone()).collect();
            (std::mem::take(&mut state.waiting), closing)
        };
        let mut tasks = Vec::new();
        for (_, profile, closer) in waiting {
            closer.abort();
            tasks.push(tokio::spawn(async move {
                match &profile.app {
                    Ok(core) => core.shutdown_with(wallet).await,
                    Err(_) => profile.sidecar.shutdown().await,
                }
            }));
        }
        for task in tasks {
            let _ = task.await;
        }
        for mut released in closing {
            let _ = tokio::time::timeout(PARKED_EXIT_WAIT, released.wait_for(|done| *done)).await;
        }
    }
}

pub struct AppState {
    /// The open profile. Short commands hold it for reading while they run, and opening another profile holds it for
    /// writing: a switch waits for them, and none of them reaches the old profile once it starts. What the user starts
    /// that may run for long only reads it to get the core ([`core`]): a switch does not wait for it, and if the
    /// session is locked meanwhile it finishes on the old profile, in the background ([`Parked`]). A few slow checks
    /// that change nothing let go of it early too (`sidecar_ping`, `server_ping`, the taskbar badge).
    profile: tokio::sync::RwLock<Profile>,
    /// The profile list goes first, once: on a cold start with a profile to choose, or after the open account was
    /// deleted (`take_show_accounts`).
    show_accounts: std::sync::atomic::AtomicBool,
    /// The user chose to close during a wallet operation (`confirm_exit`): exit no longer waits for it.
    exit_confirmed: std::sync::atomic::AtomicBool,
    /// The next request to close the window goes through without asking: what has not gone out was looked at a
    /// moment ago and there is none (`lib::ask_before_exit`). Once only: the next one asks again.
    close_pass: std::sync::atomic::AtomicBool,
    /// Profiles left finishing in the background ([`Parked`]).
    parked: Parked,
}

impl AppState {
    pub fn new(profile: Profile, show_accounts: bool) -> Self {
        Self {
            profile: tokio::sync::RwLock::new(profile),
            show_accounts: show_accounts.into(),
            exit_confirmed: false.into(),
            close_pass: false.into(),
            parked: Parked::default(),
        }
    }

    async fn profile(&self) -> tokio::sync::RwLockReadGuard<'_, Profile> {
        self.profile.read().await
    }

    /// What the UI is told about Tor, for the open profile (`crate::tor::Tor::view`): its network (`None`: it cannot
    /// be read) and whether it goes without Tor by the user's choice.
    pub async fn tor_view(&self, tor: &crate::tor::Tor) -> crate::tor::TorView {
        let profile = self.profile().await;
        let without_tor = profile.app.as_ref().is_ok_and(|core| core.without_tor());
        tor.view(profile.network, without_tor)
    }

    /// What keeps a wallet busy, in the open profile or in one finishing in the background ([`Parked`]), while the
    /// user has not chosen to close anyway: exit then waits for it and the UI asks.
    pub fn busy_kind(&self) -> Option<BusyKind> {
        if self.exit_confirmed.load(Ordering::SeqCst) {
            return None;
        }
        self.wallet_busy()
    }

    /// What keeps a wallet busy in any profile, whatever the user chose (an exit put off waits for this). Non-blocking:
    /// while another profile is being opened, only the background ones are looked at, and the one being left is
    /// already among them ([`move_to_chosen`]).
    pub fn wallet_busy(&self) -> Option<BusyKind> {
        let open = self.profile.try_read().ok().and_then(|p| p.app.as_ref().ok().and_then(|core| core.busy_kind()));
        open.or_else(|| self.parked.busy_kind())
    }

    /// Whether this request to close the window goes through without looking for what has not gone out: the user
    /// chose to close anyway, or it was looked at a moment ago ([`AppState::let_close`]).
    pub fn take_close_pass(&self) -> bool {
        self.exit_confirmed.load(Ordering::SeqCst) || self.close_pass.swap(false, Ordering::SeqCst)
    }

    /// The next request to close the window goes through ([`AppState::take_close_pass`]).
    pub fn let_close(&self) {
        self.close_pass.store(true, Ordering::SeqCst);
    }

    /// What has not gone out yet in the open profile ([`crate::app::App::unsent_pending`]).
    pub async fn unsent_pending(&self) -> bool {
        let profile = self.profile().await;
        match &profile.app {
            Ok(core) => core.unsent_pending().await,
            Err(_) => false,
        }
    }

    /// The user chose to close now, whatever is running ([`AppState::busy_kind`] answers `None` from here on).
    pub fn confirm_exit(&self) {
        self.exit_confirmed.store(true, Ordering::SeqCst);
    }

    /// On exit: the open profile's core (session, then Midnight), or only Midnight without a core, and at the same
    /// time every profile finishing in the background. A profile being opened is waited for first, so a profile that a
    /// switch leaves in the background meanwhile is closed too (one is only left there while the profile is held for
    /// writing). If the user chose to close during a wallet operation, nothing waits for it
    /// ([`WalletClose::BySidecar`]).
    pub async fn shutdown(&self) {
        let wallet =
            if self.exit_confirmed.load(Ordering::SeqCst) { WalletClose::BySidecar } else { WalletClose::Orderly };
        let profile = self.profile.read().await;
        let open = async {
            match &profile.app {
                Ok(core) => core.shutdown_with(wallet).await,
                Err(_) => profile.sidecar.shutdown().await,
            }
        };
        tokio::join!(open, self.parked.shutdown_all(wallet));
    }
}

type State<'a> = tauri::State<'a, AppState>;
type Reply<T> = Result<T, AppError>;

/// The open profile's core, without holding the profile: for what the user starts that may run for long (a payment, a
/// send, a new address, a password change). Opening another profile does not wait for it: if the session is locked
/// meanwhile, it finishes in the background on its own profile ([`Parked`]), and its answer only reaches the screen
/// that asked, which is gone by then.
async fn core(state: &AppState) -> Reply<Arc<App>> {
    Ok(Arc::clone(state.profile().await.app()?))
}

#[derive(Serialize, TS, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "code")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum CommandError {
    /// Midnight is not available in this build or could not be started.
    MidnightUnavailable,
    /// Midnight is restarting; retry in a few seconds.
    MidnightRestarting,
    /// Midnight did not answer in time.
    MidnightTimeout,
    /// Midnight error with its JSON-RPC code (no message).
    MidnightError {
        #[serde(rename = "rpcCode")]
        rpc_code: i32,
    },
    Internal,
}

impl From<SidecarError> for CommandError {
    fn from(e: SidecarError) -> Self {
        log::warn!("[command] {e}");
        match e {
            SidecarError::NotAvailable(_) | SidecarError::Spawn(_) | SidecarError::ProtocolMismatch { .. } => {
                CommandError::MidnightUnavailable
            }
            SidecarError::Backoff { .. } => CommandError::MidnightRestarting,
            SidecarError::Rpc(rpc) => rpc.into(),
        }
    }
}

impl From<RpcError> for CommandError {
    fn from(e: RpcError) -> Self {
        match e {
            RpcError::Timeout => CommandError::MidnightTimeout,
            RpcError::Closed => CommandError::MidnightRestarting,
            RpcError::Remote { code, .. } => {
                CommandError::MidnightError { rpc_code: i32::try_from(code).unwrap_or(i32::MIN) }
            }
            RpcError::BadResponse(_) | RpcError::Encode(_) => CommandError::Internal,
        }
    }
}

/// Health of the Midnight connection, for the UI.
#[derive(Serialize, TS, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct MidnightHealth {
    pub sidecar_version: String,
    pub node_version: String,
    pub proof_server: bool,
    pub indexer: bool,
}

#[tauri::command]
pub async fn sidecar_status(state: State<'_>) -> Result<SidecarStatus, CommandError> {
    let sidecar = Arc::clone(&state.profile().await.sidecar);
    Ok(sidecar.status().await)
}

#[tauri::command]
pub async fn sidecar_ping(state: State<'_>) -> Result<MidnightHealth, CommandError> {
    // If another instance owns the profile, this one never starts the sidecar (not even when the UI asks): Midnight
    // is simply unavailable here.
    // The profile is not held while Midnight starts (up to half a minute): opening another one need not wait for it.
    let sidecar = {
        let profile = state.profile().await;
        if profile.app.as_ref().err() == Some(&CoreError::ProfileInUse) {
            return Err(CommandError::MidnightUnavailable);
        }
        Arc::clone(&profile.sidecar)
    };
    let client = sidecar.client().await?;
    let ping: PingResult = client.call("ping", &serde_json::Value::Null, crate::deadlines::SIDECAR_PING).await?;
    Ok(MidnightHealth {
        sidecar_version: ping.sidecar_version,
        node_version: ping.node,
        proof_server: ping.proof_server,
        indexer: ping.indexer,
    })
}

/// Whether the NightMail server (mail, relayer and Issuer) answers. Needs no session.
#[tauri::command]
pub async fn server_ping(state: State<'_>) -> Reply<ServerHealth> {
    // Not held during the checks (seconds): opening another profile need not wait for them.
    let core = Arc::clone(state.profile().await.app()?);
    Ok(core.server_health().await)
}

// ---------- Seed and session ----------

#[tauri::command]
pub async fn app_status(state: State<'_>) -> Reply<AppStatus> {
    Ok(state.profile().await.app()?.status().await)
}

/// Creating a profile, step 1: the new words, kept only in the core's memory until `create_seed` or
/// `discard_seed_draft`.
#[tauri::command]
pub async fn draft_seed(state: State<'_>) -> Reply<SeedDraft> {
    state.profile().await.app()?.draft_seed().await
}

/// Creating a profile, step 2: saves the words of `draft` sealed with the password and opens the session. `name`: the
/// one the profile will have, only to check the password (`new_password`).
#[tauri::command]
pub async fn create_seed(state: State<'_>, draft: u32, password: Secret, name: Option<String>) -> Reply<()> {
    let profile = state.profile().await;
    new_password(&profile, &password, name).await?;
    profile.app()?.create_seed(draft, password).await?;
    mark_entered(&profile).await;
    Ok(())
}

/// Back from the words: they are dropped from memory, nothing was saved.
#[tauri::command]
pub async fn discard_seed_draft(state: State<'_>, draft: u32) -> Reply<()> {
    state.profile().await.app()?.discard_seed_draft(draft);
    Ok(())
}

#[tauri::command]
pub async fn unlock(state: State<'_>, password: Secret) -> Reply<()> {
    let profile = state.profile().await;
    profile.app()?.unlock(password).await?;
    mark_entered(&profile).await;
    Ok(())
}

#[tauri::command]
pub async fn lock(state: State<'_>) -> Reply<()> {
    state.profile().await.app()?.lock().await
}

/// The computer slept or its clock went back (`crate::lock_watch`): the open profile locks, if it is
/// unlocked, and the UI is told. Whether it locked.
pub async fn lock_on_jump(state: &AppState) -> bool {
    let Ok(app) = core(state).await else { return false };
    if app.session().await.is_err() {
        return false;
    }
    app.lock().await.is_ok()
}

/// `name`: as in `create_seed`.
#[tauri::command]
pub async fn restore_seed(state: State<'_>, phrase: Secret, password: Secret, name: Option<String>) -> Reply<()> {
    let profile = state.profile().await;
    new_password(&profile, &password, name).await?;
    profile.app()?.restore_seed(phrase, password).await?;
    mark_entered(&profile).await;
    Ok(())
}

/// As `restore_seed`, from a draft the core already holds instead of typed words.
#[tauri::command]
pub async fn restore_draft(state: State<'_>, draft: u32, password: Secret, name: Option<String>) -> Reply<()> {
    let profile = state.profile().await;
    new_password(&profile, &password, name).await?;
    profile.app()?.restore_draft(draft, password).await?;
    mark_entered(&profile).await;
    Ok(())
}

/// Whether a new password is good enough, asked while it is typed. Saving checks it again. `name`: as in `create_seed`.
#[tauri::command]
pub async fn check_new_password(state: State<'_>, password: Secret, name: Option<String>) -> Reply<()> {
    new_password(&*state.profile().await, &password, name).await
}

/// What this computer can ask for a passkey, so the options can be offered.
#[tauri::command]
pub async fn passkey_available() -> Reply<Devices> {
    Ok(crate::passkey::devices().await)
}

/// Creates a passkey on the user's phone or security key for a new profile called `name`, and gives the draft to save
/// with `create_seed`. The steps to show arrive as `AppEvent::Passkey`; it ends when the device does, or
/// `passkey_cancel`. A security key shows a label (`Stage::Key`) instead of the name.
#[tauri::command]
pub async fn passkey_create(
    window: tauri::WebviewWindow,
    state: State<'_>,
    name: String,
    device: Device,
) -> Reply<u32> {
    let name = required_name(&name)?;
    let app = core(&state).await?;
    if device == Device::Key {
        return app.passkey_create_on_key(handle_of(&window)).await;
    }
    app.passkey_create(&name).await
}

/// The window the dialog for a security key goes over (`HWND`); 0 if there is none.
fn handle_of(window: &tauri::WebviewWindow) -> isize {
    #[cfg(windows)]
    return window.hwnd().map_or(0, |hwnd| hwnd.0 as isize);
    #[cfg(not(windows))]
    {
        let _ = window;
        0
    }
}

/// The name of a profile, which the phone shows next to its passkey: `InvalidInput` if there is none or it is too long.
fn required_name(name: &str) -> Reply<String> {
    accounts::clean_name(name).ok().flatten().ok_or(AppError::Core(CoreError::InvalidInput))
}

/// Reads the passkey of an existing profile from the user's phone or security key, and gives the draft to save with `restore_draft`.
/// The rest, as `passkey_create`.
#[tauri::command]
pub async fn passkey_read(window: tauri::WebviewWindow, state: State<'_>, device: Device) -> Reply<u32> {
    let app = core(&state).await?;
    if device == Device::Key {
        return app.passkey_read_on_key(handle_of(&window)).await;
    }
    app.passkey_read().await
}

/// Stops what `passkey_create` or `passkey_read` is doing, which ends as cancelled. Nothing going on: does nothing.
#[tauri::command]
pub async fn passkey_cancel(state: State<'_>) -> Reply<()> {
    core(&state).await?.passkey_cancel();
    Ok(())
}

/// After unlocking, creating or restoring: if the session is open now, the open account is the one entered most
/// recently ("Usado recientemente" in the list, [`Accounts::mark_entered`]). Opening or choosing an account does not
/// count. Best effort: failing to write it never fails the session.
async fn mark_entered(profile: &Profile) {
    let (Ok(core), Some(accounts)) = (&profile.app, &profile.accounts) else { return };
    if core.status().await.unlocked
        && let Err(e) = accounts.mark_entered(accounts.current())
    {
        log::warn!("[accounts] could not remember the account entered: {e}");
    }
}

#[tauri::command]
pub async fn recover(state: State<'_>, op: u64) -> Reply<RecoveryReport> {
    core(&state).await?.recover(op).await
}

#[tauri::command]
pub async fn reveal_seed(state: State<'_>, password: Secret) -> Reply<SeedPhrase> {
    state.profile().await.app()?.reveal_seed(password).await
}

#[tauri::command]
pub async fn change_password(state: State<'_>, current: Secret, new: Secret) -> Reply<()> {
    new_password(&*state.profile().await, &new, None).await?;
    core(&state).await?.change_password(current, new).await
}

/// A new password (create, restore, change) must pass the minimum rule (`keys::check_new_password`):
/// checked first, before any password is tried, so a weak one never costs an attempt. `name`: the profile's while it
/// is not saved yet; without it, the saved one.
async fn new_password(profile: &Profile, password: &Secret, name: Option<String>) -> Reply<()> {
    let name = match name {
        Some(name) => accounts::clean_name(&name).ok().flatten(),
        None => profile.accounts.as_ref().and_then(Accounts::current_name),
    };
    judge_password(password, name).await
}

/// On a blocking thread: a long password full of symbols takes a while.
async fn judge_password(password: &Secret, name: Option<String>) -> Reply<()> {
    let password = Secret(password.0.clone());
    tokio::task::spawn_blocking(move || keys::check_new_password(&password.0, name.as_deref()))
        .await
        .map_err(|_| AppError::Core(CoreError::Internal))?
        .map_err(AppError::from)
}

// ---------- Plan ----------

#[tauri::command]
pub async fn get_plan(state: State<'_>) -> Reply<PlanView> {
    state.profile().await.app()?.session().await?.plan().await
}

#[tauri::command]
pub async fn get_price(state: State<'_>) -> Reply<String> {
    state.profile().await.app()?.session().await?.price().await
}

#[tauri::command]
pub async fn get_free_plan(state: State<'_>, op: u64) -> Reply<BonoInfo> {
    let session = core(&state).await?.session().await?;
    let result = session.free_plan(op).await;
    session.retry_later_if_payment_pending(&result).await;
    result
}

#[tauri::command]
pub async fn pay_fiat(state: State<'_>, op: u64) -> Reply<BonoInfo> {
    let session = core(&state).await?.session().await?;
    let result = session.pay_fiat(op).await;
    session.retry_later_if_payment_pending(&result).await;
    result
}

#[tauri::command]
pub async fn pay_shielded(state: State<'_>, amount: String, op: u64) -> Reply<BonoInfo> {
    let session = core(&state).await?.session().await?;
    let result = session.pay_shielded(amount, op).await;
    session.retry_later_if_payment_pending(&result).await;
    result
}

#[tauri::command]
pub async fn wallet_info(state: State<'_>, op: u64) -> Reply<WalletView> {
    core(&state).await?.session().await?.wallet(op).await
}

#[tauri::command]
pub async fn faucet(state: State<'_>, op: u64) -> Reply<()> {
    core(&state).await?.session().await?.faucet(op).await
}

// ---------- Addresses ----------

#[tauri::command]
pub async fn list_addresses(state: State<'_>) -> Reply<Vec<AddressView>> {
    state.profile().await.app()?.session().await?.addresses().await
}

#[tauri::command]
pub async fn check_name(state: State<'_>, name: String) -> Reply<NameCheck> {
    state.profile().await.app()?.session().await?.check_name(name).await
}

#[tauri::command]
pub async fn create_mailbox(state: State<'_>, name: String, op: u64) -> Reply<AddressView> {
    let session = core(&state).await?.session().await?;
    let result = session.create_mailbox(name, op).await;
    session.retry_later_if_needed(&result);
    result
}

#[tauri::command]
pub async fn create_alias(state: State<'_>, op: u64) -> Reply<AddressView> {
    let session = core(&state).await?.session().await?;
    let result = session.create_alias(op).await;
    session.retry_later_if_needed(&result);
    result
}

#[tauri::command]
pub async fn provide_name(state: State<'_>, slot: SlotId, name: String, op: u64) -> Reply<AddressView> {
    let session = core(&state).await?.session().await?;
    let result = session.provide_name(slot, name, op).await;
    session.retry_later_if_needed(&result);
    result
}

/// Abandons one of our addresses (`addr_key` in hex): a local, irreversible mark that does not touch the chain.
///
/// Asked once more with the system's own dialog, outside the webview (`crate::native_confirm`): a script
/// that got into the window cannot give an address up by itself. `lang` is the UI's language, for that dialog.
#[tauri::command]
pub async fn abandon_address(
    window: tauri::WebviewWindow,
    state: State<'_>,
    addr_key: String,
    lang: String,
) -> Reply<()> {
    let session = core(&state).await?.session().await?;
    confirm_natively(&window, crate::native_confirm::Question::abandon_address(Lang::from_code(&lang))).await?;
    session.abandon_address(addr_key).await
}

/// The system's own confirmation (`crate::native_confirm`): `Declined` if the user says no. Where there is no such
/// dialog, the webview's confirmation (already given) stands alone.
async fn confirm_natively(window: &tauri::WebviewWindow, question: crate::native_confirm::Question) -> Reply<()> {
    match crate::native_confirm::ask(window, question).await {
        answer if answer.go_ahead() => Ok(()),
        _ => Err(AppError::Core(CoreError::Declined)),
    }
}

// ---------- Mail ----------

#[tauri::command]
pub async fn list_messages(state: State<'_>, query: MessageQuery) -> Reply<Vec<MessageView>> {
    state.profile().await.app()?.session().await?.messages(query).await
}

#[tauri::command]
pub async fn get_message(state: State<'_>, id: i64) -> Reply<MessageDetail> {
    state.profile().await.app()?.session().await?.message(id).await
}

#[tauri::command]
pub async fn set_flags(state: State<'_>, id: i64, flags: FlagsInput) -> Reply<()> {
    state.profile().await.app()?.session().await?.set_flags(id, flags).await
}

/// The conversation of a received message: its received messages and the ones we sent in it.
#[tauri::command]
pub async fn get_thread(state: State<'_>, id: i64) -> Reply<crate::app::send::ThreadView> {
    state.profile().await.app()?.session().await?.get_thread(id).await
}

/// Applies the same flags to several messages in one transaction (Inbox or Archive selection).
#[tauri::command]
pub async fn set_flags_many(state: State<'_>, ids: Vec<i64>, flags: FlagsInput) -> Reply<()> {
    state.profile().await.app()?.session().await?.set_flags_many(ids, flags).await
}

// ---------- Sending and «Sent» ----------

/// Sends a mail from one of our addresses (`fromAddrKey`, hex) to 1-10 NightMail addresses (`to`, in the order
/// written). An error (`SendError`, `RecipientError` saying which recipient, or `invalidInput`) means nothing was
/// stored or sent; otherwise the message as stored: `sent`, `queued` while the others wait for their moment, or
/// `failed` with its reason (retry it with `retry_sent`). The body is wiped from the core's memory once sent. `replyTo`: the id of the
/// received message it answers, if any.
#[tauri::command]
pub async fn send_mail(
    state: State<'_>,
    from_addr_key: String,
    to: Vec<String>,
    subject: String,
    body: Secret,
    reply_to: Option<i64>,
    op: u64,
) -> Reply<SentView> {
    core(&state).await?.session().await?.send_mail(from_addr_key, to, subject, body, reply_to, op).await
}

/// Delivers a sent message that is not `sent` again: the same mail (Message-ID and date), so the recipient keeps one.
#[tauri::command]
pub async fn retry_sent(state: State<'_>, id: i64) -> Reply<SentView> {
    core(&state).await?.session().await?.retry_sent(id).await
}

#[tauri::command]
pub async fn list_sent(state: State<'_>, query: SentQuery) -> Reply<Vec<SentView>> {
    state.profile().await.app()?.session().await?.list_sent(query).await
}

#[tauri::command]
pub async fn get_sent(state: State<'_>, id: i64) -> Reply<SentDetail> {
    state.profile().await.app()?.session().await?.get_sent(id).await
}

/// Deletes a sent message from this device for good (it was never stored anywhere else).
#[tauri::command]
pub async fn delete_sent(state: State<'_>, id: i64) -> Reply<()> {
    state.profile().await.app()?.session().await?.delete_sent(id).await
}

/// The open profile's privacy mode: «Privado» (`private`) or «Máxima privacidad» (`maximum`).
#[tauri::command]
pub async fn get_privacy_mode(state: State<'_>) -> Reply<crate::mail::privacy::PrivacyMode> {
    state.profile().await.app()?.session().await?.privacy_mode()
}

/// Switches the open profile's privacy mode. What waits to go up is drawn again under the new numbers; nothing is sent
/// because of the switch.
#[tauri::command]
pub async fn set_privacy_mode(state: State<'_>, mode: crate::mail::privacy::PrivacyMode) -> Reply<()> {
    state.profile().await.app()?.session().await?.set_privacy_mode(mode).await
}

/// Whether the fake writes of the cover traffic are on for the open profile (off by
/// default).
#[tauri::command]
pub async fn get_cover_writes(state: State<'_>) -> Reply<bool> {
    state.profile().await.app()?.session().await?.cover_writes().await
}

/// Turns them on or off for the open profile. Off is how a profile starts, so it is not asked again by the system's
/// own dialog; the log says it (a script in the window cannot turn them off unseen).
#[tauri::command]
pub async fn set_cover_writes(state: State<'_>, on: bool) -> Reply<()> {
    state.profile().await.app()?.session().await?.set_cover_writes(on).await?;
    log::info!("[app] fake writes of the cover traffic turned {} from the window", if on { "on" } else { "off" });
    Ok(())
}

// ---------- «Tus equipos»: copies of the history and pairing ----------

async fn session_of(state: &State<'_>) -> Reply<Arc<crate::app::Session>> {
    state.profile().await.app()?.session().await
}

/// The copy job under way, how the last one ended and when the last copy was made.
#[tauri::command]
pub async fn get_copies(state: State<'_>) -> Reply<crate::app::packs::CopiesView> {
    session_of(&state).await?.copies().await
}

#[tauri::command]
pub async fn dismiss_copy_reminder(state: State<'_>) -> Reply<()> {
    session_of(&state).await?.dismiss_copy_reminder().await
}

/// What a copy of the history would take, with and without attachments.
#[tauri::command]
pub async fn copy_size(state: State<'_>) -> Reply<crate::app::packs::CopySize> {
    session_of(&state).await?.copy_size().await
}

/// The file the user chose in the system's own dialog (`crate::native_file`); `None` if they closed it.
async fn choose_file(window: &tauri::WebviewWindow, request: crate::native_file::Request) -> Reply<Option<PathBuf>> {
    match crate::native_file::ask(window, request).await {
        crate::native_file::Choice::File(path) => Ok(Some(path)),
        crate::native_file::Choice::None => Ok(None),
        crate::native_file::Choice::Unavailable => Err(AppError::Core(CoreError::Internal)),
    }
}

/// Asks where with the system's own dialog and writes a copy there in the background. `false`: the user closed the
/// dialog. The path never reaches the webview.
#[tauri::command]
pub async fn export_copy(window: tauri::WebviewWindow, state: State<'_>, attachments: bool, lang: String) -> Reply<bool> {
    let session = session_of(&state).await?;
    let now = crate::mail::client::local_now();
    let request = crate::native_file::Request::save(Lang::from_code(&lang), now);
    let Some(path) = choose_file(&window, request).await? else { return Ok(false) };
    session.export_copy(path, attachments).map(|()| true)
}

/// Asks which copy with the system's own dialog and joins it with what is here in the background. `false`: the user
/// closed the dialog.
#[tauri::command]
pub async fn import_copy(window: tauri::WebviewWindow, state: State<'_>, lang: String) -> Reply<bool> {
    let session = session_of(&state).await?;
    session.may_join().await?;
    let request = crate::native_file::Request::open(Lang::from_code(&lang));
    let Some(path) = choose_file(&window, request).await? else { return Ok(false) };
    session.import_copy(path).await.map(|()| true)
}

/// The copy on the server, if there is one, and the largest it takes. Asks the server.
#[tauri::command]
pub async fn get_server_copy(state: State<'_>) -> Reply<crate::app::packs::ServerCopyView> {
    session_of(&state).await?.server_copy().await
}

/// Puts a copy on the server in the background, or goes on with one left half way.
#[tauri::command]
pub async fn upload_copy(state: State<'_>, attachments: bool) -> Reply<()> {
    session_of(&state).await?.upload_copy(attachments)
}

#[tauri::command]
pub async fn forget_copy_upload(state: State<'_>) -> Reply<()> {
    session_of(&state).await?.forget_copy_upload().await
}

#[tauri::command]
pub async fn download_copy(state: State<'_>) -> Reply<()> {
    session_of(&state).await?.download_copy().await
}

/// Deletes the copy of the history on the server. Asked once more with the system's own dialog (as
/// [`abandon_address`]): a script in the window cannot delete it by itself.
#[tauri::command]
pub async fn delete_server_copy(window: tauri::WebviewWindow, state: State<'_>, upload: String, lang: String) -> Reply<()> {
    let session = session_of(&state).await?;
    confirm_natively(&window, crate::native_confirm::Question::delete_server_copy(Lang::from_code(&lang))).await?;
    session.delete_server_copy(upload).await
}

#[tauri::command]
pub async fn cancel_copy(state: State<'_>) -> Reply<()> {
    session_of(&state).await?.cancel_copy()
}

/// This device, the others of the profile and the pairing under way.
#[tauri::command]
pub async fn get_devices(state: State<'_>) -> Reply<crate::app::packs::DevicesView> {
    session_of(&state).await?.devices().await
}

#[tauri::command]
pub async fn set_device_name(state: State<'_>, name: String) -> Reply<()> {
    session_of(&state).await?.set_device_name(name).await
}

/// «Cerrar sesión» of another installation of the profile: it removes the profile and its mail from its computer.
///
/// The open profile's password is asked as "Eliminar perfil" asks it (same failed-attempt
/// counter and waits; wrong, nothing is done), and then the system's own dialog asks once more, outside the webview:
/// neither someone at an unlocked computer nor a script in the window signs the other installations out by itself.
#[tauri::command]
pub async fn forget_device(
    window: tauri::WebviewWindow,
    state: State<'_>,
    id: String,
    password: Secret,
    lang: String,
) -> Reply<()> {
    let session = session_of(&state).await?;
    check_open_password(&state, password).await?;
    confirm_natively(&window, crate::native_confirm::Question::sign_out_device(Lang::from_code(&lang))).await?;
    session.forget_device(id).await
}

/// «Cerrar las demás sesiones»: every other installation of the profile is signed out ([`forget_device`] for each),
/// with the same password and the same question of the system.
#[tauri::command]
pub async fn forget_other_devices(
    window: tauri::WebviewWindow,
    state: State<'_>,
    password: Secret,
    lang: String,
) -> Reply<()> {
    let session = session_of(&state).await?;
    check_open_password(&state, password).await?;
    confirm_natively(&window, crate::native_confirm::Question::sign_out_others(Lang::from_code(&lang))).await?;
    session.forget_other_devices().await
}

/// Checks the open account's password, as deleting it does ([`check_delete_password`]): the same failed-attempt
/// counter and waits as unlocking.
async fn check_open_password(state: &AppState, password: Secret) -> Reply<()> {
    let deletion = {
        let profile = state.profile().await;
        let accounts = profile.accounts()?;
        accounts.prepare_delete(accounts.current(), profile.profile_lock.is_some()).map_err(delete_error)?
    };
    check_delete_password(&deletion, password).await
}

#[tauri::command]
pub async fn start_pairing(state: State<'_>, role: crate::mail::devices::pairing::PairRole) -> Reply<()> {
    session_of(&state).await?.start_pairing(role).await
}

/// The user says both devices show the same code. Asked once more with the system's own dialog: on the
/// device that has the mail, the whole history goes to the other one. What is confirmed is the code that was being
/// compared when the question was asked: another pairing that took its place meanwhile is not.
#[tauri::command]
pub async fn confirm_pairing(window: tauri::WebviewWindow, state: State<'_>, lang: String) -> Reply<()> {
    let session = session_of(&state).await?;
    let (role, code) = session.pairing_to_confirm()?;
    confirm_natively(&window, crate::native_confirm::Question::confirm_pairing(Lang::from_code(&lang), role)).await?;
    session.confirm_pairing(&code)
}

#[tauri::command]
pub async fn cancel_pairing(state: State<'_>) -> Reply<()> {
    session_of(&state).await?.cancel_pairing()
}

/// «Subir todo ahora»: each address with anything waiting to go up uploads it at its own moment of the next minute.
/// Refused while the profile is locked; already running, nothing new starts. The card's state.
#[tauri::command]
pub async fn upload_all(state: State<'_>) -> Reply<crate::app::UploadStatus> {
    state.profile().await.app()?.session().await?.upload_all().await
}

/// What is still waiting to go up to the server, and the «Subir todo ahora» under way.
#[tauri::command]
pub async fn upload_status(state: State<'_>) -> Reply<crate::app::UploadStatus> {
    state.profile().await.app()?.session().await?.upload_status().await
}

/// How many sent messages there are, from one of our addresses (`addrKey` in hex) or from all.
#[tauri::command]
pub async fn count_sent(state: State<'_>, addr_key: Option<String>) -> Reply<u64> {
    state.profile().await.app()?.session().await?.count_sent(addr_key).await
}

/// Whether the open profile was restored here with its 24 words (its sent mail from other devices is not here).
#[tauri::command]
pub async fn profile_restored(state: State<'_>) -> Reply<crate::app::views::ProfileRestore> {
    state.profile().await.app()?.session().await?.restored().await
}

#[tauri::command]
pub async fn sync_now(state: State<'_>) -> Reply<()> {
    state.profile().await.app()?.session().await?.sync_now();
    Ok(())
}

#[tauri::command]
pub async fn retry_stale(state: State<'_>) -> Reply<()> {
    state.profile().await.app()?.session().await?.retry_stale().await
}

#[tauri::command]
pub async fn resume_paused_slot(state: State<'_>, slot: SlotId, op: u64) -> Reply<AddressView> {
    let session = core(&state).await?.session().await?;
    let result = session.resume_paused_slot(slot, op).await;
    session.retry_later_if_needed(&result);
    result
}

#[tauri::command]
pub async fn abandon_slot(state: State<'_>, slot: SlotId) -> Reply<()> {
    state.profile().await.app()?.session().await?.abandon_slot(slot).await
}

#[tauri::command]
pub async fn forget_pending_bono(state: State<'_>, n: u32, k: u32) -> Reply<()> {
    state.profile().await.app()?.session().await?.forget_pending_bono(n, k).await
}

#[tauri::command]
pub async fn list_pending_slots(state: State<'_>) -> Reply<Vec<PendingSlot>> {
    state.profile().await.app()?.session().await?.pending_slots().await
}

/// Sent messages (their `id`s) that failed while they waited for their turn, until the user sees or closes the notice.
#[tauri::command]
pub async fn list_queue_failures(state: State<'_>) -> Reply<Vec<i64>> {
    session_of(&state).await?.queue_failures().await
}

/// Whether the operator's notice sends the mail to the recipients' mailboxes now (`mail::detour`).
#[tauri::command]
pub async fn mail_detoured(state: State<'_>) -> Reply<bool> {
    Ok(session_of(&state).await?.mail_detoured())
}

/// The user saw or closed that notice: forgets the messages it showed.
#[tauri::command]
pub async fn dismiss_queue_failures(state: State<'_>, ids: Vec<i64>) -> Reply<()> {
    session_of(&state).await?.dismiss_queue_failures(ids).await
}

/// Addresses shown as created that never reached the chain, until the user closes the notice.
#[tauri::command]
pub async fn list_lost_addresses(state: State<'_>) -> Reply<Vec<LostAddressView>> {
    state.profile().await.app()?.session().await?.lost_addresses().await
}

/// The user closed that notice: forgets the lost addresses it showed (their `id`s).
#[tauri::command]
pub async fn dismiss_lost_addresses(state: State<'_>, ids: Vec<i64>) -> Reply<()> {
    state.profile().await.app()?.session().await?.dismiss_lost_addresses(ids).await
}

/// Alarms about the keys of an address, until the user closes the notice.
#[tauri::command]
pub async fn list_key_alarms(state: State<'_>) -> Reply<Vec<crate::app::KeyAlarmView>> {
    state.profile().await.app()?.session().await?.key_alarms().await
}

/// The user closed that notice: the alarms it showed (their `id`s) are not shown again.
#[tauri::command]
pub async fn dismiss_key_alarms(state: State<'_>, ids: Vec<i64>) -> Reply<()> {
    state.profile().await.app()?.session().await?.dismiss_key_alarms(ids).await
}

/// Resumes unfinished work now; the result arrives as an event (`resumed`/`resumeFailed`).
#[tauri::command]
pub async fn resume_now(state: State<'_>) -> Reply<()> {
    state.profile().await.app()?.session().await?.resume_now();
    Ok(())
}

// ---------- Links ----------

/// Validates a link from an email and returns what the confirmation should show (the URL that will be opened).
#[tauri::command]
pub async fn inspect_link(state: State<'_>, url: String) -> Reply<LinkInfo> {
    state.profile().await.app()?.session().await?;
    let info = crate::link::inspect_link(&url)?;
    crate::link::remember_inspected(&info.url);
    Ok(info)
}

/// After confirmation: validates again and opens exactly the normalised URL in the system browser, using the `open`
/// crate from the core (no plugin: the webview has no command or permission to open anything). Only a link that
/// `inspect_link` showed for confirmation in the last minutes, and only once (`crate::link::take_inspected`): otherwise `Declined`.
#[tauri::command]
pub async fn open_link(state: State<'_>, url: String) -> Reply<()> {
    state.profile().await.app()?.session().await?;
    let info = crate::link::inspect_link(&url)?;
    if !crate::link::take_inspected(&info.url) {
        log::warn!("[link] a link was asked to open without being shown for confirmation");
        return Err(AppError::Core(CoreError::Declined));
    }
    Ok(crate::link::open_checked(&info.url, |checked| open::that_detached(checked))?)
}

// ---------- Taskbar badge ----------

/// Badge on NightMail's Windows taskbar button (`crate::badge`): Inbox unread count ("99+" from 100), nothing for 0,
/// or the padlock if `locked`. `show_count = false` hides the number while unlocked. Applies only to the calling
/// window, so the UI gets no window API. No-op outside Windows. Also called on lock, after the session is gone.
///
/// The core session decides, not the UI ([`crate::badge::decide`]): without a session the padlock is shown (or
/// nothing if never unlocked since startup) even if `locked: false` arrives with a number. Returns whether the padlock
/// is shown, so the UI knows what is actually visible. Decision and update happen under the session lock
/// ([`crate::app::App::with_session_now`]), so a number decided while open is queued before the padlock of a
/// concurrent lock.
#[tauri::command]
pub async fn set_taskbar_badge(
    state: State<'_>,
    window: tauri::Window,
    unread: u32,
    locked: bool,
    show_count: bool,
) -> Result<bool, CommandError> {
    use crate::badge::{Badge, SessionNow, apply, decide};
    // Outside the session lock: this blocks on the main thread.
    let scale = window.scale_factor().unwrap_or(1.0);
    let show = |session: SessionNow| {
        let badge = decide(unread, locked, show_count, session);
        apply(&window, badge, scale).map(|()| badge == Some(Badge::Locked))
    };
    // The profile is not held while the badge is drawn (that waits on the main thread, where exit waits for the
    // profile). A profile closed meanwhile has no session: it can only show the padlock.
    let core = state.profile().await.app.clone();
    let shown = match core {
        Ok(app) => app.with_session_now(show).await,
        Err(_) => show(SessionNow::NeverOpened),
    };
    shown.map_err(|e| {
        log::warn!("[badge] {e}");
        CommandError::Internal
    })
}

// ---------- New-mail sound ----------

/// Plays the new-mail sound from the system (`crate::chime`), outside the webview, so it is heard with the window
/// minimised or behind others. Only with NightMail unlocked: locked, nothing is announced. Returns whether it played;
/// `false` outside Windows, and the UI then plays it with Web Audio.
#[tauri::command]
pub async fn play_chime(state: State<'_>) -> Reply<bool> {
    state.profile().await.app()?.session().await?;
    Ok(crate::chime::play())
}

// ---------- Copy of the recovery phrase and its wipe ----------

/// Windows: copies the recovery phrase to the clipboard, out of the clipboard history (Win+V) and the cloud
/// clipboard, and wipes it from there 30 seconds later or when the app closes, if it is still there
/// (`crate::clipboard_wipe`). Only its fingerprint is kept, and `text` is zeroed here (best effort: not the IPC
/// message it came in, nor its decoding). Without a session too: the phrase is shown when creating a profile. Returns
/// whether it was copied. `false` outside Windows, where the UI never calls it (it copies and wipes the phrase itself).
/// Not `async`: it runs on the main thread, which owns the window the clipboard needs, and in order with
/// [`cancel_clipboard_wipe`]. That thread waits a quarter of a second at most if another program holds the clipboard.
///
/// Only a valid 24-word phrase, and only the one of the profile being created or with the session open
/// (`crate::app::App::may_copy_phrase`): anything else is refused (`false`, nothing copied).
#[tauri::command]
pub fn copy_secret(window: tauri::WebviewWindow, state: State<'_>, text: String) -> bool {
    let text = zeroize::Zeroizing::new(text);
    // Not waited for: this runs on the main thread. A profile being switched right now refuses the copy.
    let allowed = state.profile.try_read().is_ok_and(|profile| profile.app().is_ok_and(|app| app.may_copy_phrase(&text)));
    if !allowed {
        log::warn!("[clipboard] a copy that is not the recovery phrase of this moment was refused");
        return false;
    }
    #[cfg(windows)]
    {
        let owner = window.hwnd().map_or(std::ptr::null_mut(), |hwnd| hwnd.0);
        crate::clipboard_wipe::copy_secret(owner, text)
    }
    #[cfg(not(windows))]
    {
        drop((window, text));
        false
    }
}

/// After any other copy in the app: the pending wipe is dropped, the clipboard no longer holds the phrase.
#[tauri::command]
pub fn cancel_clipboard_wipe() {
    crate::clipboard_wipe::cancel();
}

/// Whether the window is kept out of screenshots, recordings and Windows Recall (`crate::hardening`): on
/// unless the user turned it off in Settings.
#[tauri::command]
pub async fn get_capture_protection(handle: tauri::AppHandle) -> Reply<bool> {
    use tauri::Manager;
    Ok(crate::hardening::capture_protected(handle.path().app_data_dir().ok().as_deref()))
}

/// The user's choice in Settings: saved for the whole app and applied to the window now. Returns the value in force.
#[tauri::command]
pub async fn set_capture_protection(window: tauri::WebviewWindow, on: bool) -> Reply<bool> {
    use tauri::Manager;
    let dir = window.app_handle().path().app_data_dir().map_err(|_| AppError::Core(CoreError::Storage))?;
    crate::hardening::set_capture_protected(&dir, on).map_err(|e| {
        log::warn!("[hardening] could not save the screen capture choice: {e}");
        AppError::Core(CoreError::Storage)
    })?;
    if let Err(e) = window.set_content_protected(on) {
        log::warn!("[hardening] could not change the window's screen capture protection: {e}");
    }
    log::info!("[hardening] screen capture protection {}", if on { "on" } else { "off, by the user's choice" });
    Ok(on)
}

// ---------- Accounts ----------
// They work without a core too (account open in another window, incomplete settings): they only touch the profile
// folder's account list, never an account's files.
//
// Another account opens in this same window, without restarting the app: the open profile is closed for good
// ([`close_profile`]), or left finishing in the background ([`Parked`]), and the chosen one opened in its place
// ([`open_chosen`]). The UI then starts again from its front screen.

/// What switching did: the chosen account is open now in place of the previous one, or that account is already the
/// open one (nothing changes). Either way the UI returns to its front screen.
#[derive(Serialize, TS, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum SwitchOutcome {
    Switched,
    AlreadyOpen,
}

fn account_error(e: std::io::Error) -> AppError {
    log::warn!("[accounts] {e}");
    AppError::Core(match e.kind() {
        _ if crate::fsutil::is_insecure(&e) => CoreError::InsecureFiles,
        std::io::ErrorKind::NotFound => CoreError::NotFound,
        std::io::ErrorKind::InvalidInput => CoreError::InvalidInput,
        _ => CoreError::Storage,
    })
}

/// The profile held for opening another account, with the session locked. Checked first while other commands go on,
/// then again once held, when nothing can unlock meanwhile.
async fn hold_locked(state: &AppState) -> Reply<tokio::sync::RwLockWriteGuard<'_, Profile>> {
    state.profile().await.ensure_locked().await?;
    let profile = state.profile.write().await;
    profile.ensure_locked().await?;
    Ok(profile)
}

/// Closes the open profile for good: its core (the session, the words of a profile being created, then its Midnight,
/// which takes along any wallet still open in it) and the wait until its database is closed. Without a core, only its
/// Midnight. Midnight is killed at once, as ending the app's process did before (the session and the wallet are already
/// closed): a `buyBono` that may still be in flight is covered by its journal entry and settled at that account's next
/// unlock. Returns whether the database was released in time.
async fn close_profile(profile: &Profile) -> bool {
    let started = std::time::Instant::now();
    let released = match &profile.app {
        Ok(core) => core.shutdown_released().await,
        Err(_) => {
            profile.sidecar.kill().await;
            true
        }
    };
    if !released {
        log::warn!("[accounts] the closed profile's database is still in use");
    }
    log::info!("[accounts] profile closed in {} ms", started.elapsed().as_millis());
    released
}

/// Opens the account that `current-account` names under a profile folder, and says whether the profile list goes first:
/// [`opener`] in the app, the tests open their own.
type Opener<'a> = &'a (dyn Fn(Option<PathBuf>) -> (Profile, bool) + Sync);

/// How the app opens an account in this window ([`crate::open_profile`]). No previous process is finishing with it: in
/// use means in use by another window.
fn opener(handle: &tauri::AppHandle) -> impl Fn(Option<PathBuf>) -> (Profile, bool) + Sync + '_ {
    move |root| crate::open_profile(handle, root, Duration::ZERO)
}

/// After switching or "Nuevo perfil", puts in `profile`'s place the account that `current-account` names now. A leaving
/// profile whose session, locked a moment ago, is still finishing what the user started (a payment, a send) is not
/// waited for: it goes on in the background ([`Parked`]) with its own core, Midnight and profile lock, and the chosen
/// account opens at once. Any other is closed for good first ([`close_profile`]).
async fn move_to_chosen(state: &AppState, profile: &mut Profile, open: Opener<'_>) {
    let finishing = profile.app.as_ref().is_ok_and(|core| core.previous_closing());
    let ids = profile.accounts.as_ref().map(|a| (a.current().clone(), a.chosen()));
    let Some((leaving, chosen)) = ids.filter(|(leaving, chosen)| finishing && leaving != chosen) else {
        close_profile(profile).await;
        return open_chosen(state, profile, open).await;
    };
    // Left in the background first, so an exit meanwhile still finds its payment (`AppState::busy_kind`, `shutdown`)
    // while the chosen one is waited for or opened.
    let accounts = profile.accounts.clone();
    let leaving_profile = std::mem::replace(profile, between(accounts.clone()));
    state.parked.park(leaving, leaving_profile);
    log::info!("[accounts] the previous profile goes on finishing in the background");
    *profile = match state.parked.take(&chosen).await {
        Some(back) => take_back(state, back),
        None => open_new(state, accounts.map(|a| a.root().to_path_buf()), open),
    };
}

/// What stands in the open profile's place while a switch opens the next one (nothing reaches it: the profile is held
/// for writing): no core, and a Midnight that never starts.
fn between(accounts: Option<Accounts>) -> Profile {
    let init = crate::protocol::InitializeParams::new(crate::network::LEGACY, false);
    let sidecar = Arc::new(SidecarSupervisor::new(Err("no profile open".into()), init));
    Profile { sidecar, app: Err(CoreError::NotUnlocked), accounts, network: None, profile_lock: None }
}

/// After [`close_profile`], puts in `profile`'s place the account that `current-account` names now: taken back as it
/// is if it is still finishing in the background ([`Parked`], unlocking it brings its session back), opened anew
/// otherwise. The closed account's lock is released first (an empty account left behind is then tidied away, as at
/// startup). The window is not touched.
async fn open_chosen(state: &AppState, profile: &mut Profile, open: Opener<'_>) {
    let back = match profile.accounts.as_ref().map(Accounts::chosen) {
        Some(chosen) => state.parked.take(&chosen).await,
        None => None,
    };
    let root = profile.accounts.as_ref().map(|a| a.root().to_path_buf());
    profile.profile_lock = None;
    *profile = match back {
        Some(back) => take_back(state, back),
        None => open_new(state, root, open),
    };
}

/// Opens the account that `current-account` names now: the new one is taken and its core built, with a Midnight of
/// its own.
fn open_new(state: &AppState, root: Option<PathBuf>, open: Opener<'_>) -> Profile {
    let started = std::time::Instant::now();
    let (next, show_accounts) = open(root);
    state.show_accounts.store(show_accounts, Ordering::Relaxed);
    log::info!("[accounts] profile opened in {} ms", started.elapsed().as_millis());
    next
}

/// A profile that was finishing in the background is the open one again: it reads its accounts again as opening one
/// does (an empty account left behind is tidied away), and says whether the profile list goes first.
fn take_back(state: &AppState, mut back: Profile) -> Profile {
    if let Some(root) = back.accounts.as_ref().map(|a| a.root().to_path_buf()) {
        state.show_accounts.store(crate::accounts::take_show_accounts(&root), Ordering::Relaxed);
        back.accounts = Some(Accounts::at_startup(root));
    }
    log::info!("[accounts] a profile that was finishing in the background is open again");
    back
}

/// The accounts saved on this device (with a seed), account 1 first.
#[tauri::command]
pub async fn list_accounts(state: State<'_>) -> Reply<Vec<AccountView>> {
    state.profile().await.accounts()?.list().map_err(account_error)
}

/// Opens another account in this window: saves the choice, closes the open one and opens the chosen one. `id` is one
/// from `list_accounts`; anything else is refused. Only with the session locked.
#[tauri::command]
pub async fn switch_account(handle: tauri::AppHandle, state: State<'_>, id: String) -> Reply<SwitchOutcome> {
    let id = AccountId::parse(&id).ok_or(AppError::Core(CoreError::InvalidInput))?;
    if &id == state.profile().await.accounts()?.current() {
        return Ok(SwitchOutcome::AlreadyOpen);
    }
    let mut profile = hold_locked(&state).await?;
    let accounts = profile.accounts()?.clone();
    if &id == accounts.current() {
        return Ok(SwitchOutcome::AlreadyOpen);
    }
    accounts.choose(&id).map_err(account_error)?;
    move_to_chosen(&state, &mut profile, &opener(&handle)).await;
    Ok(SwitchOutcome::Switched)
}

/// "Nuevo perfil": prepares an empty account on `network`, saved with it for good, and opens it in this window, where
/// the front screen offers to create or restore. If the open account is itself still empty, that is the one to use: on
/// the same network it stays open (that network is saved, `Accounts::prepare_new`), on another one it opens again on
/// the chosen network. A network not available here ([`available_networks`]) is refused: `invalidInput`.
#[tauri::command]
pub async fn new_account(handle: tauri::AppHandle, state: State<'_>, network: Network) -> Reply<SwitchOutcome> {
    // A network that cannot work here would only open a profile with "Configuración incompleta".
    if !crate::available_networks().contains(&network) {
        return Err(AppError::Core(CoreError::InvalidInput));
    }
    let mut profile = hold_locked(&state).await?;
    let accounts = profile.accounts()?.clone();
    if accounts.prepare_new(network, profile.network).map_err(account_error)? == NewAccount::AlreadyOpen {
        return Ok(SwitchOutcome::AlreadyOpen);
    }
    move_to_chosen(&state, &mut profile, &opener(&handle)).await;
    Ok(SwitchOutcome::Switched)
}

/// Names the open account, right after creating or restoring it or later from Settings (`crate::accounts`: stored
/// unencrypted in its folder, shown in the list before unlocking). Empty: the automatic name, keeping its number. Only
/// with the session open, so only whoever knows the password can name it. Too long (after cleaning): `invalidInput`.
/// Returns the account as listed now.
#[tauri::command]
pub async fn set_account_name(state: State<'_>, name: String) -> Reply<AccountView> {
    let profile = state.profile().await;
    profile.app()?.session().await?;
    let accounts = profile.accounts()?;
    accounts.set_name(accounts.current(), &name).map_err(account_error)
}

/// What deleting did: the account is gone and this window goes on (another account than the open one), or the open
/// account was closed and a profile is open now in its place, so the UI starts again from its front screen. Then
/// `error` is `None` when it was deleted (another account opens, the profile list in front, or the welcome screen if
/// none is left), or why it could not be deleted after closing it (the same account opens again, and the deletion can
/// be repeated).
#[derive(Serialize, TS, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "kind")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum DeleteOutcome {
    Deleted,
    Switched { error: Option<AppError> },
}

fn delete_error(e: DeleteError) -> AppError {
    match e {
        DeleteError::InUse => AppError::Core(CoreError::ProfileInUse),
        DeleteError::NotFound => AppError::Core(CoreError::NotFound),
        DeleteError::Key(e) => e.into(),
        DeleteError::Io(e) => account_error(e),
    }
}

/// Checks the password of the account being deleted, as unlocking does.
async fn check_delete_password(deletion: &Deletion, password: Secret) -> Reply<()> {
    let dir = deletion.dir().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || keys::check_password(&dir, &password.0))
        .await
        .map_err(|_| AppError::Core(CoreError::Internal))?
        .map_err(|e| delete_error(DeleteError::Key(e)))
}

/// Removes the account's files ([`Accounts::delete`]) off the async threads.
async fn remove_account(accounts: &Accounts, deletion: Deletion) -> Reply<()> {
    let remover = accounts.clone();
    tauri::async_runtime::spawn_blocking(move || remover.delete(deletion))
        .await
        .map_err(|_| AppError::Core(CoreError::Internal))?
        .map_err(account_error)
}

/// "Eliminar perfil de este ordenador": deletes an account's files on this device (`crate::accounts`), nothing on the
/// chain. `id` is one from `list_accounts`; anything else is refused. The account's password is checked as unlocking
/// does (same failed-attempt counter and waits): wrong, nothing is deleted. Open in another window: `profileInUse`.
/// Still finishing a payment or a send in the background after moving to another profile ([`Parked`]): `sessionBusy`.
///
/// The open account (from Settings, or from the list on the front screen): its session is closed as "Cerrar sesión"
/// does (`sessionBusy` with an operation or payment in flight, and then nothing is deleted, as with `profileChanged` if
/// another account was opened meanwhile) and the profile is closed for good ([`close_profile`]) before removing
/// anything. Then another account opens in this window with the profile list in front, or the welcome screen if none is
/// left. From the moment its session is closed the answer is always `switched`: if removing fails midway (or its
/// database is not released in time, and then nothing is removed), the account is still there (the seed goes last), it
/// opens again in this window with the error, and the deletion can be repeated.
#[tauri::command]
pub async fn delete_account(
    handle: tauri::AppHandle,
    state: State<'_>,
    id: String,
    password: Secret,
) -> Reply<DeleteOutcome> {
    delete_with(&state, &id, password, &opener(&handle)).await
}

/// [`delete_account`], opening the next account with `open`.
async fn delete_with(state: &AppState, id: &str, password: Secret, open: Opener<'_>) -> Reply<DeleteOutcome> {
    let id = AccountId::parse(id).ok_or(AppError::Core(CoreError::InvalidInput))?;
    {
        let profile = state.profile().await;
        // One still finishing in the background (a payment it was letting finish) holds its files: not now. Asked with
        // the profile held, so one left there by a switch just before is answered so too, not as in use.
        if state.parked.holds(&id) {
            return Err(AppError::Core(CoreError::SessionBusy));
        }
        let accounts = profile.accounts()?;
        if &id != accounts.current() {
            // Another account than the open one, which goes on as it is.
            let deletion = accounts.prepare_delete(&id, false).map_err(delete_error)?;
            check_delete_password(&deletion, password).await?;
            remove_account(accounts, deletion).await?;
            return Ok(DeleteOutcome::Deleted);
        }
        // The open account: the password, while other commands go on. This process holds the account's lock only if
        // its core started; otherwise it is taken like any other (and released at the end of this block). An operation
        // or payment in flight is answered here, without waiting for it.
        let deletion = accounts.prepare_delete(&id, profile.profile_lock.is_some()).map_err(delete_error)?;
        check_delete_password(&deletion, password).await?;
        if profile.app.as_ref().is_ok_and(|core| core.session_busy()) {
            return Err(AppError::Core(CoreError::SessionBusy));
        }
    }
    // Held from here on: no other short command runs, so nothing changes between the checks and the deletion.
    let mut profile = state.profile.write().await;
    let accounts = profile.accounts()?.clone();
    if &id != accounts.current() {
        return Err(AppError::Core(CoreError::ProfileChanged));
    }
    let deletion = accounts.prepare_delete(&id, profile.profile_lock.is_some()).map_err(delete_error)?;
    // "Cerrar sesión". A long operation does not hold the profile ([`core`]): one started after the check above is
    // answered as there, looked at once more in the very step that locks (`App::lock_to_delete`), and then the session
    // is still open. Once locked nothing is refused any more. Background work may still take the payment lock
    // afterwards: `close_profile` below closes the session now, and its orderly shutdown waits for that lock (capped,
    // `SHUTDOWN_WAIT`).
    if let Ok(core) = &profile.app {
        // An operation or a payment in flight: nothing is deleted, and nothing was said to the other installations
        // (told first, they stopped keeping mail on the server for an installation that stayed).
        if core.session_busy() {
            return Err(AppError::Core(CoreError::SessionBusy));
        }
        // Before anything closes, a short try: its other installations stop waiting for this one to delete mail from
        // the server. Should the deletion fail after all, this installation is heard from again at its next round.
        core.farewell().await;
        core.lock_to_delete().await?;
    }
    // Nothing may write the account's files while they are removed: not even a database still held after the wait.
    let error = if close_profile(&profile).await {
        remove_account(&accounts, deletion).await.err()
    } else {
        Some(AppError::Core(CoreError::Storage))
    };
    if error.is_none()
        && let Err(e) = accounts.choose_after_delete()
    {
        // `current-account` no longer names the deleted account (`Accounts::delete`): account 1 opens next.
        log::warn!("[accounts] could not choose the next account: {e}");
    }
    // With an error the same account opens again, so Midnight works again and the deletion can be repeated. Either way
    // the session the UI had is gone: it starts again from its front screen. The account that opens next may be one
    // still finishing in the background: it is taken back as it is.
    open_chosen(state, &mut profile, open).await;
    Ok(DeleteOutcome::Switched { error })
}

/// Another installation of the profile signed this one out (`AppEvent::SignedOut`, [`crate::app::App::signed_out`]):
/// the open account is removed from this computer as "Eliminar perfil" does, without its password and without a
/// farewell (the others took it off their lists already), and the next account opens with the profile list in front,
/// or the welcome screen if none is left. Refused (`invalidInput`) unless the open account's core heard it is signed
/// out: no script in the window can delete a profile through here. A payment in flight does not hold it: what is on the
/// chain comes back with the 24 words.
#[tauri::command]
pub async fn leave_signed_out(handle: tauri::AppHandle, state: State<'_>) -> Reply<DeleteOutcome> {
    leave_with(&state, &opener(&handle)).await
}

/// [`leave_signed_out`], opening the next account with `open`.
async fn leave_with(state: &AppState, open: Opener<'_>) -> Reply<DeleteOutcome> {
    // Held for writing: an unlock under way ends first, and nothing else starts until the next account is open.
    let mut profile = state.profile.write().await;
    if !profile.app.as_ref().is_ok_and(|core| core.signed_out()) {
        return Err(AppError::Core(CoreError::InvalidInput));
    }
    let accounts = profile.accounts()?.clone();
    let id = accounts.current().clone();
    let deletion = accounts.prepare_delete(&id, profile.profile_lock.is_some()).map_err(delete_error)?;
    if let Ok(core) = &profile.app {
        core.lock().await?;
    }
    let error = if close_profile(&profile).await {
        remove_account(&accounts, deletion).await.err()
    } else {
        Some(AppError::Core(CoreError::Storage))
    };
    if error.is_none()
        && let Err(e) = accounts.choose_after_delete()
    {
        log::warn!("[accounts] could not choose the next account: {e}");
    }
    if error.is_none() {
        log::info!("[accounts] signed out from another installation: the profile was removed from this computer");
    }
    // With an error the same account opens again: its next unlock hears it is signed out and tries once more.
    open_chosen(state, &mut profile, open).await;
    Ok(DeleteOutcome::Switched { error })
}

/// The user chose to close during a wallet operation (the question after `exitDeferred`): the app exits now. The
/// sidecar saves the wallet state as it closes and the journal resumes a payment at the next unlock.
#[tauri::command]
pub async fn confirm_exit(handle: tauri::AppHandle, state: State<'_>) -> Reply<()> {
    state.confirm_exit();
    handle.exit(0);
    Ok(())
}

/// «Enviar ahora y cerrar» (the question when the window is closed with something not gone out yet): the open profile
/// locks and sends it all now, without waiting for turns ([`crate::app::App::send_now`]), and the app exits once it
/// has gone, or after [`SEND_NOW_CAP`] at most. What could not go keeps its place for the next opening.
#[tauri::command]
pub async fn send_now_and_exit(handle: tauri::AppHandle, state: State<'_>) -> Reply<()> {
    // Not asked again by the system's own dialog: closing stays as it is; the log says it.
    log::info!("[app] «Enviar ahora y cerrar» asked from the window");
    if let Ok(app) = core(&state).await {
        let locked = || {
            let _ = tauri::Emitter::emit(&handle, crate::EVENT, crate::app::AppEvent::Locked);
        };
        if tokio::time::timeout(SEND_NOW_CAP, app.send_now(locked)).await.is_err() {
            log::warn!("[app] not everything went before closing; the rest goes at the next opening");
        }
    }
    handle.exit(0);
    Ok(())
}

/// The longest «Enviar ahora y cerrar» keeps the app open: within the time a locked session keeps its keys.
const SEND_NOW_CAP: std::time::Duration = std::time::Duration::from_secs(100);

/// Whether to show the profile list first, once: the app just started with a profile to choose, or the open account
/// was just deleted.
#[tauri::command]
pub async fn take_show_accounts(state: State<'_>) -> Reply<bool> {
    Ok(state.show_accounts.swap(false, std::sync::atomic::Ordering::Relaxed))
}

/// The networks a profile can work on here, in the order "Nuevo perfil" offers them (`crate::available_networks`): the
/// others are shown but cannot be chosen. Read each time, so a local network set up meanwhile counts.
#[tauri::command]
pub async fn available_networks() -> Reply<Vec<Network>> {
    Ok(crate::available_networks())
}

/// Where Tor is, and whether the open profile's traffic goes through it (`crate::tor`). Changes also arrive as
/// `AppEvent::Tor`; this is for a screen that opens later.
#[tauri::command]
pub async fn tor_status(state: State<'_>, tor: tauri::State<'_, Arc<crate::tor::Tor>>) -> Reply<crate::tor::TorView> {
    Ok(state.tor_view(&tor).await)
}

/// The user's choice ("Conectar sin Tor esta vez", after confirming its warning): the open profile connects without Tor
/// until Tor is ready, then through Tor again by itself (`crate::app::App::connect_without_tor_this_time`). Only this
/// profile, in memory only. `false` if Tor is ready meanwhile (nothing changes). The new state arrives as
/// `AppEvent::Tor`.
///
/// Asked every time once more with the system's own dialog, outside the webview, saying that every
/// address of the profile gets linked for good (`crate::native_confirm`); a script in the window cannot take this
/// choice by itself. A profile in maximum privacy never goes without Tor (`NeverWithoutTor`); before unlocking its
/// mode is not known, and the two confirmations are all there is.
#[tauri::command]
pub async fn connect_without_tor(window: tauri::WebviewWindow, state: State<'_>, lang: String) -> Reply<bool> {
    let app = core(&state).await?;
    if let Ok(session) = app.session().await
        && session.privacy_mode()? == crate::mail::privacy::PrivacyMode::Maximum
    {
        return Err(AppError::Core(CoreError::NeverWithoutTor));
    }
    confirm_natively(&window, crate::native_confirm::Question::without_tor(Lang::from_code(&lang))).await?;
    Ok(app.connect_without_tor_this_time())
}

/// The Tor bridges saved for the whole app, as they are used here (`crate::tor::bridges`).
#[tauri::command]
pub async fn get_tor_bridges(tor: tauri::State<'_, Arc<crate::tor::Tor>>) -> Reply<crate::tor::bridges::BridgesView> {
    Ok(tor.bridges_view())
}

/// Saves the bridge lines pasted in Settings (all or nothing: the view says which lines are not bridges) and applies
/// them to Tor (`crate::tor::Tor::set_bridges`).
#[tauri::command]
pub async fn set_tor_bridges(
    tor: tauri::State<'_, Arc<crate::tor::Tor>>,
    text: String,
) -> Reply<crate::tor::bridges::BridgesView> {
    if text.len() > crate::tor::bridges::MAX_BRIDGES * (crate::tor::bridges::MAX_LINE + 1) + 4096 {
        return Err(AppError::Core(CoreError::InvalidInput));
    }
    tor.set_bridges(&text).map_err(|error| {
        log::warn!("[tor] could not save the bridges: {error}");
        AppError::Core(CoreError::Storage)
    })
}

/// The user's «Reintentar ahora» while Tor could not connect: the next attempt starts now and the waits start again
/// from the first (`crate::tor::Tor::retry_now`). `false` if Tor is not failed (nothing changes). The new state
/// arrives as `AppEvent::Tor`.
#[tauri::command]
pub async fn tor_retry(tor: tauri::State<'_, Arc<crate::tor::Tor>>) -> Reply<bool> {
    Ok(tor.retry_now())
}

// ---------- The window's own bar ----------
// On Windows the window has no title bar of the system's: the page draws it (`WindowBar.tsx`). These five are all it can
// do to the window; none of Tauri's own window commands is granted to the page (capabilities/default.json).
//
// Not `async`: they run on the main thread, which owns the window. A drag has to start while the button is still down.

/// A window command that failed: only logged, the bar has nothing to tell.
fn window_done(what: &str, done: tauri::Result<()>) {
    if let Err(e) = done {
        log::warn!("[window] could not {what}: {e}");
    }
}

#[tauri::command]
pub fn minimize_window(window: tauri::WebviewWindow) {
    window_done("minimize", window.minimize());
}

/// Maximizes the window, or restores it.
#[tauri::command]
pub fn toggle_maximize_window(window: tauri::WebviewWindow) {
    window_done(
        "maximize or restore",
        window.is_maximized().and_then(|maximized| if maximized { window.unmaximize() } else { window.maximize() }),
    );
}

/// The same as the system's own close button: through `CloseRequested` (`lib.rs`), so a wallet operation still delays
/// the exit and the UI still asks about what has not gone out yet.
#[tauri::command]
pub fn close_window(window: tauri::WebviewWindow) {
    window_done("close", window.close());
}

/// The window follows the mouse until the button is released, moved by the system itself (it snaps to the screen's
/// edges, and a maximized one is restored).
#[tauri::command]
pub fn drag_window(window: tauri::WebviewWindow) {
    window_done("start dragging", window.start_dragging());
}

#[tauri::command]
pub fn window_maximized(window: tauri::WebviewWindow) -> bool {
    window.is_maximized().unwrap_or(false)
}

/// Names of all commands (the same ones `build.rs` declares for capabilities).
#[cfg(test)]
pub const COMMANDS: &[&str] = &[
    "sidecar_status",
    "sidecar_ping",
    "server_ping",
    "app_status",
    "draft_seed",
    "create_seed",
    "discard_seed_draft",
    "unlock",
    "lock",
    "restore_seed",
    "restore_draft",
    "check_new_password",
    "passkey_available",
    "passkey_create",
    "passkey_read",
    "passkey_cancel",
    "recover",
    "reveal_seed",
    "change_password",
    "get_plan",
    "get_price",
    "get_free_plan",
    "pay_fiat",
    "pay_shielded",
    "wallet_info",
    "faucet",
    "list_addresses",
    "check_name",
    "create_mailbox",
    "create_alias",
    "provide_name",
    "abandon_address",
    "list_messages",
    "get_message",
    "set_flags",
    "set_flags_many",
    "send_mail",
    "get_thread",
    "retry_sent",
    "list_sent",
    "get_sent",
    "delete_sent",
    "count_sent",
    "get_privacy_mode",
    "set_privacy_mode",
    "get_cover_writes",
    "set_cover_writes",
    "get_copies",
    "dismiss_copy_reminder",
    "copy_size",
    "export_copy",
    "import_copy",
    "get_server_copy",
    "upload_copy",
    "forget_copy_upload",
    "download_copy",
    "delete_server_copy",
    "cancel_copy",
    "get_devices",
    "set_device_name",
    "forget_device",
    "forget_other_devices",
    "start_pairing",
    "confirm_pairing",
    "cancel_pairing",
    "upload_all",
    "upload_status",
    "profile_restored",
    "sync_now",
    "retry_stale",
    "resume_paused_slot",
    "abandon_slot",
    "forget_pending_bono",
    "list_pending_slots",
    "list_queue_failures",
    "mail_detoured",
    "dismiss_queue_failures",
    "list_lost_addresses",
    "dismiss_lost_addresses",
    "list_key_alarms",
    "dismiss_key_alarms",
    "resume_now",
    "inspect_link",
    "open_link",
    "set_taskbar_badge",
    "play_chime",
    "copy_secret",
    "cancel_clipboard_wipe",
    "get_capture_protection",
    "set_capture_protection",
    "list_accounts",
    "switch_account",
    "new_account",
    "set_account_name",
    "delete_account",
    "leave_signed_out",
    "take_show_accounts",
    "available_networks",
    "confirm_exit",
    "send_now_and_exit",
    "tor_status",
    "connect_without_tor",
    "tor_retry",
    "get_tor_bridges",
    "set_tor_bridges",
    "minimize_window",
    "toggle_maximize_window",
    "close_window",
    "drag_window",
    "window_maximized",
];

#[cfg(test)]
mod tests {
    use super::*;

    /// `build.rs` and the capability declare exactly the commands in [`COMMANDS`].
    #[test]
    fn build_script_and_capability_list_every_command() {
        let build = include_str!("../build.rs");
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
        let allowed: Vec<&str> = capability["permissions"].as_array().unwrap().iter().filter_map(|p| p.as_str()).collect();
        for command in COMMANDS {
            assert!(build.contains(&format!("\"{command}\"")), "build.rs lacks {command}");
            assert!(allowed.contains(&format!("allow-{}", command.replace('_', "-")).as_str()), "capability lacks {command}");
        }
        // Nothing but the commands and listening to core events.
        let extra: Vec<&&str> = allowed.iter().filter(|p| !p.starts_with("allow-")).collect();
        assert_eq!(extra, [&"core:event:allow-listen", &"core:event:allow-unlisten"]);
        assert_eq!(allowed.len(), COMMANDS.len() + 2);
    }

    /// `lib.rs` registers every command in [`COMMANDS`] with `generate_handler!`.
    #[test]
    fn every_command_is_registered() {
        let lib = include_str!("lib.rs");
        for command in COMMANDS {
            assert!(lib.contains(&format!("commands::{command},")), "generate_handler! lacks {command}");
        }
    }

    /// A weak password is refused with its reason, and the error carries nothing of the password or the name.
    #[tokio::test]
    async fn a_new_password_is_judged_with_its_reason() {
        let check = |text: &str, name: Option<&str>| {
            let (password, name) = (crate::app::tests::secret(text), name.map(String::from));
            async move { judge_password(&password, name).await }
        };
        assert_eq!(check("", None).await.unwrap_err(), AppError::Core(CoreError::EmptyPassword));
        for (weak, name, reason) in
            [("aaaaaaaaaaaa", None, "repeats"), ("barcelona2024", None, "similar"), ("Zurriaga77", Some("Zurriaga"), "name")]
        {
            let error = check(weak, name).await.unwrap_err();
            assert_eq!(
                serde_json::to_value(error).unwrap(),
                serde_json::json!({ "code": "weakPassword", "reason": reason }),
                "{weak}"
            );
        }
        check("cuatro palabras sin orden", None).await.unwrap();
    }

    #[test]
    fn a_passkey_needs_a_name() {
        assert_eq!(required_name("  Ana \n").unwrap(), "Ana");
        for none in ["", "   ", "\t\n", "\u{200b}", &"a".repeat(500)] {
            assert_eq!(required_name(none).unwrap_err(), AppError::Core(CoreError::InvalidInput), "{none:?}");
        }
    }

    /// Every command that takes a new password judges it before using it; unlocking does not.
    #[test]
    fn every_new_password_is_judged() {
        let source = include_str!("commands.rs");
        let body = |command: &str| {
            let start = source.find(&format!("pub async fn {command}(")).unwrap();
            &source[start..start + source[start..].find("\n}\n").unwrap()]
        };
        for command in ["create_seed", "restore_seed", "restore_draft", "change_password"] {
            let body = body(command);
            let judged = body.find("new_password(&").unwrap_or_else(|| panic!("{command}"));
            let used = body.find(&format!("?.{command}(")).unwrap_or_else(|| panic!("{command}"));
            assert!(judged < used, "{command}");
        }
        assert!(!body("unlock").contains("new_password("));
    }

    #[test]
    fn rpc_codes_out_of_range_do_not_wrap() {
        let e = CommandError::from(RpcError::Remote { code: i64::MAX, message: String::new(), data: None });
        assert_eq!(e, CommandError::MidnightError { rpc_code: i32::MIN });
    }

    /// The profiles of a test, opened as the app opens them ([`Opener`]): account folders under one root, each with its
    /// own core on a dev sidecar and its folder locked. What each core sends to the UI is kept, per folder.
    struct Bench {
        root: tempfile::TempDir,
        heard: std::sync::Mutex<Vec<(PathBuf, Heard)>>,
    }

    /// What a core sent to the UI.
    type Heard = Arc<std::sync::Mutex<Vec<crate::app::AppEvent>>>;

    const PASSWORD: &str = "uno";

    impl Bench {
        fn new() -> Self {
            Self { root: crate::app::tests::private_tempdir(), heard: Default::default() }
        }

        fn open(&self, root: Option<PathBuf>) -> (Profile, bool) {
            let accounts = Accounts::at_startup(root.expect("a profile folder"));
            let dir = accounts.current_dir();
            let profile_lock = ProfileLock::acquire(&dir).unwrap();
            let (app, sidecar, heard) =
                crate::app::tests::app_on_sidecar(&dir, crate::supervisor::SidecarConfig::dev());
            self.heard.lock().unwrap().push((dir, heard));
            let app = Ok(Arc::new(app));
            (Profile { sidecar, app, accounts: Some(accounts), network: None, profile_lock: Some(profile_lock) }, false)
        }

        fn opener(&self) -> impl Fn(Option<PathBuf>) -> (Profile, bool) + Sync + '_ {
            move |root| self.open(root)
        }

        fn dir(&self, id: &AccountId) -> PathBuf {
            Accounts::at_startup(self.root.path().to_path_buf()).dir(id)
        }

        /// Account 1 with a seed, open and unlocked.
        async fn first(&self) -> AppState {
            let (profile, _) = self.open(Some(self.root.path().to_path_buf()));
            profile.app().unwrap().create_seed_now(crate::app::tests::secret(PASSWORD)).await.unwrap();
            AppState::new(profile, false)
        }

        /// Another account with a seed (written by a core closed again), not open.
        async fn another(&self) -> AccountId {
            let id = Accounts::at_startup(self.root.path().to_path_buf()).create(Network::Undeployed).unwrap();
            let (app, _) = crate::app::tests::make_app(&self.dir(&id));
            app.create_seed_now(crate::app::tests::secret(PASSWORD)).await.unwrap();
            app.shutdown().await;
            id
        }

        /// How many events the cores opened on account `id`'s folder have sent to the UI.
        fn heard(&self, id: &AccountId) -> usize {
            let dir = self.dir(id);
            self.heard.lock().unwrap().iter().filter(|(d, _)| *d == dir).map(|(_, e)| e.lock().unwrap().len()).sum()
        }

        /// "Cambiar de perfil" to account `id`, as `switch_account` does.
        async fn switch(&self, state: &AppState, id: &AccountId) {
            let mut profile = hold_locked(state).await.unwrap();
            profile.accounts().unwrap().choose(id).unwrap();
            move_to_chosen(state, &mut profile, &self.opener()).await;
        }
    }

    /// Signed out by another installation: the open profile is removed without its password and the next one opens with
    /// the list in front, as if it had never been here. Without having heard it, nothing is removed.
    #[tokio::test(flavor = "multi_thread")]
    async fn signed_out_from_another_installation_the_open_profile_leaves_without_a_trace() {
        let bench = Bench::new();
        let state = bench.first().await;
        let other = bench.another().await;
        let refused = leave_with(&state, &bench.opener()).await;
        assert_eq!(refused.unwrap_err(), AppError::Core(CoreError::InvalidInput));
        assert!(bench.dir(&AccountId::Main).join(keys::SEED_FILE_NAME).exists(), "nothing removed");
        open_core(&state).await.mark_signed_out();
        assert_eq!(leave_with(&state, &bench.opener()).await.unwrap(), DeleteOutcome::Switched { error: None });
        assert_eq!(open_account(&state).await, other);
        assert!(!bench.dir(&AccountId::Main).join(keys::SEED_FILE_NAME).exists());
        let listed = state.profile().await.accounts().unwrap().list().unwrap();
        assert_eq!(listed.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), [other.as_str()]);
        assert!(listed.iter().all(|a| !a.recent || a.id == other.as_str()), "not even as the last one used");
        state.shutdown().await;
    }

    /// "Eliminar perfil" of the open profile goes at the first try, with the pace of the cover traffic running, as
    /// always in the app: its own lock is no operation in flight. With one, it is refused and the profile stays open and
    /// unlocked.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_open_profile_is_deleted_at_the_first_try_unless_something_is_running() {
        let bench = Bench::new();
        let state = bench.first().await;
        let other = bench.another().await;
        let main = AccountId::Main.as_str();
        let opener = bench.opener();
        let delete = || delete_with(&state, main, crate::app::tests::secret(PASSWORD), &opener);
        let session = open_core(&state).await.session().await.unwrap();
        let op = crate::app::tests::in_flight(&session, "send_mail");
        assert_eq!(delete().await.unwrap_err(), AppError::Core(CoreError::SessionBusy));
        assert!(open_core(&state).await.status().await.unlocked);
        drop(op);
        drop(session);
        let started = std::time::Instant::now();
        assert_eq!(delete().await.unwrap(), DeleteOutcome::Switched { error: None });
        println!("deleted in {} ms", started.elapsed().as_millis());
        assert_eq!(open_account(&state).await, other);
        assert!(!bench.dir(&AccountId::Main).join(keys::SEED_FILE_NAME).exists());
        state.shutdown().await;
    }

    async fn open_core(state: &AppState) -> Arc<App> {
        core(state).await.unwrap()
    }

    async fn open_account(state: &AppState) -> AccountId {
        state.profile().await.accounts().unwrap().current().clone()
    }

    async fn until(done: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("in time");
    }

    /// Switching profiles while the locked one is still paying (real sidecar) opens the other one at once, without
    /// waiting: the first one finishes its payment in the background with its own core, says nothing to the UI, cannot
    /// be deleted meanwhile, keeps the exit asking, and then closes as always (keys gone, folder released).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_switch_during_a_payment_opens_the_other_profile_at_once_and_the_first_closes_after_it() {
        let bench = Bench::new();
        let state = bench.first().await;
        let other = bench.another().await;
        let first = AccountId::Main;
        let core_a = open_core(&state).await;
        let (end, keys_gone) = crate::app::tests::payment_in_flight(&core_a).await;
        core_a.lock().await.unwrap();
        let heard = bench.heard(&first);
        let started = std::time::Instant::now();
        bench.switch(&state, &other).await;
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(open_account(&state).await, other);
        assert!(state.parked.holds(&first));
        assert_eq!(state.busy_kind(), Some(BusyKind::Payment), "the exit still asks");
        // The other profile works meanwhile.
        open_core(&state).await.unlock(crate::app::tests::secret(PASSWORD)).await.unwrap();
        assert!(open_core(&state).await.status().await.unlocked);
        let deleting = delete_with(&state, first.as_str(), crate::app::tests::secret(PASSWORD), &bench.opener()).await;
        assert_eq!(deleting.unwrap_err(), AppError::Core(CoreError::SessionBusy));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(state.parked.holds(&first), "the payment is not cut off");
        drop((end, core_a));
        until(|| !state.parked.holds(&first)).await;
        assert!(keys_gone(), "the first profile's keys are gone");
        assert!(ProfileLock::acquire(&bench.dir(&first)).is_ok(), "its folder is released");
        assert_eq!(bench.heard(&first), heard, "nothing of it reached the UI after the lock");
        assert_eq!(state.busy_kind(), None);
        state.shutdown().await;
    }

    /// Going back to a profile still finishing its payment in the background takes it back as it is, and unlocking it
    /// brings back the same session with the payment still running, which then stays open.
    #[tokio::test(flavor = "multi_thread")]
    async fn going_back_to_a_profile_still_finishing_takes_it_back_and_unlocking_revives_it() {
        let bench = Bench::new();
        let state = bench.first().await;
        let other = bench.another().await;
        let first = AccountId::Main;
        let core_a = open_core(&state).await;
        let session = core_a.session().await.unwrap();
        let (end, _) = crate::app::tests::payment_in_flight(&core_a).await;
        core_a.lock().await.unwrap();
        bench.switch(&state, &other).await;
        bench.switch(&state, &first).await;
        assert_eq!(open_account(&state).await, first);
        assert!(Arc::ptr_eq(&open_core(&state).await, &core_a), "the same core, taken back");
        assert!(!state.parked.holds(&first));
        assert!(!state.parked.holds(&other), "the other one had nothing running: closed");
        assert!(ProfileLock::acquire(&bench.dir(&other)).is_ok());
        core_a.unlock(crate::app::tests::secret(PASSWORD)).await.unwrap();
        assert!(Arc::ptr_eq(&core_a.session().await.unwrap(), &session), "the same session comes back");
        assert_eq!(state.busy_kind(), Some(BusyKind::Payment));
        drop(end);
        until(|| state.busy_kind().is_none()).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(core_a.status().await.unlocked, "it stays open");
        drop(session);
        state.shutdown().await;
    }

    /// Exit while a profile finishes in the background asks (`busy_kind`), and closing anyway closes it too, without
    /// waiting for its payment.
    #[tokio::test(flavor = "multi_thread")]
    async fn exit_asks_while_a_profile_finishes_in_the_background_and_closing_anyway_closes_it() {
        let bench = Bench::new();
        let state = bench.first().await;
        let other = bench.another().await;
        let core_a = open_core(&state).await;
        let (end, keys_gone) = crate::app::tests::payment_in_flight(&core_a).await;
        core_a.lock().await.unwrap();
        bench.switch(&state, &other).await;
        drop(core_a);
        assert_eq!(state.busy_kind(), Some(BusyKind::Payment));
        state.confirm_exit();
        assert_eq!(state.busy_kind(), None);
        let exit = tokio::time::timeout(Duration::from_secs(30), state.shutdown()).await;
        exit.expect("exit does not wait for the payment");
        assert!(!state.parked.holds(&AccountId::Main));
        assert!(ProfileLock::acquire(&bench.dir(&AccountId::Main)).is_ok(), "its folder is released");
        drop(end);
        until(&keys_gone).await;
    }

    /// While a switch opens the next profile, the one it leaves is already in the background: an exit then still finds
    /// its payment and asks.
    #[tokio::test(flavor = "multi_thread")]
    async fn exit_still_finds_the_payment_while_a_switch_opens_the_next_profile() {
        let bench = Bench::new();
        let state = bench.first().await;
        let other = bench.another().await;
        let core_a = open_core(&state).await;
        let (end, _) = crate::app::tests::payment_in_flight(&core_a).await;
        core_a.lock().await.unwrap();
        drop(core_a);
        let seen = std::sync::Mutex::new(None);
        let open = |root| {
            *seen.lock().unwrap() = Some(state.busy_kind());
            bench.open(root)
        };
        let mut profile = hold_locked(&state).await.unwrap();
        profile.accounts().unwrap().choose(&other).unwrap();
        move_to_chosen(&state, &mut profile, &open).await;
        drop(profile);
        assert_eq!(*seen.lock().unwrap(), Some(Some(BusyKind::Payment)), "asked while the next one opens");
        drop(end);
        until(|| !state.parked.holds(&AccountId::Main)).await;
        state.shutdown().await;
    }

    /// An exit that starts while a switch is opening the next profile waits for it, and then also closes the profile
    /// that switch left in the background (its folder released, without waiting for its payment).
    #[tokio::test(flavor = "multi_thread")]
    async fn an_exit_during_a_switch_also_closes_the_profile_it_leaves_in_the_background() {
        let bench = Bench::new();
        let state = Arc::new(bench.first().await);
        let other = bench.another().await;
        let core_a = open_core(&state).await;
        let (end, keys_gone) = crate::app::tests::payment_in_flight(&core_a).await;
        core_a.lock().await.unwrap();
        drop(core_a);
        // Held as a switch holds it.
        let mut profile = state.profile.write().await;
        profile.accounts().unwrap().choose(&other).unwrap();
        state.confirm_exit();
        let exiting = tokio::spawn({
            let state = Arc::clone(&state);
            async move { state.shutdown().await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!exiting.is_finished(), "the exit waits for the profile being opened");
        move_to_chosen(&state, &mut profile, &bench.opener()).await;
        drop(profile);
        tokio::time::timeout(Duration::from_secs(30), exiting).await.expect("in time").unwrap();
        assert!(!state.parked.holds(&AccountId::Main), "closed by the exit");
        assert!(ProfileLock::acquire(&bench.dir(&AccountId::Main)).is_ok(), "its folder is released");
        drop(end);
        until(&keys_gone).await;
    }

    /// Two profiles can finish in the background at once, each closing when its own payment ends.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_profiles_can_finish_in_the_background_at_once() {
        let bench = Bench::new();
        let state = bench.first().await;
        let (second, third) = (bench.another().await, bench.another().await);
        let first = AccountId::Main;
        let core_a = open_core(&state).await;
        let (end_a, _) = crate::app::tests::payment_in_flight(&core_a).await;
        core_a.lock().await.unwrap();
        bench.switch(&state, &second).await;
        let core_b = open_core(&state).await;
        core_b.unlock(crate::app::tests::secret(PASSWORD)).await.unwrap();
        let (end_b, _) = crate::app::tests::payment_in_flight(&core_b).await;
        core_b.lock().await.unwrap();
        bench.switch(&state, &third).await;
        drop((core_a, core_b));
        assert_eq!(open_account(&state).await, third);
        assert!(state.parked.holds(&first) && state.parked.holds(&second));
        drop(end_a);
        until(|| !state.parked.holds(&first)).await;
        assert!(state.parked.holds(&second), "the other one goes on");
        assert_eq!(state.busy_kind(), Some(BusyKind::Payment));
        drop(end_b);
        until(|| !state.parked.holds(&second)).await;
        assert_eq!(state.busy_kind(), None);
        state.shutdown().await;
    }

    /// Closing the window looks for what has not gone out every time, not once per run: after an unlock, after «No
    /// cerrar», after a close that found nothing. Only the close right after a look that found nothing goes through
    /// unasked, and after «Cerrar sin enviar» every one does.
    #[tokio::test(flavor = "multi_thread")]
    async fn closing_the_window_looks_every_time_unless_just_looked_or_confirmed() {
        let bench = Bench::new();
        let state = bench.first().await;
        assert!(!state.take_close_pass(), "the first close looks");
        assert!(!state.take_close_pass(), "and so does the next one");
        assert!(!state.unsent_pending().await, "nothing waiting");
        state.let_close();
        assert!(state.take_close_pass(), "the close right after the look goes through");
        assert!(!state.take_close_pass(), "once only");
        state.confirm_exit();
        assert!(state.take_close_pass() && state.take_close_pass(), "after «Cerrar sin enviar», always");
        state.shutdown().await;
    }
}
