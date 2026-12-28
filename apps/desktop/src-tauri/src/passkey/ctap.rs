//! What is asked of the phone (CTAP2 `makeCredential` and `getAssertion`, with the `prf` extension) and everything
//! that is checked in its answer before the secret in it is used.
//!
//! The input of the PRF is already hashed when it is sent, as WebAuthn defines it; the phone does not hash it again.
//! The phone keeps two PRFs for each passkey and picks one by whether it verified the user, so the verification is
//! always asked for and an answer without it is refused: its secret would be another one.

use sha2::{Digest, Sha256};

use super::cable::Broken;
use super::cbor::{Value, bool, bytes, list, map, number, text};
use super::{APP_NAME, CredentialId, PRF_INPUT, PasskeyError, PasskeySecret, RP_ID};
use crate::crypto::random_bytes;

const MAKE_CREDENTIAL: u8 = 1;
const GET_ASSERTION: u8 = 2;

/// Algorithms offered for the passkey's own key, which the app never uses: ES256 and RS256.
const ALGORITHMS: [i64; 2] = [-7, -257];

/// Flags of the authenticator data.
const USER_PRESENT: u8 = 1;
const USER_VERIFIED: u8 = 1 << 2;
const HAS_CREDENTIAL: u8 = 1 << 6;

/// Longest credential identifier (WebAuthn §4).
const MAX_CREDENTIAL: usize = 1023;

/// Something to ask the phone.
pub struct Request {
    message: Vec<u8>,
    /// Creating, or reading one passkey in particular, or any the user picks.
    pub creates: bool,
    only: Option<CredentialId>,
}

/// What the phone answered, once checked.
pub struct Answer {
    /// Creating may give no secret even though the passkey has one: then it is asked for by reading.
    pub secret: Option<PasskeySecret>,
    pub credential: CredentialId,
    /// The identifier the passkey was created with. Only when reading, and only if the phone says it.
    pub user_id: Option<Vec<u8>>,
}

/// `SHA-256("WebAuthn PRF" ‖ 0x00 ‖ input)`.
fn prf_salt() -> [u8; 32] {
    Sha256::new().chain_update(b"WebAuthn PRF\0").chain_update(PRF_INPUT).finalize().into()
}

fn extensions() -> Vec<u8> {
    map([(text("prf"), map([(text("eval"), map([(text("first"), bytes(&prf_salt()))]))]))])
}

/// What the passkey signs. Nobody checks the signature, so it is only random.
fn client_data_hash() -> Vec<u8> {
    bytes(&random_bytes::<32>())
}

/// A new passkey for `user_id`, shown on the phone as `name`.
pub fn create(user_id: &[u8], name: &str) -> Request {
    let algorithms = ALGORITHMS.map(|alg| map([(text("type"), text("public-key")), (text("alg"), number(alg))]));
    let parameters = map([
        (number(1), client_data_hash()),
        (number(2), map([(text("id"), text(RP_ID)), (text("name"), text(APP_NAME))])),
        (number(3), map([(text("id"), bytes(user_id)), (text("name"), text(name)), (text("displayName"), text(name))])),
        (number(4), list(&algorithms)),
        (number(6), extensions()),
        (number(7), map([(text("rk"), bool(true)), (text("uv"), bool(true))])),
    ]);
    Request { message: [vec![MAKE_CREDENTIAL], parameters].concat(), creates: true, only: None }
}

/// The secret of passkey `only`, or of any one of this app that the user picks.
pub fn read(only: Option<&CredentialId>) -> Request {
    let hash = (number(2), client_data_hash());
    let options = (number(5), map([(text("uv"), bool(true))]));
    let parameters = match only {
        None => map([(number(1), text(RP_ID)), hash, (number(4), extensions()), options]),
        Some(id) => {
            let allowed = list(&[map([(text("type"), text("public-key")), (text("id"), bytes(&id.0))])]);
            map([(number(1), text(RP_ID)), hash, (number(3), allowed), (number(4), extensions()), options])
        }
    };
    Request { message: [vec![GET_ASSERTION], parameters].concat(), creates: false, only: only.cloned() }
}

