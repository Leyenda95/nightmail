//! Test doubles: a sidecar with the contract state in memory (fake but deterministic hashes, and the same checks as
//! the contract: leaf, quota, nullifier, free name), a relayer that applies transactions to that state (checking them
//! again when they land, as the node does), an Issuer that signs real receipts, and a clock that
//! advances on sleep. Each double accepts scripted answers (`script_*`) for the error paths.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::mpsc;

use super::chain::SLOT_S;
use super::http::receipt_message;
use super::ports::*;
use super::{Deps, Orchestrator, OrchestratorConfig, Pacing, Progress, RetryPolicy};
use crate::keys::KeyManager;
use crate::protocol::*;
use crate::rpc::RpcError;
use crate::store::{LocalStore, StoreScope};

pub const CONTRACT: &str = "0a739f6611111111111111111111111111111111111111111111111111111111";
pub const PRICE: &str = "1000000";
/// Initial time of the fake clock (Unix seconds).
pub const START: u64 = 1_800_000_000;
/// Color of the fake TestToken the wallet holds.
pub const TOKEN_COLOR: &str = "07";
const ISSUER_SEED: [u8; 32] = [7; 32];

pub fn remote(code: i64, data: serde_json::Value) -> RpcError {
    RpcError::Remote { code, message: String::new(), data: Some(data) }
}

pub fn rejected(reason: &str) -> RpcError {
    remote(codes::CALL_REJECTED, json!({ "reason": reason }))
}

pub fn stale(reason: &str, age_ms: i64) -> RpcError {
    remote(codes::STALE_STATE, json!({ "reason": reason, "ageMs": age_ms, "leafCount": 0 }))
}

fn h(parts: &[&str]) -> String {
    hex::encode(Sha256::digest(parts.join("|").as_bytes()))
}

fn plan_text(plan: Plan) -> &'static str {
    if plan == Plan::Paid { "paid" } else { "free" }
}

fn kind_text(kind: AddressKind) -> &'static str {
    if kind == AddressKind::Alias { "alias" } else { "mailbox" }
}

fn limit(plan: Plan, kind: AddressKind) -> u8 {
    match (plan, kind) {
        (Plan::Free, AddressKind::Mailbox) => 1,
        (Plan::Free, AddressKind::Alias) => 2,
        (Plan::Paid, AddressKind::Mailbox) => 5,
        (Plan::Paid, AddressKind::Alias) => 20,
    }
}

/// Fake normalisation: lowercase; `admin` reserved; empty, with spaces or with `..`, invalid; alias shape rejected.
fn normalize(name: &str) -> Result<String, RpcError> {
    let n = name.trim().to_lowercase();
    let reason = if n.is_empty() || n.contains(' ') || n.contains("..") {
        "invalid"
    } else if n == "admin" {
        "reserved"
    } else if super::addresses::alias_form(&n) {
        "alias-form"
    } else {
        return Ok(n);
    };
    Err(remote(codes::NAME_REJECTED, json!({ "reason": reason })))
}

pub fn id_k(s: &str, k: u32) -> String {
    h(&["id", s, &k.to_string()])
}

/// The hash of a bono leaf good until period `valid_until`.
pub fn leaf(id: &str, plan: Plan, valid_until: u32) -> String {
    h(&["leaf", id, plan_text(plan), &valid_until.to_string()])
}

fn slot_nul(s: &str, kind: AddressKind, j: u8) -> String {
    h(&["nul", s, kind_text(kind), &j.to_string(), "0"])
}

fn addr_key(name: &str) -> Result<String, RpcError> {
    Ok(h(&["addr", &normalize(name)?]))
}

pub fn alias_key(enc: &str, auth: &str, nul: &str) -> String {
    h(&["alias", enc, auth, nul])
}

pub fn alias_text(addr_key: &str) -> String {
    format!("nube.verde.{}", &addr_key[..12])
}

fn hash_op(w: &World, op: &HashOp) -> Result<String, RpcError> {
    if let HashOp::AddrKey { name } = op
        && let Some(addr_key) = w.name_keys.get(&normalize(name)?)
    {
        return Ok(addr_key.clone());
    }
    if let HashOp::AliasAddress { addr_key } = op
        && let Some(text) = w.alias_texts.get(addr_key)
    {
        return Ok(text.clone());
    }
    Ok(match op {
        HashOp::IdK { s, k } => id_k(s.expose(), *k),
        HashOp::Leaf { id, plan, valid_until } => leaf(id, *plan, *valid_until),
        HashOp::SlotNul { s, kind, j, .. } => slot_nul(s.expose(), *kind, *j),
        HashOp::NormalizeName { name } => normalize(name)?,
        HashOp::AddrKey { name } => addr_key(name)?,
        HashOp::AliasAddrKey { enc_pk, auth_pk, slot_nul } => alias_key(enc_pk, auth_pk, slot_nul),
        HashOp::AliasAddress { addr_key } => alias_text(addr_key),
    })
}

