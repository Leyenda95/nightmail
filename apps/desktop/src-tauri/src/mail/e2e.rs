//! End-to-end mail between NightMail addresses (`nightmail:e2e`, version `0x05`, with a list of up to
//! [`MAX_RECIPIENTS`] recipients; versions `0x04` and `0x01`, with one, are still read). The payload is signed once with
//! the sender address's auth key (Ed25519) and sealed whole, signature included, in a mailbox envelope of its own to
//! each recipient's X-Wing key (`crate::envelope`): never the same envelope in two mailboxes, which would show the server who gets the same
//! mail. Byte layout in `packages/test-vectors/crypto/README.md` §4; the tests replay `e2e-mail.json`, which the
//! TypeScript implementation (`packages/core-ts/src/mail.ts`) generates.
//!
//! Anyone can seal to an address's public key, the server included, so only the signature inside says who wrote the mail.
//! It covers the recipients too: a mail signed for some addresses does not verify after being re-sealed to another.
//!
//! A sent copy (version `0x02`, §4.7) wraps a sent mail, whole, in a second signature and goes to the sender's own
//! address, so that a restored profile gets its sent mail back: [`seal_sent_copy`], [`open_sent_copy`]
//! (`sent-copy.json`). A sent batch (`0x03`, §4.8) carries many sent mails of one address under one signature:
//! [`seal_sent_batch`], [`open_sent_batch`] (`sent-batch.json`).
//!
//! Receiving, with the sender looked up in the registry (asynchronous) between decrypting and verifying:
//!
//! ```text
//! let plaintext = envelope::open_envelope(kem_seed, addr_key, envelope)?;  // not `is_e2e_mail`: a MIME message
//! let declared = e2e::declared_sender(&plaintext)?;                       // as written, not checked
//! let answer = orchestrator.look_up_sender(&declared.addr_key, &declared.address).await;
//! let resolver = directory::sender_resolver(&declared.addr_key, &declared.address, answer);
//! match e2e::open_mail(&plaintext, &me, resolver) {
//!     Ok(mail) => { /* store it with `mail.sender_problem` (`None`: verified) */ }
//!     Err(MailOpenError::SenderUnavailable) => { /* keep the envelope and try again later */ }
//!     Err(MailOpenError::Invalid) => { /* not a valid e2e mail */ }
//! }
//! ```

use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use zeroize::Zeroizing;

use crate::crypto::is_usable_auth_public_key;
use crate::envelope::{MAX_PLAINTEXT_LENGTH, is_usable_kem_public_key, open_envelope, seal_envelope};

pub const MAGIC: &[u8; 13] = b"nightmail:e2e";
/// The mail version written: a list of recipients (README §4.1). `0x02` and `0x03` are the sent copy and batch.
pub const VERSION: u8 = 0x05;
/// The mail version with one recipient and `inReplyTo` (app 0.4.x and 6.A): still read, never written.
pub const VERSION_4: u8 = 0x04;
/// The first mail version, with one recipient and without `inReplyTo`: still read, never written.
pub const VERSION_1: u8 = 0x01;
/// Most recipients of one mail.
pub const MAX_RECIPIENTS: usize = 10;
/// The recipient list is padded with zeros to at least `tier × RECIPIENT_PADDING_UNIT` bytes, the tier being the
/// first of these at or above the number of recipients, so that the size says less about how many there are. The
/// reader only requires zeros: the table can change without a new version.
const RECIPIENT_TIERS: [usize; 3] = [1, 4, MAX_RECIPIENTS];
/// Bytes of one recipient entry with an address of 63 characters (`addrKey`, length, text): the padding unit.
const RECIPIENT_PADDING_UNIT: usize = 96;
/// Distinct from the request signing domain (`nightmail:mailbox-api:v1`), which uses the same key.
const SIGNATURE_DOMAIN: &[u8] = b"nightmail:mail-sig:v1";
pub const MESSAGE_ID_LENGTH: usize = 16;
pub const MAX_SUBJECT_LENGTH: usize = 1024;
/// Largest encoded mail (payload and signature), the same 25 MiB the SMTP ingress accepts.
pub const MAX_MAIL_LENGTH: usize = 25 * 1024 * 1024;
const SIGNATURE_LENGTH: usize = 64;
/// Latest date, 9999-12-31 23:59:59 UTC: any later one cannot be shown as a normal calendar date.
pub const MAX_DATE: u64 = 253_402_300_799;
/// Payload and signature without the variable fields (the sender text, the recipient list and its padding, the subject
/// and the body), as written ([`VERSION`]).
pub(crate) const FIXED_LENGTH: usize =
    MAGIC.len() + 1 + MESSAGE_ID_LENGTH + 8 + (32 + 1) + 1 + 2 + MESSAGE_ID_LENGTH + 2 + 4 + SIGNATURE_LENGTH;
/// One recipient entry without its address text: `addrKey` and the text's length.
const RECIPIENT_ENTRY_OVERHEAD: usize = 32 + 1;
/// `inReplyTo` of a mail that answers none.
const NO_REPLY: [u8; MESSAGE_ID_LENGTH] = [0; MESSAGE_ID_LENGTH];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailField {
    MessageId,
    Date,
    Sender,
    Recipient,
    InReplyTo,
    Subject,
    Body,
}

impl MailField {
    /// The name used by the TypeScript side and the vectors.
    pub fn name(self) -> &'static str {
        match self {
            Self::MessageId => "messageId",
            Self::Date => "date",
            Self::Sender => "sender",
            Self::Recipient => "recipient",
            Self::InReplyTo => "inReplyTo",
            Self::Subject => "subject",
            Self::Body => "body",
        }
    }
}

/// A mail that cannot be built or sealed. It names the field, never its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailBuildError {
    Field(MailField),
    /// Nothing can be sealed to the recipient's key (not a well-formed X-Wing public key).
    RecipientKey,
}

impl fmt::Display for MailBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Field(field) => write!(f, "invalid mail field: {}", field.name()),
            Self::RecipientKey => f.write_str("unusable recipient key"),
        }
    }
}

impl std::error::Error for MailBuildError {}

