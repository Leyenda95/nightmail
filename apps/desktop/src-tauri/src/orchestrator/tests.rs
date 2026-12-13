//! Orchestrator tests against the doubles in `fakes.rs`.

use super::fakes::*;
use super::ports::{IssuerError, RelayError, RelayOutcome, Submitted, TicketState};
use super::*;
use crate::protocol::{AddressEntry, AddressKind, CallProblem, FundsAsset, HashOp, NameProblem, codes};
use crate::rpc::RpcError;
use crate::store::{BonoStatus, Plan, Slot, SlotKey, SlotKind, SlotStatus};

fn set(h: &Harness, f: impl FnOnce(&mut World)) {
    f(&mut h.world.lock().unwrap());
}

async fn free_bono(h: &Harness) -> BonoInfo {
    h.orch.request_free_plan().await.unwrap()
}

fn key(kind: SlotKind, j: u32) -> SlotKey {
    SlotKey { n: 0, kind, j }
}

fn slot(h: &Harness, kind: SlotKind, j: u32) -> Option<Slot> {
    h.store.get_slot(key(kind, j)).unwrap()
}

fn status(h: &Harness, kind: SlotKind, j: u32) -> SlotStatus {
    slot(h, kind, j).unwrap().status
}

fn unavailable() -> RpcError {
    remote(codes::PROVER_UNAVAILABLE, serde_json::Value::Null)
}

fn foreign(addr_key: String, kind: AddressKind, slot_nul: String) -> AddressEntry {
    AddressEntry {
        addr_key,
        enc_pk: "11".repeat(32),
        auth_pk: "22".repeat(32),
        kind,
        name_cipher: "00".repeat(104),
        slot_nul,
    }
}

/// Records a `reserving` mailbox by hand (as if the app had closed before proving).
async fn reserving_mailbox(h: &Harness, name: &str) -> SlotKey {
    let k = key(SlotKind::Mailbox, 0);
    let nul = bytes32(&h.orch.slot_nul(k).await.unwrap()).unwrap();
    let row = Slot {
        key: k,
        slot_nul: nul,
        status: SlotStatus::Reserving,
        addr_key: None,
        pending_name: Some(name.into()),
        attempts: 0,
        updated_at: 0,
    };
    h.store.insert_slot(&row).unwrap();
    k
}

// --- Startup ----------------------------------------------------------------------------------------------

#[tokio::test]
async fn start_requires_the_wallet_methods_and_an_absolute_wallet_dir() {
    let dir = tempfile::TempDir::new().unwrap();
    let scope = crate::store::StoreScope::new("undeployed", CONTRACT).unwrap();
    let store = Arc::new(crate::store::LocalStore::open(&dir.path().join("db"), &[1; 32], &scope).unwrap());
    let deps = |w: &Shared, config: OrchestratorConfig| Deps {
        chain: FakeChain(w.clone()),
        issuer: FakeIssuer(w.clone()),
        relayer: FakeRelayer(w.clone()),
        env: Arc::new(FakeEnv::default()),
        store: store.clone(),
        keys: keys(),
        config,
        events: None,
    };
    let old = world();
    old.lock().unwrap().protocol = "1.4".into();
    assert_eq!(Orchestrator::start(deps(&old, config())).await.err(), Some(OrchError::SidecarTooOld));
    let missing = world();
    missing.lock().unwrap().methods.retain(|m| m != "wallet.close");
    assert_eq!(Orchestrator::start(deps(&missing, config())).await.err(), Some(OrchError::SidecarTooOld));
    let relative = OrchestratorConfig { wallet_state_dir: "wallet".into(), ..config() };
    assert_eq!(Orchestrator::start(deps(&world(), relative)).await.err(), Some(OrchError::BadConfig));
    assert!(Orchestrator::start(deps(&world(), config())).await.is_ok());
}

#[test]
fn orchestrator_futures_are_send() {
    fn assert_send<T: Send>(_: &T) {}
    let rt = tokio::runtime::Runtime::new().unwrap();
    let h = rt.block_on(harness());
    assert_send(&h.orch.create_alias());
    assert_send(&h.orch.create_mailbox("x"));
    assert_send(&h.orch.pay_shielded("1"));
    assert_send(&h.orch.resume());
    assert_send(&h.orch.recover());
    let id = key(SlotKind::Mailbox, 0).into();
    assert_send(&h.orch.provide_name(id, "x"));
    assert_send(&h.orch.check_name("x"));
    assert_send(&h.orch.request_free_plan());
    assert_send(&h.orch.pay_fiat());
    assert_send(&h.orch.faucet("t", "1"));
    assert_send(&h.orch.current_price());
    assert_send(&h.orch.wallet_balance());
    assert_send(&h.orch.sync_at_open());
    assert_send(&h.orch.retry_stale());
    assert_send(&h.orch.resume_paused_slot(id));
    assert_send(&h.orch.abandon_slot(id));
    assert_send(&h.orch.forget_pending_bono(0, 0));
    assert_send(&h.orch.shutdown());
    assert_send(&tracked(1, h.orch.create_alias()));
}

#[test]
fn one_pacing_for_every_network() {
    let p = Pacing::default();
    assert_eq!((p.later_issuances, p.checkpoint_leaves), (0, 16), "the sidecar's CHECKPOINT_LEAVES");
    assert_eq!(p.first_use_delay, (Duration::from_secs(60), Duration::from_secs(600)));
    assert_eq!((p.poll, p.max_polls), (Duration::from_secs(2), 150));
}

// --- Bonos ------------------------------------------------------------------------------------------------

#[tokio::test]
async fn free_plan_is_issued_included_and_raises_the_ratchet() {
    let mut h = harness().await;
    set(&h, |w| w.issue_delay = 2);
    let bono = free_bono(&h).await;
    assert_eq!((bono.n, bono.k, bono.plan, bono.position), (0, 0, crate::protocol::Plan::Free, 0));
    let stored = h.store.get_bono(0, 0).unwrap().unwrap();
    assert_eq!((stored.status, stored.position), (BonoStatus::Included, Some(0)));
    assert_eq!(h.store.get_chain_cursor().unwrap().min_leaf_count, 1);
    assert!(h.store.get_meta("receipt/0/0").unwrap().is_some(), "the receipt is stored locally");
    let progress = h.progress();
    assert!(progress.contains(&Progress::WaitingIssuer) && progress.contains(&Progress::BonoReady { n: 0 }));
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::AlreadyHasPlan), "one free plan per seed");
}

/// Once its checkpoint and its own wait are behind it (here both at once: the harness's pacing), a bono is spent
/// without the operation sleeping, also when the free plan is upgraded to NIGHT Plus (the paid leaf takes over that
/// `n`). The wait itself: `a_leaf_pays_for_an_address_only_once_a_checkpoint_covers_it` and the next one.
#[tokio::test]
async fn a_covered_bono_is_spent_without_the_operation_sleeping() {
    let h = harness().await;
    // Even with maximum randomness nothing waits.
    h.env.random.store(5000, std::sync::atomic::Ordering::SeqCst);
    free_bono(&h).await;
    let paid = h.orch.pay_fiat().await.unwrap();
    assert_eq!((paid.n, paid.k), (0, 1), "upgrade of the free bono");
    let paid_at = h.env.now();
    h.env.slept.lock().unwrap().clear();
    h.orch.create_alias().await.unwrap();
    h.orch.create_mailbox("ana").await.unwrap();
    assert!(h.env.slept.lock().unwrap().is_empty(), "nothing waited");
    assert_eq!(h.env.now(), paid_at, "no time passed");
}

#[tokio::test]
async fn a_card_claim_from_before_night_plus_is_resumed() {
    let h = harness().await;
    // A leaf claimed by card when the payment still had a period (`fiat:annual`): paying by card resumes it.
    h.store.set_meta("method/0/0", b"fiat:annual").unwrap();
    // Claiming it again as `fiat` would be another method (`StillPending`): the old claim is reused instead.
    let paid = h.orch.pay_fiat().await.unwrap();
    assert_eq!((paid.n, paid.k, paid.plan), (0, 0, crate::protocol::Plan::Paid));
    assert_eq!(h.store.get_meta("method/0/0").unwrap().as_deref(), Some(&b""[..]), "released once included");
}

#[tokio::test]
async fn upgrading_reuses_n_with_the_next_k() {
    let h = harness().await;
    free_bono(&h).await;
    let paid = h.orch.pay_fiat().await.unwrap();
    assert_eq!((paid.n, paid.k, paid.plan), (0, 1, crate::protocol::Plan::Paid));
    let another = h.orch.pay_fiat().await.unwrap();
    assert_eq!((another.n, another.k), (1, 0));
}

#[tokio::test]
async fn receipts_must_be_signed_and_within_the_insertion_window() {
    let h = harness().await;
    set(&h, |w| w.forge_receipts = true);
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::BadReceipt));
    set(&h, |w| {
        w.forge_receipts = false;
        w.insert_by = START + 10_000;
    });
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::BadReceipt), "deadline too far away");
    set(&h, |w| w.insert_by = START - 1);
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::BadReceipt), "deadline passed");
    set(&h, |w| w.insert_by = START + 3000);
    assert!(h.orch.request_free_plan().await.is_ok());
}

#[tokio::test]
async fn issuer_errors_and_busy() {
    let h = harness().await;
    set(&h, |w| w.script_issue.push_back(Err(IssuerError::CaptchaFailed)));
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::CaptchaFailed));
    assert_eq!(h.store.list_bonos().unwrap().len(), 1);
    set(&h, |w| w.script_issue.push_back(Err(IssuerError::RateLimited { retry_after_s: 9 })));
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::RateLimited { retry_after_s: 9 }));
    set(&h, |w| {
        w.script_issue
            .extend([Err(IssuerError::Busy { retry_after_s: 5 }), Err(IssuerError::Busy { retry_after_s: 500 })])
    });
    assert!(h.orch.request_free_plan().await.is_ok(), "busy → wait and repeat the same id");
    assert_eq!(h.store.list_bonos().unwrap().len(), 1, "the same leaf requested");
    let slept = h.env.slept.lock().unwrap().clone();
    assert!(slept.contains(&Duration::from_secs(5)) && slept.contains(&Duration::from_secs(300)), "capped wait");
    set(&h, |w| w.script_issue.extend((0..6).map(|_| Err(IssuerError::Busy { retry_after_s: 1 }))));
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::ServiceUnavailable));
}

#[tokio::test]
async fn pending_issue_is_waited_failed_issue_reported_and_retries_poll_the_status() {
    let h = harness().await;
    set(&h, |w| {
        w.issue_delay = 1;
        w.script_issue_status.push_back(Err(IssuerError::Unavailable));
    });
    assert!(h.orch.request_free_plan().await.is_ok(), "a failed poll does not cut the wait short");
    set(&h, |w| w.issue_delay = 100);
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::StillPending));
    // With a saved receipt nothing is requested again: keep waiting for that request.
    let id = id_k(h.orch.bono_secret(0).expose(), 1);
    let mut issued = pending_reply(&id);
    issued.state = ports::IssueState::Issued;
    set(&h, |w| {
        w.issue(&id, crate::protocol::Plan::Paid);
        w.script_issue_status.push_back(Ok(issued));
    });
    let requests = h.calls("issuer.request");
    assert!(h.orch.pay_fiat().await.is_ok());
    assert_eq!(h.calls("issuer.request"), requests);
}

#[tokio::test]
async fn failed_issue_and_conflict() {
    let h = harness().await;
    set(&h, |w| w.issue_delay = 1);
    let mut failed = pending_reply(&id_k(h.orch.bono_secret(0).expose(), 0));
    failed.state = ports::IssueState::Failed;
    set(&h, |w| w.script_issue_status.push_back(Ok(failed)));
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::IssueFailed));
    set(&h, |w| w.script_issue.push_back(Err(IssuerError::IdConflict)));
    assert_eq!(
        h.orch.pay_fiat().await,
        Err(OrchError::StillPending),
        "409: the Issuer holds the leaf"
    );
}

/// An Issuer reply to script `status` with (the receipt is not checked in `status`).
fn pending_reply(id: &str) -> ports::IssueReply {
    ports::IssueReply {
        id: id.into(),
        plan: crate::protocol::Plan::Free,
        state: ports::IssueState::Pending,
        receipt: ports::Receipt {
            contract: CONTRACT.into(),
            period: "none".into(),
            insert_by: 0,
            signature: String::new(),
            public_key: String::new(),
        },
    }
}

#[tokio::test]
async fn shielded_payment_seals_relays_and_closes_the_wallet() {
    let mut h = harness().await;
    set(&h, |w| w.state_discarded = true);
    let bono = h.orch.pay_shielded(PRICE).await.unwrap();
    assert_eq!((bono.n, bono.k, bono.plan), (0, 0, crate::protocol::Plan::Paid));
    assert!(h.store.list_journal().unwrap().is_empty(), "journal closed with the leaf in the tree");
    assert_eq!((h.calls("wallet.buyBono"), h.calls("relay"), h.calls("wallet.close")), (1, 1, 1));
    assert_eq!(h.calls("wallet.releasePurchase"), 0, "it landed: nothing to give back");
    assert!(h.progress().contains(&Progress::WalletStateDiscarded));
    assert!(!h.world.lock().unwrap().wallet_open, "closed after the purchase");
}

#[tokio::test]
async fn shielded_payment_errors() {
    let h = harness().await;
    assert_eq!(h.orch.pay_shielded("5").await, Err(OrchError::PriceChanged));
    let journal = h.store.list_journal().unwrap();
    assert_eq!(journal.len(), 1, "recorded before paying and still there");
    let purchase: wallet::Purchase = serde_json::from_slice(&journal[0].payload).unwrap();
    assert_eq!((purchase.network.as_str(), purchase.amount.as_str(), purchase.n), ("undeployed", "5", 0));
    assert_eq!((h.calls("wallet.close"), h.calls("relay")), (1, 0), "nothing sealed, nothing sent");
    set(&h, |w| w.script_buy.extend([RpcError::Timeout, RpcError::Timeout, RpcError::Timeout]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    assert_eq!(h.calls("wallet.buyBono"), 4, "same id retried with a cap");
    assert_eq!(h.calls("wallet.close"), 2, "the sidecar never submits: nothing is left in flight, it closes");
    let no_funds = remote(codes::INSUFFICIENT_FUNDS, serde_json::json!({ "asset": "token" }));
    set(&h, |w| w.script_buy.push_back(no_funds));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::InsufficientFunds { asset: FundsAsset::Token }));
}

#[tokio::test]
async fn a_prepare_failure_writes_no_journal() {
    let h = harness().await;
    let in_use = remote(codes::WALLET_UNAVAILABLE, serde_json::json!({ "reason": "in-use" }));
    set(&h, |w| w.script_open.push_back(in_use));
    let error = OrchError::Wallet { reason: crate::protocol::WalletProblem::InUse };
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(error));
    assert!(h.store.list_journal().unwrap().is_empty());
}