/// What a proved transaction does when it lands.
#[derive(Debug, Clone)]
enum Effect {
    Mailbox { entry: AddressEntry },
    Alias { entry: AddressEntry },
    /// A sealed `buyBono` of this bono id: landing issues the bono (the contract inserts the leaf).
    Buy { id: String },
    /// A sealed TestToken mint: landing gives the wallet the price.
    Mint,
}

/// How far the block time moves on each state read with [`World::auto_time`].
pub const AUTO_TIME_STEP_MS: u64 = 10_000;

/// The registry collections the indexer serves: slot nullifiers and addresses.
type Collections = (BTreeSet<String>, Vec<AddressEntry>);

/// State of the contract and the doubles.
#[derive(Default)]
pub struct World {
    pub leaves: Vec<String>,
    /// Of each leaf, in order: its bono id, plan and the last period it is good in.
    pub issued: Vec<(String, Plan, u32)>,
    /// The registry's period: a leaf issued now is good until the one after it.
    pub period: u32,
    /// What `stamp.checkpoint` last answered: `stamp.prove` works with it, as the sidecar does.
    pub checkpoint: Option<StampCheckpointResult>,
    /// Errors for the next `stamp.checkpoint` calls.
    pub script_checkpoint: VecDeque<RpcError>,
    pub nullifiers: BTreeSet<String>,
    pub addresses: Vec<AddressEntry>,
    pub block: u32,
    /// Every state read (first page) advances the block time by [`AUTO_TIME_STEP_MS`], as the chain's clock would
    /// while the app polls.
    pub auto_time: bool,
    /// Items per page for `contract.snapshot` without a limit.
    pub page: usize,
    txs: HashMap<String, Effect>,
    /// Slots/ids issued by the Issuer and how many polls remain.
    issuing: HashMap<String, (Plan, u32)>,
    pub issue_delay: u32,
    pub wallet_open: bool,
    pub methods: Vec<String>,
    pub protocol: String,
    /// Calls made (method), in order.
    pub calls: Vec<String>,
    pub script_prove: VecDeque<RpcError>,
    /// Errors for the next `stamp.prove` calls.
    pub script_stamp: VecDeque<RpcError>,
    /// `stamp.prove` calls: the bono leaf's `k`, the day and the send number.
    pub stamps: Vec<(u32, u32, u32)>,
    /// The checkpoint covers the leaves before this position (`None`: every leaf, as if the last group of 16 had
    /// just filled).
    pub stamp_checkpoint: Option<usize>,
    /// The envelope key (`eph`) and the mail domain of each stamp proved.
    pub stamp_bindings: Vec<(String, String)>,
    pub script_find: VecDeque<RpcError>,
    pub script_snapshot: VecDeque<RpcError>,
    /// Addresses each next state read (first page) adds to the registry before answering: one created a moment ago
    /// that reaches the indexer a few reads later.
    pub script_appear: VecDeque<Vec<AddressEntry>>,
    /// Errors for the next `contract.hashes` calls.
    pub script_hashes: VecDeque<RpcError>,
    pub script_buy: VecDeque<RpcError>,
    pub script_open: VecDeque<RpcError>,
    pub script_faucet: VecDeque<RpcError>,
    /// Errors for the next `wallet.releasePurchase` calls.
    pub script_release: VecDeque<RpcError>,
    /// Bono ids whose sealed purchase the wallet was told to release (`wallet.releasePurchase`), in order.
    pub released: Vec<String>,
    /// Sealed transactions handed out by the wallet (`buyBono`, `faucet`), to name them.
    pub sealed: u32,
    /// TestToken the wallet holds (base units), raised by each landed mint.
    pub tokens: u64,
    /// Answers of `Relayer::reachable` (empty: it answers).
    pub script_reachable: VecDeque<bool>,
    /// The next `wallet.sync` call waits for a permit from this semaphore (later ones do not wait).
    pub sync_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// The next `wallet.open` call waits for a permit from this semaphore (later ones do not wait).
    pub open_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Errors for the next `wallet.sync` calls (after their progress and gate).
    pub script_sync_errors: VecDeque<RpcError>,
    /// Sync percentages every `wallet.sync` call reports before answering.
    pub sync_percents: Vec<Option<u8>>,
    /// `wallet.buyBono` takes this long (seconds of the fake clock) before sealing.
    pub buy_delay_s: i64,
    /// The next relayer `submit` waits for a permit from this semaphore (later ones do not wait).
    pub submit_gate: Option<Arc<tokio::sync::Semaphore>>,
    pub script_submit: VecDeque<Result<Submitted, RelayError>>,
    pub script_status: VecDeque<Result<TicketState, RelayError>>,
    pub script_issue: VecDeque<Result<IssueReply, IssuerError>>,
    pub script_issue_status: VecDeque<Result<IssueReply, IssuerError>>,
    /// Sign receipts with another key.
    pub forge_receipts: bool,
    pub min_leaf_seen: Vec<Option<u32>>,
    /// Foreign addresses that appear after the next transaction lands (a race for a name).
    pub after_apply: Vec<AddressEntry>,
    /// Foreign addresses that land in a block just before the next transaction does (a race for a name lost after
    /// proving).
    pub before_apply: Vec<AddressEntry>,
    /// Transactions that land but the relayer reports as `unknown`.
    pub report_unknown: u32,
    /// Insertion deadline signed by the fake Issuer.
    pub insert_by: u64,
    /// `wallet.open` reports it set the saved state aside.
    pub state_discarded: bool,
    /// Block time of every state read (Unix ms): the indexer's. Unless [`World::live`], the node's latest block is
    /// [`World::head_ahead_ms`] later, and transactions land at the node's block time.
    pub block_time_ms: u64,
    /// How far the node's latest block (`chain.head`) is ahead of [`World::block_time_ms`] (the indexer lag).
    pub head_ahead_ms: u64,
    /// The chain runs on the fake clock: the node's latest block is the start of the current 6 s slot, the indexer
    /// shows [`World::indexer_lag_ms`] less. (A transaction always lands in the next slot's block.)
    pub live: bool,
    pub indexer_lag_ms: u64,
    /// With [`World::live`]: the state before each landed transaction, with the block time it landed at. The indexer
    /// shows a transaction only once its own block time reaches that block (as one following finalized blocks).
    history: Vec<(u64, Collections)>,
    /// The fake clock (set by [`harness_on`]), for [`World::live`].
    pub clock: Option<Arc<FakeEnv>>,
    /// Answers of the next `chain.head` calls (a block time in Unix ms, or an error).
    pub script_head: VecDeque<Result<u64, RpcError>>,
    /// `chain.head` fails (the node does not answer) from that call on (0: always).
    pub head_down_after: Option<usize>,
    /// The node refuses (`rejected`, nothing applied) the next transactions of these kinds (`mailbox`, `alias`), in
    /// order.
    pub refuse_next: VecDeque<&'static str>,
    /// Calls to `contract.proveCall`, `relay` (the relayer received a proof) and `chain.head`, in order, with the
    /// node's block time (Unix ms) at that moment.
    pub timeline: Vec<(&'static str, u64)>,
    /// `addrKey` of these normalised names and text of these aliases instead of the fake hashes (real vectors).
    pub name_keys: HashMap<String, String>,
    pub alias_texts: HashMap<String, String>,
}

pub type Shared = Arc<Mutex<World>>;

pub fn world() -> Shared {
    Arc::new(Mutex::new(World {
        page: 2,
        insert_by: START + 3000,
        protocol: crate::protocol::PROTOCOL_VERSION.into(),
        methods: super::REQUIRED_METHODS.iter().map(|m| m.to_string()).collect(),
        ..World::default()
    }))
}

impl World {
    fn witness_check(&self, w: &SlotWitnesses, kind: AddressKind) -> Result<String, RpcError> {
        let s = w.s.expose();
        // The address circuits take the leaf whatever its expiry, but it is part of the leaf: it must be the right one.
        if !self.leaves.contains(&leaf(&id_k(s, w.k), w.plan, w.valid_until)) {
            return Err(rejected("not-a-bono"));
        }
        if w.j >= limit(w.plan, kind) {
            return Err(rejected("no-slots-left"));
        }
        let nul = slot_nul(s, kind, w.j);
        if self.visible().0.contains(&nul) {
            return Err(rejected("slot-already-used"));
        }
        Ok(nul)
    }

