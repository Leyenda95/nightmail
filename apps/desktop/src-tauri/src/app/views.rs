//! Types crossing the core ↔ UI boundary. The UI never receives `raw`, keys or leaf positions. ts-rs generates them
//! into `apps/desktop/src/bindings/` when `cargo test` runs.

use serde::{Deserialize, Deserializer, Serialize};
use ts_rs::TS;
use zeroize::{Zeroize, Zeroizing};

use crate::keys::{KeyError, PasswordWeakness};
use crate::mail::e2e::SenderProblem;
use crate::mail::parser::ParsedMessage;
use crate::mail::parser::inline::InlineImage;
use crate::mail::sync::SyncReport;
use super::config::TestToken;
use crate::orchestrator::{BusyKind, OrchError, ProgressEvent, ResumeReport, slot_limit};
use crate::protocol::WalletBalance;
use crate::store::{
    Address, BonoLeaf, BonoStatus, LostAddress, MessageFilter, MessageFlags, MessageSummary, Plan, SlotKind,
};

/// Application layer errors (orchestrator errors pass through as is, with their own `code`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "code", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum CoreError {
    /// No seed in this profile.
    NoSeed,
    /// This profile already has a seed (it is never overwritten).
    SeedExists,
    /// Wrong password or damaged seed file (indistinguishable).
    WrongPassword,
    /// Too many consecutive failures (unlock, reveal phrase or change password): wait `wait_secs` seconds. From the
    /// 5th failure on; if a wait was already pending, the password was not even checked.
    TooManyAttempts {
        wait_secs: u32,
    },
    InvalidPhrase,
    EmptyPassword,
    /// The seed file or directory is not private.
    InsecureFiles,
    OutOfMemory,
    /// Unlock first.
    NotUnlocked,
    AlreadyUnlocked,
    /// Core settings are missing (registry, receipt key or URLs).
    BadConfig,
    /// Another live app instance has this profile open (`crate::instance`), so this one does not start the core.
    ProfileInUse,
    /// The open profile's network (`account-network`) is there but cannot be read (damaged, unknown or not a plain
    /// file), so the profile never opens: its network is not guessed. A missing file is not this (see
    /// `accounts::read_network`). Only this profile is affected: the others still open.
    ProfileUnreadable,
    /// The local database could not be opened or used.
    Storage,
    NotFound,
    /// Invalid argument (too long or malformed).
    InvalidInput,
    /// Opening another profile while this one is still unlocked or paying, or deleting the open profile while an
    /// operation or payment is in flight. Locking is never refused.
    SessionBusy,
    /// Another profile was opened in this window while the open one was being deleted: nothing was deleted.
    ProfileChanged,
    /// The restore has not finished: `recover` must complete before asking for the plan or addresses.
    RecoveryPending,
    /// This network has no test token, so there is no faucet.
    NoTestToken,
    /// A new password too easy to guess, and why (`keys::check_new_password`): nothing was saved.
    WeakPassword { reason: PasswordWeakness },
    /// The phone or the security key gave no passkey secret, and why (`crate::passkey`): nothing was saved.
    Passkey { reason: crate::passkey::PasskeyError },
    /// The user answered «no» to the system's own confirmation (`crate::native_confirm`): nothing was done.
    Declined,
    /// The open profile is in maximum privacy: it never connects without Tor.
    NeverWithoutTor,
    /// Another installation of the profile signed this one out (`AppEvent::SignedOut`): the unlock does not let the
    /// user in, and the profile is removed from this computer (`commands::leave_signed_out`).
    SignedOut,
    Internal,
}

/// A command error: from the application layer, the orchestrator, a link (`link`) or sending a mail (`mail::send`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(untagged)]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum AppError {
    Core(CoreError),
    Orch(OrchError),
    Link(crate::link::LinkError),
    Send(crate::mail::send::SendError),
    Recipient(RecipientError),
    Copy(super::packs::CopyError),
}

/// Sending stopped at one recipient (`send_mail`): which (`position`, 0 is the first written) and why. Nothing was
/// stored or sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct RecipientError {
    pub position: u8,
    pub error: crate::mail::send::SendError,
}

impl From<crate::mail::send::SendError> for AppError {
    fn from(e: crate::mail::send::SendError) -> Self {
        AppError::Send(e)
    }
}

impl From<crate::link::LinkError> for AppError {
    fn from(e: crate::link::LinkError) -> Self {
        AppError::Link(e)
    }
}

impl From<CoreError> for AppError {
    fn from(e: CoreError) -> Self {
        AppError::Core(e)
    }
}

impl From<crate::passkey::PasskeyError> for AppError {
    fn from(reason: crate::passkey::PasskeyError) -> Self {
        AppError::Core(CoreError::Passkey { reason })
    }
}

impl From<OrchError> for AppError {
    fn from(e: OrchError) -> Self {
        AppError::Orch(e)
    }
}

impl From<crate::store::StoreError> for AppError {
    fn from(_: crate::store::StoreError) -> Self {
        AppError::Core(CoreError::Storage)
    }
}