#[tokio::test]
async fn shielded_payment_reopens_and_resyncs_the_wallet() {
    let h = harness().await;
    let not_open = remote(codes::WALLET_UNAVAILABLE, serde_json::json!({ "reason": "not-open" }));
    let not_synced = remote(codes::WALLET_UNAVAILABLE, serde_json::json!({ "reason": "not-synced" }));
    set(&h, |w| w.script_buy.extend([not_open, not_synced]));
    set(&h, |w| {
        w.script_open.push_back(remote(codes::WALLET_UNAVAILABLE, serde_json::json!({ "reason": "already-open" })))
    });
    assert!(h.orch.pay_shielded(PRICE).await.is_ok());
    assert_eq!(h.calls("wallet.open"), 2);
}

/// The node (or the relayer's payer) turned the sealed purchase down: it can never land, so its coins are given back
/// at once and the next `buyBono` seals a new one with the same id.
#[tokio::test]
async fn a_refused_purchase_is_released_and_sealed_again() {
    let h = harness().await;
    set(&h, |w| w.refuse_next.push_back("buy"));
    assert!(h.orch.pay_shielded(PRICE).await.is_ok());
    assert_eq!((h.calls("wallet.buyBono"), h.calls("relay")), (2, 2));
    let id = id_k(h.orch.bono_secret(0).expose(), 0);
    assert_eq!(h.world.lock().unwrap().released, vec![id], "released once, with the purchase id");
    assert!(h.store.list_journal().unwrap().is_empty());
}

/// An unknown relay end is never released (it may still land): the next `buyBono` finds the leaf and pays nothing.
#[tokio::test]
async fn an_unknown_relay_end_is_kept_and_found_by_the_next_call() {
    let h = harness().await;
    set(&h, |w| w.report_unknown = 1);
    assert!(h.orch.pay_shielded(PRICE).await.is_ok());
    assert_eq!((h.calls("wallet.buyBono"), h.calls("relay")), (2, 1), "the second call saw the leaf");
    assert!(h.world.lock().unwrap().released.is_empty());
}

/// A release that fails is harmless: the wallet frees those coins by itself once the TTL passes.
#[tokio::test]
async fn a_failed_release_does_not_stop_the_purchase() {
    let h = harness().await;
    set(&h, |w| {
        w.refuse_next.push_back("buy");
        w.script_release.push_back(RpcError::Timeout);
    });
    assert!(h.orch.pay_shielded(PRICE).await.is_ok());
    assert_eq!((h.calls("wallet.releasePurchase"), h.calls("wallet.buyBono")), (1, 2));
}

/// With the relayer down nothing is sealed, so no coin is booked for a purchase that cannot be sent.
#[tokio::test]
async fn with_the_relayer_down_no_purchase_is_sealed() {
    let h = harness().await;
    set(&h, |w| w.script_reachable.extend([false; 6]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::ServerUnreachable));
    assert_eq!((h.calls("wallet.buyBono"), h.calls("relay")), (0, 0));
}

/// `buyBono` may take many minutes and the sealed purchase may land until its TTL (30 min after sealing): the journal
/// is stamped at the seal, so a relay cut off there (the app locked) keeps the leaf protected for 35 min from the seal,
/// not from the call.
#[tokio::test]
async fn a_purchase_cut_off_while_relaying_stays_protected_35_min_from_its_seal() {
    use std::sync::atomic::Ordering;
    let h = harness().await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    set(&h, |w| {
        w.buy_delay_s = 27 * 60;
        w.submit_gate = Some(gate.clone());
    });
    let called = h.env.now.load(Ordering::SeqCst);
    let relaying = async {
        while h.calls("relay") == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    };
    let cut = async {
        tokio::select! {
            _ = h.orch.pay_shielded(PRICE) => panic!("the relay is held"),
            _ = relaying => {}
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), cut).await.unwrap();
    let sealed = called + 27 * 60;
    h.env.now.store(called + resume::BUY_CLEANUP_S + 1, Ordering::SeqCst);
    assert_eq!(h.orch.forget_pending_bono(0, 0).await, Err(OrchError::StillPending), "it may still land");
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::StillPending));
    h.env.now.store(sealed + resume::BUY_CLEANUP_S + 1, Ordering::SeqCst);
    h.orch.forget_pending_bono(0, 0).await.unwrap();
    assert!(h.store.list_journal().unwrap().is_empty());
    assert!(h.world.lock().unwrap().released.is_empty());
}

/// A `422` on submit: the relayer never took it, so its coins are given back at once.
#[tokio::test]
async fn a_purchase_turned_down_with_422_is_released() {
    let h = harness().await;
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::RelayerRefused));
    let id = id_k(h.orch.bono_secret(0).expose(), 0);
    assert_eq!(h.world.lock().unwrap().released, vec![id]);
}

/// A `429` before any ticket: never taken, given back. The same answer while reading the ticket is not.
#[tokio::test]
async fn a_purchase_rate_limited_before_its_ticket_is_released() {
    let h = harness().await;
    let limited = RelayError::RateLimited { retry_after_s: 5 };
    set(&h, |w| w.script_submit.push_back(Err(limited)));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::RateLimited { retry_after_s: 5 }));
    assert_eq!(h.world.lock().unwrap().released.len(), 1);
    set(&h, |w| w.script_status.push_back(Err(limited)));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::RateLimited { retry_after_s: 5 }));
    assert_eq!(h.world.lock().unwrap().released.len(), 1, "queued: it may land");
}

/// After a submit of the same bytes went unanswered, the relayer may hold that copy (and may have forgotten it, as on
/// a restart): no later answer about the resent copy is a definite refusal, so nothing is released and the next call
/// cannot pay a second time.
#[tokio::test]
async fn after_an_unanswered_submit_no_refusal_releases_the_purchase() {
    let h = harness().await;
    // `bad-ttl`, then a duplicate `rejected` by the node: kept, and the next call goes on.
    set(&h, |w| w.script_submit.extend([Err(RelayError::Unreachable), Ok(Submitted::BadTtl)]));
    assert!(h.orch.pay_shielded(PRICE).await.is_ok());
    assert_eq!((h.calls("wallet.buyBono"), h.calls("relay")), (2, 3));
    assert!(h.world.lock().unwrap().released.is_empty());
    let h = harness().await;
    set(&h, |w| {
        w.script_submit.push_back(Err(RelayError::Unavailable));
        w.refuse_next.push_back("buy");
    });
    assert!(h.orch.pay_shielded(PRICE).await.is_ok());
    assert!(h.world.lock().unwrap().released.is_empty());
    // A `429` or a `422` after it: the error stands, the purchase stays in the journal.
    for refusal in [RelayError::RateLimited { retry_after_s: 5 }, RelayError::NotRelayable] {
        let h = harness().await;
        set(&h, |w| w.script_submit.extend([Err(RelayError::Unreachable), Err(refusal)]));
        assert!(h.orch.pay_shielded(PRICE).await.is_err());
        assert!(h.world.lock().unwrap().released.is_empty(), "{refusal:?}");
        assert_eq!(h.store.list_journal().unwrap().len(), 1, "{refusal:?}");
    }
}

/// Definite refusals have their own cap: nothing is pending after them, so the error is the service, not
/// `StillPending`.
#[tokio::test]
async fn repeated_refusals_end_as_service_unavailable() {
    let h = harness().await;
    set(&h, |w| w.refuse_next.extend(["buy"; 3]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::ServiceUnavailable));
    assert_eq!((h.calls("wallet.buyBono"), h.world.lock().unwrap().released.len()), (3, 3));
}

#[tokio::test]
async fn one_leaf_one_payment_method() {
    let h = harness().await;
    // Card payment pending (receipt saved): the same leaf cannot be paid shielded.
    set(&h, |w| w.issue_delay = 100);
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::StillPending));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    assert_eq!(h.calls("wallet.buyBono"), 0);
    // The user abandons it: it can then be paid shielded (n = 0 again, with the same id).
    assert_eq!(h.orch.forget_pending_bono(0, 0).await, Err(OrchError::StillPending), "within insertBy + 5 min");
    h.env.now.fetch_add(3301, std::sync::atomic::Ordering::SeqCst);
    h.orch.forget_pending_bono(0, 0).await.unwrap();
    set(&h, |w| w.script_buy.extend([RpcError::Timeout, RpcError::Timeout, RpcError::Timeout]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    // Shielded purchase in the journal: neither card nor abandoning.
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::StillPending));
    assert_eq!(h.orch.forget_pending_bono(0, 0).await, Err(OrchError::StillPending));
}

#[tokio::test]
async fn a_failed_shielded_attempt_can_be_forgotten_35_min_later_without_unlocking_again() {
    let h = harness().await;
    let no_funds = remote(codes::INSUFFICIENT_FUNDS, serde_json::json!({ "asset": "token" }));
    set(&h, |w| w.script_buy.push_back(no_funds));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::InsufficientFunds { asset: FundsAsset::Token }));
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::StillPending), "leaf claimed");
    assert_eq!(h.orch.forget_pending_bono(0, 0).await, Err(OrchError::StillPending), "the journal protects it");
    h.env.now.fetch_add(resume::BUY_CLEANUP_S + 1, std::sync::atomic::Ordering::SeqCst);
    // Without `resume` in between: abandoning first closes the expired journal purchases.
    h.orch.forget_pending_bono(0, 0).await.unwrap();
    assert!(h.store.list_journal().unwrap().is_empty());
    assert!(!h.orch.wallet_busy());
    assert!(h.orch.pay_fiat().await.is_ok(), "another method can now be used to pay");
}

#[tokio::test]
async fn resume_settles_purchases_from_the_journal() {
    let h = harness().await;
    set(&h, |w| w.script_buy.extend([RpcError::Timeout, RpcError::Timeout, RpcError::Timeout]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    let id = id_k(h.orch.bono_secret(0).expose(), 0);
    set(&h, |w| w.issue(&id, crate::protocol::Plan::Paid));
    assert_eq!(h.orch.resume().await.unwrap().bonos_included, 1);
    assert!(h.store.list_journal().unwrap().is_empty());
    // Another purchase that never lands: forgotten after 35 min.
    set(&h, |w| w.script_buy.extend([RpcError::Timeout, RpcError::Timeout, RpcError::Timeout]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    h.orch.resume().await.unwrap();
    assert_eq!(h.store.list_journal().unwrap().len(), 1, "it can still get in");
    h.env.now.fetch_add(36 * 60, std::sync::atomic::Ordering::SeqCst);
    h.orch.resume().await.unwrap();
    assert!(h.store.list_journal().unwrap().is_empty());
}

// --- TestToken faucet (sealed by the wallet, relayed like the purchase) ----------------------------------------

#[tokio::test]
async fn the_faucet_mint_is_relayed_and_the_token_arrives() {
    let h = harness().await;
    assert!(h.orch.faucet("aa", "5").await.is_ok());
    assert_eq!((h.calls("wallet.faucet"), h.calls("relay"), h.calls("wallet.close")), (1, 1, 1));
    assert_eq!(h.orch.current_price().await.unwrap(), PRICE);
    let balance = h.orch.wallet_balance().await.unwrap();
    assert_eq!(balance.tokens.len(), 1);
    assert_eq!((balance.tokens[0].color.as_str(), balance.tokens[0].amount.as_str()), (TOKEN_COLOR, PRICE));
}

/// The relayer's mint cap (a 429 marked `limit: "mint"`) holds back only further mints until it allows one: payments
/// and addresses go on. A 429 from its shared quotas on a mint still holds back everything.
#[tokio::test]
async fn the_mint_cap_holds_back_only_mints() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_submit.push_back(Err(RelayError::MintLimited { retry_after_s: 1800 })));
    assert_eq!(h.orch.faucet("aa", "5").await, Err(OrchError::RateLimited { retry_after_s: 1800 }));
    let mints = h.calls("wallet.faucet");
    h.env.now.fetch_add(600, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(h.orch.faucet("aa", "5").await, Err(OrchError::RateLimited { retry_after_s: 1200 }));
    assert_eq!(h.calls("wallet.faucet"), mints, "nothing sealed while held back");
    assert!(h.orch.create_alias().await.is_ok(), "addresses go on");
    assert!(h.orch.pay_shielded(PRICE).await.is_ok(), "payments go on");
    h.env.now.fetch_add(1200, std::sync::atomic::Ordering::SeqCst);
    assert!(h.orch.faucet("aa", "5").await.is_ok(), "once the cap allows it");

    set(&h, |w| w.script_submit.push_back(Err(RelayError::RateLimited { retry_after_s: 3600 })));
    assert_eq!(h.orch.faucet("aa", "5").await, Err(OrchError::RateLimited { retry_after_s: 3600 }));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RateLimited { retry_after_s: 3600 }), "a shared quota");
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::RateLimited { retry_after_s: 3600 }));
}

/// A refused mint minted nothing: one more is sealed, then it gives up. An unknown ending is never repeated (the
/// token may still arrive).
#[tokio::test]
async fn a_refused_mint_is_sealed_again_once_and_an_unknown_one_never() {
    let h = harness().await;
    set(&h, |w| w.refuse_next.push_back("mint"));
    assert!(h.orch.faucet("aa", "5").await.is_ok());
    assert_eq!((h.calls("wallet.faucet"), h.calls("relay")), (2, 2));
    set(&h, |w| w.refuse_next.extend(["mint", "mint"]));
    assert_eq!(h.orch.faucet("aa", "5").await, Err(OrchError::ServiceUnavailable));
    assert_eq!(h.calls("wallet.faucet"), 4);
    set(&h, |w| w.report_unknown = 1);
    assert_eq!(h.orch.faucet("aa", "5").await, Err(OrchError::StillPending));
    assert_eq!(h.calls("wallet.faucet"), 5);
}

#[tokio::test]
async fn faucet_is_not_retried_after_an_unknown_sidecar_ending() {
    let h = harness().await;
    set(&h, |w| w.script_faucet.push_back(RpcError::Timeout));
    assert_eq!(h.orch.faucet("aa", "5").await, Err(OrchError::MidnightUnavailable));
    assert_eq!((h.calls("wallet.faucet"), h.calls("relay")), (1, 0));
    for error in [RpcError::Closed, remote(codes::CANCELLED, serde_json::json!(null))] {
        let before = h.calls("wallet.faucet");
        set(&h, |w| w.script_faucet.push_back(error));
        assert!(h.orch.faucet("aa", "5").await.is_err());
        assert_eq!(h.calls("wallet.faucet"), before + 1, "not retried");
    }
    let no_funds = remote(codes::INSUFFICIENT_FUNDS, serde_json::json!({ "asset": "token" }));
    set(&h, |w| w.script_faucet.push_back(no_funds));
    assert_eq!(h.orch.faucet("aa", "5").await, Err(OrchError::InsufficientFunds { asset: FundsAsset::Token }));
}

