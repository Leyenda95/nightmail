//! The `Chain` port over the real sidecar (`SidecarSupervisor` + `RpcClient`).

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::ports::Chain;
use crate::protocol::{
    ChainHead, ContractFindBonosParams, ContractFindBonosResult, ContractHashesParams, ContractHashesResult,
    ContractProveCallParams, ContractProveCallResult, ContractSnapshot, ContractSnapshotParams, InitializeResult, ProgressParams,
    StampCheckpointParams, StampCheckpointResult, StampProveParams, StampProveResult, WalletBalance, WalletBuyBonoParams, WalletBuyBonoResult, WalletFaucetParams,
    WalletFaucetResult, WalletOpenParams,
    WalletOpenResult, WalletReleasePurchaseParams, WalletReleasePurchaseResult,
};
use crate::rpc::{RpcClient, RpcError};
use crate::supervisor::{SidecarError, SidecarSupervisor};

/// Per-method deadlines. `wallet.buyBono` can take 30 min or more (waiting for an earlier purchase of the same `id` to
/// land or expire). The values that depend on Tor live in [`crate::deadlines`].
const SHORT: Duration = crate::deadlines::SIDECAR_SHORT;
/// `chain.head` is polled every second while a proof waits to be sent: a slow answer is not waited for long (the core
/// falls back to the indexer).
const HEAD: Duration = crate::deadlines::SIDECAR_HEAD;
const FIND: Duration = crate::deadlines::SIDECAR_FIND;
const PROVE: Duration = Duration::from_secs(600);
/// A stamp takes about 2 s on the local proof server (the registry was read before, `stamp.checkpoint`): one that
/// takes much longer is not worth waiting for (it is made in the background, and tried again later).
const STAMP: Duration = Duration::from_secs(120);
const WALLET_LONG: Duration = Duration::from_secs(45 * 60);
/// `wallet.open` on preprod searches for the ledger-v9 fork (up to 30 s), reads the chain and the saved state (up to
/// 10 s more), all on a slow link at times: well past `SHORT`. A retry after a deadline is harmless (the sidecar answers
/// it with the open in progress), but it should be rare.
const WALLET_OPEN: Duration = Duration::from_secs(3 * 60);
/// `wallet.close` first waits for an open still in progress (`WALLET_OPEN`), then for running work (up to 30 s) and the
/// final save.
const WALLET_CLOSE: Duration = Duration::from_secs(4 * 60);
/// `wallet.sync` from cold (a new or restored profile, or state left far behind) catches up the whole chain's shielded
/// events: on preprod about 8 min before 0.3 (measured with the facade; the shielded wallet alone not yet measured
/// there). Ample room above that, so it does not hit the deadline.
const WALLET_SYNC: Duration = Duration::from_secs(60 * 60);

/// Where the JSON-RPC client comes from: the supervisor (the app) or an already connected client (tests, tools).
enum Source {
    Supervisor(Arc<SidecarSupervisor>),
    Client(Arc<RpcClient>, InitializeResult),
}

pub struct SidecarChain {
    source: Source,
}

impl SidecarChain {
    pub fn new(supervisor: Arc<SidecarSupervisor>) -> Self {
        Self { source: Source::Supervisor(supervisor) }
    }

    /// On an already connected client that has completed the handshake (its `initialize` returned `init`).
    pub fn with_client(client: Arc<RpcClient>, init: InitializeResult) -> Self {
        Self { source: Source::Client(client, init) }
    }

    async fn client(&self) -> Result<Arc<RpcClient>, RpcError> {
        match &self.source {
            Source::Supervisor(supervisor) => supervisor.client().await.map_err(sidecar_error),
            Source::Client(client, _) => Ok(client.clone()),
        }
    }

    async fn call<P, T>(&self, method: &str, params: &P, timeout: Duration) -> Result<T, RpcError>
    where
        P: Serialize + Sync + ?Sized,
        T: DeserializeOwned,
    {
        if PROVING.contains(&method) {
            self.check_prover()?;
        }
        let client = self.client().await?;
        client.call(method, params, timeout).await
    }

    /// Before the sidecar sends witnesses to the local proof server, the listener there must be this
    /// user's or the system's (`crate::prover_guard`). Refused, it is "proof server unavailable", tried again later
    /// like any other time the proof server is not there. Only for the app's own sidecar (tests and tools bring theirs).
    fn check_prover(&self) -> Result<(), RpcError> {
        let Source::Supervisor(supervisor) = &self.source else { return Ok(()) };
        crate::prover_guard::check(supervisor.proof_server()).map_err(|_| RpcError::Remote {
            code: crate::protocol::codes::PROVER_UNAVAILABLE,
            message: "Proof server not ours".into(),
            data: None,
        })
    }
}

