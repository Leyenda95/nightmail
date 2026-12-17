//! Signing mailbox requests, `nameCipher`, and what the mailbox envelope (`crate::envelope`) shares with the rest.
//!
//! The exact byte layout is specified in `packages/test-vectors/crypto/README.md` §2 (signature) and §3.4
//! (`nameCipher`); the tests replay the vectors in that directory.
#![allow(dead_code)]

use std::fmt;

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

/// Fills the buffer in place with OS randomness, for secrets, so they are not copied around the stack on return.
/// A failing OS generator cannot be recovered from, so this aborts.
pub(crate) fn fill_random(buffer: &mut [u8]) {
    getrandom::fill(buffer).expect("system random generator");
}

/// Random bytes by value, for non-secrets (nonces, salts, temp file names).
pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    fill_random(&mut bytes);
    bytes
}

/// A single usage or format error with a fixed message and no library detail.
macro_rules! opaque_error {
    ($name:ident, $message:literal) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct $name;

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str($message)
            }
        }

        impl std::error::Error for $name {}
    };
}

// ---------- What the mailbox envelope (`crate::envelope`) shares with the rest ----------

opaque_error!(EnvelopeError, "invalid envelope");
opaque_error!(SealError, "cannot seal envelope");

/// Do the low 255 bits encode a value below p = 2^255 − 19? Only p .. 2^255 − 1 do not: first byte ≥ 0xed, the next
/// 30 bytes 0xff and the last (without bit 255) 0x7f.
fn is_canonical_field_element(bytes: &[u8; 32]) -> bool {
    !(bytes[0] >= 0xed && bytes[31] & 0x7f == 0x7f && bytes[1..31].iter().all(|&b| b == 0xff))
}

/// Bit 255 clear and u < p.
fn is_canonical_x25519(public: &[u8; 32]) -> bool {
    public[31] & 0x80 == 0 && is_canonical_field_element(public)
}

/// Can a secret be agreed with this X25519 key? Canonical and not of low order. The X25519 half of an address's
/// X-Wing key must pass it (`envelope::is_usable_kem_public_key`).
pub fn is_usable_x25519_public_key(public: &[u8; 32]) -> bool {
    // Any secret detects a low-order point: with one, the shared secret is always zero.
    is_canonical_x25519(public)
        && StaticSecret::from([0x42; 32]).diffie_hellman(&PublicKey::from(*public)).was_contributory()
}

/// A new ephemeral X25519 key for the envelope a send stamp goes with (`crate::stamp`): its secret and its public
/// key. The stamp is proved for the public key before the envelope exists; the envelope is then sealed with the
/// secret (`envelope::seal_envelope_stamped`).
pub(crate) fn stamp_ephemeral() -> (Zeroizing<[u8; 32]>, [u8; 32]) {
    let mut secret = Zeroizing::new([0u8; 32]);
    fill_random(secret.as_mut());
    let public = PublicKey::from(&StaticSecret::from(*secret)).to_bytes();
    (secret, public)
}

// ---------- Mailbox request signing (README §2) ----------

opaque_error!(RequestError, "unsignable mailbox request");

pub const TIMESTAMP_HEADER: &str = "NightMail-Timestamp";
pub const NONCE_HEADER: &str = "NightMail-Nonce";
pub const SIGNATURE_HEADER: &str = "NightMail-Signature";

const API_DOMAIN: &[u8] = b"nightmail:mailbox-api:v1";
/// The (TypeScript) server rejects larger timestamps.
const MAX_TIMESTAMP: u64 = (1 << 53) - 1;

/// The signed parts of a request (README §2, in this order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxRequest<'a> {
    /// Authority of the configured base URL ([`canonical_host`]), never the `Host` header.
    pub host: &'a str,
    /// Taken from the path: `/v1/…` is 1.
    pub version: u8,
    pub method: &'a str,
    /// Request target as sent, including the query, not normalised.
    pub path: &'a str,
    pub addr_key: [u8; 32],
    /// Unix seconds on the server clock (README §2.4), never the raw local clock.
    pub timestamp: u64,
    /// Fresh for every request ([`random_bytes`]).
    pub nonce: [u8; 16],
}

/// Values of the three authentication headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthHeaders {
    pub timestamp: String,
    pub nonce: String,
    pub signature: String,
}

