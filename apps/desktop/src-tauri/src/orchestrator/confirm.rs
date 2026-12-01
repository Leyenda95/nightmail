//! Confirming addresses the relayer reported as included before their block was final.
//!
//! The operator's payer may answer a relay as soon as the transaction is in a block (`NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER`,
//! on by default), ~13 s before finality. The app then shows the address as created right away (`finish`), and marks it
//! as waiting to be seen in the finalized state, which is what the indexer serves. "In a block" is almost always
//! "applied", but not always: a block can be dropped before finality, and the transaction may then never land. So,
//! in the background (the session's confirm loop, which also runs after a restart since the mark is in the store):
//! - the indexer shows our nullifier holding this address with our keys: confirmed, and nothing visible changes;
//! - it shows our nullifier holding an address with other keys (someone else spent our slot): the address is lost and
//!   the slot burned, as `adopt` does;
//! - it shows neither, and its own block time is already [`CONFIRM_GRACE_S`] past the moment of the answer: the
//!   transaction did not land. The address is lost: its row goes, the user is told, and the slot goes back to
//!   `reserving` with its attempts. Registration spends the nullifier and inserts the address in the same guaranteed
//!   transaction, so the nullifier is not spent either, and nothing was double spent or lost. From there the usual
//!   flow takes over: it waits for the indexer to catch up with the node, adopts the address if that transaction did
//!   land after all (its TTL may still let it), and otherwise proves again (the same address: the same keys and
//!   nullifier). Only one of the two can land, since both spend the same nullifier;
//! - anything else (a spent nullifier with no address, our keys under another `addrKey`, or an error while looking at
//!   that one address): the indexer contradicts the contract or something failed, so nothing is changed for it and it
//!   is looked at again much later ([`CONFIRM_UNCLEAR_S`]). The other addresses of the pass go on.
//!
//! An address the user abandoned meanwhile is never undone: if it did not land, only its waiting mark goes (the store
//! decides, `lose_unconfirmed_address`).
//!
//! The deadline is measured on the chain's clock (the indexer's block time), never only on this computer's, so a slow
//! or stopped indexer delays the decision instead of faking a loss.

use super::chain::ChainView;
use super::ports::{Chain, Issuer, Relayer};
use super::{OrchEvent, Orchestrator, Result};
use crate::store::{Address, SlotKey};

/// Chain time after the answer (Unix seconds) before an address the finalized state does not show is given up.
/// Finality takes ~13-20 s and the indexer follows it closely, so this leaves a wide margin.
pub(crate) const CONFIRM_GRACE_S: i64 = 120;
/// How soon to look again when the deadline is close, and at most how long to wait between looks for an address that
/// is simply not there yet (an indexer that does not move).
pub(crate) const CONFIRM_RECHECK_MIN_S: u64 = 10;
pub(crate) const CONFIRM_RECHECK_MAX_S: u64 = 300;
/// Look again after this long at a state the contract would not allow (or an error on that address): it will not
/// clear up in seconds, and each look reads the whole registry.
pub(crate) const CONFIRM_UNCLEAR_S: u64 = 15 * 60;
/// Look again after this long if an address operation was running (it holds the lock).
pub(crate) const CONFIRM_BUSY_S: u64 = 30;

/// What a confirmation pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ConfirmReport {
    /// Addresses given up: removed, with their notice, and their slot back to `reserving` (or `burned`).
    pub lost: u32,
    /// Seconds until the next useful look, or `None` if nothing is waiting any more.
    pub next_check_s: Option<u64>,
}

impl ConfirmReport {
    fn wait(&mut self, seconds: u64) {
        self.next_check_s = Some(self.next_check_s.map_or(seconds, |s| s.min(seconds)));
    }
}

/// What the finalized state says about one waiting address.
enum Seen {
    /// Our nullifier holds this address with our keys.
    Ours,
    /// Our nullifier holds an address with other keys.
    Foreign,
    /// Neither our nullifier nor the address.
    Absent,
    /// Something the contract would not allow: look again later, change nothing.
    Unclear,
}

