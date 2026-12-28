//! The passkey of a profile on a security key (USB, NFC or smart card), asked for through Windows (`webauthn.dll`).
//!
//! Windows keeps security keys for itself: a program without privileges reaches them only through this library, which
//! shows its own dialog, asks for the PIN there and never says it here.
//!
//! Three rules hold here. The passkeys of security keys have a domain of their own ([`KEY_RP_ID`]), because Windows can
//! offer a phone even when told that only a key will do: a passkey created on a phone by [`super::create`] can never
//! answer. A passkey that was not created on a security key is refused before its secret is asked for. And the secret is
//! asked for only by reading, never while creating.
//!
//! The call blocks until Windows closes its dialog, so it runs on a thread of its own. Windows may leave the dialog
//! open after a request is cancelled: whatever it brings is dropped, and a new request waits a moment for it to close
//! and then ends as [`PasskeyError::Busy`].
//!
//! The library is loaded when it is first needed, so the app also starts on a Windows without it.
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};

use super::{APP_NAME, CredentialId, PasskeyError, PasskeySecret, Stage, USER_ID_LENGTH, is_ours, new_user_id};

/// The domain of the passkeys kept on security keys. Like [`super::RP_ID`], it can never change.
pub const KEY_RP_ID: &str = "key.nightmail-test.com";
/// How long Windows is told to wait for each confirmation. It takes it as guidance.
const TIME_LIMIT: Duration = Duration::from_secs(120);
/// How much longer Windows has to answer by itself before its dialog is left behind.
const GRACE: Duration = Duration::from_secs(15);
/// How long a request waits for the dialog of the one before it, just cancelled, to close.
const CLOSING: Duration = Duration::from_secs(2);

/// `WEBAUTHN_CTAP_TRANSPORT_*`: how the passkey answered. Bluetooth is not among them: phones use it too.
const USB: u32 = 0x01;
const NFC: u32 = 0x02;
const SMART_CARD: u32 = 0x40;

/// Flags of the authenticator data.
const USER_PRESENT: u8 = 1;
const USER_VERIFIED: u8 = 1 << 2;

/// Whether this system can ask a security key. It does not say whether there is one.
pub fn available() -> bool {
    system::available()
}

/// Creates a passkey for a new profile on a security key and gives its secret. Two confirmations, each with the PIN and
/// a touch: Windows gives the secret only when the passkey is used. `parent` is the handle (`HWND`) of the window the
/// dialog goes over.
///
/// Dropping the future cancels the request.
pub async fn create(parent: isize, tell: impl Fn(Stage) + Sync) -> Result<PasskeySecret, PasskeyError> {
    ready(parent)?;
    let user_id = new_user_id();
    let label = label(&user_id);
    tell(step(1, 2, Some(label.clone())));
    let name = label.clone();
    let created = ask(move |cancellation| system::create(parent, user_id, &name, cancellation)).await?;
    check_created(&created)?;
    tell(step(2, 2, Some(label)));
    ask(move |cancellation| system::read(parent, Some(&created), cancellation)).await
}

/// The secret of the passkey of an existing profile, picked by the user in the dialog if the key has several.
///
/// Dropping the future cancels the request.
pub async fn read(parent: isize, tell: impl Fn(Stage) + Sync) -> Result<PasskeySecret, PasskeyError> {
    ready(parent)?;
    tell(step(1, 1, None));
    ask(move |cancellation| system::read(parent, None, cancellation)).await
}

fn step(step: u32, steps: u32, label: Option<String>) -> Stage {
    Stage::Key { step, steps, label, seconds: TIME_LIMIT.as_secs() as u32 }
}

fn ready(parent: isize) -> Result<(), PasskeyError> {
    if !available() {
        return Err(PasskeyError::Failed);
    }
    // Without a window of ours the dialog could open behind the app.
    if parent == 0 { Err(PasskeyError::Failed) } else { Ok(()) }
}

/// What the passkey is called on the key and in Windows' dialogs. Not the name of the profile, which only this app
/// knows: four digits of the random identifier, which the key keeps next to it anyway, tell two profiles apart.
fn label(user_id: &[u8; USER_ID_LENGTH]) -> String {
    format!("{APP_NAME} {:02X}{:02X}", user_id[1], user_id[2])
}

// ---------- What is checked ----------

/// A passkey just created.
struct Created {
    credential: CredentialId,
    user_id: [u8; USER_ID_LENGTH],
    transport: u32,
    /// Whether it can give a secret.
    gives_secret: bool,
}

/// What Windows brings from a passkey that was used, as it stands in its memory.
struct Answer<'a> {
    authenticator_data: &'a [u8],
    credential: &'a [u8],
    /// Empty if the key did not say it.
    user_id: &'a [u8],
    secret: Option<&'a [u8]>,
    transport: u32,
}

/// Exactly one known transport of a security key, and no other bit.
fn is_security_key(transport: u32) -> bool {
    matches!(transport, USB | NFC | SMART_CARD)
}

fn check_created(created: &Created) -> Result<(), PasskeyError> {
    if !is_security_key(created.transport) {
        return Err(PasskeyError::NotAKey);
    }
    if !created.gives_secret {
        return Err(PasskeyError::UnsuitableKey);
    }
    if created.credential.0.is_empty() { Err(PasskeyError::Failed) } else { Ok(()) }
}