impl AuthHeaders {
    pub fn pairs(&self) -> [(&'static str, &str); 3] {
        [(TIMESTAMP_HEADER, &self.timestamp), (NONCE_HEADER, &self.nonce), (SIGNATURE_HEADER, &self.signature)]
    }
}

/// 1–255 characters from `a-z 0-9 . - : [ ]`.
fn is_signable_host(host: &str) -> bool {
    (1..=255).contains(&host.len())
        && host.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b".-:[]".contains(&c))
}

/// 1–16 letters `A-Z`.
fn is_signable_method(method: &str) -> bool {
    (1..=16).contains(&method.len()) && method.bytes().all(|c| c.is_ascii_uppercase())
}

/// Any `.` or `..` segment before `?`, including ones written as `%2e` or `%2E`.
fn has_dot_segment(path: &str) -> bool {
    let pathname = path.split('?').next().unwrap_or_default();
    pathname.split('/').any(|segment| {
        let dots = segment.to_ascii_lowercase().replace("%2e", ".");
        dots == "." || dots == ".."
    })
}

/// Starts with `/`; 1–2048 characters from `A-Z a-z 0-9 / . _ ~ % ? = & -`; no dot segments.
fn is_signable_path(path: &str) -> bool {
    (1..=2048).contains(&path.len())
        && path.starts_with('/')
        && path.bytes().all(|c| c.is_ascii_alphanumeric() || b"/._~%?=&-".contains(&c))
        && !has_dot_segment(path)
}

fn push_text(out: &mut Vec<u8>, text: &str) {
    let length = u16::try_from(text.len()).expect("length already checked");
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// Canonical encoding (README §2). Anything breaking the rules is neither signed nor normalised.
pub fn encode_request(request: &MailboxRequest<'_>) -> Result<Vec<u8>, RequestError> {
    let valid = is_signable_host(request.host)
        && is_signable_method(request.method)
        && is_signable_path(request.path)
        && request.timestamp <= MAX_TIMESTAMP;
    if !valid {
        return Err(RequestError);
    }
    let mut out = API_DOMAIN.to_vec();
    push_text(&mut out, request.host);
    out.push(request.version);
    push_text(&mut out, request.method);
    push_text(&mut out, request.path);
    out.extend_from_slice(&request.addr_key);
    out.extend_from_slice(&request.timestamp.to_be_bytes());
    out.extend_from_slice(&request.nonce);
    Ok(out)
}

/// Ed25519 (RFC 8032) signature of the request with the address seed, ready for the headers.
pub fn sign_request(auth_seed: &[u8; 32], request: &MailboxRequest<'_>) -> Result<AuthHeaders, RequestError> {
    let message = encode_request(request)?;
    let signature = SigningKey::from_bytes(auth_seed).sign(&message);
    Ok(AuthHeaders {
        timestamp: request.timestamp.to_string(),
        nonce: hex::encode(request.nonce),
        signature: hex::encode(signature.to_bytes()),
    })
}

/// Can this Ed25519 key sign for an address? Canonical `y` and not low order (README §2.1), like the server's
/// `isUsableAuthPublicKey`, but stricter: a `y` that is not on the curve is refused here, while the server accepts
/// it. No signature verifies under such a key on either side, so the verdict on a signature is the same; in the app's
/// directory an address registered with one is `Unusable`.
pub fn is_usable_auth_public_key(public: &[u8; 32]) -> bool {
    let mut y = *public;
    y[31] &= 0x7f;
    is_canonical_field_element(&y) && VerifyingKey::from_bytes(public).is_ok_and(|key| !key.is_weak())
}

/// Signable `host` of an http(s) base URL: lowercase name, plus `:port` only when it is not the scheme default
/// (README §2.2). A URL whose authority breaks the `host` rule is rejected.
pub fn canonical_host(base_url: &str) -> Result<String, RequestError> {
    let url = url::Url::parse(base_url).map_err(|_| RequestError)?;
    let host = match url.scheme() {
        "http" | "https" => url.host_str().ok_or(RequestError)?,
        _ => return Err(RequestError),
    };
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    if is_signable_host(&authority) { Ok(authority) } else { Err(RequestError) }
}

// ---------- nameCipher (README §3.4) ----------

opaque_error!(NameCipherError, "invalid encrypted name");

const NAME_DOMAIN: &[u8] = b"nightmail:name-cipher:v1";
const NAME_NONCE_LENGTH: usize = 24;
const NAME_PADDED_LENGTH: usize = 64;
pub const NAME_CIPHER_LENGTH: usize = NAME_NONCE_LENGTH + NAME_PADDED_LENGTH + 16;
/// The `nameCipher` of an alias.
pub const ALIAS_NAME_CIPHER: [u8; NAME_CIPHER_LENGTH] = [0; NAME_CIPHER_LENGTH];

fn name_aad(slot_nul: &[u8; 32]) -> Vec<u8> {
    [NAME_DOMAIN, slot_nul].concat()
}

fn name_cipher(key: &[u8; 32]) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new_from_slice(key).expect("32-byte key")
}

