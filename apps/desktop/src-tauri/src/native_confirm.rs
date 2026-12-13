//! Questions asked by the system itself, outside the webview.
//!
//! For what cannot be undone or takes the user's traffic off Tor, the core does not take the webview's word that the
//! user agreed: a script that got into the webview (a malicious npm dependency, say) could call the command directly.
//! Before acting, the core asks again with a dialog of the operating system (`MessageBoxW` on Windows, a GTK dialog on
//! Linux), which no script in the webview can see, fill in or press. The words are the core's own, in the language
//! the UI names (it cannot change what they say), and "No" is the default answer (Enter and Esc decline).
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
    pub title: &'static str,
    pub body: &'static str,
    pub yes: &'static str,
    pub no: &'static str,
}

impl Question {
    /// Before connecting the open profile without Tor: what it costs, for good.
    pub fn without_tor(lang: Lang) -> Self {
        match lang {
            Lang::Es => Question {
                title: "NightMail: ¿conectar sin Tor?",
                body: "Sin Tor, el servidor de NightMail verá que TODAS las direcciones de este perfil se conectan desde \
                       el mismo sitio. Sabrá que son de la misma persona y desde dónde te conectas. Esto no se puede \
                       deshacer: tus direcciones quedarán unidas para siempre ante el servidor.\n\n\
                       Si Tor no conecta en esta red, prueba antes con los puentes de Tor (Ajustes).\n\n\
                       ¿Conectar este perfil sin Tor hasta que Tor conecte?",
                yes: "Conectar sin Tor",
                no: "No",
            },
            Lang::En => Question {
                title: "NightMail: connect without Tor?",
                body: "Without Tor, the NightMail server will see ALL the addresses of this profile connect from the \
                       same place. It will know they belong to the same person, and where you connect from. This \
                       cannot be undone: your addresses stay linked for good in the server's eyes.\n\n\
                       If Tor does not connect on this network, try Tor bridges first (Settings).\n\n\
                       Connect this profile without Tor until Tor connects?",
                yes: "Connect without Tor",
                no: "No",
            },
        }
    }

    /// Before abandoning an address for good.
    pub fn abandon_address(lang: Lang) -> Self {
        match lang {
            Lang::Es => Question {
                title: "NightMail: ¿abandonar la dirección?",
                body: "La dirección dejará de recibir correo en esta app y no se puede recuperar.\n\n\
                       ¿Abandonarla?",
                yes: "Abandonar",
                no: "No",
            },
            Lang::En => Question {
                title: "NightMail: abandon the address?",
                body: "The address will stop receiving mail in this app, and it cannot be recovered.\n\nAbandon it?",
                yes: "Abandon",
                no: "No",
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
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNO, MessageBoxW,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub async fn ask(window: &WebviewWindow, question: Question) -> Answer {
        // The handle crosses to the blocking thread as a number; the box is modal to the window (it disables it).
        let owner = window.hwnd().map_or(0, |hwnd| hwnd.0 as isize);
        // `MessageBoxW` has no custom button labels: the body ends with the question, answered Yes or No.
        let text = format!("{}\n\n({} / {})", question.body, question.yes, question.no);
        let answer = tokio::task::spawn_blocking(move || {
            let (title, body) = (wide(question.title), wide(&text));
            // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call; `owner` is the window's handle or
            // null. "No" is the default button (MB_DEFBUTTON2).
            unsafe {
                MessageBoxW(
                    owner as _,
                    body.as_ptr(),
                    title.as_ptr(),
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
                )
            }
        })
        .await;
        match answer {
            Ok(IDYES) => Answer::Yes,
            _ => Answer::No,
        }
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
                question.title,
            );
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
            assert!(![q.title, q.body, q.yes, q.no].iter().any(|text| text.trim().is_empty()), "{q:?}");
            assert!(!q.body.contains("  "), "no stray indentation in the text: {:?}", q.body);
        }
    }
}