    /// What the call does, checked as the circuit would run locally against the state the indexer shows.
    fn effect(&self, call: &ProveCall) -> Result<Effect, RpcError> {
        match call {
            ProveCall::RegisterMailbox { args, witnesses } => {
                let nul = self.witness_check(witnesses, AddressKind::Mailbox)?;
                let addr = addr_key(&args.name)?;
                if self.visible().1.iter().any(|x| x.addr_key == addr) {
                    return Err(rejected("address-taken"));
                }
                let entry = AddressEntry {
                    addr_key: addr,
                    enc_pk: args.enc_pk.clone(),
                    auth_pk: args.auth_pk.clone(),
                    kind: AddressKind::Mailbox,
                    name_cipher: args.name_cipher.clone(),
                    slot_nul: nul,
                };
                Ok(Effect::Mailbox { entry })
            }
            ProveCall::CreateAlias { args, witnesses } => {
                let nul = self.witness_check(witnesses, AddressKind::Alias)?;
                let addr_key = alias_key(&args.enc_pk, &args.auth_pk, &nul);
                let entry = AddressEntry {
                    addr_key,
                    enc_pk: args.enc_pk.clone(),
                    auth_pk: args.auth_pk.clone(),
                    kind: AddressKind::Alias,
                    name_cipher: "00".repeat(104),
                    slot_nul: nul,
                };
                Ok(Effect::Alias { entry })
            }
        }
    }