#[tokio::test]
async fn faucet_resyncs_when_the_wallet_is_behind() {
    let h = harness().await;
    let not_synced = || remote(codes::WALLET_UNAVAILABLE, serde_json::json!({ "reason": "not-synced" }));
    set(&h, |w| w.script_faucet.extend([not_synced(), not_synced()]));
    assert!(h.orch.faucet("aa", "5").await.is_ok());
    assert_eq!((h.calls("wallet.faucet"), h.calls("wallet.sync")), (3, 3));
    set(&h, |w| w.script_faucet.extend([not_synced(), not_synced(), not_synced()]));
    let error = OrchError::Wallet { reason: crate::protocol::WalletProblem::NotSynced };
    assert_eq!(h.orch.faucet("aa", "5").await, Err(error), "capped");
}

// --- Reading the wallet -----------------------------------------------------------------------------------

#[tokio::test]
async fn wallet_balance_opens_syncs_and_closes() {
    let h = harness().await;
    let balance = h.orch.wallet_balance().await.unwrap();
    assert!(balance.synced && balance.tokens.is_empty());
    assert_eq!((h.calls("wallet.open"), h.calls("wallet.sync"), h.calls("wallet.close")), (1, 1, 1));
}

#[tokio::test]
async fn wallet_balance_shows_the_sync_percentage_the_sidecar_reports() {
    let mut h = harness().await;
    set(&h, |w| w.sync_percents = vec![None, Some(40), Some(100)]);
    h.orch.wallet_balance().await.unwrap();
    let syncing: Vec<_> = h.progress().into_iter().filter(|p| matches!(p, Progress::WalletSyncing { .. })).collect();
    let expected = [None, None, Some(40), Some(100)].map(|percent| Progress::WalletSyncing { percent });
    assert_eq!(syncing, expected, "first without a figure, then each one the sidecar sends");
}

#[tokio::test]
async fn wallet_balance_waits_for_no_bono_operation() {
    let h = harness().await;
    let _guard = h.orch.bono_lock(crate::orchestrator::BusyKind::Payment).unwrap();
    assert_eq!(h.orch.wallet_balance().await.err(), Some(OrchError::Busy));
    assert_eq!(h.calls("wallet.open"), 0);
}

// --- What closing the app would interrupt -----------------------------------------------------------------

/// Runs `work` with its first `wallet.sync` held, and returns what `busy_kind` says while it waits there.
async fn busy_kind_while_syncing<T>(h: &Harness, work: impl std::future::Future<Output = T>) -> (Option<BusyKind>, T) {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    set(h, |w| w.sync_gate = Some(gate.clone()));
    let before = h.calls("wallet.sync");
    let control = async {
        while h.calls("wallet.sync") == before {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let seen = h.orch.busy_kind();
        gate.add_permits(1);
        seen
    };
    let work = async { tokio::join!(control, work) };
    tokio::time::timeout(std::time::Duration::from_secs(10), work).await.unwrap()
}

/// A sync to show the wallet is harmless to cut off; a payment is not. Once each finishes, nothing is busy.
#[tokio::test]
async fn busy_kind_tells_a_wallet_sync_from_a_payment() {
    let h = harness().await;
    assert_eq!(h.orch.busy_kind(), None);
    let (seen, balance) = busy_kind_while_syncing(&h, h.orch.wallet_balance()).await;
    assert!(balance.is_ok());
    assert_eq!(seen, Some(BusyKind::WalletSync));
    assert_eq!(h.orch.busy_kind(), None);
    let (seen, paid) = busy_kind_while_syncing(&h, h.orch.pay_shielded(PRICE)).await;
    assert!(paid.is_ok(), "{paid:?}");
    assert_eq!(seen, Some(BusyKind::Payment));
    assert_eq!((h.orch.busy_kind(), h.orch.wallet_busy()), (None, false));
}

/// A purchase whose outcome is unknown keeps nothing busy: it lives in the journals, not in the open wallet.
#[tokio::test]
async fn an_unknown_purchase_keeps_nothing_busy() {
    let h = harness().await;
    set(&h, |w| w.script_buy.extend([RpcError::Timeout, RpcError::Timeout, RpcError::Timeout]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    assert_eq!(h.orch.busy_kind(), None);
    assert!(!h.world.lock().unwrap().wallet_open);
}

/// The kind goes back to `Payment` when the lock is let go: whoever holds it without saying what it is (the orderly
/// shutdown) is never taken for a mere sync.
#[tokio::test]
async fn the_bono_lock_without_a_kind_reads_as_a_payment() {
    let h = harness().await;
    let sync = h.orch.bono_lock(BusyKind::WalletSync).unwrap();
    assert_eq!(h.orch.busy_kind(), Some(BusyKind::WalletSync));
    drop(sync);
    assert_eq!(h.orch.busy_kind(), None);
    let _held = h.orch.bono_ops.lock().await;
    assert_eq!(h.orch.busy_kind(), Some(BusyKind::Payment));
}

// --- Background sync at session open ----------------------------------------------------------------------

/// At session open: a sync without the bono lock (does not clash with `resume` or hold up a payment), then closed.
#[tokio::test]
async fn the_background_sync_at_open_takes_no_bono_lock_and_closes() {
    let h = harness().await;
    let _paying = h.orch.bono_lock(crate::orchestrator::BusyKind::Payment).unwrap();
    h.orch.sync_at_open().await.unwrap();
    assert_eq!((h.calls("wallet.open"), h.calls("wallet.sync"), h.calls("wallet.close")), (1, 1, 1));
    assert!(!h.world.lock().unwrap().wallet_open);
}

/// The background sync at session open gives up at its first timeout (the next open tries again) and closes the
/// wallet; a foreground sync keeps the usual retries.
#[tokio::test]
async fn the_background_sync_gives_up_at_the_first_timeout_and_the_foreground_retries() {
    let h = harness().await;
    set(&h, |w| w.script_sync_errors.push_back(RpcError::Timeout));
    assert!(matches!(h.orch.sync_at_open().await, Err(OrchError::MidnightUnavailable)));
    assert_eq!(h.calls("wallet.sync"), 1, "no retry in the background");
    assert_eq!(h.calls("wallet.close"), 1);
    set(&h, |w| w.script_sync_errors.extend([RpcError::Timeout, RpcError::Timeout]));
    assert!(h.orch.wallet_balance().await.is_ok());
    assert_eq!(h.calls("wallet.sync"), 4, "the foreground retried twice and synced");
}

/// Locking right after unlocking, while the background sync is still opening the wallet: its task is dropped
/// mid-open and the orderly shutdown still sends `wallet.close`. (What the sidecar does with that close while an open
/// is in progress is tested in the sidecar, `wallet.test.ts`.)
#[tokio::test]
async fn closing_while_the_wallet_opens_still_asks_the_sidecar_to_close_it() {
    let h = harness().await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    set(&h, |w| w.open_gate = Some(gate.clone()));
    let opening = async {
        while h.calls("wallet.open") == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    };
    tokio::select! {
        _ = h.orch.sync_at_open() => panic!("the open is held"),
        () = opening => {}
    }
    assert_eq!(h.calls("wallet.close"), 0);
    tokio::time::timeout(std::time::Duration::from_secs(10), h.orch.shutdown()).await.unwrap();
    assert_eq!(h.calls("wallet.close"), 1);
}

/// Only the background sync at session open running: nothing is busy, so "Lock" and exit do not ask (it is harmless
/// to cut off and the next open tries again).
#[tokio::test]
async fn only_the_background_sync_running_keeps_nothing_busy() {
    let h = harness().await;
    let (seen, synced) = busy_kind_while_syncing(&h, h.orch.sync_at_open()).await;
    assert_eq!(seen, None, "a background-only sync is not a payment nor a wallet view");
    assert!(synced.is_ok());
    assert_eq!((h.orch.busy_kind(), h.orch.wallet_busy()), (None, false));
    assert_eq!(h.calls("wallet.close"), 1);
}

/// Runs `first` with its `wallet.sync` held; meanwhile runs `second` to its end and records what it found and the
/// wallet as it left it (`wallet.close` calls, open in the sidecar), then lets `first` go on.
async fn overlap<A, B>(
    h: &Harness,
    first: impl std::future::Future<Output = A>,
    second: impl std::future::Future<Output = B>,
) -> (A, B, (usize, bool)) {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    set(h, |w| w.sync_gate = Some(gate.clone()));
    let control = async {
        while h.calls("wallet.sync") == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let done = second.await;
        let left = (h.calls("wallet.close"), h.world.lock().unwrap().wallet_open);
        gate.add_permits(1);
        (done, left)
    };
    let both = async { tokio::join!(first, control) };
    let (a, (b, left)) = tokio::time::timeout(std::time::Duration::from_secs(10), both).await.unwrap();
    (a, b, left)
}

/// The background sync ending during a payment (each holds its own use of the shared wallet) does not close the
/// wallet under the payment: the payment buys with it, and the last of the two closes it, once.
#[tokio::test]
async fn the_background_sync_ending_mid_payment_leaves_the_wallet_open_for_it() {
    let h = harness().await;
    let (paid, synced, left) = overlap(&h, h.orch.pay_shielded(PRICE), h.orch.sync_at_open()).await;
    assert!(synced.is_ok());
    assert_eq!(left, (0, true), "the sync left without closing the wallet the payment is using");
    assert!(paid.is_ok(), "{paid:?}");
    assert_eq!((h.calls("wallet.buyBono"), h.calls("wallet.close")), (1, 1), "closed once, by the payment");
    assert!(!h.world.lock().unwrap().wallet_open);
}

/// The other way round: a payment ending while the background sync is still running leaves the wallet open for it,
/// and the sync closes it when it ends.
#[tokio::test]
async fn a_payment_ending_mid_background_sync_leaves_the_wallet_open_for_it() {
    let h = harness().await;
    let (synced, paid, left) = overlap(&h, h.orch.sync_at_open(), h.orch.pay_shielded(PRICE)).await;
    assert!(paid.is_ok(), "{paid:?}");
    assert_eq!(left, (0, true), "the payment left without closing the wallet the sync is using");
    assert!(synced.is_ok());
    assert_eq!(h.calls("wallet.close"), 1, "closed once, by the sync");
    assert!(!h.world.lock().unwrap().wallet_open);
    assert_eq!((h.orch.busy_kind(), h.orch.wallet_busy()), (None, false));
}

/// Lock or exit while the background sync runs: its task is aborted (the future dropped), which gives its use back
/// without closing; the orderly shutdown right after closes the wallet. The use is really given back: a later sync
/// opens and closes the wallet by itself.
#[tokio::test]
async fn lock_or_exit_mid_background_sync_closes_the_wallet_and_gives_its_use_back() {
    let h = harness().await;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    set(&h, |w| w.sync_gate = Some(gate.clone()));
    let syncing = async {
        while h.calls("wallet.sync") == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    };
    tokio::select! {
        _ = h.orch.sync_at_open() => panic!("the sync is held"),
        () = syncing => {}
    }
    assert_eq!((h.calls("wallet.close"), h.world.lock().unwrap().wallet_open), (0, true));
    assert_eq!(h.orch.busy_kind(), None, "nothing makes the lock or the exit wait");
    tokio::time::timeout(std::time::Duration::from_secs(10), h.orch.shutdown()).await.unwrap();
    assert_eq!(h.calls("wallet.close"), 1);
    assert!(!h.world.lock().unwrap().wallet_open, "closed by the shutdown");
    // The aborted sync holds no use any more: the next one is the only user, and closes the wallet itself.
    h.orch.sync_at_open().await.unwrap();
    assert_eq!((h.calls("wallet.open"), h.calls("wallet.close")), (2, 2));
    assert!(!h.world.lock().unwrap().wallet_open);
    drop(gate);
}

/// A `wallet.open` past its deadline is asked again, and when the retry answers with the opened wallet the operation
/// goes on with it. (That the sidecar answers such a retry with the open in progress is tested in the sidecar,
/// `wallet.test.ts`.)
#[tokio::test]
async fn an_open_past_its_deadline_is_asked_again_and_the_wallet_is_used() {
    let h = harness().await;
    set(&h, |w| w.script_open.push_back(RpcError::Timeout));
    assert!(h.orch.wallet_balance().await.is_ok());
    assert_eq!((h.calls("wallet.open"), h.calls("wallet.sync"), h.calls("wallet.close")), (2, 1, 1));
}

// --- Addresses ----------------------------------------------------------------------------------------------

#[tokio::test]
async fn aliases_fill_the_free_quota() {
    let mut h = harness().await;
    free_bono(&h).await;
    let first = h.orch.create_alias().await.unwrap();
    let second = h.orch.create_alias().await.unwrap();
    assert_eq!((first.slot.j, second.slot.j, first.slot.kind), (0, 1, AddressKind::Alias));
    assert!(first.display.starts_with("nube.verde.") && first.display.ends_with("@nightmail.local"));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::NoFreeSlot));
    assert!(h.progress().contains(&Progress::AddressReady));
    let stored = h.store.get_address(&bytes32(&first.addr_key).unwrap()).unwrap().unwrap();
    assert_eq!(sync_target(&keys(), &stored).unwrap().addr_key, stored.addr_key);
}

#[tokio::test]
async fn concurrent_operations_take_different_slots() {
    let h = harness().await;
    free_bono(&h).await;
    let (a, b) = tokio::join!(h.orch.create_alias(), h.orch.create_alias());
    let mut js = [a.unwrap().slot.j, b.unwrap().slot.j];
    js.sort();
    assert_eq!(js, [0, 1]);
}

#[tokio::test]
async fn no_bono_means_no_free_slot() {
    let h = harness().await;
    assert_eq!(h.orch.create_alias().await, Err(OrchError::NoFreeSlot));
}

#[tokio::test]
async fn mailbox_in_one_step() {
    let h = harness().await;
    free_bono(&h).await;
    let check = h.orch.check_name("Juan.Perez").await.unwrap();
    assert_eq!(check, NameCheck { normalized: "juan.perez".into(), available: true });
    let mailbox = h.orch.create_mailbox("Juan.Perez").await.unwrap();
    assert_eq!((mailbox.display.as_str(), mailbox.name.as_deref()), ("juan.perez@nightmail.local", Some("juan.perez")));
    assert_eq!(status(&h, SlotKind::Mailbox, 0), SlotStatus::Used);
    assert_eq!((h.calls("contract.proveCall"), h.calls("relay")), (1, 1), "a single transaction");
    assert_eq!(h.orch.create_mailbox("juan.perez").await, Err(OrchError::NameTaken));
}

/// The relays and proofs of a run, with the node's block time when each happened (Unix ms).
fn timeline(w: &World, what: &str) -> Vec<u64> {
    w.timeline.iter().filter(|(w, _)| *w == what).map(|(_, t)| *t).collect()
}

/// A live chain (blocks every 6 s on the fake clock, the indexer 18 s behind) and room for longer waits.
async fn live_harness(f: impl FnOnce(&mut World)) -> Harness {
    let cfg = OrchestratorConfig { pacing: Pacing { max_polls: 100, ..config().pacing }, ..config() };
    let h = harness_on(world(), cfg).await;
    set(&h, |w| {
        w.live = true;
        w.indexer_lag_ms = 18_000;
        f(w);
    });
    free_bono(&h).await;
    h
}

// --- The indexer behind the relayer's answer ---------------------------------------------------------------
// In the live fake the indexer (18 s behind the node) shows a transaction only once it reaches its block, while the
// relayer answers as soon as it is in a block: right after an answer, the state read is the old one.

#[tokio::test]
async fn a_mailbox_that_landed_but_was_reported_unknown_is_seen_not_proved_again() {
    let h = live_harness(|w| w.report_unknown = 1).await;
    h.orch.create_mailbox("ana").await.unwrap();
    assert_eq!((h.calls("contract.proveCall"), h.calls("relay")), (1, 1), "the next turn waited for the indexer");
    assert_eq!(status(&h, SlotKind::Mailbox, 0), SlotStatus::Used);
}

#[tokio::test]
async fn an_alias_that_landed_but_was_reported_unknown_is_adopted_not_proved_again() {
    let h = live_harness(|w| w.report_unknown = 1).await;
    let alias = h.orch.create_alias().await.unwrap();
    assert_eq!(alias.slot.j, 0);
    assert_eq!((h.calls("contract.proveCall"), h.calls("relay")), (1, 1));
}

#[tokio::test]
async fn a_name_just_created_is_not_offered_again_while_the_indexer_has_not_caught_up() {
    let h = live_harness(|_| {}).await;
    h.orch.create_mailbox("ana").await.unwrap();
    let taken = h.orch.hash(HashOp::AddrKey { name: "ana".into() }).await.unwrap();
    {
        let w = h.world.lock().unwrap();
        let landed = w.addresses.iter().any(|a| a.addr_key == taken);
        assert!(landed && !w.visible_addresses().contains(&taken), "indexer behind");
    }
    assert!(!h.orch.check_name("Ana").await.unwrap().available, "our own address counts");
    assert_eq!(h.orch.create_mailbox("ana").await, Err(OrchError::NameTaken), "no second slot spent on it");
}

#[tokio::test]
async fn after_a_mailbox_the_node_refused_the_next_one_does_not_wait_for_the_indexer() {
    let h = live_harness(|w| w.refuse_next.push_back("mailbox")).await;
    h.orch.create_mailbox("ana").await.unwrap();
    let w = h.world.lock().unwrap();
    let (proofs, relays) = (timeline(&w, "contract.proveCall"), timeline(&w, "relay"));
    assert_eq!(relays.len(), 2);
    // A definite refusal cannot land later: no waiting for the indexer (18 s behind) to catch up.
    assert!(proofs[1] - relays[0] < 18_000, "the second proof came {} ms after the first relay", proofs[1] - relays[0]);
    drop(w);
    assert_eq!(status(&h, SlotKind::Mailbox, 0), SlotStatus::Used);
}

#[tokio::test]
async fn names_are_validated() {
    let h = harness().await;
    assert_eq!(h.orch.check_name("admin").await, Err(OrchError::NameRejected { reason: NameProblem::Reserved }));
    assert_eq!(h.orch.check_name("a b").await, Err(OrchError::NameRejected { reason: NameProblem::Invalid }));
    assert!(addresses::alias_form("nube.verde.abcdef123456"));
    assert!(!addresses::alias_form("juan.perez"));
}

#[tokio::test]
async fn a_name_taken_before_registering_frees_the_slot() {
    let h = harness().await;
    free_bono(&h).await;
    let k = reserving_mailbox(&h, "eva").await;
    let taken = h.orch.hash(HashOp::AddrKey { name: "eva".into() }).await.unwrap();
    set(&h, |w| w.addresses.push(foreign(taken, AddressKind::Mailbox, "33".repeat(32))));
    assert_eq!(h.orch.drive(k).await, Err(OrchError::NameTaken));
    assert!(slot(&h, SlotKind::Mailbox, 0).is_none(), "the slot is freed");
    assert_eq!(h.calls("contract.proveCall"), 0);
}

#[tokio::test]
async fn a_name_taken_after_an_attempt_frees_the_slot_too() {
    let h = harness().await;
    free_bono(&h).await;
    let k = key(SlotKind::Mailbox, 0);
    let nul = bytes32(&h.orch.slot_nul(k).await.unwrap()).unwrap();
    let row = Slot {
        key: k,
        slot_nul: nul,
        status: SlotStatus::Reserving,
        addr_key: None,
        pending_name: Some("eva".into()),
        attempts: 1,
        updated_at: 0,
    };
    h.store.insert_slot(&row).unwrap();
    let taken = h.orch.hash(HashOp::AddrKey { name: "eva".into() }).await.unwrap();
    set(&h, |w| w.addresses.push(foreign(taken, AddressKind::Mailbox, "33".repeat(32))));
    assert_eq!(h.orch.drive(k).await, Err(OrchError::NameTaken));
    assert!(slot(&h, SlotKind::Mailbox, 0).is_none(), "none of its proofs can land: the slot is freed");
    assert_eq!(h.orch.pending_slots().await.unwrap(), []);
    assert_eq!(h.orch.create_mailbox("otra").await.unwrap().slot.j, 0, "the same slot takes another name");
}

#[tokio::test]
async fn a_taken_name_never_frees_a_slot_whose_nullifier_is_spent() {
    let h = harness().await;
    free_bono(&h).await;
    let k = reserving_mailbox(&h, "eva").await;
    let nul = h.orch.slot_nul(k).await.unwrap();
    let taken = h.orch.hash(HashOp::AddrKey { name: "eva".into() }).await.unwrap();
    set(&h, |w| {
        w.nullifiers.insert(nul);
        w.addresses.push(foreign(taken, AddressKind::Mailbox, "33".repeat(32)));
    });
    assert_eq!(h.orch.drive(k).await, Err(OrchError::StaleState), "the indexer contradicts the contract");
    assert_eq!(status(&h, SlotKind::Mailbox, 0), SlotStatus::Reserving, "the slot is kept, not freed");
    assert_eq!(h.calls("contract.proveCall"), 0);
}

#[tokio::test]
async fn a_name_the_contract_rejects_locally_as_taken_frees_the_slot() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_prove.push_back(rejected("address-taken")));
    assert_eq!(h.orch.create_mailbox("eva").await, Err(OrchError::NameTaken));
    assert!(slot(&h, SlotKind::Mailbox, 0).is_none());
    assert_eq!(h.calls("relay"), 0, "nothing was sent");
    assert_eq!(h.orch.create_mailbox("otra").await.unwrap().slot.j, 0);
}