/// A mail that cannot be opened now. A bad signature is not an error (see [`open_mail`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailOpenError {
    /// The envelope does not open or does not hold a valid e2e mail. It never says which check failed.
    Invalid,
    /// The sender resolver could not answer ([`SenderUnavailable`]): try again later. The mail is not marked as
    /// unverified because of a passing failure.
    SenderUnavailable,
}

impl fmt::Display for MailOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "invalid mail",
            Self::SenderUnavailable => "sender check unavailable",
        })
    }
}

impl std::error::Error for MailOpenError {}

/// The answer of a sender resolver when it cannot say whether the sender is registered (the registry cannot be read,
/// or not recently enough). Unlike `Ok(None)` ("not that sender"), the mail is opened again later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenderUnavailable;

/// What the registry says about the sender a received mail declares (`Orchestrator::look_up_sender`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SenderRecord {
    /// The declared address resolves to the declared `addrKey`: its `authPk`, to check the signature with.
    Key([u8; 32]),
    /// Not in the registry, but it could still appear there as declared: a NightMail address written as the registry
    /// would write it and, for a mailbox, whose `addrKey` is the hash of its name. An address created a moment ago is
    /// shown as ready before other apps can find it, so it is worth looking up again.
    NotYetRegistered,
    /// It can never check out as declared: registered to another `addrKey`, written differently, another domain, not
    /// an address, a reserved name, a mailbox `addrKey` that is not its name's, or unusable keys. Final.
    Refused,
}

impl SenderRecord {
    /// The key, if any.
    pub fn key(self) -> Option<[u8; 32]> {
        match self {
            Self::Key(key) => Some(key),
            Self::NotYetRegistered | Self::Refused => None,
        }
    }
}

/// Leaves the key out of logs.
impl fmt::Debug for SenderRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Key(_) => "Key(..)",
            Self::NotYetRegistered => "NotYetRegistered",
            Self::Refused => "Refused",
        })
    }
}

/// What a sender resolver answers: [`SenderRecord`] for the declared sender, `Err` if it cannot tell right now.
pub type SenderLookup = Result<SenderRecord, SenderUnavailable>;

/// Why the sender of a received mail did not check out. Every one but [`Self::SenderNotFound`] is final proof that
/// the mail is not what it says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SenderProblem {
    /// Signed for another address: a real mail, re-sealed to us by someone else. The registry is not asked.
    WrongRecipient,
    /// The declared address is not in the registry (after every lookup), though it could still be registered as
    /// declared. Not proof of forgery: a new address on a slow network looks the same.
    SenderNotFound,
    /// The declared address can never be the declared `addrKey`'s: registered to another key, or written as the
    /// registry would never write it ([`SenderRecord::Refused`]).
    KeyMismatch,
    /// The registry has the sender, but the signature does not check out against its key, or the key is unusable.
    BadSignature,
    /// It decoded when it arrived, but no longer does when checked again (a later app reads it differently).
    Undecodable,
}

impl SenderProblem {
    pub const ALL: [Self; 5] =
        [Self::WrongRecipient, Self::SenderNotFound, Self::KeyMismatch, Self::BadSignature, Self::Undecodable];

    /// The code stored for it (`messages.sender_problem`, migration v9).
    pub fn code(self) -> &'static str {
        match self {
            Self::WrongRecipient => "wrong-recipient",
            Self::SenderNotFound => "sender-not-found",
            Self::KeyMismatch => "key-mismatch",
            Self::BadSignature => "bad-signature",
            Self::Undecodable => "undecodable",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|problem| problem.code() == code)
    }
}

/// An address as written in a mail: its `addrKey` and its text (`name@domain`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Party<'a> {
    pub addr_key: [u8; 32],
    pub address: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub addr_key: [u8; 32],
    pub address: String,
}

impl From<Party<'_>> for Address {
    fn from(party: Party<'_>) -> Self {
        Self { addr_key: party.addr_key, address: party.address.to_owned() }
    }
}

pub struct OutgoingMail<'a> {
    /// 16 random bytes; the recipient keeps one mail per sender and id.
    pub message_id: [u8; MESSAGE_ID_LENGTH],
    /// Unix seconds, up to [`MAX_DATE`]. Never the raw local clock: the server time of the sending address (README
    /// §4.3, `mail::client`), since a clock offset shared by all of a user's addresses would link them.
    pub date: u64,
    pub sender: Party<'a>,
    /// 1 to [`MAX_RECIPIENTS`], each once, in the order written: each one gets this same signed mail, sealed for
    /// itself, and sees all the others.
    pub recipients: &'a [Party<'a>],
    /// The `messageId` of the mail this one answers, received at or sent from the same address (never one of another
    /// address of ours: the recipient would learn both are ours). Never all zeros, which on the wire means none.
    pub in_reply_to: Option<[u8; MESSAGE_ID_LENGTH]>,
    pub subject: &'a str,
    pub body: &'a str,
}

#[derive(PartialEq, Eq)]
pub struct ReceivedMail {
    pub message_id: [u8; MESSAGE_ID_LENGTH],
    /// Set by the sender and checked by nobody, even when the sender is verified: show and sort mail by the time it
    /// arrived, never by this.
    pub date: u64,
    /// As written in the mail. Only `sender_problem` says whether it is true.
    pub sender: Address,
    /// `None`: the signature is valid, by the key the chain has for `sender`, and the mail was signed for this
    /// address. Otherwise why not.
    pub sender_problem: Option<SenderProblem>,
    /// Every recipient, as the sender wrote them, in order (one for versions `0x01` and `0x04`). Only the one that is
    /// this address was checked (it is there unless the problem is [`SenderProblem::WrongRecipient`]); the others are
    /// the sender's word.
    pub recipients: Vec<Address>,
    /// The `messageId` of the mail it answers, as the sender wrote it: a link to follow only within the same address
    /// and the same correspondent. `None` for a version `0x01` mail.
    pub in_reply_to: Option<[u8; MESSAGE_ID_LENGTH]>,
    /// Subject and body are wiped from memory when dropped: the subject is as private as the body.
    pub subject: Zeroizing<String>,
    pub body: Zeroizing<String>,
}

/// Leaves the subject and body out of logs.
impl fmt::Debug for ReceivedMail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReceivedMail")
            .field("message_id", &hex::encode(self.message_id))
            .field("sender", &self.sender.address)
            .field("sender_problem", &self.sender_problem)
            .finish_non_exhaustive()
    }
}