/// 1–64 bytes of UTF-8 without NUL: the only names that fit and round-trip unambiguously.
fn is_storable_name(bytes: &[u8]) -> bool {
    (1..=NAME_PADDED_LENGTH).contains(&bytes.len()) && !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

/// Encrypts a mailbox's normalised name with a fresh random nonce.
pub fn seal_name(key: &[u8; 32], slot_nul: &[u8; 32], name: &str) -> Result<[u8; NAME_CIPHER_LENGTH], NameCipherError> {
    seal_name_with_nonce(key, slot_nul, name, random_bytes())
}

fn seal_name_with_nonce(
    key: &[u8; 32],
    slot_nul: &[u8; 32],
    name: &str,
    nonce: [u8; NAME_NONCE_LENGTH],
) -> Result<[u8; NAME_CIPHER_LENGTH], NameCipherError> {
    if !is_storable_name(name.as_bytes()) {
        return Err(NameCipherError);
    }
    let mut padded = Zeroizing::new([0u8; NAME_PADDED_LENGTH]);
    padded[..name.len()].copy_from_slice(name.as_bytes());
    let tag = name_cipher(key)
        .encrypt_in_place_detached(XNonce::from_slice(&nonce), &name_aad(slot_nul), padded.as_mut())
        .map_err(|_| NameCipherError)?;
    let mut out = [0u8; NAME_CIPHER_LENGTH];
    out[..NAME_NONCE_LENGTH].copy_from_slice(&nonce);
    out[NAME_NONCE_LENGTH..NAME_NONCE_LENGTH + NAME_PADDED_LENGTH].copy_from_slice(padded.as_ref());
    out[NAME_NONCE_LENGTH + NAME_PADDED_LENGTH..].copy_from_slice(&tag);
    Ok(out)
}

/// Decrypts a `nameCipher`: strips trailing zeros and requires valid UTF-8 without NUL. An alias (104 zeros), a
/// different key or a different `slotNul` all give the same error.
pub fn open_name(
    key: &[u8; 32],
    slot_nul: &[u8; 32],
    sealed: &[u8; NAME_CIPHER_LENGTH],
) -> Result<String, NameCipherError> {
    let (nonce, rest) = sealed.split_at(NAME_NONCE_LENGTH);
    let (body, tag) = rest.split_at(NAME_PADDED_LENGTH);
    let mut padded = Zeroizing::new([0u8; NAME_PADDED_LENGTH]);
    padded.copy_from_slice(body);
    name_cipher(key)
        .decrypt_in_place_detached(XNonce::from_slice(nonce), &name_aad(slot_nul), padded.as_mut(), tag.into())
        .map_err(|_| NameCipherError)?;
    let end = padded.iter().rposition(|&b| b != 0).map_or(0, |last| last + 1);
    let name = &padded[..end];
    if !is_storable_name(name) {
        return Err(NameCipherError);
    }
    String::from_utf8(name.to_vec()).map_err(|_| NameCipherError)
}

// ---------- Tests ----------

/// Reads the vectors in `packages/test-vectors/crypto` (also used by the `keys` tests).
#[cfg(test)]
pub(crate) mod test_vectors {
    use serde_json::Value;

    pub fn load(name: &str) -> Value {
        let path = format!("{}/../../../packages/test-vectors/crypto/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        serde_json::from_str(&text).expect("vector JSON")
    }

    pub fn bytes(value: &Value) -> Vec<u8> {
        hex::decode(value.as_str().expect("hex string")).expect("valid hex")
    }

    pub fn array<const N: usize>(value: &Value) -> [u8; N] {
        bytes(value).try_into().expect("length")
    }

    pub fn number(value: &Value) -> usize {
        usize::try_from(value.as_u64().expect("number")).expect("fits in usize")
    }

    pub fn text(value: &Value) -> &str {
        value.as_str().expect("string")
    }

    pub fn items(value: &Value) -> &Vec<Value> {
        value.as_array().expect("list")
    }
}

#[cfg(test)]
mod tests {
    use super::test_vectors::{array, bytes, items, load, number, text};
    use super::*;
    use serde_json::Value;

    #[test]
    fn x25519_keys_nothing_can_be_agreed_with_are_refused() {
        let vectors = load("x25519-keys.json");
        for k in items(&vectors["lowOrder"]).iter().chain(items(&vectors["nonCanonical"])) {
            assert!(!is_usable_x25519_public_key(&array(k)), "{k}");
        }
        let (_, public) = stamp_ephemeral();
        assert!(is_usable_x25519_public_key(&public));
        let (_, other) = stamp_ephemeral();
        assert_ne!(public, other);
    }

    #[test]
    fn usable_auth_keys_match_the_server_rule() {
        let vectors = load("request-auth.json");
        assert!(is_usable_auth_public_key(&array(&vectors["auth"]["publicKey"])));
        for k in items(&vectors["lowOrderPublicKeys"]) {
            assert!(!is_usable_auth_public_key(&array(k)), "{k}");
        }
        // y = p (non-canonical) and y = 2^255 − 1, with and without the sign bit.
        let mut p = [0xff; 32];
        p[0] = 0xed;
        p[31] = 0x7f;
        for key in [p, [0xff; 32]] {
            let mut negative = key;
            negative[31] |= 0x80;
            assert!(!is_usable_auth_public_key(&key) && !is_usable_auth_public_key(&negative));
        }
    }

    // --- request-auth.json ---

    /// A request from the JSON, or `None` if it cannot be represented by the types (version 256, lengths…).
    fn request_from(v: &Value) -> Option<MailboxRequest<'_>> {
        Some(MailboxRequest {
            host: v["host"].as_str()?,
            version: u8::try_from(v["version"].as_u64()?).ok()?,
            method: v["method"].as_str()?,
            path: v["path"].as_str()?,
            addr_key: hex::decode(v["addrKey"].as_str()?).ok()?.try_into().ok()?,
            timestamp: v["timestamp"].as_u64()?,
            nonce: hex::decode(v["nonce"].as_str()?).ok()?.try_into().ok()?,
        })
    }

    /// Header names are case-insensitive; the JSON uses lowercase.
    fn check_valid_request(v: &Value, seed: &[u8; 32]) {
        let name = &v["name"];
        let request = request_from(&v["request"]).unwrap();
        assert_eq!(encode_request(&request).unwrap(), bytes(&v["message"]), "{name}: message");
        let headers = sign_request(seed, &request).unwrap();
        assert_eq!(headers.signature, text(&v["signature"]), "{name}: signature");
        for (header, value) in headers.pairs() {
            assert_eq!(value, text(&v["headers"][header.to_ascii_lowercase()]), "{name}: {header}");
        }
    }

    #[test]
    fn request_valid_vectors_message_signature_and_headers() {
        let vectors = load("request-auth.json");
        let seed = array(&vectors["auth"]["secretKey"]);
        let c = &vectors["constants"];
        let names = [TIMESTAMP_HEADER, NONCE_HEADER, SIGNATURE_HEADER].map(str::to_ascii_lowercase);
        assert_eq!(
            names,
            [&c["timestampHeader"], &c["nonceHeader"], &c["signatureHeader"]].map(|n| text(n).to_owned())
        );
        assert_eq!(
            SigningKey::from_bytes(&seed).verifying_key().to_bytes(),
            array::<32>(&vectors["auth"]["publicKey"])
        );
        for v in items(&vectors["valid"]) {
            check_valid_request(v, &seed);
        }
    }

    #[test]
    fn request_rejected_vectors_are_not_signed() {
        let vectors = load("request-auth.json");
        for v in items(&vectors["rejectedRequests"]) {
            let rejected = request_from(&v["request"]).is_none_or(|r| sign_request(&[1; 32], &r).is_err());
            assert!(rejected, "{}", v["name"]);
            // The reason names the offending field: putting that field back from a valid request makes it signable.
            let mut repaired = v["request"].clone();
            let field = text(&v["field"]);
            repaired[field] = vectors["valid"][0]["request"][field].clone();
            let signable = request_from(&repaired).is_some_and(|r| sign_request(&[1; 32], &r).is_ok());
            assert!(signable, "{}: the rejection is not due to `{field}`", v["name"]);
        }
    }

    #[test]
    fn request_timestamp_above_2_pow_53_is_not_signed() {
        let vectors = load("request-auth.json");
        let mut request = request_from(&vectors["valid"][0]["request"]).unwrap();
        request.timestamp = MAX_TIMESTAMP;
        assert!(encode_request(&request).is_ok());
        request.timestamp = MAX_TIMESTAMP + 1;
        assert_eq!(encode_request(&request), Err(RequestError));
    }

    #[test]
    fn request_hosts_from_base_url() {
        let vectors = load("request-auth.json");
        for v in items(&vectors["hosts"]) {
            assert_eq!(canonical_host(text(&v["baseUrl"])).as_deref(), Ok(text(&v["host"])), "{}", v["baseUrl"]);
        }
        for v in items(&vectors["rejectedBaseUrls"]) {
            assert_eq!(canonical_host(text(v)), Err(RequestError), "{v}");
        }
        assert_eq!(canonical_host("ftp://nightmail.local"), Err(RequestError));
        assert_eq!(canonical_host("no es una url"), Err(RequestError));
    }

    // --- name-cipher.json ---

    #[test]
    fn name_cipher_vectors_seal_and_open() {
        let vectors = load("name-cipher.json");
        let (key, slot) = (array(&vectors["key"]), array(&vectors["slotNul"]));
        assert_eq!(number(&vectors["constants"]["length"]), NAME_CIPHER_LENGTH);
        for v in items(&vectors["names"]) {
            let sealed = seal_name_with_nonce(&key, &slot, text(&v["name"]), array(&v["nonce"])).unwrap();
            assert_eq!(sealed.to_vec(), bytes(&v["nameCipher"]), "{}", v["name"]);
            assert_eq!(open_name(&key, &slot, &sealed).as_deref(), Ok(text(&v["name"])));
        }
    }

    #[test]
    fn name_cipher_open_failures_are_one_error() {
        let vectors = load("name-cipher.json");
        let key = array(&vectors["key"]);
        for v in items(&vectors["openFailures"]) {
            let result = open_name(&key, &array(&v["slotNul"]), &array(&v["nameCipher"]));
            assert_eq!(result, Err(NameCipherError), "{}", v["name"]);
        }
        assert_eq!(open_name(&key, &[0; 32], &ALIAS_NAME_CIPHER), Err(NameCipherError));
    }

    #[test]
    fn name_cipher_with_another_key_is_the_same_error() {
        let vectors = load("name-cipher.json");
        let mut other_key = array::<32>(&vectors["key"]);
        other_key[0] ^= 1;
        let sealed = array(&vectors["names"][0]["nameCipher"]);
        assert_eq!(open_name(&other_key, &array(&vectors["slotNul"]), &sealed), Err(NameCipherError));
    }

    #[test]
    fn name_cipher_seal_failures() {
        let f = &load("name-cipher.json")["sealFailures"];
        for name in [text(&f["tooLong"]), text(&f["empty"]), text(&f["withNul"])] {
            assert_eq!(seal_name(&[1; 32], &[2; 32], name), Err(NameCipherError), "{name:?}");
        }
    }

    #[test]
    fn name_cipher_uses_a_fresh_nonce() {
        let (a, b) = (seal_name(&[1; 32], &[2; 32], "alice").unwrap(), seal_name(&[1; 32], &[2; 32], "alice").unwrap());
        assert_ne!(a[..NAME_NONCE_LENGTH], b[..NAME_NONCE_LENGTH]);
        assert_eq!(open_name(&[1; 32], &[2; 32], &a).as_deref(), Ok("alice"));
    }

    #[test]
    fn errors_have_fixed_messages() {
        assert_eq!(EnvelopeError.to_string(), "invalid envelope");
        assert_eq!(RequestError.to_string(), "unsignable mailbox request");
        assert_eq!(NameCipherError.to_string(), "invalid encrypted name");
        assert_eq!(SealError.to_string(), "cannot seal envelope");
    }
}