impl From<KeyError> for CoreError {
    fn from(e: KeyError) -> Self {
        match e {
            KeyError::Locked => CoreError::WrongPassword,
            KeyError::Missing => CoreError::NoSeed,
            KeyError::Exists => CoreError::SeedExists,
            KeyError::InvalidPhrase => CoreError::InvalidPhrase,
            KeyError::EmptyPassword => CoreError::EmptyPassword,
            KeyError::WeakPassword { reason } => CoreError::WeakPassword { reason },
            KeyError::Permissions => CoreError::InsecureFiles,
            KeyError::Memory => CoreError::OutOfMemory,
            KeyError::Io => CoreError::Storage,
            KeyError::TooManyAttempts { wait_secs } => CoreError::TooManyAttempts { wait_secs },
        }
    }
}

impl From<KeyError> for AppError {
    fn from(e: KeyError) -> Self {
        AppError::Core(e.into())
    }
}

/// Password or phrase coming from the UI; this copy is wiped on drop. It is not the only one: Tauri deserialises it
/// from a `Value`, and both the IPC body and that `Value` are freed without wiping (unavoidable with Tauri's IPC).
#[derive(Default)]
pub struct Secret(pub Zeroizing<String>);

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(|s| Secret(Zeroizing::new(s)))
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The recovery phrase, shown once. Wiped on drop (the copy in the IPC response is not).
#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct SeedPhrase {
    pub phrase: String,
}

impl Drop for SeedPhrase {
    fn drop(&mut self) {
        self.phrase.zeroize();
    }
}

impl std::fmt::Debug for SeedPhrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SeedPhrase(..)")
    }
}

/// The words of a new profile, shown before its password is chosen. Not saved anywhere: the core keeps them in
/// memory until `create_seed` (with this `id` and the password) or `discard_seed_draft`. The `id` is not secret: it
/// only ties the save to the words that were shown. Wiped on drop (the copy in the IPC response is not).
#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct SeedDraft {
    pub id: u32,
    pub phrase: String,
}

impl Drop for SeedDraft {
    fn drop(&mut self) {
        self.phrase.zeroize();
    }
}

impl std::fmt::Debug for SeedDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SeedDraft({}, ..)", self.id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct AppStatus {
    pub has_seed: bool,
    /// The profile's network is settled (`accounts::network_chosen`). `false` only for account 1 of a first run:
    /// creating or restoring it starts by asking the network.
    pub network_chosen: bool,
    pub unlocked: bool,
}

/// What a restore on another computer would still miss, and the «Subir todo ahora» under way (the «Privacidad» card).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct UploadStatus {
    /// Sent messages whose copy still waits to go up.
    pub sent: u32,
    /// Read and delete marks waiting (those set ahead too), and copy envelopes waiting to be packed again.
    pub changes: u32,
    /// Over how many of our addresses.
    pub addresses: u32,
    /// An «upload everything now» is under way: `done` of its `total` addresses have had their turn.
    pub running: bool,
    pub done: u32,
    pub total: u32,
    /// Under way, and its first turn has not come yet.
    pub preparing: bool,
    /// Of the last «upload everything now» (under way or over): addresses whose turn left something behind.
    pub left: u32,
    /// Of the last «upload everything now»: the server asked to wait before taking more.
    pub server_wait: bool,
}