    /// Applies a transaction when it enters a block, re-checking it against the state at that moment.
    fn apply(&mut self, effect: Effect) -> bool {
        let first = std::mem::take(&mut self.before_apply);
        self.addresses.extend(first);
        let ok = match &effect {
            Effect::Alias { entry } => !self.nullifiers.contains(&entry.slot_nul),
            Effect::Mailbox { entry } => {
                !self.nullifiers.contains(&entry.slot_nul) && !self.addresses.iter().any(|a| a.addr_key == entry.addr_key)
            }
            Effect::Buy { id } => {
                // A second purchase of a bono already issued fails on chain (the leaf is already there).
                let fresh = !self.has_leaf(id, Plan::Paid);
                if fresh {
                    self.issue(id, Plan::Paid);
                }
                return fresh;
            }
            Effect::Mint => {
                self.tokens += PRICE.parse::<u64>().unwrap();
                self.block += 1;
                return true;
            }
        };
        if ok {
            self.block += 1;
            if self.live {
                let before = (self.nullifiers.clone(), self.addresses.clone());
                let landed = self.landing_ms();
                self.history.push((landed, before));
                // The relayer answers once the transaction is in a block: by then the node is at that block.
                if let Some(clock) = &self.clock {
                    clock.now.fetch_max((landed / 1000) as i64, Ordering::SeqCst);
                }
            }
            let (Effect::Alias { entry } | Effect::Mailbox { entry }) = effect else { unreachable!() };
            self.nullifiers.insert(entry.slot_nul.clone());
            self.addresses.push(entry);
            let others = std::mem::take(&mut self.after_apply);
            self.addresses.extend(others);
        }
        ok
    }

    fn behind(&self, min: Option<u32>) -> Result<(), RpcError> {
        match min {
            Some(m) if (self.leaves.len() as u32) < m => Err(stale("behind", 1000)),
            _ => Ok(()),
        }
    }

    /// Names a proven (and, for the wallet, sealed) transaction: what the relayer later receives.
    fn seal(&mut self, effect: Effect) -> String {
        self.sealed += 1;
        let tx = format!("tx{}", self.sealed);
        self.txs.insert(tx.clone(), effect);
        tx
    }

    /// Issues a bono (what the operator's payer would do).
    pub fn issue(&mut self, id: &str, plan: Plan) {
        if !self.has_leaf(id, plan) {
            let valid_until = self.period + 1;
            self.leaves.push(leaf(id, plan, valid_until));
            self.issued.push((id.into(), plan, valid_until));
            self.block += 1;
        }
    }

    /// Is there a leaf of this bono id and plan, whatever its expiry?
    pub fn has_leaf(&self, id: &str, plan: Plan) -> bool {
        self.issued.iter().any(|(i, p, _)| i == id && *p == plan)
    }

    /// The checkpoint now: the leaves it covers ([`World::stamp_checkpoint`]) and the period.
    fn checkpoint_now(&self) -> StampCheckpointResult {
        let leaves = self.stamp_checkpoint.unwrap_or(self.leaves.len()) as u32;
        StampCheckpointResult { root: h(&["root", &leaves.to_string()]), period: self.period, leaves }
    }

    /// The state the indexer shows (and the sidecar runs circuits against): with [`World::live`], the state before
    /// the first transaction whose block the indexer has not reached yet.
    fn visible(&self) -> (&BTreeSet<String>, &Vec<AddressEntry>) {
        let indexer = self.indexer_ms();
        match self.history.iter().find(|(landed, ..)| *landed > indexer) {
            Some((_, (n, a))) => (n, a),
            None => (&self.nullifiers, &self.addresses),
        }
    }

    /// `addrKey` of the addresses the indexer shows.
    pub fn visible_addresses(&self) -> Vec<String> {
        self.visible().1.iter().map(|a| a.addr_key.clone()).collect()
    }

    /// The node's latest block time (Unix ms).
    pub fn head_ms(&self) -> u64 {
        match (&self.clock, self.live) {
            (Some(clock), true) => clock.now() as u64 * 1000 / (SLOT_S * 1000) * (SLOT_S * 1000),
            _ => self.block_time_ms + self.head_ahead_ms,
        }
    }

    /// The indexer's block time (Unix ms).
    pub fn indexer_ms(&self) -> u64 {
        if self.live { self.head_ms() - self.indexer_lag_ms } else { self.block_time_ms }
    }

    /// Block time of the block a transaction sent now lands in: the next slot's (Unix ms).
    fn landing_ms(&self) -> u64 {
        (self.head_ms() / (SLOT_S * 1000) + 1) * SLOT_S * 1000
    }