/// The phone's first message, where it says what it can do: refused before asking anything if it cannot give the
/// secret, so it is not left with a passkey that is good for nothing.
pub fn check_phone(message: &[u8]) -> Result<(), PasskeyError> {
    let value = Value::read(message)?;
    // Without a list of features it only speaks CTAP.
    if value.at(3).is_some_and(|features| !features.lists("ctap")) {
        return Err(PasskeyError::NoPrf);
    }
    let info = value.at(1).and_then(Value::bytes).ok_or(Broken("no phone information"))?;
    let info = Value::read(info)?;
    let extensions = info.at(2);
    log::info!("[passkey] the phone's extensions: {}", extensions.map(Value::names).unwrap_or_default());
    if extensions.is_some_and(|extensions| extensions.lists("prf")) { Ok(()) } else { Err(PasskeyError::NoPrf) }
}

impl Request {
    pub fn message(&self) -> &[u8] {
        &self.message
    }

    /// The phone's answer to this request: a status and, if it is good, a map.
    pub fn check(&self, answer: &[u8]) -> Result<Answer, PasskeyError> {
        let (status, body) = answer.split_first().ok_or(Broken("empty answer"))?;
        if *status != 0 {
            log::warn!("[passkey] the phone answered error {status:#04x}");
        }
        match status {
            0 => {}
            // OPERATION_DENIED, KEEPALIVE_CANCEL, NOT_ALLOWED.
            0x27 | 0x2d | 0x30 => return Err(PasskeyError::Refused),
            // TIMEOUT, USER_ACTION_TIMEOUT, ACTION_TIMEOUT.
            0x05 | 0x2f | 0x3a => return Err(PasskeyError::Expired),
            // INVALID_CREDENTIAL, NO_CREDENTIALS.
            0x22 | 0x2e => return Err(PasskeyError::NoPasskey),
            _ => return Err(PasskeyError::Failed),
        }
        let value = Value::read(body)?;
        let data = value.at(2).and_then(Value::bytes).ok_or(Broken("no authenticator data"))?;
        // rpIdHash (32) ‖ flags (1) ‖ counter (4) ‖ the new credential.
        let (fixed, new_credential) = data.split_at_checked(37).ok_or(Broken("short authenticator data"))?;
        if fixed[..32] != Sha256::digest(RP_ID)[..] {
            return Err(Broken("the answer is for another domain").into());
        }
        let has = |flag: u8| fixed[32] & flag != 0;
        if !(has(USER_PRESENT) && has(USER_VERIFIED)) {
            return Err(Broken("the user was not verified").into());
        }
        let output = value.at(if self.creates { 6 } else { 8 }).and_then(|outputs| outputs.field("prf"));
        let secret = match output.and_then(|prf| prf.field("results")) {
            Some(results) => {
                let first = results.field("first").and_then(Value::bytes);
                Some(first.and_then(PasskeySecret::copy_from).ok_or(Broken("the secret is not 32 bytes, or is all zero"))?)
            }
            None => None,
        };
        if self.creates {
            if !has(HAS_CREDENTIAL) {
                return Err(Broken("no new credential").into());
            }
            if output.and_then(|prf| prf.field("enabled")).and_then(Value::bool) != Some(true) {
                return Err(PasskeyError::NoPrf);
            }
            return Ok(Answer { secret, credential: credential_in(new_credential)?, user_id: None });
        }
        // Several passkeys of which the user picked none: taking the first would open one account at random.
        if value.at(5).is_some_and(|count| *count != Value::Number(1)) {
            return Err(Broken("more than one passkey").into());
        }
        let used = value.at(1).map(|used| used.field("id").and_then(Value::bytes).ok_or(Broken("no credential")));
        let credential = match (used.transpose()?, &self.only) {
            (Some(used), Some(only)) if used != only.0 => return Err(Broken("another passkey").into()),
            (Some(used), _) => credential_id(used)?,
            // It may be left out when only one was allowed.
            (None, Some(only)) => only.clone(),
            (None, None) => return Err(Broken("no credential").into()),
        };
        let user_id = value.at(4).and_then(|user| user.field("id")).and_then(Value::bytes).map(<[u8]>::to_vec);
        Ok(Answer { secret, credential, user_id })
    }
}

