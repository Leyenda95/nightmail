//! NightMail core.

mod accounts;
mod app;
// Outside Windows only `decide` is used (by the rendering tests).
#[cfg_attr(not(windows), allow(dead_code))]
mod badge;
mod blockfrost;
mod boxes;
// Outside Windows only the WAV tests use it.
#[cfg_attr(not(windows), allow(dead_code))]
mod chime;
// Outside Windows only the tests use it (the UI copies the recovery phrase and wipes it there).
#[cfg_attr(not(windows), allow(dead_code))]
mod clipboard_wipe;
mod commands;
mod crypto;
mod deadlines;
// The post-quantum mailbox envelope: the only one the app seals and opens.
mod envelope;
// Some helpers are only used by tests.
#[allow(dead_code)]
mod fsutil;
#[cfg(windows)]
mod glass;
mod hardening;
mod instance;
mod keys;
mod link;
mod lock_watch;
mod mail;
#[cfg(windows)]
mod minimized;
mod native_confirm;
mod native_file;
mod nav_guard;
mod network;
// `faucet` and a few read paths are not wired to the UI yet.
#[allow(dead_code)]
mod orchestrator;
mod pack;
mod parcel;
mod passkey;
mod pow;
mod prover_guard;
mod protocol;
mod recovery;
mod redact;
mod rpc;
mod sds;
mod stamp;
// Part of the store API is only used by tests.
#[allow(dead_code)]
mod store;
mod supervisor;
// Some of its parts are only used by tests.
#[allow(dead_code)]
mod tor;
mod transport;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use accounts::Accounts;
use app::{App, AppEvent, CoreError};
use commands::{AppState, Profile};
use instance::ProfileLock;
use orchestrator::BusyKind;
use protocol::{InitializeParams, Network};
use supervisor::{SidecarConfig, SidecarNet, SidecarSupervisor};
use tor::Tor;
use tauri::{AppHandle, Emitter, Manager, RunEvent, WindowEvent};

/// Name of the single core-to-UI event (payload: `AppEvent`).
pub(crate) const EVENT: &str = "nightmail";
/// How often to check whether the payment delaying shutdown has finished.
const EXIT_POLL: Duration = Duration::from_secs(1);
/// How long startup keeps trying to take an account that is in use (the previous run of the app may still be
/// finishing).
const LOCK_WAIT: Duration = Duration::from_secs(3);

/// Debug builds (devnet): profile, configuration and deployment come from the environment and the repository.
#[cfg(debug_assertions)]
mod dev {
    use std::path::PathBuf;

    use crate::protocol::Network;

    /// Profile directory: `NIGHTMAIL_PROFILE_DIR` (relative paths are made absolute; handy for testing restore on a
    /// clean profile) or the app data directory.
    pub fn profile_dir(app: &tauri::App) -> Option<PathBuf> {
        use tauri::Manager;
        match std::env::var_os("NIGHTMAIL_PROFILE_DIR") {
            Some(dir) => std::path::absolute(PathBuf::from(dir)).ok(),
            None => app.path().app_data_dir().ok(),
        }
    }

    /// The network's deployment `contracts.json`: `NIGHTMAIL_CONTRACTS_FILE`, or the repository one
    /// (`.data/operator/<network>/contracts.json`). Only networks with `dev_overrides` read it (`app::config`).
    pub fn deployment_file(network: Network) -> Option<String> {
        let path = deployment_path(network, std::env::var_os("NIGHTMAIL_CONTRACTS_FILE").map(PathBuf::from))?;
        std::fs::read_to_string(path).ok()
    }

