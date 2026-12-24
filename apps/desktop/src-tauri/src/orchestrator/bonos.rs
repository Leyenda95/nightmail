//! Bono flows with the Issuer: free plan (simulated CAPTCHA) and simulated card payment. The shielded payment lives
//! in `wallet.rs`; the shared parts (requested leaf, claimed method, inclusion) live here.
//!
//! - `n` is the next free one; upgrading the plan keeps `n`, uses `k + 1` and plan `paid`; so does a renewal. An
//!   unfinished request (leaf `requested`) is repeated with the same `id` (the Issuer and `wallet.buyBono` are
//!   idempotent per `id`).
//! - One free plan per seed, counting only included ones (provisional).
//! - A leaf is paid by exactly one method: the method is claimed in the store (with the leaf, in one transaction)
//!   before any external call; another method on the same leaf gets `StillPending`. Only inclusion or
//!   `forget_pending_bono` release it. One bono operation at a time (`bono_lock`).
//! - After issuance: `findBonos` → position and expiry → `mark_bono_included_and_raise` (marks it and raises the
//!   ratchet with a backed value, in one transaction). It pays for addresses at once, and for send stamps once a
//!   checkpoint of the registry covers its leaf (`crate::stamp`).
//! - A leaf is good until the registry period after the one it was issued in (`validUntil`, part of the leaf, read
//!   back from the registry: `find_bono_leaves`). Addresses do not need a good leaf; send stamps do. A plan whose
//!   leaf expired is renewed by asking for it again: the same bono's next leaf ([`pick_leaf`]). The plan's view says
//!   when it has expired and which plan to renew (`app::views::PlanView::renew`).

use serde::Serialize;
use ts_rs::TS;

use super::http::{ExpectedReceipt, verify_receipt};
use super::prove::Holdup;
use super::ports::{Chain, IssueReply, IssueRequest, IssueState, Issuer, IssuerError, Receipt, Relayer};
use super::{BusyKind, OrchError, Orchestrator, Progress, Result, bytes32, to_protocol_plan};
use crate::protocol::{HashOp, Plan as WirePlan};
use crate::store::{BonoLeaf, BonoStatus, Plan};

/// `validUntil` of a leaf that never expires (one from before periods), and of one not included yet.
pub(crate) const NO_EXPIRY: u32 = u32::MAX;
/// Kind of the shielded purchase journal entries.
pub(crate) const BUY_JOURNAL_KIND: &str = "buy-bono";
/// Maximum receipt insertion deadline: the Issuer's (3900 s) plus a clock margin.
const RECEIPT_MAX_AHEAD_S: i64 = 3900 + 300;
/// Claimable payment methods (value of `method/<n>/<k>`).
pub(crate) const METHOD_FREE: &str = "free";
/// Night Plus by simulated card. Leaves claimed before the period was dropped keep `fiat:monthly` or `fiat:annual`.
const METHOD_FIAT: &str = "fiat";
pub(crate) const METHOD_SHIELDED: &str = "shielded";

pub(crate) fn receipt_key(n: u32, k: u32) -> String {
    format!("receipt/{n}/{k}")
}

pub(crate) fn journal_id(n: u32, k: u32) -> String {
    format!("{BUY_JOURNAL_KIND}/{n}/{k}")
}

pub(crate) fn method_key(n: u32, k: u32) -> String {
    format!("method/{n}/{k}")
}

/// A ready bono. Neither `Debug` nor the UI sees the position (it identifies the leaf in the tree).
#[derive(Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct BonoInfo {
    pub n: u32,
    pub k: u32,
    pub plan: WirePlan,
    #[serde(skip)]
    pub position: u32,
}

/// `Debug` of a bono leaf without `id` or position (they identify the leaf): only `(n, k, plan)`.
pub(crate) fn debug_leaf(
    f: &mut std::fmt::Formatter<'_>,
    name: &str,
    (n, k, plan): (u32, u32, WirePlan),
) -> std::fmt::Result {
    f.debug_struct(name).field("n", &n).field("k", &k).field("plan", &plan).finish_non_exhaustive()
}

