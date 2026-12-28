//! The passkey of a profile being created or restored ([`crate::passkey`]): asks the phone or the security key for
//! it and keeps the words that come out of its secret as a draft, saved afterwards like any other.

use std::time::Duration;

use tokio::time::Instant;

use super::{App, AppError, AppEvent, Origin, Result};
use crate::keys;
use crate::passkey::{self, Availability, Network, PasskeyError, PasskeySecret, Radio, Stage, security_key};
use crate::transport::{BaseUrl, Isolation, Transport, TransportError};

/// How long to wait for a Tor that is still connecting before showing the code: once the phone scans it, this computer
/// has to follow at once.
const TOR_WAIT: Duration = Duration::from_secs(10);

/// The way of the app's own connections, on a circuit of its own.
impl Network for Transport {
    type Stream = reqwest::Upgraded;

    async fn ready(&self) -> std::result::Result<(), PasskeyError> {
        // Any server that is not on this machine: only where Tor is matters.
        let anywhere = tunnel(passkey::ASSIGNED_DOMAINS[0])?;
        match tokio::time::timeout(TOR_WAIT, self.until_reachable(&anywhere)).await {
            Ok(()) if self.reachable(&anywhere).await => Ok(()),
            _ => Err(PasskeyError::NoTor),
        }
    }

    async fn open(&self, host: &str, path: &str) -> std::result::Result<reqwest::Upgraded, PasskeyError> {
        let opened = self.websocket(&tunnel(host)?, path, passkey::PROTOCOL, Isolation::Fresh).await;
        opened.map_err(|error| match error {
            TransportError::NoTor => PasskeyError::NoTor,
            _ => PasskeyError::NoNetwork,
        })
    }
}

fn tunnel(host: &str) -> std::result::Result<BaseUrl, PasskeyError> {
    BaseUrl::parse(&format!("https://{host}")).map_err(|_| PasskeyError::Failed)
}

impl App {
    /// Creates a passkey on the phone, shown there as `name`, and gives the draft of its words for
    /// [`App::create_seed`].
    pub async fn passkey_create(&self, name: &str) -> Result<u32> {
        self.create_with(name, &passkey::System, &*self.transport).await
    }

    /// Reads a passkey from the phone and gives the draft of its words for [`App::restore_draft`].
    pub async fn passkey_read(&self) -> Result<u32> {
        self.read_with(&passkey::System, &*self.transport).await
    }

    /// [`App::passkey_create`] on a security key, asked by Windows in a dialog over the window `parent` (its `HWND`).
    /// Needs neither the network nor Bluetooth. If the user picks a phone in that dialog, Windows connects to it by
    /// itself, outside Tor, and the answer is refused.
    pub async fn passkey_create_on_key(&self, parent: isize) -> Result<u32> {
        let request = security_key::create(parent, |stage| self.show(stage));
        self.ask(Origin::NewPasskey, async { Ok(()) }, request).await
    }

    /// [`App::passkey_read`] from a security key, as [`App::passkey_create_on_key`].
    pub async fn passkey_read_on_key(&self, parent: isize) -> Result<u32> {
        let request = security_key::read(parent, |stage| self.show(stage));
        self.ask(Origin::Existing, async { Ok(()) }, request).await
    }

    /// Stops the request going on, if there is one.
    pub fn passkey_cancel(&self) {
        self.passkeys.cancel();
    }

    async fn create_with(
        &self,
        name: &str,
        radio: &impl Radio,
        network: &impl Network,
    ) -> Result<u32> {
        let request = passkey::create(name, radio, network, |stage| self.show(stage));
        self.ask_phone(Origin::NewPasskey, radio, network, request).await
    }

    async fn read_with(
        &self,
        radio: &impl Radio,
        network: &impl Network,
    ) -> Result<u32> {
        let request = passkey::read(radio, network, |stage| self.show(stage));
        self.ask_phone(Origin::Existing, radio, network, request).await
    }

    fn show(&self, stage: Stage) {
        (self.sink)(AppEvent::Passkey { stage });
    }

