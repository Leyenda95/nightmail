// NightMail send stamp verifier: checks a `sendStamp` call of the fixed SendStamp deployment
// (contracts/src/SendStamp.compact, packages/midnight/stamp/deploy.json) off chain and returns its public values.
//
// A stamp is the serialized, unsigned transaction of the call `sendStamp(ctx, root, day, period, eph, server)`,
// proved by the sender's app. Nothing is applied: the server only reads the call's public transcript, which is the
// write `stamp = StampPublic { ctx, root, day, nul, period, eph, server }`, and checks the proof binds it. The
// checks, cheapest first:
//   1. size and deserialization (a tagged `Transaction<Signature, Proof, PreBinding>`);
//   2. shape: the fixed network id, no Zswap offers, one intent with no unshielded offers nor DUST actions, one action
//      which is a call to the fixed address's `sendStamp`, a guaranteed transcript and no fallible one;
//   3. the transcript is EXACTLY the three operations the compiled contract emits for that write (push key 0, push
//      the StampPublic cell, ins), rebuilt here from the values it carries, so nothing else can hide in it;
//   4. the TTL is the end of day `day` (UTC), the same for everyone, so it does not tell when the proof was made;
//   5. (verify only) `well_formed` with proof verification against the fixed ledger state, which holds the verifier
//      key, at block time TTL - 1 s. This is the only expensive step (~5 ms).
// What is left to the caller (it needs the time, the registry, the envelope and the database): whether `day` is
// acceptable, `ctx` is the registry's, `root` a recent checkpoint root of its `bonos` tree, `period` the registry's,
// `eph` the ephemeral key of the envelope delivered, `server` this server's identity, and `nul` unused.
//
// The deployment is pinned in this binary: the address and the hash of the ledger state, which holds
// the verifier key. A deploy file that is not that one is refused, and `self_test` proves at start that a real
// stamp verifies and a tampered one does not, so a build without proof verification cannot go unnoticed.
use base_crypto::fab::{AlignedValue, Alignment, AlignmentAtom, AlignmentSegment, Value, ValueAtom};
use base_crypto::hash::persistent_hash;
use base_crypto::time::Timestamp;
use ledger::structure::{ContractAction, LedgerState, ProofMarker, Signature, Transaction};
use ledger::verify::WellFormedStrictness;
use onchain_runtime::ops::Op;
use onchain_runtime::result_mode::ResultModeVerify;
use onchain_runtime::state::{AlignedValueChecked, StateValue};
use serialize::tagged_deserialize;
use storage::arena::Sp;
use storage::db::InMemoryDB;
use transient_crypto::commitment::PedersenRandomness;

pub type Stamp = Transaction<Signature, ProofMarker, PedersenRandomness, InMemoryDB>;

/** Largest stamp accepted, in bytes (a real one is about 5.9 KB). */
pub const MAX_STAMP_BYTES: usize = 12 * 1024;
/** The circuit called. */
pub const ENTRY_POINT: &[u8] = b"sendStamp";
const DAY_SECS: u64 = 86_400;
/** The fixed deployment's address (packages/midnight/stamp/deploy.json). Changes only with SendStamp.compact. */
pub const PINNED_ADDRESS: &str = "d474cf11f638bb0e6751e4bd0560772d33234b640a5de3b2049ca68bd5563049";
/** SHA-256 of the deployment's serialized ledger state: it holds the verifier key the proofs are checked with. */
pub const PINNED_STATE_SHA256: &str = "43247e0a718bfb67d3660d57603852079bd1fe949eb2ec1675e62654937f0d42";
/** A real stamp of the pinned deployment (tests/fixtures/valid-0.bin), for `self_test`. Valid for ever: a stamp is
 * checked at its own day, not at the current time. */
const SELF_TEST_STAMP: &[u8] = include_bytes!("selftest.bin");

/** The stamp's public values. `root` is the field element as 64 hex digits, most significant first. */
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StampPublic {
    pub ctx: String,
    pub root: String,
    pub day: u32,
    pub nul: String,
    /** The registry period the bono was shown not to be expired at. */
    pub period: u32,
    /** The ephemeral public key of the one envelope the stamp is for. */
    pub eph: String,
    /** The identity of the one mail server the stamp is for (`serverId` of its mail domain). */
    pub server: String,
}

/** Why a stamp is refused. Short fixed codes: they reach the server's debug log only. */
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Size,
    Deserialize,
    Shape,
    Transcript,
    Ttl,
    Proof,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::Size => "size",
            Refusal::Deserialize => "deserialize",
            Refusal::Shape => "shape",
            Refusal::Transcript => "transcript",
            Refusal::Ttl => "ttl",
            Refusal::Proof => "proof",
        }
    }
}

/** The fixed SendStamp deployment: its address, network id and the ledger state holding its verifier key. */
pub struct Verifier {
    address: [u8; 32],
    network: String,
    state: LedgerState<InMemoryDB>,
}

#[derive(serde::Deserialize)]
struct DeployFile {
    network: String,
    address: String,
    #[serde(rename = "ledgerState")]
    ledger_state: String,
}