impl std::fmt::Debug for BonoInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        debug_leaf(f, "BonoInfo", (self.n, self.k, self.plan))
    }
}

/// Is this leaf included and still good in registry period `period`?
pub(crate) fn is_live(leaf: &BonoLeaf, period: u32) -> bool {
    leaf.status == BonoStatus::Included && leaf.valid_until >= period
}

/// Which leaf to request, the registry being in `period`:
///
/// 1. An unfinished one of the same plan.
/// 2. A renewal: the last bono that had an included leaf of this plan and has none of it good any more (expired) gets
///    its next leaf (same `n`, next `k`). The same secret, so the same addresses and the same daily quota go on.
/// 3. For a paid plan, the upgrade of the last included free bono without a paid leaf (same `n`, next `k`).
/// 4. Otherwise a new bono.
pub(crate) fn pick_leaf(bonos: &[BonoLeaf], plan: Plan, period: u32) -> (u32, u32) {
    if let Some(b) = bonos.iter().find(|b| b.status == BonoStatus::Requested && b.plan == plan) {
        return (b.n, b.k);
    }
    let next_k = |n: u32| bonos.iter().filter(|b| b.n == n).map(|b| b.k + 1).max().unwrap_or(0);
    let of_plan = |n: u32| bonos.iter().filter(move |b| b.n == n && b.plan == plan && b.status == BonoStatus::Included);
    let expired = bonos
        .iter()
        .map(|b| b.n)
        .filter(|&n| of_plan(n).next().is_some() && !of_plan(n).any(|b| is_live(b, period)))
        .max();
    if let Some(n) = expired {
        return (n, next_k(n));
    }
    let has_paid = |n: u32| bonos.iter().any(|b| b.n == n && b.plan == Plan::Paid);
    let upgradable = bonos
        .iter()
        .filter(|b| plan == Plan::Paid && b.status == BonoStatus::Included && b.plan == Plan::Free && !has_paid(b.n))
        .map(|b| b.n)
        .max();
    match upgradable {
        Some(n) => (n, next_k(n)),
        None => (bonos.iter().map(|b| b.n + 1).max().unwrap_or(0), 0),
    }
}

/// Is this claimed method the card one (`fiat`, or `fiat:monthly` | `fiat:annual` from before Night Plus)?
fn is_card_method(method: &str) -> bool {
    matches!(method, METHOD_FIAT | "fiat:monthly" | "fiat:annual")
}

fn issuer_error(error: IssuerError) -> OrchError {
    match error {
        IssuerError::RateLimited { retry_after_s } => OrchError::RateLimited { retry_after_s },
        IssuerError::CaptchaFailed => OrchError::CaptchaFailed,
        IssuerError::PaymentFailed => OrchError::PaymentFailed,
        IssuerError::PaymentUnavailable => OrchError::PaymentUnavailable,
        // The Issuer holds the leaf with the other plan: wait or abandon it (provisional).
        IssuerError::IdConflict => OrchError::StillPending,
        IssuerError::Unreachable => OrchError::ServerUnreachable,
        IssuerError::BadConfig => OrchError::BadConfig,
        IssuerError::Busy { .. } | IssuerError::NotFound | IssuerError::Unavailable | IssuerError::BadResponse => {
            OrchError::ServiceUnavailable
        }
    }
}

impl<C: Chain, I: Issuer, R: Relayer> Orchestrator<C, I, R> {
    /// Free plan: CAPTCHA (simulated: the configured token) → Issuer → issuance → leaf in the tree. Only one per seed:
    /// with one already included and still good, `AlreadyHasPlan`. One whose period ran out does not count: asking
    /// again renews it (the bono's next leaf, see [`pick_leaf`]).
    pub async fn request_free_plan(&self) -> Result<BonoInfo> {
        let _guard = self.bono_lock(BusyKind::Payment)?;
        let bonos = self.db(|s| s.list_bonos()).await?;
        let period = self.period_for(&bonos).await?;
        if bonos.iter().any(|b| b.plan == Plan::Free && is_live(b, period)) {
            return Err(OrchError::AlreadyHasPlan);
        }
        let token = self.d.config.captcha_token.clone();
        self.issue(IssueRequest::Free { captcha_token: &token }, METHOD_FREE.into()).await
    }

