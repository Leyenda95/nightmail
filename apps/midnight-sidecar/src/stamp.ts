// `stamp.prove`: the send stamp of one delivery (contracts/src/SendStamp.compact). The proved call
// `sendStamp(ctx, root, day)` says «I hold a bono of NightMailRegistry's `bonos` tree with root `root`, and this is my
// send number k of day `day`, below my plan's quota», and publishes its nullifier. The mail server checks it off chain.
//
// - SendStamp is never on chain. Its address and state are the fixed ones of packages/midnight/stamp/deploy.json
//   (built once by scripts/stamp-deploy.ts), checked here against STAMP_ADDRESS and the compiled verifier key: a
//   per-user address would let the server link that user's stamps, so nothing else is ever used.
// - The root is a «checkpoint», never the current one: the root the tree had with its first `m` leaves, `m` the
//   largest multiple of CHECKPOINT_LEAVES not above the leaf count. Every app picks the same root for every bono below
//   `m`, whatever the moment, so the root does not date the stamp nor single out who just got a bono. A bono at or past
//   `m` gets CALL_REJECTED `checkpoint-pending` (the core delivers without a stamp until its group fills). The
//   checkpoint tree is rebuilt from the leaves of the state read (the same stored leaves, so the same hashes) and its
//   root must be one of `bonos.history()`, the roots the registry itself had.
// - The transaction's TTL is the end of `day` (UTC): the same for every stamp of that day, so it does not tell when the
//   proof was made.
// - Proved only on the local proof server (prover.ts: through net.ts, cancellable, no redirects, no retries), with the
//   same freshness rules as contract.proveCall. The bono secret is wiped at the end, as there.
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { CompiledContract } from '@midnight-ntwrk/compact-js';
import { createUnprovenCallTxFromInitialStates } from '@midnight-ntwrk/midnight-js-contracts';
import {
  CompactTypeBytes, CompactTypeMerkleTreeDigest, CompactTypeMerkleTreePath, ContractState, StateValue,
} from '@midnight-ntwrk/compact-runtime';
import { NodeZkConfigProvider } from '@midnight-ntwrk/midnight-js-node-zk-config-provider';
import {
  SerializedContractState, SerializedLedgerParameters, SerializedZswapChainState,
} from '@midnight-ntwrk/midnight-js-types';
import { LedgerState, Transaction } from '@midnightntwrk/ledger-v9';
import {
  bonoPositions, type CallStates, ctx, idK, leaf, ledger, type Plan, toHex, uint,
} from '@nightmail/midnight';
import deploy from '../../../packages/midnight/stamp/deploy.json' with { type: 'json' };
import { AppError, codes } from './codes.ts';
import {
  b32, type ContractHandlerOptions, contractAddress, indexerGql, invalid, isObject, latestStates, MAX_INDEXER_RESPONSE_BYTES,
  minLeafCountOf, oneOf, PLANS, publicErrors, requireLeaves,
} from './contract.ts';
import { bytes, requireFresh, stage, withTtl } from './prove.ts';
import { proveTransaction } from './prover.ts';
import type { Handler, HandlerContext } from './rpc.ts';
import type { InitializeParams } from './protocol/InitializeParams.ts';
import type { StampProblem } from './protocol/StampProblem.ts';
import type { StampProveResult } from './protocol/StampProveResult.ts';

/** SendStamp's one address, the same in every app and server (packages/midnight/stamp/deploy.json). */
export const STAMP_ADDRESS = '8d6b98da4229b560891d3397990094b6467523a631894c35a3b1b0fe03caaf66';
/** SendStamp's network id: never on chain, so one fixed id whatever network the registry is on. */
export const STAMP_NETWORK = 'undeployed';
/** The checkpoint step: a checkpoint root is the root of the first multiple of this many leaves. */
export const CHECKPOINT_LEAVES = 16;
export const DAY_MS = 86_400_000;
/** Most send numbers a day (the paid plan's quota, `sendLimit` in the contract): anything above is invalid. */
const MAX_SEND_INDEX = 1000;

const STAMP_DIR = fileURLToPath(new URL('../', import.meta.resolve('@nightmail/contracts/managed/stamp/contract/index.js')));
/** `bonos` in the registry's state: field 3, and the tree in its slot 0 (as packages/midnight's bonoPositions). */
const BONOS_TREE = [3, 0] as const;
const HEIGHT = 20;
const BYTES32 = new CompactTypeBytes(32);
const PATH = new CompactTypeMerkleTreePath(HEIGHT, BYTES32);

/** The transaction's expiry: the end of `day` (UTC), the same for every stamp of that day. */
export const stampTtl = (day: number): Date => new Date((day + 1) * DAY_MS);

// --- The fixed SendStamp ---------------------------------------------------------------------------------------