    fn snapshot_page(&mut self, cursor: Option<&SnapshotCursor>, limit: Option<u32>) -> ContractSnapshot {
        self.block += 1;
        if self.auto_time && cursor.is_none() {
            self.block_time_ms += AUTO_TIME_STEP_MS;
        }
        if cursor.is_none()
            && let Some(appearing) = self.script_appear.pop_front()
        {
            self.addresses.extend(appearing);
        }
        let size = limit.map_or(self.page, |l| l as usize);
        let start = |c: Option<&SnapshotCursor>, f: fn(&SnapshotCursor) -> Option<u32>| c.map_or(Some(0), f);
        let (nullifiers, all_addresses) = self.visible();
        let (nul_list, nul_next) =
            page(&nullifiers.iter().cloned().collect::<Vec<_>>(), start(cursor, |c| c.slot_nullifiers), size);
        let (addresses, addr_next) = page(all_addresses, start(cursor, |c| c.addresses), size);
        let more = nul_next.is_some() || addr_next.is_some();
        let next = more.then_some(SnapshotCursor { block_height: self.block, slot_nullifiers: nul_next, addresses: addr_next });
        ContractSnapshot {
            block_height: self.block,
            block_hash: "00".repeat(32),
            block_timestamp: self.indexer_ms(),
            price: PRICE.into(),
            old_prices: vec![],
            bonos: BonosSummary { leaf_count: self.leaves.len() as u32, root: "0".into() },
            period: self.period,
            totals: SnapshotTotals {
                slot_nullifiers: nullifiers.len() as u32,
                addresses: all_addresses.len() as u32,
            },
            slot_nullifiers: nul_list,
            addresses,
            next,
        }
    }
}

fn page<T: Clone>(all: &[T], start: Option<u32>, size: usize) -> (Vec<T>, Option<u32>) {
    let Some(start) = start.map(|s| s as usize) else { return (Vec::new(), None) };
    let end = (start + size).min(all.len());
    let items = all.get(start..end).map(<[T]>::to_vec).unwrap_or_default();
    (items, (end < all.len()).then_some(end as u32))
}

pub struct FakeChain(pub Shared);

impl FakeChain {
    fn log(&self, method: &str) -> std::sync::MutexGuard<'_, World> {
        let mut w = self.0.lock().unwrap();
        w.calls.push(method.into());
        w
    }
}

impl Chain for FakeChain {
    async fn handshake(&self) -> Result<InitializeResult, RpcError> {
        let w = self.log("initialize");
        Ok(InitializeResult {
            protocol_version: w.protocol.clone(),
            sidecar_version: "0".into(),
            methods: w.methods.clone(),
        })
    }

    async fn hashes(&self, p: &ContractHashesParams) -> Result<ContractHashesResult, RpcError> {
        let mut w = self.log("contract.hashes");
        if let Some(e) = w.script_hashes.pop_front() {
            return Err(e);
        }
        let results = p.ops.iter().map(|op| hash_op(&w, op)).collect::<Result<_, _>>()?;
        Ok(ContractHashesResult { ctx: p.contract_address.clone(), results })
    }

    async fn snapshot(&self, p: &ContractSnapshotParams) -> Result<ContractSnapshot, RpcError> {
        let mut w = self.log("contract.snapshot");
        if let Some(e) = w.script_snapshot.pop_front() {
            return Err(e);
        }
        Ok(w.snapshot_page(p.cursor.as_ref(), p.limit))
    }

    async fn find_bonos(&self, p: &ContractFindBonosParams) -> Result<ContractFindBonosResult, RpcError> {
        let mut w = self.log("contract.findBonos");
        w.min_leaf_seen.push(p.min_leaf_count);
        if let Some(e) = w.script_find.pop_front() {
            return Err(e);
        }
        w.behind(p.min_leaf_count)?;
        let positions = p.leaves.iter().map(|l| w.leaves.iter().position(|x| x == l).map(|i| i as u32)).collect();
        Ok(ContractFindBonosResult { block_height: w.block, leaf_count: w.leaves.len() as u32, period: w.period, positions })
    }

    async fn prove_call(&self, p: &ContractProveCallParams) -> Result<ContractProveCallResult, RpcError> {
        let mut w = self.log("contract.proveCall");
        w.min_leaf_seen.push(p.min_leaf_count);
        if let Some(e) = w.script_prove.pop_front() {
            return Err(e);
        }
        let head = w.head_ms();
        w.timeline.push(("contract.proveCall", head));
        w.behind(p.min_leaf_count)?;
        let effect = w.effect(&p.call)?;
        let tx = w.seal(effect);
        Ok(ContractProveCallResult { tx, block_height: w.block })
    }

