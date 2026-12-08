//! The sidecar wallet shared between the foreground and the background sync at session open.
//!
//! - There is a single open wallet in the sidecar, used concurrently by the foreground (under `bono_lock`) and the
//!   background sync ([`Orchestrator::sync_at_open`], which does not take `bono_lock`, so a payment never waits for
//!   it). Each use holds a [`WalletLease`]: the first opens the wallet and the last closes it. Opening and closing
//!   happen under `gate`, so a close never pulls the wallet from under a use that just started.
//! - A use dropped without going through `Orchestrator::leave_wallet` (task aborted on lock or exit) only decrements
//!   the count without closing: closing the session then calls `Orchestrator::shutdown`, which closes the wallet. If
//!   the user unlocks again before the session closes (it comes back as it was), the background sync at open runs
//!   again and, as the last user, closes the wallet itself when it ends.
//!   That task's sidecar call does not continue: dropping the call sends `$/cancel` (`rpc.rs`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::ports::{Chain, Issuer, Relayer};
use super::{Orchestrator, Result};
use crate::protocol::WalletBalance;

/// One use of the sidecar wallet (counted until dropped; [`Orchestrator::leave_wallet`] does the closing).
pub(crate) struct WalletLease {
    users: Arc<AtomicU32>,
}

impl Drop for WalletLease {
    fn drop(&mut self) {
        self.users.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The shared wallet: who is using it, and the gate for opening and closing it.
#[derive(Default)]
pub(crate) struct WalletShare {
    users: Arc<AtomicU32>,
    gate: tokio::sync::Mutex<()>,
}

impl WalletShare {
    fn lease(&self) -> WalletLease {
        self.users.fetch_add(1, Ordering::SeqCst);
        WalletLease { users: Arc::clone(&self.users) }
    }
}

impl<C: Chain, I: Issuer, R: Relayer> Orchestrator<C, I, R> {
    /// Runs `work` with the wallet open (opening it if unused) and closes it if this is the last use.
    pub(crate) async fn with_wallet<T, F>(&self, work: F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        let lease = self.wallet_share.lease();
        let result = async {
            self.open_shared().await?;
            work.await
        }
        .await;
        self.leave_wallet(lease).await;
        result
    }

    async fn open_shared(&self) -> Result<()> {
        let _gate = self.wallet_share.gate.lock().await;
        self.open_wallet().await
    }

    async fn leave_wallet(&self, lease: WalletLease) {
        let _gate = self.wallet_share.gate.lock().await;
        drop(lease);
        if self.wallet_share.users.load(Ordering::SeqCst) == 0 {
            self.close_wallet().await;
        }
    }

    /// Background sync (once per session, when it opens): opens and syncs the wallet, so it is ready when the user
    /// pays. Without `bono_lock`: it does not hold up a payment or clash with `resume` (it shares the wallet like any
    /// use). It gives up at the first timeout (`sync_wallet_in_background`). Returns the balance it synced to, so the
    /// UI can show it without opening the wallet again.
    pub async fn sync_at_open(&self) -> Result<WalletBalance> {
        self.with_wallet(self.sync_wallet_in_background()).await
    }
}
