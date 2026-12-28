//! Creating or restoring a profile with a passkey kept on a phone or on a security key.
//!
//! The passkey answers one fixed input ([`PRF_INPUT`]) with 32 secret bytes (the WebAuthn PRF extension), always the
//! same ones, and the recovery phrase comes from them ([`crate::keys::Draft::from_passkey`]). [`RP_ID`], [`PRF_INPUT`]
//! and the derivation can never change: with any other value the same passkey gives another account.
//!
//! A security key is asked through Windows, with a domain of its own ([`security_key`]). All the rest is for phones.
//!
//! The core speaks to the phone by itself (CTAP 2.2 hybrid transport), in five parts: the QR code (`qr`), Bluetooth,
//! only to hear that the phone is near (`bluetooth`), the connection both sides meet in (`link`), its encryption
//! (`cable`), and what is asked and checked (`ctap`, over `cbor`). The webview shows the QR code and the steps
//! ([`Stage`]); the secret never leaves the core, and is in no error, log line or `Debug`.
//!
//! Only `bluetooth` and `security_key` depend on the system.

use std::fmt;
use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use ts_rs::TS;
use zeroize::Zeroizing;

use crate::crypto::random_bytes;

// Outside Windows only the tests hear anything.
#[cfg_attr(not(windows), allow(dead_code))]
mod bluetooth;
mod cable;
mod cbor;
mod ctap;
mod link;
mod qr;
pub mod security_key;

pub use bluetooth::{Availability, Radio, System, availability};
pub use cable::advert::ASSIGNED_DOMAINS;
pub use link::{Network, PROTOCOL};
pub use qr::QrImage;

/// The domain the passkeys of phones are created for (the WebAuthn relying party).
pub const RP_ID: &str = "passkey.nightmail-test.com";
/// The input every passkey is asked to evaluate, before WebAuthn's own hash of it (`ctap`).
pub const PRF_INPUT: &[u8] = b"nightmail/passkey/v1";
/// What the phone or the key shows for the app.
const APP_NAME: &str = "NightMail";

/// Where a passkey is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/", rename = "PasskeyDevice")]
pub enum Device {
    /// Any phone or tablet that scans the code.
    Phone,
    /// A security key.
    Key,
}

/// What can be asked for a passkey on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../desktop/src/bindings/", rename = "PasskeyDevices")]
pub struct Devices {
    pub phone: Availability,
    /// Whether this system can ask security keys, not whether one is connected.
    pub key: bool,
}

pub async fn devices() -> Devices {
    Devices { phone: availability().await, key: security_key::available() }
}

/// Why a request gave nothing. Never carries data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum PasskeyError {
    BluetoothOff,
    /// No Bluetooth, or one that cannot hear phones.
    NoBluetooth,
    /// Nobody scanned the code, or nobody confirmed on the phone or the key, in time.
    Expired,
    /// The code expired and this computer heard no Bluetooth at all.
    NoSignal,
    /// Refused on the phone, or the dialog for the key was closed or gave up (a wrong PIN too many times, a key taken out).
    Refused,
    /// The service both sides meet in could not be reached.
    NoNetwork,
    /// The profile goes through Tor and Tor is not ready.
    NoTor,
    /// The connection with the phone was cut: it lost its network, or its screen was closed.
    Disconnected,
    /// The phone or the passkey does not give a secret.
    NoPrf,
    /// The phone or the key has no passkey of this app.
    NoPasskey,
    /// A passkey of this domain that this app did not create.
    OtherKind,
    /// Windows still has the dialog of an earlier request open.
    Busy,
    /// Something other than a security key answered.
    NotAKey,
    /// The key cannot keep this passkey, or gives no secret.
    UnsuitableKey,
    /// The key has no room for another passkey.
    KeyFull,
    /// Cancelled here, or replaced by a newer request.
    Cancelled,
    /// Anything else: an answer that makes no sense, or a failure of the system.
    Failed,
}

impl From<cable::Broken> for PasskeyError {
    fn from(broken: cable::Broken) -> Self {
        log::warn!("[passkey] {}", broken.0);
        Self::Failed
    }
}

/// What the screen shows while a request goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "stage", rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/", rename = "PasskeyStage")]
pub enum Stage {
    /// Scan this code, good for `seconds`. It comes again, with another code, if a phone creates the passkey but only
    /// gives its secret when asked apart.
    Qr { image: QrImage, seconds: u32 },
    /// The code is still good, but the phone has not been heard for a while.
    Waiting { notice: Notice },
    /// The phone scanned the code and is near: connecting with it.
    Connecting,
    /// Confirm on the phone, within `seconds`.
    Confirm { seconds: u32 },
    /// Windows is about to open its own dialog, for the confirmation `step` of `steps` with a security key. `label`: what
    /// it calls the new passkey, when creating.
    Key { step: u32, steps: u32, label: Option<String>, seconds: u32 },
}