/// The methods that make the sidecar send witnesses to the local proof server.
const PROVING: &[&str] = &["contract.proveCall", "stamp.prove", "wallet.faucet", "wallet.buyBono"];

/// To the orchestrator, a sidecar that will not start or is restarting is a closed (transient) channel.
fn sidecar_error(error: SidecarError) -> RpcError {
    match error {
        SidecarError::Rpc(e) => e,
        _ => RpcError::Closed,
    }
}

impl Chain for SidecarChain {
    async fn handshake(&self) -> Result<InitializeResult, RpcError> {
        match &self.source {
            Source::Supervisor(supervisor) => supervisor.handshake().await.map_err(sidecar_error),
            Source::Client(_, init) => Ok(init.clone()),
        }
    }

    async fn hashes(&self, p: &ContractHashesParams) -> Result<ContractHashesResult, RpcError> {
        self.call("contract.hashes", p, SHORT).await
    }

    async fn snapshot(&self, p: &ContractSnapshotParams) -> Result<ContractSnapshot, RpcError> {
        self.call("contract.snapshot", p, SHORT).await
    }

    async fn find_bonos(&self, p: &ContractFindBonosParams) -> Result<ContractFindBonosResult, RpcError> {
        self.call("contract.findBonos", p, FIND).await
    }

    async fn prove_call(&self, p: &ContractProveCallParams) -> Result<ContractProveCallResult, RpcError> {
        self.call("contract.proveCall", p, PROVE).await
    }

    async fn stamp_checkpoint(&self, p: &StampCheckpointParams) -> Result<StampCheckpointResult, RpcError> {
        self.call("stamp.checkpoint", p, FIND).await
    }

    async fn prove_stamp(&self, p: &StampProveParams) -> Result<StampProveResult, RpcError> {
        self.call("stamp.prove", p, STAMP).await
    }

    async fn head(&self) -> Result<ChainHead, RpcError> {
        self.call("chain.head", &json!({}), HEAD).await
    }

    async fn wallet_open(&self, p: &WalletOpenParams) -> Result<WalletOpenResult, RpcError> {
        self.call("wallet.open", p, WALLET_OPEN).await
    }

    async fn wallet_close(&self) -> Result<(), RpcError> {
        self.call::<_, serde_json::Value>("wallet.close", &json!({}), WALLET_CLOSE).await.map(drop)
    }

    async fn wallet_sync(&self, on_progress: &(dyn Fn(Option<u8>) + Send + Sync)) -> Result<WalletBalance, RpcError> {
        let diagnostic = SyncLog::new(Instant::now());
        let forwarded = std::sync::Mutex::new(None);
        let forward = |params: &serde_json::Value| {
            if let Ok(p) = serde_json::from_value::<ProgressParams>(params.clone())
                && p.stage == "syncing"
            {
                if let Some(line) = diagnostic.line(Instant::now(), &p) {
                    log::info!("{line}");
                }
                // The sidecar repeats an unchanged percentage every 30 s (for the line above): not passed on again.
                let percent = p.percent.map(|percent| percent.min(100));
                let mut last = forwarded.lock().unwrap_or_else(|e| e.into_inner());
                if *last != Some(percent) {
                    *last = Some(percent);
                    on_progress(percent);
                }
            }
        };
        self.client().await?.call_observing("wallet.sync", &json!({}), WALLET_SYNC, &forward).await
    }

    async fn wallet_faucet(&self, p: &WalletFaucetParams) -> Result<WalletFaucetResult, RpcError> {
        self.call("wallet.faucet", p, PROVE).await
    }

    async fn wallet_buy_bono(&self, p: &WalletBuyBonoParams) -> Result<WalletBuyBonoResult, RpcError> {
        self.call("wallet.buyBono", p, WALLET_LONG).await
    }

    async fn wallet_release_purchase(
        &self,
        p: &WalletReleasePurchaseParams,
    ) -> Result<WalletReleasePurchaseResult, RpcError> {
        self.call("wallet.releasePurchase", p, SHORT).await
    }
}

/// How often [`SyncLog`] logs a wallet sync that has not reached another 10 % step.
const SYNC_LOG_EVERY: Duration = Duration::from_secs(30);

/// Diagnostic log of a wallet sync (`[wallet sync]` lines): the sidecar's event indices, the percentage and the time
/// since the call started, at each 10 % step and every 30 s in between (the sidecar repeats its progress that often).
/// Chain event indices only: no keys, addresses or balances.
struct SyncLog {
    started: Instant,
    /// When the last line was logged and its 10 % step.
    last: std::sync::Mutex<Option<(Instant, u8)>>,
}

impl SyncLog {
    fn new(started: Instant) -> Self {
        Self { started, last: std::sync::Mutex::new(None) }
    }

