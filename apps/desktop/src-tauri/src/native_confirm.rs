//! Questions asked by the system itself, outside the webview.
//!
//! For what cannot be undone or takes the user's traffic off Tor, the core does not take the webview's word that the
//! user agreed: a script that got into the webview (a malicious npm dependency, say) could call the command directly.
//! Before acting, the core asks again with a dialog of the operating system (a task dialog on Windows, a GTK dialog on
//! Linux), which no script in the webview can see, fill in or press. The words are the core's own, in the language
//! the UI names (it cannot change what they say), and the declining button is the default (Enter, Esc and
//! closing the dialog decline).
//!
//! Where the system has no such dialog for us (other platforms), [`ask`] answers [`Answer::Unavailable`] and the
//! caller goes by the webview's own confirmation, as before.

use tauri::WebviewWindow;

/// The user's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    /// This platform has no system dialog for us: the webview's confirmation is all there is.
    #[cfg_attr(any(windows, target_os = "linux"), allow(dead_code))]
    Unavailable,
}

impl Answer {
    /// Whether to go ahead: a "yes", or no system dialog at all (the webview already asked).
    pub fn go_ahead(self) -> bool {
        self != Answer::No
    }
}

/// The interface language, as the UI names it (`es`, `en`). Anything else is Spanish, the app's first language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Es,
    En,
}

impl Lang {
    pub fn from_code(code: &str) -> Self {
        if code.eq_ignore_ascii_case("en") { Lang::En } else { Lang::Es }
    }
}

/// What the dialog says. Only built here, from fixed texts: never from anything the webview sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// The window's title: the app's name only.
    pub title: &'static str,
    /// The question itself, short, in large type.
    pub instruction: &'static str,
    /// What it means, below the question.
    pub body: &'static str,
    /// The button that goes ahead.
    pub yes: &'static str,
    /// The button that declines: the default one, and what Esc or closing the dialog answers.
    pub no: &'static str,
}

impl Question {
    /// Before connecting the open profile without Tor: what it costs, for good.
    pub fn without_tor(lang: Lang) -> Self {
        match lang {
            Lang::Es => Question {
                title: "NightMail",
                instruction: "¿Conectar sin Tor?",
                body: "Sin Tor, el servidor de NightMail verá que TODAS las direcciones de este perfil se conectan desde \
                       el mismo sitio. Sabrá que son de la misma persona y desde dónde te conectas. Esto no se puede \
                       deshacer: tus direcciones quedarán unidas para siempre ante el servidor.\n\n\
                       Si Tor no conecta en esta red, prueba antes con los puentes de Tor (Ajustes).\n\n\
                       Este perfil se conectará sin Tor hasta que Tor conecte.",
                yes: "Conectar sin Tor",
                no: "No conectar",
            },
            Lang::En => Question {
                title: "NightMail",
                instruction: "Connect without Tor?",
                body: "Without Tor, the NightMail server will see ALL the addresses of this profile connect from the \
                       same place. It will know they belong to the same person, and where you connect from. This \
                       cannot be undone: your addresses stay linked for good in the server's eyes.\n\n\
                       If Tor does not connect on this network, try Tor bridges first (Settings).\n\n\
                       This profile will connect without Tor until Tor connects.",
                yes: "Connect without Tor",
                no: "Don't connect",
            },
        }
    }

    /// Before abandoning an address for good.
    pub fn abandon_address(lang: Lang) -> Self {
        match lang {
            Lang::Es => Question {
                title: "NightMail",
                instruction: "¿Abandonar esta dirección?",
                body: "Perderás todos los correos de esta dirección y dejará de recibir correos nuevos. No se puede deshacer.",
                yes: "Abandonar",
                no: "No abandonar",
            },
            Lang::En => Question {
                title: "NightMail",
                instruction: "Abandon this address?",
                body: "You will lose all the mail of this address and it will stop receiving new mail. This cannot be undone.",
                yes: "Abandon",
                no: "Don't abandon",
            },
        }
    }