/// Whether the NightMail server services used by the app answer (Midnight health is separate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct ServerHealth {
    /// The Mailbox API (mail).
    pub mailbox: bool,
    /// The relayer (carries operations to Midnight).
    pub relayer: bool,
    /// The Issuer (issues bonos).
    pub issuer: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct Quota {
    pub used: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct BonoView {
    pub n: u32,
    pub k: u32,
    pub paid: bool,
    /// Already in the contract's tree.
    pub included: bool,
    /// In the tree, but its period ran out (the registry is past the last period it is good in): it gives no send
    /// stamps until its plan is renewed. Its addresses are not affected.
    pub expired: bool,
}

/// The plan to renew ([`PlanView::renew`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum PlanRenewal {
    Free,
    Paid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct PlanView {
    pub bonos: Vec<BonoView>,
    pub mailboxes: Quota,
    pub aliases: Quota,
    /// Abandoned mailboxes; already counted in `mailboxes.used` (their slot is not freed).
    pub mailboxes_abandoned: u32,
    /// Abandoned aliases; already counted in `aliases.used`.
    pub aliases_abandoned: u32,
    /// The plan in force has expired and can be renewed by asking for it again (the orchestrator then requests the
    /// same bono's next leaf): the paid one if there ever was one and none of its leaves is good now, otherwise the
    /// free one likewise. `null`: nothing to renew, or the registry's period is not known yet.
    pub renew: Option<PlanRenewal>,
}

impl PlanView {
    /// Quota: for each included bono, that of its best leaf (the paid one if any). Used: addresses that exist,
    /// including abandoned ones (their key is never freed). `period`: the registry's period as last read (0 if never),
    /// which tells the leaves that have expired; the quota of addresses does not depend on it.
    pub fn build(bonos: &[BonoLeaf], addresses: &[Address], abandoned: &[Address], period: u32) -> Self {
        let included = |plan| bonos.iter().any(|b| b.plan == plan && b.status == BonoStatus::Included);
        let live = |plan| bonos.iter().any(|b| b.plan == plan && crate::orchestrator::is_live(b, period));
        let renew = if included(Plan::Paid) {
            (!live(Plan::Paid)).then_some(PlanRenewal::Paid)
        } else if included(Plan::Free) {
            (!live(Plan::Free)).then_some(PlanRenewal::Free)
        } else {
            None
        };
        let mut best: std::collections::BTreeMap<u32, Plan> = Default::default();
        for b in bonos.iter().filter(|b| b.status == BonoStatus::Included) {
            let plan = best.entry(b.n).or_insert(b.plan);
            if b.plan == Plan::Paid {
                *plan = Plan::Paid;
            }
        }
        let limit = |kind| best.values().map(|&plan| slot_limit(plan, kind)).sum();
        let count = |list: &[Address], kind| list.iter().filter(|a| a.kind == kind).count() as u32;
        let used = |kind| count(addresses, kind) + count(abandoned, kind);
        Self {
            bonos: bonos
                .iter()
                .map(|b| BonoView {
                    n: b.n,
                    k: b.k,
                    paid: b.plan == Plan::Paid,
                    included: b.status == BonoStatus::Included,
                    expired: b.status == BonoStatus::Included && b.valid_until < period,
                })
                .collect(),
            mailboxes: Quota { used: used(SlotKind::Mailbox), limit: limit(SlotKind::Mailbox) },
            aliases: Quota { used: used(SlotKind::Alias), limit: limit(SlotKind::Alias) },
            mailboxes_abandoned: count(abandoned, SlotKind::Mailbox),
            aliases_abandoned: count(abandoned, SlotKind::Alias),
            renew,
        }
    }
}

/// The embedded payment wallet, for the UI: shielded only (the fees are paid by our sponsor, so there is no NIGHT or
/// DUST to show). Amounts in base units as decimal strings (they do not fit in a `number`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct WalletView {
    /// Payment token balance (`"0"` with no test token or no balance).
    pub token: String,
    /// This network has a TestToken faucet.
    pub faucet: bool,
}

impl WalletView {
    pub fn build(balance: &WalletBalance, token: Option<&TestToken>) -> Self {
        let amount = token.and_then(|t| balance.tokens.iter().find(|b| b.color.eq_ignore_ascii_case(&t.color)));
        Self { token: amount.map_or_else(|| "0".into(), |b| b.amount.clone()), faucet: token.is_some() }
    }
}

/// Message list filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct MessageQuery {
    /// Only those of this address (`addrKey` in hex).
    #[ts(optional)]
    pub addr_key: Option<String>,
    /// `true` archived only, `false` non-archived only; unset, both.
    #[ts(optional)]
    pub archived: Option<bool>,
    pub include_deleted: bool,
    #[ts(optional)]
    pub limit: Option<u32>,
    pub offset: u32,
}

/// Maximum messages per page.
pub const MAX_PAGE: u32 = 500;

impl MessageQuery {
    pub fn filter(&self) -> Result<MessageFilter, CoreError> {
        let addr_key = match &self.addr_key {
            Some(text) => {
                let mut key = [0u8; 32];
                hex::decode_to_slice(text, &mut key).map_err(|_| CoreError::InvalidInput)?;
                Some(key)
            }
            None => None,
        };
        Ok(MessageFilter {
            addr_key,
            include_deleted: self.include_deleted,
            archived: self.archived,
            limit: Some(self.limit.unwrap_or(MAX_PAGE).min(MAX_PAGE)),
            offset: self.offset,
        })
    }
}

/// Why the sender of an end-to-end message did not check out. All but `senderNotFound` are proof that the message is
/// not what it says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum SenderProblemView {
    /// A real message from that sender, signed for another address and passed on to this one.
    WrongRecipient,
    /// The sender's address is not in the registry, even after looking it up again: not proof of a forgery.
    SenderNotFound,
    /// The sender's address belongs to another key, or can never be the key the message names.
    KeyMismatch,
    /// The signature does not check out against the sender's key, or that key cannot sign.
    BadSignature,
    /// Its signed content could no longer be read when it was checked again.
    Undecodable,
}

impl From<SenderProblem> for SenderProblemView {
    fn from(problem: SenderProblem) -> Self {
        match problem {
            SenderProblem::WrongRecipient => Self::WrongRecipient,
            SenderProblem::SenderNotFound => Self::SenderNotFound,
            SenderProblem::KeyMismatch => Self::KeyMismatch,
            SenderProblem::BadSignature => Self::BadSignature,
            SenderProblem::Undecodable => Self::Undecodable,
        }
    }
}