    /// Simulated card payment of Night Plus (no period, the bono does not expire for now). If the leaf was already
    /// claimed by a card payment (also one from before the period was dropped), that same request is repeated.
    pub async fn pay_fiat(&self) -> Result<BonoInfo> {
        let _guard = self.bono_lock(BusyKind::Payment)?;
        let (n, k) = self.choose_leaf(Plan::Paid).await?;
        let claimed = self.db(move |s| s.get_meta(&method_key(n, k))).await?;
        let claimed = claimed.and_then(|v| String::from_utf8(v).ok()).filter(|m| is_card_method(m));
        let method = claimed.unwrap_or_else(|| METHOD_FIAT.into());
        let token = self.d.config.card_token.clone();
        self.issue(IssueRequest::Fiat { card_token: &token }, method).await
    }

    async fn issue(&self, request: IssueRequest<'_>, method: String) -> Result<BonoInfo> {
        let plan = if request.plan() == WirePlan::Paid { Plan::Paid } else { Plan::Free };
        let (n, k) = self.choose_leaf(plan).await?;
        let id = self.request_leaf(n, k, plan, &method).await?;
        // With a receipt already saved (a retry) do not request again: wait for that request's issuance.
        let state = if self.saved_receipt(n, k).await? {
            IssueState::Pending
        } else {
            self.emit(Progress::RequestingBono);
            let reply = self.ask_issuer(&id, &request).await?;
            self.save_receipt(n, k, &reply).await?;
            reply.state
        };
        if let Err(e) = self.wait_issued(&id, state).await {
            if e == OrchError::IssueFailed {
                // The Issuer will not issue that request: the receipt is void and a new request can be made.
                self.db(move |s| s.set_meta(&receipt_key(n, k), &[])).await?;
            }
            return Err(e);
        }
        self.include(n, k, plan, &id, None).await
    }

    pub(crate) async fn choose_leaf(&self, plan: Plan) -> Result<(u32, u32)> {
        let bonos = self.db(|s| s.list_bonos()).await?;
        let period = self.period_for(&bonos).await?;
        Ok(pick_leaf(&bonos, plan, period))
    }

    /// The registry's period now, to tell which of `bonos` have expired. Read from the registry only if one of them
    /// can expire at all (without that, the period changes nothing and 0 is answered).
    async fn period_for(&self, bonos: &[BonoLeaf]) -> Result<u32> {
        if bonos.iter().any(|b| b.status == BonoStatus::Included && b.valid_until != NO_EXPIRY) {
            Ok(self.head().await?.period)
        } else {
            Ok(0)
        }
    }

    async fn saved_receipt(&self, n: u32, k: u32) -> Result<bool> {
        Ok(self.db(move |s| s.get_meta(&receipt_key(n, k))).await?.is_some_and(|v| !v.is_empty()))
    }

    /// Computes `id_k` and, in one transaction, records the leaf as requested and claims `method` for it. If another
    /// method already holds it: `StillPending`.
    pub(crate) async fn request_leaf(&self, n: u32, k: u32, plan: Plan, method: &str) -> Result<String> {
        let id = self.hash(HashOp::IdK { s: self.bono_secret(n), k }).await?;
        let leaf = BonoLeaf {
            n,
            k,
            plan,
            id: bytes32(&id)?,
            status: BonoStatus::Requested,
            position: None,
            requested_at: self.now(),
            valid_until: NO_EXPIRY,
        };
        let method = method.as_bytes().to_vec();
        if self.db(move |s| s.claim_bono_leaf(&leaf, &method_key(n, k), &method)).await? {
            Ok(id)
        } else {
            Err(OrchError::StillPending)
        }
    }