    /// Before signing another device of the profile out. The device is not named: its name
    /// comes from the channel, and the words here are only the core's.
    pub fn sign_out_device(lang: Lang) -> Self {
        match lang {
            Lang::Es => Question {
                title: "NightMail",
                instruction: "¿Cerrar la sesión de ese equipo?",
                body: "Ese equipo borrará el perfil y su correo cuando se conecte, pero si está en otras manos esto no lo protege.",
                yes: "Cerrar sesión",
                no: "Cancelar",
            },
            Lang::En => Question {
                title: "NightMail",
                instruction: "Sign that device out?",
                body: "That device will remove the profile and its mail when it connects, but if it is in someone else's hands this does not protect it.",
                yes: "Sign out",
                no: "Cancel",
            },
        }
    }

    /// Before signing every other device of the profile out.
    pub fn sign_out_others(lang: Lang) -> Self {
        match lang {
            Lang::Es => Question {
                title: "NightMail",
                instruction: "¿Cerrar todas las demás sesiones?",
                body: "Esos equipos borrarán el perfil y su correo cuando se conecten, pero si alguno está en otras manos esto no lo protege.",
                yes: "Cerrar sesiones",
                no: "Cancelar",
            },
            Lang::En => Question {
                title: "NightMail",
                instruction: "Sign all the other devices out?",
                body: "Those devices will remove the profile and its mail when they connect, but if one is in someone else's hands this does not protect it.",
                yes: "Sign out",
                no: "Cancel",
            },
        }
    }

    /// Before saying the two devices show the same code: on the one that has the mail (`Old`), the whole
    /// history goes to the other; on the new one, the other's history is taken in.
    pub fn confirm_pairing(lang: Lang, role: crate::mail::devices::pairing::PairRole) -> Self {
        use crate::mail::devices::pairing::PairRole;
        match (lang, role) {
            (Lang::Es, PairRole::Old) => Question {
                title: "NightMail",
                instruction: "¿Pasar el historial al otro equipo?",
                body: "Todo tu historial irá al equipo que muestra el mismo código: sigue solo si lo tienes delante.",
                yes: "Pasar el historial",
                no: "Cancelar",
            },
            (Lang::Es, PairRole::New) => Question {
                title: "NightMail",
                instruction: "¿Traer el historial del otro equipo?",
                body: "Este equipo guardará el historial del que muestra el mismo código: sigue solo si lo tienes delante.",
                yes: "Traer el historial",
                no: "Cancelar",
            },
            (Lang::En, PairRole::Old) => Question {
                title: "NightMail",
                instruction: "Pass the history to the other device?",
                body: "Your whole history will go to the device that shows the same code: go on only if you have it in front of you.",
                yes: "Pass the history",
                no: "Cancel",
            },
            (Lang::En, PairRole::New) => Question {
                title: "NightMail",
                instruction: "Bring the other device's history?",
                body: "This device will keep the history of the one that shows the same code: go on only if you have it in front of you.",
                yes: "Bring the history",
                no: "Cancel",
            },
        }
    }

    /// Before deleting the copy of the history on the server.
    pub fn delete_server_copy(lang: Lang) -> Self {
        match lang {
            Lang::Es => Question {
                title: "NightMail",
                instruction: "¿Borrar la copia del servidor?",
                body: "La copia del historial se borrará del servidor y no se puede recuperar.",
                yes: "Borrar la copia",
                no: "Cancelar",
            },
            Lang::En => Question {
                title: "NightMail",
                instruction: "Delete the copy on the server?",
                body: "The copy of the history will be deleted from the server and cannot be brought back.",
                yes: "Delete the copy",
                no: "Cancel",
            },
        }
    }
}

/// Asks `question` with a system dialog over `window` and waits for the answer.
pub async fn ask(window: &WebviewWindow, question: Question) -> Answer {
    imp::ask(window, question).await
}

#[cfg(windows)]
mod imp {
    use super::{Answer, Question};
    use tauri::WebviewWindow;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::UI::Controls::{
        TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TD_WARNING_ICON, TDF_ALLOW_DIALOG_CANCELLATION,
        TDF_POSITION_RELATIVE_TO_WINDOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNO, MessageBoxW,
    };

    /// The id of the button that goes ahead. The one that declines is `IDCANCEL` (2), which Esc and the close box
    /// also answer.
    const GO_AHEAD: i32 = 100;
    const DECLINE: i32 = 2;

