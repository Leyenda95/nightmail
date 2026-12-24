//! Types the UI sees: errors, progress with its operation id, and views without internal data. ts-rs generates them
//! into `apps/desktop/src/bindings/` when `cargo test` runs.

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::protocol::{AddressKind, CallProblem, FundsAsset, NameProblem, WalletProblem};
use crate::store::{Address, SlotKey, SlotKind, StoreError};

/// Errors for the UI: fixed codes, no library text or sidecar data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "code", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum OrchError {
    /// The sidecar does not start or answer, or the indexer/proof server still do not answer after retrying.
    MidnightUnavailable,
    /// Sidecar protocol older than the core's (a lower minor than `PROTOCOL_VERSION`), or missing a required method.
    SidecarTooOld,
    /// The app and the deployed contract do not match (neutral wording: "check for an update").
    ContractMismatch,
    /// The deployed contract runs circuits or verifier keys this build does not know, or was changed without notice
    /// (`CONTRACT_UNTRUSTED`): nothing is read from it, proved or sent until an app update knows the change.
    ContractUntrusted,
    /// The block is ahead of the system clock: check the time.
    Clock,
    /// The indexer is behind what was already seen or contradicts the contract. With the `behind` streak at its cap
    /// it persists until `retry_stale` or the next address operation the user asks for (`sync_for_user_address_op`).
    StaleState,
    /// A registry read contradicts what this device saw before (an address with other keys, or gone): the indexer
    /// is lying now or lied before. The read is not used and the user gets an alarm (`orchestrator::pins`).
    RegistryChanged,
    /// This seed already has an included free plan (one per seed, provisionally).
    AlreadyHasPlan,
    /// Invalid configuration (e.g. a non-absolute wallet directory).
    BadConfig,
    /// A bono operation (payment, plan, abandon, faucet) is already running.
    Busy,
    NameRejected {
        reason: NameProblem,
    },
    NameTaken,
    /// No bono has a free slot of that kind.
    NoFreeSlot,
    /// The contract rejected the call locally (nothing was proved or sent).
    CallRejected {
        reason: CallProblem,
    },
    /// The slot's proof cap is exhausted: the slot stays paused in its state (`resume_paused_slot`).
    AttemptsExhausted,
    /// The slot was spent without an address (someone else's name confirmed, or foreign keys on our nullifier).
    SlotBurned,
    /// The mailbox has no name matching the chain (restored or contradictory): ask the user.
    NeedsName,
    /// The given name does not match the chain.
    WrongName,
    /// The alias suffix already belongs to someone else (practically impossible: 60 bits).
    AliasSuffixTaken,
    RelayerRefused,
    RateLimited {
        #[ts(type = "number")]
        retry_after_s: u64,
    },
    /// Issuer or relayer busy, or answering with an error, after retrying.
    ServiceUnavailable,
    /// The NightMail server (relayer or Issuer) does not answer: connection refused or deadline passed after retrying.
    ServerUnreachable,
    CaptchaFailed,
    PaymentFailed,
    /// The server has the paid plan switched off for now (402 `payment_unavailable`): nothing was checked or charged.
    PaymentUnavailable,
    /// The Issuer could not issue.
    IssueFailed,
    /// The receipt is not for our request, is not signed by the published key, or its deadline is invalid.
    BadReceipt,
    /// The issuance or payment is still not visible on chain, or the leaf is claimed by another payment method:
    /// pick it up with `resume`, or the user abandons it with `forget_pending_bono` (once it can no longer land).
    StillPending,
    /// The price changed: re-read it and ask the user.
    PriceChanged,
    InsufficientFunds {
        asset: FundsAsset,
    },
    Wallet {
        reason: WalletProblem,
    },
    Store,
    Internal,
}

impl std::fmt::Display for OrchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "orchestrator error: {self:?}")
    }
}

impl std::error::Error for OrchError {}

impl From<StoreError> for OrchError {
    fn from(_: StoreError) -> Self {
        OrchError::Store
    }
}

/// What keeps the app busy when it is asked to close: the wallet (`Orchestrator::busy_kind`) or mail going out
/// (`Sending`). The UI asks before closing, with words that fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum BusyKind {
    /// Only syncing the wallet to show it (`wallet_balance`). Closing is harmless: the sidecar saves the wallet state
    /// when it closes (and every minute), and the next sync goes on from there.
    WalletSync,
    /// A payment, a plan being obtained, or pending purchases being checked. Closing does not lose it (the journal
    /// entry and the requested leaf are resumed at the next unlock) but leaves it half done until then.
    Payment,
    /// Something had not gone out yet when the window was closed (mail waiting for its turn, copies of «Enviados»,
    /// what the other installations are to be told: `lib::ask_before_exit`). Never the wallet's. The UI offers to
    /// send it now and close; closing without sending does not lose it: it keeps its place on disk and goes at the
    /// next opening.
    Sending,
}