    async fn stamp_checkpoint(&self, p: &StampCheckpointParams) -> Result<StampCheckpointResult, RpcError> {
        let mut w = self.log("stamp.checkpoint");
        w.min_leaf_seen.push(p.min_leaf_count);
        if let Some(e) = w.script_checkpoint.pop_front() {
            return Err(e);
        }
        w.behind(p.min_leaf_count)?;
        let checkpoint = w.checkpoint_now();
        w.checkpoint = Some(checkpoint.clone());
        Ok(checkpoint)
    }

    async fn prove_stamp(&self, p: &StampProveParams) -> Result<StampProveResult, RpcError> {
        let mut w = self.log("stamp.prove");
        if let Some(e) = w.script_stamp.pop_front() {
            return Err(e);
        }
        let Some(checkpoint) = w.checkpoint.clone() else { return Err(rejected("no-checkpoint")) };
        let witnesses = &p.witnesses;
        let own = leaf(&id_k(witnesses.s.expose(), witnesses.k), witnesses.plan, witnesses.valid_until);
        let Some(position) = w.leaves.iter().position(|l| *l == own) else { return Err(rejected("not-a-bono")) };
        if position as u32 >= checkpoint.leaves {
            return Err(rejected("checkpoint-pending"));
        }
        if witnesses.valid_until < checkpoint.period {
            return Err(rejected("expired"));
        }
        if p.send_index >= if witnesses.plan == Plan::Paid { 500 } else { 50 } {
            return Err(rejected("no-sends-left"));
        }
        w.stamps.push((witnesses.k, p.day, p.send_index));
        w.stamp_bindings.push((p.eph.clone(), p.mail_domain.clone()));
        Ok(StampProveResult {
            tx: hex::encode(format!("stamp {} {} {}", witnesses.k, p.day, p.send_index)),
            root: checkpoint.root,
            period: checkpoint.period,
        })
    }

    async fn head(&self) -> Result<ChainHead, RpcError> {
        let mut w = self.log("chain.head");
        let head = w.head_ms();
        let index = w.timeline.iter().filter(|(what, _)| *what == "chain.head").count();
        w.timeline.push(("chain.head", head));
        if let Some(scripted) = w.script_head.pop_front() {
            scripted.map(|timestamp| ChainHead { timestamp })
        } else if w.head_down_after.is_some_and(|n| index >= n) {
            Err(remote(codes::UPSTREAM_UNAVAILABLE, json!({})))
        } else {
            Ok(ChainHead { timestamp: head })
        }
    }

    async fn wallet_open(&self, _p: &WalletOpenParams) -> Result<WalletOpenResult, RpcError> {
        let gate = self.log("wallet.open").open_gate.take();
        if let Some(gate) = gate {
            gate.acquire().await.unwrap().forget();
        }
        let mut w = self.0.lock().unwrap();
        if let Some(e) = w.script_open.pop_front() {
            return Err(e);
        }
        if w.wallet_open {
            return Err(remote(codes::WALLET_UNAVAILABLE, json!({ "reason": "already-open" })));
        }
        w.wallet_open = true;
        Ok(WalletOpenResult {
            shielded_address: "s".into(),
            restored: false,
            state_discarded: w.state_discarded,
        })
    }

    async fn wallet_close(&self) -> Result<(), RpcError> {
        let mut w = self.log("wallet.close");
        w.wallet_open = false;
        Ok(())
    }

    async fn wallet_sync(&self, on_progress: &(dyn Fn(Option<u8>) + Send + Sync)) -> Result<WalletBalance, RpcError> {
        let (gate, percents) = {
            let mut w = self.log("wallet.sync");
            (w.sync_gate.take(), w.sync_percents.clone())
        };
        for percent in percents {
            on_progress(percent);
        }
        if let Some(gate) = gate {
            gate.acquire().await.unwrap().forget();
        }
        let mut w = self.0.lock().unwrap();
        if let Some(e) = w.script_sync_errors.pop_front() {
            return Err(e);
        }
        let tokens = match w.tokens {
            0 => vec![],
            amount => vec![TokenBalance { color: TOKEN_COLOR.into(), amount: amount.to_string() }],
        };
        Ok(WalletBalance { synced: true, tokens })
    }

    async fn wallet_faucet(&self, _p: &WalletFaucetParams) -> Result<WalletFaucetResult, RpcError> {
        let mut w = self.log("wallet.faucet");
        if let Some(e) = w.script_faucet.pop_front() {
            return Err(e);
        }
        let tx = w.seal(Effect::Mint);
        Ok(WalletFaucetResult { tx })
    }