    type TaskDialogIndirectFn = unsafe extern "system" fn(
        config: *const TASKDIALOGCONFIG,
        button: *mut i32,
        radio: *mut i32,
        verification: *mut windows_sys::core::BOOL,
    ) -> windows_sys::core::HRESULT;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub async fn ask(window: &WebviewWindow, question: Question) -> Answer {
        // The handle crosses to the blocking thread as a number; the dialog is modal to the window (it disables it).
        let owner = window.hwnd().map_or(0, |hwnd| hwnd.0 as isize);
        let answer = tokio::task::spawn_blocking(move || {
            let owner = owner as HWND;
            task_dialog(owner, &question).unwrap_or_else(|| message_box(owner, &question))
        })
        .await;
        match answer {
            Ok(true) => Answer::Yes,
            _ => Answer::No,
        }
    }

    /// The task dialog, with buttons named after what they do. `None` if this process has no `TaskDialogIndirect`
    /// (it lives only in Common Controls 6, which the app's manifest asks for) or it fails to show.
    fn task_dialog(owner: HWND, question: &Question) -> Option<bool> {
        // Looked up at run time rather than imported: a binary without the manifest (a test, say) still starts, and
        // falls back to the message box.
        let library = wide("comctl32.dll");
        // SAFETY: a NUL-terminated name; comctl32 is a system library, already loaded by the process (Tauri uses it).
        let module = unsafe { LoadLibraryW(library.as_ptr()) };
        if module.is_null() {
            return None;
        }
        // SAFETY: a NUL-terminated ASCII name, looked up in a module that stays loaded.
        let found = unsafe { GetProcAddress(module, c"TaskDialogIndirect".as_ptr().cast()) }?;
        // SAFETY: the export of that name has this signature (CommCtrl.h).
        let task_dialog_indirect: TaskDialogIndirectFn = unsafe { std::mem::transmute(found) };

        let (title, instruction, body) = (wide(question.title), wide(question.instruction), wide(question.body));
        let (yes, no) = (wide(question.yes), wide(question.no));
        // The declining button last, where Windows puts "Cancel"; it is also the default (Enter declines).
        let buttons = [
            TASKDIALOG_BUTTON { nButtonID: GO_AHEAD, pszButtonText: yes.as_ptr() },
            TASKDIALOG_BUTTON { nButtonID: DECLINE, pszButtonText: no.as_ptr() },
        ];
        let mut config = TASKDIALOGCONFIG {
            cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
            hwndParent: owner,
            dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
            pszWindowTitle: title.as_ptr(),
            pszMainInstruction: instruction.as_ptr(),
            pszContent: body.as_ptr(),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: DECLINE,
            ..Default::default()
        };
        config.Anonymous1.pszMainIcon = TD_WARNING_ICON;
        let mut pressed = 0i32;
        // SAFETY: `config` and every string and button it points to outlive the call; `owner` is the window's handle
        // or null; the radio and verification outputs are optional (null).
        let result =
            unsafe { task_dialog_indirect(&config, &mut pressed, std::ptr::null_mut(), std::ptr::null_mut()) };
        (result >= 0).then_some(pressed == GO_AHEAD)
    }

