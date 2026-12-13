//! Orchestrator ports: everything outside the core (sidecar, Issuer, relayer, clock and randomness) sits behind a
//! trait so every path can be tested with doubles. Real implementations: `sidecar.rs` and `http.rs`.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::protocol::{
    ChainHead, ContractFindBonosParams, ContractFindBonosResult, ContractHashesParams, ContractHashesResult,
    ContractProveCallParams, ContractProveCallResult, ContractSnapshot, ContractSnapshotParams, InitializeResult, Plan,
    StampCheckpointParams, StampCheckpointResult, StampProveParams, StampProveResult, WalletBalance, WalletBuyBonoParams, WalletBuyBonoResult, WalletFaucetParams,
    WalletFaucetResult, WalletOpenParams,
    WalletOpenResult, WalletReleasePurchaseParams, WalletReleasePurchaseResult,
};
use crate::rpc::RpcError;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Injectable clock and randomness.
pub trait Env: Send + Sync {
    /// Unix seconds UTC.
    fn now(&self) -> i64;
    fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()>;
    /// Uniform integer in `[0, bound)`; 0 if `bound` is 0.
    fn random_below(&self, bound: u64) -> u64;
}

/// System clock, `tokio::time::sleep` and the OS random generator.
pub struct SystemEnv;

impl Env for SystemEnv {
    fn now(&self) -> i64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
        Box::pin(tokio::time::sleep(duration))
    }

    fn random_below(&self, bound: u64) -> u64 {
        // Modulo bias is negligible: the bounds are small (wait seconds, indices).
        if bound == 0 { 0 } else { u64::from_le_bytes(crate::crypto::random_bytes()) % bound }
    }
}

/// What the core asks of `midnight-sidecar` (protocol in `protocol.rs`). Errors are those of `rpc.rs`.
pub trait Chain: Send + Sync {
    /// `initialize` result of the running sidecar (version and methods).
    fn handshake(&self) -> impl Future<Output = Result<InitializeResult, RpcError>> + Send;
    fn hashes(&self, p: &ContractHashesParams) -> impl Future<Output = Result<ContractHashesResult, RpcError>> + Send;
    fn snapshot(&self, p: &ContractSnapshotParams) -> impl Future<Output = Result<ContractSnapshot, RpcError>> + Send;
    fn find_bonos(
        &self,
        p: &ContractFindBonosParams,
    ) -> impl Future<Output = Result<ContractFindBonosResult, RpcError>> + Send;
    fn prove_call(
        &self,
        p: &ContractProveCallParams,
    ) -> impl Future<Output = Result<ContractProveCallResult, RpcError>> + Send;
    /// `stamp.checkpoint`: reads the registry's last checkpoint for the stamps that follow. The only stamp call that
    /// reaches the indexer.
    fn stamp_checkpoint(
        &self,
        p: &StampCheckpointParams,
    ) -> impl Future<Output = Result<StampCheckpointResult, RpcError>> + Send;
    /// `stamp.prove`: the send stamp of one delivery (`crate::stamp`), with what `stamp.checkpoint` last read.
    fn prove_stamp(&self, p: &StampProveParams) -> impl Future<Output = Result<StampProveResult, RpcError>> + Send;
    /// `chain.head`: the time of the node's latest block (no lag, unlike the indexer). Untrusted: see `ChainHead`.
    fn head(&self) -> impl Future<Output = Result<ChainHead, RpcError>> + Send;
    fn wallet_open(&self, p: &WalletOpenParams) -> impl Future<Output = Result<WalletOpenResult, RpcError>> + Send;
    fn wallet_close(&self) -> impl Future<Output = Result<(), RpcError>> + Send;
    /// `wallet.sync`: `on_progress` gets each sync percentage the sidecar reports (`None`: not known yet).
    fn wallet_sync(
        &self,
        on_progress: &(dyn Fn(Option<u8>) + Send + Sync),
    ) -> impl Future<Output = Result<WalletBalance, RpcError>> + Send;
    /// `wallet.faucet`: the sealed TestToken mint, for the relayer.
    fn wallet_faucet(
        &self,
        p: &WalletFaucetParams,
    ) -> impl Future<Output = Result<WalletFaucetResult, RpcError>> + Send;
    /// `wallet.buyBono`: the leaf already there, or the sealed purchase for the relayer.
    fn wallet_buy_bono(
        &self,
        p: &WalletBuyBonoParams,
    ) -> impl Future<Output = Result<WalletBuyBonoResult, RpcError>> + Send;
    /// `wallet.releasePurchase`: a sealed purchase that can never land; its coins go back to the wallet.
    fn wallet_release_purchase(
        &self,
        p: &WalletReleasePurchaseParams,
    ) -> impl Future<Output = Result<WalletReleasePurchaseResult, RpcError>> + Send;
}