impl ReceivedMail {
    /// The sender checked out: no [`SenderProblem`].
    pub fn sender_verified(&self) -> bool {
        self.sender_problem.is_none()
    }
}

/// `local@domain` in lowercase ASCII, as `normalizeName` produces it, so comparing two addresses is comparing bytes:
/// 1–64 of `a-z 0-9 . _ -`, `@`, 1–190 of `a-z 0-9 . -`.
fn is_mail_address(address: &str) -> bool {
    let allowed = |c: u8, extra: &[u8]| c.is_ascii_lowercase() || c.is_ascii_digit() || extra.contains(&c);
    address.split_once('@').is_some_and(|(local, domain)| {
        (1..=64).contains(&local.len())
            && local.bytes().all(|c| allowed(c, b"._-"))
            && (1..=190).contains(&domain.len())
            && domain.bytes().all(|c| allowed(c, b".-"))
    })
}

/// Characters that change how a text looks without being seen (README §4.2): C1 controls; the bidirectional marks,
/// embeddings, overrides and isolates, which can show `fdp.exe` as `exe.pdf`; and the invisible spaces, joiners and
/// operators that hide text or make two different texts look the same. ZWNJ and ZWJ (U+200C, U+200D) are allowed:
/// Persian, Indic scripts and emoji sequences need them, and they neither reorder nor hide text.
fn is_deceptive(c: char) -> bool {
    matches!(
        c,
        '\u{80}'..='\u{9f}'
            | '\u{61c}'
            | '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
    )
}

/// A single line: no C0 controls (line breaks included), DEL, line or paragraph separators (U+2028, U+2029) nor
/// [`is_deceptive`] characters.
fn is_subject(subject: &str) -> bool {
    subject.len() <= MAX_SUBJECT_LENGTH
        && !subject.chars().any(|c| c < ' ' || matches!(c, '\u{7f}' | '\u{2028}' | '\u{2029}') || is_deceptive(c))
}

/// Tab, line feed and carriage return are the only controls; no DEL nor [`is_deceptive`] characters, except a byte
/// order mark (U+FEFF) as the very first character, kept as is (README §4.2).
fn is_body(body: &str) -> bool {
    let text = body.strip_prefix('\u{feff}').unwrap_or(body);
    !text.chars().any(|c| (c < ' ' && !matches!(c, '\t' | '\n' | '\r')) || c == '\u{7f}' || is_deceptive(c))
}

/// Lengths of the variable fields, already checked against their limits.
struct Lengths {
    sender: u8,
    recipients: Vec<u8>,
    /// Zero bytes after the recipient list.
    padding: u16,
    subject: u16,
    body: u32,
    /// Of the whole mail, signature included.
    total: usize,
}

fn address_length(address: &str) -> Option<u8> {
    if is_mail_address(address) { u8::try_from(address.len()).ok() } else { None }
}

/// The padding the writer puts after a list of recipients whose address texts have these lengths
/// ([`RECIPIENT_TIERS`]).
fn recipient_padding(address_lengths: &[usize]) -> usize {
    let entries: usize = address_lengths.iter().map(|length| RECIPIENT_ENTRY_OVERHEAD + length).sum();
    let tier = RECIPIENT_TIERS.into_iter().find(|&tier| tier >= address_lengths.len()).unwrap_or(MAX_RECIPIENTS);
    (tier * RECIPIENT_PADDING_UNIT).saturating_sub(entries)
}

/// Bytes of a mail as [`sign_mail`] writes it, signature included, from the lengths of its texts. For packing and for
/// saying "too large" before signing.
pub fn mail_length(sender: usize, recipients: &[usize], subject: usize, body: usize) -> usize {
    let list = recipients.iter().map(|length| RECIPIENT_ENTRY_OVERHEAD.saturating_add(*length));
    [sender, recipient_padding(recipients), subject, body]
        .into_iter()
        .chain(list)
        .fold(FIXED_LENGTH, usize::saturating_add)
}

/// 1 to [`MAX_RECIPIENTS`] recipients, none twice (by `addrKey` or by text).
fn is_recipient_list(recipients: &[Party<'_>]) -> bool {
    (1..=MAX_RECIPIENTS).contains(&recipients.len())
        && recipients.iter().enumerate().all(|(i, party)| {
            recipients[..i].iter().all(|other| other.addr_key != party.addr_key && other.address != party.address)
        })
}
/// Same rules and order as `encodeMailPayload` in TypeScript.
fn check(mail: &OutgoingMail<'_>) -> Result<Lengths, MailBuildError> {
    let field = MailBuildError::Field;
    if mail.date > MAX_DATE {
        return Err(field(MailField::Date));
    }
    let sender = address_length(mail.sender.address).ok_or(field(MailField::Sender))?;
    if !is_recipient_list(mail.recipients) {
        return Err(field(MailField::Recipient));
    }
    let recipients = mail
        .recipients
        .iter()
        .map(|party| address_length(party.address))
        .collect::<Option<Vec<u8>>>()
        .ok_or(field(MailField::Recipient))?;
    if mail.in_reply_to == Some(NO_REPLY) {
        return Err(field(MailField::InReplyTo));
    }
    if !is_subject(mail.subject) {
        return Err(field(MailField::Subject));
    }
    let subject = u16::try_from(mail.subject.len()).map_err(|_| field(MailField::Subject))?;
    if !is_body(mail.body) {
        return Err(field(MailField::Body));
    }
    // The body is the only field with no limit of its own.
    let lengths: Vec<usize> = recipients.iter().map(|&length| usize::from(length)).collect();
    let total = mail_length(usize::from(sender), &lengths, usize::from(subject), mail.body.len());
    if total > MAX_MAIL_LENGTH {
        return Err(field(MailField::Body));
    }
    let body = u32::try_from(mail.body.len()).map_err(|_| field(MailField::Body))?;
    let padding = u16::try_from(recipient_padding(&lengths)).map_err(|_| field(MailField::Recipient))?;
    Ok(Lengths { sender, recipients, padding, subject, body, total })
}

/// Whether [`sign_mail`] would accept the mail, without signing it: the same checks, in the same order.
pub fn check_mail(mail: &OutgoingMail<'_>) -> Result<(), MailBuildError> {
    check(mail).map(|_| ())
}

fn write_payload(out: &mut Vec<u8>, mail: &OutgoingMail<'_>, lengths: &Lengths) {
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.extend_from_slice(&mail.message_id);
    out.extend_from_slice(&mail.date.to_be_bytes());
    let write_party = |out: &mut Vec<u8>, party: &Party<'_>, length: u8| {
        out.extend_from_slice(&party.addr_key);
        out.push(length);
        out.extend_from_slice(party.address.as_bytes());
    };
    write_party(out, &mail.sender, lengths.sender);
    // At most MAX_RECIPIENTS (checked), so the count fits a byte.
    out.push(lengths.recipients.len() as u8);
    for (party, &length) in mail.recipients.iter().zip(&lengths.recipients) {
        write_party(out, party, length);
    }
    out.extend_from_slice(&lengths.padding.to_be_bytes());
    out.resize(out.len() + usize::from(lengths.padding), 0);
    out.extend_from_slice(&mail.in_reply_to.unwrap_or(NO_REPLY));
    out.extend_from_slice(&lengths.subject.to_be_bytes());
    out.extend_from_slice(mail.subject.as_bytes());
    out.extend_from_slice(&lengths.body.to_be_bytes());
    out.extend_from_slice(mail.body.as_bytes());
}

