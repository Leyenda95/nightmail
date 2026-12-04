//! NightMail core.

// Release builds have no profile folder yet (see `build_app`), so there are no accounts to list or switch.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
mod accounts;
// Release builds do not configure the app yet (see `build_app`), so all of `app` is unused there. The dead-code
// warning for `app::config` also crashes rustc 1.94 while rendering it (ICE in annotate_snippets).
#[cfg_attr(not(debug_assertions), allow(dead_code))]
mod app;
// Outside Windows only `decide` is used (by the rendering tests).
#[cfg_attr(not(windows), allow(dead_code))]
mod badge;
mod blockfrost;
// Outside Windows only the WAV tests use it.
#[cfg_attr(not(windows), allow(dead_code))]
mod chime;
// Outside Windows only the tests use it (the UI copies the recovery phrase and wipes it there).
#[cfg_attr(not(windows), allow(dead_code))]
mod clipboard_wipe;
mod commands;
mod crypto;
// Some helpers are only used by tests.
#[allow(dead_code)]
mod fsutil;
// Release builds have no profile yet (see `build_app`); the lock is only taken in debug builds.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
mod instance;
mod keys;
mod link;
mod mail;
#[cfg(windows)]
mod minimized;
mod nav_guard;
// Release builds do not configure the app yet (see `build_app`): only the Midnight endpoints are used there.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
mod network;
// `faucet` and a few read paths are not wired to the UI yet.
#[allow(dead_code)]
mod orchestrator;
mod protocol;
mod recovery;
mod redact;
mod rpc;
// Part of the store API is only used by tests.
#[allow(dead_code)]
mod store;
mod supervisor;
mod transport;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use accounts::Accounts;
use app::{App, AppEvent, CoreError};
use commands::{AppState, Profile};
use instance::ProfileLock;
use protocol::{InitializeParams, Network};
use supervisor::{SidecarConfig, SidecarSupervisor};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WindowEvent};

/// Name of the single core-to-UI event (payload: `AppEvent`).
const EVENT: &str = "nightmail";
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

/// The profile folder that holds the accounts (`accounts`). Release builds have none yet.
#[cfg(debug_assertions)]
fn profile_root(app: &tauri::App) -> Option<PathBuf> {
    dev::profile_dir(app)
}

#[cfg(not(debug_assertions))]
fn profile_root(_app: &tauri::App) -> Option<PathBuf> {
    None
}

/// The app on the open account, working on `network`, with its folder locked (see `instance`), or the error every
/// command will return: `profileInUse` when another live instance holds the account, `badConfig` when settings are
/// missing. `lock_wait`: how long to keep trying while the account is in use.
#[cfg(debug_assertions)]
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
        log::error!("[app] could not take the profile {}: {e:?}", profile.display());
        e.core_error()
    })?;
    let env = |name: &str| std::env::var(name).ok();
    let config = app::AppConfig::new(network, profile, env, dev::deployment_file(network).as_deref()).map_err(|e| {
        log::error!("[app] incomplete configuration for {}: {e:?}", network.id());
        CoreError::BadConfig
    })?;
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).map_err(|_| CoreError::BadConfig)?);
    let handle = handle.clone();
    let sink: EventSink = Arc::new(move |event| {
        let _ = handle.emit(EVENT, event);
    });
    Ok((Arc::new(App::new(config, sidecar, transport, sink)), lock))
}

/// Release builds: public network configuration (per-network compiled constants, never read from the environment)
/// is not defined yet, so release builds neither start the sidecar nor open the app.
#[cfg(not(debug_assertions))]
fn build_app(
    _handle: &AppHandle,
    _network: Network,
    _sidecar: Arc<SidecarSupervisor>,
    _accounts: Option<&Accounts>,
    _lock_wait: Duration,
) -> Result<(Arc<App>, ProfileLock), CoreError> {
    log::error!("[app] release configuration pending");
    Err(CoreError::BadConfig)
}

/// Shutdown waits while a wallet payment is in flight: the UI is notified and the app exits once it finishes.
fn exit_when_idle(handle: &AppHandle, core: Arc<App>, finish: impl FnOnce() + Send + 'static) {
    let _ = handle.emit(EVENT, AppEvent::ExitDeferred);
    tauri::async_runtime::spawn(async move {
        while core.wallet_busy() {
            tokio::time::sleep(EXIT_POLL).await;
        }
        finish();
    });
}

fn busy_core(handle: &AppHandle) -> Option<Arc<App>> {
    handle.state::<AppState>().busy_core()
}