/// A message in the list (no body).
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct MessageView {
    #[ts(type = "number")]
    pub id: i64,
    pub addr_key: String,
    #[ts(type = "number")]
    pub received_at: i64,
    /// `Name <address>` or just the address; the UI always shows the address.
    pub from: Option<String>,
    pub subject: Option<String>,
    #[ts(type = "number | null")]
    pub sent_at: Option<i64>,
    pub preview: Option<String>,
    pub is_read: bool,
    pub starred: bool,
    pub archived: bool,
    pub deleted: bool,
    /// Sealed end to end by another NightMail address (not by the server on arrival).
    pub e2e: bool,
    /// Only with `e2e`: the signature, by the key the registry has for the `from` address, checked out for this
    /// address. Without it, `from` is only what the mail claims.
    pub sender_verified: bool,
    /// Only with `e2e` and not `sender_verified`: the registry did not have the sender yet and it is still being looked
    /// up ("checking sender"). The verdict is not final.
    pub sender_checking: bool,
    /// Only with `e2e`, not `sender_verified` and not `sender_checking`: why the sender did not check out. `null`
    /// there is a message stored by an older version, whose reason was not kept: treat it as not authentic.
    pub sender_problem: Option<SenderProblemView>,
    /// Its conversation: the messages with the same one go together (one address of ours, one correspondent).
    #[ts(type = "number")]
    pub thread_id: i64,
    /// Only on end-to-end mail whose sender checked out: the date the sender signed (Unix seconds, its server's time
    /// when it was sent). The server that delivers it cannot change it, so a mail held back or sealed again for us
    /// shows its real age next to `received_at`. `null` on any other mail: its date is only a claim.
    #[ts(type = "number | null")]
    pub signed_at: Option<i64>,
    /// Only on mail that is not `e2e`: it was handed to the server's anonymous delivery, not taken on its SMTP
    /// entrance, so nothing at all stands behind its `from`: shown as "sender not checked". `false` on
    /// mail stored before this was known.
    pub sender_unchecked: bool,
}

impl std::fmt::Debug for MessageView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageView").field("id", &self.id).finish_non_exhaustive()
    }
}

impl From<&MessageSummary> for MessageView {
    fn from(m: &MessageSummary) -> Self {
        Self {
            id: m.id,
            addr_key: hex::encode(m.addr_key),
            received_at: m.received_at,
            from: m.parsed.from_addr.clone(),
            subject: m.parsed.subject.clone(),
            sent_at: m.parsed.sent_at,
            preview: m.parsed.preview.clone(),
            is_read: m.is_read,
            starred: m.starred,
            archived: m.archived,
            deleted: m.deleted,
            e2e: m.e2e,
            sender_verified: m.sender_verified,
            sender_checking: m.e2e && !m.sender_verified && m.sender_checking,
            sender_problem: m
                .sender_problem
                .filter(|_| m.e2e && !m.sender_verified && !m.sender_checking)
                .map(SenderProblemView::from),
            thread_id: m.thread_id,
            signed_at: m.sender_date.filter(|_| m.e2e && m.sender_verified),
            sender_unchecked: !m.e2e && m.via_smtp == Some(false),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct AttachmentView {
    pub name: Option<String>,
    pub content_type: String,
    #[ts(type = "number")]
    pub size: usize,
}

/// Inline (`cid:`) image of an opened message: PNG, JPEG, GIF or WebP (`mail::parser::inline`).
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct InlineImageView {
    /// `Content-ID` without `<>`.
    pub cid: String,
    /// One from the core's list; the UI uses it as is in `data:<mime>;base64,…`.
    pub mime: String,
    /// Bytes in base64.
    pub data: String,
}

impl std::fmt::Debug for InlineImageView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InlineImageView").field("mime", &self.mime).finish_non_exhaustive()
    }
}

impl From<InlineImage> for InlineImageView {
    fn from(image: InlineImage) -> Self {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        Self { cid: image.cid, mime: image.mime.to_owned(), data: STANDARD.encode(image.bytes) }
    }
}

/// An opened message. `html` is unsanitised: the UI only renders it in an `iframe` with an empty `sandbox`, after
/// DOMPurify and under a CSP that loads nothing remote (see the `mail::parser` contract).
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct MessageDetail {
    pub summary: MessageView,
    pub to: Vec<String>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<AttachmentView>,
    /// The message exceeded the limits or was broken: only headers are available ("incomplete message").
    pub truncated: bool,
    /// It could not be read (unreadable, or set aside by the circuit breaker).
    pub unreadable: bool,
    /// `cid:` images the reader can render (only here, when opened; never in the list).
    pub inline_images: Vec<InlineImageView>,
    /// Inline images not delivered because of the caps.
    #[ts(type = "number")]
    pub inline_omitted: usize,
}

impl std::fmt::Debug for MessageDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageDetail").field("summary", &self.summary).finish_non_exhaustive()
    }
}

impl MessageDetail {
    pub fn build(summary: &MessageSummary, parsed: Option<ParsedMessage>) -> Self {
        let mut view = MessageView::from(summary);
        let Some(p) = parsed else {
            return Self {
                summary: view,
                to: vec![],
                text: None,
                html: None,
                attachments: vec![],
                truncated: false,
                unreadable: true,
                inline_images: vec![],
                inline_omitted: 0,
            };
        };
        // Freshly parsed data wins over stored data (it may have been stored without fields).
        view.from = p.from.clone().or(view.from);
        view.subject = p.subject.clone().or(view.subject);
        view.sent_at = p.date.or(view.sent_at);
        Self {
            summary: view,
            to: p.to,
            text: p.text,
            html: p.html,
            attachments: p
                .attachments
                .into_iter()
                .map(|a| AttachmentView { name: a.name, content_type: a.content_type, size: a.size })
                .collect(),
            truncated: p.truncated,
            unreadable: false,
            inline_images: p.inline.images.into_iter().map(InlineImageView::from).collect(),
            inline_omitted: p.inline.omitted,
        }
    }
}