    async fn wallet_buy_bono(&self, p: &WalletBuyBonoParams) -> Result<WalletBuyBonoResult, RpcError> {
        let mut w = self.log("wallet.buyBono");
        if let Some(e) = w.script_buy.pop_front() {
            return Err(e);
        }
        if !w.wallet_open {
            return Err(remote(codes::WALLET_UNAVAILABLE, json!({ "reason": "not-open" })));
        }
        if p.amount != PRICE {
            return Err(rejected("wrong-amount"));
        }
        if w.has_leaf(&p.id, Plan::Paid) {
            return Ok(WalletBuyBonoResult::Included { block_height: w.block });
        }
        if let Some(clock) = &w.clock {
            clock.now.fetch_add(w.buy_delay_s, Ordering::SeqCst);
        }
        let tx = w.seal(Effect::Buy { id: p.id.clone() });
        Ok(WalletBuyBonoResult::Sealed { tx, expires_at: START * 1000 + 3_600_000 })
    }

    async fn wallet_release_purchase(
        &self,
        p: &WalletReleasePurchaseParams,
    ) -> Result<WalletReleasePurchaseResult, RpcError> {
        let mut w = self.log("wallet.releasePurchase");
        if let Some(e) = w.script_release.pop_front() {
            return Err(e);
        }
        w.released.push(p.id.clone());
        Ok(WalletReleasePurchaseResult { released: true })
    }
}

pub struct FakeRelayer(pub Shared);

impl Relayer for FakeRelayer {
    async fn reachable(&self) -> bool {
        let mut w = self.0.lock().unwrap();
        w.calls.push("reach".into());
        w.script_reachable.pop_front().unwrap_or(true)
    }

    async fn submit(&self, tx: &str) -> Result<Submitted, RelayError> {
        let gate = {
            let mut w = self.0.lock().unwrap();
            w.calls.push("relay".into());
            let head = w.head_ms();
            w.timeline.push(("relay", head));
            w.submit_gate.take()
        };
        if let Some(gate) = gate {
            gate.acquire().await.unwrap().forget();
        }
        let mut w = self.0.lock().unwrap();
        w.script_submit.pop_front().unwrap_or_else(|| Ok(Submitted::Ticket(tx.into())))
    }

    async fn status(&self, ticket: &str) -> Result<TicketState, RelayError> {
        let mut w = self.0.lock().unwrap();
        if let Some(scripted) = w.script_status.pop_front() {
            return scripted;
        }
        let effect = w.txs.remove(ticket).ok_or(RelayError::NotFound)?;
        let kind = match &effect {
            Effect::Mailbox { .. } => "mailbox",
            Effect::Alias { .. } => "alias",
            Effect::Buy { .. } => "buy",
            Effect::Mint => "mint",
        };
        if w.refuse_next.front() == Some(&kind) {
            w.refuse_next.pop_front();
            return Ok(TicketState::Done(RelayOutcome::Rejected));
        }
        let outcome = match (w.apply(effect), w.report_unknown) {
            (true, 0) => RelayOutcome::Included,
            (true, _) => {
                w.report_unknown -= 1;
                RelayOutcome::Unknown
            }
            (false, _) => RelayOutcome::Rejected,
        };
        Ok(TicketState::Done(outcome))
    }
}

pub struct FakeIssuer(pub Shared);

impl FakeIssuer {
    pub fn reply(w: &World, id: &str, plan: Plan, period: &str, state: IssueState) -> IssueReply {
        let seed = if w.forge_receipts { [9; 32] } else { ISSUER_SEED };
        let key = SigningKey::from_bytes(&seed);
        let (contract, idb) = (super::bytes32(CONTRACT).unwrap(), super::bytes32(id).unwrap());
        let period_byte = ["none", "monthly", "annual"].iter().position(|p| *p == period).unwrap() as u8;
        let signature = key.sign(&receipt_message(&contract, &idb, plan, period_byte, w.insert_by));
        IssueReply {
            id: id.into(),
            plan,
            state,
            receipt: Receipt {
                contract: CONTRACT.into(),
                period: period.into(),
                insert_by: w.insert_by,
                signature: hex::encode(signature.to_bytes()),
                public_key: hex::encode(key.verifying_key().to_bytes()),
            },
        }
    }

    pub fn fingerprint() -> [u8; 32] {
        Sha256::digest(SigningKey::from_bytes(&ISSUER_SEED).verifying_key().to_bytes()).into()
    }
}

fn issue_state(w: &mut World, id: &str) -> Option<IssueState> {
    let (plan, left) = *w.issuing.get(id)?;
    if left == 0 {
        w.issue(id, plan);
        return Some(IssueState::Issued);
    }
    w.issuing.insert(id.into(), (plan, left - 1));
    Some(IssueState::Pending)
}

impl Issuer for FakeIssuer {
    async fn request(&self, id: &str, request: &IssueRequest<'_>) -> Result<IssueReply, IssuerError> {
        let mut w = self.0.lock().unwrap();
        w.calls.push("issuer.request".into());
        if let Some(scripted) = w.script_issue.pop_front() {
            return scripted;
        }
        let delay = w.issue_delay;
        w.issuing.entry(id.into()).or_insert((request.plan(), delay));
        let state = issue_state(&mut w, id).unwrap();
        Ok(Self::reply(&w, id, request.plan(), request.receipt_period().unwrap_or("none"), state))
    }