    async fn ask_phone(
        &self,
        origin: Origin,
        radio: &impl Radio,
        network: &impl Network,
        request: impl Future<Output = std::result::Result<PasskeySecret, PasskeyError>>,
    ) -> Result<u32> {
        let before = async {
            match radio.availability().await {
                Availability::Ready => {}
                Availability::BluetoothOff => return Err(PasskeyError::BluetoothOff.into()),
                Availability::NoBluetooth | Availability::Unsupported => return Err(PasskeyError::NoBluetooth.into()),
            }
            Ok(network.ready().await?)
        };
        self.ask(origin, before, request).await
    }

    /// Runs `request`, after `before`, as the only one going on, and keeps the words of its secret as a draft.
    async fn ask(
        &self,
        origin: Origin,
        before: impl Future<Output = Result<()>>,
        request: impl Future<Output = std::result::Result<PasskeySecret, PasskeyError>>,
    ) -> Result<u32> {
        let started = Instant::now();
        let asked = self.passkeys.run(async {
            // Checked once the request can be stopped: closing the profile either stops it or is seen here.
            drop(self.new_seed_slot(|| self.seed_exists()).await?);
            before.await?;
            Ok::<_, AppError>(request.await?)
        });
        let asked = asked.await;
        let how = asked.as_ref().map_or_else(|error| format!("{error:?}"), |_| "done".into());
        log::info!("[passkey] ended after {} ms: {how}", started.elapsed().as_millis());
        let drafted = self.drafted(origin, keys::Draft::from_passkey(asked?.bytes()));
        let id = drafted.id;
        let mut held = self.draft();
        // Under the draft's lock: whoever closes the profile marks it first and then wipes the draft.
        if self.is_ending() {
            return Err(PasskeyError::Cancelled.into());
        }
        *held = Some(drafted);
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::tests::{build_app, make_app, private_tempdir, secret};
    use super::*;
    use crate::app::CoreError;
    use crate::passkey::tests::{SECRET, World};

    /// An app whose screen `phone` looks at.
    fn seen_by(phone: World, dir: &std::path::Path) -> (App, Arc<World>) {
        let phone = Arc::new(phone);
        let eyes = Arc::clone(&phone);
        let screen = move |event| {
            if let AppEvent::Passkey { stage } = event {
                eyes.tell(stage);
            }
        };
        (build_app(dir, Arc::new(screen)), phone)
    }

    fn failed(reason: PasskeyError) -> AppError {
        AppError::Core(CoreError::Passkey { reason })
    }

    /// A profile created with a passkey is restored with it: the same words, never shown as new ones on the way.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_profile_is_created_and_restored_with_the_same_passkey() {
        let words = keys::Draft::from_passkey(&SECRET).phrase();
        let dir = private_tempdir();
        let (app, phone) = seen_by(World::that_creates(), dir.path());
        let draft = app.create_with("Ana", &*phone, &*phone).await.unwrap();
        assert_eq!(phone.shown(), ["qr", "connecting", "confirm"]);
        let shape = serde_json::to_value(AppEvent::Passkey { stage: Stage::Connecting }).unwrap();
        assert_eq!(shape, serde_json::json!({ "kind": "passkey", "stage": { "stage": "connecting" } }));
        assert!(!app.may_copy_phrase(&words));
        let not_found = AppError::Core(CoreError::NotFound);
        assert_eq!(app.restore_draft(draft, secret("clave")).await.unwrap_err(), not_found);
        app.create_seed(draft, secret("clave")).await.unwrap();
        assert_eq!(app.reveal_seed(secret("clave")).await.unwrap().phrase, *words);
        assert!(!app.session().await.unwrap().recovery_pending().await.unwrap(), "a new profile");
        let refused = app.create_with("Ana", &*phone, &*phone).await;
        assert_eq!(refused.unwrap_err(), AppError::Core(CoreError::AlreadyUnlocked));
        app.shutdown().await;

        let dir = private_tempdir();
        let (app, phone) = seen_by(World::that_reads(), dir.path());
        let draft = app.read_with(&*phone, &*phone).await.unwrap();
        assert_eq!(app.create_seed(draft, secret("clave")).await.unwrap_err(), not_found);
        app.restore_draft(draft, secret("clave")).await.unwrap();
        assert_eq!(app.reveal_seed(secret("clave")).await.unwrap().phrase, *words);
        assert!(app.session().await.unwrap().recovery_pending().await.unwrap(), "its addresses are still to be found");
        app.shutdown().await;
    }