impl Verifier {
    /** From packages/midnight/stamp/deploy.json, which must be the deployment pinned in this binary. */
    pub fn from_deploy_json(json: &str) -> Result<Verifier, String> {
        let file: DeployFile = serde_json::from_str(json).map_err(|e| format!("deploy file: {e}"))?;
        if file.address != PINNED_ADDRESS {
            return Err(format!("deploy file: address {} is not the pinned {PINNED_ADDRESS}", file.address));
        }
        let state = hex::decode(&file.ledger_state).map_err(|_| "deploy file: bad ledgerState")?;
        let found = hex::encode(persistent_hash(&state).0);
        if found != PINNED_STATE_SHA256 {
            return Err(format!("deploy file: ledger state {found} is not the pinned {PINNED_STATE_SHA256}"));
        }
        Verifier::from_any_deploy_json(json)
    }

    /** From a deploy file that need not be the pinned one (tests). Checks the state holds `sendStamp` at its address. */
    pub fn from_any_deploy_json(json: &str) -> Result<Verifier, String> {
        let file: DeployFile = serde_json::from_str(json).map_err(|e| format!("deploy file: {e}"))?;
        let address: [u8; 32] = hex::decode(&file.address)
            .ok()
            .and_then(|a| a.try_into().ok())
            .ok_or("deploy file: bad address")?;
        let bytes = hex::decode(&file.ledger_state).map_err(|_| "deploy file: bad ledgerState")?;
        let state: LedgerState<InMemoryDB> =
            tagged_deserialize(&bytes[..]).map_err(|e| format!("deploy file: ledger state: {e}"))?;
        let contract = state
            .index(coin_structure::contract::ContractAddress(base_crypto::hash::HashOutput(address)))
            .ok_or("deploy file: no contract at its address")?;
        if contract.operations.get(&ENTRY_POINT.to_vec().into()).is_none() {
            return Err("deploy file: no sendStamp operation".into());
        }
        Ok(Verifier { address, network: file.network, state })
    }

    /**
     * Proves this build really verifies proofs: the embedded real stamp must verify, and the same
     * stamp with one proof byte changed, or with its nullifier changed, must be refused as a bad proof.
     */
    pub fn self_test(&self) -> Result<(), String> {
        let public = self.verify(SELF_TEST_STAMP).map_err(|r| format!("self test: the real stamp is refused ({})", r.code()))?;
        let mut forged = SELF_TEST_STAMP.to_vec();
        forged[SELF_TEST_STAMP.len() / 2] ^= 1;
        if self.verify(&forged) != Err(Refusal::Proof) {
            return Err("self test: a stamp with a changed proof byte is not refused as a bad proof".into());
        }
        let nul = hex::decode(&public.nul).map_err(|_| "self test: nullifier")?;
        let at = SELF_TEST_STAMP.windows(nul.len()).position(|w| w == nul).ok_or("self test: nullifier not in the stamp")?;
        let mut forged = SELF_TEST_STAMP.to_vec();
        forged[at + 5] ^= 1;
        if self.verify(&forged) != Err(Refusal::Proof) {
            return Err("self test: a stamp with a changed nullifier is not refused as a bad proof".into());
        }
        Ok(())
    }

    /** Checks 1-4 (no proof): the public values of a well-shaped stamp. */
    pub fn inspect(&self, bytes: &[u8]) -> Result<StampPublic, Refusal> {
        self.parse(bytes).map(|(_, public)| public)
    }

    /** Checks 1-5: the public values of a stamp whose proof is valid. */
    pub fn verify(&self, bytes: &[u8]) -> Result<StampPublic, Refusal> {
        let (tx, public) = self.parse(bytes)?;
        let mut strict = WellFormedStrictness::default();
        strict.enforce_balancing = false; // a stamp pays no fee: it never goes on chain
        let tblock = Timestamp::from_secs(end_of_day(public.day) - 1);
        tx.well_formed(&self.state, strict, tblock).map_err(|_| Refusal::Proof)?;
        Ok(public)
    }

    fn parse(&self, bytes: &[u8]) -> Result<(Stamp, StampPublic), Refusal> {
        if bytes.is_empty() || bytes.len() > MAX_STAMP_BYTES {
            return Err(Refusal::Size);
        }
        let tx: Stamp = tagged_deserialize(bytes).map_err(|_| Refusal::Deserialize)?;
        let public = {
            let Transaction::Standard(stx) = &tx else { return Err(Refusal::Shape) };
            if stx.network_id != self.network || stx.guaranteed_coins.is_some() || stx.fallible_coins.size() != 0 {
                return Err(Refusal::Shape);
            }
            let intents: Vec<_> = stx.intents.iter().collect();
            let [entry] = intents.as_slice() else { return Err(Refusal::Shape) };
            let intent = &entry.1;
            if intent.guaranteed_unshielded_offer.is_some()
                || intent.fallible_unshielded_offer.is_some()
                || intent.dust_actions.is_some()
            {
                return Err(Refusal::Shape);
            }
            let actions: Vec<_> = intent.actions.iter().collect();
            let [action] = actions.as_slice() else { return Err(Refusal::Shape) };
            let ContractAction::Call(call) = &**action else { return Err(Refusal::Shape) };
            if call.address.0.0 != self.address || call.entry_point.0 != ENTRY_POINT || call.fallible_transcript.is_some() {
                return Err(Refusal::Shape);
            }
            let transcript = call.guaranteed_transcript.as_ref().ok_or(Refusal::Shape)?;
            let program: Vec<Op<ResultModeVerify, InMemoryDB>> = transcript.program.iter().map(|op| (*op).clone()).collect();
            let public = read_program(&program)?;
            if intent.ttl.to_secs() != end_of_day(public.day) {
                return Err(Refusal::Ttl);
            }
            public
        };
        Ok((tx, public))
    }
}