type Bono = { s: Uint8Array; k: bigint; plan: Plan; validUntil: bigint };
/** Private state of a sendStamp call: the bono, the send number and the path already computed against the root. */
type PrivateState = { bono: Bono; sendIndex: bigint; path: unknown };

const witnesses = {
  bonoSecret: ({ privateState: p }: { privateState: PrivateState }) => [p, p.bono.s],
  bonoLeafIndex: ({ privateState: p }: { privateState: PrivateState }) => [p, p.bono.k],
  bonoPlan: ({ privateState: p }: { privateState: PrivateState }) => [p, p.bono.plan],
  bonoValidUntil: ({ privateState: p }: { privateState: PrivateState }) => [p, p.bono.validUntil],
  sendIndex: ({ privateState: p }: { privateState: PrivateState }) => [p, p.sendIndex],
  bonoPath: ({ privateState: p }: { privateState: PrivateState }) => [p, p.path],
};

type Fixed = { contract: { compiled: unknown; zk: NodeZkConfigProvider<string> }; states: Omit<CallStates, 'blockHeight' | 'blockHash' | 'blockTimestamp'> };
let fixed: Fixed | undefined;

/**
 * The compiled SendStamp and its fixed state, checked once: the address must be STAMP_ADDRESS, the network
 * STAMP_NETWORK, and the verifier key in that state (and its recorded hash) the compiled one. Anything else is
 * CONTRACT_MISMATCH: the app was packaged with another SendStamp, and no stamp is made.
 */
export async function fixedStamp(): Promise<Fixed> {
  if (fixed) return fixed;
  const mismatch = () => new AppError(codes.CONTRACT_MISMATCH, 'Contract version mismatch');
  if (deploy.address !== STAMP_ADDRESS || deploy.network !== STAMP_NETWORK) throw mismatch();
  const verifier = readFileSync(`${STAMP_DIR}keys/sendStamp.verifier`);
  if (createHash('sha256').update(verifier).digest('hex') !== deploy.verifierSha256) throw mismatch();
  const ledgerState = LedgerState.deserialize(Buffer.from(deploy.ledgerState, 'hex'));
  const inLedger = ledgerState.index(STAMP_ADDRESS as never);
  const state = ContractState.deserialize(Buffer.from(deploy.contractState, 'hex'));
  const key = state.operation('sendStamp')?.verifierKey;
  if (!inLedger || toHex(inLedger.serialize()) !== deploy.contractState || !key || !verifier.equals(key)) throw mismatch();
  const { Contract } = await import(`${STAMP_DIR}contract/index.js`);
  const compiled = CompiledContract.make('stamp', Contract).pipe(
    CompiledContract.withWitnesses(witnesses as never),
    CompiledContract.withCompiledFileAssets(STAMP_DIR),
  );
  fixed = {
    contract: { compiled, zk: new NodeZkConfigProvider<string>(STAMP_DIR) },
    states: {
      state,
      zswapState: toHex(ledgerState.zswap.serialize()),
      ledgerParameters: toHex(ledgerState.parameters.serialize()),
    },
  };
  return fixed;
}

// --- The checkpoint ----------------------------------------------------------------------------------------------

const rejected = (reason: StampProblem) => new AppError(codes.CALL_REJECTED, 'Call rejected', { reason });

/** The leaves of the registry's `bonos` tree, by position, as stored (they were inserted already hashed). */
function treeOf(state: ContractState) {
  const tree = BONOS_TREE.reduce((value, i) => value.asArray()![i]!, state.data.state).encode();
  if (tree.tag !== 'boundedMerkleTree') throw new Error('bonos: not a tree');
  return tree.content;
}

/**
 * The checkpoint of a tree of `leafCount` leaves for the leaf at `position`: its root and that leaf's path against it.
 * `checkpoint-pending` if the leaf is not below the checkpoint. The root must be one the registry's tree had.
 */
export function checkpoint(state: ContractState, position: number, leafCount: number, leafBytes: Uint8Array) {
  const m = Math.floor(leafCount / CHECKPOINT_LEAVES) * CHECKPOINT_LEAVES;
  if (position >= m) throw rejected('checkpoint-pending');
  const [height, leaves] = treeOf(state);
  const first = new Map([...leaves].filter(([at]) => at < BigInt(m)));
  const tree = StateValue.decode({ tag: 'boundedMerkleTree', content: [height, first] }).asBoundedMerkleTree()!.rehash();
  const root = CompactTypeMerkleTreeDigest.fromValue(tree.root()!.value);
  const history = [...(ledger(state.data).bonos.history() as unknown as Iterable<{ field: bigint }>)];
  if (!history.some((r) => r.field === root.field)) throw new Error('bonos: the checkpoint root is not one of the tree');
  const path = PATH.fromValue(tree.pathForLeaf(BigInt(position), { value: BYTES32.toValue(leafBytes), alignment: BYTES32.alignment() }).value);
  return { root, path };
}