    /// The fallback, only if the task dialog cannot be shown: a plain Yes/No box, "No" the default. It has no named
    /// buttons, so the question goes last in the text.
    fn message_box(owner: HWND, question: &Question) -> bool {
        let title = wide(question.title);
        let text = wide(&format!("{}\n\n{}", question.instruction, question.body));
        // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call; `owner` is the window's handle or
        // null. "No" is the default button (MB_DEFBUTTON2).
        let pressed = unsafe {
            MessageBoxW(
                owner,
                text.as_ptr(),
                title.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
            )
        };
        pressed == IDYES
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{Answer, Question};
    use gtk::prelude::*;
    use tauri::WebviewWindow;

    pub async fn ask(window: &WebviewWindow, question: Question) -> Answer {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let shown = window.clone();
        // GTK only on its own (the main) thread; `run` keeps the window's events going while it waits.
        let posted = window.run_on_main_thread(move || {
            let parent = shown.gtk_window().ok();
            let dialog = gtk::MessageDialog::new(
                parent.as_ref(),
                gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
                gtk::MessageType::Warning,
                gtk::ButtonsType::None,
                question.instruction,
            );
            dialog.set_title(question.title);
            dialog.set_secondary_text(Some(question.body));
            dialog.add_button(question.no, gtk::ResponseType::No);
            dialog.add_button(question.yes, gtk::ResponseType::Yes);
            dialog.set_default_response(gtk::ResponseType::No);
            let response = dialog.run();
            dialog.close();
            let _ = tx.send(response == gtk::ResponseType::Yes);
        });
        if posted.is_err() {
            return Answer::No;
        }
        match rx.await {
            Ok(true) => Answer::Yes,
            _ => Answer::No,
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use super::{Answer, Question};
    use tauri::WebviewWindow;

    pub async fn ask(_window: &WebviewWindow, _question: Question) -> Answer {
        Answer::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_no_stops_the_action() {
        assert!(Answer::Yes.go_ahead());
        assert!(Answer::Unavailable.go_ahead(), "the webview already asked");
        assert!(!Answer::No.go_ahead());
    }

    #[test]
    fn the_language_comes_from_the_ui_and_defaults_to_spanish() {
        assert_eq!(Lang::from_code("en"), Lang::En);
        assert_eq!(Lang::from_code("EN"), Lang::En);
        for other in ["es", "", "fr", "en-US", "<script>"] {
            assert_eq!(Lang::from_code(other), Lang::Es, "{other:?}");
        }
    }

    /// The warning before going without Tor says it: every address is linked, for good.
    #[test]
    fn the_without_tor_question_says_it_links_every_address_for_good() {
        let es = Question::without_tor(Lang::Es);
        assert!(es.body.contains("TODAS las direcciones") && es.body.contains("no se puede"), "{}", es.body);
        assert!(es.body.contains("puentes"), "points to the bridges first");
        let en = Question::without_tor(Lang::En);
        assert!(en.body.contains("ALL the addresses") && en.body.contains("cannot be undone"), "{}", en.body);
        for q in [es, en, Question::abandon_address(Lang::Es), Question::abandon_address(Lang::En)] {
            assert!(![q.title, q.instruction, q.body, q.yes, q.no].iter().any(|text| text.trim().is_empty()), "{q:?}");
            assert!(!q.body.contains("  "), "no stray indentation in the text: {:?}", q.body);
            assert_eq!(q.title, "NightMail", "the title is the app's name only");
            assert!(q.instruction.ends_with('?') && q.instruction.len() < 40, "a short question: {:?}", q.instruction);
            assert!(!q.body.contains('?'), "the question is asked once, above: {:?}", q.body);
        }
    }

    /// The new questions are short, one sentence each, and the sign out does not
    /// promise what it cannot do.
    #[test]
    fn the_new_questions_are_one_sentence_and_the_sign_out_promises_no_protection() {
        use crate::mail::devices::pairing::PairRole;
        let mut all = Vec::new();
        for lang in [Lang::Es, Lang::En] {
            all.extend([
                Question::sign_out_device(lang),
                Question::sign_out_others(lang),
                Question::confirm_pairing(lang, PairRole::Old),
                Question::confirm_pairing(lang, PairRole::New),
                Question::delete_server_copy(lang),
            ]);
        }
        for q in &all {
            assert!(![q.title, q.instruction, q.body, q.yes, q.no].iter().any(|text| text.trim().is_empty()), "{q:?}");
            assert_eq!(q.title, "NightMail");
            assert!(q.instruction.ends_with('?') && q.instruction.len() < 40, "a short question: {:?}", q.instruction);
            assert!(!q.body.contains('?') && !q.body.contains("  "), "{:?}", q.body);
            assert_eq!(q.body.matches('.').count(), 1, "one sentence: {:?}", q.body);
            assert!(q.body.ends_with('.'));
        }
        for q in [Question::sign_out_device(Lang::Es), Question::sign_out_others(Lang::Es)] {
            assert!(q.body.contains("cuando se conect") && q.body.contains("no lo protege"), "{}", q.body);
        }
        assert_ne!(Question::confirm_pairing(Lang::Es, PairRole::Old), Question::confirm_pairing(Lang::Es, PairRole::New));
    }
}