/// `payload ‖ signature`: the plaintext that goes inside the envelope.
pub fn sign_mail(auth_seed: &[u8; 32], mail: &OutgoingMail<'_>) -> Result<Zeroizing<Vec<u8>>, MailBuildError> {
    let lengths = check(mail)?;
    // The payload is written once, after the domain, and signed in place; dropping the domain afterwards keeps the
    // capacity, so the plaintext is never copied to a buffer that would not be wiped.
    let mut buffer = Zeroizing::new(Vec::with_capacity(SIGNATURE_DOMAIN.len() + lengths.total));
    buffer.extend_from_slice(SIGNATURE_DOMAIN);
    write_payload(&mut buffer, mail, &lengths);
    let signature = SigningKey::from_bytes(auth_seed).sign(&buffer);
    buffer.drain(..SIGNATURE_DOMAIN.len());
    buffer.extend_from_slice(&signature.to_bytes());
    Ok(buffer)
}

/// Signs the mail with the sender address's auth seed and seals it to one recipient: the address `recipient` (its
/// `addrKey`), whose X-Wing public key is `recipient_key`, already checked against the hash the registry holds for it.
/// For several recipients, [`sign_mail`] once and [`seal_signed`] for each.
pub fn seal_mail(
    auth_seed: &[u8; 32],
    recipient: &[u8; 32],
    recipient_key: &[u8],
    mail: &OutgoingMail<'_>,
) -> Result<Vec<u8>, MailBuildError> {
    check(mail)?;
    if !is_usable_kem_public_key(recipient_key) {
        return Err(MailBuildError::RecipientKey);
    }
    let plaintext = sign_mail(auth_seed, mail)?;
    seal_signed(recipient, recipient_key, &plaintext)
}

/// A mail already signed ([`sign_mail`]) sealed to one recipient (its `addrKey` and its X-Wing public key), with
/// fresh randomness: every recipient gets an envelope of its own, never the same bytes as another.
pub fn seal_signed(recipient: &[u8; 32], recipient_key: &[u8], signed: &[u8]) -> Result<Vec<u8>, MailBuildError> {
    seal_envelope(recipient, recipient_key, signed).map_err(|_| MailBuildError::RecipientKey)
}

/// Does this decrypted envelope hold an end-to-end mail (of any version) rather than a MIME message?
pub fn is_e2e_mail(plaintext: &[u8]) -> bool {
    plaintext.starts_with(MAGIC)
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.rest.split_at_checked(length)?;
        self.rest = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn text(&mut self, length: usize) -> Option<&'a str> {
        std::str::from_utf8(self.take(length)?).ok()
    }

    fn party(&mut self) -> Option<Party<'a>> {
        let addr_key = self.array()?;
        let [length] = self.array()?;
        let address = self.text(usize::from(length)).filter(|address| is_mail_address(address))?;
        Some(Party { addr_key, address })
    }
}

struct Decoded<'a> {
    message_id: [u8; MESSAGE_ID_LENGTH],
    date: u64,
    sender: Party<'a>,
    recipients: Vec<Party<'a>>,
    in_reply_to: Option<[u8; MESSAGE_ID_LENGTH]>,
    subject: &'a str,
    body: &'a str,
    payload: &'a [u8],
    signature: [u8; SIGNATURE_LENGTH],
}

fn decode(plaintext: &[u8]) -> Option<Decoded<'_>> {
    if plaintext.len() > MAX_MAIL_LENGTH || !is_e2e_mail(plaintext) {
        return None;
    }
    let mut reader = Reader { rest: plaintext };
    reader.take(MAGIC.len())?;
    let [version] = reader.array()?;
    if ![VERSION, VERSION_4, VERSION_1].contains(&version) {
        return None;
    }
    let message_id = reader.array()?;
    let date = Some(u64::from_be_bytes(reader.array()?)).filter(|&date| date <= MAX_DATE)?;
    let sender = reader.party()?;
    let recipients = if version == VERSION {
        let [count] = reader.array()?;
        let recipients = (0..count).map(|_| reader.party()).collect::<Option<Vec<_>>>()?;
        let padding = usize::from(u16::from_be_bytes(reader.array()?));
        if !reader.take(padding)?.iter().all(|&byte| byte == 0) || !is_recipient_list(&recipients) {
            return None;
        }
        recipients
    } else {
        vec![reader.party()?]
    };
    let in_reply_to = if version == VERSION_1 { None } else { Some(reader.array()?).filter(|id| *id != NO_REPLY) };
    let subject_length = usize::from(u16::from_be_bytes(reader.array()?));
    let subject = reader.text(subject_length).filter(|subject| is_subject(subject))?;
    let body_length = usize::try_from(u32::from_be_bytes(reader.array()?)).ok()?;
    let body = reader.text(body_length).filter(|body| is_body(body))?;
    let payload = plaintext.get(..plaintext.len() - reader.rest.len())?;
    let signature = reader.array()?;
    if !reader.rest.is_empty() {
        return None;
    }
    Some(Decoded { message_id, date, sender, recipients, in_reply_to, subject, body, payload, signature })
}