    async fn status(&self, id: &str) -> Result<IssueReply, IssuerError> {
        let mut w = self.0.lock().unwrap();
        if let Some(scripted) = w.script_issue_status.pop_front() {
            return scripted;
        }
        let state = issue_state(&mut w, id).ok_or(IssuerError::NotFound)?;
        let plan = w.issuing[id].0;
        Ok(Self::reply(&w, id, plan, "none", state))
    }
}

/// Clock that advances on sleep; fixed randomness (`random`, 0 by default).
#[derive(Default)]
pub struct FakeEnv {
    pub now: AtomicI64,
    pub random: AtomicI64,
    pub slept: Mutex<Vec<Duration>>,
}

impl Env for FakeEnv {
    fn now(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
        self.slept.lock().unwrap().push(duration);
        self.now.fetch_add(duration.as_secs() as i64, Ordering::SeqCst);
        Box::pin(async {})
    }

    fn random_below(&self, bound: u64) -> u64 {
        (self.random.load(Ordering::SeqCst) as u64).min(bound.saturating_sub(1))
    }
}

/// A single seed for all tests (production Argon2id is slow, so it runs once).
pub fn keys() -> Arc<KeyManager> {
    static KEYS: OnceLock<(TempDir, Arc<KeyManager>)> = OnceLock::new();
    let (_, keys) = KEYS.get_or_init(|| {
        let dir = TempDir::new().unwrap();
        let phrase = format!("{} art", ["abandon"; 23].join(" "));
        let keys = crate::keys::restore(dir.path(), &phrase, "contraseña de test").unwrap();
        (dir, Arc::new(keys))
    });
    keys.clone()
}

pub fn config() -> OrchestratorConfig {
    OrchestratorConfig {
        network: "undeployed".into(),
        contract_address: CONTRACT.into(),
        mail_domain: "nightmail.local".into(),
        captcha_token: "captcha".into(),
        card_token: "card".into(),
        issuer_key: FakeIssuer::fingerprint(),
        // Absolute on every OS ("/tmp" is not on Windows and would give BadConfig).
        wallet_state_dir: std::env::temp_dir().join("wallet").to_string_lossy().into_owned(),
        retry: RetryPolicy::default(),
        // Every leaf covered by a checkpoint at once and no wait after it: the tests of the first use set their own.
        pacing: Pacing {
            max_polls: 20,
            checkpoint_leaves: 1,
            first_use_delay: (std::time::Duration::ZERO, std::time::Duration::ZERO),
            ..Pacing::default()
        },
    }
}

pub type Orch = Orchestrator<FakeChain, FakeIssuer, FakeRelayer>;

pub struct Harness {
    pub world: Shared,
    pub orch: Orch,
    pub env: Arc<FakeEnv>,
    pub store: Arc<LocalStore>,
    pub events: mpsc::UnboundedReceiver<super::OrchEvent>,
    _dir: TempDir,
}

impl Harness {
    pub fn calls(&self, method: &str) -> usize {
        self.world.lock().unwrap().calls.iter().filter(|c| *c == method).count()
    }

    pub fn progress(&mut self) -> Vec<Progress> {
        self.progress_events().into_iter().map(|e| e.progress).collect()
    }

    /// Progress events received (excluding `PendingChanged` and `Ended`).
    pub fn progress_events(&mut self) -> Vec<super::ProgressEvent> {
        std::iter::from_fn(|| self.events.try_recv().ok())
            .filter_map(|e| match e {
                super::OrchEvent::Progress(p) => Some(p),
                super::OrchEvent::PendingChanged | super::OrchEvent::KeyAlarm | super::OrchEvent::Ended(_) => None,
            })
            .collect()
    }
}

/// Orchestrator on a fresh profile (empty store) and the given world.
pub async fn harness_on(world: Shared, config: OrchestratorConfig) -> Harness {
    let dir = TempDir::new().unwrap();
    let scope = StoreScope::new("undeployed", CONTRACT).unwrap();
    let store = Arc::new(LocalStore::open(&dir.path().join("db"), &[5; 32], &scope).unwrap());
    let env = Arc::new(FakeEnv::default());
    env.now.store(START as i64, Ordering::SeqCst);
    world.lock().unwrap().clock = Some(env.clone());
    let (tx, events) = mpsc::unbounded_channel();
    let deps = Deps {
        chain: FakeChain(world.clone()),
        issuer: FakeIssuer(world.clone()),
        relayer: FakeRelayer(world.clone()),
        env: env.clone(),
        store: store.clone(),
        keys: keys(),
        config,
        events: Some(tx),
    };
    let orch = Orchestrator::start(deps).await.unwrap();
    Harness { world, orch, env, store, events, _dir: dir }
}

pub async fn harness() -> Harness {
    harness_on(world(), config()).await
}