/// Progress of an operation, for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "stage", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum Progress {
    /// Another address operation is running: this one waits its turn.
    Queued,
    RequestingBono,
    WaitingIssuer,
    WaitingInclusion,
    BonoReady {
        n: u32,
    },
    /// Syncing the wallet: how far it is (0-100), once the sidecar knows.
    WalletSyncing {
        percent: Option<u8>,
    },
    Paying,
    Proving,
    Relaying,
    /// A service (Midnight, relayer or Issuer) could not handle the request: retrying after a pause.
    Retrying,
    /// The NightMail server does not answer: retrying after a pause.
    ServerUnreachable,
    /// The saved wallet state could not be used; syncing from scratch (this will take a while).
    WalletStateDiscarded,
    AddressReady,
    Recovering {
        n: u32,
    },
    /// Sending: the recipient is not in the registry yet but may have been created a moment ago, so it is looked up
    /// again for a short while.
    CheckingRecipient,
}

/// A progress event with the operation it belongs to (the caller sets the id with [`tracked`]; 0 = no id).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct ProgressEvent {
    #[ts(type = "number")]
    pub op: u64,
    pub progress: Progress,
}

/// What the orchestrator tells the app: an operation's progress, or that the list of unfinished slots changed
/// without going through the store (a slot started or stopped running: see `Driving`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrchEvent {
    Progress(ProgressEvent),
    PendingChanged,
    /// An alarm about the keys of an address was written down (`store::pins`): the UI reads them again.
    KeyAlarm,
    /// The operation with this id ended. Sent by the app (not the orchestrator) for its background operations, whose
    /// end the UI does not see otherwise; on the same channel as their progress, so it arrives after all of it.
    Ended(u64),
}

/// The current operation: its id and when it started (for the elapsed time in the log).
#[derive(Clone, Copy)]
struct Op {
    id: u64,
    started: Instant,
}

tokio::task_local! {
    static OP: Op;
}

/// Runs `future` with operation id `op`, which its progress events carry.
pub fn tracked<F: Future>(op: u64, future: F) -> impl Future<Output = F::Output> {
    OP.scope(Op { id: op, started: Instant::now() }, future)
}

/// Like [`tracked`], and writes one line to the log when it ends: `kind` (a fixed word), the outcome (`ok` or the
/// error code, which is a fixed code: no names, addresses or ids) and the total duration.
pub async fn logged<T, E: std::fmt::Debug>(
    kind: &'static str,
    op: u64,
    future: impl Future<Output = std::result::Result<T, E>>,
) -> std::result::Result<T, E> {
    let started = Instant::now();
    let result = OP.scope(Op { id: op, started }, future).await;
    log::info!("{}", end_line(kind, op, result.as_ref().err(), started.elapsed()));
    result
}

/// Operation id of the app's background wallet sync at session open. The UI numbers its own operations from 1
/// upwards and never reaches this one.
pub const BACKGROUND_OP: u64 = u64::MAX;

/// An operation id as the log writes it: [`BACKGROUND_OP`] as `background`, any other as its number.
pub(crate) struct OpLabel(pub u64);

impl std::fmt::Display for OpLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 == BACKGROUND_OP { f.write_str("background") } else { write!(f, "{}", self.0) }
    }
}

/// Id of the current operation (0 outside [`tracked`]).
pub(crate) fn current_op() -> u64 {
    OP.try_with(|op| op.id).unwrap_or(0)
}

/// Time since the current operation started (None outside [`tracked`]).
pub(crate) fn op_elapsed() -> Option<Duration> {
    OP.try_with(|op| op.started.elapsed()).ok()
}

/// Log line for a progress step: the stage (and, for some, a count), never personal data.
pub(crate) fn progress_line(op: u64, progress: Progress, elapsed: Option<Duration>) -> String {
    match elapsed {
        Some(elapsed) => format!("[op {}] {progress:?} at {} ms", OpLabel(op), elapsed.as_millis()),
        None => format!("[op -] {progress:?}"),
    }
}

/// Log line for the end of an operation.
fn end_line<E: std::fmt::Debug>(kind: &str, op: u64, error: Option<&E>, elapsed: Duration) -> String {
    let outcome = error.map_or_else(|| "ok".to_owned(), |e| format!("{e:?}"));
    format!("[op {}] {kind} {outcome} in {} ms", OpLabel(op), elapsed.as_millis())
}

/// A slot, for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct SlotId {
    pub n: u32,
    pub kind: AddressKind,
    pub j: u32,
}

impl From<SlotKey> for SlotId {
    fn from(key: SlotKey) -> Self {
        Self { n: key.n, kind: super::to_protocol_kind(key.kind), j: key.j }
    }
}

impl From<SlotId> for SlotKey {
    fn from(id: SlotId) -> Self {
        let kind = match id.kind {
            AddressKind::Mailbox => SlotKind::Mailbox,
            AddressKind::Alias => SlotKind::Alias,
        };
        Self { n: id.n, kind, j: id.j }
    }
}

