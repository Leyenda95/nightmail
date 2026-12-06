//! Shielded payment with the embedded wallet, and the TestToken faucet. The wallet is shielded only: what it seals
//! goes to the relayer like any other proof (`prove.rs`, `relay`), and the relayer's payer adds the DUST fee (the
//! sponsor). The user never holds NIGHT or DUST.
//!
//! - The `shielded` method is claimed for the leaf before opening the wallet (`request_leaf`).
//! - The journal entry is written (and rewritten with the time) right before every `wallet.buyBono` call, as soon as
//!   it returns a sealed purchase, and after each relay, so the 35 min cleanup counts from the last one (never from
//!   before a seal: a sealed purchase may land until its TTL, at most 30 min later). Anything other than a result is "unknown" and retried with
//!   the same `id`; the entry is only closed once the leaf is in the tree (or, in `resume`, 35 min later without one).
//! - `wallet.buyBono` either sees the leaf already there, or seals a purchase (recorded in the sidecar's own journal
//!   until its TTL, so the same `id` is never paid twice) that the core then relays. If the relayer or the node
//!   definitely turned it down it can never land: `wallet.releasePurchase` gives its coins back at once. If its outcome
//!   is unknown, the next `wallet.buyBono` waits in the sidecar until it lands or its TTL passes.
//! - The sidecar never submits anything, so nothing of the wallet is ever left in flight: the wallet closes with the
//!   last use.

use serde::{Deserialize, Serialize};

use super::bonos::{BUY_JOURNAL_KIND, BonoInfo, METHOD_SHIELDED, journal_id};
use super::chain::{Tries, call_problem, data_of, remote_error};
use super::ports::{Chain, Issuer, Relayer};
use super::prove::{RelayEnd, Sent};
use super::{BusyKind, OrchError, Orchestrator, Progress, Result};
use crate::protocol::{
    CallProblem, SecretHex, StaleProblem, StaleStateData, WalletBalance, WalletBuyBonoParams, WalletBuyBonoResult,
    WalletFaucetParams, WalletOpenParams, WalletProblem, WalletReleasePurchaseParams, WalletUnavailableData, codes,
};
use crate::rpc::RpcError;
use crate::store::{JournalEntry, Plan};

/// Wallet reopenings or resyncs within one purchase (they do not use up the `buyBono` call cap).
const MAX_WALLET_FIXES: u32 = 2;
/// Sealed mints per faucet request: one more after a definite refusal (nothing was spent).
const MAX_MINTS: u32 = 2;
/// Sealed purchases per payment that the relayer or the node definitely turned down (nothing was spent, the coins
/// were given back): after that the service is failing, not the purchase.
const MAX_REFUSED_PURCHASES: u32 = 3;

/// What is written to the journal before paying. `Debug` omits the `id`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Purchase {
    pub network: String,
    pub contract: String,
    pub id: String,
    pub amount: String,
    pub n: u32,
    pub k: u32,
}

impl std::fmt::Debug for Purchase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Purchase").field("n", &self.n).field("k", &self.k).finish_non_exhaustive()
    }
}

/// What to do after a `wallet.buyBono` error.
#[derive(Debug, PartialEq, Eq)]
enum BuyNext {
    /// Unknown outcome or safe rejection: another call with the same `id`.
    Retry,
    Reopen,
    Resync,
    Fail(OrchError),
}