impl<C: Chain, I: Issuer, R: Relayer> Orchestrator<C, I, R> {
    /// The start of the wait for an address just reported as included (Unix seconds), on the chain's clock: the node's
    /// latest block time if it is believable against the indexer's (`node_head`: not behind it, at most 45 s ahead),
    /// otherwise the indexer's (a little behind the real block, which only makes the wait a little shorter than
    /// [`CONFIRM_GRACE_S`]). Without the indexer the node cannot be checked: the later of its time and this computer's
    /// clock (starting later only delays the decision). This computer's clock alone only if neither answers.
    pub(crate) async fn inclusion_time(&self) -> i64 {
        let seconds = |ms: u64| i64::try_from(ms / 1000).unwrap_or(i64::MAX);
        match self.head().await {
            Ok(head) => {
                let mut indexer_ms = head.block_timestamp;
                let node = self.node_head(&mut indexer_ms).await;
                seconds(node.unwrap_or(indexer_ms))
            }
            Err(_) => {
                let node = self.d.chain.head().await.ok().map(|h| seconds(h.timestamp));
                node.map_or(self.now(), |node| node.max(self.now()))
            }
        }
    }

    /// One pass over the addresses waiting to be seen in the finalized state (see the top of this file). Does not
    /// queue behind an address operation: if one is running it looks again later. A state read that fails is the
    /// caller's to retry.
    ///
    /// It holds the address lock for the whole pass, the registry read included (a second or two): a user operation
    /// arriving meanwhile shows "queued" for that long. That keeps a pass from undoing a slot while a `drive` or a
    /// `recover` is deciding about the same one.
    pub async fn confirm_addresses(&self) -> Result<ConfirmReport> {
        let Ok(_guard) = self.ops.try_lock() else {
            return Ok(ConfirmReport { next_check_s: Some(CONFIRM_BUSY_S), ..ConfirmReport::default() });
        };
        let waiting = self.db(|s| s.unconfirmed_addresses()).await?;
        if waiting.is_empty() {
            return Ok(ConfirmReport::default());
        }
        let view = self.chain_view().await?;
        let seen_at = i64::try_from(view.block_timestamp / 1000).unwrap_or(i64::MAX);
        let mut report = ConfirmReport::default();
        for (address, since) in waiting {
            // An error on one address (a hash, the store) leaves it for later, as an unclear state: the rest go on.
            if self.check_one(&view, &address, since, seen_at, &mut report).await.is_err() {
                report.wait(CONFIRM_UNCLEAR_S);
            }
        }
        if report.lost > 0
            && let Some(tx) = &self.d.events
        {
            // A slot is back among the unfinished ones.
            let _ = tx.send(OrchEvent::PendingChanged);
        }
        Ok(report)
    }

    async fn check_one(
        &self,
        view: &ChainView,
        address: &Address,
        since: i64,
        seen_at: i64,
        report: &mut ConfirmReport,
    ) -> Result<()> {
        let deadline = since.saturating_add(CONFIRM_GRACE_S);
        let addr_key = address.addr_key;
        match self.seen(view, address).await? {
            Seen::Ours => self.db(move |s| s.confirm_address(&addr_key)).await.map(drop),
            Seen::Foreign => self.lose(report, addr_key, true).await,
            Seen::Absent if seen_at >= deadline => self.lose(report, addr_key, false).await,
            Seen::Absent => {
                let left = u64::try_from(deadline - seen_at).unwrap_or(CONFIRM_RECHECK_MAX_S);
                report.wait(left.clamp(CONFIRM_RECHECK_MIN_S, CONFIRM_RECHECK_MAX_S));
                Ok(())
            }
            Seen::Unclear => {
                report.wait(CONFIRM_UNCLEAR_S);
                Ok(())
            }
        }
    }

    async fn seen(&self, view: &ChainView, address: &Address) -> Result<Seen> {
        let key = SlotKey { n: address.n, kind: address.kind, j: address.j };
        let Some(slot) = self.db(move |s| s.get_slot(key)).await? else { return Ok(Seen::Unclear) };
        let nul = hex::encode(slot.slot_nul);
        Ok(match view.address_by_nul(&nul) {
            Some(entry) if !self.keys_match(key, entry).await? => Seen::Foreign,
            Some(entry) if entry.addr_key == hex::encode(address.addr_key) => Seen::Ours,
            Some(_) => Seen::Unclear,
            None if view.nullifiers.contains(&nul) => Seen::Unclear,
            None => Seen::Absent,
        })
    }