/// Flag changes; an absent field is left unchanged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct FlagsInput {
    #[ts(optional)]
    pub is_read: Option<bool>,
    #[ts(optional)]
    pub starred: Option<bool>,
    #[ts(optional)]
    pub archived: Option<bool>,
    #[ts(optional)]
    pub deleted: Option<bool>,
}

impl From<FlagsInput> for MessageFlags {
    fn from(f: FlagsInput) -> Self {
        Self { is_read: f.is_read, starred: f.starred, archived: f.archived, deleted: f.deleted }
    }
}

/// Summary of a sync round (without saying which addresses).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct SyncView {
    #[ts(type = "number")]
    pub stored: usize,
    #[ts(type = "number")]
    pub skipped: usize,
    #[ts(type = "number")]
    pub failed: usize,
    #[ts(type = "number")]
    pub deferred: usize,
    /// The new mail within `stored` (arrived at an address that was already caught up): drives the new-mail notice.
    #[ts(type = "number")]
    pub fresh: usize,
}

impl From<SyncReport> for SyncView {
    fn from(r: SyncReport) -> Self {
        Self { stored: r.stored, skipped: r.skipped, failed: r.failed, deferred: r.deferred, fresh: r.fresh }
    }
}

/// What a key alarm is about, for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum KeyAlarmKindView {
    /// The registry showed other keys for an address than the ones this device had seen.
    Changed,
    /// The registry no longer showed an address this device had seen.
    Missing,
    /// The mail server sealed mail for one of our mailboxes with a key that is not that mailbox's.
    ServerSeal,
    /// The mail server keeps refusing the signature of one of our mailboxes: it holds another key for it, or none.
    ServerAuth,
}

/// An alarm about the keys of an address (`key_alarms`), until the user closes the notice. `Debug` omits the address.
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct KeyAlarmView {
    /// What closing the notice passes back (`dismiss_key_alarms`).
    #[ts(type = "number")]
    pub id: i64,
    pub kind: KeyAlarmKindView,
    /// The address, when this device knows it as text (one of ours, or one written to or received from); `null`
    /// for any other address of the registry.
    pub address: Option<String>,
    /// One of this profile's own addresses.
    pub own: bool,
    /// Unix seconds.
    #[ts(type = "number")]
    pub first_at: i64,
}

impl std::fmt::Debug for KeyAlarmView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyAlarmView").field("id", &self.id).field("kind", &self.kind).finish_non_exhaustive()
    }
}

impl From<&crate::store::KeyAlarm> for KeyAlarmView {
    fn from(a: &crate::store::KeyAlarm) -> Self {
        use crate::store::KeyAlarmKind;
        Self {
            id: a.id,
            kind: match a.kind {
                KeyAlarmKind::Changed => KeyAlarmKindView::Changed,
                KeyAlarmKind::Missing => KeyAlarmKindView::Missing,
                KeyAlarmKind::ServerSeal => KeyAlarmKindView::ServerSeal,
                KeyAlarmKind::ServerAuth => KeyAlarmKindView::ServerAuth,
            },
            address: a.address.clone(),
            own: a.own,
            first_at: a.first_at,
        }
    }
}

/// An address that was shown as created and never reached the chain (`lost_addresses`). `Debug` omits the address.
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct LostAddressView {
    /// What closing the notice passes back (`dismiss_lost_addresses`).
    #[ts(type = "number")]
    pub id: i64,
    pub display: String,
    pub kind: crate::protocol::AddressKind,
    /// The app creates it again on its own; `false`: its slot was spent by someone else and cannot be used.
    pub retrying: bool,
}

impl std::fmt::Debug for LostAddressView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LostAddressView")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("retrying", &self.retrying)
            .finish_non_exhaustive()
    }
}

impl From<&LostAddress> for LostAddressView {
    fn from(a: &LostAddress) -> Self {
        Self {
            id: a.id,
            display: a.display.clone(),
            kind: crate::orchestrator::to_protocol_kind(a.kind),
            retrying: a.retrying,
        }
    }
}