/** End of day `day` (UTC) in Unix seconds: the fixed TTL of its stamps. */
pub fn end_of_day(day: u32) -> u64 {
    (u64::from(day) + 1) * DAY_SECS
}

/** StampPublic's alignment: ctx Bytes<32>, root (MerkleTreeDigest) Field, day Uint<32>, nul Bytes<32>, period
 * Uint<32>, eph Bytes<32>, server Bytes<32>. */
fn stamp_alignment() -> Alignment {
    Alignment(vec![
        AlignmentSegment::Atom(AlignmentAtom::Bytes { length: 32 }),
        AlignmentSegment::Atom(AlignmentAtom::Field),
        AlignmentSegment::Atom(AlignmentAtom::Bytes { length: 4 }),
        AlignmentSegment::Atom(AlignmentAtom::Bytes { length: 32 }),
        AlignmentSegment::Atom(AlignmentAtom::Bytes { length: 4 }),
        AlignmentSegment::Atom(AlignmentAtom::Bytes { length: 32 }),
        AlignmentSegment::Atom(AlignmentAtom::Bytes { length: 32 }),
    ])
}

/** An atom (little endian, trailing zeros trimmed) as `N` bytes; None if longer. */
fn atom_bytes<const N: usize>(atom: &ValueAtom) -> Option<[u8; N]> {
    if atom.0.len() > N {
        return None;
    }
    let mut out = [0u8; N];
    out[..atom.0.len()].copy_from_slice(&atom.0);
    Some(out)
}

/** The program the contract emits for `stamp = value`: push key 0 (field 0), push the cell, insert. */
fn expected_program(value: AlignedValueChecked) -> Vec<Op<ResultModeVerify, InMemoryDB>> {
    vec![
        Op::Push { storage: false, value: StateValue::Cell(Sp::new(AlignedValueChecked::from(0u8))) },
        Op::Push { storage: true, value: StateValue::Cell(Sp::new(value)) },
        Op::Ins { cached: false, n: 1 },
    ]
}

/** The public values of the program, which must be exactly the one the contract emits for them. */
fn read_program(program: &[Op<ResultModeVerify, InMemoryDB>]) -> Result<StampPublic, Refusal> {
    let [_, Op::Push { storage: true, value: StateValue::Cell(cell) }, _] = program else {
        return Err(Refusal::Transcript);
    };
    let aligned = AlignedValue::from((**cell).clone());
    if aligned.alignment != stamp_alignment() {
        return Err(Refusal::Transcript);
    }
    let [ctx, root, day, nul, period, eph, server] = aligned.value.0.as_slice() else { return Err(Refusal::Transcript) };
    let ctx = atom_bytes::<32>(ctx).ok_or(Refusal::Transcript)?;
    let mut root_be = atom_bytes::<32>(root).ok_or(Refusal::Transcript)?;
    root_be.reverse();
    let day = u32::from_le_bytes(atom_bytes::<4>(day).ok_or(Refusal::Transcript)?);
    let nul = atom_bytes::<32>(nul).ok_or(Refusal::Transcript)?;
    let period = u32::from_le_bytes(atom_bytes::<4>(period).ok_or(Refusal::Transcript)?);
    let eph = atom_bytes::<32>(eph).ok_or(Refusal::Transcript)?;
    let server = atom_bytes::<32>(server).ok_or(Refusal::Transcript)?;
    // Rebuilt from the values read, normalized: any other encoding of them, or any extra operation, differs.
    let rebuilt = AlignedValue {
        value: Value(
            [ctx.to_vec(), root.0.clone(), day.to_le_bytes().to_vec(), nul.to_vec(), period.to_le_bytes().to_vec(), eph.to_vec(), server.to_vec()]
                .map(|b| ValueAtom(b).normalize())
                .to_vec(),
        ),
        alignment: stamp_alignment(),
    };
    let rebuilt = AlignedValueChecked::try_from(rebuilt).map_err(|_| Refusal::Transcript)?;
    if program != expected_program(rebuilt).as_slice() {
        return Err(Refusal::Transcript);
    }
    Ok(StampPublic {
        ctx: hex::encode(ctx),
        root: hex::encode(root_be),
        day,
        nul: hex::encode(nul),
        period,
        eph: hex::encode(eph),
        server: hex::encode(server),
    })
}