    /// Where `deployment_file` reads: `chosen` (`NIGHTMAIL_CONTRACTS_FILE`) or the repository one; nothing for a
    /// network without `dev_overrides`.
    fn deployment_path(network: Network, chosen: Option<PathBuf>) -> Option<PathBuf> {
        if !network.spec().dev_overrides {
            return None;
        }
        Some(chosen.unwrap_or_else(|| {
            let operator = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.data/operator");
            operator.join(network.id()).join("contracts.json")
        }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_the_local_network_reads_a_deployment_file() {
            let chosen = PathBuf::from("/x/contracts.json");
            assert_eq!(deployment_path(Network::Undeployed, Some(chosen.clone())), Some(chosen.clone()));
            let repo = deployment_path(Network::Undeployed, None).unwrap();
            assert!(repo.ends_with(".data/operator/undeployed/contracts.json"), "{}", repo.display());
            assert_eq!(deployment_path(Network::Preprod, Some(chosen)), None, "not even NIGHTMAIL_CONTRACTS_FILE");
            assert_eq!(deployment_path(Network::Preprod, None), None);
            assert_eq!(deployment_file(Network::Preprod), None);
        }
    }
}

/// The profile folder that holds the accounts (`accounts`): the system's data folder for the app, or in debug builds
/// the one `NIGHTMAIL_PROFILE_DIR` names (`dev::profile_dir`).
#[cfg(debug_assertions)]
fn profile_root(app: &tauri::App) -> Option<PathBuf> {
    dev::profile_dir(app)
}

/// Release builds read nothing from the environment: always the system's data folder for the app.
#[cfg(not(debug_assertions))]
fn profile_root(app: &tauri::App) -> Option<PathBuf> {
    app.path().app_data_dir().ok()
}

/// What changes a network's values here: in debug builds the environment and the local deployment's `contracts.json`
/// (only for networks with `dev_overrides`, see `app::config`); in release builds nothing at all, so each network uses
/// exactly its record (`crate::network`) and no variable of the user's environment can redirect the app.
#[cfg(debug_assertions)]
fn overrides() -> Overrides {
    (|name| std::env::var(name).ok(), dev::deployment_file)
}

#[cfg(not(debug_assertions))]
fn overrides() -> Overrides {
    (|_| None, |_| None)
}

/// A variable's value by name, and a network's deployment file (see [`overrides`]).
type Overrides = (fn(&str) -> Option<String>, fn(Network) -> Option<String>);

/// The app on the open account, working on `network`, with its folder locked (see `instance`), or the error every
/// command will return: `profileInUse` when another live instance holds the account, `badConfig` when settings are
/// missing. `lock_wait`: how long to keep trying while the account is in use.
fn build_app(
    handle: &AppHandle,
    network: Network,
    sidecar: Arc<SidecarSupervisor>,
    accounts: Option<&Accounts>,
    lock_wait: Duration,
) -> Result<(Arc<App>, ProfileLock), CoreError> {
    use app::EventSink;
    use transport::{Transport, TransportConfig};
    let profile = accounts.ok_or(CoreError::BadConfig)?.current_dir();
    // Lock first: while another instance owns the profile, none of its files may be touched.
    let lock = ProfileLock::acquire_waiting(&profile, lock_wait).map_err(|e| {
        log::error!("[app] could not take the profile: {e:?}");
        e.core_error()
    })?;
    let circuits = profile_circuits(&profile);
    let (env, deployment) = overrides();
    let config = app::AppConfig::new(network, profile, env, deployment(network).as_deref()).map_err(|e| {
        log::error!("[app] incomplete configuration for {}: {e:?}", network.id());
        CoreError::BadConfig
    })?;
    // Through the app's Tor (started in `setup` before any profile opens), with this profile's own circuits.
    let tor = Arc::clone(&*handle.state::<Arc<Tor>>());
    let transport = Transport::tor(tor, &circuits, TransportConfig::TOR);
    let transport = Arc::new(transport.map_err(|_| CoreError::BadConfig)?);
    let handle = handle.clone();
    let sink: EventSink = Arc::new(move |event| {
        let _ = handle.emit(EVENT, event);
    });
    Ok((Arc::new(App::new(config, sidecar, transport, sink)), lock))
}

/// Tells the UI why the app does not close yet, so it asks (`ExitDialog.tsx`), and brings the window to the front: closed
/// from the taskbar it may be minimized or behind others, and the question would be asked where nobody sees it.
fn ask_in_window(handle: &AppHandle, busy: BusyKind) {
    let _ = handle.emit(EVENT, AppEvent::ExitDeferred { busy });
    for window in handle.webview_windows().values() {
        if window.is_minimized().unwrap_or(false) {
            let _ = window.unminimize();
        }
        let _ = window.set_focus();
    }
}

/// Shutdown waits while a wallet operation is in flight (`busy` says which kind): the UI is notified, asks whether to
/// close now anyway (`commands::confirm_exit`), and otherwise the app exits once it finishes.
fn exit_when_idle(handle: &AppHandle, busy: BusyKind, finish: impl FnOnce() + Send + 'static) {
    ask_in_window(handle, busy);
    let handle = handle.clone();
    tauri::async_runtime::spawn(async move {
        // Any profile: the open one or one finishing in the background. Whatever the user chose meanwhile, as before:
        // "close anyway" (`commands::confirm_exit`) exits by itself, and this keeps waiting for the wallet meanwhile.
        while handle.state::<AppState>().wallet_busy().is_some() {
            tokio::time::sleep(EXIT_POLL).await;
        }
        finish();
    });
}

/// The window is closed: if something has not gone out yet (mail waiting for its turn, copies of «Enviados», what the
/// other installations are to be told: `App::unsent_pending`), the UI asks (`exitDeferred` with `sending`): send it
/// now and close (`commands::send_now_and_exit`), close without sending (`commands::confirm_exit`: it keeps its place
/// and goes at the next opening) or stay. Nothing: the window closes.
async fn ask_before_exit(handle: &AppHandle, window: &tauri::Window) {
    let state = handle.state::<AppState>();
    if state.unsent_pending().await {
        ask_in_window(handle, BusyKind::Sending);
    } else {
        state.let_close();
        let _ = window.close();
    }
}

/// What keeps a wallet busy in any profile, unless the user already chose to close anyway (`AppState::busy_kind`).
fn busy_kind(handle: &AppHandle) -> Option<BusyKind> {
    handle.state::<AppState>().busy_kind()
}

/// The network the open account works on, as saved with it (`accounts::read_network`: missing, the local network for
/// an account with a seed, the first-run one for an empty one). Without a profile folder (the system gave no data
/// folder): the first-run network. `None`: the saved network cannot be read.
fn profile_network(accounts: Option<&Accounts>) -> Option<Network> {
    match accounts {
        Some(accounts) => accounts.network(accounts.current()),
        None => Some(network::FIRST_RUN),
    }
}

/// The networks a profile can open on with this build on this machine, in [`Network::ALL`] order: those whose
/// configuration is complete here, the same check `build_app` makes. The local network only where its deployment is
/// (`dev::deployment_file`): on a PC without it a profile on that network gets `badConfig`. The one answer for both
/// the first-run network ([`opening_network`]) and the network chooser (`commands::available_networks`).
pub(crate) fn available_networks() -> Vec<Network> {
    // Release builds read nothing from the environment or the repository: only what each network's record says.
    let (env, deployment) = overrides();
    configurable_networks(env, deployment)
}

/// [`available_networks`] with the environment and the deployment files given, so tests can choose them.
fn configurable_networks(
    env: impl Fn(&str) -> Option<String>,
    deployment: impl Fn(Network) -> Option<String>,
) -> Vec<Network> {
    let configurable =
        |network: Network| app::AppConfig::new(network, PathBuf::new(), &env, deployment(network).as_deref()).is_ok();
    Network::ALL.into_iter().filter(|&network| configurable(network)).collect()
}

/// The network the open account opens on: its own ([`profile_network`]), except for account 1 of a first run (no
/// seed, no network saved) when the first-run network cannot work here (`available`, see [`available_networks`]):
/// then the first one that can, for this opening only. Nothing is written: creating or restoring still asks the
/// network first and saves the one chosen. Any other account opens on its own network even where it cannot work
/// (its data lives there) and gets `badConfig`, as before.
fn opening_network(accounts: Option<&Accounts>, available: impl FnOnce() -> Vec<Network>) -> Option<Network> {
    let network = profile_network(accounts)?;
    let first_run = accounts.is_some_and(|a| !accounts::network_chosen(&a.current_dir()));
    if !first_run {
        return Some(network);
    }
    let available = available();
    match available.first() {
        Some(&first) if !available.contains(&network) => {
            log::info!("[app] {} is not available here: the empty profile opens on {}", network.id(), first.id());
            Some(first)
        }
        _ => Some(network),
    }
}

/// The network to open the profile on, or `profileUnreadable` when its saved network cannot be read: the UI then says
/// that this profile cannot be opened (not the "incomplete configuration" of `badConfig`), and the others still open.
fn network_or_error(network: Option<Network>) -> Result<Network, CoreError> {
    network.ok_or_else(|| {
        log::error!("[app] the profile's network cannot be read ({})", accounts::NETWORK_FILE);
        CoreError::ProfileUnreadable
    })
}

/// How a profile is named to Tor (its folder): the key of its circuits and of its choice to go without Tor, for the
/// core's HTTP and for the sidecar alike.
fn profile_circuits(profile: &std::path::Path) -> String {
    profile.display().to_string()
}

/// The profile's Midnight, prepared for its network. A network that cannot be read is never guessed: no Midnight is
/// started at all (and the app does not open), instead of one prepared for a network borrowed from elsewhere. The
/// parameters it holds then are never sent, since it never starts.
fn sidecar_for(network: Option<Network>) -> SidecarSupervisor {
    match network {
        Some(network) => {
            SidecarSupervisor::new(SidecarConfig::resolve(), InitializeParams::new(network, cfg!(debug_assertions)))
        }
        None => SidecarSupervisor::new(
            Err("the profile's network cannot be read".into()),
            InitializeParams::new(network::LEGACY, cfg!(debug_assertions)),
        ),
    }
}

/// Opens the account that `current-account` names under `root` (`None`: the system gave no data folder): the
/// accounts as they are now, a Midnight of its own (started lazily, warmed up in the background) and the app on that
/// account, on the network saved with it ([`opening_network`]), with its folder locked. At startup and each time
/// another account opens in the same window (`commands::open_chosen`). Also returns whether the profile list goes
/// first (`accounts::take_show_accounts`).
pub(crate) fn open_profile(handle: &AppHandle, root: Option<PathBuf>, lock_wait: Duration) -> (Profile, bool) {
    let accounts = root.map(Accounts::at_startup);
    let network = opening_network(accounts.as_ref(), available_networks);
    // Through the app's Tor (started in `setup` before any profile opens), as this profile: its own circuits and its
    // own choice to go without Tor, the same as its transport (`build_app`). Without Tor or a profile, the sidecar gets
    // no bridge and nothing of it leaves this machine.
    let tor = handle.try_state::<Arc<Tor>>().map(|tor| Arc::clone(&*tor));
    let sidecar = match (tor, accounts.as_ref()) {
        (Some(tor), Some(accounts)) => {
            sidecar_for(network).through_tor(SidecarNet::new(tor, profile_circuits(&accounts.current_dir())))
        }
        _ => sidecar_for(network),
    };
    let sidecar = Arc::new(sidecar);
    let show_accounts = accounts.as_ref().is_some_and(|a| accounts::take_show_accounts(a.root()));
    let built = network_or_error(network)
        .and_then(|network| build_app(handle, network, Arc::clone(&sidecar), accounts.as_ref(), lock_wait));
    let (app, profile_lock) = match built {
        Ok((core, lock)) => (Ok(core), Some(lock)),
        Err(e) => (Err(e), None),
    };
    // If another instance owns the profile, or its network cannot be read, start nothing: the UI only explains the
    // situation. Otherwise warm up in the background so the front screen does not wait for Midnight.
    if network.is_some() && app.as_ref().err() != Some(&CoreError::ProfileInUse) {
        let warm = Arc::clone(&sidecar);
        tauri::async_runtime::spawn(async move {
            let _ = warm.client().await;
        });
    }
    (Profile { sidecar, app, accounts, network, profile_lock }, show_accounts)
}

/// The log plugin: every level from Info in debug builds (what testers run), only warnings and errors in release
/// builds. No log line may carry the Blockfrost key: every line goes through [`redact::log_format`], the last line of
/// defence for the log file. Pinned by a test.
/// Files of up to [`LOG_FILE_BYTES`], the current one plus [`LOG_FILES_KEPT`] older ones (the plugin's default, 40 KB
/// and no older file, lost a day of operation lines).
fn log_plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri_plugin_log::Builder::default()
        .level(if cfg!(debug_assertions) { log::LevelFilter::Info } else { log::LevelFilter::Warn })
        .format(redact::log_format)
        .max_file_size(LOG_FILE_BYTES)
        .rotation_strategy(tauri_plugin_log::RotationStrategy::KeepSome(LOG_FILES_KEPT))
        .build()
}

/// Sends every change of Tor's state to the UI (`AppEvent::Tor`), with what concerns the profile open at that moment.
/// Ends only once Tor is stopped (the app is closing). A Tor that could not start (`Unavailable`) keeps it running: the
/// user may still choose to go without Tor, and the UI hears of it here.
fn forward_tor_states(handle: &AppHandle, tor: &Arc<Tor>) {
    let (handle, tor) = (handle.clone(), Arc::clone(tor));
    let mut states = tor.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            states.borrow_and_update();
            let view = handle.state::<AppState>().tor_view(&tor).await;
            // Not `is_final`: after `Unavailable` the user's choice still has to reach the UI.
            let stopped = view.status == tor::TorState::Stopped;
            let _ = handle.emit(EVENT, AppEvent::Tor { tor: view });
            if stopped || states.changed().await.is_err() {
                break;
            }
        }
    });
}