/// Core-to-UI event (a single Tauri event channel, `nightmail`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum AppEvent {
    Progress { event: ProgressEvent },
    /// A mail sync round finished.
    Synced { report: SyncView },
    /// A turn resuming unfinished work starts. It is always followed by its result (`Resumed` or `ResumeFailed`)
    /// before another one starts.
    ResumeStarted,
    /// Resuming the work left unfinished at unlock has finished.
    Resumed { report: ResumeReport },
    ResumeFailed { error: OrchError },
    /// The pending restore (resumed at unlock) has finished.
    Recovered { report: crate::recovery::RecoveryReport },
    RecoverFailed { error: OrchError },
    /// Exit was requested during a wallet operation (`busy` says which kind): the app will close by itself when it
    /// finishes, and the UI asks whether to close now anyway (`confirm_exit`).
    ExitDeferred { busy: BusyKind },
    /// An unfinished slot started or stopped running: re-read the list.
    PendingChanged,
    /// The address list or the plan changed (an address abandoned, or shown as created and never on the chain; or what
    /// a restore or a later search of the chain found): re-read addresses, plan, messages and the lost addresses.
    AddressesChanged,
    /// An alarm about the keys of an address was written down (`list_key_alarms`): read them again.
    KeyAlarm,
    /// The wallet sync started in the background when the session opened is running: `percent` (0-100) once the
    /// sidecar knows it. Apart from the operations the UI starts (`Progress`).
    WalletBackgroundSync { percent: Option<u8> },
    /// That background sync ended (synced or failed): nothing of it is shown any more.
    WalletBackgroundSyncEnded,
    /// That background sync finished well: the balance it read, shown without pressing a button. Sent before
    /// `WalletBackgroundSyncEnded`, and not when it failed.
    WalletBackgroundSynced { wallet: WalletView },
    /// Tor changed (connecting, ready, failed, stopped): the whole view, as the `tor_status` command gives it.
    Tor { tor: crate::tor::TorView },
    /// A server asked for proof of work and solving it has taken over 2 s (`solving`: true), or that solve ended
    /// (false). The UI says the server is very busy and this computer is working before it is let in.
    Pow { solving: bool },
    /// The core locked the open profile by itself: the computer slept or its clock went back. The UI
    /// goes to the lock screen, as after «Bloquear».
    Locked,
    /// A pairing began here (a new device of the profile asked and this one answered by itself) or how one goes
    /// changed: the UI reads `get_devices` again, and shows the code to compare wherever the user is.
    Pairing,
    /// Another installation of the profile signed this one out: the UI asks for the profile to be removed from this
    /// computer (`leave_signed_out`) and starts again from the profile list, or the welcome screen.
    SignedOut,
    /// What to show while a passkey is asked to the phone or the security key (`passkey_create`, `passkey_read`).
    Passkey { stage: crate::passkey::Stage },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{TokenBalance, WalletBalance};
    use crate::store::ParsedFields;

    #[test]
    fn wallet_view_takes_the_payment_token_balance() {
        let token = TestToken { address: "aa".into(), color: "c0".into() };
        let tokens = vec![
            TokenBalance { color: "ff".into(), amount: "7".into() },
            TokenBalance { color: "C0".into(), amount: "100".into() },
        ];
        let mut balance = WalletBalance { synced: true, tokens };
        let view = WalletView::build(&balance, Some(&token));
        assert_eq!(view, WalletView { token: "100".into(), faucet: true });
        let without = WalletView::build(&balance, None);
        assert_eq!((without.token.as_str(), without.faucet), ("0", false));
        balance.tokens.clear();
        assert_eq!(WalletView::build(&balance, Some(&token)).token, "0");
    }

    fn leaf(n: u32, k: u32, plan: Plan, status: BonoStatus) -> BonoLeaf {
        BonoLeaf { n, k, plan, id: [0; 32], status, position: None, requested_at: 0, valid_until: u32::MAX }
    }

    fn address(kind: SlotKind, j: u32) -> Address {
        Address { addr_key: [j as u8; 32], kind, n: 0, j, display: String::new(), name: None, created_at: 0 }
    }

    #[test]
    fn plan_quota_uses_the_best_included_leaf_of_each_bono() {
        let free_only = PlanView::build(&[leaf(0, 0, Plan::Free, BonoStatus::Included)], &[], &[], 0);
        assert_eq!((free_only.mailboxes.limit, free_only.aliases.limit), (1, 2));
        let upgraded = PlanView::build(
            &[leaf(0, 0, Plan::Free, BonoStatus::Included), leaf(0, 1, Plan::Paid, BonoStatus::Included)],
            &[address(SlotKind::Mailbox, 0), address(SlotKind::Alias, 0), address(SlotKind::Alias, 1)],
            &[],
            0,
        );
        assert_eq!((upgraded.mailboxes, upgraded.aliases), (Quota { used: 1, limit: 5 }, Quota { used: 2, limit: 20 }));
        assert_eq!((upgraded.mailboxes_abandoned, upgraded.aliases_abandoned), (0, 0));
        // Abandoned addresses count as used and are reported separately.
        let abandoned = PlanView::build(
            &[leaf(0, 0, Plan::Free, BonoStatus::Included)],
            &[address(SlotKind::Alias, 0)],
            &[address(SlotKind::Mailbox, 1), address(SlotKind::Alias, 2), address(SlotKind::Alias, 3)],
            0,
        );
        assert_eq!((abandoned.mailboxes, abandoned.aliases), (Quota { used: 1, limit: 1 }, Quota { used: 3, limit: 2 }));
        assert_eq!((abandoned.mailboxes_abandoned, abandoned.aliases_abandoned), (1, 2));
        let pending = PlanView::build(&[leaf(1, 0, Plan::Paid, BonoStatus::Requested)], &[], &[], 0);
        assert_eq!((pending.mailboxes.limit, pending.bonos[0].included), (0, false));
    }

    /// A plan whose leaf ran out says so and offers its renewal (the paid one if there was one), and stops once the
    /// renewal's leaf is in. The quota of addresses stays: they do not need a good leaf.
    #[test]
    fn an_expired_plan_is_shown_expired_and_offers_its_renewal() {
        let until = |n, k, plan, valid_until| BonoLeaf { valid_until, ..leaf(n, k, plan, BonoStatus::Included) };
        let free = [until(0, 0, Plan::Free, 3)];
        let good = PlanView::build(&free, &[], &[], 3);
        assert_eq!((good.renew, good.bonos[0].expired), (None, false), "good in its last period");
        assert_eq!(PlanView::build(&free, &[], &[], 0).renew, None, "period not read yet: nothing is claimed");
        let over = PlanView::build(&free, &[], &[], 4);
        assert_eq!((over.renew, over.bonos[0].expired), (Some(PlanRenewal::Free), true));
        assert_eq!((over.mailboxes.limit, over.aliases.limit), (1, 2), "the addresses' quota stays");
        // The renewal asked for and not issued yet: still to renew; once in, done.
        let asked = [free[0].clone(), leaf(0, 1, Plan::Free, BonoStatus::Requested)];
        assert_eq!(PlanView::build(&asked, &[], &[], 4).renew, Some(PlanRenewal::Free));
        let renewed = [free[0].clone(), until(0, 1, Plan::Free, 5)];
        let view = PlanView::build(&renewed, &[], &[], 4);
        assert_eq!((view.renew, view.bonos[0].expired, view.bonos[1].expired), (None, true, false));
        // A paid plan that ran out is the one to renew, even with a free leaf still good.
        let paid = [until(0, 0, Plan::Free, 9), until(0, 1, Plan::Paid, 3)];
        assert_eq!(PlanView::build(&paid, &[], &[], 4).renew, Some(PlanRenewal::Paid));
        // Leaves from before periods never expire.
        assert_eq!(PlanView::build(&[leaf(0, 0, Plan::Free, BonoStatus::Included)], &[], &[], 400).renew, None);
    }

    #[test]
    fn errors_serialize_with_a_flat_code() {
        let core = serde_json::to_value(AppError::from(CoreError::WrongPassword)).unwrap();
        assert_eq!(core, serde_json::json!({ "code": "wrongPassword" }));
        let orch = serde_json::to_value(AppError::from(OrchError::NameTaken)).unwrap();
        assert_eq!(orch, serde_json::json!({ "code": "nameTaken" }));
        assert_eq!(CoreError::from(KeyError::Locked), CoreError::WrongPassword);
        assert_eq!(CoreError::from(KeyError::Io), CoreError::Storage);
        let wait = AppError::from(KeyError::TooManyAttempts { wait_secs: 30 });
        assert_eq!(serde_json::to_value(wait).unwrap(), serde_json::json!({ "code": "tooManyAttempts", "waitSecs": 30 }));
    }

    #[test]
    fn secrets_deserialize_and_hide_from_debug() {
        let secret: Secret = serde_json::from_str("\"clave\"").unwrap();
        assert_eq!(secret.0.as_str(), "clave");
        assert_eq!(format!("{secret:?}"), "Secret(..)");
        assert_eq!(format!("{:?}", SeedPhrase { phrase: "a b".into() }), "SeedPhrase(..)");
        assert_eq!(format!("{:?}", SeedDraft { id: 3, phrase: "a b".into() }), "SeedDraft(3, ..)");
    }

    #[test]
    fn message_query_is_bounded_and_checks_the_address() {
        let q: MessageQuery = serde_json::from_str(r#"{"limit": 100000}"#).unwrap();
        assert_eq!(q.filter().unwrap().limit, Some(MAX_PAGE));
        let bad = MessageQuery { addr_key: Some("zz".into()), ..Default::default() };
        assert_eq!(bad.filter().unwrap_err(), CoreError::InvalidInput);
        let ok = MessageQuery { addr_key: Some("11".repeat(32)), ..Default::default() };
        assert_eq!(ok.filter().unwrap().addr_key, Some([0x11; 32]));
    }

    fn summary() -> MessageSummary {
        MessageSummary {
            id: 7,
            addr_key: [1; 32],
            server_id: "s".into(),
            received_at: 10,
            size_bucket: 1,
            parsed: ParsedFields { from_addr: Some("a@b".into()), subject: None, sent_at: None, preview: None },
            is_read: false,
            starred: false,
            archived: false,
            deleted: false,
            e2e: false,
            sender_verified: false,
            sender_problem: None,
            sender_checking: false,
            via_smtp: None,
            thread_id: 7,
            sender_date: None,
        }
    }

    /// The signed date reaches the UI only when the signature checked out; otherwise it is a mere claim.
    #[test]
    fn the_signed_date_is_shown_only_for_a_checked_sender() {
        let dated = MessageSummary { e2e: true, sender_date: Some(5), ..summary() };
        assert_eq!(MessageView::from(&MessageSummary { sender_verified: true, ..dated.clone() }).signed_at, Some(5));
        assert_eq!(MessageView::from(&dated).signed_at, None, "unverified");
        assert_eq!(MessageView::from(&MessageSummary { sender_checking: true, ..dated.clone() }).signed_at, None);
        assert_eq!(MessageView::from(&summary()).signed_at, None, "SMTP mail has none");
    }

    #[test]
    fn message_view_carries_the_end_to_end_verdict() {
        let plain = serde_json::to_value(MessageView::from(&summary())).unwrap();
        assert_eq!((&plain["e2e"], &plain["senderVerified"]), (&false.into(), &false.into()));
        assert_eq!(plain["senderChecking"], false);
        let checked = MessageSummary { e2e: true, sender_verified: true, ..summary() };
        let detail = MessageDetail::build(&checked, None);
        let json = serde_json::to_value(&detail).unwrap();
        assert_eq!((&json["summary"]["e2e"], &json["summary"]["senderVerified"]), (&true.into(), &true.into()));
        let checking = MessageSummary { e2e: true, sender_checking: true, ..summary() };
        assert_eq!(serde_json::to_value(MessageView::from(&checking)).unwrap()["senderChecking"], true);
        // Never "checking" next to a final verdict, nor on SMTP mail.
        for settled in [MessageSummary { sender_verified: true, ..checking.clone() }, MessageSummary { e2e: false, ..checking }] {
            assert!(!MessageView::from(&settled).sender_checking);
        }
    }

    #[test]
    fn message_view_says_why_the_sender_did_not_check_out() {
        let unverified = |problem| MessageSummary { e2e: true, sender_problem: problem, ..summary() };
        for (problem, code) in [
            (SenderProblem::WrongRecipient, "wrongRecipient"),
            (SenderProblem::SenderNotFound, "senderNotFound"),
            (SenderProblem::KeyMismatch, "keyMismatch"),
            (SenderProblem::BadSignature, "badSignature"),
            (SenderProblem::Undecodable, "undecodable"),
        ] {
            let json = serde_json::to_value(MessageView::from(&unverified(Some(problem)))).unwrap();
            assert_eq!(json["senderProblem"], code);
        }
        // Stored before the reason was kept: `null`, which the UI reads as not authentic.
        assert!(serde_json::to_value(MessageView::from(&unverified(None))).unwrap()["senderProblem"].is_null());
        // No reason next to a verdict that has none: verified, still being checked, or not end-to-end mail.
        let some = Some(SenderProblem::SenderNotFound);
        for quiet in [
            MessageSummary { sender_verified: true, ..unverified(some) },
            MessageSummary { sender_checking: true, ..unverified(some) },
            MessageSummary { e2e: false, ..unverified(some) },
        ] {
            assert_eq!(MessageView::from(&quiet).sender_problem, None);
        }
    }

    #[test]
    fn message_detail_prefers_fresh_fields_and_flags_unreadable() {
        let unreadable = MessageDetail::build(&summary(), None);
        assert!(unreadable.unreadable && unreadable.text.is_none());
        let parsed = ParsedMessage { subject: Some("Hola".into()), text: Some("cuerpo".into()), ..Default::default() };
        let detail = MessageDetail::build(&summary(), Some(parsed));
        assert_eq!(detail.summary.subject.as_deref(), Some("Hola"));
        assert_eq!(detail.summary.from.as_deref(), Some("a@b"));
        assert!(!detail.unreadable);
        assert_eq!(format!("{detail:?}"), "MessageDetail { summary: MessageView { id: 7, .. }, .. }");
    }

    #[test]
    fn message_detail_carries_inline_images_as_base64() {
        use crate::mail::parser::inline::{InlineImage, InlineImages};
        let image = InlineImage { cid: "logo@x".into(), mime: "image/png", bytes: b"png".to_vec() };
        let parsed = ParsedMessage { inline: InlineImages { images: vec![image], omitted: 3 }, ..Default::default() };
        let detail = MessageDetail::build(&summary(), Some(parsed));
        assert_eq!(
            detail.inline_images,
            [InlineImageView { cid: "logo@x".into(), mime: "image/png".into(), data: "cG5n".into() }]
        );
        assert_eq!(detail.inline_omitted, 3);
        let json = serde_json::to_value(&detail).unwrap();
        assert_eq!(json["inlineImages"][0]["data"], "cG5n");
        assert_eq!(json["inlineOmitted"], 3);
        let unreadable = MessageDetail::build(&summary(), None);
        assert!(unreadable.inline_images.is_empty() && unreadable.inline_omitted == 0);
    }

    #[test]
    fn flags_input_maps_one_to_one() {
        let f: FlagsInput = serde_json::from_str(r#"{"isRead": true}"#).unwrap();
        assert_eq!(MessageFlags::from(f), MessageFlags { is_read: Some(true), ..Default::default() });
    }
}

/// Whether the open profile was restored with its 24 words (its sent mail from other devices is not here) and, if so,
/// whether its mailboxes are still being fetched for the first time after the restore: the lists say «Restaurando…»
/// instead of looking empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum ProfileRestore {
    /// Created here.
    NotRestored,
    /// Restored a short while ago and not every mailbox has been fetched yet in this opening.
    Restoring,
    Restored,
}