/// `verify_strict`: canonical S, R compared byte for byte, neither R nor the key of low order, no cofactor. The
/// TypeScript side adds the low-order checks to OpenSSL's (also without the cofactor), so both give the same verdicts,
/// also for a key with a small-order component (`mixedOrderKey` vectors).
fn verify(auth_public: &[u8; 32], payload: &[u8], signature: &[u8; SIGNATURE_LENGTH]) -> bool {
    verify_in(SIGNATURE_DOMAIN, auth_public, payload, signature)
}

/// [`verify`] under another signing domain.
fn verify_in(domain: &[u8], auth_public: &[u8; 32], payload: &[u8], signature: &[u8; SIGNATURE_LENGTH]) -> bool {
    if !is_usable_auth_public_key(auth_public) {
        return false;
    }
    let Ok(key) = VerifyingKey::from_bytes(auth_public) else { return false };
    let message = Zeroizing::new([domain, payload].concat());
    key.verify_strict(&message, &Signature::from_bytes(signature)).is_ok()
}

/// The sender as the decrypted mail declares it (`addrKey` and address text), without checking anything but the
/// format: what to look up in the registry before [`open_mail`], never something to show as the sender. A plaintext
/// that [`open_mail`] would refuse as [`MailOpenError::Invalid`] is refused here too.
pub fn declared_sender(plaintext: &[u8]) -> Result<Address, MailOpenError> {
    decode(plaintext).map(|mail| mail.sender.into()).ok_or(MailOpenError::Invalid)
}

/// [`declared_sender`] and the mail's `messageId`, as written and not checked: what the store deduplicates by.
pub fn declared_message(plaintext: &[u8]) -> Result<(Address, [u8; MESSAGE_ID_LENGTH]), MailOpenError> {
    decode(plaintext).map(|mail| (mail.sender.into(), mail.message_id)).ok_or(MailOpenError::Invalid)
}

/// Decodes the plaintext of an envelope ([`is_e2e_mail`]) and checks the sender. `me` is the address that received
/// it. It is not asked when the mail was signed for someone else.
///
/// `resolve_sender` gets the declared `addrKey` and address text, and must give the sender's on-chain auth key only
/// if that text resolves, with **the same resolution used to send** (`Orchestrator::resolve_recipient`), to that same
/// `addrKey`: the domain exactly the configured one, an alias-shaped local part only as an alias and by its full text,
/// any other as the mailbox `H(name)`, reserved names never; then the `addrKey` and the text compared byte for byte
/// with the ones found. A check of the local part alone would accept `name@other.domain`. The signature proves who
/// holds the key, not that the text belongs to it. `Orchestrator::resolve_sender` with
/// `mail::directory::sender_resolver` does all this.
///
/// A mail that does not decode (unknown version, truncated, a field out of its limits) is [`MailOpenError::Invalid`];
/// one that decodes but whose signature, sender or recipient do not check out comes back with the
/// [`SenderProblem`]. If the resolver cannot answer, [`MailOpenError::SenderUnavailable`]: open it again later.
pub fn open_mail(
    plaintext: &[u8],
    me: &Party<'_>,
    resolve_sender: impl FnOnce(&[u8; 32], &str) -> SenderLookup,
) -> Result<ReceivedMail, MailOpenError> {
    let mail = decode(plaintext).ok_or(MailOpenError::Invalid)?;
    let sender_problem = if mail.recipients.contains(me) {
        let record = resolve_sender(&mail.sender.addr_key, mail.sender.address)
            .map_err(|SenderUnavailable| MailOpenError::SenderUnavailable)?;
        match record {
            SenderRecord::Key(key) if verify(&key, mail.payload, &mail.signature) => None,
            SenderRecord::Key(_) => Some(SenderProblem::BadSignature),
            SenderRecord::NotYetRegistered => Some(SenderProblem::SenderNotFound),
            SenderRecord::Refused => Some(SenderProblem::KeyMismatch),
        }
    } else {
        Some(SenderProblem::WrongRecipient)
    };
    Ok(ReceivedMail {
        message_id: mail.message_id,
        date: mail.date,
        sender: mail.sender.into(),
        sender_problem,
        recipients: mail.recipients.iter().map(|&party| party.into()).collect(),
        in_reply_to: mail.in_reply_to,
        subject: Zeroizing::new(mail.subject.to_owned()),
        body: Zeroizing::new(mail.body.to_owned()),
    })
}

// ---------- Sent copies (README §4.7) ----------

/// The byte after the magic of a sent copy, where a mail has its version (`0x01`): a sender's own copy of a mail it
/// sent, delivered to its own address so that a restore brings its «Sent» back. No mail version will take it.
pub const SENT_COPY: u8 = 0x02;
/// Distinct from the mail and request signing domains, which use the same key.
const SENT_COPY_SIGNATURE_DOMAIN: &[u8] = b"nightmail:sent-copy-sig:v1";
/// Magic, the [`SENT_COPY`] byte and the copy's own signature around the mail.
pub const SENT_COPY_OVERHEAD: usize = MAGIC.len() + 1 + SIGNATURE_LENGTH;
/// Largest sent copy: the largest mail and [`SENT_COPY_OVERHEAD`]. It fits in the largest envelope bucket, like the
/// mail.
pub const MAX_SENT_COPY_LENGTH: usize = MAX_MAIL_LENGTH + SENT_COPY_OVERHEAD;

/// Why a sent copy is not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentCopyError {
    /// It does not decode (or the mail inside does not). It never says which check failed.
    Invalid,
    /// It decodes, but it is not ours: the mail inside was not sent by this address, or a signature does not check out
    /// against this address's own auth key. Anyone can seal to our key, so this is a forgery.
    Forged,
}

impl fmt::Display for SentCopyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "invalid sent copy or batch",
            Self::Forged => "forged sent copy or batch",
        })
    }
}

impl std::error::Error for SentCopyError {}

/// Does this decrypted envelope hold a sent copy rather than a mail? To check before [`is_e2e_mail`] readers, which
/// take it for a mail of an unknown version.
pub fn is_sent_copy(plaintext: &[u8]) -> bool {
    plaintext.starts_with(MAGIC) && plaintext.get(MAGIC.len()) == Some(&SENT_COPY)
}