/// Log file size before it rotates, and how many rotated files are kept: about 25 MB at most in all.
const LOG_FILE_BYTES: u128 = 5_000_000;
const LOG_FILES_KEPT: usize = 4;

/// Environment variables the system's webview reads by itself (WebView2 on Windows, WebKitGTK on Linux): they can
/// open a remote debugging port, load another browser or another data folder. Release builds drop them before the
/// window exists, so a variable left in the user's environment cannot open the window to another program.
/// Debug builds keep them: the end-to-end tests drive the window through `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`.
const WEBVIEW_ENV_PREFIXES: &[&str] = &["WEBVIEW2_", "WEBKIT_INSPECTOR", "WEBKIT_DISABLE_SANDBOX", "COREWEBVIEW2_"];

/// Removes [`WEBVIEW_ENV_PREFIXES`] from this process's environment (release builds only).
fn drop_webview_overrides() {
    if cfg!(debug_assertions) {
        return;
    }
    let names: Vec<std::ffi::OsString> = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            WEBVIEW_ENV_PREFIXES.iter().any(|prefix| upper.starts_with(prefix))
        })
        .collect();
    for name in names {
        // SAFETY: called first thing in `run`, before Tauri, Tor or any other thread of this process exists.
        unsafe { std::env::remove_var(name) };
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Before anything holds a secret: no crash dump of this process.
    hardening::no_dumps();
    drop_webview_overrides();
    let app = tauri::Builder::default()
        // The window may only navigate within the app origin.
        .plugin(nav_guard::plugin())
        .setup(|app| {
            app.handle().plugin(log_plugin())?;
            // Tor starts with the app, for every profile, and stops with it (`RunEvent::Exit`). Before the first
            // profile opens, so the profile can find it (`handle.state::<Arc<Tor>>()`).
            let tor = match app.path().app_data_dir() {
                Ok(dir) => tauri::async_runtime::block_on(Tor::start(dir.join(tor::TOR_DIR))),
                Err(e) => Tor::unavailable(&format!("no app data folder: {e}")),
            };
            app.manage(Arc::clone(&tor));
            // Another account opens in this same window later (`commands::switch_account`), never by restarting.
            let (profile, show_accounts) = open_profile(app.handle(), profile_root(app), LOCK_WAIT);
            // On a cold start the profile list always goes first when there is a profile to choose. Only here: opening
            // another profile from the list in this window lands on its front screen.
            let show_accounts = show_accounts || profile.accounts.as_ref().is_some_and(Accounts::list_first_at_startup);
            app.manage(AppState::new(profile, show_accounts));
            // Needs `AppState` (the open profile's network).
            forward_tor_states(app.handle(), &tor);
            // Sleep or a clock turned back locks the open profile.
            let watch_handle = app.handle().clone();
            tauri::async_runtime::spawn(lock_watch::watch(move |_jump| {
                let handle = watch_handle.clone();
                async move {
                    if commands::lock_on_jump(&handle.state::<AppState>()).await {
                        let _ = handle.emit(EVENT, AppEvent::Locked);
                    }
                }
            }));
            // A proof of work that takes long is told to the UI (it belongs to the app, like Tor: one solve at a time).
            let pow_handle = app.handle().clone();
            pow::on_slow_solve(move |solving| {
                let _ = pow_handle.emit(EVENT, AppEvent::Pow { solving });
            });
            if let Some(window) = app.get_webview_window("main") {
                // Protected from the first frame by the configuration (`contentProtected`); off only by the user's
                // choice in Settings.
                let protected = hardening::capture_protected(app.path().app_data_dir().ok().as_deref());
                if let Err(e) = window.set_content_protected(protected) {
                    log::warn!("[hardening] could not set the window's screen capture protection: {e}");
                }
                #[cfg(windows)]
                minimized::install(&window);
                #[cfg(windows)]
                glass::install(&window);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            let WindowEvent::CloseRequested { api, .. } = event else { return };
            if let Some(busy) = busy_kind(window.app_handle()) {
                api.prevent_close();
                let (handle, window) = (window.app_handle().clone(), window.clone());
                exit_when_idle(&handle, busy, move || {
                    let _ = window.close();
                });
            } else if !window.app_handle().state::<AppState>().take_close_pass() {
                api.prevent_close();
                let (handle, window) = (window.app_handle().clone(), window.clone());
                tauri::async_runtime::spawn(async move { ask_before_exit(&handle, &window).await });
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::sidecar_status,
            commands::sidecar_ping,
            commands::server_ping,
            commands::app_status,
            commands::draft_seed,
            commands::create_seed,
            commands::discard_seed_draft,
            commands::unlock,
            commands::lock,
            commands::restore_seed,
            commands::restore_draft,
            commands::check_new_password,
            commands::passkey_available,
            commands::passkey_create,
            commands::passkey_read,
            commands::passkey_cancel,
            commands::recover,
            commands::reveal_seed,
            commands::change_password,
            commands::get_plan,
            commands::get_price,
            commands::get_free_plan,
            commands::pay_fiat,
            commands::pay_shielded,
            commands::wallet_info,
            commands::faucet,
            commands::list_addresses,
            commands::check_name,
            commands::create_mailbox,
            commands::create_alias,
            commands::provide_name,
            commands::abandon_address,
            commands::list_messages,
            commands::get_message,
            commands::set_flags,
            commands::set_flags_many,
            commands::send_mail,
            commands::get_thread,
            commands::retry_sent,
            commands::list_sent,
            commands::get_sent,
            commands::delete_sent,
            commands::count_sent,
            commands::get_privacy_mode,
            commands::set_privacy_mode,
            commands::get_cover_writes,
            commands::set_cover_writes,
            commands::get_copies,
            commands::dismiss_copy_reminder,
            commands::copy_size,
            commands::export_copy,
            commands::import_copy,
            commands::get_server_copy,
            commands::upload_copy,
            commands::forget_copy_upload,
            commands::download_copy,
            commands::delete_server_copy,
            commands::cancel_copy,
            commands::get_devices,
            commands::set_device_name,
            commands::forget_device,
            commands::forget_other_devices,
            commands::start_pairing,
            commands::confirm_pairing,
            commands::cancel_pairing,
            commands::upload_all,
            commands::upload_status,
            commands::profile_restored,
            commands::sync_now,
            commands::retry_stale,
            commands::resume_paused_slot,
            commands::abandon_slot,
            commands::forget_pending_bono,
            commands::list_pending_slots,
            commands::list_queue_failures,
            commands::mail_detoured,
            commands::dismiss_queue_failures,
            commands::list_lost_addresses,
            commands::dismiss_lost_addresses,
            commands::list_key_alarms,
            commands::dismiss_key_alarms,
            commands::resume_now,
            commands::inspect_link,
            commands::open_link,
            commands::set_taskbar_badge,
            commands::play_chime,
            commands::copy_secret,
            commands::cancel_clipboard_wipe,
            commands::get_capture_protection,
            commands::set_capture_protection,
            commands::list_accounts,
            commands::switch_account,
            commands::new_account,
            commands::set_account_name,
            commands::delete_account,
            commands::leave_signed_out,
            commands::take_show_accounts,
            commands::available_networks,
            commands::confirm_exit,
            commands::send_now_and_exit,
            commands::tor_status,
            commands::connect_without_tor,
            commands::tor_retry,
            commands::get_tor_bridges,
            commands::set_tor_bridges,
            commands::minimize_window,
            commands::toggle_maximize_window,
            commands::close_window,
            commands::drag_window,
            commands::window_maximized,
        ])
        .build(tauri::generate_context!())
        .expect("error while building NightMail");

    app.run(|handle, event| match event {
        RunEvent::ExitRequested { api, code, .. } => {
            if let Some(busy) = busy_kind(handle) {
                api.prevent_exit();
                let exit = handle.clone();
                exit_when_idle(handle, busy, move || exit.exit(code.unwrap_or(0)));
            }
        }
        RunEvent::Exit => {
            // First, and whatever the shutdown below does: the recovery phrase copied less than 30 seconds ago does not
            // outlive the app in the clipboard (closing the window or any other exit ends here).
            clipboard_wipe::wipe_at_exit();
            let state = handle.state::<AppState>();
            tauri::async_runtime::block_on(state.shutdown());
            // Last: what the profiles finished above may still have needed it.
            handle.state::<Arc<Tor>>().shutdown();
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_opens_on_the_network_saved_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        // Nothing saved (every profile from before, and a first run): the local network, as always.
        assert_eq!(profile_network(Some(&accounts)), Some(Network::Undeployed));
        let preprod = accounts.create(Network::Preprod).unwrap();
        let reopened = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(reopened.current(), &preprod);
        assert_eq!(profile_network(Some(&reopened)), Some(Network::Preprod));
        // Unreadable: not guessed.
        std::fs::write(reopened.dir(&preprod).join(accounts::NETWORK_FILE), "mainnet").unwrap();
        assert_eq!(profile_network(Some(&reopened)), None);
        // No accounts (no profile folder): the first-run network.
        assert_eq!(profile_network(None), Some(network::FIRST_RUN));
    }

    /// A damaged `account-network` gives its own error, not the "incomplete configuration" one; a missing one (a
    /// profile from before that file, or a first run) is no damage at all: it opens on its usual network.
    #[test]
    fn a_damaged_network_file_is_its_own_error_and_a_missing_one_is_not_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let file = dir.path().join(accounts::NETWORK_FILE);
        // Missing, without a seed (first run).
        assert_eq!(network_or_error(profile_network(Some(&accounts))), Ok(network::FIRST_RUN));
        // Missing, with a seed (a profile from before the file existed).
        std::fs::write(dir.path().join(keys::SEED_FILE_NAME), b"seed").unwrap();
        assert_eq!(network_or_error(profile_network(Some(&accounts))), Ok(network::LEGACY));
        // Damaged (not text, an unknown network, a folder in its place): its own error, never `badConfig`.
        std::fs::write(&file, b"\xff\xfe").unwrap();
        assert_eq!(network_or_error(profile_network(Some(&accounts))), Err(CoreError::ProfileUnreadable));
        std::fs::write(&file, b"mainnet").unwrap();
        assert_eq!(network_or_error(profile_network(Some(&accounts))), Err(CoreError::ProfileUnreadable));
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(network_or_error(profile_network(Some(&accounts))), Err(CoreError::ProfileUnreadable));
        // A symlink to a valid network file is not followed: damaged too.
        #[cfg(unix)]
        {
            std::fs::remove_dir(&file).unwrap();
            let target = dir.path().join("elsewhere");
            std::fs::write(&target, b"undeployed").unwrap();
            std::os::unix::fs::symlink(&target, &file).unwrap();
            assert_eq!(network_or_error(profile_network(Some(&accounts))), Err(CoreError::ProfileUnreadable));
            std::fs::remove_file(&file).unwrap();
        }
        #[cfg(not(unix))]
        std::fs::remove_dir(&file).unwrap();
        // Damaged and without a seed: still its own error.
        std::fs::remove_file(dir.path().join(keys::SEED_FILE_NAME)).unwrap();
        std::fs::write(&file, b"mainnet").unwrap();
        assert_eq!(network_or_error(profile_network(Some(&accounts))), Err(CoreError::ProfileUnreadable));
    }

    const RECEIPT_KEY: &str = "sha256:2fbf047edf2f486015d47830036fdf78399dee92327208228329e63403590892";

    /// A local deployment's `contracts.json` (its registry only).
    fn local_deployment(network: Network) -> Option<String> {
        let registry = "0a739f66e79db0e112edf84dd6569ad674f2c60f6f116d72d2de37f14bf41587";
        (network == Network::Undeployed).then(|| format!(r#"{{"registry":{{"address":"{registry}"}}}}"#))
    }

    #[test]
    fn the_local_network_is_available_only_where_its_deployment_is() {
        let key = |name: &str| (name == "NIGHTMAIL_ISSUER_RECEIPT_KEY").then(|| RECEIPT_KEY.to_owned());
        // The developer's PC: the local deployment and its server's key.
        assert_eq!(configurable_networks(key, local_deployment), Network::ALL.to_vec());
        // A PC without a local network: preprod only (its record has everything).
        assert_eq!(configurable_networks(|_| None, |_| None), vec![Network::Preprod]);
        assert_eq!(configurable_networks(key, |_| None), vec![Network::Preprod], "a key without a deployment");
        assert_eq!(configurable_networks(|_| None, local_deployment), vec![Network::Preprod], "and the reverse");
    }

    /// The files in an account's folder, to prove that opening it writes nothing.
    fn files(dir: &std::path::Path) -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    }

    #[test]
    fn an_empty_first_run_profile_opens_on_a_network_available_here_without_saving_it() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let before = files(dir.path());
        // Without the first-run network here: the first one available, for this opening only.
        assert_eq!(opening_network(Some(&accounts), || vec![Network::Preprod]), Some(Network::Preprod));
        assert_eq!(files(dir.path()), before, "nothing written");
        assert!(!accounts::network_chosen(dir.path()), "the network step still asks");
        assert_eq!(profile_network(Some(&accounts)), Some(network::FIRST_RUN), "its saved network did not move");
        // With it here (the developer's PC): as always. With none available: as always too (`badConfig`).
        assert_eq!(opening_network(Some(&accounts), || Network::ALL.to_vec()), Some(network::FIRST_RUN));
        assert_eq!(opening_network(Some(&accounts), Vec::new), Some(network::FIRST_RUN));
        // No accounts (no profile folder): the first-run network, without asking.
        assert_eq!(opening_network(None, || panic!("not asked")), Some(network::FIRST_RUN));
    }

    #[test]
    fn a_profile_with_its_network_settled_opens_on_it_even_where_it_cannot_work() {
        let only_preprod = || vec![Network::Preprod];
        // Saved on the local network (chosen on "Nuevo perfil"): its own network, and `badConfig` on this PC.
        let pinned = tempfile::tempdir().unwrap();
        assert!(accounts::pin_network(pinned.path(), Network::Undeployed).unwrap());
        let accounts = Accounts::at_startup(pinned.path().to_path_buf());
        assert_eq!(opening_network(Some(&accounts), only_preprod), Some(Network::Undeployed));
        // A seed without `account-network` (a profile from before that file): the legacy network.
        let legacy = tempfile::tempdir().unwrap();
        std::fs::write(legacy.path().join(keys::SEED_FILE_NAME), b"seed").unwrap();
        let accounts = Accounts::at_startup(legacy.path().to_path_buf());
        assert_eq!(opening_network(Some(&accounts), || panic!("not asked")), Some(network::LEGACY));
        // Damaged: still not guessed.
        let damaged = tempfile::tempdir().unwrap();
        std::fs::write(damaged.path().join(accounts::NETWORK_FILE), b"mainnet").unwrap();
        let accounts = Accounts::at_startup(damaged.path().to_path_buf());
        assert_eq!(opening_network(Some(&accounts), only_preprod), None);
    }

    /// A network that cannot be read borrows none: no Midnight is started for it.
    #[tokio::test]
    async fn no_midnight_starts_for_a_network_that_cannot_be_read() {
        let sidecar = sidecar_for(None);
        assert!(matches!(sidecar.client().await, Err(supervisor::SidecarError::NotAvailable(_))));
        assert_eq!(sidecar.status().await, supervisor::SidecarStatus::Unavailable);
    }

    /// The log file is the last line of defence for the Blockfrost key on testers' machines: `run` installs the one
    /// logger built in `log_plugin`, and every line goes through the redacting format, with no target that could
    /// replace it. (`redact::log_format` itself is tested in `redact`.) The needles are split so this test does not
    /// find itself.
    #[test]
    fn every_log_line_goes_through_the_redacting_format() {
        let source = include_str!("lib.rs");
        let builder = concat!("tauri_plugin_log::", "Builder");
        assert_eq!(source.matches(builder).count(), 1, "the one logger is built in log_plugin");
        let body = source.split(concat!("fn log_plugin", "()")).nth(1).and_then(|s| s.split("\n}\n").next()).unwrap();
        assert!(body.contains(builder));
        assert!(body.contains(concat!(".format(redact::", "log_format)")));
        for overriding in ["clear_format", ".target(", ".targets(", "Target::new", "skip_logger", "split("] {
            assert!(!body.contains(overriding), "{overriding}");
        }
        assert!(source.contains(concat!("app.handle().plugin(", "log_plugin())?;")));
    }
}