/// The secret in `answer`, which has to come from the passkey `created`, or from any one of this app.
fn check_answer(answer: &Answer, created: Option<&Created>) -> Result<PasskeySecret, PasskeyError> {
    if !is_security_key(answer.transport) {
        return Err(PasskeyError::NotAKey);
    }
    // rpIdHash (32) ‖ flags (1) ‖ counter (4).
    let data = answer.authenticator_data;
    if data.len() < 37 || data[..32] != Sha256::digest(KEY_RP_ID)[..] {
        log::warn!("[passkey] the answer of the key is not for this domain");
        return Err(PasskeyError::Failed);
    }
    // A key keeps two secrets for each passkey and picks one by whether it verified the user.
    if data[32] & (USER_PRESENT | USER_VERIFIED) != USER_PRESENT | USER_VERIFIED {
        log::warn!("[passkey] the key did not verify the user");
        return Err(PasskeyError::Failed);
    }
    let expected = match created {
        // Asked for one passkey in particular, a key may leave out its identifier.
        Some(created) => {
            answer.credential == created.credential.0
                && (answer.user_id.is_empty() || answer.user_id == created.user_id)
        }
        None => is_ours(answer.user_id),
    };
    if !expected {
        return Err(PasskeyError::OtherKind);
    }
    let secret = answer.secret.ok_or(PasskeyError::UnsuitableKey)?;
    PasskeySecret::copy_from(secret).ok_or(PasskeyError::Failed)
}

/// What the codes of `WebAuthNGetErrorName` mean here.
fn error_from(code: u32) -> PasskeyError {
    match code {
        // ERROR_TIMEOUT.
        0x8007_05b4 => PasskeyError::Expired,
        // ERROR_CANCELLED, NTE_USER_CANCELLED, NTE_DEVICE_NOT_FOUND.
        0x8007_04c7 | 0x8009_0036 | 0x8009_0035 => PasskeyError::Refused,
        // NTE_NOT_FOUND.
        0x8009_0011 => PasskeyError::NoPasskey,
        // NTE_TOKEN_KEYSET_STORAGE_FULL.
        0x8009_0023 => PasskeyError::KeyFull,
        // ERROR_NOT_SUPPORTED, NTE_NOT_SUPPORTED.
        0x8007_0032 | 0x8009_0029 => PasskeyError::UnsuitableKey,
        _ => PasskeyError::Failed,
    }
}

// ---------- One dialog at a time ----------

/// Whether a call to Windows has not returned yet.
static DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