fn credential_id(id: &[u8]) -> Result<CredentialId, Broken> {
    if (1..=MAX_CREDENTIAL).contains(&id.len()) {
        Ok(CredentialId(id.to_vec()))
    } else {
        Err(Broken("credential length"))
    }
}

/// The identifier in a new credential: model (16) ‖ length (2) ‖ identifier ‖ public key.
fn credential_in(data: &[u8]) -> Result<CredentialId, Broken> {
    let (head, rest) = data.split_at_checked(18).ok_or(Broken("short credential"))?;
    let length = usize::from(u16::from_be_bytes([head[16], head[17]]));
    credential_id(rest.get(..length).ok_or(Broken("short credential"))?)
}

/// What a phone would send, for tests.
#[cfg(test)]
pub mod phone {
    use super::*;

    pub const SECRET: [u8; 32] = [0xab; 32];

    pub fn authenticator_data(domain: &str, flags: u8, credential: &[u8]) -> Vec<u8> {
        let mut data = [&Sha256::digest(domain)[..], &[flags, 0, 0, 0, 0]].concat();
        if flags & HAS_CREDENTIAL != 0 {
            data.extend([0; 16]);
            data.extend((credential.len() as u16).to_be_bytes());
            data.extend(credential);
            data.extend([0xa0]);
        }
        data
    }

    pub fn hello(extension: &str) -> Vec<u8> {
        let info = map([(number(1), list(&[text("FIDO_2_0")])), (number(2), list(&[text(extension)]))]);
        map([(number(1), bytes(&info)), (number(3), list(&[text("dc"), text("ctap")]))])
    }

    /// The results of the PRF, if there are any.
    pub fn prf(enabled: bool, secret: Option<&[u8]>) -> Vec<u8> {
        let on = (text("enabled"), bool(enabled));
        let output = match secret {
            Some(secret) => map([on, (text("results"), map([(text("first"), bytes(secret))]))]),
            None => map([on]),
        };
        map([(text("prf"), output)])
    }

    pub fn created(data: &[u8], outputs: Vec<u8>) -> Vec<u8> {
        let nothing = map([]);
        let body =
            map([(number(1), text("none")), (number(2), bytes(data)), (number(3), nothing), (number(6), outputs)]);
        [vec![0], body].concat()
    }