// --- stamp.prove ---------------------------------------------------------------------------------------------------

/** Each contract assert of sendStamp. */
const PROBLEMS: Record<string, StampProblem> = {
  'Not a bono': 'not-a-bono',
  'No sends left': 'no-sends-left',
};

type Options = Required<ContractHandlerOptions>;

async function proveStamp(init: InitializeParams, params: unknown, context: HandlerContext, options: Options): Promise<StampProveResult> {
  const seen: Uint8Array[] = [];
  try {
    if (!isObject(params) || !isObject(params.witnesses)) throw invalid();
    const address = contractAddress(params);
    const minLeafCount = minLeafCountOf(params);
    const w = params.witnesses;
    const s = b32(w.s, 's');
    seen.push(s);
    const bono: Bono = { s, k: uint(w.k, 32, 'k'), plan: oneOf(PLANS, w.plan, 'plan'), validUntil: uint(w.validUntil, 32, 'validUntil') };
    const day = Number(uint(params.day, 32, 'day'));
    const sendIndex = uint(params.sendIndex, 32, 'sendIndex');
    if (sendIndex >= MAX_SEND_INDEX) throw rejected('no-sends-left');
    const stamp = await fixedStamp();

    stage(context, 'reading-state');
    const states = await latestStates(indexerGql(init.endpoints.indexer, context.signal, options.maxIndexerResponseBytes), address);
    requireFresh(states.blockTimestamp);
    stage(context, 'building');
    const { positions, leafCount } = bonoPositions(states.state);
    requireLeaves(leafCount, minLeafCount, states.blockTimestamp);
    const c = ctx(address);
    const leafBytes = leaf(c, idK(c, bono.s, bono.k), bono.plan, bono.validUntil);
    const position = positions.get(toHex(leafBytes));
    if (position === undefined) throw rejected('not-a-bono');
    const { root, path } = checkpoint(states.state, position, leafCount, leafBytes);
    const unproven = await build(stamp, [c, root, BigInt(day)], { bono, sendIndex, path }, day);
    stage(context, 'proving');
    const log = (message: string) => options.log(`stamp.prove: ${message}`);
    const tx = await proveTransaction(unproven, stamp.contract.zk, { origin: init.endpoints.proofServer, signal: context.signal, log });
    return { tx: toHex(tx) };
  } finally {
    for (const bytes of seen) bytes.fill(0);
  }
}

/** No wallet: the same zero keys as contract.proveCall (the circuit neither makes nor spends coins). */
const NO_WALLET_KEY = '0'.repeat(64);

/**
 * Runs sendStamp locally against the fixed SendStamp state and returns the unproven transaction with its TTL set. A
 * failing assert is CALL_REJECTED with its StampProblem.
 */
async function build(stamp: Fixed, args: unknown[], privateState: PrivateState, day: number) {
  const options = {
    compiledContract: stamp.contract.compiled,
    contractAddress: STAMP_ADDRESS,
    circuitId: 'sendStamp',
    args,
    coinPublicKey: NO_WALLET_KEY,
    initialContractState: SerializedContractState.fromBytes('v9', stamp.states.state.serialize()),
    initialZswapChainState: SerializedZswapChainState.fromBytes('v9', bytes(stamp.states.zswapState)),
    ledgerParameters: SerializedLedgerParameters.fromBytes('v9', bytes(stamp.states.ledgerParameters)),
    // Whatever ttl midnight-js computes (from the local clock) is overwritten by withTtl.
    config: { networkId: STAMP_NETWORK, ttlSeconds: 1800 },
    initialPrivateState: privateState,
  };
  let built;
  try {
    built = await createUnprovenCallTxFromInitialStates(stamp.contract.zk, options as never, NO_WALLET_KEY);
  } catch (e) {
    const failed = e instanceof Error ? /^failed assert: (.*)$/.exec(e.message)?.[1] : undefined;
    if (failed === undefined) throw e;
    throw rejected(Object.hasOwn(PROBLEMS, failed) ? PROBLEMS[failed] : 'other');
  }
  return withTtl(built.private.unprovenTx.deserialize({ v9: Transaction }), stampTtl(day));
}

export function stampHandlers(
  initialized: () => InitializeParams,
  { maxIndexerResponseBytes = MAX_INDEXER_RESPONSE_BYTES, log = () => {} }: ContractHandlerOptions = {},
): Record<string, Handler> {
  return {
    'stamp.prove': async (params, context) =>
      publicErrors(async () => proveStamp(initialized(), params, context, { maxIndexerResponseBytes, log })),
  };
}