/// `"nightmail:e2e" ‖ 0x02 ‖ mail ‖ signature`: the mail exactly as [`sign_mail`] signs it for its recipient, and a
/// signature by the same key over `"nightmail:sent-copy-sig:v1" ‖ "nightmail:e2e" ‖ 0x02 ‖ mail`. The plaintext of the
/// envelope that goes to the sender's own address.
pub fn sign_sent_copy(auth_seed: &[u8; 32], mail: &OutgoingMail<'_>) -> Result<Zeroizing<Vec<u8>>, MailBuildError> {
    let signed = sign_mail(auth_seed, mail)?;
    let mut buffer =
        Zeroizing::new(Vec::with_capacity(SENT_COPY_SIGNATURE_DOMAIN.len() + SENT_COPY_OVERHEAD + signed.len()));
    buffer.extend_from_slice(SENT_COPY_SIGNATURE_DOMAIN);
    buffer.extend_from_slice(MAGIC);
    buffer.push(SENT_COPY);
    buffer.extend_from_slice(&signed);
    let signature = SigningKey::from_bytes(auth_seed).sign(&buffer);
    buffer.drain(..SENT_COPY_SIGNATURE_DOMAIN.len());
    buffer.extend_from_slice(&signature.to_bytes());
    Ok(buffer)
}

/// [`sign_sent_copy`] sealed to the sender's own address `me` (its `addrKey`), whose X-Wing public key is `own_key`,
/// with fresh randomness. The server sees one more envelope delivered to that address, like any mail.
pub fn seal_sent_copy(
    auth_seed: &[u8; 32],
    me: &[u8; 32],
    own_key: &[u8],
    mail: &OutgoingMail<'_>,
) -> Result<Vec<u8>, MailBuildError> {
    check(mail)?;
    let plaintext = sign_sent_copy(auth_seed, mail)?;
    seal_envelope(me, own_key, &plaintext).map_err(|_| MailBuildError::RecipientKey)
}

/// Opens a sent copy ([`is_sent_copy`]) that arrived at our address `me` (its `addrKey`), whose own auth public key is
/// `auth_public`: the mail inside must have been sent from `me`, and both signatures (the mail's and the copy's) must
/// check out against `auth_public`. No registry lookup: the key is our own. The mail comes back with no
/// [`SenderProblem`].
pub fn open_sent_copy(plaintext: &[u8], me: &[u8; 32], auth_public: &[u8; 32]) -> Result<ReceivedMail, SentCopyError> {
    if plaintext.len() > MAX_SENT_COPY_LENGTH || plaintext.len() < SENT_COPY_OVERHEAD || !is_sent_copy(plaintext) {
        return Err(SentCopyError::Invalid);
    }
    let (signed, signature) = plaintext.split_at(plaintext.len() - SIGNATURE_LENGTH);
    let signature: [u8; SIGNATURE_LENGTH] = signature.try_into().map_err(|_| SentCopyError::Invalid)?;
    let mail = decode(&signed[MAGIC.len() + 1..]).ok_or(SentCopyError::Invalid)?;
    let genuine = mail.sender.addr_key == *me
        && verify_in(SENT_COPY_SIGNATURE_DOMAIN, auth_public, signed, &signature)
        && verify(auth_public, mail.payload, &mail.signature);
    if !genuine {
        return Err(SentCopyError::Forged);
    }
    Ok(own_mail(&mail))
}

/// A mail of ours, both its signatures checked against our own key: no [`SenderProblem`].
fn own_mail(mail: &Decoded<'_>) -> ReceivedMail {
    ReceivedMail {
        message_id: mail.message_id,
        date: mail.date,
        sender: mail.sender.into(),
        sender_problem: None,
        recipients: mail.recipients.iter().map(|&party| party.into()).collect(),
        in_reply_to: mail.in_reply_to,
        subject: Zeroizing::new(mail.subject.to_owned()),
        body: Zeroizing::new(mail.body.to_owned()),
    }
}

// ---------- Sent batches (README §4.8) ----------

/// The byte after the magic of a sent batch: many sent mails of one address in one envelope to its own address, under
/// one signature. No mail version will take it, nor `0x09`, `0x0A` or `0x0D` any later mark (a MIME reader would take
/// those for a header line, `inbox::is_unreadable_e2e`).
pub const SENT_BATCH: u8 = 0x03;
/// The layout of the batch after [`SENT_BATCH`]. Another one is refused as invalid.
pub const SENT_BATCH_FORMAT: u8 = 1;
/// Entry kind of a sent mail: its body is the mail exactly as [`sign_mail`] signs it for its recipient. `0x02` is kept
/// for the mailbox state (archived, starred). A new kind of entry is a new kind, never a change inside this one.
pub const SENT_BATCH_MAIL: u8 = 0x01;
/// Entry kind of a long sent mail left as a parcel (`mail::send`): its body is the mail's Message-ID (16 bytes)
/// and the parcel's ticket (`crate::parcel::Ticket::to_bytes`). The parcel holds the mail exactly as [`sign_mail`]
/// signs it; only whoever signed the batch knew the ticket, and the mail's own signature is checked when it is fetched
/// ([`open_own_mail`]). An app from before it skips the entry and keeps the batch opaque.
pub const SENT_BATCH_PARCEL: u8 = 0x03;
/// Distinct from the mail, copy and request signing domains, which use the same key.
const SENT_BATCH_SIGNATURE_DOMAIN: &[u8] = b"nightmail:sent-batch-sig:v1";
/// Magic, [`SENT_BATCH`], format, count and the batch signature: 81 bytes.
pub const SENT_BATCH_OVERHEAD: usize = MAGIC.len() + 1 + 1 + 2 + SIGNATURE_LENGTH;
/// Kind and length before each entry's body.
pub const SENT_BATCH_ENTRY_OVERHEAD: usize = 1 + 4;
/// Largest batch: what one envelope holds. Padded like any envelope, with no floor: a batch of a few short mails is in
/// the same 4 KiB bucket as almost all mail.
pub const MAX_SENT_BATCH_LENGTH: usize = MAX_PLAINTEXT_LENGTH;
/// Most entries in one batch: what the count holds.
pub const MAX_SENT_BATCH_ENTRIES: usize = u16::MAX as usize;
// The largest mail that can be written still goes: alone in a batch of sent copies, as a copy on its own, and inside
// the wrapper of a conversation (`mail::channels`). The envelope holds 1108 bytes less than the one before it did.
const _: () = {
    assert!(SENT_BATCH_OVERHEAD + SENT_BATCH_ENTRY_OVERHEAD + MAX_MAIL_LENGTH <= MAX_SENT_BATCH_LENGTH);
    assert!(MAX_SENT_COPY_LENGTH <= MAX_PLAINTEXT_LENGTH);
    assert!(MAX_MAIL_LENGTH + crate::mail::channels::WRAPPER_OVERHEAD <= MAX_PLAINTEXT_LENGTH);
};

