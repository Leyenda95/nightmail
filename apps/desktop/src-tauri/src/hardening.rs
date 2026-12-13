//! Keeping what the app shows and holds out of screenshots and crash dumps.
//!
//! - **Screen capture.** The window is kept out of screenshots, screen recordings, remote-desktop pictures and
//!   Windows Recall (`set_content_protected`, which on Windows is `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`;
//!   the captured window shows black). On by default, for the whole app; the user may turn it off in Settings (a
//!   screen reader that reads pixels, remote help), which leaves [`CAPTURE_ALLOWED_FILE`] in the app's data folder.
//!   Linux has no such thing for X11 or Wayland: there it does nothing.
//! - **Crash dumps.** A crash must not write the process's memory (keys, the open mail) to disk or send it anywhere.
//!   Linux: not dumpable (`PR_SET_DUMPABLE` 0, which also keeps other processes of the user from attaching a
//!   debugger without root) and no core file (`RLIMIT_CORE` 0). Windows: no crash dialog nor report from Windows Error
//!   Reporting (`SetErrorMode`, `WerAddExcludedApplication` for this executable, for this user).
//!
//! Memory is not locked (`mlock`/`VirtualLock`): keys can still reach the page file or the hibernation file, so the
//! system's own disk encryption is still needed (as `keys.rs` says).

use std::path::Path;

/// In the app's data folder: present, the user allowed screen capture.
pub const CAPTURE_ALLOWED_FILE: &str = "screen-capture-allowed";

/// Whether the window is kept out of screen capture (yes unless the user allowed it). With no data folder, yes.
pub fn capture_protected(app_data: Option<&Path>) -> bool {
    app_data.is_none_or(|dir| !dir.join(CAPTURE_ALLOWED_FILE).exists())
}

/// Saves the user's choice for the whole app.
pub fn set_capture_protected(app_data: &Path, protected: bool) -> std::io::Result<()> {
    let path = app_data.join(CAPTURE_ALLOWED_FILE);
    if protected {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
    }
    crate::fsutil::ensure_private_dir(app_data)?;
    crate::fsutil::ensure_private_file(&path)?;
    std::fs::write(&path, b"1\n")
}

/// No crash dump of this process (see the module docs). Called first thing at start; failures are only logged.
pub fn no_dumps() {
    imp::no_dumps();
}

#[cfg(target_os = "linux")]
mod imp {
    pub fn no_dumps() {
        // SAFETY: plain calls with valid arguments; they only change this process's own settings.
        unsafe {
            if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
                eprintln!("[hardening] could not make the process non-dumpable");
            }
            let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            if libc::setrlimit(libc::RLIMIT_CORE, &none) != 0 {
                eprintln!("[hardening] could not turn core files off");
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::FALSE;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };
    use windows_sys::Win32::System::ErrorReporting::WerAddExcludedApplication;

    pub fn no_dumps() {
        // SAFETY: plain calls; the path is a NUL-terminated UTF-16 string alive during the call.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
            if let Ok(exe) = std::env::current_exe() {
                let wide: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                // FALSE: for this user only (no administrator rights needed).
                if WerAddExcludedApplication(wide.as_ptr(), FALSE) < 0 {
                    eprintln!("[hardening] could not exclude the app from Windows Error Reporting");
                }
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    pub fn no_dumps() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_is_blocked_unless_the_user_allowed_it() {
        let dir = tempfile::tempdir().unwrap();
        assert!(capture_protected(Some(dir.path())), "on by default");
        assert!(capture_protected(None));
        set_capture_protected(dir.path(), false).unwrap();
        assert!(!capture_protected(Some(dir.path())));
        set_capture_protected(dir.path(), true).unwrap();
        assert!(capture_protected(Some(dir.path())));
        set_capture_protected(dir.path(), true).unwrap();
        assert!(capture_protected(Some(dir.path())), "twice is fine");
    }
}