/// The network the open account works on, as saved with it (`accounts::read_network`: missing, the local network for
/// an account with a seed, the first-run one for an empty one). Release builds have no accounts yet: the first-run
/// network. `None`: the saved network cannot be read.
fn profile_network(accounts: Option<&Accounts>) -> Option<Network> {
    match accounts {
        Some(accounts) => accounts.network(accounts.current()),
        None => Some(network::FIRST_RUN),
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

/// Opens the account that `current-account` names under `root` (release builds have no profile folder yet): the
/// accounts as they are now, a Midnight of its own (started lazily, warmed up in the background) and the app on that
/// account, on the network saved with it ([`profile_network`]), with its folder locked. At startup and each time
/// another account opens in the same window (`commands::reopen`). Also returns whether the profile list goes first (`accounts::take_show_accounts`).
pub(crate) fn open_profile(handle: &AppHandle, root: Option<PathBuf>, lock_wait: Duration) -> (Profile, bool) {
    let accounts = root.map(Accounts::at_startup);
    let network = profile_network(accounts.as_ref());
    let sidecar = Arc::new(sidecar_for(network));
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
    (Profile { sidecar, app, accounts, profile_lock }, show_accounts)
}

/// The log plugin (debug builds, which is what testers run). No log line may carry the Blockfrost key: every line goes
/// through [`redact::log_format`], the last line of defence for the log file. Pinned by a test.
fn log_plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri_plugin_log::Builder::default().level(log::LevelFilter::Info).format(redact::log_format).build()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        // The window may only navigate within the app origin.
        .plugin(nav_guard::plugin())
        .setup(|app| {
            if cfg!(debug_assertions) {
                app.handle().plugin(log_plugin())?;
            }
            // Another account opens in this same window later (`commands::switch_account`), never by restarting.
            let (profile, show_accounts) = open_profile(app.handle(), profile_root(app), LOCK_WAIT);
            // On a cold start the profile list always goes first when there is a profile to choose. Only here: opening
            // another profile from the list in this window lands on its front screen.
            let show_accounts = show_accounts || profile.accounts.as_ref().is_some_and(Accounts::list_first_at_startup);
            app.manage(AppState::new(profile, show_accounts));
            #[cfg(windows)]
            if let Some(window) = app.get_webview_window("main") {
                minimized::install(&window);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event
                && let Some(core) = busy_core(window.app_handle())
            {
                api.prevent_close();
                let (handle, window) = (window.app_handle().clone(), window.clone());
                exit_when_idle(&handle, core, move || {
                    let _ = window.close();
                });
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
            commands::request_night,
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
            commands::retry_sent,
            commands::list_sent,
            commands::get_sent,
            commands::delete_sent,
            commands::count_sent,
            commands::sync_now,
            commands::retry_stale,
            commands::resume_paused_slot,
            commands::abandon_slot,
            commands::forget_pending_bono,
            commands::list_pending_slots,
            commands::list_lost_addresses,
            commands::dismiss_lost_addresses,
            commands::resume_now,
            commands::inspect_link,
            commands::open_link,
            commands::set_taskbar_badge,
            commands::play_chime,
            commands::copy_secret,
            commands::cancel_clipboard_wipe,
            commands::list_accounts,
            commands::switch_account,
            commands::new_account,
            commands::set_account_name,
            commands::delete_account,
            commands::take_show_accounts,
        ])
        .build(tauri::generate_context!())
        .expect("error while building NightMail");

    app.run(|handle, event| match event {
        RunEvent::ExitRequested { api, code, .. } => {
            if let Some(core) = busy_core(handle) {
                api.prevent_exit();
                let exit = handle.clone();
                exit_when_idle(handle, core, move || exit.exit(code.unwrap_or(0)));
            }
        }
        RunEvent::Exit => {
            // First, and whatever the shutdown below does: the recovery phrase copied less than 30 seconds ago does not
            // outlive the app in the clipboard (closing the window or any other exit ends here).
            clipboard_wipe::wipe_at_exit();
            let state = handle.state::<AppState>();
            tauri::async_runtime::block_on(state.shutdown());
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
        // No accounts (release builds): the first-run network.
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
        // Damaged and without a seed: still its own error.
        std::fs::remove_file(dir.path().join(keys::SEED_FILE_NAME)).unwrap();
        std::fs::write(&file, b"mainnet").unwrap();
        assert_eq!(network_or_error(profile_network(Some(&accounts))), Err(CoreError::ProfileUnreadable));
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