/// A sent batch that cannot be built. It never names a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentBatchBuildError {
    /// No entry, more than [`MAX_SENT_BATCH_ENTRIES`] or more than [`MAX_SENT_BATCH_LENGTH`] bytes: pack the mails into
    /// smaller batches.
    Size,
    /// An entry is not a mail of this address as [`sign_mail`] writes it with this key: written anyway, it would make
    /// the batch opaque to us, never repacked nor deleted.
    Entry,
    /// Nothing can be sealed to our own key.
    OwnKey,
}

impl fmt::Display for SentBatchBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Size => "sent batch out of size",
            Self::Entry => "invalid sent batch entry",
            Self::OwnKey => "unusable own key",
        })
    }
}

impl std::error::Error for SentBatchBuildError {}

/// A long sent mail of a batch, left as a parcel ([`SENT_BATCH_PARCEL`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentParcel {
    pub message_id: [u8; MESSAGE_ID_LENGTH],
    pub ticket: Zeroizing<Vec<u8>>,
}

/// What a sent batch holds for this app.
#[derive(Debug, PartialEq, Eq)]
pub struct SentBatch {
    /// The sent mails taken, in the batch's order.
    pub mails: Vec<ReceivedMail>,
    /// The long ones left as parcels, in the batch's order.
    pub parcels: Vec<SentParcel>,
    /// At least one entry was not taken (a kind this app does not know, or a mail that does not check out): this app
    /// must never repack nor delete the envelope, which may hold what a newer app wrote.
    pub opaque: bool,
}

/// Does this decrypted envelope hold a sent batch rather than a mail or a single copy?
pub fn is_sent_batch(plaintext: &[u8]) -> bool {
    plaintext.starts_with(MAGIC) && plaintext.get(MAGIC.len()) == Some(&SENT_BATCH)
}

/// Bytes of a batch holding mails of these lengths, as [`sign_sent_batch`] writes it.
pub fn sent_batch_length(mail_lengths: impl IntoIterator<Item = usize>) -> usize {
    mail_lengths.into_iter().fold(SENT_BATCH_OVERHEAD, |total, length| {
        total.saturating_add(SENT_BATCH_ENTRY_OVERHEAD).saturating_add(length)
    })
}

/// `"nightmail:e2e" ‖ 0x03 ‖ format ‖ count ‖ (0x01 ‖ length ‖ mail) × count ‖ signature`, the mails being what
/// [`sign_mail`] produced for each recipient, in order, and the signature by the same key over
/// `"nightmail:sent-batch-sig:v1"` and everything before it. The plaintext of the envelope that goes to the sender's
/// own address. Every mail must have been sent from `me` and signed with `auth_seed`, as [`open_sent_batch`] checks.
/// Packing the mails into batches that fit ([`sent_batch_length`]) is the caller's.
pub fn sign_sent_batch<M: AsRef<[u8]>>(
    auth_seed: &[u8; 32],
    me: &[u8; 32],
    mails: &[M],
) -> Result<Zeroizing<Vec<u8>>, SentBatchBuildError> {
    sign_sent_batch_with(auth_seed, me, mails, &[])
}

/// The length of a parcel's entry body ([`SENT_BATCH_PARCEL`]).
pub const SENT_PARCEL_ENTRY: usize = MESSAGE_ID_LENGTH + crate::parcel::TICKET_LENGTH;

/// [`sign_sent_batch`] with, after the mails, the long ones left as parcels (Message-ID and ticket each).
pub fn sign_sent_batch_with<M: AsRef<[u8]>>(
    auth_seed: &[u8; 32],
    me: &[u8; 32],
    mails: &[M],
    parcels: &[([u8; MESSAGE_ID_LENGTH], &[u8])],
) -> Result<Zeroizing<Vec<u8>>, SentBatchBuildError> {
    let lengths = mails.iter().map(|mail| mail.as_ref().len()).chain(parcels.iter().map(|_| SENT_PARCEL_ENTRY));
    let length = sent_batch_length(lengths);
    let count = u16::try_from(mails.len() + parcels.len()).map_err(|_| SentBatchBuildError::Size)?;
    if parcels.iter().any(|(_, ticket)| ticket.len() != crate::parcel::TICKET_LENGTH) {
        return Err(SentBatchBuildError::Entry);
    }
    if count == 0 || length > MAX_SENT_BATCH_LENGTH {
        return Err(SentBatchBuildError::Size);
    }
    let auth_public = SigningKey::from_bytes(auth_seed).verifying_key().to_bytes();
    let ours = |mail: &[u8]| {
        decode(mail).is_some_and(|m| m.sender.addr_key == *me && verify(&auth_public, m.payload, &m.signature))
    };
    if !mails.iter().all(|mail| ours(mail.as_ref())) {
        return Err(SentBatchBuildError::Entry);
    }
    // Written once, after the domain, and signed in place, as in `sign_sent_copy`.
    let mut buffer = Zeroizing::new(Vec::with_capacity(SENT_BATCH_SIGNATURE_DOMAIN.len() + length));
    buffer.extend_from_slice(SENT_BATCH_SIGNATURE_DOMAIN);
    buffer.extend_from_slice(MAGIC);
    buffer.extend_from_slice(&[SENT_BATCH, SENT_BATCH_FORMAT]);
    buffer.extend_from_slice(&count.to_be_bytes());
    for mail in mails {
        let mail = mail.as_ref();
        let mail_length = u32::try_from(mail.len()).map_err(|_| SentBatchBuildError::Size)?;
        buffer.push(SENT_BATCH_MAIL);
        buffer.extend_from_slice(&mail_length.to_be_bytes());
        buffer.extend_from_slice(mail);
    }
    for (message_id, ticket) in parcels {
        buffer.push(SENT_BATCH_PARCEL);
        buffer.extend_from_slice(&(SENT_PARCEL_ENTRY as u32).to_be_bytes());
        buffer.extend_from_slice(message_id);
        buffer.extend_from_slice(ticket);
    }
    let signature = SigningKey::from_bytes(auth_seed).sign(&buffer);
    buffer.drain(..SENT_BATCH_SIGNATURE_DOMAIN.len());
    buffer.extend_from_slice(&signature.to_bytes());
    Ok(buffer)
}