/// What is known when the phone takes long to be heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/", rename = "PasskeyNotice")]
pub enum Notice {
    /// This computer hears no Bluetooth at all.
    NothingHeard,
    /// It hears other devices, not the phone.
    PhoneNotHeard,
    /// A phone nearby answers another code.
    OtherCode,
}

/// The 32 bytes a passkey gives, from which the account comes. Boxed, so moving it leaves no copies behind, and wiped
/// when dropped.
pub struct PasskeySecret(Box<Zeroizing<[u8; SECRET_LENGTH]>>);

const SECRET_LENGTH: usize = 32;

impl PasskeySecret {
    /// A copy of `bytes`, or `None` if they are not exactly 32 or are all zero: what a faulty device could give, and
    /// anybody could work out that account.
    fn copy_from(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != SECRET_LENGTH || bytes.iter().all(|byte| *byte == 0) {
            return None;
        }
        let mut secret = Box::new(Zeroizing::new([0u8; SECRET_LENGTH]));
        secret.copy_from_slice(bytes);
        Some(Self(secret))
    }

    pub fn bytes(&self) -> &[u8; SECRET_LENGTH] {
        &self.0
    }
}

impl fmt::Debug for PasskeySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PasskeySecret(..)")
    }
}

/// The identifier of a passkey, given by the phone or the key. Not secret.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CredentialId(Vec<u8>);

// ---------- User identifier ----------

/// `version (1) ‖ random (16)`.
const USER_ID_VERSION: u8 = 1;
const USER_ID_LENGTH: usize = 17;

/// The identifier of a new passkey. The random part is essential: a password manager replaces a passkey by a new one
/// with the same domain and identifier, so a second profile would lose the first one's account.
fn new_user_id() -> [u8; USER_ID_LENGTH] {
    let mut id = random_bytes();
    id[0] = USER_ID_VERSION;
    id
}

fn is_ours(user_id: &[u8]) -> bool {
    user_id.len() == USER_ID_LENGTH && user_id[0] == USER_ID_VERSION
}

// ---------- The two requests ----------

/// Creates a passkey on a phone for a new profile, shown there as `name`, and gives its secret. One confirmation on the
/// phone; a second one, with another QR code, only if the phone does not give the secret while creating.
pub async fn create(
    name: &str,
    radio: &impl Radio,
    network: &impl Network,
    tell: impl Fn(Stage) + Sync,
) -> Result<PasskeySecret, PasskeyError> {
    let user_id = new_user_id();
    let created = link::ask(&ctap::create(&user_id, name), radio, network, &tell).await?;
    if let Some(secret) = created.secret {
        return Ok(secret);
    }
    log::info!("[passkey] created, but without its secret: asking for it apart");
    let read = link::ask(&ctap::read(Some(&created.credential)), radio, network, &tell).await?;
    if read.user_id.is_some_and(|id| id != user_id) {
        return Err(PasskeyError::OtherKind);
    }
    read.secret.ok_or(PasskeyError::NoPrf)
}

/// The secret of the passkey of an existing profile, picked by the user on the phone.
pub async fn read(
    radio: &impl Radio,
    network: &impl Network,
    tell: impl Fn(Stage) + Sync,
) -> Result<PasskeySecret, PasskeyError> {
    let read = link::ask(&ctap::read(None), radio, network, &tell).await?;
    if !read.user_id.is_some_and(|id| is_ours(&id)) {
        return Err(PasskeyError::OtherKind);
    }
    read.secret.ok_or(PasskeyError::NoPrf)
}

// ---------- One request at a time ----------

/// The request going on, if there is one. A new one takes the place of the last, which ends as cancelled: with two QR
/// codes alive, the phone could answer the one that is no longer on the screen, and Windows shows one dialog.
#[derive(Default)]
pub struct Requests(Mutex<Current>);

#[derive(Default)]
struct Current {
    number: u64,
    /// Dropping it stops the request.
    stop: Option<oneshot::Sender<()>>,
}

impl Requests {
    fn current(&self) -> MutexGuard<'_, Current> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `request` until it ends, [`Self::cancel`] or another request.
    pub async fn run<T, E: From<PasskeyError>>(&self, request: impl Future<Output = Result<T, E>>) -> Result<T, E> {
        let (stop, stopped) = oneshot::channel();
        let number = {
            let mut current = self.current();
            current.stop = Some(stop);
            current.number += 1;
            current.number
        };
        let ended = tokio::select! {
            biased;
            _ = stopped => return Err(PasskeyError::Cancelled.into()),
            ended = request => ended,
        };
        // Cancelled just as it ended: what it brought is no longer wanted.
        let mut current = self.current();
        if current.number != number || current.stop.take().is_none() {
            return Err(PasskeyError::Cancelled.into());
        }
        ended
    }

    /// Ends the request going on: its code, its listening and its connection. Without one, does nothing.
    pub fn cancel(&self) {
        self.current().stop = None;
    }
}

#[cfg(test)]
#[path = "passkey/tests.rs"]
pub mod tests;