/// One of our addresses, for the UI (no raw `addr_key`: it goes as hex, which is how MailSync asks for it).
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct AddressView {
    pub addr_key: String,
    pub slot: SlotId,
    /// Full address; empty for a restored mailbox without a name (show "unknown name").
    pub display: String,
    pub name: Option<String>,
    #[ts(type = "number")]
    pub created_at: i64,
    /// Created with the encryption used before: it can no longer send or receive mail, and cannot be changed. Its
    /// stored mail stays; another address has to be created.
    pub outdated: bool,
}

/// `Debug` omits the address and name (personal data).
impl std::fmt::Debug for AddressView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddressView").field("slot", &self.slot).finish_non_exhaustive()
    }
}

impl From<&Address> for AddressView {
    fn from(a: &Address) -> Self {
        Self {
            addr_key: hex::encode(a.addr_key),
            slot: SlotKey { n: a.n, kind: a.kind, j: a.j }.into(),
            display: a.display.clone(),
            name: a.name.clone(),
            created_at: a.created_at,
            outdated: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn progress_carries_the_operation_id() {
        assert_eq!(current_op(), 0);
        assert_eq!(tracked(7, async { current_op() }).await, 7);
    }

    #[tokio::test]
    async fn an_operation_knows_how_long_it_has_run() {
        const NAP: Duration = Duration::from_millis(20);
        assert_eq!(op_elapsed(), None);
        let elapsed = tracked(7, async {
            tokio::time::sleep(NAP).await;
            op_elapsed()
        })
        .await;
        assert!(elapsed.is_some_and(|e| e >= NAP), "{elapsed:?}");
        let (op, elapsed) = logged("create_alias", 8, async {
            tokio::time::sleep(NAP).await;
            Ok::<_, OrchError>((current_op(), op_elapsed()))
        })
        .await
        .unwrap();
        assert_eq!(op, 8);
        assert!(elapsed.is_some_and(|e| e >= NAP), "{elapsed:?}");
        let failed = logged("create_alias", 9, async { Err::<(), _>(OrchError::NameTaken) }).await;
        assert_eq!(failed, Err(OrchError::NameTaken), "the outcome passes through unchanged");
    }

    #[test]
    fn log_lines_carry_only_stage_kind_outcome_and_time() {
        assert_eq!(progress_line(3, Progress::Relaying, Some(Duration::from_millis(4200))), "[op 3] Relaying at 4200 ms");
        assert_eq!(progress_line(3, Progress::BonoReady { n: 2 }, Some(Duration::ZERO)), "[op 3] BonoReady { n: 2 } at 0 ms");
        assert_eq!(progress_line(0, Progress::Retrying, None), "[op -] Retrying");
        // The app's background operation is named, not printed as its reserved number.
        let syncing = Progress::WalletSyncing { percent: Some(7) };
        let line = progress_line(BACKGROUND_OP, syncing, Some(Duration::ZERO));
        assert_eq!(line, "[op background] WalletSyncing { percent: Some(7) } at 0 ms");
        let ok: Option<&OrchError> = None;
        let end = end_line("wallet_at_open", BACKGROUND_OP, ok, Duration::from_millis(5));
        assert_eq!(end, "[op background] wallet_at_open ok in 5 ms");
        let ok: Option<&OrchError> = None;
        assert_eq!(end_line("free_plan", 5, ok, Duration::from_millis(31_250)), "[op 5] free_plan ok in 31250 ms");
        let failed = OrchError::RateLimited { retry_after_s: 60 };
        assert_eq!(
            end_line("create_mailbox", 6, Some(&failed), Duration::from_secs(1)),
            "[op 6] create_mailbox RateLimited { retry_after_s: 60 } in 1000 ms"
        );
    }

    #[test]
    fn views_round_trip_and_hide_personal_data() {
        let key = SlotKey { n: 2, kind: SlotKind::Mailbox, j: 1 };
        assert_eq!(SlotKey::from(SlotId::from(key)), key);
        let alias = SlotKey { n: 0, kind: SlotKind::Alias, j: 3 };
        assert_eq!(SlotKey::from(SlotId::from(alias)), alias);
        let address = Address {
            addr_key: [0xab; 32],
            kind: SlotKind::Mailbox,
            n: 2,
            j: 1,
            display: "juan@nightmail.local".into(),
            name: Some("juan".into()),
            created_at: 5,
        };
        let view = AddressView::from(&address);
        assert_eq!((view.addr_key.as_str(), view.slot), ("ab".repeat(32).as_str(), SlotId::from(key)));
        assert!(!format!("{view:?}").contains("juan"));
        let json = serde_json::to_value(OrchError::NoFreeSlot).unwrap();
        assert_eq!(json, serde_json::json!({ "code": "noFreeSlot" }));
    }
}