/// [`sign_sent_batch`] sealed to the sender's own address `me`, whose X-Wing public key is `own_key`, with fresh
/// randomness, padded like any envelope.
pub fn seal_sent_batch<M: AsRef<[u8]>>(
    auth_seed: &[u8; 32],
    me: &[u8; 32],
    own_key: &[u8],
    mails: &[M],
) -> Result<Vec<u8>, SentBatchBuildError> {
    if !is_usable_kem_public_key(own_key) {
        return Err(SentBatchBuildError::OwnKey);
    }
    let plaintext = sign_sent_batch(auth_seed, me, mails)?;
    seal_envelope(me, own_key, &plaintext).map_err(|_| SentBatchBuildError::OwnKey)
}

/// The entries of a batch's signed part (`kind`, `body`), if its layout is right: format 1, a count of at least one,
/// and entries that fill it exactly.
fn sent_batch_entries(signed: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let mut reader = Reader { rest: signed.get(MAGIC.len() + 1..)? };
    if reader.array()? != [SENT_BATCH_FORMAT] {
        return None;
    }
    let count = u16::from_be_bytes(reader.array()?);
    if count == 0 {
        return None;
    }
    // An entry takes at least its kind and length: a forged count never reserves more than the bytes can hold.
    let mut entries = Vec::with_capacity(usize::from(count).min(signed.len() / SENT_BATCH_ENTRY_OVERHEAD));
    for _ in 0..count {
        let [kind] = reader.array()?;
        let length = usize::try_from(u32::from_be_bytes(reader.array()?)).ok()?;
        entries.push((kind, reader.take(length)?));
    }
    reader.rest.is_empty().then_some(entries)
}

/// Opens a sent batch ([`is_sent_batch`]) that arrived at our address `me` (its `addrKey`), whose own auth public key
/// is `auth_public`. A layout that is not right is [`SentCopyError::Invalid`]; a batch signature that does not check
/// out against `auth_public` is [`SentCopyError::Forged`]. Then each entry on its own: a mail sent from `me` whose own
/// signature checks out is taken; anything else (a kind this app does not know, a mail that does not decode, is not
/// ours or does not verify) is skipped and the batch comes back [`SentBatch::opaque`]. One bad entry never costs the
/// good ones; the caller logs the skip once. No registry lookup: the key is our own.
pub fn open_sent_batch(plaintext: &[u8], me: &[u8; 32], auth_public: &[u8; 32]) -> Result<SentBatch, SentCopyError> {
    if plaintext.len() > MAX_SENT_BATCH_LENGTH || plaintext.len() < SENT_BATCH_OVERHEAD || !is_sent_batch(plaintext) {
        return Err(SentCopyError::Invalid);
    }
    let (signed, signature) = plaintext.split_at(plaintext.len() - SIGNATURE_LENGTH);
    let signature: [u8; SIGNATURE_LENGTH] = signature.try_into().map_err(|_| SentCopyError::Invalid)?;
    let entries = sent_batch_entries(signed).ok_or(SentCopyError::Invalid)?;
    if !verify_in(SENT_BATCH_SIGNATURE_DOMAIN, auth_public, signed, &signature) {
        return Err(SentCopyError::Forged);
    }
    let mut batch = SentBatch { mails: Vec::with_capacity(entries.len()), parcels: Vec::new(), opaque: false };
    for (kind, body) in entries {
        if kind == SENT_BATCH_PARCEL && body.len() == SENT_PARCEL_ENTRY {
            let (message_id, ticket) = body.split_at(MESSAGE_ID_LENGTH);
            if let (Ok(message_id), Some(_)) = (message_id.try_into(), crate::parcel::Ticket::from_bytes(ticket)) {
                batch.parcels.push(SentParcel { message_id, ticket: Zeroizing::new(ticket.to_vec()) });
                continue;
            }
        }
        let mail = (kind == SENT_BATCH_MAIL).then(|| decode(body)).flatten();
        match mail {
            Some(mail) if mail.sender.addr_key == *me && verify(auth_public, mail.payload, &mail.signature) => {
                batch.mails.push(own_mail(&mail));
            }
            _ => batch.opaque = true,
        }
    }
    Ok(batch)
}

/// A long sent mail of ours fetched from its parcel ([`SENT_BATCH_PARCEL`]): taken only if it decodes, was sent from `me`
/// and its signature checks out against our own auth public key `auth_public`.
pub fn open_own_mail(mail: &[u8], me: &[u8; 32], auth_public: &[u8; 32]) -> Option<ReceivedMail> {
    let decoded = decode(mail)?;
    (decoded.sender.addr_key == *me && verify(auth_public, decoded.payload, &decoded.signature)).then(|| own_mail(&decoded))
}

/// [`open_envelope`] followed by [`open_mail`], for a resolver that can answer right away; an envelope that does not
/// open is [`MailOpenError::Invalid`] too. With the registry lookup (asynchronous), decrypt first and use
/// [`declared_sender`] (module documentation).
pub fn open_mail_envelope(
    kem_seed: &[u8; 32],
    envelope: &[u8],
    me: &Party<'_>,
    resolve_sender: impl FnOnce(&[u8; 32], &str) -> SenderLookup,
) -> Result<ReceivedMail, MailOpenError> {
    let plaintext = open_envelope(kem_seed, &me.addr_key, envelope).map_err(|_| MailOpenError::Invalid)?;
    open_mail(&plaintext, me, resolve_sender)
}

#[cfg(test)]
mod tests;