fn buy_next(error: &RpcError) -> BuyNext {
    let RpcError::Remote { code, data, .. } = error else {
        let unknown = matches!(error, RpcError::Timeout | RpcError::Closed);
        return if unknown { BuyNext::Retry } else { BuyNext::Fail(OrchError::Internal) };
    };
    match *code {
        codes::CANCELLED | codes::UPSTREAM_UNAVAILABLE | codes::PROVER_UNAVAILABLE => BuyNext::Retry,
        codes::WALLET_UNAVAILABLE => match data_of::<WalletUnavailableData>(data).map(|d| d.reason) {
            Some(WalletProblem::NotOpen) => BuyNext::Reopen,
            Some(WalletProblem::NotSynced) => BuyNext::Resync,
            _ => BuyNext::Fail(remote_error(*code, data)),
        },
        codes::CALL_REJECTED => match call_problem(data) {
            CallProblem::WrongAmount | CallProblem::OldPriceExpired => BuyNext::Fail(OrchError::PriceChanged),
            reason => BuyNext::Fail(OrchError::CallRejected { reason }),
        },
        codes::STALE_STATE => {
            let future = data_of::<StaleStateData>(data).is_some_and(|d| d.reason == StaleProblem::Future);
            if future { BuyNext::Fail(OrchError::Clock) } else { BuyNext::Retry }
        }
        code => BuyNext::Fail(remote_error(code, data)),
    }
}

/// How the relay of a sealed transaction ended, for the wallet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    Included,
    /// It can never land: the relayer or the node turned it down, or it was never sent. Its coins may be given back.
    Refused,
    /// It may still land until its TTL.
    Unknown,
}

/// Did a relay that failed with `error` certainly not send the transaction? Only what certainly never reached the
/// chain counts: an error with the relayer's answer lost (no answer, 5xx, a failed status read) may hide a transaction
/// that was sent, and so may any error after a submit of the same bytes went unanswered ([`Sent::unanswered`]).
pub(crate) fn never_sent(error: OrchError, sent: Sent) -> bool {
    if sent.unanswered {
        return false;
    }
    match error {
        // 422 on submit, or the payer refused it (never sent).
        OrchError::RelayerRefused => true,
        // A 429 or a bad relayer URL before any ticket: the relayer never took it.
        OrchError::RateLimited { .. } | OrchError::BadConfig => !sent.ticket,
        _ => false,
    }
}

impl<C: Chain, I: Issuer, R: Relayer> Orchestrator<C, I, R> {
    /// Shielded payment: open → sync → buyBono (with the accepted amount) → relay. The wallet closes with the last use.
    pub async fn pay_shielded(&self, amount: &str) -> Result<BonoInfo> {
        let _guard = self.bono_lock(BusyKind::Payment)?;
        let (n, k) = self.choose_leaf(Plan::Paid).await?;
        let id = self.request_leaf(n, k, Plan::Paid, METHOD_SHIELDED).await?;
        let purchase = Purchase {
            network: self.d.config.network.clone(),
            contract: self.d.config.contract_address.clone(),
            id: id.clone(),
            amount: amount.into(),
            n,
            k,
        };
        self.with_wallet(self.prepare_and_buy(&purchase)).await?;
        self.include(n, k, Plan::Paid, &id, Some(journal_id(n, k))).await
    }

    async fn prepare_and_buy(&self, purchase: &Purchase) -> Result<()> {
        self.sync_wallet().await?;
        self.emit(Progress::Paying);
        self.buy(purchase).await
    }

    /// Writes (or rewrites with the current time) the purchase in the journal.
    async fn journal_purchase(&self, purchase: &Purchase) -> Result<()> {
        let entry = JournalEntry {
            id: journal_id(purchase.n, purchase.k),
            kind: BUY_JOURNAL_KIND.into(),
            payload: serde_json::to_vec(purchase).map_err(|_| OrchError::Internal)?,
            started_at: self.now(),
        };
        self.db(move |s| s.put_journal(&entry)).await
    }