    async fn ask_issuer(&self, id: &str, request: &IssueRequest<'_>) -> Result<IssueReply> {
        let mut busy = 0;
        loop {
            match self.d.issuer.request(id, request).await {
                Ok(reply) => return self.checked(reply, id, request),
                Err(IssuerError::Busy { retry_after_s }) => self.busy_wait(&mut busy, retry_after_s, Holdup::Busy).await?,
                Err(e) => return Err(issuer_error(e)),
            }
        }
    }

    /// The receipt must be for this request, signed by the published key, with a future and bounded insertion deadline.
    fn checked(&self, reply: IssueReply, id: &str, request: &IssueRequest<'_>) -> Result<IssueReply> {
        let expected = ExpectedReceipt {
            contract: &self.d.config.contract_address,
            id,
            plan: request.plan(),
            period: request.receipt_period(),
            key_fingerprint: &self.d.config.issuer_key,
        };
        let now = self.now();
        let insert_by = i64::try_from(reply.receipt.insert_by).unwrap_or(i64::MAX);
        let in_window = now < insert_by && insert_by <= now + RECEIPT_MAX_AHEAD_S;
        if in_window && verify_receipt(&reply, &expected) { Ok(reply) } else { Err(OrchError::BadReceipt) }
    }

    /// Receipt of leaf (n, k), to decide whether it can be abandoned: the saved one or, if none and the Issuer claimed
    /// the leaf (lost response), whatever `status` returns. 404 or `failed` → none (can be abandoned); a valid receipt
    /// → saved and its deadline applies; no answer or an unverifiable receipt → `StillPending` (it may have charged).
    pub(crate) async fn known_receipt(&self, n: u32, k: u32) -> Result<Option<Receipt>> {
        let saved = self.db(move |s| s.get_meta(&receipt_key(n, k))).await?;
        if let Some(receipt) = saved.and_then(|v| serde_json::from_slice::<Receipt>(&v).ok()) {
            return Ok(Some(receipt));
        }
        let method = self.db(move |s| s.get_meta(&method_key(n, k))).await?.and_then(|v| String::from_utf8(v).ok());
        let request = match method.as_deref() {
            Some(METHOD_FREE) => IssueRequest::Free { captcha_token: "" },
            Some(m) if is_card_method(m) => IssueRequest::Fiat { card_token: "" },
            Some(_) => return Ok(None),
            None => return Ok(None),
        };
        let bono = self.db(move |s| s.get_bono(n, k)).await?.ok_or(OrchError::Internal)?;
        let id = hex::encode(bono.id);
        match self.d.issuer.status(&id).await {
            Err(IssuerError::NotFound) => Ok(None),
            Ok(reply) if reply.state == IssueState::Failed => Ok(None),
            Ok(reply) => self.verified_receipt(n, k, reply, &id, &request).await.map(Some),
            Err(_) => Err(OrchError::StillPending),
        }
    }

    async fn verified_receipt(
        &self,
        n: u32,
        k: u32,
        reply: IssueReply,
        id: &str,
        request: &IssueRequest<'_>,
    ) -> Result<Receipt> {
        let expected = ExpectedReceipt {
            contract: &self.d.config.contract_address,
            id,
            plan: request.plan(),
            period: request.receipt_period(),
            key_fingerprint: &self.d.config.issuer_key,
        };
        if !verify_receipt(&reply, &expected) {
            return Err(OrchError::StillPending);
        }
        self.save_receipt(n, k, &reply).await?;
        Ok(reply.receipt)
    }

    /// The receipt stays local: proof that the operator charged and committed to inserting.
    async fn save_receipt(&self, n: u32, k: u32, reply: &IssueReply) -> Result<()> {
        let value = serde_json::to_vec(&reply.receipt).map_err(|_| OrchError::Internal)?;
        self.db(move |s| s.set_meta(&receipt_key(n, k), &value)).await
    }