/// Held while Windows may have a dialog open.
struct Turn(&'static AtomicBool);

impl Turn {
    fn take(open: &'static AtomicBool) -> Option<Self> {
        // Made only if it was free: dropping one frees it.
        (!open.swap(true, Ordering::AcqRel)).then(|| Self(open))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The turn of a request, once the dialog of one just cancelled has closed.
async fn turn(open: &'static AtomicBool) -> Result<Turn, PasskeyError> {
    let until = Instant::now() + CLOSING;
    loop {
        if let Some(turn) = Turn::take(open) {
            return Ok(turn);
        }
        if Instant::now() >= until {
            return Err(PasskeyError::Busy);
        }
        sleep(Duration::from_millis(50)).await;
    }
}

/// Cancels the request when dropped, unless it already ended.
struct CancelOnDrop<C: FnMut()> {
    cancel: C,
    left: Arc<AtomicBool>,
    ended: bool,
}

impl<C: FnMut()> Drop for CancelOnDrop<C> {
    fn drop(&mut self) {
        if !self.ended {
            self.left.store(true, Ordering::Release);
            (self.cancel)();
        }
    }
}

async fn ask<T: Send + 'static>(
    request: impl FnOnce(system::Cancellation) -> Result<T, PasskeyError> + Send + 'static,
) -> Result<T, PasskeyError> {
    let cancellation = system::Cancellation::new()?;
    let cancel = move || cancellation.cancel();
    off_thread(&DIALOG_OPEN, TIME_LIMIT + GRACE, cancel, move || request(cancellation)).await
}

/// Runs `request`, which blocks, on a thread of its own: at closing, the runtime waits for the threads it lends, and
/// this one ends only when the dialog is closed.
async fn off_thread<T: Send + 'static>(
    open: &'static AtomicBool,
    patience: Duration,
    cancel: impl FnMut(),
    request: impl FnOnce() -> Result<T, PasskeyError> + Send + 'static,
) -> Result<T, PasskeyError> {
    let turn = turn(open).await?;
    let left = Arc::new(AtomicBool::new(false));
    let mut guard = CancelOnDrop { cancel, left: Arc::clone(&left), ended: false };
    let (send, ended) = oneshot::channel();
    let thread = std::thread::Builder::new().name("security-key".into()).spawn(move || {
        // Cancelling does nothing to a call that has not begun.
        let result = if left.load(Ordering::Acquire) { Err(PasskeyError::Refused) } else { request() };
        drop(turn);
        // If nobody waits any more, the result, with its secret, is wiped here.
        let _ = send.send(result);
    });
    if thread.is_err() {
        guard.ended = true;
        return Err(PasskeyError::Failed);
    }
    match timeout(patience, ended).await {
        Ok(result) => {
            guard.ended = true;
            result.unwrap_or(Err(PasskeyError::Failed))
        }
        Err(_) => Err(PasskeyError::Expired),
    }
}

// ---------- Windows ----------

#[cfg(windows)]
mod system {
    use std::ffi::c_void;
    use std::ptr::{NonNull, null_mut};
    use std::sync::OnceLock;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::Networking::WindowsWebServices::*;
    use windows::core::{BOOL, Error, GUID, HRESULT, HSTRING, PCWSTR, w};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use zeroize::Zeroize;

    use super::super::PRF_INPUT;
    use super::*;
    use crate::crypto::random_bytes;

    /// The first version that says how a passkey answered when it is read.
    const OLDEST_VERSION: u32 = 6;
    /// The first version that takes hints, and the newest one whose options are written below.
    const HINTS_VERSION: u32 = 8;
    /// `WEBAUTHN_CREDENTIAL_HINT_SECURITY_KEY`: opens the dialog on the security key.
    const ONLY_KEYS: PCWSTR = w!("security-key");
    /// Algorithms offered for the passkey's own key, which the app never uses: ES256 and RS256.
    const ALGORITHMS: [i32; 2] = [-7, -257];

    /// `WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS`, version 8.
    #[repr(C)]
    struct CreateOptions {
        base: WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS,
        /// An input for the PRF while creating. Never used.
        prf_input: *mut WEBAUTHN_HMAC_SECRET_SALT,
        hint_count: u32,
        hints: *const PCWSTR,
        third_party_payment: BOOL,
    }

    /// `WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS`, version 8.
    #[repr(C)]
    struct ReadOptions {
        base: WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS,
        hint_count: u32,
        hints: *const PCWSTR,
    }

    /// `WEBAUTHN_ASSERTION`, version 6. Windows may give an older one, which is shorter: a field is read only after
    /// looking at the version, and never through a reference to the whole.
    #[repr(C)]
    struct Assertion {
        base: WEBAUTHN_ASSERTION,
        client_json_length: u32,
        client_json: *mut u8,
        response_json_length: u32,
        response_json: *mut u8,
    }

    type Exported = unsafe extern "system" fn() -> isize;
    type Version = unsafe extern "system" fn() -> u32;
    type NewCancellation = unsafe extern "system" fn(*mut GUID) -> HRESULT;
    type Cancel = unsafe extern "system" fn(*const GUID) -> HRESULT;
    type Make = unsafe extern "system" fn(
        HWND,
        *const WEBAUTHN_RP_ENTITY_INFORMATION,
        *const WEBAUTHN_USER_ENTITY_INFORMATION,
        *const WEBAUTHN_COSE_CREDENTIAL_PARAMETERS,
        *const WEBAUTHN_CLIENT_DATA,
        *const CreateOptions,
        *mut *mut WEBAUTHN_CREDENTIAL_ATTESTATION,
    ) -> HRESULT;
    type Get = unsafe extern "system" fn(
        HWND,
        PCWSTR,
        *const WEBAUTHN_CLIENT_DATA,
        *const ReadOptions,
        *mut *mut Assertion,
    ) -> HRESULT;
    type FreeMade = unsafe extern "system" fn(*const WEBAUTHN_CREDENTIAL_ATTESTATION);
    type FreeGiven = unsafe extern "system" fn(*const Assertion);

    /// The functions of `webauthn.dll`, which stays loaded.
    struct Library {
        /// What it says of itself, at least [`OLDEST_VERSION`].
        version: u32,
        new_cancellation: NewCancellation,
        cancel: Cancel,
        make: Make,
        get: Get,
        free_made: FreeMade,
        free_given: FreeGiven,
    }

    impl Library {
        /// Only the one in the system's own folder. `None` if it is missing, or too old.
        fn load() -> Option<Self> {
            let name = w!("webauthn.dll");
            // SAFETY: the name ends in zero.
            let module = unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            if module.is_null() {
                return None;
            }
            // SAFETY: the module is never unloaded, and each function has the type `webauthn.h` gives it (the options and
            // the assertion are written above, up to the versions this file uses).
            unsafe {
                let find = |name: &std::ffi::CStr| GetProcAddress(module, name.as_ptr().cast());
                let version = std::mem::transmute::<Exported, Version>(find(c"WebAuthNGetApiVersionNumber")?)();
                if version < OLDEST_VERSION {
                    return None;
                }
                Some(Self {
                    version,
                    new_cancellation: std::mem::transmute::<Exported, NewCancellation>(find(
                        c"WebAuthNGetCancellationId",
                    )?),
                    cancel: std::mem::transmute::<Exported, Cancel>(find(c"WebAuthNCancelCurrentOperation")?),
                    make: std::mem::transmute::<Exported, Make>(find(c"WebAuthNAuthenticatorMakeCredential")?),
                    get: std::mem::transmute::<Exported, Get>(find(c"WebAuthNAuthenticatorGetAssertion")?),
                    free_made: std::mem::transmute::<Exported, FreeMade>(find(c"WebAuthNFreeCredentialAttestation")?),
                    free_given: std::mem::transmute::<Exported, FreeGiven>(find(c"WebAuthNFreeAssertion")?),
                })
            }
        }
    }

    fn library() -> Option<&'static Library> {
        static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
        LIBRARY.get_or_init(Library::load).as_ref()
    }

    pub fn available() -> bool {
        library().is_some()
    }

    /// The options are the same in all these versions, plus fields at the end.
    fn options_version(api: u32) -> u32 {
        api.min(HINTS_VERSION)
    }

    /// Names one request, to cancel it.
    #[derive(Clone, Copy)]
    pub struct Cancellation(GUID);

    impl Cancellation {
        pub fn new() -> Result<Self, PasskeyError> {
            let library = library().ok_or(PasskeyError::Failed)?;
            let mut id = GUID::zeroed();
            // SAFETY: writes one identifier.
            unsafe { (library.new_cancellation)(&mut id) }.ok().map_err(failed)?;
            Ok(Self(id))
        }

        pub fn cancel(&self) {
            let Some(library) = library() else { return };
            // SAFETY: the identifier lives through the call.
            if let Err(error) = unsafe { (library.cancel)(&self.0) }.ok() {
                log::warn!("[passkey] the dialog could not be cancelled: {:#010x}", error.code().0);
            }
        }
    }

    fn failed(error: Error) -> PasskeyError {
        log::warn!("[passkey] Windows answered {:#010x}", error.code().0);
        error_from(error.code().0 as u32)
    }

    /// What the passkey signs. Nobody checks the signature, so the challenge is only random.
    fn client_json(kind: &str) -> Vec<u8> {
        let challenge = hex::encode(random_bytes::<32>());
        format!(r#"{{"type":"{kind}","challenge":"{challenge}","origin":"https://{KEY_RP_ID}","crossOrigin":false}}"#)
            .into_bytes()
    }

    fn client_data(json: &mut [u8]) -> WEBAUTHN_CLIENT_DATA {
        WEBAUTHN_CLIENT_DATA {
            dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: json.len() as u32,
            pbClientDataJSON: json.as_mut_ptr(),
            pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        }
    }

    /// The extension that asks for a passkey with a secret. `bEnablePrf` alone does not reach a security key.
    fn hmac_secret(yes: &mut BOOL) -> WEBAUTHN_EXTENSION {
        WEBAUTHN_EXTENSION {
            pwszExtensionIdentifier: WEBAUTHN_EXTENSIONS_IDENTIFIER_HMAC_SECRET,
            cbExtension: size_of::<BOOL>() as u32,
            pvExtension: (&raw mut *yes).cast(),
        }
    }

    fn create_options(
        version: u32,
        cancellation: &mut GUID,
        extension: &mut WEBAUTHN_EXTENSION,
        hints: &[PCWSTR],
    ) -> CreateOptions {
        CreateOptions {
            base: WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS {
                dwVersion: version,
                dwTimeoutMilliseconds: TIME_LIMIT.as_millis() as u32,
                Extensions: WEBAUTHN_EXTENSIONS { cExtensions: 1, pExtensions: extension },
                dwAuthenticatorAttachment: WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM,
                bRequireResidentKey: true.into(),
                dwUserVerificationRequirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
                dwAttestationConveyancePreference: WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE,
                pCancellationId: cancellation,
                bEnablePrf: true.into(),
                ..Default::default()
            },
            prf_input: null_mut(),
            hint_count: hints.len() as u32,
            hints: hints.as_ptr(),
            third_party_payment: false.into(),
        }
    }

    /// Without `allowed`, any passkey of the domain that the key keeps. No flags: Windows itself hashes the input of the
    /// PRF, as WebAuthn defines it.
    fn read_options(
        version: u32,
        cancellation: &mut GUID,
        allowed: Option<&mut WEBAUTHN_CREDENTIAL_LIST>,
        inputs: &mut WEBAUTHN_HMAC_SECRET_SALT_VALUES,
        hints: &[PCWSTR],
    ) -> ReadOptions {
        ReadOptions {
            base: WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS {
                dwVersion: version,
                dwTimeoutMilliseconds: TIME_LIMIT.as_millis() as u32,
                dwAuthenticatorAttachment: WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM,
                dwUserVerificationRequirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
                pCancellationId: cancellation,
                pAllowCredentialList: allowed.map_or(null_mut(), |allowed| allowed),
                pHmacSecretSaltValues: inputs,
                ..Default::default()
            },
            hint_count: hints.len() as u32,
            hints: hints.as_ptr(),
        }
    }

    /// Blocks until Windows closes its dialog.
    pub fn create(
        parent: isize,
        mut user_id: [u8; USER_ID_LENGTH],
        label: &str,
        mut cancellation: Cancellation,
    ) -> Result<Created, PasskeyError> {
        let library = library().ok_or(PasskeyError::Failed)?;
        let (domain, app, label) = (HSTRING::from(KEY_RP_ID), HSTRING::from(APP_NAME), HSTRING::from(label));
        let party = WEBAUTHN_RP_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_RP_ENTITY_INFORMATION_CURRENT_VERSION,
            pwszId: PCWSTR(domain.as_ptr()),
            pwszName: PCWSTR(app.as_ptr()),
            pwszIcon: PCWSTR::null(),
        };
        let user = WEBAUTHN_USER_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_USER_ENTITY_INFORMATION_CURRENT_VERSION,
            cbId: user_id.len() as u32,
            pbId: user_id.as_mut_ptr(),
            pwszName: PCWSTR(label.as_ptr()),
            pwszIcon: PCWSTR::null(),
            pwszDisplayName: PCWSTR(label.as_ptr()),
        };
        let mut algorithms = ALGORITHMS.map(|algorithm| WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
            dwVersion: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
            lAlg: algorithm,
        });
        let algorithms = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
            cCredentialParameters: algorithms.len() as u32,
            pCredentialParameters: algorithms.as_mut_ptr(),
        };
        let mut json = client_json("webauthn.create");
        let client = client_data(&mut json);
        let mut yes = BOOL::from(true);
        let mut extension = hmac_secret(&mut yes);
        let hints = [ONLY_KEYS];
        let options = create_options(options_version(library.version), &mut cancellation.0, &mut extension, &hints);
        let window = HWND(parent as *mut c_void);
        let mut made = null_mut();
        // SAFETY: every pointer is to a local of this function, which outlives the call, and `options` has all the
        // fields of the version it says.
        let called = unsafe { (library.make)(window, &party, &user, &algorithms, &client, &options, &mut made) };
        called.ok().map_err(failed)?;
        let made = NonNull::new(made).ok_or(PasskeyError::Failed)?;
        // SAFETY: Windows gave it, and it is freed only below.
        let created = unsafe { read_created(made.as_ptr(), user_id) };
        // SAFETY: given by the call above, and not used again.
        unsafe { (library.free_made)(made.as_ptr()) };
        Ok(created)
    }

    /// # Safety
    /// `made` is a structure of the version it says.
    unsafe fn read_created(made: *const WEBAUTHN_CREDENTIAL_ATTESTATION, user_id: [u8; USER_ID_LENGTH]) -> Created {
        // SAFETY: the fields of each version are there from that version on. A copy of each is taken, never a reference
        // to the whole, which may be shorter than its type.
        unsafe {
            let version = (*made).dwVersion;
            let extension = version >= 2 && says_hmac_secret(&(*made).Extensions);
            Created {
                credential: CredentialId(bytes((*made).pbCredentialId, (*made).cbCredentialId).to_vec()),
                user_id,
                transport: if version >= 3 { (*made).dwUsedTransport } else { 0 },
                // With a security key it is the extension that says it: `bPrfEnabled` may stay false.
                gives_secret: extension || (version >= 5 && (*made).bPrfEnabled.as_bool()),
            }
        }
    }

    /// Whether Windows gives back the extension [`hmac_secret`] as true.
    ///
    /// # Safety
    /// `extensions` describes valid memory, as Windows gives it.
    unsafe fn says_hmac_secret(extensions: &WEBAUTHN_EXTENSIONS) -> bool {
        if extensions.pExtensions.is_null() {
            return false;
        }
        // SAFETY: not null, and as many as it says.
        let all = unsafe { std::slice::from_raw_parts(extensions.pExtensions, extensions.cExtensions as usize) };
        all.iter().any(|extension| {
            let name = extension.pwszExtensionIdentifier;
            // SAFETY: both names end in zero.
            let ours =
                !name.is_null() && unsafe { name.as_wide() == WEBAUTHN_EXTENSIONS_IDENTIFIER_HMAC_SECRET.as_wide() };
            ours && extension.cbExtension as usize == size_of::<BOOL>()
                && !extension.pvExtension.is_null()
                // SAFETY: not null, with the size of a BOOL.
                && unsafe { extension.pvExtension.cast::<BOOL>().read_unaligned() }.as_bool()
        })
    }

    /// The secret of the passkey `created`, or of the one the user picks. Blocks until Windows closes its dialog.
    pub fn read(
        parent: isize,
        created: Option<&Created>,
        mut cancellation: Cancellation,
    ) -> Result<PasskeySecret, PasskeyError> {
        let library = library().ok_or(PasskeyError::Failed)?;
        let mut id = created.map(|created| created.credential.0.clone()).unwrap_or_default();
        let mut only = WEBAUTHN_CREDENTIAL_EX {
            dwVersion: WEBAUTHN_CREDENTIAL_EX_CURRENT_VERSION,
            cbId: id.len() as u32,
            pbId: id.as_mut_ptr(),
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
            dwTransports: created.map_or(0, |created| created.transport),
        };
        let mut list = [&raw mut only];
        let mut allowed = WEBAUTHN_CREDENTIAL_LIST { cCredentials: 1, ppCredentials: list.as_mut_ptr() };
        let mut prf_input = PRF_INPUT.to_vec();
        let mut first = WEBAUTHN_HMAC_SECRET_SALT {
            cbFirst: prf_input.len() as u32,
            pbFirst: prf_input.as_mut_ptr(),
            ..Default::default()
        };
        let mut inputs = WEBAUTHN_HMAC_SECRET_SALT_VALUES { pGlobalHmacSalt: &mut first, ..Default::default() };
        let mut json = client_json("webauthn.get");
        let client = client_data(&mut json);
        let hints = [ONLY_KEYS];
        let allowed = created.is_some().then_some(&mut allowed);
        let options = read_options(options_version(library.version), &mut cancellation.0, allowed, &mut inputs, &hints);
        let (window, domain) = (HWND(parent as *mut c_void), HSTRING::from(KEY_RP_ID));
        let mut given = null_mut();
        // SAFETY: every pointer is to a local of this function, which outlives the call, and `options` has all the
        // fields of the version it says.
        let called = unsafe { (library.get)(window, PCWSTR(domain.as_ptr()), &client, &options, &mut given) };
        // Before looking at how it went, so whatever there is gets wiped.
        let given = NonNull::new(given).map(|given| Given(given, library.free_given));
        called.ok().map_err(failed)?;
        let given = given.ok_or(PasskeyError::Failed)?;
        // SAFETY: Windows gave it, and it lives until `given` is dropped, after the answer.
        check_answer(&unsafe { answer(given.0.as_ptr()) }, created)
    }

    /// What Windows gave when reading: wiped and given back when dropped, whatever happened with it.
    struct Given(NonNull<Assertion>, FreeGiven);

    impl Drop for Given {
        fn drop(&mut self) {
            // SAFETY: Windows gave it, nothing borrows it any more, and it is not used again.
            unsafe {
                wipe(self.0.as_ptr());
                (self.1)(self.0.as_ptr());
            }
        }
    }

    /// # Safety
    /// `given` is a structure of the version it says, and lives as long as the answer.
    unsafe fn answer<'a>(given: *const Assertion) -> Answer<'a> {
        // SAFETY: the fields of each version are there from that version on.
        unsafe {
            let base = &raw const (*given).base;
            let version = (*base).dwVersion;
            let secret = if version >= 3 { (*base).pHmacSecret } else { null_mut() };
            Answer {
                authenticator_data: bytes((*base).pbAuthenticatorData, (*base).cbAuthenticatorData),
                credential: bytes((*base).Credential.pbId, (*base).Credential.cbId),
                user_id: bytes((*base).pbUserId, (*base).cbUserId),
                secret: (!secret.is_null() && !(*secret).pbFirst.is_null())
                    .then(|| bytes((*secret).pbFirst, (*secret).cbFirst)),
                transport: if version >= 4 { (*base).dwUsedTransport } else { 0 },
            }
        }
    }

    /// Zeroes everything in `given` that holds the secret or may hold it: the secret itself, the outputs of the
    /// extensions and the whole answer as JSON.
    ///
    /// # Safety
    /// `given` is a structure of the version it says, and nothing borrows its buffers.
    unsafe fn wipe(given: *mut Assertion) {
        // SAFETY: the fields of each version are there from that version on.
        unsafe {
            let base = &raw mut (*given).base;
            let version = (*base).dwVersion;
            if version >= 3 && !(*base).pHmacSecret.is_null() {
                let secret = (*base).pHmacSecret;
                wipe_bytes((*secret).pbFirst, (*secret).cbFirst);
                wipe_bytes((*secret).pbSecond, (*secret).cbSecond);
            }
            if version >= 5 {
                wipe_bytes((*base).pbUnsignedExtensionOutputs, (*base).cbUnsignedExtensionOutputs);
            }
            if version >= 6 {
                wipe_bytes((*given).response_json, (*given).response_json_length);
            }
        }
    }

    /// # Safety
    /// `start` is null or has `length` bytes that nothing borrows.
    unsafe fn wipe_bytes(start: *mut u8, length: u32) {
        if !start.is_null() {
            // SAFETY: as the caller says.
            unsafe { std::slice::from_raw_parts_mut(start, length as usize) }.zeroize();
        }
    }

    /// # Safety
    /// `start` is null or has `length` bytes, which live as long as the result.
    unsafe fn bytes<'a>(start: *const u8, length: u32) -> &'a [u8] {
        if start.is_null() {
            return &[];
        }
        // SAFETY: as the caller says.
        unsafe { std::slice::from_raw_parts(start, length as usize) }
    }

    #[cfg(test)]
    mod tests {
        use std::mem::offset_of;

        use super::*;

        /// The positions the C compiler gives with Microsoft's `webauthn.h`, on 64 bits.
        #[test]
        fn the_new_fields_are_where_windows_looks_for_them() {
            let create = (offset_of!(CreateOptions, prf_input), offset_of!(CreateOptions, hint_count));
            assert_eq!(create, (128, 136));
            assert_eq!((offset_of!(CreateOptions, hints), offset_of!(CreateOptions, third_party_payment)), (144, 152));
            assert_eq!((offset_of!(ReadOptions, hint_count), offset_of!(ReadOptions, hints)), (144, 152));
            let json = (offset_of!(Assertion, client_json_length), offset_of!(Assertion, client_json));
            assert_eq!(json, (136, 144));
            let response = (offset_of!(Assertion, response_json_length), offset_of!(Assertion, response_json));
            assert_eq!(response, (152, 160));
        }

        #[test]
        fn creating_asks_for_a_passkey_with_a_secret_on_a_key() {
            assert_eq!([6, 7, 8, 9, 12].map(options_version), [6, 7, 8, 8, 8]);
            let mut cancellation = GUID::from_u128(7);
            let mut yes = BOOL::from(true);
            let mut extension = hmac_secret(&mut yes);
            let hints = [ONLY_KEYS];
            let options = create_options(8, &mut cancellation, &mut extension, &hints);
            let base = &options.base;
            assert_eq!((base.dwVersion, base.dwTimeoutMilliseconds, base.dwAuthenticatorAttachment), (8, 120_000, 2));
            assert!(base.bRequireResidentKey.as_bool() && base.bEnablePrf.as_bool());
            assert_eq!(base.dwUserVerificationRequirement, WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED);
            assert_eq!(base.pCancellationId, &raw mut cancellation);
            // SAFETY: the options point at the locals above.
            assert!(unsafe { says_hmac_secret(&base.Extensions) });
            assert!(options.prf_input.is_null(), "no secret while creating");
            assert_eq!((options.hint_count, options.hints), (1, hints.as_ptr()));
        }

        #[test]
        fn reading_asks_for_one_passkey_or_for_any() {
            let mut cancellation = GUID::from_u128(7);
            let mut inputs = WEBAUTHN_HMAC_SECRET_SALT_VALUES::default();
            let any = read_options(8, &mut cancellation, None, &mut inputs, &[ONLY_KEYS]);
            assert!(any.base.pAllowCredentialList.is_null() && any.base.pHmacSecretSaltValues == &raw mut inputs);
            assert_eq!((any.base.dwFlags, any.base.dwTimeoutMilliseconds, any.hint_count), (0, 120_000, 1));
            assert_eq!(any.base.dwUserVerificationRequirement, WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED);
            let mut allowed = WEBAUTHN_CREDENTIAL_LIST::default();
            let one = read_options(8, &mut cancellation, Some(&mut allowed), &mut inputs, &[ONLY_KEYS]);
            assert_eq!(one.base.pAllowCredentialList, &raw mut allowed);
            let json = String::from_utf8(client_json("webauthn.get")).unwrap();
            assert!(json.contains(r#""origin":"https://key.nightmail-test.com""#) && json.contains("webauthn.get"));
        }

        #[test]
        fn the_extension_says_whether_there_is_a_secret() {
            let made = |name: PCWSTR, value: bool, prf: bool| {
                let mut value = BOOL::from(value);
                let mut extension = WEBAUTHN_EXTENSION { pwszExtensionIdentifier: name, ..hmac_secret(&mut value) };
                let mut id = [9; 3];
                let made = WEBAUTHN_CREDENTIAL_ATTESTATION {
                    dwVersion: 6,
                    cbCredentialId: 3,
                    pbCredentialId: id.as_mut_ptr(),
                    Extensions: WEBAUTHN_EXTENSIONS { cExtensions: 1, pExtensions: &mut extension },
                    dwUsedTransport: USB,
                    bPrfEnabled: prf.into(),
                    ..Default::default()
                };
                // SAFETY: whole, and it points at the locals above.
                let created = unsafe { read_created(&made, [1; USER_ID_LENGTH]) };
                assert_eq!((created.credential.0.as_slice(), created.transport), (&[9; 3][..], USB));
                created.gives_secret
            };
            let name = WEBAUTHN_EXTENSIONS_IDENTIFIER_HMAC_SECRET;
            assert!(made(name, true, false), "a real key answers this way");
            assert!(made(name, false, true));
            assert!(!made(name, false, false) && !made(w!("credProtect"), true, false));
            // SAFETY: empty.
            assert!(!unsafe { says_hmac_secret(&WEBAUTHN_EXTENSIONS::default()) });
        }

        /// The secret goes out once, and nothing of it stays in the buffers of Windows; what an older version does not
        /// have is not touched.
        #[test]
        fn what_windows_gives_is_read_and_wiped() {
            for version in 1..=6 {
                let mut data = [&Sha256::digest(KEY_RP_ID)[..], &[5, 0, 0, 0, 0]].concat();
                let (mut first, mut second, mut outputs, mut json) = ([7u8; 32], [8u8; 32], [9u8; 40], [10u8; 50]);
                let mut user_id = new_user_id();
                let mut secret = WEBAUTHN_HMAC_SECRET_SALT {
                    cbFirst: 32,
                    pbFirst: first.as_mut_ptr(),
                    cbSecond: 32,
                    pbSecond: second.as_mut_ptr(),
                };
                let mut given = Assertion {
                    base: WEBAUTHN_ASSERTION {
                        dwVersion: version,
                        cbAuthenticatorData: data.len() as u32,
                        pbAuthenticatorData: data.as_mut_ptr(),
                        cbUserId: user_id.len() as u32,
                        pbUserId: user_id.as_mut_ptr(),
                        pHmacSecret: &mut secret,
                        dwUsedTransport: USB,
                        cbUnsignedExtensionOutputs: 40,
                        pbUnsignedExtensionOutputs: outputs.as_mut_ptr(),
                        ..Default::default()
                    },
                    client_json_length: 0,
                    client_json: null_mut(),
                    response_json_length: 50,
                    response_json: json.as_mut_ptr(),
                };
                // SAFETY: whole, and it points at the locals above.
                let checked = check_answer(&unsafe { answer(&given) }, None);
                match version {
                    4.. => assert_eq!(checked.unwrap().bytes(), &[7; 32]),
                    _ => assert_eq!(checked.unwrap_err(), PasskeyError::NotAKey),
                }
                // SAFETY: as above, and nothing borrows it any more.
                unsafe { wipe(&mut given) };
                let wiped = |bytes: &[u8]| bytes.iter().all(|byte| *byte == 0);
                assert_eq!((wiped(&first), wiped(&second)), (version >= 3, version >= 3));
                assert_eq!((wiped(&outputs), wiped(&json)), (version >= 5, version >= 6));
            }
            // SAFETY: nothing in it.
            unsafe {
                let mut empty = Assertion { base: WEBAUTHN_ASSERTION::default(), ..std::mem::zeroed() };
                empty.base.dwVersion = 6;
                wipe(&mut empty);
                assert!(answer(&empty).secret.is_none());
            }
        }

        /// Opens nothing: it only asks Windows for its version and cancels a request that never began.
        #[test]
        #[ignore = "calls webauthn.dll"]
        fn this_computer_can_ask() {
            println!("version {}", library().unwrap().version);
            Cancellation::new().unwrap().cancel();
        }
    }
}

#[cfg(not(windows))]
mod system {
    use super::*;

    #[derive(Clone, Copy)]
    pub struct Cancellation;

    impl Cancellation {
        pub fn new() -> Result<Self, PasskeyError> {
            Err(PasskeyError::Failed)
        }

        pub fn cancel(&self) {}
    }

    pub fn available() -> bool {
        false
    }

    pub fn create(_: isize, _: [u8; USER_ID_LENGTH], _: &str, _: Cancellation) -> Result<Created, PasskeyError> {
        Err(PasskeyError::Failed)
    }

    pub fn read(_: isize, _: Option<&Created>, _: Cancellation) -> Result<PasskeySecret, PasskeyError> {
        Err(PasskeyError::Failed)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn only_a_security_key_is_taken() {
        for transport in [USB, NFC, SMART_CARD] {
            assert!(is_security_key(transport));
        }
        // Nothing, Bluetooth, this computer, a phone, and a key together with something else.
        for transport in [0, 0x04, 0x08, 0x10, 0x20, 0x80, USB | 0x20, NFC | 0x10, USB | NFC] {
            assert!(!is_security_key(transport), "{transport:#x}");
        }
    }

    fn created() -> Created {
        let user_id = new_user_id();
        Created { credential: CredentialId(vec![4; 48]), user_id, transport: USB, gives_secret: true }
    }

    #[test]
    fn a_passkey_that_is_not_on_a_key_is_refused_before_anything_else() {
        assert_eq!(check_created(&created()), Ok(()));
        let phone = Created { transport: 0x20, gives_secret: false, ..created() };
        assert_eq!(check_created(&phone), Err(PasskeyError::NotAKey));
        let without = Created { gives_secret: false, ..created() };
        assert_eq!(check_created(&without), Err(PasskeyError::UnsuitableKey));
        let nameless = Created { credential: CredentialId(vec![]), ..created() };
        assert_eq!(check_created(&nameless), Err(PasskeyError::Failed));
    }

    #[test]
    fn the_answer_is_checked_before_its_secret_is_used() {
        let ours = created();
        let data = |domain: &str, flags: u8| [&Sha256::digest(domain)[..], &[flags, 0, 0, 0, 1]].concat();
        let good = data(KEY_RP_ID, 0x05);
        let answer = || Answer {
            authenticator_data: &good,
            credential: &ours.credential.0,
            user_id: &ours.user_id,
            secret: Some(&[7; 32]),
            transport: USB,
        };
        let secret = |answer: Answer, created| check_answer(&answer, created).map(|secret| *secret.bytes());
        assert_eq!(secret(answer(), Some(&ours)), Ok([7; 32]));
        assert_eq!(secret(answer(), None), Ok([7; 32]));
        assert_eq!(secret(Answer { user_id: &[], ..answer() }, Some(&ours)), Ok([7; 32]));

        let phone = Answer { transport: 0x20, ..answer() };
        assert_eq!(secret(phone, None), Err(PasskeyError::NotAKey));
        for bad in [data(super::super::RP_ID, 0x05), data(KEY_RP_ID, 0x01), data(KEY_RP_ID, 0x04), vec![]] {
            let bad = Answer { authenticator_data: &bad, ..answer() };
            assert_eq!(secret(bad, None), Err(PasskeyError::Failed));
        }
        for bad in [Answer { credential: &[5; 48], ..answer() }, Answer { user_id: &[1; 17], ..answer() }] {
            assert_eq!(secret(bad, Some(&ours)), Err(PasskeyError::OtherKind));
        }
        for other in [&[][..], &[2; 17], &[1; 16]] {
            let other = Answer { user_id: other, ..answer() };
            assert_eq!(secret(other, None), Err(PasskeyError::OtherKind));
        }
        assert_eq!(secret(Answer { secret: None, ..answer() }, None), Err(PasskeyError::UnsuitableKey));
        assert_eq!(secret(Answer { secret: Some(&[7; 31]), ..answer() }, None), Err(PasskeyError::Failed));
    }

    #[test]
    fn the_errors_of_windows_have_a_meaning() {
        for (code, meaning) in [
            (0x8007_05b4, PasskeyError::Expired),
            (0x8007_04c7, PasskeyError::Refused),
            (0x8009_0036, PasskeyError::Refused),
            (0x8009_0035, PasskeyError::Refused),
            (0x8009_0011, PasskeyError::NoPasskey),
            (0x8009_0023, PasskeyError::KeyFull),
            (0x8009_0029, PasskeyError::UnsuitableKey),
            (0x8007_0032, PasskeyError::UnsuitableKey),
            (0x8009_0027, PasskeyError::Failed),
            (0x8000_4005, PasskeyError::Failed),
        ] {
            assert_eq!(error_from(code), meaning, "{code:#x}");
        }
    }

    #[test]
    fn two_profiles_have_different_labels() {
        let mut user_id = [0; USER_ID_LENGTH];
        user_id[..4].copy_from_slice(&[1, 0x7f, 0x3a, 0xff]);
        assert_eq!(label(&user_id), "NightMail 7F3A");
        assert_ne!(super::super::RP_ID, KEY_RP_ID);
    }

    /// A request that blocks until told, as Windows does with its dialog open.
    fn dialog() -> (mpsc::Sender<u8>, impl FnOnce() -> Result<u8, PasskeyError> + Send + 'static) {
        let (close, closed) = mpsc::channel();
        (close, move || closed.recv().map_err(|_| PasskeyError::Refused))
    }

    async fn until_closed(open: &AtomicBool) {
        while open.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_request_that_ends_is_not_cancelled() {
        static OPEN: AtomicBool = AtomicBool::new(false);
        let cancelled = AtomicU32::new(0);
        let cancel = || {
            cancelled.fetch_add(1, Ordering::Relaxed);
        };
        let patience = Duration::from_secs(60);
        assert_eq!(off_thread(&OPEN, patience, cancel, || Ok(1)).await, Ok(1));
        // The turn is free as soon as the answer is here.
        let refused = off_thread::<u8>(&OPEN, patience, cancel, || Err(PasskeyError::Refused)).await;
        assert_eq!(refused, Err(PasskeyError::Refused));
        let broken = off_thread::<u8>(&OPEN, patience, cancel, || panic!("on purpose")).await;
        assert_eq!(broken, Err(PasskeyError::Failed));
        assert_eq!(cancelled.load(Ordering::Relaxed), 0);
        assert!(!OPEN.load(Ordering::Acquire));
    }

    /// Leaving a request cancels it once and does not wait for its dialog, but no other one opens on top.
    #[tokio::test]
    async fn a_dialog_left_open_keeps_its_turn() {
        static OPEN: AtomicBool = AtomicBool::new(false);
        let cancelled = AtomicU32::new(0);
        let cancel = || {
            cancelled.fetch_add(1, Ordering::Relaxed);
        };
        let (close, request) = dialog();
        // Long enough for its thread to begin on a busy computer: one that has not begun opens no dialog.
        let expired = off_thread(&OPEN, Duration::from_millis(500), cancel, request).await;
        assert_eq!((expired, cancelled.load(Ordering::Relaxed)), (Err(PasskeyError::Expired), 1));
        let other = off_thread(&OPEN, Duration::from_secs(60), cancel, || Ok(2)).await;
        assert_eq!((other, cancelled.load(Ordering::Relaxed)), (Err(PasskeyError::Busy), 1));
        assert!(OPEN.load(Ordering::Acquire), "being refused does not free it");
        close.send(1).unwrap();
        until_closed(&OPEN).await;

        let (close, request) = dialog();
        let left = off_thread(&OPEN, Duration::from_secs(60), cancel, request);
        assert!(timeout(Duration::from_millis(50), left).await.is_err());
        assert_eq!(cancelled.load(Ordering::Relaxed), 2);
        // One that closes soon is waited for.
        let closing = async {
            sleep(Duration::from_millis(100)).await;
            drop(close);
        };
        let (next, ()) = tokio::join!(off_thread(&OPEN, Duration::from_secs(60), cancel, || Ok(3)), closing);
        assert_eq!(next, Ok(3));
    }
}