#[tokio::test]
async fn create_mailbox_resumes_or_releases_a_previous_reserving_slot() {
    let h = harness().await;
    set(&h, |w| w.auto_time = true);
    free_bono(&h).await;
    reserving_mailbox(&h, "ana").await;
    let bea = h.orch.create_mailbox("bea").await.unwrap();
    assert_eq!((bea.slot.j, bea.name.as_deref()), (0, Some("bea")), "the 'ana' one with no attempts was released");
}

#[tokio::test]
async fn create_mailbox_resumes_the_same_name() {
    let h = harness().await;
    set(&h, |w| w.auto_time = true);
    free_bono(&h).await;
    reserving_mailbox(&h, "ana").await;
    assert_eq!(h.orch.create_mailbox("ana").await.unwrap().slot.j, 0);
}

#[tokio::test]
async fn a_failure_before_sending_releases_the_slot() {
    let h = harness().await;
    free_bono(&h).await;
    let failures = RetryPolicy::default().max_transient + 1;
    set(&h, |w| w.script_prove.extend((0..failures).map(|_| unavailable())));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::MidnightUnavailable));
    assert!(slot(&h, SlotKind::Alias, 0).is_none(), "neither ghost nor duplicate");
    assert_eq!(h.orch.create_alias().await.unwrap().slot.j, 0);
}

#[tokio::test]
async fn a_pending_alias_slot_is_resumed_by_create_alias() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    h.orch.create_alias().await.unwrap_err();
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 1, "received: the slot is kept");
    assert_eq!(h.orch.create_alias().await.unwrap().slot.j, 0, "the same slot is resumed");
    assert_eq!(h.store.list_slots(0).unwrap().len(), 1, "no new slot");
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 2);
}

#[tokio::test]
async fn a_name_taken_between_the_proof_and_its_block_frees_the_slot_without_spending_it() {
    let h = harness().await;
    free_bono(&h).await;
    let theirs = h.orch.hash(HashOp::AddrKey { name: "eva".into() }).await.unwrap();
    set(&h, |w| w.before_apply.push(foreign(theirs, AddressKind::Mailbox, "33".repeat(32))));
    assert_eq!(h.orch.create_mailbox("eva").await, Err(OrchError::NameTaken));
    assert_eq!((h.calls("contract.proveCall"), h.calls("relay")), (1, 1), "the node rejected the whole transaction");
    let nul = h.orch.slot_nul(key(SlotKind::Mailbox, 0)).await.unwrap();
    assert!(!h.world.lock().unwrap().nullifiers.contains(&nul), "the slot was not spent");
    assert!(slot(&h, SlotKind::Mailbox, 0).is_none(), "and it is free again");
    assert_eq!(h.orch.create_mailbox("otra").await.unwrap().slot.j, 0);
}

#[tokio::test]
async fn interrupted_mailbox_is_resumed() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    assert_eq!(h.orch.create_mailbox("luz").await, Err(OrchError::RelayerRefused));
    assert_eq!(status(&h, SlotKind::Mailbox, 0), SlotStatus::Reserving, "received: the slot is kept");
    let report = h.orch.resume().await.unwrap();
    assert_eq!((report.addresses, report.failed.len()), (1, 0));
    assert_eq!(h.store.list_addresses().unwrap()[0].display, "luz@nightmail.local");
}

#[tokio::test]
async fn relayer_busy_and_network_errors_resend_the_same_bytes_without_counting() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| {
        w.script_submit.extend([Ok(Submitted::Busy { retry_after_s: 7 }), Err(RelayError::Unavailable)]);
        w.script_status.push_back(Ok(TicketState::Queued));
    });
    h.orch.create_alias().await.unwrap();
    assert_eq!((h.calls("contract.proveCall"), h.calls("relay")), (1, 3), "one proof, three submissions");
    assert!(h.env.slept.lock().unwrap().contains(&Duration::from_secs(7)));
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 1, "only the accepted submission counts");
}

#[tokio::test]
async fn an_unreachable_relayer_is_told_apart_from_a_busy_one() {
    let mut h = harness().await;
    free_bono(&h).await;
    // Busy, then no answer up to the cap: what counts is how it ends.
    set(&h, |w| {
        w.script_submit.push_back(Ok(Submitted::Busy { retry_after_s: 1 }));
        w.script_submit.extend((0..5).map(|_| Err(RelayError::Unreachable)));
    });
    assert_eq!(h.orch.create_alias().await, Err(OrchError::ServerUnreachable));
    let progress = h.progress();
    assert_eq!(progress.iter().filter(|p| **p == Progress::Retrying).count(), 1, "only the 'busy' one");
    assert_eq!(progress.iter().filter(|p| **p == Progress::ServerUnreachable).count(), 4);
    assert_eq!(h.calls("contract.proveCall"), 1, "the same bytes on every resend");
    // The other way round: no answer, then busy up to the cap → the generic text.
    set(&h, |w| {
        w.script_submit.push_back(Err(RelayError::Unreachable));
        w.script_submit.extend((0..5).map(|_| Ok(Submitted::Busy { retry_after_s: 1 })));
    });
    assert_eq!(h.orch.create_alias().await, Err(OrchError::ServiceUnavailable));
    assert!(OrchError::ServerUnreachable.may_clear_by_itself());
}

#[tokio::test]
async fn with_the_relayer_down_nothing_is_proved_or_counted() {
    let mut h = harness().await;
    free_bono(&h).await;
    h.progress();
    // No answer up to the wait cap: no proof and no attempt spent.
    set(&h, |w| w.script_reachable.extend([false; 6]));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::ServerUnreachable));
    assert_eq!((h.calls("reach"), h.calls("contract.proveCall"), h.calls("relay")), (6, 0, 0));
    assert_eq!(slot(&h, SlotKind::Alias, 0).map_or(0, |s| s.attempts), 0, "no attempt spent");
    let progress = h.progress();
    assert_eq!(progress.iter().filter(|p| **p == Progress::ServerUnreachable).count(), 5);
    assert!(!progress.contains(&Progress::Proving));
    // It answers again on the third check: then one proof is made and sent.
    set(&h, |w| w.script_reachable.extend([false, false]));
    h.orch.create_alias().await.unwrap();
    assert_eq!((h.calls("reach"), h.calls("contract.proveCall")), (9, 1));
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 1);
}

#[tokio::test]
async fn a_proof_the_relayer_never_received_spends_no_attempt() {
    let h = harness().await;
    free_bono(&h).await;
    // It answers before proving and goes down during the proof: busy, 5xx and no answer do not count.
    set(&h, |w| {
        w.script_submit.extend([Ok(Submitted::Busy { retry_after_s: 1 }), Err(RelayError::Unavailable)]);
        w.script_submit.extend((0..4).map(|_| Err(RelayError::Unreachable)));
    });
    assert_eq!(h.orch.create_alias().await, Err(OrchError::ServerUnreachable));
    assert_eq!(h.calls("contract.proveCall"), 1);
    assert_eq!(slot(&h, SlotKind::Alias, 0).map_or(0, |s| s.attempts), 0, "it never received it");
    // Another proof the relayer does receive (and rejects twice with the same bytes): it counts once.
    set(&h, |w| w.script_submit.extend([Ok(Submitted::Busy { retry_after_s: 1 }), Err(RelayError::NotRelayable)]));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RelayerRefused));
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 1);
    // Accepted after a "busy": one proof, one attempt.
    set(&h, |w| w.script_submit.push_back(Ok(Submitted::Busy { retry_after_s: 1 })));
    h.orch.create_alias().await.unwrap();
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 2);
}

#[tokio::test]
async fn bad_ttl_and_expired_mean_a_new_proof_after_a_later_block() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| {
        w.script_submit.push_back(Ok(Submitted::BadTtl));
        w.script_status.push_back(Ok(TicketState::Done(RelayOutcome::Expired)));
    });
    let snapshots = h.calls("contract.snapshot");
    h.orch.create_alias().await.unwrap();
    assert_eq!(h.calls("contract.proveCall"), 3, "bad-ttl and expired: a new proof each time");
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 3, "each distinct proof counts");
    assert!(h.calls("contract.snapshot") > snapshots + 3, "waited for a later block and checked the chain");
}

#[tokio::test]
async fn proof_cap_pauses_the_slot_until_the_user_resumes_it() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_status.extend((0..MAX_PROOFS).map(|_| Ok(TicketState::Done(RelayOutcome::Rejected)))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::AttemptsExhausted));
    assert_eq!(status(&h, SlotKind::Alias, 0), SlotStatus::Reserving, "paused in its state");
    assert_eq!(h.calls("contract.proveCall"), MAX_PROOFS as usize, "{MAX_PROOFS} rejections and no more proofs");
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, MAX_PROOFS);
    let report = h.orch.resume().await.unwrap();
    assert_eq!(
        report.failed,
        [SlotFailure { slot: key(SlotKind::Alias, 0).into(), error: OrchError::AttemptsExhausted }]
    );
    assert_eq!(h.orch.resume_paused_slot(key(SlotKind::Alias, 0).into()).await.unwrap().slot.j, 0);
}