    async fn lose(&self, report: &mut ConfirmReport, addr_key: [u8; 32], burn: bool) -> Result<()> {
        let now = self.now();
        if self.db(move |s| s.lose_unconfirmed_address(&addr_key, burn, now)).await? {
            report.lost += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::super::fakes::*;
    use super::super::{Deps, OrchError, Orchestrator};
    use super::*;
    use crate::store::{SlotKind, SlotStatus};

    const S: i64 = START as i64;

    /// A free bono, with the node and the indexer at `START` (the chain's clock, on which the wait is measured).
    async fn ready() -> Harness {
        let h = harness().await;
        set(&h, |w| w.block_time_ms = START * 1000);
        h.orch.request_free_plan().await.unwrap();
        h
    }

    fn set(h: &Harness, f: impl FnOnce(&mut World)) {
        f(&mut h.world.lock().unwrap());
    }

    /// The indexer's (and the node's) block time, in Unix seconds.
    fn indexer_at(h: &Harness, seconds: i64) {
        set(h, |w| w.block_time_ms = u64::try_from(seconds).unwrap() * 1000);
    }

    /// The block holding the address is dropped before finality: neither the address nor its nullifier stay.
    fn drop_block(h: &Harness, addr_key: &str) {
        set(h, |w| {
            let at = w.addresses.iter().position(|a| a.addr_key == addr_key).unwrap();
            let entry = w.addresses.remove(at);
            w.nullifiers.remove(&entry.slot_nul);
        });
    }

    fn waiting(h: &Harness) -> Vec<i64> {
        h.store.unconfirmed_addresses().unwrap().into_iter().map(|(_, since)| since).collect()
    }

    fn slot_status(h: &Harness, kind: SlotKind) -> SlotStatus {
        h.store.get_slot(SlotKey { n: 0, kind, j: 0 }).unwrap().unwrap().status
    }

    fn report(lost: u32, next_check_s: Option<u64>) -> ConfirmReport {
        ConfirmReport { lost, next_check_s }
    }

    #[tokio::test]
    async fn an_address_the_finalized_state_shows_is_confirmed_and_nothing_else_changes() {
        let h = ready().await;
        let alias = h.orch.create_alias().await.unwrap();
        assert_eq!(waiting(&h), [S], "shown as created, and waiting from the answer");
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), report(0, None));
        assert!(waiting(&h).is_empty(), "confirmed");
        let listed = h.store.list_addresses().unwrap();
        assert_eq!(listed.iter().map(|a| a.display.clone()).collect::<Vec<_>>(), [alias.display]);
        assert!(h.store.lost_addresses().unwrap().is_empty());
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), ConfirmReport::default(), "nothing waits");
    }

    #[tokio::test]
    async fn an_address_not_seen_yet_waits_on_the_chain_clock_not_on_this_computer() {
        let h = ready().await;
        let mailbox = h.orch.create_mailbox("ana").await.unwrap();
        drop_block(&h, &mailbox.addr_key);
        // The indexer is behind: whatever this computer's clock says, it is not given up yet.
        h.env.now.fetch_add(3600, Ordering::SeqCst);
        indexer_at(&h, S + CONFIRM_GRACE_S - 30);
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), report(0, Some(30)));
        indexer_at(&h, S + CONFIRM_GRACE_S - 2);
        assert_eq!(h.orch.confirm_addresses().await.unwrap().next_check_s, Some(CONFIRM_RECHECK_MIN_S));
        assert_eq!(h.store.list_addresses().unwrap().len(), 1, "still shown");
        assert_eq!(slot_status(&h, SlotKind::Mailbox), SlotStatus::Used);
    }

    #[tokio::test]
    async fn a_mailbox_that_never_landed_is_lost_its_slot_restored_and_created_again() {
        let mut h = ready().await;
        let mailbox = h.orch.create_mailbox("ana").await.unwrap();
        drop_block(&h, &mailbox.addr_key);
        indexer_at(&h, S + CONFIRM_GRACE_S);
        let _ = h.progress();
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), report(1, None));
        assert!(h.store.list_addresses().unwrap().is_empty(), "no longer shown");
        let lost = h.store.lost_addresses().unwrap();
        assert_eq!(
            (lost.len(), lost[0].display.as_str(), lost[0].kind, lost[0].retrying),
            (1, "ana@nightmail.local", SlotKind::Mailbox, true)
        );
        let slot = h.store.get_slot(SlotKey { n: 0, kind: SlotKind::Mailbox, j: 0 }).unwrap().unwrap();
        assert_eq!((slot.status, slot.pending_name.as_deref(), slot.attempts), (SlotStatus::Reserving, Some("ana"), 1));
        assert!(std::iter::from_fn(|| h.events.try_recv().ok()).any(|e| matches!(e, OrchEvent::PendingChanged)));
        // The usual retry proves it again: the same address, now really on the chain.
        let resumed = h.orch.resume_background().await.unwrap();
        assert_eq!((resumed.addresses, resumed.failed.len()), (1, 0));
        assert_eq!(h.calls("contract.proveCall"), 2);
        let again = h.store.list_addresses().unwrap();
        assert_eq!(hex::encode(again[0].addr_key), mailbox.addr_key);
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), report(0, None));
        assert!(waiting(&h).is_empty());
    }

    #[tokio::test]
    async fn a_lost_alias_whose_first_transaction_lands_later_is_adopted_not_proved_again() {
        let h = ready().await;
        let alias = h.orch.create_alias().await.unwrap();
        let entry = {
            let w = h.world.lock().unwrap();
            w.addresses.iter().find(|a| a.addr_key == alias.addr_key).cloned().unwrap()
        };
        drop_block(&h, &alias.addr_key);
        indexer_at(&h, S + CONFIRM_GRACE_S);
        assert_eq!(h.orch.confirm_addresses().await.unwrap().lost, 1);
        assert_eq!(slot_status(&h, SlotKind::Alias), SlotStatus::Reserving);
        // Within its TTL the first transaction lands after all: the retry sees it and adopts it.
        set(&h, |w| {
            w.nullifiers.insert(entry.slot_nul.clone());
            w.addresses.push(entry);
        });
        assert_eq!(h.orch.resume_background().await.unwrap().addresses, 1);
        assert_eq!(h.calls("contract.proveCall"), 1, "nothing proved again");
        assert_eq!(slot_status(&h, SlotKind::Alias), SlotStatus::Used);
        assert!(waiting(&h).is_empty(), "read from the chain: confirmed");
    }

    #[tokio::test]
    async fn an_abandoned_address_that_never_landed_is_not_undone() {
        let h = ready().await;
        let alias = h.orch.create_alias().await.unwrap();
        let key = super::super::bytes32(&alias.addr_key).unwrap();
        h.store.abandon_address(&key, S + 1).unwrap();
        drop_block(&h, &alias.addr_key);
        indexer_at(&h, S + CONFIRM_GRACE_S);
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), report(0, None), "no notice, nothing left waiting");
        assert!(waiting(&h).is_empty());
        assert_eq!(h.store.list_abandoned_addresses().unwrap().len(), 1, "still there, abandoned");
        assert_eq!(slot_status(&h, SlotKind::Alias), SlotStatus::Used, "not created again");
        assert!(h.store.lost_addresses().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_spent_nullifier_without_the_address_changes_nothing() {
        let h = ready().await;
        let alias = h.orch.create_alias().await.unwrap();
        set(&h, |w| w.addresses.retain(|a| a.addr_key != alias.addr_key));
        indexer_at(&h, S + 10 * CONFIRM_GRACE_S);
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), report(0, Some(CONFIRM_UNCLEAR_S)));
        assert_eq!(h.store.list_addresses().unwrap().len(), 1);
        assert_eq!(slot_status(&h, SlotKind::Alias), SlotStatus::Used);
    }

    #[tokio::test]
    async fn our_keys_under_another_addr_key_change_nothing() {
        let h = ready().await;
        let mailbox = h.orch.create_mailbox("ana").await.unwrap();
        set(&h, |w| {
            let entry = w.addresses.iter_mut().find(|a| a.addr_key == mailbox.addr_key).unwrap();
            entry.addr_key = "ab".repeat(32);
        });
        indexer_at(&h, S + 10 * CONFIRM_GRACE_S);
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), report(0, Some(CONFIRM_UNCLEAR_S)));
        assert_eq!(waiting(&h).len(), 1, "still waiting");
        assert_eq!(slot_status(&h, SlotKind::Mailbox), SlotStatus::Used);
        assert!(h.store.lost_addresses().unwrap().is_empty());
    }

    #[tokio::test]
    async fn our_nullifier_holding_foreign_keys_burns_the_slot_and_says_it_is_not_retried() {
        let h = ready().await;
        let alias = h.orch.create_alias().await.unwrap();
        set(&h, |w| {
            let entry = w.addresses.iter_mut().find(|a| a.addr_key == alias.addr_key).unwrap();
            entry.enc_pk = "11".repeat(32);
        });
        assert_eq!(h.orch.confirm_addresses().await.unwrap().lost, 1);
        assert_eq!(slot_status(&h, SlotKind::Alias), SlotStatus::Burned);
        let lost = h.store.lost_addresses().unwrap();
        assert_eq!((lost[0].kind, lost[0].retrying), (SlotKind::Alias, false));
    }

    #[tokio::test]
    async fn an_error_on_one_address_does_not_stop_the_others() {
        let h = ready().await;
        h.orch.create_alias().await.unwrap();
        let mailbox = h.orch.create_mailbox("ana").await.unwrap();
        drop_block(&h, &mailbox.addr_key);
        indexer_at(&h, S + CONFIRM_GRACE_S);
        // Checking the alias's keys needs a hash: it fails, so the alias waits as unclear.
        set(&h, |w| w.script_hashes.push_back(remote(crate::protocol::codes::CONTRACT_MISMATCH, serde_json::json!({}))));
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), report(1, Some(CONFIRM_UNCLEAR_S)));
        let left = h.store.unconfirmed_addresses().unwrap();
        assert_eq!((left.len(), left[0].0.kind), (1, SlotKind::Alias), "the alias still waits");
        assert_eq!(h.store.lost_addresses().unwrap()[0].display, "ana@nightmail.local", "the mailbox went on");
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), report(0, None), "next time the alias is confirmed");
    }

    #[tokio::test]
    async fn the_wait_survives_a_restart() {
        let h = ready().await;
        h.orch.create_mailbox("ana").await.unwrap();
        // The app closes before any check; a new orchestrator on the same store picks the address up.
        let deps = Deps {
            chain: FakeChain(h.world.clone()),
            issuer: FakeIssuer(h.world.clone()),
            relayer: FakeRelayer(h.world.clone()),
            env: h.env.clone(),
            store: h.store.clone(),
            keys: keys(),
            config: config(),
            events: None,
        };
        let restarted = Orchestrator::start(deps).await.unwrap();
        assert_eq!(waiting(&h).len(), 1);
        assert_eq!(restarted.confirm_addresses().await.unwrap(), report(0, None));
        assert!(waiting(&h).is_empty());
    }

    #[tokio::test]
    async fn an_address_operation_running_postpones_the_check() {
        let h = ready().await;
        h.orch.create_alias().await.unwrap();
        let guard = h.orch.ops.lock().await;
        assert_eq!(h.orch.confirm_addresses().await.unwrap(), report(0, Some(CONFIRM_BUSY_S)));
        assert_eq!(waiting(&h).len(), 1);
        drop(guard);
        h.orch.confirm_addresses().await.unwrap();
        assert!(waiting(&h).is_empty());
    }

    #[tokio::test]
    async fn a_state_read_that_fails_is_an_error_and_changes_nothing() {
        let h = ready().await;
        h.orch.create_alias().await.unwrap();
        set(&h, |w| {
            for _ in 0..20 {
                w.script_snapshot.push_back(remote(crate::protocol::codes::CONTRACT_NOT_FOUND, serde_json::json!({})));
            }
        });
        assert_eq!(h.orch.confirm_addresses().await, Err(OrchError::MidnightUnavailable));
        assert_eq!(waiting(&h).len(), 1);
    }

    fn indexer_down(h: &Harness) {
        set(h, |w| {
            for _ in 0..20 {
                w.script_snapshot.push_back(remote(crate::protocol::codes::CONTRACT_NOT_FOUND, serde_json::json!({})));
            }
        });
    }

    #[tokio::test]
    async fn the_wait_starts_on_a_believable_node_then_the_indexer_then_this_clock() {
        let h = harness().await;
        set(&h, |w| {
            w.block_time_ms = (START - 20) * 1000;
            w.script_head.push_back(Ok((START - 7) * 1000));
        });
        assert_eq!(h.orch.inclusion_time().await, S - 7, "the node, a little ahead of the indexer: its time");
        set(&h, |w| w.script_head.push_back(Ok((START - 30) * 1000)));
        assert_eq!(h.orch.inclusion_time().await, S - 20, "a node behind the indexer is not believed (no early start)");
        set(&h, |w| w.script_head.push_back(Ok((START + 100) * 1000)));
        assert_eq!(h.orch.inclusion_time().await, S - 20, "nor one too far ahead of it");
        set(&h, |w| w.head_down_after = Some(0));
        assert_eq!(h.orch.inclusion_time().await, S - 20, "no node: the indexer's");
        indexer_down(&h);
        assert_eq!(h.orch.inclusion_time().await, S, "neither: this clock");
    }

    #[tokio::test]
    async fn without_the_indexer_a_node_behind_this_clock_does_not_start_the_wait_early() {
        let h = harness().await;
        indexer_down(&h);
        set(&h, |w| w.script_head.push_back(Ok((START - 60) * 1000)));
        assert_eq!(h.orch.inclusion_time().await, S);
        set(&h, |w| w.script_head.push_back(Ok((START + 9) * 1000)));
        assert_eq!(h.orch.inclusion_time().await, S + 9, "ahead: later, which only delays the decision");
    }
}