    pub(super) async fn open_wallet(&self) -> Result<()> {
        let keys = &self.d.keys;
        let params = WalletOpenParams {
            seed: SecretHex::from_bytes(&keys.wallet_seed()),
            state_key: SecretHex::from_bytes(&keys.wallet_state_key()),
            state_dir: self.d.config.wallet_state_dir.clone(),
        };
        let chain = &self.d.chain;
        match self.call_sidecar(false, |_| chain.wallet_open(&params)).await {
            Ok(opened) => {
                if opened.state_discarded {
                    self.emit(Progress::WalletStateDiscarded);
                }
                Ok(())
            }
            // The sidecar says so only once the wallet is really open (an open still in progress is waited for and
            // answered with its result, and a close waits for it), so it is usable.
            Err(OrchError::Wallet { reason: WalletProblem::AlreadyOpen }) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Balance of the embedded wallet (opens, syncs and closes).
    pub async fn wallet_balance(&self) -> Result<WalletBalance> {
        let _guard = self.bono_lock(BusyKind::WalletSync)?;
        self.with_wallet(self.sync_wallet()).await
    }

    /// Closes the wallet (best effort).
    pub(crate) async fn close_wallet(&self) {
        let _ = self.d.chain.wallet_close().await;
    }

    pub(super) async fn sync_wallet(&self) -> Result<WalletBalance> {
        self.sync_wallet_from(Tries::default()).await
    }

    /// The background sync at session open ([`Orchestrator::sync_at_open`]): gives up at the first timeout, without
    /// retrying (a cold sync can take up to `WALLET_SYNC` per call); the next unlock tries again. A foreground sync
    /// keeps the usual retries.
    pub(super) async fn sync_wallet_in_background(&self) -> Result<WalletBalance> {
        self.sync_wallet_from(Tries::no_timeout_retries()).await
    }

    async fn sync_wallet_from(&self, tries: Tries) -> Result<WalletBalance> {
        self.emit(Progress::WalletSyncing { percent: None });
        let chain = &self.d.chain;
        let on_progress = |percent| self.emit(Progress::WalletSyncing { percent });
        self.call_sidecar_with(false, tries, |_| chain.wallet_sync(&on_progress)).await
    }

    /// `wallet.buyBono` with the same `id` and the relay of what it seals: at most `max_buy_calls` unknown outcomes
    /// (an error that may hide a sealed purchase, or a relay end that may still land) and `MAX_REFUSED_PURCHASES`
    /// definite refusals; reopening or resyncing the wallet does not use up those caps (it has its own). Before each
    /// call the relayer must answer: nothing is sealed (and no coin booked) while it is down.
    async fn buy(&self, purchase: &Purchase) -> Result<()> {
        let params = WalletBuyBonoParams {
            contract_address: self.contract(),
            id: purchase.id.clone(),
            amount: purchase.amount.clone(),
        };
        let (mut unknown, mut refused, mut fixes) = (0, 0, 0);
        loop {
            self.relay_allowed()?;
            self.wait_for_relayer().await?;
            self.journal_purchase(purchase).await?;
            let error = match self.d.chain.wallet_buy_bono(&params).await {
                Ok(WalletBuyBonoResult::Included { .. }) => return Ok(()),
                Ok(WalletBuyBonoResult::Sealed { tx, expires_at }) => {
                    match self.relay_purchase(purchase, &params, &tx, expires_at).await? {
                        Delivery::Included => return Ok(()),
                        Delivery::Refused => {
                            refused += 1;
                            if refused >= MAX_REFUSED_PURCHASES {
                                return Err(OrchError::ServiceUnavailable);
                            }
                        }
                        Delivery::Unknown => {
                            unknown += 1;
                            if unknown >= self.d.config.retry.max_buy_calls {
                                return Err(OrchError::StillPending);
                            }
                        }
                    }
                    continue;
                }
                Err(e) => e,
            };
            // The last call's time is when it returned (it may have taken up to 45 min).
            self.journal_purchase(purchase).await?;
            match buy_next(&error) {
                BuyNext::Retry => {
                    unknown += 1;
                    if unknown >= self.d.config.retry.max_buy_calls {
                        return Err(OrchError::StillPending);
                    }
                    self.sleep(self.d.config.retry.transient_wait).await;
                }
                BuyNext::Fail(e) => return Err(e),
                fix => {
                    fixes += 1;
                    if fixes > MAX_WALLET_FIXES {
                        return Err(OrchError::MidnightUnavailable);
                    }
                    if fix == BuyNext::Reopen {
                        self.open_wallet().await?
                    } else {
                        self.sync_wallet().await.map(drop)?
                    }
                }
            }
        }
    }

    /// Relays a sealed purchase. If it certainly never reached the chain, its coins are given back
    /// (`wallet.releasePurchase`) so the next call can pay again at once; an error that leaves it unknown keeps it in
    /// both journals (it may still land until its TTL).
    ///
    /// The core journal is stamped as soon as the purchase is sealed: `buyBono` may take many minutes, and the sealed
    /// purchase may land until its TTL (at most 30 min after sealing), so the 35 min cleanup must count from here even
    /// if the relay is cut off (the app locked or closed) and never stamps it again.
    async fn relay_purchase(
        &self,
        purchase: &Purchase,
        params: &WalletBuyBonoParams,
        tx: &str,
        expires_at: u64,
    ) -> Result<Delivery> {
        self.journal_purchase(purchase).await?;
        let mut sent = Sent::default();
        let end = self.relay(tx, None, &mut sent).await;
        self.journal_purchase(purchase).await?;
        let refused = match &end {
            Ok(RelayEnd::Included) => return Ok(Delivery::Included),
            Ok(RelayEnd::Reprove { refused }) => *refused,
            Err(e) => never_sent(*e, sent),
        };
        if refused {
            let release = WalletReleasePurchaseParams {
                contract_address: params.contract_address.clone(),
                id: params.id.clone(),
                expires_at,
            };
            // Best effort: if it fails, the wallet frees those coins by itself once the TTL passes.
            let _ = self.d.chain.wallet_release_purchase(&release).await;
        }
        match end {
            Ok(_) => Ok(if refused { Delivery::Refused } else { Delivery::Unknown }),
            Err(e) => Err(e),
        }
    }

    /// Mints TestToken (test networks only) to the wallet's own key: the sidecar seals the mint and the relayer's
    /// payer pays its fee. Not idempotent: a mint is repeated only after a definite refusal (nothing was minted).
    /// An unknown outcome is `StillPending` (the token may still arrive). Closes the wallet.
    pub async fn faucet(&self, token_address: &str, amount: &str) -> Result<()> {
        let _guard = self.bono_lock(BusyKind::Payment)?;
        self.mint_allowed()?;
        self.with_wallet(self.faucet_once(token_address, amount)).await
    }

    async fn faucet_once(&self, token_address: &str, amount: &str) -> Result<()> {
        self.sync_wallet().await?;
        let params = WalletFaucetParams { token_address: token_address.into(), amount: amount.into() };
        let (mut mints, mut fixes) = (0, 0);
        loop {
            self.mint_allowed()?;
            self.wait_for_relayer().await?;
            self.emit(Progress::Proving);
            // Only repeated after safe rejections: `not-synced` comes before building (`walletCall.ts`, `keysOf`).
            let sealed = match self.d.chain.wallet_faucet(&params).await {
                Ok(sealed) => sealed,
                Err(RpcError::Remote { code, data, .. }) => match remote_error(code, &data) {
                    OrchError::Wallet { reason: WalletProblem::NotSynced } if fixes < MAX_WALLET_FIXES => {
                        fixes += 1;
                        self.sync_wallet().await?;
                        continue;
                    }
                    e => return Err(e),
                },
                Err(_) => return Err(OrchError::MidnightUnavailable),
            };
            mints += 1;
            let end = self.relay(&sealed.tx, None, &mut Sent::default()).await?;
            match end {
                RelayEnd::Included => return Ok(()),
                RelayEnd::Reprove { refused: true } if mints < MAX_MINTS => {}
                RelayEnd::Reprove { refused: true } => return Err(OrchError::ServiceUnavailable),
                RelayEnd::Reprove { refused: false } => return Err(OrchError::StillPending),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(code: i64, data: serde_json::Value) -> RpcError {
        RpcError::Remote { code, message: String::new(), data: Some(data) }
    }

    #[test]
    fn buy_errors() {
        use crate::protocol::FundsAsset;
        use serde_json::json;
        assert_eq!(buy_next(&RpcError::Timeout), BuyNext::Retry);
        assert_eq!(buy_next(&RpcError::Closed), BuyNext::Retry);
        assert_eq!(buy_next(&RpcError::BadResponse("x".into())), BuyNext::Fail(OrchError::Internal));
        assert_eq!(buy_next(&remote(codes::CANCELLED, json!(null))), BuyNext::Retry);
        assert_eq!(buy_next(&remote(codes::UPSTREAM_UNAVAILABLE, json!(null))), BuyNext::Retry);
        assert_eq!(buy_next(&remote(codes::PROVER_UNAVAILABLE, json!(null))), BuyNext::Retry);
        let wallet = |r: &str| remote(codes::WALLET_UNAVAILABLE, json!({ "reason": r }));
        assert_eq!(buy_next(&wallet("not-open")), BuyNext::Reopen);
        assert_eq!(buy_next(&wallet("not-synced")), BuyNext::Resync);
        assert_eq!(buy_next(&wallet("in-use")), BuyNext::Fail(OrchError::Wallet { reason: WalletProblem::InUse }));
        assert_eq!(buy_next(&wallet("?")), BuyNext::Fail(OrchError::Internal), "no reason: none is made up");
        let rejected = |r: &str| remote(codes::CALL_REJECTED, json!({ "reason": r }));
        assert_eq!(buy_next(&rejected("wrong-amount")), BuyNext::Fail(OrchError::PriceChanged));
        assert_eq!(buy_next(&rejected("old-price-expired")), BuyNext::Fail(OrchError::PriceChanged));
        let token = BuyNext::Fail(OrchError::CallRejected { reason: CallProblem::WrongToken });
        assert_eq!(buy_next(&rejected("wrong-token")), token);
        let stale = |r: &str| remote(codes::STALE_STATE, json!({ "reason": r, "ageMs": 1 }));
        assert_eq!(buy_next(&stale("future")), BuyNext::Fail(OrchError::Clock));
        assert_eq!(buy_next(&stale("old")), BuyNext::Retry);
        let token = BuyNext::Fail(OrchError::InsufficientFunds { asset: FundsAsset::Token });
        assert_eq!(buy_next(&remote(codes::INSUFFICIENT_FUNDS, json!({ "asset": "token" }))), token);
        assert_eq!(buy_next(&remote(codes::INSUFFICIENT_FUNDS, json!({ "asset": "dust" }))), BuyNext::Fail(OrchError::Internal));
        assert_eq!(buy_next(&remote(codes::INSUFFICIENT_FUNDS, json!(null))), BuyNext::Fail(OrchError::Internal));
    }

    #[test]
    fn only_what_certainly_never_reached_the_chain_is_released() {
        let (none, ticket) = (Sent::default(), Sent { ticket: true, unanswered: false });
        assert!(never_sent(OrchError::RelayerRefused, none) && never_sent(OrchError::RelayerRefused, ticket));
        let limited = OrchError::RateLimited { retry_after_s: 5 };
        assert!(never_sent(limited, none), "429 on submit: never taken");
        assert!(!never_sent(limited, ticket), "429 while reading the ticket: it was queued");
        assert!(never_sent(OrchError::BadConfig, none));
        for unknown in [OrchError::ServerUnreachable, OrchError::ServiceUnavailable, OrchError::StillPending] {
            assert!(!never_sent(unknown, none), "{unknown:?}: the answer may be lost");
        }
        // An earlier submit of the same bytes went unanswered: that copy may be queued, whatever the later answer.
        let unanswered = Sent { ticket: false, unanswered: true };
        for refusal in [OrchError::RelayerRefused, limited, OrchError::BadConfig] {
            assert!(!never_sent(refusal, unanswered), "{refusal:?} after an unanswered submit");
        }
    }

    #[test]
    fn purchase_debug_hides_the_id() {
        let purchase =
            Purchase { network: "x".into(), contract: "c".into(), id: "5151".into(), amount: "1".into(), n: 1, k: 0 };
        assert!(!format!("{purchase:?}").contains("5151"));
    }
}