    async fn wait_issued(&self, id: &str, first: IssueState) -> Result<()> {
        self.emit(Progress::WaitingIssuer);
        let mut state = first;
        for _ in 0..self.d.config.pacing.max_polls {
            match state {
                IssueState::Issued => return Ok(()),
                IssueState::Failed => return Err(OrchError::IssueFailed),
                IssueState::Pending => self.sleep(self.d.config.pacing.poll).await,
            }
            state = match self.d.issuer.status(id).await {
                Ok(reply) => reply.state,
                Err(IssuerError::Unavailable | IssuerError::Unreachable | IssuerError::Busy { .. }) => IssueState::Pending,
                Err(e) => return Err(issuer_error(e)),
            };
        }
        Err(OrchError::StillPending)
    }

    /// Waits for the leaf in the tree and marks it included (closing the journal entry, if any).
    pub(crate) async fn include(
        &self,
        n: u32,
        k: u32,
        plan: Plan,
        id: &str,
        journal: Option<String>,
    ) -> Result<BonoInfo> {
        self.emit(Progress::WaitingInclusion);
        let found = self.wait_leaf(id, plan).await?;
        self.settle_leaf(n, k, plan, found, journal).await
    }

    /// Polls for the leaf: its position and the last period it is good in. `behind` answers during the whole wait
    /// count towards the persisted global streak (not reset here).
    async fn wait_leaf(&self, id: &str, plan: Plan) -> Result<(u32, u32)> {
        let wanted = [(id.to_owned(), plan)];
        for _ in 0..self.d.config.pacing.max_polls {
            if let Some(found) = self.find_bono_leaves(&wanted).await?.1[0] {
                return Ok(found);
            }
            self.sleep(self.d.config.pacing.poll).await;
        }
        Err(OrchError::StillPending)
    }

    /// Leaf included at `position`, good until period `valid_until`: a single transaction (mark, ratchet, journal);
    /// then the claimed method is released.
    pub(crate) async fn settle_leaf(
        &self,
        n: u32,
        k: u32,
        plan: Plan,
        (position, valid_until): (u32, u32),
        journal: Option<String>,
    ) -> Result<BonoInfo> {
        self.db(move |s| s.mark_bono_included_and_raise(n, k, (position, valid_until), journal.as_deref())).await?;
        self.db(move |s| s.set_meta(&method_key(n, k), &[])).await?;
        self.emit(Progress::BonoReady { n });
        Ok(BonoInfo { n, k, plan: to_protocol_plan(plan), position })
    }