    /// New words asked for after a passkey was created are other words.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_words_of_a_passkey_are_never_given_as_new_words() {
        let dir = private_tempdir();
        let (app, phone) = seen_by(World::that_creates(), dir.path());
        let draft = app.create_with("Ana", &*phone, &*phone).await.unwrap();
        let new = app.draft_seed().await.unwrap();
        assert!(new.id != draft && new.phrase != *keys::Draft::from_passkey(&SECRET).phrase());
        assert_eq!(app.create_seed(draft, secret("clave")).await.unwrap_err(), AppError::Core(CoreError::NotFound));
        app.shutdown().await;
    }

    /// Without Tor, without Bluetooth or if the user says no, no code is shown, and a failure or closing the profile leaves no draft.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_that_fails_leaves_nothing() {
        let dir = private_tempdir();
        let (app, events) = make_app(dir.path());
        let no_tor = World::without_network(PasskeyError::NoTor);
        assert_eq!(app.create_with("Ana", &no_tor, &no_tor).await.unwrap_err(), failed(PasskeyError::NoTor));
        for (bluetooth, why) in [
            (Availability::BluetoothOff, PasskeyError::BluetoothOff),
            (Availability::NoBluetooth, PasskeyError::NoBluetooth),
            (Availability::Unsupported, PasskeyError::NoBluetooth),
        ] {
            let computer = World::with_bluetooth(bluetooth);
            let asked = app.create_with("Ana", &computer, &computer).await;
            assert_eq!(asked.unwrap_err(), failed(why));
        }
        assert!(events.lock().unwrap().is_empty(), "no code");
        let far = World::far_away();
        let closing = async {
            while events.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            app.shutdown().await;
        };
        let (asked, ()) = tokio::join!(app.read_with(&far, &far), closing);
        assert_eq!(asked.unwrap_err(), failed(PasskeyError::Cancelled));
        assert!(app.draft().is_none());
        let closed = app.read_with(&far, &far).await;
        assert_eq!(closed.unwrap_err(), AppError::Core(CoreError::NotUnlocked));
    }

    /// Without a window to go over nothing is asked, and a profile already open is seen before the key. No network, Tor or
    /// Bluetooth is looked at.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_security_key_goes_the_same_way_as_a_phone() {
        let dir = private_tempdir();
        let (app, events) = make_app(dir.path());
        assert_eq!(app.passkey_create_on_key(0).await.unwrap_err(), failed(PasskeyError::Failed));
        assert_eq!(app.passkey_read_on_key(0).await.unwrap_err(), failed(PasskeyError::Failed));
        assert!(app.draft().is_none() && events.lock().unwrap().is_empty());

        // A newer request, here of a phone, takes the place of the one of the key.
        let waiting = app.ask(Origin::NewPasskey, async { Ok(()) }, std::future::pending());
        let phone = World::without_network(PasskeyError::NoTor);
        let (replaced, newer) = tokio::join!(biased; waiting, app.read_with(&phone, &phone));
        assert_eq!(replaced.unwrap_err(), failed(PasskeyError::Cancelled));
        assert_eq!(newer.unwrap_err(), failed(PasskeyError::NoTor));

        app.create_seed_now(secret("clave")).await.unwrap();
        assert_eq!(app.passkey_create_on_key(0).await.unwrap_err(), AppError::Core(CoreError::AlreadyUnlocked));
        app.shutdown().await;
    }

    /// A Tor that is not connected is waited for a little, and then nothing is shown nor sent.
    #[tokio::test]
    async fn the_way_out_is_checked_before_showing_the_code() {
        let nowhere = std::net::SocketAddr::from(([127, 0, 0, 1], 9));
        for (connected, expected) in [(true, Ok(())), (false, Err(PasskeyError::NoTor))] {
            let (tor, network) = crate::tor::testing::tor(nowhere, connected).await;
            let config = crate::transport::TransportConfig::TOR;
            let transport = Transport::tor(Arc::clone(&tor), "profile-1", config).unwrap();
            tokio::time::pause();
            assert_eq!(transport.ready().await, expected);
            tokio::time::resume();
            assert!(network.connections.lock().unwrap().is_empty());
            tor.shutdown();
        }
    }
}