    /// The line to log for this progress at `now`, if one is due. Nothing while the percentage is not known yet.
    fn line(&self, now: Instant, p: &ProgressParams) -> Option<String> {
        let percent = p.percent?.min(100);
        let step = percent / 10;
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        // A heartbeat may arrive a little before 30 s since the last line: a second of slack.
        let due = match *last {
            None => true,
            Some((at, last_step)) => {
                step != last_step || now.duration_since(at) + Duration::from_secs(1) >= SYNC_LOG_EVERY
            }
        };
        if !due {
            return None;
        }
        *last = Some((now, step));
        let elapsed = now.duration_since(self.started).as_secs();
        let indices = match (p.applied, p.highest) {
            (Some(applied), Some(highest)) => format!(", applied {applied} of {highest}"),
            _ => String::new(),
        };
        Some(format!("[wallet sync] {percent} %{indices}, {elapsed} s since it started"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{HashOp, ProveCall, SecretHex, SlotWitnesses, codes};
    use crate::rpc::RpcOptions;
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};

    /// A "sidecar" over a pipe pair that answers every method with a protocol-shaped result.
    fn result_for(method: &str) -> Value {
        match method {
            "contract.hashes" => json!({ "ctx": "c", "results": ["aa"] }),
            "contract.findBonos" => json!({ "blockHeight": 1, "leafCount": 2, "period": 4, "positions": [1] }),
            "stamp.checkpoint" => json!({ "root": "ab", "period": 4, "leaves": 16 }),
            "stamp.prove" => json!({ "tx": "5e", "root": "ab", "period": 4 }),
            "contract.proveCall" => json!({ "tx": "ff", "blockHeight": 3 }),
            "chain.head" => json!({ "timestamp": 1_800_000_006_000_u64 }),
            "wallet.sync" => json!({ "synced": true, "tokens": [{ "color": "cc", "amount": "7" }] }),
            "wallet.faucet" => json!({ "tx": "00" }),
            "wallet.buyBono" => json!({ "outcome": "sealed", "tx": "0b", "expiresAt": 9 }),
            "wallet.releasePurchase" => json!({ "released": true }),
            "wallet.open" => json!({ "shieldedAddress": "s", "restored": false, "stateDiscarded": false }),
            "wallet.close" => json!({}),
            _ => Value::Null,
        }
    }

    fn chain() -> (SidecarChain, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let (client_out, peer_in) = duplex(1 << 16);
        let (mut peer_out, client_in) = duplex(1 << 16);
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(peer_in).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap().to_owned();
                log.lock().unwrap().push(method.clone());
                let reply = if method == "contract.snapshot" {
                    json!({ "jsonrpc": "2.0", "id": request["id"], "error": { "code": codes::SNAPSHOT_EXPIRED, "message": "Snapshot expired" } })
                } else {
                    json!({ "jsonrpc": "2.0", "id": request["id"], "result": result_for(&method) })
                };
                peer_out.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            }
        });
        let client = Arc::new(RpcClient::new(client_in, client_out, RpcOptions::default()));
        let init = InitializeResult { protocol_version: "1.6".into(), sidecar_version: "t".into(), methods: vec![] };
        (SidecarChain::with_client(client, init), seen)
    }

    #[tokio::test]
    async fn every_port_method_goes_to_its_rpc_method() {
        let (chain, seen) = chain();
        assert_eq!(chain.handshake().await.unwrap().protocol_version, "1.6");
        let hashes = ContractHashesParams {
            contract_address: "c".into(),
            ops: vec![HashOp::NormalizeName { name: "a".into() }],
        };
        assert_eq!(chain.hashes(&hashes).await.unwrap().results, ["aa"]);
        let find = ContractFindBonosParams {
            contract_address: "c".into(),
            leaves: vec!["aa".into()],
            min_leaf_count: Some(1),
        };
        let found = chain.find_bonos(&find).await.unwrap();
        assert_eq!((found.positions, found.period), (vec![Some(1)], 4));
        let checkpoint = crate::protocol::StampCheckpointParams { contract_address: "c".into(), min_leaf_count: Some(1) };
        assert_eq!(chain.stamp_checkpoint(&checkpoint).await.unwrap().leaves, 16);
        let stamp = StampProveParams {
            contract_address: "c".into(),
            witnesses: crate::protocol::StampWitnesses {
                s: SecretHex::new("00"),
                k: 0,
                plan: crate::protocol::Plan::Free,
                valid_until: 5,
            },
            day: 1,
            send_index: 0,
            eph: "ee".into(),
            mail_domain: "nightmail.local".into(),
        };
        let proved = chain.prove_stamp(&stamp).await.unwrap();
        assert_eq!((proved.tx.as_str(), proved.period), ("5e", 4));
        let witnesses =
            SlotWitnesses { s: SecretHex::new("00"), k: 0, plan: crate::protocol::Plan::Free, valid_until: 1, j: 0 };
        let args = crate::protocol::CreateAliasArgs { enc_pk: "a".into(), auth_pk: "b".into() };
        let prove = ContractProveCallParams {
            contract_address: "c".into(),
            call: ProveCall::CreateAlias { args, witnesses },
            min_leaf_count: None,
        };
        assert_eq!(chain.prove_call(&prove).await.unwrap().tx, "ff");
        assert_eq!(chain.head().await.unwrap().timestamp, 1_800_000_006_000);
        let snapshot = ContractSnapshotParams { contract_address: "c".into(), cursor: None, limit: Some(1) };
        let expired = chain.snapshot(&snapshot).await.unwrap_err();
        assert!(matches!(expired, RpcError::Remote { code: codes::SNAPSHOT_EXPIRED, .. }));
        let open =
            WalletOpenParams { seed: SecretHex::new("01"), state_key: SecretHex::new("02"), state_dir: "/x".into() };
        assert!(!chain.wallet_open(&open).await.unwrap().state_discarded);
        assert_eq!(chain.wallet_sync(&|_| {}).await.unwrap().tokens[0].amount, "7");
        let faucet = WalletFaucetParams { token_address: "t".into(), amount: "1".into() };
        assert_eq!(chain.wallet_faucet(&faucet).await.unwrap().tx, "00");
        let buy = WalletBuyBonoParams { contract_address: "c".into(), id: "aa".into(), amount: "1".into() };
        let sealed = WalletBuyBonoResult::Sealed { tx: "0b".into(), expires_at: 9 };
        assert_eq!(chain.wallet_buy_bono(&buy).await.unwrap(), sealed);
        let release = WalletReleasePurchaseParams { contract_address: "c".into(), id: "aa".into(), expires_at: 9 };
        assert!(chain.wallet_release_purchase(&release).await.unwrap().released);
        chain.wallet_close().await.unwrap();
        let methods = seen.lock().unwrap().clone();
        let expected = [
            "contract.hashes",
            "contract.findBonos",
            "stamp.checkpoint",
            "stamp.prove",
            "contract.proveCall",
            "chain.head",
            "contract.snapshot",
            "wallet.open",
            "wallet.sync",
            "wallet.faucet",
            "wallet.buyBono",
            "wallet.releasePurchase",
            "wallet.close",
        ];
        assert_eq!(methods, expected);
    }

    fn syncing(percent: Option<u8>, indices: Option<(u64, u64)>) -> ProgressParams {
        ProgressParams {
            request_id: 1,
            stage: "syncing".into(),
            percent,
            expires_at: None,
            applied: indices.map(|i| i.0),
            highest: indices.map(|i| i.1),
        }
    }

    /// The sync log: nothing before the percentage is known, then a line at each 10 % step and every 30 s.
    #[test]
    fn the_sync_log_writes_each_ten_percent_and_every_thirty_seconds() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let log = SyncLog::new(start);
        assert_eq!(log.line(at(1), &syncing(None, None)), None);
        let first = log.line(at(2), &syncing(Some(3), Some((30, 1000))));
        assert_eq!(first.as_deref(), Some("[wallet sync] 3 %, applied 30 of 1000, 2 s since it started"));
        assert_eq!(log.line(at(5), &syncing(Some(9), Some((90, 1000)))), None, "same 10 % step, too soon");
        let step = log.line(at(6), &syncing(Some(10), Some((100, 1000))));
        assert_eq!(step.as_deref(), Some("[wallet sync] 10 %, applied 100 of 1000, 6 s since it started"));
        let crossed = log.line(at(20), &syncing(Some(55), Some((550, 1000))));
        assert!(crossed.is_some_and(|l| l.contains("55 %")));
        assert_eq!(log.line(at(40), &syncing(Some(55), Some((551, 1000)))), None);
        let heartbeat = log.line(at(49), &syncing(Some(55), Some((560, 1000))));
        assert_eq!(heartbeat.as_deref(), Some("[wallet sync] 55 %, applied 560 of 1000, 49 s since it started"));
        let no_indices = log.line(at(90), &syncing(Some(99), None));
        assert_eq!(no_indices.as_deref(), Some("[wallet sync] 99 %, 90 s since it started"));
    }

    #[test]
    fn a_sidecar_that_cannot_start_is_a_closed_channel() {
        assert_eq!(sidecar_error(SidecarError::NotAvailable("x".into())), RpcError::Closed);
        assert_eq!(sidecar_error(SidecarError::Rpc(RpcError::Timeout)), RpcError::Timeout);
    }
}
