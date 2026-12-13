//! Making send stamps (`crate::stamp`) with the profile's bonos.
//!
//! - [`Orchestrator::read_checkpoint`] (`stamp.checkpoint`) is the only step that reads the registry (the indexer).
//!   It is called at moments of its own (`app::stamps`), never because a mail goes.
//! - [`Orchestrator::make_stamp`] (`stamp.prove`) uses what was read and only the local proof server: one at a time,
//!   never while an address operation runs (they share the proof server and the `ops` turn), with no retries (the
//!   background loop tries again later).
//!
//! Nothing here reaches the UI or the log beyond the outcome's kind.

use std::collections::BTreeMap;

use super::ports::{Chain, Issuer, Relayer};
use super::{Orchestrator, to_protocol_plan};
use crate::protocol::{
    StampCheckpointParams, StampProblem, StampProveParams, StampRejectedData, StampWitnesses, codes,
};
use crate::rpc::RpcError;
use crate::stamp::{Checkpoint, Stamp, StampReserve};
use crate::store::{BonoLeaf, BonoStatus, Plan};

/// The contract's daily quota per plan (`sendLimit` in `contracts/src/SendStamp.compact`).
pub(crate) fn send_limit(plan: Plan) -> u32 {
    match plan {
        Plan::Free => 50,
        Plan::Paid => 500,
    }
}

/// What came of [`Orchestrator::make_stamp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StampMade {
    /// One more in the reserve.
    Made,
    /// An address operation is running: later.
    Busy,
    /// No bono that can be used: none included in the registry yet, or every one has expired (to renew).
    NoBono,
    /// Every bono's quota of the day is spent: tomorrow.
    Spent,
    /// The bonos with quota left are past the last complete group of 16 leaves: once the next checkpoint covers them.
    Pending,
    /// The registry has not been read yet (or what was read is too old): once it is read again.
    NoCheckpoint,
    /// The proof server or the store did not serve: later.
    Unavailable,
}

/// The leaf a bono's stamps are proved with: among its `leaves` (included and good in the checkpoint's period) below
/// the checkpoint's leaf count, the one with the best plan (paid first, then the one good the longest).
fn stamp_leaf<'a>(leaves: &[&'a BonoLeaf], checkpoint: &Checkpoint) -> Option<&'a BonoLeaf> {
    leaves
        .iter()
        .filter(|b| b.position.is_some_and(|p| p < checkpoint.leaves))
        .max_by_key(|b| (b.plan == Plan::Paid, b.valid_until, b.k))
        .copied()
}

impl<C: Chain, I: Issuer, R: Relayer> Orchestrator<C, I, R> {
    /// Reads the registry's last checkpoint (`stamp.checkpoint`, through the indexer): the stamps made after this are
    /// proved against it. `None` if it could not be read now (no retries: it is read again at its next moment).
    pub async fn read_checkpoint(&self) -> Option<Checkpoint> {
        let min_leaf_count = self.ratchet().await.ok()?;
        let params = StampCheckpointParams { contract_address: self.contract(), min_leaf_count: Some(min_leaf_count) };
        let read = self.d.chain.stamp_checkpoint(&params).await.ok()?;
        let well_formed = read.root.len() == 64 && read.root.bytes().all(|b| b.is_ascii_hexdigit());
        well_formed.then(|| Checkpoint { root: read.root.to_ascii_lowercase(), period: read.period, leaves: read.leaves })
    }

    /// Makes one stamp of `day` and puts it in `reserve`, against the checkpoint the reserve holds.
    ///
    /// - The bono: the first (those with a paid leaf first, as they have the larger quota) whose quota of the day is
    ///   not spent. A bono's quota is its best usable leaf's ([`stamp_leaf`]), and its send numbers are counted per
    ///   bono, not per leaf: every leaf of a bono gives the same nullifiers.
    /// - The number: one of a stamp dropped unsent if any, otherwise the first never handed to the server nor made
    ///   this session.
    /// - The envelope: a new ephemeral X25519 key; the stamp is proved for its public half and for the mail domain,
    ///   and keeps its secret for the envelope to be sealed with.
    pub async fn make_stamp(&self, day: u32, reserve: &StampReserve) -> StampMade {
        let Ok(_turn) = self.ops.try_lock() else { return StampMade::Busy };
        let Some(checkpoint) = reserve.checkpoint() else { return StampMade::NoCheckpoint };
        let Ok(bonos) = self.db(|s| s.list_bonos()).await else { return StampMade::Unavailable };
        // Per bono, its leaves that are included and good in the checkpoint's period.
        let mut live: BTreeMap<u32, Vec<&BonoLeaf>> = BTreeMap::new();
        for leaf in bonos.iter().filter(|b| b.status == BonoStatus::Included && b.valid_until >= checkpoint.period) {
            live.entry(leaf.n).or_default().push(leaf);
        }
        if live.is_empty() {
            return StampMade::NoBono;
        }
        let mut usable: Vec<&BonoLeaf> = live.values().filter_map(|leaves| stamp_leaf(leaves, &checkpoint)).collect();
        // A good bono past the checkpoint has to wait for the next one.
        let mut pending = usable.len() < live.len();
        usable.sort_by_key(|b| (b.plan != Plan::Paid, b.n));
        for bono in usable {
            let n = bono.n;
            let Ok(stored) = self.db(move |s| s.stamp_next(n, day)).await else { return StampMade::Unavailable };
            let send_index = reserve.next_index(n, day, stored);
            if send_index >= send_limit(bono.plan) {
                continue;
            }
            let (ephemeral, eph_public) = crate::crypto::stamp_ephemeral();
            let params = StampProveParams {
                contract_address: self.contract(),
                witnesses: StampWitnesses {
                    s: self.bono_secret(n),
                    k: bono.k,
                    plan: to_protocol_plan(bono.plan),
                    valid_until: bono.valid_until,
                },
                day,
                send_index,
                eph: hex::encode(eph_public),
                mail_domain: self.d.config.mail_domain.to_ascii_lowercase(),
            };
            match self.d.chain.prove_stamp(&params).await {
                Ok(result) => {
                    let Ok(tx) = hex::decode(&result.tx) else { return StampMade::Unavailable };
                    let proved_for = (result.root.to_ascii_lowercase(), result.period);
                    let stamp = Stamp::new(n, day, send_index, proved_for, &tx, ephemeral);
                    // Proved for another checkpoint than the reserve's (it was read again meanwhile): not kept, and
                    // the next one is made against the new one.
                    return if reserve.put(stamp) { StampMade::Made } else { StampMade::Busy };
                }
                Err(RpcError::Remote { code: codes::CALL_REJECTED, data, .. }) => {
                    match super::chain::data_of::<StampRejectedData>(&data).map(|d| d.reason) {
                        Some(StampProblem::CheckpointPending) => pending = true,
                        // The sidecar no longer holds what the reserve was read from (it restarted, or it is too
                        // old): nothing is made until the registry is read again.
                        Some(StampProblem::NoCheckpoint) => {
                            reserve.forget_checkpoint();
                            return StampMade::NoCheckpoint;
                        }
                        // Expired, not a bono, no sends left, or anything else: this bono gives no stamp now.
                        _ => {}
                    }
                }
                Err(_) => return StampMade::Unavailable,
            }
        }
        if pending { StampMade::Pending } else { StampMade::Spent }
    }
}
