//! Where a copy of the history goes or comes from (`crate::mail::packs`): the system's own file dialog, opened by the
//! core (`GetSaveFileNameW` and `GetOpenFileNameW` on Windows, GTK's native chooser on Linux). The webview never gives
//! nor learns a path: a script in it can ask for the dialog, not choose the file (as `crate::native_confirm`).

use std::path::PathBuf;

use tauri::WebviewWindow;

use crate::native_confirm::Lang;

/// The ending of a copy's file.
const EXTENSION: &str = "nmpack";

/// What the user is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// To write there, under this name unless the user changes it; `None`: to open one.
    pub save_as: Option<String>,
    pub title: &'static str,
    /// What the files shown are.
    pub kind: &'static str,
}

/// What came of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    File(PathBuf),
    /// The user closed the dialog.
    None,
    /// There is no such dialog here, or it did not open.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Unavailable,
}

impl Request {
    /// `now`: Unix seconds, for the name.
    pub fn save(lang: Lang, now: i64) -> Self {
        Self {
            save_as: Some(file_name(now)),
            title: match lang {
                Lang::Es => "Guardar la copia del historial",
                Lang::En => "Save the copy of your history",
            },
            kind: kind(lang),
        }
    }

    pub fn open(lang: Lang) -> Self {
        Self {
            save_as: None,
            title: match lang {
                Lang::Es => "Elegir una copia del historial",
                Lang::En => "Choose a copy of your history",
            },
            kind: kind(lang),
        }
    }
}

fn kind(lang: Lang) -> &'static str {
    match lang {
        Lang::Es => "Copia de NightMail",
        Lang::En => "NightMail copy",
    }
}

/// `NightMail 2026-12-16.nmpack` (the UTC date).
fn file_name(now: i64) -> String {
    // Howard Hinnant's `civil_from_days`, for the years a clock can say.
    let days = now.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("NightMail {year:04}-{month:02}-{day:02}.{EXTENSION}")
}

/// Asks over `window` and waits for the answer.
pub async fn ask(window: &WebviewWindow, request: Request) -> Choice {
    imp::ask(window, request).await
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    use tauri::WebviewWindow;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetOpenFileNameW, GetSaveFileNameW, OFN_DONTADDTORECENT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
        OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    use super::{Choice, EXTENSION, Request};

    /// Longest path Windows gives, with its ending zero.
    const PATH_ROOM: usize = 32_768;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub async fn ask(window: &WebviewWindow, request: Request) -> Choice {
        // The handle crosses to the blocking thread as a number; the dialog is modal to the window (it disables it).
        let owner = window.hwnd().map_or(0, |hwnd| hwnd.0 as isize);
        let chosen = tokio::task::spawn_blocking(move || {
            let title = wide(request.title);
            let extension = wide(EXTENSION);
            // Pairs of name and pattern, each ended by a zero, and one more zero at the end.
            let mut filter = wide(request.kind);
            filter.extend(wide(&format!("*.{EXTENSION}")));
            filter.push(0);
            let mut path = vec![0u16; PATH_ROOM];
            if let Some(name) = &request.save_as {
                let name = wide(name);
                path[..name.len()].copy_from_slice(&name);
            }
            let saving = request.save_as.is_some();
            let mut dialog = OPENFILENAMEW {
                lStructSize: size_of::<OPENFILENAMEW>() as u32,
                hwndOwner: owner as _,
                lpstrFilter: filter.as_ptr(),
                lpstrFile: path.as_mut_ptr(),
                nMaxFile: PATH_ROOM as u32,
                lpstrTitle: title.as_ptr(),
                lpstrDefExt: extension.as_ptr(),
                Flags: OFN_EXPLORER
                    | OFN_NOCHANGEDIR
                    | OFN_PATHMUSTEXIST
                    | OFN_HIDEREADONLY
                    | OFN_DONTADDTORECENT
                    | if saving { OFN_OVERWRITEPROMPT } else { OFN_FILEMUSTEXIST },
                ..Default::default()
            };
            // SAFETY: `dialog` and every string it points to outlive the call, each ends in a zero, and `path` has the
            // room `nMaxFile` says; `owner` is the window's handle or null.
            let (chosen, failed) = unsafe {
                let chosen = if saving { GetSaveFileNameW(&mut dialog) } else { GetOpenFileNameW(&mut dialog) };
                (chosen != 0, CommDlgExtendedError() != 0)
            };
            let length = path.iter().position(|&unit| unit == 0).unwrap_or(0);
            match (chosen && length > 0, failed) {
                (true, _) => Choice::File(PathBuf::from(std::ffi::OsString::from_wide(&path[..length]))),
                (false, false) => Choice::None,
                (false, true) => Choice::Unavailable,
            }
        })
        .await;
        chosen.unwrap_or(Choice::Unavailable)
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use gtk::prelude::*;
    use tauri::WebviewWindow;

    use super::{Choice, EXTENSION, Request};

    pub async fn ask(window: &WebviewWindow, request: Request) -> Choice {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let shown = window.clone();
        // GTK only on its own (the main) thread; `run` keeps the window's events going while it waits.
        let posted = window.run_on_main_thread(move || {
            let parent = shown.gtk_window().ok();
            let action = match request.save_as {
                Some(_) => gtk::FileChooserAction::Save,
                None => gtk::FileChooserAction::Open,
            };
            // The buttons in the system's own language.
            let dialog = gtk::FileChooserNative::new(Some(request.title), parent.as_ref(), action, None, None);
            dialog.set_modal(true);
            dialog.set_local_only(true);
            dialog.set_do_overwrite_confirmation(true);
            if let Some(name) = &request.save_as {
                dialog.set_current_name(name);
            }
            let filter = gtk::FileFilter::new();
            filter.set_name(Some(request.kind));
            filter.add_pattern(&format!("*.{EXTENSION}"));
            dialog.add_filter(filter);
            let accepted = dialog.run() == gtk::ResponseType::Accept;
            let file = dialog.filename().filter(|_| accepted);
            dialog.destroy();
            let _ = tx.send(file);
        });
        if posted.is_err() {
            return Choice::Unavailable;
        }
        match rx.await {
            Ok(Some(file)) => Choice::File(file),
            Ok(None) => Choice::None,
            Err(_) => Choice::Unavailable,
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use tauri::WebviewWindow;

    use super::{Choice, Request};

    pub async fn ask(_window: &WebviewWindow, _request: Request) -> Choice {
        Choice::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_offered_carries_the_date() {
        for (now, name) in [
            (0, "NightMail 1970-01-01.nmpack"),
            (951_782_400, "NightMail 2000-02-29.nmpack"),
            (1_797_379_199, "NightMail 2026-12-15.nmpack"),
            (1_797_379_200, "NightMail 2026-12-16.nmpack"),
            (4_107_542_400, "NightMail 2100-03-01.nmpack"),
        ] {
            assert_eq!(file_name(now), name);
        }
        assert_eq!(Request::save(Lang::Es, 0).save_as.as_deref(), Some("NightMail 1970-01-01.nmpack"));
        assert_eq!(Request::open(Lang::En).save_as, None);
    }
}
