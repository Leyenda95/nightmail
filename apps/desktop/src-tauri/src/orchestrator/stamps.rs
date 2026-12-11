//! Making send stamps (`crate::stamp`) with the profile's bonos: one `stamp.prove` at a time, never while an address
//! operation runs (they share the local proof server and the `ops` turn), with no retries (the background loop,
//! `app::stamps`, tries again later). Nothing here reaches the UI or the log beyond the outcome's kind.

use super::ports::{Chain, Issuer, Relayer};
use super::{Orchestrator, to_protocol_plan};
use crate::protocol::{StampProblem, StampProveParams, StampRejectedData, StampWitnesses, codes};
use crate::rpc::RpcError;
use crate::stamp::{Stamp, StampReserve};
use crate::store::{BonoStatus, Plan};

/// The contract's daily quota per plan (`sendLimit` in `contracts/src/SendStamp.compact`).
pub(crate) fn send_limit(plan: Plan) -> u32 {
    match plan {
        Plan::Free => 50,
        Plan::Paid => 1000,
    }
}

/// What came of [`Orchestrator::make_stamp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StampMade {
    /// One more in the reserve.
    Made,
    /// An address operation is running: later.
    Busy,
    /// No bono included in the registry yet.
    NoBono,
    /// Every bono's quota of the day is spent (or none can be used): tomorrow.
    Spent,
    /// The bonos with quota left are past the last complete group of 16 leaves (`checkpoint-pending`): later.
    Pending,
    /// Midnight, the indexer, the proof server or the store did not serve: later.
    Unavailable,
}

impl<C: Chain, I: Issuer, R: Relayer> Orchestrator<C, I, R> {
    /// Makes one stamp of `day` and puts it in `reserve`: with the first included bono leaf (paid ones first, as they
    /// have the larger quota) whose quota of the day is not spent, at the first send number never handed to the server
    /// nor made this session.
    pub async fn make_stamp(&self, day: u32, reserve: &StampReserve) -> StampMade {
        let Ok(_turn) = self.ops.try_lock() else { return StampMade::Busy };
        let Ok(bonos) = self.db(|s| s.list_bonos()).await else { return StampMade::Unavailable };
        let mut usable: Vec<_> = bonos.into_iter().filter(|b| b.status == BonoStatus::Included).collect();
        if usable.is_empty() {
            return StampMade::NoBono;
        }
        usable.sort_by_key(|b| (b.plan != Plan::Paid, b.n, b.k));
        let Ok(min_leaf_count) = self.ratchet().await else { return StampMade::Unavailable };
        let mut pending = false;
        for bono in usable {
            let (n, k) = (bono.n, bono.k);
            let Ok(stored) = self.db(move |s| s.stamp_next(n, k, day)).await else { return StampMade::Unavailable };
            let send_index = reserve.next_index((n, k), day, stored);
            if send_index >= send_limit(bono.plan) {
                continue;
            }
            let params = StampProveParams {
                contract_address: self.contract(),
                witnesses: StampWitnesses {
                    s: self.bono_secret(n),
                    k,
                    plan: to_protocol_plan(bono.plan),
                    valid_until: super::NO_EXPIRY,
                },
                day,
                send_index,
                min_leaf_count: Some(min_leaf_count),
            };
            match self.d.chain.prove_stamp(&params).await {
                Ok(result) => {
                    let Ok(tx) = hex::decode(&result.tx) else { return StampMade::Unavailable };
                    reserve.put(Stamp::new((n, k), day, send_index, &tx));
                    return StampMade::Made;
                }
                Err(RpcError::Remote { code: codes::CALL_REJECTED, data, .. }) => {
                    let reason = super::chain::data_of::<StampRejectedData>(&data).map(|d| d.reason);
                    pending |= reason == Some(StampProblem::CheckpointPending);
                }
                Err(_) => return StampMade::Unavailable,
            }
        }
        if pending { StampMade::Pending } else { StampMade::Spent }
    }
}