    /// Current paid plan price in token units (decimal): what the UI shows and the user accepts.
    pub async fn current_price(&self) -> Result<String> {
        Ok(self.head().await?.price)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(n: u32, k: u32, plan: Plan, status: BonoStatus) -> BonoLeaf {
        BonoLeaf { n, k, plan, id: [n as u8; 32], status, position: None, requested_at: 0, valid_until: NO_EXPIRY }
    }

    #[test]
    fn pick_leaf_cases() {
        use BonoStatus::*;
        assert_eq!(pick_leaf(&[], Plan::Free, 0), (0, 0));
        assert_eq!(pick_leaf(&[], Plan::Paid, 0), (0, 0));
        let free0 = leaf(0, 0, Plan::Free, Included);
        assert_eq!(pick_leaf(std::slice::from_ref(&free0), Plan::Free, 9), (1, 0), "another free one = new bono");
        assert_eq!(pick_leaf(std::slice::from_ref(&free0), Plan::Paid, 9), (0, 1), "plan upgrade: same n, k + 1");
        let paid1 = leaf(0, 1, Plan::Paid, Included);
        assert_eq!(pick_leaf(&[free0.clone(), paid1], Plan::Paid, 9), (1, 0), "already upgraded: new bono");
        let pending = leaf(3, 0, Plan::Paid, Requested);
        assert_eq!(pick_leaf(&[free0.clone(), pending], Plan::Paid, 9), (3, 0), "unfinished request: same id");
        let free_requested = leaf(0, 0, Plan::Free, Requested);
        assert_eq!(pick_leaf(&[free_requested], Plan::Paid, 9), (1, 0), "a free one not yet included is not upgraded");
    }

    #[test]
    fn an_expired_leaf_is_renewed_with_the_next_leaf_of_the_same_bono() {
        use BonoStatus::*;
        let until = |n, k, plan, valid_until| BonoLeaf { valid_until, ..leaf(n, k, plan, Included) };
        let free = until(0, 0, Plan::Free, 3);
        assert!(is_live(&free, 3) && !is_live(&free, 4), "good in its last period, not after");
        assert!(!is_live(&leaf(0, 0, Plan::Free, Requested), 0), "not before it is included");
        assert_eq!(pick_leaf(std::slice::from_ref(&free), Plan::Free, 3), (1, 0), "still good: another bono");
        assert_eq!(pick_leaf(std::slice::from_ref(&free), Plan::Free, 4), (0, 1), "expired: same n, next k");
        // Renewed once already, and that one expired too.
        let again = until(0, 1, Plan::Free, 4);
        assert_eq!(pick_leaf(&[free.clone(), again.clone()], Plan::Free, 4), (1, 0), "the renewal is still good");
        assert_eq!(pick_leaf(&[free.clone(), again], Plan::Free, 5), (0, 2));
        // A paid plan that ran out is renewed on its bono, not bought as a new bono nor as another's upgrade.
        let paid = until(0, 1, Plan::Paid, 4);
        let other_free = until(1, 0, Plan::Free, 9);
        assert_eq!(pick_leaf(&[free.clone(), paid.clone(), other_free.clone()], Plan::Paid, 5), (0, 2));
        assert_eq!(pick_leaf(&[free.clone(), paid, other_free], Plan::Paid, 4), (1, 1), "good: the other's upgrade");
        // The renewal asked for and not issued yet is the unfinished request.
        let asked = leaf(0, 1, Plan::Free, Requested);
        assert_eq!(pick_leaf(&[free, asked], Plan::Free, 4), (0, 1));
    }

    #[test]
    fn issuer_errors_map_to_fixed_codes() {
        let limited = issuer_error(IssuerError::RateLimited { retry_after_s: 5 });
        assert_eq!(limited, OrchError::RateLimited { retry_after_s: 5 });
        assert_eq!(issuer_error(IssuerError::CaptchaFailed), OrchError::CaptchaFailed);
        assert_eq!(issuer_error(IssuerError::PaymentFailed), OrchError::PaymentFailed);
        assert_eq!(issuer_error(IssuerError::PaymentUnavailable), OrchError::PaymentUnavailable);
        assert_eq!(issuer_error(IssuerError::IdConflict), OrchError::StillPending);
        for e in [IssuerError::Busy { retry_after_s: 1 }, IssuerError::NotFound, IssuerError::Unavailable] {
            assert_eq!(issuer_error(e), OrchError::ServiceUnavailable);
        }
        assert_eq!(issuer_error(IssuerError::BadResponse), OrchError::ServiceUnavailable);
        assert_eq!(issuer_error(IssuerError::Unreachable), OrchError::ServerUnreachable);
        assert_eq!(issuer_error(IssuerError::BadConfig), OrchError::BadConfig);
    }

    #[test]
    fn methods_and_bono_info() {
        assert!(is_card_method(METHOD_FIAT));
        assert!(is_card_method("fiat:monthly") && is_card_method("fiat:annual"), "claimed before Night Plus");
        assert!(!is_card_method(METHOD_SHIELDED) && !is_card_method(METHOD_FREE));
        let info = BonoInfo { n: 1, k: 0, plan: WirePlan::Free, position: 777 };
        assert!(!format!("{info:?}").contains("777"));
        assert!(serde_json::to_value(info).unwrap().get("position").is_none());
    }
}
