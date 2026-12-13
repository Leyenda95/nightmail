//! The confirm loop: addresses the relayer reported as included before their block was final are checked in the
//! background until the finalized state shows them (`orchestrator/confirm.rs`). Nothing is shown while it runs. If one
//! never lands, it is removed, the user gets a notice (`lost_addresses`) and the automatic retry creates it again.
//!
//! The waiting mark is in the store, so after a restart the loop starts again at unlock.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{AppError, AppEvent, CoreError, LostAddressView, MAX_BULK_IDS, RESUME_SECOND, Result, Session};
use crate::orchestrator::ConfirmReport;

/// First look after an address is created: finality and the indexer take ~15-20 s.
const CONFIRM_FIRST_S: u64 = 30;
/// Waits after a pass that could not read the chain (Midnight down): doubling from the first, up to the last.
const CONFIRM_RETRY_S: (u64, u64) = (60, 300);

/// Marks the loop as alive while it exists, and clears the mark when it ends (also if aborted on lock).
struct Confirming {
    session: Arc<Session>,
    armed: bool,
}

impl Drop for Confirming {
    fn drop(&mut self) {
        if self.armed {
            self.session.confirming.store(false, Ordering::SeqCst);
        }
    }
}

impl Session {
    /// Starts the confirm loop if it is not running (it ends by itself once nothing waits). With the session closed,
    /// nothing.
    pub(super) fn confirm_later(self: &Arc<Self>) {
        if self.locked() || self.confirming.swap(true, Ordering::SeqCst) {
            return;
        }
        // If `spawn` does not start it (session closing), the guard is dropped here and clears the mark.
        self.spawn(confirm_loop(Confirming { session: Arc::clone(self), armed: true }));
    }

    /// Like [`Session::confirm_later`], only if an address is waiting (one read of the store).
    pub(super) async fn confirm_if_waiting(self: &Arc<Self>) {
        if self.has_unconfirmed().await {
            self.confirm_later();
        }
    }

    async fn has_unconfirmed(&self) -> bool {
        self.store.with(|s| s.has_unconfirmed_addresses()).await.unwrap_or(false)
    }

    /// One pass: `Ok(Some(seconds))` until the next one, `Ok(None)` if nothing waits any more, `Err` if the chain
    /// could not be read. A lost address changes the address list and leaves a slot to create again.
    async fn confirm_pass(self: &Arc<Self>) -> std::result::Result<Option<u64>, ()> {
        // Nothing waits (it was confirmed or lost another way): Midnight is not even started.
        if !self.has_unconfirmed().await {
            return Ok(None);
        }
        let orch = self.orchestrator().await.map_err(drop)?;
        let report = orch.confirm_addresses().await.map_err(drop)?;
        Ok(self.after_confirm(report))
    }

    /// What the session does with a pass: if addresses were lost, the address list (and the notice) changed and their
    /// slots are left to create again by the automatic retry. Returns when to look again.
    pub(super) fn after_confirm(self: &Arc<Self>, report: ConfirmReport) -> Option<u64> {
        if report.lost > 0 {
            (self.sink)(AppEvent::AddressesChanged);
            self.resume_later();
        }
        report.next_check_s
    }

    /// Addresses shown as created that never reached the chain, until the user closes the notice.
    pub async fn lost_addresses(&self) -> Result<Vec<LostAddressView>> {
        let _op = self.enter("lost_addresses")?;
        let lost = self.store.with(|s| s.lost_addresses()).await?;
        Ok(lost.iter().map(LostAddressView::from).collect())
    }

    /// The user closed the notice about lost addresses: only the ones it showed (`ids`) are forgotten, so one lost
    /// meanwhile still gets its notice. More than [`MAX_BULK_IDS`]: `InvalidInput`.
    pub async fn dismiss_lost_addresses(&self, ids: Vec<i64>) -> Result<()> {
        if ids.len() > MAX_BULK_IDS {
            return Err(AppError::Core(CoreError::InvalidInput));
        }
        let _op = self.enter("dismiss_lost_addresses")?;
        Ok(self.store.with(move |s| s.dismiss_lost_addresses(&ids)).await?)
    }

    /// Alarms about the keys of an address (the registry contradicted what this device had seen, or the mail server
    /// sealed with a key that is not the mailbox's), until the user closes the notice.
    pub async fn key_alarms(&self) -> Result<Vec<super::KeyAlarmView>> {
        let _op = self.enter("key_alarms")?;
        let alarms = self.store.with(|s| s.key_alarms()).await?;
        Ok(alarms.iter().map(super::KeyAlarmView::from).collect())
    }

    /// The user closed the notice about key alarms: only the ones it showed (`ids`). More than [`MAX_BULK_IDS`]:
    /// `InvalidInput`.
    pub async fn dismiss_key_alarms(&self, ids: Vec<i64>) -> Result<()> {
        if ids.len() > MAX_BULK_IDS {
            return Err(AppError::Core(CoreError::InvalidInput));
        }
        let _op = self.enter("dismiss_key_alarms")?;
        Ok(self.store.with(move |s| s.dismiss_key_alarms(&ids)).await?)
    }
}

fn seconds(s: u64) -> std::time::Duration {
    RESUME_SECOND.saturating_mul(u32::try_from(s).unwrap_or(u32::MAX))
}

/// Waits, looks, and repeats while an address waits; ends when none does or the session closes.
async fn confirm_loop(mut running: Confirming) {
    let session = Arc::clone(&running.session);
    let mut stop = session.stop.subscribe();
    let (mut wait, mut retry) = (CONFIRM_FIRST_S, CONFIRM_RETRY_S.0);
    loop {
        let sleep = tokio::time::sleep(seconds(wait));
        tokio::pin!(sleep);
        // A change back to open (a revive) is marked seen and the wait goes on; only a lock ends the loop.
        loop {
            tokio::select! {
                () = &mut sleep => break,
                _ = stop.changed() => {
                    if *stop.borrow_and_update() {
                        return;
                    }
                }
            }
        }
        if *stop.borrow() {
            return;
        }
        wait = match session.confirm_pass().await {
            Ok(Some(next)) => {
                retry = CONFIRM_RETRY_S.0;
                next
            }
            Ok(None) => {
                // Nothing waits: end, unless an address arrived after the pass read the store and its
                // `confirm_later` found the loop still marked as running.
                running.armed = false;
                session.confirming.store(false, Ordering::SeqCst);
                if !session.has_unconfirmed().await || session.confirming.swap(true, Ordering::SeqCst) {
                    return;
                }
                running.armed = true;
                CONFIRM_FIRST_S
            }
            Err(()) => {
                let next = (retry * 2).min(CONFIRM_RETRY_S.1);
                std::mem::replace(&mut retry, next)
            }
        };
    }
}