    pub fn used(credential: &[u8], data: &[u8], user_id: &[u8], outputs: Vec<u8>) -> Vec<u8> {
        let credential = map([(text("type"), text("public-key")), (text("id"), bytes(credential))]);
        let user = map([(text("id"), bytes(user_id))]);
        let body = map([
            (number(1), credential),
            (number(2), bytes(data)),
            (number(3), bytes(&[1; 70])),
            (number(4), user),
            (number(8), outputs),
        ]);
        [vec![0], body].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::phone::*;
    use super::*;

    const GOOD: u8 = USER_PRESENT | USER_VERIFIED;

    fn broken(result: Result<Answer, PasskeyError>) -> bool {
        result.err() == Some(PasskeyError::Failed)
    }

    /// Worked out apart with Python's hashlib.
    #[test]
    fn the_input_of_the_prf() {
        assert_eq!(hex::encode(prf_salt()), "40d400a8ec02ebe41d67888a01186d26cfcb6e11705cb081e09f7c814d4afb64");
    }

    #[test]
    fn what_is_asked() {
        let request = create(&[5; 17], "Ana");
        assert!(request.creates && request.message()[0] == 1);
        let asked = Value::read(&request.message()[1..]).unwrap();
        assert!(asked.at(2).unwrap().field("id") == Some(&Value::Text(RP_ID)));
        assert_eq!(asked.at(3).unwrap().field("id").unwrap().bytes().unwrap(), [5; 17]);
        assert!(asked.at(3).unwrap().field("displayName") == Some(&Value::Text("Ana")));
        assert_eq!(asked.at(7).unwrap().field("rk").unwrap().bool(), Some(true));
        assert_eq!(asked.at(7).unwrap().field("uv").unwrap().bool(), Some(true));

        for only in [None, Some(CredentialId(vec![1, 2]))] {
            let request = read(only.as_ref());
            assert!(!request.creates && request.message()[0] == 2);
            let asked = Value::read(&request.message()[1..]).unwrap();
            assert!(asked.at(1) == Some(&Value::Text(RP_ID)));
            assert_eq!(asked.at(3).is_some(), only.is_some());
            assert_eq!(asked.at(5).unwrap().field("uv").unwrap().bool(), Some(true));
            let first = asked.at(4).unwrap().field("prf").unwrap().field("eval").unwrap().field("first").unwrap();
            assert_eq!(first.bytes().unwrap(), prf_salt());
        }
    }

    /// The first message of a phone with iOS 16, which had no PRF.
    #[test]
    fn a_phone_without_the_prf_is_refused_before_asking() {
        let ios16 = hex::decode(concat!(
            "a101583aa40181684649444f5f325f300350f24a8e70d0d3f82c293732523cc4de5a04a262726bf5627576f509",
            "8268696e7465726e616c66687962726964"
        ))
        .unwrap();
        assert_eq!(check_phone(&ios16), Err(PasskeyError::NoPrf));
        assert_eq!(check_phone(&hello("largeBlob")), Err(PasskeyError::NoPrf));
        assert_eq!(check_phone(&hello("prf")), Ok(()));
        // One that only takes other kinds of requests.
        let info = map([(number(2), list(&[text("prf")]))]);
        let other = map([(number(1), bytes(&info)), (number(3), list(&[text("dc")]))]);
        assert_eq!(check_phone(&other), Err(PasskeyError::NoPrf));
        for bad in [&[][..], &[0xa0], &[0xa1, 1, 0x40], &[0xa1, 1, 1]] {
            assert_eq!(check_phone(bad), Err(PasskeyError::Failed));
        }
    }

    #[test]
    fn a_created_passkey() {
        let request = create(&[5; 17], "Ana");
        let data = authenticator_data(RP_ID, GOOD | HAS_CREDENTIAL, &[3, 4]);
        let answer = request.check(&created(&data, prf(true, Some(&SECRET)))).unwrap();
        assert_eq!(answer.credential.0, [3, 4]);
        assert_eq!(answer.secret.unwrap().bytes(), &SECRET);
        // It has a secret but does not give it yet.
        assert!(request.check(&created(&data, prf(true, None))).unwrap().secret.is_none());
        // It has none.
        assert_eq!(request.check(&created(&data, prf(false, None))).err(), Some(PasskeyError::NoPrf));
        assert_eq!(request.check(&created(&data, prf(false, Some(&SECRET)))).err(), Some(PasskeyError::NoPrf));
        assert_eq!(request.check(&created(&data, map([]))).err(), Some(PasskeyError::NoPrf));
        // Without a credential, or with one of an impossible length.
        for (flags, credential) in
            [(GOOD, &[3, 4][..]), (GOOD | HAS_CREDENTIAL, &[]), (GOOD | HAS_CREDENTIAL, &[1; 1024])]
        {
            let data = authenticator_data(RP_ID, flags, credential);
            assert!(broken(request.check(&created(&data, prf(true, Some(&SECRET))))));
        }
        let cut = &data[..data.len() - 2];
        assert!(broken(request.check(&created(cut, prf(true, Some(&SECRET))))));
    }

    #[test]
    fn a_used_passkey() {
        let data = authenticator_data(RP_ID, GOOD, &[]);
        let good = used(&[1, 2], &data, &[5; 17], prf(true, Some(&SECRET)));
        for only in [None, Some(CredentialId(vec![1, 2]))] {
            let answer = read(only.as_ref()).check(&good).unwrap();
            assert_eq!(answer.secret.unwrap().bytes(), &SECRET);
            assert_eq!((answer.credential.0, answer.user_id.unwrap()), (vec![1, 2], vec![5; 17]));
        }
        assert!(broken(read(Some(&CredentialId(vec![1, 3]))).check(&good)), "another passkey");
    }

    #[test]
    fn an_answer_that_does_not_belong_to_the_request_is_refused() {
        let check = |data: &[u8], secret: &[u8]| read(None).check(&used(&[1], data, &[5; 17], prf(true, Some(secret))));
        assert!(check(&authenticator_data(RP_ID, GOOD, &[]), &SECRET).is_ok());
        assert!(broken(check(&authenticator_data("example.com", GOOD, &[]), &SECRET)));
        for flags in [0, USER_PRESENT, USER_VERIFIED, !GOOD & !HAS_CREDENTIAL] {
            assert!(broken(check(&authenticator_data(RP_ID, flags, &[]), &SECRET)), "{flags}");
        }
        for length in [0, 31, 33, 64] {
            assert!(broken(check(&authenticator_data(RP_ID, GOOD, &[]), &vec![1; length])), "{length}");
        }
        assert!(broken(check(&[], &SECRET)));
    }

    #[test]
    fn a_credential_may_be_left_out_only_if_one_was_named() {
        let data = authenticator_data(RP_ID, GOOD, &[]);
        let body = map([(number(2), bytes(&data)), (number(8), prf(true, Some(&SECRET)))]);
        let answer = [vec![0], body].concat();
        assert!(broken(read(None).check(&answer)));
        let named = CredentialId(vec![9]);
        assert!(read(Some(&named)).check(&answer).unwrap().credential == named);
        let several = map([(number(2), bytes(&data)), (number(5), number(2)), (number(8), prf(true, Some(&SECRET)))]);
        assert!(broken(read(Some(&named)).check(&[vec![0], several].concat())));
    }

    #[test]
    fn the_phone_says_no() {
        for (status, error) in [
            (0x27, PasskeyError::Refused),
            (0x30, PasskeyError::Refused),
            (0x2f, PasskeyError::Expired),
            (0x3a, PasskeyError::Expired),
            (0x2e, PasskeyError::NoPasskey),
            (0x01, PasskeyError::Failed),
            (0xff, PasskeyError::Failed),
        ] {
            assert_eq!(read(None).check(&[status]).err(), Some(error), "{status:#x}");
        }
        assert!(broken(read(None).check(&[])));
        assert!(broken(read(None).check(&[0])));
    }

    /// Every cut and every changed byte of good answers, and noise: an answer or an error, never a panic.
    #[test]
    fn broken_answers_never_panic() {
        let new = authenticator_data(RP_ID, GOOD | HAS_CREDENTIAL, &[3; 20]);
        let old = authenticator_data(RP_ID, GOOD, &[]);
        let samples = [
            (create(&[5; 17], "Ana"), created(&new, prf(true, Some(&SECRET)))),
            (read(None), used(&[1; 20], &old, &[5; 17], prf(true, Some(&SECRET)))),
        ];
        for (request, good) in &samples {
            assert!(request.check(good).is_ok());
            for cut in 0..good.len() {
                assert!(request.check(&good[..cut]).is_err(), "{cut}");
            }
            for at in 0..good.len() {
                for value in 0..=u8::MAX {
                    let mut bad = good.clone();
                    bad[at] = value;
                    let _ = request.check(&bad);
                    let _ = check_phone(&bad[1..]);
                }
            }
            for _ in 0..20_000 {
                let noise = random_bytes::<64>();
                let _ = request.check(&[&[0], &noise[..]].concat());
                let _ = check_phone(&noise);
            }
        }
    }
}