#[tokio::test]
async fn pending_slots_lists_half_done_slots_and_marks_the_paused_ones() {
    let h = harness().await;
    free_bono(&h).await;
    assert_eq!(h.orch.pending_slots().await.unwrap(), []);
    let mailbox = reserving_mailbox(&h, "juan.perez").await;
    set(&h, |w| w.script_status.extend((0..MAX_PROOFS).map(|_| Ok(TicketState::Done(RelayOutcome::Rejected)))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::AttemptsExhausted));
    let pending = h.orch.pending_slots().await.unwrap();
    assert_eq!(
        pending,
        [
            PendingSlot {
                slot: mailbox.into(),
                paused: false,
                in_progress: false,
                stopped: false,
                stop_reason: None,
                abandonable: true,
                name: Some("juan.perez".into())
            },
            PendingSlot {
                slot: key(SlotKind::Alias, 0).into(),
                paused: true,
                in_progress: false,
                stopped: true,
                stop_reason: Some(OrchError::AttemptsExhausted),
                abandonable: false,
                name: None
            },
        ],
        "mailbox before alias; the alias used up its cap and its proofs can still get in"
    );
    assert!(!format!("{:?}", pending[0]).contains("juan"), "Debug without the name");
    h.env.now.fetch_add(actions::ABANDON_TTL_S + 1, std::sync::atomic::Ordering::SeqCst);
    assert!(h.orch.pending_slots().await.unwrap()[1].abandonable, "past the TTL of its last proof");
    h.orch.resume_paused_slot(key(SlotKind::Alias, 0).into()).await.unwrap();
    assert_eq!(h.orch.pending_slots().await.unwrap().len(), 1, "the alias is done");
}

#[tokio::test]
async fn pending_slots_marks_the_slot_an_operation_is_driving() {
    let h = harness().await;
    free_bono(&h).await;
    let mailbox = reserving_mailbox(&h, "juan.perez").await;
    let in_progress = |p: Vec<PendingSlot>| p.iter().map(|p| p.in_progress).collect::<Vec<_>>();
    {
        let _driving = addresses::Driving::mark(&h.orch.driving, None, mailbox);
        assert_eq!(in_progress(h.orch.pending_slots().await.unwrap()), [true]);
    }
    assert_eq!(in_progress(h.orch.pending_slots().await.unwrap()), [false], "when it finishes (or fails), the mark is cleared");
    // `drive` marks the slot and unmarks it on exit, also on error.
    set(&h, |w| w.script_status.extend((0..MAX_PROOFS).map(|_| Ok(TicketState::Done(RelayOutcome::Rejected)))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::AttemptsExhausted));
    assert_eq!(in_progress(h.orch.pending_slots().await.unwrap()), [false, false]);
}

#[tokio::test]
async fn pending_slots_marks_as_stopped_only_what_needs_the_user() {
    let h = harness().await;
    free_bono(&h).await;
    let stopped = |p: Vec<PendingSlot>| p.iter().map(|p| p.stopped).collect::<Vec<_>>();
    // A failure that clears by itself (Midnight not answering): the app will retry it, it is not stopped.
    set(&h, |w| w.script_status.push_back(Err(RelayError::RateLimited { retry_after_s: 60 })));
    assert!(h.orch.create_alias().await.unwrap_err().may_clear_by_itself());
    assert_eq!(stopped(h.orch.pending_slots().await.unwrap()), [false]);
    assert_eq!(h.orch.pending_slots().await.unwrap()[0].stop_reason, None, "not stopped, no reason");
    // A rejection that would just repeat: stopped until the user acts.
    h.env.now.fetch_add(61, std::sync::atomic::Ordering::SeqCst);
    set(&h, |w| w.script_status.push_back(Ok(TicketState::Done(RelayOutcome::Refused))));
    assert_eq!(h.orch.resume().await.unwrap().failed[0].error, OrchError::RelayerRefused);
    assert_eq!(stopped(h.orch.pending_slots().await.unwrap()), [true]);
    assert_eq!(
        h.orch.pending_slots().await.unwrap()[0].stop_reason,
        Some(OrchError::RelayerRefused),
        "the row says why: the error of its last attempt"
    );
    // Really stopped: the background retry leaves it alone (and spends no proof), but reports it.
    let proofs = h.calls("contract.proveCall");
    let report = h.orch.resume_background().await.unwrap();
    assert_eq!(h.calls("contract.proveCall"), proofs, "the background loop does not drive a stopped slot");
    assert_eq!(report.failed[0].error, OrchError::RelayerRefused, "it shows in the report with its last error");
    assert!(!report.needs_retry(), "and it does not keep the loop alive");
    assert_eq!(stopped(h.orch.pending_slots().await.unwrap()), [true]);
    // What the user asks for ("Retry", or unlocking) does drive it. If it succeeds, it is no longer stopped.
    h.orch.resume().await.unwrap();
    assert_eq!(h.orch.pending_slots().await.unwrap(), []);
    assert!(h.orch.stuck.lock().unwrap().is_empty(), "a `drive` that succeeds removes it");
}

#[tokio::test]
async fn the_background_retry_skips_a_slot_out_of_attempts_but_the_user_can_resume_it() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_status.extend((0..MAX_PROOFS).map(|_| Ok(TicketState::Done(RelayOutcome::Rejected)))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::AttemptsExhausted));
    let snapshots = h.calls("contract.snapshot");
    let report = h.orch.resume_background().await.unwrap();
    assert_eq!(report.failed[0].error, OrchError::AttemptsExhausted);
    assert_eq!(h.calls("contract.snapshot"), snapshots, "does not even check the chain for it");
    assert!(h.orch.pending_slots().await.unwrap()[0].stopped);
}

#[tokio::test]
async fn in_progress_wins_over_stopped() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RelayerRefused));
    let alias = key(SlotKind::Alias, 0);
    assert!(h.orch.pending_slots().await.unwrap()[0].stopped);
    let _driving = addresses::Driving::mark(&h.orch.driving, None, alias);
    let row = &h.orch.pending_slots().await.unwrap()[0];
    assert!(row.in_progress && !row.stopped, "while being driven, it is not stopped");
}

#[tokio::test]
async fn a_slot_in_progress_has_no_stop_reason_even_with_a_saved_error() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RelayerRefused));
    let alias = key(SlotKind::Alias, 0);
    assert_eq!(*h.orch.stuck.lock().unwrap(), [(alias, OrchError::RelayerRefused)], "the error is saved");
    let _driving = addresses::Driving::mark(&h.orch.driving, None, alias);
    assert_eq!(h.orch.pending_slots().await.unwrap()[0].stop_reason, None, "in progress: no stop reason");
}

#[tokio::test]
async fn attempts_exhausted_wins_over_a_saved_error() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_status.extend((0..MAX_PROOFS).map(|_| Ok(TicketState::Done(RelayOutcome::Rejected)))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::AttemptsExhausted));
    let alias = key(SlotKind::Alias, 0);
    // Cap used up and, on top of that, the last attempt stored with another error that does not clear by itself.
    *h.orch.stuck.lock().unwrap() = vec![(alias, OrchError::RelayerRefused)];
    let row = &h.orch.pending_slots().await.unwrap()[0];
    assert!(row.stopped);
    assert_eq!(row.stop_reason, Some(OrchError::AttemptsExhausted), "the cap wins over the error");
}

#[tokio::test]
async fn a_saved_error_is_cleared_when_the_next_attempt_fails_with_something_passing() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RelayerRefused));
    assert_eq!(h.orch.pending_slots().await.unwrap()[0].stop_reason, Some(OrchError::RelayerRefused));
    // The user retries and this time something that clears by itself fails: no longer stopped, old error dropped.
    set(&h, |w| w.script_submit.push_back(Err(RelayError::RateLimited { retry_after_s: 60 })));
    assert!(h.orch.resume().await.unwrap().failed[0].error.may_clear_by_itself());
    assert!(h.orch.stuck.lock().unwrap().is_empty(), "the saved error is cleared");
    let row = &h.orch.pending_slots().await.unwrap()[0];
    assert!(!row.stopped);
    assert_eq!(row.stop_reason, None);
}

#[tokio::test]
async fn driving_a_slot_tells_the_app_when_it_starts_and_ends() {
    let mut h = harness().await;
    free_bono(&h).await;
    let _ = std::iter::from_fn(|| h.events.try_recv().ok()).count();
    h.orch.create_alias().await.unwrap();
    let events: Vec<OrchEvent> = std::iter::from_fn(|| h.events.try_recv().ok()).collect();
    let changes: Vec<usize> =
        events.iter().enumerate().filter(|(_, e)| **e == OrchEvent::PendingChanged).map(|(i, _)| i).collect();
    assert_eq!(changes.len(), 2, "one when setting the mark and another when clearing it: {events:?}");
    let proving = events.iter().position(|e| matches!(e, OrchEvent::Progress(p) if p.progress == Progress::Proving));
    assert!(proving.is_some_and(|i| changes[0] < i && i < changes[1]), "the proof runs with the slot marked");
}

#[tokio::test]
async fn resume_marks_the_slot_and_tells_the_app_before_its_wait() {
    let mut h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RelayerRefused));
    let _ = std::iter::from_fn(|| h.events.try_recv().ok()).count();
    h.orch.resume().await.unwrap();
    let events: Vec<OrchEvent> = std::iter::from_fn(|| h.events.try_recv().ok()).collect();
    assert_eq!(events.first(), Some(&OrchEvent::PendingChanged), "first, before the wait and the proof");
    assert_eq!(events.iter().filter(|e| **e == OrchEvent::PendingChanged).count(), 2, "the `drive` mark is not repeated");
}

#[test]
fn resume_retries_alone_only_what_can_clear_up_by_itself() {
    let failed = |error| ResumeReport {
        failed: vec![SlotFailure { slot: key(SlotKind::Alias, 0).into(), error }],
        ..Default::default()
    };
    assert!(!ResumeReport::default().needs_retry());
    for error in
        [OrchError::ServiceUnavailable, OrchError::MidnightUnavailable, OrchError::Busy, OrchError::StillPending]
    {
        assert!(failed(error).needs_retry(), "{error:?}");
    }
    for error in [
        OrchError::AttemptsExhausted,
        OrchError::StaleState,
        OrchError::NeedsName,
        OrchError::WrongName,
        OrchError::SlotBurned,
        OrchError::NameTaken,
        OrchError::NameRejected { reason: NameProblem::Reserved },
        OrchError::BadConfig,
        OrchError::ContractMismatch,
        OrchError::ContractUntrusted,
        OrchError::SidecarTooOld,
        OrchError::Clock,
        OrchError::Internal,
        OrchError::Store,
        OrchError::CallRejected { reason: CallProblem::NotABono },
        OrchError::CallRejected { reason: CallProblem::SlotAlreadyUsed },
        OrchError::CallRejected { reason: CallProblem::AddressTaken },
        // Deterministic: the suffix comes from fixed keys and `slot_nul`.
        OrchError::AliasSuffixTaken,
    ] {
        assert!(!failed(error).needs_retry(), "{error:?}");
    }
    let bonos = |error| ResumeReport { bonos_error: Some(error), ..Default::default() };
    assert!(bonos(OrchError::Busy).needs_retry(), "with a payment in flight the leaves are checked later");
    assert!(!bonos(OrchError::StaleState).needs_retry());
    let mixed = ResumeReport {
        failed: vec![
            SlotFailure { slot: key(SlotKind::Alias, 0).into(), error: OrchError::AttemptsExhausted },
            SlotFailure { slot: key(SlotKind::Alias, 1).into(), error: OrchError::RateLimited { retry_after_s: 5 } },
        ],
        ..Default::default()
    };
    assert!(mixed.needs_retry(), "one retryable failure is enough");
}

/// A `resume` turn with the relayer not answering says in its report to wait for the relayer (the app loop reads this
/// to stop turning until it answers).
#[tokio::test]
async fn a_resume_turn_with_the_relayer_down_asks_to_wait_for_it() {
    let h = harness().await;
    free_bono(&h).await;
    // A half-done alias (a submitted proof the relayer refused).
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RelayerRefused));
    let proofs = h.calls("contract.proveCall");
    set(&h, |w| w.script_reachable.extend([false; 6]));
    let report = h.orch.resume().await.unwrap();
    assert_eq!(report.failed[0].error, OrchError::ServerUnreachable);
    assert_eq!(report.retry.server, ServerParts { relayer: true, issuer: false });
    assert_eq!(h.calls("contract.proveCall"), proofs, "without proving anything");
}

#[test]
fn the_report_says_which_part_of_our_server_did_not_serve() {
    let report = |failed: Vec<OrchError>, bonos_error| ResumeReport {
        failed: failed.into_iter().map(|error| SlotFailure { slot: key(SlotKind::Alias, 0).into(), error }).collect(),
        bonos_error,
        ..Default::default()
    };
    assert_eq!(report(vec![], None).server_down(), ServerParts::default());
    let relayer = ServerParts { relayer: true, issuer: false };
    assert_eq!(report(vec![OrchError::NameTaken, OrchError::ServerUnreachable], None).server_down(), relayer);
    assert_eq!(report(vec![OrchError::ServiceUnavailable], None).server_down(), relayer);
    let issuer = ServerParts { relayer: false, issuer: true };
    assert_eq!(report(vec![], Some(OrchError::ServiceUnavailable)).server_down(), issuer);
    let others = vec![OrchError::RateLimited { retry_after_s: 5 }, OrchError::MidnightUnavailable, OrchError::AttemptsExhausted];
    assert!(!report(others, Some(OrchError::Busy)).server_down().any(), "a 429 says when to come back, and the rest is not the server");
}

#[tokio::test]
async fn with_the_cap_reached_the_chain_is_checked_first() {
    let h = harness().await;
    free_bono(&h).await;
    // Lost tickets up to the last proof of the cap, which lands but the relayer reports `unknown`.
    set(&h, |w| {
        w.script_status.extend((1..MAX_PROOFS).map(|_| Err(RelayError::NotFound)));
        w.report_unknown = 1;
    });
    let alias = h.orch.create_alias().await.unwrap();
    assert_eq!(h.calls("contract.proveCall"), MAX_PROOFS as usize, "with the cap used up, the chain had the address");
    assert_eq!(h.store.get_address(&bytes32(&alias.addr_key).unwrap()).unwrap().unwrap().display, alias.display);
}

#[tokio::test]
async fn unknown_that_did_enter_is_found_without_a_new_proof() {
    let h = harness().await;
    set(&h, |w| {
        w.auto_time = true;
        w.report_unknown = 1;
    });
    free_bono(&h).await;
    let mailbox = h.orch.create_mailbox("sol").await.unwrap();
    assert_eq!(mailbox.name.as_deref(), Some("sol"));
    assert_eq!(h.calls("contract.proveCall"), 1, "the address was seen on chain: no second proof");
}