// --- Issuer (apps/server/src/issuer/issuer-api.ts) -----------------------------------------------------------

/// What is requested from the Issuer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueRequest<'a> {
    Free { captcha_token: &'a str },
    /// Night Plus by simulated card. It has no period (no monthly or annual).
    Fiat { card_token: &'a str },
}

impl IssueRequest<'_> {
    pub fn plan(&self) -> Plan {
        match self {
            Self::Free { .. } => Plan::Free,
            Self::Fiat { .. } => Plan::Paid,
        }
    }

    /// The period the receipt must carry: `none` for the free plan. Night Plus has no period, but a card request made
    /// before it was dropped comes back with `monthly` or `annual`: `None` accepts any valid one (it is still signed).
    pub fn receipt_period(&self) -> Option<&'static str> {
        match self {
            Self::Free { .. } => Some("none"),
            Self::Fiat { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueState {
    Pending,
    Issued,
    Failed,
}

/// Signed Issuer receipt (v2, `packages/test-vectors/issuer/receipt-v2.json`). Lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub contract: String,
    pub period: String,
    pub insert_by: u64,
    pub signature: String,
    pub public_key: String,
}

/// `Debug` omits the `id` and the receipt (the `id` links to the payment).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueReply {
    pub id: String,
    pub plan: Plan,
    pub state: IssueState,
    pub receipt: Receipt,
}

impl std::fmt::Debug for IssueReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssueReply").field("plan", &self.plan).field("state", &self.state).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssuerError {
    /// 503: too many pending; retry after `retry_after_s`.
    Busy {
        retry_after_s: u64,
    },
    /// 429.
    RateLimited {
        retry_after_s: u64,
    },
    CaptchaFailed,
    PaymentFailed,
    /// 402 `payment_unavailable`: the server has the paid plan switched off; refused before anything else.
    PaymentUnavailable,
    /// 409: that `id` is already requested with the other plan.
    IdConflict,
    /// 404 on `status`.
    NotFound,
    /// 5xx, or a cut-off response: the server answers but cannot serve.
    Unavailable,
    /// No response: connection refused or deadline passed (the server is not running or unreachable).
    Unreachable,
    /// The configured Issuer URL is invalid (waiting will not fix it).
    BadConfig,
    /// Unintelligible response.
    BadResponse,
}

pub trait Issuer: Send + Sync {
    fn request(
        &self,
        id: &str,
        request: &IssueRequest<'_>,
    ) -> impl Future<Output = Result<IssueReply, IssuerError>> + Send;
    fn status(&self, id: &str) -> impl Future<Output = Result<IssueReply, IssuerError>> + Send;
}

// --- Relayer (apps/server/src/relayer/relayer-api.ts) ---------------------------------------------------------

/// Response to `POST /v1/relay`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Submitted {
    /// 202: queued.
    Ticket(String),
    /// 503: not accepted; send the same bytes again after `retry_after_s`.
    Busy { retry_after_s: u64 },
    /// 422 `bad-ttl`: the transaction has too little time left; a new proof is needed.
    BadTtl,
}

/// How a relay ended (`/v1/relay/status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayOutcome {
    Included,
    Rejected,
    Unknown,
    Failed,
    Refused,
    Busy { retry_after_s: u64 },
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketState {
    Queued,
    Done(RelayOutcome),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayError {
    /// 429 from the shared quotas (per client or global): nothing more is relayed until then.
    RateLimited {
        retry_after_s: u64,
    },
    /// 429 marked `limit: "mint"`: only this client's test-token mint cap; its other relays are still accepted.
    MintLimited {
        retry_after_s: u64,
    },
    /// 422 (except `bad-ttl`), 400 or 409: the relayer does not accept it.
    NotRelayable,
    /// 404 for the ticket.
    NotFound,
    /// 5xx, or a cut-off response: the relayer answers but cannot serve.
    Unavailable,
    /// No response: connection refused or deadline passed (the relayer is not running or unreachable).
    Unreachable,
    /// The configured relayer URL is invalid (waiting will not fix it).
    BadConfig,
    BadResponse,
}

pub trait Relayer: Send + Sync {
    /// Does the relayer answer? A cheap check that sends nothing (before requesting a proof).
    fn reachable(&self) -> impl Future<Output = bool> + Send;
    fn submit(&self, tx: &str) -> impl Future<Output = Result<Submitted, RelayError>> + Send;
    fn status(&self, ticket: &str) -> impl Future<Output = Result<TicketState, RelayError>> + Send;
}
