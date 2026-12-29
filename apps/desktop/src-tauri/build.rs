use std::path::PathBuf;
use std::{env, fs, io};

/// The key file format, shared with the core (`src/blockfrost.rs`), which tests it.
#[path = "src/blockfrost_key_file.rs"]
mod blockfrost_key_file;

/// Embeds the app's Blockfrost project key (preprod): `NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID` from the file named by
/// `NIGHTMAIL_BLOCKFROST_KEY_FILE`, or else from the repository's `.env` (not in git). The app's own Blockfrost project:
/// the server's `BLOCKFROST_PROJECT_ID` in the same `.env` is never read.
/// The key goes to `$OUT_DIR/blockfrost-key`, which the core includes; it is never printed: no `cargo:rustc-env`
/// (`cargo -vv` shows a build script's output and rustc's environment) and no error carries it.
/// Without a key the build still succeeds and preprod works offline (CI, fresh clones), unless
/// `NIGHTMAIL_REQUIRE_BLOCKFROST_KEY=1` (the release build, `tools/dev/build.ps1 -ForRelease`).
fn embed_blockfrost_key() {
    println!("cargo:rerun-if-env-changed=NIGHTMAIL_BLOCKFROST_KEY_FILE");
    println!("cargo:rerun-if-env-changed=NIGHTMAIL_REQUIRE_BLOCKFROST_KEY");
    let named = env::var_os("NIGHTMAIL_BLOCKFROST_KEY_FILE").filter(|path| !path.is_empty());
    let path = match &named {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR")).join("../../../.env"),
    };
    let required = env::var("NIGHTMAIL_REQUIRE_BLOCKFROST_KEY").is_ok_and(|value| value == "1");

    let text = match fs::read_to_string(&path) {
        Ok(text) => {
            println!("cargo:rerun-if-changed={}", path.display());
            Some(text)
        }
        // A missing default .env is the normal keyless build. Not watched: cargo treats a watched path that does not
        // exist as always changed, so it would rerun this script and recompile the whole core on every build. The
        // warning below says to touch build.rs after creating it (a release build cannot go stale: it requires a key).
        Err(err) if err.kind() == io::ErrorKind::NotFound && named.is_none() => None,
        Err(err) => panic!("cannot read the Blockfrost key file {}: {err}", path.display()),
    };
    let key = match text.as_deref().map(blockfrost_key_file::key_from_env_file) {
        Some(Ok(key)) => key,
        None => None,
        Some(Err(err)) => panic!("{}, {err}. The value is not shown.", path.display()),
    };
    if key.is_none() {
        let var = blockfrost_key_file::VARIABLE;
        if required {
            panic!("NIGHTMAIL_REQUIRE_BLOCKFROST_KEY=1 but there is no {var} in {}", path.display());
        }
        println!(
            "cargo:warning=no Blockfrost key ({var} in {}): preprod will stay offline. To add it, write it there, then \
             touch apps/desktop/src-tauri/build.rs and build again",
            path.display()
        );
    }

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")).join("blockfrost-key");
    let value = key.unwrap_or_default();
    // Rewritten only when it changes, so the core is not recompiled for nothing.
    if fs::read_to_string(&out).ok().as_deref() != Some(value) {
        fs::write(&out, value).unwrap_or_else(|err| panic!("cannot write {}: {err}", out.display()));
    }
}

fn main() {
    embed_blockfrost_key();
    // App commands go through the capability system too (`allow-<command>` in capabilities/default.json).
    // A test checks this list matches `commands::COMMANDS`.
    const COMMANDS: &[&str] = &[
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
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)))
        .expect("failed to run tauri-build");
}