#[tokio::test]
async fn relayer_errors_count_only_a_received_proof() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RelayerRefused));
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 1, "submitted: it counts and the slot is kept");
    set(&h, |w| w.script_submit.push_back(Err(RelayError::RateLimited { retry_after_s: 3600 })));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RateLimited { retry_after_s: 3600 }));
    // No new proof is sent until what the relayer asked for has passed.
    h.env.now.fetch_add(3600, std::sync::atomic::Ordering::SeqCst);
    set(&h, |w| w.script_submit.extend((0..6).map(|_| Ok(Submitted::Busy { retry_after_s: 1 }))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::ServiceUnavailable));
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 1, "429 and 'busy': it did not receive it");
    set(&h, |w| w.script_status.push_back(Ok(TicketState::Done(RelayOutcome::Refused))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RelayerRefused));
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 2, "accepted (ticket): it counts");
    assert_eq!(h.orch.create_alias().await.unwrap().slot.j, 0);
}

/// A relayer 429 says when to come back; until then no proof (it is known to be rejected and would spend a slot
/// attempt), neither from a user operation nor from `resume`, and the report says how long to wait.
#[tokio::test]
async fn a_rate_limited_relayer_gets_no_proof_until_it_allows_one() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_status.push_back(Err(RelayError::RateLimited { retry_after_s: 3600 })));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RateLimited { retry_after_s: 3600 }));
    let (proofs, attempts) = (h.calls("contract.proveCall"), slot(&h, SlotKind::Alias, 0).unwrap().attempts);
    h.env.now.fetch_add(600, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RateLimited { retry_after_s: 3000 }));
    let report = h.orch.resume().await.unwrap();
    assert!(matches!(report.failed[..], [SlotFailure { error: OrchError::RateLimited { .. }, .. }]), "{report:?}");
    assert!(report.needs_retry());
    assert!((2990..=3000).contains(&report.retry.not_before_s), "{:?}", report.retry);
    assert_eq!(h.calls("contract.proveCall"), proofs, "not one more proof");
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, attempts, "not one more attempt");
    h.env.now.fetch_add(3000, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(h.orch.create_alias().await.unwrap().slot.j, 0, "after the deadline, it goes on");
}

#[test]
fn the_report_says_how_long_a_retry_is_pointless() {
    let failure = |j, error| SlotFailure { slot: key(SlotKind::Alias, j).into(), error };
    let report = ResumeReport {
        failed: vec![
            failure(0, OrchError::RateLimited { retry_after_s: 60 }),
            failure(1, OrchError::RateLimited { retry_after_s: 500 }),
            failure(2, OrchError::BonoNotReady),
            failure(3, OrchError::ServiceUnavailable),
        ],
        ..Default::default()
    };
    assert_eq!(report.not_before_s(), 500, "the longest wait asked for");
    assert_eq!(ResumeReport::default().not_before_s(), 0);
}

/// Pending work without an error (journal purchase, leaf with a valid receipt) is looked at again, and the turn that
/// closes an expired purchase comes on time.
#[tokio::test]
async fn resume_keeps_looking_at_a_purchase_in_the_journal_until_it_closes() {
    let h = harness().await;
    set(&h, |w| w.script_buy.extend([RpcError::Timeout, RpcError::Timeout, RpcError::Timeout]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    assert!(!h.orch.wallet_busy(), "nothing is left in flight in the wallet");
    assert_eq!(h.orch.payment_pending().await, Ok(true));
    let report = h.orch.resume().await.unwrap();
    assert!(report.failed.is_empty() && report.bonos_error.is_none(), "{report:?}");
    assert!(report.needs_retry(), "it can still get in: checked again");
    let due = report.retry.due_in_s.unwrap();
    assert!(due > resume::BUY_CLEANUP_S as u64 && due <= (resume::BUY_CLEANUP_S + 120) as u64, "{due}");
    h.env.now.fetch_add(due as i64, std::sync::atomic::Ordering::SeqCst);
    let report = h.orch.resume().await.unwrap();
    assert!(h.store.list_journal().unwrap().is_empty());
    assert!(!h.orch.wallet_busy());
    assert!(!report.needs_retry() && report.retry.due_in_s.is_none());
    assert_eq!(h.orch.payment_pending().await, Ok(false));
}

/// With Midnight down (the leaf lookup fails) the turn still closes expired purchases: no expired entry is left in
/// the journal.
#[tokio::test]
async fn resume_closes_expired_purchases_even_if_the_leaves_cannot_be_checked() {
    let h = harness().await;
    set(&h, |w| w.script_buy.extend([RpcError::Timeout, RpcError::Timeout, RpcError::Timeout]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    h.env.now.fetch_add(resume::BUY_CLEANUP_S + 1, std::sync::atomic::Ordering::SeqCst);
    set(&h, |w| w.script_find.extend((0..20).map(|_| RpcError::Timeout)));
    let report = h.orch.resume().await.unwrap();
    assert!(report.bonos_error.is_some(), "the leaf query failed: {report:?}");
    assert!(h.store.list_journal().unwrap().is_empty(), "the expired purchase is closed anyway");
    assert!(!h.orch.wallet_busy());
    assert_eq!(report.retry.due_in_s, None);
    assert_eq!(h.store.get_bono(0, 0).unwrap().unwrap().status, BonoStatus::Requested, "the leaf is not touched");
}

/// Abandoning a purchase whose outcome is unknown waits for its window.
#[tokio::test]
async fn forgetting_a_purchase_of_unknown_outcome_waits_for_its_window() {
    let h = harness().await;
    set(&h, |w| w.script_buy.extend([RpcError::Timeout, RpcError::Timeout, RpcError::Timeout]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    assert_eq!(h.orch.forget_pending_bono(0, 0).await, Err(OrchError::StillPending), "it can still get in");
    h.env.now.fetch_add(resume::BUY_CLEANUP_S + 1, std::sync::atomic::Ordering::SeqCst);
    h.orch.forget_pending_bono(0, 0).await.unwrap();
    assert!(h.store.get_bono(0, 0).unwrap().is_none());
}

#[tokio::test]
async fn resume_keeps_looking_at_a_leaf_with_a_receipt_in_its_window() {
    let h = harness().await;
    // An Issuer 429 leaves nothing that may resolve itself (leaf claimed, no receipt).
    set(&h, |w| w.script_issue.push_back(Err(IssuerError::RateLimited { retry_after_s: 9 })));
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::RateLimited { retry_after_s: 9 }));
    assert_eq!(h.orch.payment_pending().await, Ok(false));
    set(&h, |w| w.issue_delay = 100);
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::StillPending));
    assert_eq!(h.orch.payment_pending().await, Ok(true));
    let report = h.orch.resume().await.unwrap();
    assert!(report.failed.is_empty() && report.bonos_error.is_none(), "{report:?}");
    assert!(report.needs_retry(), "the Issuer committed to inserting it: checked again");
    assert_eq!(report.retry.due_in_s, None);
    h.env.now.fetch_add(3301, std::sync::atomic::Ordering::SeqCst);
    let report = h.orch.resume().await.unwrap();
    assert!(!report.needs_retry(), "past the deadline: the user can now abandon it");
}

#[tokio::test]
async fn a_queued_ticket_is_polled_until_the_cap() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_status.extend((0..60).map(|_| Ok(TicketState::Queued))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::StillPending));
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 1);
}

#[tokio::test]
async fn foreign_keys_at_our_nullifier_burn_the_slot() {
    let h = harness().await;
    free_bono(&h).await;
    let nul = h.orch.slot_nul(key(SlotKind::Alias, 0)).await.unwrap();
    set(&h, |w| {
        w.nullifiers.insert(nul.clone());
        w.addresses.push(foreign("44".repeat(32), AddressKind::Alias, nul));
    });
    assert_eq!(h.orch.create_alias().await, Err(OrchError::SlotBurned));
    assert_eq!(status(&h, SlotKind::Alias, 0), SlotStatus::Burned);
}

#[tokio::test]
async fn a_spent_nullifier_without_address_is_stale_state_not_burned() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_prove.push_back(rejected("slot-already-used")));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::StaleState));
    assert!(slot(&h, SlotKind::Alias, 0).is_none(), "nothing submitted: released, never burned");
    let nul = h.orch.slot_nul(key(SlotKind::Alias, 0)).await.unwrap();
    set(&h, |w| {
        w.nullifiers.insert(nul);
    });
    assert_eq!(h.orch.create_alias().await, Err(OrchError::StaleState));
    assert!(slot(&h, SlotKind::Alias, 0).is_none());
    assert_eq!(h.calls("contract.proveCall"), 1, "with the nullifier spent and nothing found, nothing is proved");
}

#[tokio::test]
async fn alias_suffix_taken() {
    let h = harness().await;
    free_bono(&h).await;
    let k = key(SlotKind::Alias, 0);
    let keys = h.orch.address_keys(k).unwrap();
    let nul = h.orch.slot_nul(k).await.unwrap();
    let mine = alias_key(&hex::encode(keys.enc_public), &hex::encode(keys.auth_public), &nul);
    let theirs = format!("{}{}", &mine[..12], "f".repeat(52));
    set(&h, |w| w.addresses.push(foreign(theirs, AddressKind::Alias, "55".repeat(32))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::AliasSuffixTaken));
    assert!(slot(&h, SlotKind::Alias, 0).is_none());
}

// --- Sidecar errors -----------------------------------------------------------------------------------------

#[tokio::test]
async fn sidecar_errors_policy() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_prove.push_back(stale("future", -90_000)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::Clock));
    set(&h, |w| w.script_prove.extend([unavailable(), RpcError::Timeout, stale("old", 200_000)]));
    assert!(h.orch.create_alias().await.is_ok(), "transient failures: capped retry");
    set(&h, |w| w.script_prove.push_back(rejected("no-slots-left")));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::CallRejected { reason: CallProblem::NoSlotsLeft }));
}

/// A real network has hiccups longer than a few seconds (a remote indexer answering 429 or 5xx, a finality pause):
/// transient failures are retried with a doubling wait, `max_transient` times (3 + 6 + 12 + 24 s), then given up.
#[test]
fn transient_waits_double_up_to_the_cap() {
    let retry = RetryPolicy::default();
    let waits: Vec<u64> = (1..=retry.max_transient).map(|n| retry.transient_delay(n).as_secs()).collect();
    assert_eq!(waits, [3, 6, 12, 24]);
    assert_eq!(retry.transient_delay(30), retry.transient_wait_cap, "capped, no overflow");
    assert_eq!(retry.transient_delay(0), retry.transient_wait, "the first wait");
}

#[tokio::test]
async fn transient_failures_are_retried_with_growing_waits() {
    let h = harness().await;
    free_bono(&h).await;
    let retry = RetryPolicy::default();
    set(&h, |w| w.script_prove.extend((0..retry.max_transient).map(|_| unavailable())));
    h.env.slept.lock().unwrap().clear();
    assert!(h.orch.create_alias().await.is_ok(), "the last retry goes through");
    let slept = h.env.slept.lock().unwrap().clone();
    let expected: Vec<Duration> = (1..=retry.max_transient).map(|n| retry.transient_delay(n)).collect();
    assert_eq!(slept, expected, "exactly these waits, in order");
}

/// A sidecar call that times out (a proof or a registry read that took its whole deadline) keeps the old limit of
/// `max_timeouts` retries, so it takes no longer than before; other transient failures get `max_transient`.
#[tokio::test]
async fn timeouts_keep_their_own_retry_limit() {
    let h = harness().await;
    free_bono(&h).await;
    let retry = RetryPolicy::default();
    assert_eq!(retry.max_timeouts, 3);
    let before = h.calls("contract.proveCall");
    set(&h, |w| w.script_prove.extend((0..retry.max_timeouts + 1).map(|_| RpcError::Timeout)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::MidnightUnavailable));
    assert_eq!(h.calls("contract.proveCall") - before, retry.max_timeouts as usize + 1, "no extra retry");
    set(&h, |w| w.script_prove.clear());
    assert!(h.orch.create_alias().await.is_ok());
}

#[tokio::test]
async fn not_a_bono_counts_as_an_attempt() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_prove.push_back(rejected("not-a-bono")));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::CallRejected { reason: CallProblem::NotABono }));
    assert_eq!(slot(&h, SlotKind::Alias, 0).unwrap().attempts, 1);
}

#[tokio::test]
async fn contract_mismatch_is_neutral_and_saves_nothing() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_prove.push_back(remote(codes::CONTRACT_MISMATCH, serde_json::Value::Null)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::ContractMismatch));
    assert!(slot(&h, SlotKind::Alias, 0).is_none(), "nothing proved or submitted: the slot is released");
    assert_eq!(h.calls("relay"), 0);
    assert!(h.orch.create_alias().await.is_ok(), "checked again on every attempt");
}

/// A contract with circuits the app was never told about is refused wherever it is read, and nothing is
/// proved, relayed or spent on it. It is checked again on each attempt (the sidecar decides, the core stores nothing).
#[tokio::test]
async fn an_untrusted_contract_stops_the_operation_and_saves_nothing() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_prove.push_back(remote(codes::CONTRACT_UNTRUSTED, serde_json::Value::Null)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::ContractUntrusted));
    assert!(slot(&h, SlotKind::Alias, 0).is_none(), "nothing proved or submitted: the slot is released");
    assert_eq!(h.calls("relay"), 0);
    assert!(!OrchError::ContractUntrusted.may_clear_by_itself(), "waiting does not fix it: an app update does");
    assert_eq!(super::chain::remote_error(codes::CONTRACT_UNTRUSTED, &None), OrchError::ContractUntrusted);
    assert!(h.orch.create_alias().await.is_ok(), "checked again on every attempt");
}

#[tokio::test]
async fn behind_has_a_per_operation_cap_and_a_durable_global_stop() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_prove.extend((0..3).map(|_| stale("behind", 1_000))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::StaleState), "3 in a row in one operation");
    assert_eq!(h.store.get_chain_cursor().unwrap(), crate::store::ChainCursor { min_leaf_count: 1, behind_streak: 3 });
    set(&h, |w| w.script_prove.extend((0..3).map(|_| stale("behind", 1_000))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::StaleState), "syncs again first, but keeps its own cap");
    assert_eq!(h.store.get_chain_cursor().unwrap().behind_streak, 3, "the streak started again from 0");
    // Work nobody asked for stops at the global cap, without calling the sidecar.
    for _ in 0..3 {
        h.store.increment_behind_streak().unwrap();
    }
    let finds = h.calls("contract.findBonos");
    let leaf = ["00".repeat(32)];
    assert_eq!(h.orch.find_leaves(&leaf).await.err(), Some(OrchError::StaleState), "global streak at the cap: lasting");
    assert_eq!(h.orch.find_leaves(&leaf).await.err(), Some(OrchError::StaleState));
    assert_eq!(h.calls("contract.findBonos"), finds, "without calling the sidecar");
    // "Sync again" lifts it, and so does an address operation the user asks for, on its own.
    h.orch.retry_stale().await.unwrap();
    assert_ne!(h.orch.find_leaves(&leaf).await.err(), Some(OrchError::StaleState));
    for _ in 0..6 {
        h.store.increment_behind_streak().unwrap();
    }
    assert!(h.orch.create_alias().await.is_ok(), "creating syncs again on its own at the cap");
    assert_eq!(h.store.get_chain_cursor().unwrap().behind_streak, 0, "a success resets the streak to 0");
    assert_eq!(h.store.get_chain_cursor().unwrap().min_leaf_count, 1, "no ratchet reset");
    assert!(h.world.lock().unwrap().min_leaf_seen.iter().all(Option::is_some), "minLeafCount on every call");
}

/// The user never needs "Sync again" to create a mailbox or resume a paused alias: they sync again on their own.
#[tokio::test]
async fn address_operations_the_user_asks_for_sync_again_on_their_own() {
    let h = harness().await;
    set(&h, |w| w.auto_time = true);
    free_bono(&h).await;
    let at_cap = |h: &Harness| {
        for _ in 0..h.orch.d.config.retry.behind_halt {
            h.store.increment_behind_streak().unwrap();
        }
    };
    at_cap(&h);
    assert_eq!(h.orch.create_mailbox("ana").await.unwrap().name.as_deref(), Some("ana"));
    set(&h, |w| w.script_status.extend((0..MAX_PROOFS).map(|_| Ok(TicketState::Done(RelayOutcome::Rejected)))));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::AttemptsExhausted));
    at_cap(&h);
    assert!(h.orch.resume_paused_slot(key(SlotKind::Alias, 0).into()).await.is_ok());
}

#[tokio::test]
async fn snapshot_expired_restarts_the_walk() {
    let h = harness().await;
    let expired = || remote(codes::SNAPSHOT_EXPIRED, serde_json::Value::Null);
    set(&h, |w| w.script_snapshot.push_back(expired()));
    assert!(h.orch.check_name("ana").await.unwrap().available);
    set(&h, |w| w.script_snapshot.extend((0..5).map(|_| expired())));
    assert_eq!(h.orch.check_name("ana").await, Err(OrchError::MidnightUnavailable));
}

// --- Pacing -----------------------------------------------------------------------------------------------

/// A leaf pays for no address until the registry's checkpoint covers it: the mailbox stays reserved with
/// its name (`BonoNotReady`, nothing waited, nothing proved), the background retry reports no failure and asks to be
/// run again soon, and once the leaf's group of 16 is complete it registers the mailbox by itself.
#[tokio::test]
async fn a_leaf_pays_for_an_address_only_once_a_checkpoint_covers_it() {
    let mut cfg = config();
    cfg.pacing.checkpoint_leaves = 16;
    let h = harness_on(world(), cfg).await;
    free_bono(&h).await;
    h.env.slept.lock().unwrap().clear();
    assert_eq!(h.orch.create_mailbox("ana").await, Err(OrchError::BonoNotReady));
    assert!(h.env.slept.lock().unwrap().is_empty(), "nothing waited");
    let pending = h.orch.pending_slots().await.unwrap();
    assert_eq!(pending.len(), 1, "the mailbox stays reserved");
    assert_eq!((pending[0].name.as_deref(), pending[0].stopped), (Some("ana"), false));
    assert_eq!(h.store.get_slot(SlotKey { n: 0, kind: SlotKind::Mailbox, j: 0 }).unwrap().unwrap().attempts, 0);

    // 14 more leaves: 15 in all, the group is still open.
    set(&h, |w| (0..14u8).for_each(|i| w.issue(&hex::encode([0xe0 + i; 32]), crate::protocol::Plan::Free)));
    let report = h.orch.resume_background().await.unwrap();
    assert_eq!((report.addresses, report.failed.len()), (0, 0), "waiting is not a failure");
    assert!(report.needs_retry() && report.retry.due_in_s.is_some_and(|s| s <= 120), "looked at again soon");

    // The 16th closes the group: the checkpoint covers the leaf.
    set(&h, |w| w.issue(&"ee".repeat(32), crate::protocol::Plan::Free));
    let report = h.orch.resume_background().await.unwrap();
    assert_eq!((report.addresses, report.failed.len()), (1, 0));
    assert_eq!(h.store.list_addresses().unwrap()[0].name.as_deref(), Some("ana"));
}

/// Once covered, the leaf still waits a random moment of its own, drawn once and kept in the store (a
/// restart does not draw it again), and `later_issuances` adds leaves after it when set.
#[tokio::test]
async fn a_covered_leaf_waits_its_own_random_moment_drawn_once() {
    let mut cfg = config();
    cfg.pacing.first_use_delay = (Duration::from_secs(60), Duration::from_secs(600));
    let h = harness_on(world(), cfg).await;
    free_bono(&h).await;
    let now = h.env.now.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(h.orch.create_alias().await, Err(OrchError::BonoNotReady));
    let at = h.store.bono_usable_at(0, 0).unwrap().expect("drawn when first seen covered");
    assert!((now + 60..=now + 600).contains(&at), "within the window: {}", at - now);
    h.env.now.store(at - 1, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(h.orch.create_alias().await, Err(OrchError::BonoNotReady));
    assert_eq!(h.store.bono_usable_at(0, 0).unwrap(), Some(at), "never drawn again");
    h.env.now.store(at, std::sync::atomic::Ordering::SeqCst);
    assert!(h.orch.create_alias().await.is_ok());

    let mut cfg = config();
    cfg.pacing.later_issuances = 1;
    let h = harness_on(world(), cfg).await;
    free_bono(&h).await;
    assert_eq!(h.orch.create_alias().await, Err(OrchError::BonoNotReady), "insertions missing");
    set(&h, |w| w.issue(&"ee".repeat(32), crate::protocol::Plan::Free));
    assert!(h.orch.create_alias().await.is_ok());
}

/// The sidecar is the one that enforces the checkpoint: if the tree it read does not cover the leaf yet (an indexer
/// behind the one the core asked), the slot waits like before, and no attempt is counted.
#[tokio::test]
async fn a_checkpoint_the_sidecar_does_not_see_yet_is_a_wait_not_a_failure() {
    let h = harness().await;
    free_bono(&h).await;
    let pending = remote(codes::CALL_REJECTED, serde_json::json!({ "reason": "checkpoint-pending" }));
    set(&h, |w| w.script_prove.push_back(pending));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::BonoNotReady));
    assert_eq!(h.calls("relay"), 0);
    assert_eq!(h.orch.pending_slots().await.unwrap().len(), 1, "still reserved");
    assert!(h.orch.create_alias().await.is_ok(), "the same slot, later");
}

/// While the NIGHT Plus bono of the same `n` is still being issued (its leaf `requested`), the free bono's slots are
/// used at once: a leaf not yet included does not count in `spends`.
#[tokio::test]
async fn the_free_quota_is_used_while_the_paid_bono_is_being_issued() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.issue_delay = 1000);
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::StillPending));
    assert_eq!(h.store.get_bono(0, 1).unwrap().unwrap().status, BonoStatus::Requested);
    let slept = h.env.slept.lock().unwrap().len();
    assert!(h.orch.create_alias().await.is_ok());
    assert!(h.orch.create_mailbox("ana").await.is_ok());
    assert_eq!(h.env.slept.lock().unwrap().len(), slept, "nothing waited");
    assert_eq!(h.store.get_bono(0, 1).unwrap().unwrap().status, BonoStatus::Requested);
}

// --- Payment and reservation edge cases ---------------------------------------------------------------------

#[tokio::test]
async fn the_same_name_is_never_registered_twice() {
    let h = harness().await;
    h.orch.pay_fiat().await.unwrap();
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    assert_eq!(h.orch.create_mailbox("ana").await, Err(OrchError::RelayerRefused));
    h.orch.create_mailbox("ana").await.unwrap();
    assert!(slot(&h, SlotKind::Mailbox, 1).is_none(), "no other paid slot spent");
}

#[tokio::test]
async fn a_lost_card_reply_blocks_a_shielded_payment_of_the_same_leaf() {
    let h = harness().await;
    set(&h, |w| w.script_issue.push_back(Err(IssuerError::Unavailable)));
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::ServiceUnavailable));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    assert_eq!(h.calls("wallet.open"), 0, "the wallet is not even opened");
    // Retrying by card repeats that request.
    let paid = h.orch.pay_fiat().await.unwrap();
    assert_eq!(paid.plan, crate::protocol::Plan::Paid);
}

#[tokio::test]
async fn bono_operations_do_not_overlap() {
    let h = harness().await;
    let (a, b) = tokio::join!(h.orch.pay_shielded(PRICE), h.orch.pay_fiat());
    assert!(matches!((a, b), (Ok(_), Err(OrchError::Busy)) | (Err(OrchError::Busy), Ok(_))));
}

#[tokio::test]
async fn the_journal_is_restamped_before_every_buy_call() {
    let h = harness().await;
    set(&h, |w| w.script_buy.extend([RpcError::Timeout, RpcError::Timeout, RpcError::Timeout]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    assert_eq!(h.store.list_journal().unwrap()[0].started_at, h.env.now(), "time of the last call");
    assert!(h.env.now() > START as i64);
    assert!(!h.orch.wallet_busy(), "nothing is left in flight in the wallet");
    assert_eq!(h.calls("wallet.close"), 1, "closed with its last use");
}

#[tokio::test]
async fn shutdown_closes_an_idle_wallet() {
    let h = harness().await;
    assert!(!h.orch.wallet_busy());
    h.orch.shutdown().await;
    assert_eq!(h.calls("wallet.close"), 1);
}

#[tokio::test]
async fn forget_settles_a_leaf_already_in_the_tree() {
    let h = harness().await;
    set(&h, |w| w.issue_delay = 100);
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::StillPending));
    h.env.now.fetch_add(4000, std::sync::atomic::Ordering::SeqCst);
    let id = id_k(h.orch.bono_secret(0).expose(), 0);
    set(&h, |w| w.issue(&id, crate::protocol::Plan::Paid));
    h.orch.forget_pending_bono(0, 0).await.unwrap();
    assert_eq!(h.store.get_bono(0, 0).unwrap().unwrap().status, BonoStatus::Included, "it got in: not abandoned");
}

#[tokio::test]
async fn behind_while_polling_counts_and_a_find_success_does_not_reset_it() {
    let h = harness().await;
    set(&h, |w| w.script_find.extend([stale("behind", 1_000), stale("behind", 1_000)]));
    free_bono(&h).await;
    assert_eq!(h.store.get_chain_cursor().unwrap().behind_streak, 2);
    // Creating syncs again first (streak 0); the `behind` during the operation raises it to 1 and the included proof
    // brings it back to 0.
    set(&h, |w| w.script_prove.push_back(stale("behind", 1_000)));
    h.orch.create_alias().await.unwrap();
    assert_eq!(h.store.get_chain_cursor().unwrap().behind_streak, 0, "one of our own proofs included");
    set(&h, |w| w.script_find.push_back(stale("behind", 1_000)));
    let id = id_k(h.orch.bono_secret(1).expose(), 0);
    set(&h, |w| w.issue(&id, crate::protocol::Plan::Free));
    h.store.claim_bono_leaf(&requested(1, &id), "method/1/0", b"free").unwrap();
    h.orch.resume().await.unwrap();
    assert_eq!(h.store.get_chain_cursor().unwrap().behind_streak, 1);
    h.env.now.fetch_add(25 * 3600, std::sync::atomic::Ordering::SeqCst);
    // Not an address operation (those sync again on their own): only the 24 h rule can reset it here.
    let _ = h.orch.find_leaves(&["00".repeat(32)]).await;
    assert_eq!(h.store.get_chain_cursor().unwrap().behind_streak, 0, "24 h without behind");
}

fn requested(n: u32, id: &str) -> crate::store::BonoLeaf {
    crate::store::BonoLeaf {
        n,
        k: 0,
        plan: Plan::Free,
        id: bytes32(id).unwrap(),
        status: BonoStatus::Requested,
        position: None,
        requested_at: 0,
        valid_until: u32::MAX,
    }
}

#[tokio::test]
async fn a_failed_free_plan_can_be_asked_again() {
    let h = harness().await;
    set(&h, |w| w.issue_delay = 1);
    let mut failed = pending_reply(&id_k(h.orch.bono_secret(0).expose(), 0));
    failed.state = ports::IssueState::Failed;
    set(&h, |w| w.script_issue_status.push_back(Ok(failed)));
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::IssueFailed));
    set(&h, |w| w.issue_delay = 0);
    assert!(h.orch.request_free_plan().await.is_ok());
    assert_eq!(h.calls("issuer.request"), 2, "requested again");
}

#[tokio::test]
async fn abandoning_a_reserving_slot_needs_an_expired_ttl_and_nothing_on_chain() {
    let h = harness().await;
    free_bono(&h).await;
    set(&h, |w| w.script_submit.push_back(Err(RelayError::NotRelayable)));
    assert_eq!(h.orch.create_alias().await, Err(OrchError::RelayerRefused));
    let id = key(SlotKind::Alias, 0).into();
    assert_eq!(h.orch.abandon_slot(id).await, Err(OrchError::StillPending), "its proof could still get in");
    h.env.now.fetch_add(66 * 60, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(h.orch.stuck.lock().unwrap().len(), 1, "stopped by the rejection");
    h.orch.abandon_slot(id).await.unwrap();
    assert!(slot(&h, SlotKind::Alias, 0).is_none());
    assert!(h.orch.stuck.lock().unwrap().is_empty(), "abandoning it removes it from the stopped ones");
    assert_eq!(h.orch.abandon_slot(id).await, Err(OrchError::Internal), "no longer exists");
}

#[tokio::test]
async fn provide_name_on_registered_and_alias_slots() {
    let h = harness().await;
    set(&h, |w| w.auto_time = true);
    free_bono(&h).await;
    h.orch.create_mailbox("ana").await.unwrap();
    h.orch.create_alias().await.unwrap();
    let id = key(SlotKind::Mailbox, 0).into();
    assert_eq!(h.orch.provide_name(id, "Ana").await.unwrap().name.as_deref(), Some("ana"), "the same one: harmless");
    assert_eq!(h.orch.provide_name(id, "otro").await, Err(OrchError::WrongName));
    assert_eq!(h.orch.provide_name(key(SlotKind::Alias, 0).into(), "x").await, Err(OrchError::Internal));
}

#[tokio::test]
async fn a_waiting_address_operation_says_queued() {
    let mut h = harness().await;
    free_bono(&h).await;
    let (a, b) = tokio::join!(tracked(1, h.orch.create_alias()), tracked(2, h.orch.create_alias()));
    assert!(a.is_ok() && b.is_ok());
    let events: Vec<ProgressEvent> = h.progress_events();
    assert!(events.iter().any(|e| e.progress == Progress::Queued));
    assert!(events.iter().any(|e| e.op == 1) && events.iter().any(|e| e.op == 2));
}

#[test]
fn an_included_paid_leaf_spends_every_slot_of_its_bono() {
    use crate::store::BonoLeaf;
    let leaf = |k, plan| BonoLeaf {
        n: 0,
        k,
        plan,
        id: [0; 32],
        status: BonoStatus::Included,
        position: Some(k),
        requested_at: 0,
        valid_until: u32::MAX,
    };
    let bonos = [leaf(0, Plan::Free), leaf(1, Plan::Paid)];
    let spend = |bonos: &[BonoLeaf], j| addresses::spend_for(bonos, key(SlotKind::Alias, j));
    assert_eq!(spend(&bonos, 0).unwrap().plan, Plan::Paid, "within the free quota too");
    assert_eq!(spend(&bonos, 5).unwrap().plan, Plan::Paid);
    assert_eq!(spend(&bonos[..1], 0).unwrap().plan, Plan::Free);
    assert_eq!(spend(&bonos[..1], 5), Err(OrchError::NoFreeSlot));
    assert_eq!(spend(&[], 0), Err(OrchError::Internal));
}

// --- Abandoning requested leaves ----------------------------------------------------------------------------

#[tokio::test]
async fn forget_after_a_lost_issuer_reply_asks_the_issuer_first() {
    let h = harness().await;
    set(&h, |w| w.script_issue.push_back(Err(IssuerError::Unavailable)));
    assert_eq!(h.orch.pay_fiat().await, Err(OrchError::ServiceUnavailable));
    // The Issuer did register it (charged): its receipt is valid and within its deadline.
    let id = id_k(h.orch.bono_secret(0).expose(), 0);
    let charged = {
        let w = h.world.lock().unwrap();
        // A request from before Night Plus dropped the period: its `monthly` receipt is still valid.
        FakeIssuer::reply(&w, &id, crate::protocol::Plan::Paid, "monthly", ports::IssueState::Pending)
    };
    set(&h, |w| w.script_issue_status.push_back(Ok(charged)));
    assert_eq!(h.orch.forget_pending_bono(0, 0).await, Err(OrchError::StillPending));
    assert!(h.store.get_meta("receipt/0/0").unwrap().is_some_and(|r| !r.is_empty()), "the receipt is stored");
    // No answer from the Issuer: not allowed either.
    let h2 = harness().await;
    set(&h2, |w| {
        w.script_issue.push_back(Err(IssuerError::Unavailable));
        w.script_issue_status.push_back(Err(IssuerError::Unavailable));
    });
    assert_eq!(h2.orch.pay_fiat().await, Err(OrchError::ServiceUnavailable));
    assert_eq!(h2.orch.forget_pending_bono(0, 0).await, Err(OrchError::StillPending));
    // The Issuer does not know it (404): it can be abandoned.
    h2.orch.forget_pending_bono(0, 0).await.unwrap();
    assert!(h2.store.get_bono(0, 0).unwrap().is_none());
}

#[tokio::test]
async fn a_closed_channel_does_not_leave_a_buy_in_flight() {
    let h = harness().await;
    set(&h, |w| w.script_buy.extend([RpcError::Closed, RpcError::Closed, RpcError::Closed]));
    assert_eq!(h.orch.pay_shielded(PRICE).await, Err(OrchError::StillPending));
    assert!(!h.orch.wallet_busy());
    assert_eq!(h.calls("wallet.close"), 1);
}

// --- Send stamps ---

const DAY: u32 = 20_833;

fn stamps_made(h: &Harness) -> Vec<(u32, u32, u32)> {
    h.world.lock().unwrap().stamps.clone()
}

/// The registry read again (`stamp.checkpoint`) into `reserve`, as the app's calendar does.
async fn read_into(h: &Harness, reserve: &crate::stamp::StampReserve) {
    reserve.set_checkpoint(h.orch.read_checkpoint().await.expect("checkpoint"));
}

async fn fresh_reserve(h: &Harness) -> crate::stamp::StampReserve {
    let reserve = crate::stamp::StampReserve::default();
    read_into(h, &reserve).await;
    reserve
}

#[tokio::test]
async fn stamps_take_the_bonos_next_number_never_handed_to_the_server_with_its_best_leaf() {
    let mut h = harness().await;
    let reserve = crate::stamp::StampReserve::default();
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::NoCheckpoint, "the registry was not read yet");
    read_into(&h, &reserve).await;
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::NoBono);
    assert_eq!(h.calls("stamp.prove"), 0);
    free_bono(&h).await;
    read_into(&h, &reserve).await;
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made);
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made);
    assert_eq!(stamps_made(&h), [(0, DAY, 0), (0, DAY, 1)], "the free leaf, numbers 0 and 1");
    // Both go out with deliveries.
    reserve.set_server_time(u64::from(DAY) * crate::stamp::DAY_S + 60);
    for _ in 0..2 {
        let stamp = reserve.take().unwrap();
        h.store.stamp_spent(stamp.bono(), stamp.day(), stamp.index()).unwrap();
    }
    // The paid leaf of the same bono has the larger quota: it proves from now on. The numbers go on: they are the
    // bono's, whichever leaf proves (the nullifier comes from the bono's secret, the day and the number).
    h.orch.pay_fiat().await.unwrap();
    read_into(&h, &reserve).await;
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made);
    assert_eq!(stamps_made(&h)[2], (1, DAY, 2));
    // After a restart (a fresh reserve) the numbers already handed to the server are skipped, not the others.
    h.store.stamp_spent(0, DAY, 6).unwrap();
    let fresh = fresh_reserve(&h).await;
    assert_eq!(h.orch.make_stamp(DAY, &fresh).await, StampMade::Made);
    assert_eq!(stamps_made(&h)[3], (1, DAY, 7));
    // Each stamp is proved for an envelope key of its own and for the mail domain.
    let bindings = h.world.lock().unwrap().stamp_bindings.clone();
    let keys: std::collections::BTreeSet<&str> = bindings.iter().map(|(eph, _)| eph.as_str()).collect();
    assert_eq!(keys.len(), 4);
    assert!(bindings.iter().all(|(eph, domain)| eph.len() == 64 && domain == "nightmail.local"));
    let taken = fresh.take();
    assert!(taken.is_none(), "no server time in this reserve: nothing to take, but the stamp is there");
    assert_eq!(fresh.missing(DAY), crate::stamp::RESERVE - 1);
    h.progress();
    let other = fresh_reserve(&h).await;
    h.orch.make_stamp(DAY + 1, &other).await;
    assert!(h.progress().is_empty(), "nothing reaches the UI");
}

#[tokio::test]
async fn only_the_checkpoint_read_reaches_the_registry_and_it_uses_the_ratchet() {
    let h = harness().await;
    free_bono(&h).await;
    let finds = h.calls("contract.findBonos");
    let snapshots = h.calls("contract.snapshot");
    let reserve = fresh_reserve(&h).await;
    assert_eq!(h.calls("stamp.checkpoint"), 1);
    assert_eq!(h.world.lock().unwrap().min_leaf_seen.last(), Some(&Some(1)), "with the ratchet");
    for _ in 0..3 {
        assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made);
    }
    assert_eq!(h.calls("stamp.checkpoint"), 1, "making stamps reads nothing");
    assert_eq!((h.calls("contract.findBonos"), h.calls("contract.snapshot")), (finds, snapshots));
    // A read that fails is not retried here: the calendar reads again at its next moment.
    set(&h, |w| w.script_checkpoint.push_back(unavailable()));
    assert_eq!(h.orch.read_checkpoint().await, None);
    assert_eq!(h.calls("stamp.checkpoint"), 2);
}

#[tokio::test]
async fn no_stamp_with_the_quota_spent_a_group_not_complete_or_the_prover_down() {
    let h = harness().await;
    free_bono(&h).await;
    let reserve = fresh_reserve(&h).await;
    h.store.stamp_spent(0, DAY, 49).unwrap();
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Spent);
    assert_eq!(h.calls("stamp.prove"), 0, "known spent: the sidecar is not asked");
    assert_eq!(h.orch.make_stamp(DAY + 1, &reserve).await, StampMade::Made, "a new day, a new quota");
    // The paid plan's quota is 500 a day, counted from what the bono already sent.
    h.orch.pay_fiat().await.unwrap();
    read_into(&h, &reserve).await;
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made);
    assert_eq!(stamps_made(&h).last(), Some(&(1, DAY, 50)));
    h.store.stamp_spent(0, DAY, 499).unwrap();
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Spent);
    assert_eq!(crate::orchestrator::stamps::send_limit(Plan::Paid), 500);
    // The checkpoint covers the free leaf only: the bono proves with it, and has its quota, until the paid one is in.
    set(&h, |w| w.stamp_checkpoint = Some(1));
    read_into(&h, &reserve).await;
    let proved = h.calls("stamp.prove");
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Spent, "50 a day, and the bono sent more");
    assert_eq!(h.orch.make_stamp(DAY + 2, &reserve).await, StampMade::Made);
    assert_eq!(stamps_made(&h).last(), Some(&(0, DAY + 2, 0)), "with the free leaf");
    // It covers no leaf of ours: nothing can be proved yet, and the sidecar is not asked.
    set(&h, |w| w.stamp_checkpoint = Some(0));
    read_into(&h, &reserve).await;
    assert_eq!(h.orch.make_stamp(DAY + 2, &reserve).await, StampMade::Pending);
    assert_eq!(h.calls("stamp.prove"), proved + 1);
    set(&h, |w| {
        w.stamp_checkpoint = None;
        w.script_stamp.push_back(unavailable());
    });
    read_into(&h, &reserve).await;
    assert_eq!(h.orch.make_stamp(DAY + 2, &reserve).await, StampMade::Unavailable, "no retries here");
    assert_eq!(h.calls("stamp.prove"), proved + 2);
    // Never while an address operation holds the turn.
    let _turn = h.orch.ops.lock().await;
    assert_eq!(h.orch.make_stamp(DAY + 2, &reserve).await, StampMade::Busy);
    assert_eq!(h.calls("stamp.prove"), proved + 2);
}

#[tokio::test]
async fn a_stamp_proved_for_another_checkpoint_is_not_kept_and_its_number_is_made_again() {
    let h = harness().await;
    free_bono(&h).await;
    let reserve = fresh_reserve(&h).await;
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made);
    // The registry moves and is read again, but the reserve has not been told yet (the two loops crossing).
    h.orch.pay_fiat().await.unwrap();
    let newer = h.orch.read_checkpoint().await.unwrap();
    assert_ne!(Some(&newer), reserve.checkpoint().as_ref());
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Busy, "proved for the newer one: not kept");
    assert_eq!(reserve.missing(DAY), crate::stamp::RESERVE - 1);
    // Told: the stamp of the old checkpoint goes too, and both numbers are made again, the lowest first.
    reserve.set_checkpoint(newer);
    assert_eq!(reserve.missing(DAY), crate::stamp::RESERVE);
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made);
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made);
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made);
    let numbers: Vec<u32> = stamps_made(&h).iter().map(|&(_, _, index)| index).collect();
    assert_eq!(numbers, [0, 1, 0, 1, 2]);
    // The sidecar lost what it had read (it restarted): nothing is made until the registry is read again.
    set(&h, |w| w.checkpoint = None);
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::NoCheckpoint);
    assert_eq!(reserve.checkpoint(), None);
    assert_eq!(reserve.missing(DAY), crate::stamp::RESERVE, "and the stamps proved for it are dropped");
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::NoCheckpoint);
}

#[tokio::test]
async fn an_expired_bono_gives_no_stamp_until_it_is_renewed_with_its_next_leaf() {
    let h = harness().await;
    let first = free_bono(&h).await;
    assert_eq!(h.store.get_bono(0, 0).unwrap().unwrap().valid_until, 1, "issued in period 0: good until period 1");
    set(&h, |w| w.period = 1);
    let reserve = fresh_reserve(&h).await;
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made, "still good in its last period");
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::AlreadyHasPlan));
    // The operator advances the period: the leaf is no longer good.
    set(&h, |w| w.period = 2);
    read_into(&h, &reserve).await;
    assert_eq!(reserve.missing(DAY), crate::stamp::RESERVE, "a stamp of the period before is dropped");
    let proved = h.calls("stamp.prove");
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::NoBono);
    assert_eq!(h.calls("stamp.prove"), proved, "known expired: the sidecar is not asked");
    // Asking for the free plan again renews it: the same bono, its next leaf, good until the period after this one.
    let renewed = h.orch.request_free_plan().await.unwrap();
    assert_eq!((first.n, first.k, renewed.n, renewed.k), (0, 0, 0, 1));
    assert_eq!(h.store.get_bono(0, 1).unwrap().unwrap().valid_until, 3);
    assert_eq!(h.orch.request_free_plan().await, Err(OrchError::AlreadyHasPlan));
    read_into(&h, &reserve).await;
    assert_eq!(h.orch.make_stamp(DAY, &reserve).await, StampMade::Made);
    assert_eq!(stamps_made(&h).last(), Some(&(1, DAY, 0)), "the new leaf, the bono's dropped number first");
    // Addresses do not expire with the leaf: the bono's slots are still spent with a leaf of it.
    h.orch.create_alias().await.unwrap();
}

#[tokio::test]
async fn a_leaf_is_found_whatever_period_it_was_issued_in() {
    let h = harness().await;
    assert_eq!(h.orch.last_period(), 0);
    let id = id_k(h.orch.bono_secret(0).expose(), 0);
    set(&h, |w| {
        w.period = 5;
        w.issue(&id, crate::protocol::Plan::Free);
    });
    let wanted = [(id.clone(), Plan::Free), (id.clone(), Plan::Paid)];
    // The period was never read: the first look misses the leaf, learns the period and looks once more.
    assert_eq!(h.orch.find_bono_leaves(&wanted).await.unwrap(), (1, vec![Some((0, 6)), None]));
    assert_eq!((h.calls("contract.findBonos"), h.orch.last_period()), (2, 5));
    assert_eq!(h.orch.find_bono_leaves(&wanted[..1]).await.unwrap().1, [Some((0, 6))]);
    assert_eq!(h.calls("contract.findBonos"), 3, "known period: one look");
    // The period advanced by one since: still one look.
    let later = id_k(h.orch.bono_secret(0).expose(), 1);
    set(&h, |w| {
        w.period = 6;
        w.issue(&later, crate::protocol::Plan::Paid);
    });
    assert_eq!(h.orch.find_bono_leaves(&[(later, Plan::Paid)]).await.unwrap(), (2, vec![Some((1, 7))]));
    assert_eq!(h.calls("contract.findBonos"), 4);
    // An indexer that answers with an absurd period is not followed into an endless search.
    set(&h, |w| w.period = chain::MAX_PERIOD + 1);
    assert_eq!(h.orch.find_bono_leaves(&wanted).await, Err(OrchError::MidnightUnavailable));
    assert_eq!(h.orch.last_period(), 6);
}
