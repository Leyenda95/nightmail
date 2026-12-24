// `stamp.checkpoint` and `stamp.prove`: the send stamp of one delivery (contracts/src/SendStamp.compact).
// The proved call `sendStamp(ctx, root, day, period, eph, server)` says «I hold a bono of NightMailRegistry's `bonos`
// tree with root `root`, good in the registry's period `period`, and this is my send number k of day `day`, below my
// plan's quota», publishes its nullifier and carries the envelope it is for (`eph`, its ephemeral public key) and the
// mail server it is for (`server`). The mail server checks it off chain.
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
// - Only `stamp.checkpoint` reads the indexer: the core calls it on a schedule of its own, unrelated to
//   deliveries, and what it read (the checkpoint tree, the leaf positions below it, the period) stays in memory for
//   CHECKPOINT_MAX_AGE_MS. `stamp.prove` works on that and on the local proof server alone, so making a stamp right
//   after a delivery shows nothing to the indexer. Without a recent checkpoint it answers `no-checkpoint`.
// - The transaction's TTL is the end of `day` (UTC): the same for every stamp of that day, so it does not tell when the
//   proof was made.
// - Proved only on the local proof server (prover.ts: through net.ts, cancellable, no redirects, no retries), with the
//   same freshness rules as contract.proveCall for the state read. The bono secret is wiped at the end, as there.
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { CompiledContract } from '@midnight-ntwrk/compact-js';
import { createUnprovenCallTxFromInitialStates } from '@midnight-ntwrk/midnight-js-contracts';
import {
  CompactTypeBytes, CompactTypeMerkleTreeDigest, CompactTypeMerkleTreePath, ContractState,
} from '@midnight-ntwrk/compact-runtime';
import { NodeZkConfigProvider } from '@midnight-ntwrk/midnight-js-node-zk-config-provider';
import {
  SerializedContractState, SerializedLedgerParameters, SerializedZswapChainState,
} from '@midnight-ntwrk/midnight-js-types';
import { LedgerState, Transaction } from '@midnightntwrk/ledger-v9';
import {
  bonoPositions, type CallStates, CHECKPOINT_LEAVES, checkpointLeaves, ctx, idK, leaf, ledger, type Plan, registryPeriod,
  rootHex, stampServerId, toHex, treeOfFirst, uint,
} from '@nightmail/midnight';
import deploy from '../../../packages/midnight/stamp/deploy.json' with { type: 'json' };
import { AppError, codes } from './codes.ts';
import {
  b32, type ContractHandlerOptions, contractAddress, indexerGql, invalid, isObject, latestStates, MAX_INDEXER_RESPONSE_BYTES,
  minLeafCountOf, oneOf, PLANS, publicErrors, requireLeaves, requireTrustedRegistry, text,
} from './contract.ts';
import { indexerCircuits } from './egress.ts';
import { bytes, requireFresh, stage, withTtl } from './prove.ts';
import { proveTransaction } from './prover.ts';
import type { Handler, HandlerContext } from './rpc.ts';
import type { InitializeParams } from './protocol/InitializeParams.ts';
import type { StampCheckpointResult } from './protocol/StampCheckpointResult.ts';
import type { StampProblem } from './protocol/StampProblem.ts';
import type { StampProveResult } from './protocol/StampProveResult.ts';

/** SendStamp's one address, the same in every app and server (packages/midnight/stamp/deploy.json). */
export const STAMP_ADDRESS = 'd474cf11f638bb0e6751e4bd0560772d33234b640a5de3b2049ca68bd5563049';
/** SendStamp's network id: never on chain, so one fixed id whatever network the registry is on. */
export const STAMP_NETWORK = 'undeployed';
export { CHECKPOINT_LEAVES };
export const DAY_MS = 86_400_000;
/** Most send numbers a day (the paid plan's quota, `sendLimit` in the contract): anything above is invalid. */
const MAX_SEND_INDEX = 500;
/**
 * How long what `stamp.checkpoint` read serves `stamp.prove`. Longer than the core's longest pause between two
 * checkpoints, shorter than the time the mail server still takes a checkpoint root after a newer one appeared.
 */
export const CHECKPOINT_MAX_AGE_MS = 20 * 60_000;

const STAMP_DIR = fileURLToPath(new URL('../', import.meta.resolve('@nightmail/contracts/managed/stamp/contract/index.js')));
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
  // A file:// URL: a disk path is not an ESM specifier on Windows (`D:\…` reads as a URL scheme).
  const { Contract } = await import(pathToFileURL(`${STAMP_DIR}contract/index.js`).href);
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

/** What `stamp.checkpoint` read of a registry: its last checkpoint and its period. */
export type Checkpoint = {
  address: string;
  /** Leaves below the checkpoint. */
  leaves: number;
  root: { field: bigint };
  period: number;
  /** Leaf (hex) → position, for every leaf of the tree read (those at `leaves` or later are past the checkpoint). */
  positions: Map<string, number>;
  /** The path of the leaf at `position` against the checkpoint root. */
  pathOf: (position: number, leafBytes: Uint8Array) => unknown;
  /** When it was read (this device's monotonic clock, ms). */
  readAt: number;
};

/**
 * The last checkpoint of the registry in `state`, a tree of `leafCount` leaves: the tree of its first
 * `checkpointLeaves(leafCount)` leaves. Its root must be one the registry's tree had.
 */
export function checkpointOf(address: string, state: ContractState, positions: Map<string, number>, leafCount: number, readAt: number): Checkpoint {
  const leaves = checkpointLeaves(leafCount);
  const tree = treeOfFirst(state, leaves);
  const root = { field: 0n };
  if (leaves > 0) {
    const digest = PATH_ROOT(tree);
    const history = [...(ledger(state.data).bonos.history() as unknown as Iterable<{ field: bigint }>)];
    if (!history.some((r) => r.field === digest)) throw new Error('bonos: the checkpoint root is not one of the tree');
    root.field = digest;
  }
  const pathOf = (position: number, leafBytes: Uint8Array) =>
    PATH.fromValue(tree.pathForLeaf(BigInt(position), { value: BYTES32.toValue(leafBytes), alignment: BYTES32.alignment() }).value);
  return { address, leaves, root, period: registryPeriod(state), positions, pathOf, readAt };
}

const PATH_ROOT = (tree: ReturnType<typeof treeOfFirst>): bigint => CompactTypeMerkleTreeDigest.fromValue(tree.root()!.value).field;

// --- stamp.checkpoint ----------------------------------------------------------------------------------------------

type Options = Required<ContractHandlerOptions>;

async function readCheckpoint(init: InitializeParams, params: unknown, context: HandlerContext, options: Options): Promise<Checkpoint> {
  if (!isObject(params)) throw invalid();
  const address = contractAddress(params);
  const minLeafCount = minLeafCountOf(params);
  stage(context, 'reading-state');
  // On a circuit of its own: the indexer cannot tie one checkpoint read to another, nor to anything else.
  const circuit = indexerCircuits.once('checkpoint');
  let states: CallStates;
  try {
    states = await latestStates(indexerGql(init.endpoints.indexer, context.signal, options.maxIndexerResponseBytes, circuit), address);
  } finally {
    circuit.close();
  }
  requireFresh(states.blockTimestamp);
  const { positions, leafCount } = bonoPositions(states.state);
  requireLeaves(leafCount, minLeafCount, states.blockTimestamp);
  requireTrustedRegistry(states, address, options.log);
  return checkpointOf(address, states.state, positions, leafCount, performance.now());
}

// --- stamp.prove ---------------------------------------------------------------------------------------------------

/** Each contract assert of sendStamp. */
const PROBLEMS: Record<string, StampProblem> = {
  'Not a bono': 'not-a-bono',
  'Bono expired': 'expired',
  'No sends left': 'no-sends-left',
};

async function proveStamp(init: InitializeParams, params: unknown, context: HandlerContext, options: Options, held: Checkpoint | undefined): Promise<StampProveResult> {
  const seen: Uint8Array[] = [];
  try {
    if (!isObject(params) || !isObject(params.witnesses)) throw invalid();
    const address = contractAddress(params);
    const w = params.witnesses;
    const s = b32(w.s, 's');
    seen.push(s);
    const bono: Bono = { s, k: uint(w.k, 32, 'k'), plan: oneOf(PLANS, w.plan, 'plan'), validUntil: uint(w.validUntil, 32, 'validUntil') };
    const day = Number(uint(params.day, 32, 'day'));
    const sendIndex = uint(params.sendIndex, 32, 'sendIndex');
    const eph = b32(params.eph, 'eph');
    const server = stampServerId(text(params.mailDomain, 'mailDomain'));
    if (sendIndex >= MAX_SEND_INDEX) throw rejected('no-sends-left');
    const stamp = await fixedStamp();
    if (!held || held.address !== address || performance.now() - held.readAt > CHECKPOINT_MAX_AGE_MS) throw rejected('no-checkpoint');

    stage(context, 'building');
    const c = ctx(address);
    const leafBytes = leaf(c, idK(c, bono.s, bono.k), bono.plan, bono.validUntil);
    const position = held.positions.get(toHex(leafBytes));
    if (position === undefined) throw rejected('not-a-bono');
    if (position >= held.leaves) throw rejected('checkpoint-pending');
    if (BigInt(held.period) > bono.validUntil) throw rejected('expired');
    const path = held.pathOf(position, leafBytes);
    const unproven = await build(stamp, [c, held.root, BigInt(day), BigInt(held.period), eph, server], { bono, sendIndex, path }, day);
    stage(context, 'proving');
    const log = (message: string) => options.log(`stamp.prove: ${message}`);
    const tx = await proveTransaction(unproven, stamp.contract.zk, { origin: init.endpoints.proofServer, signal: context.signal, log });
    return { tx: toHex(tx), root: rootHex(held.root.field), period: held.period };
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
  /** What the last `stamp.checkpoint` read: memory only, replaced by each one. */
  let held: Checkpoint | undefined;
  const options = { maxIndexerResponseBytes, log };
  return {
    'stamp.checkpoint': async (params, context) => publicErrors(async (): Promise<StampCheckpointResult> => {
      held = await readCheckpoint(initialized(), params, context, options);
      return { root: rootHex(held.root.field), period: held.period, leaves: held.leaves };
    }),
    'stamp.prove': async (params, context) => publicErrors(async () => proveStamp(initialized(), params, context, options, held)),
  };
}
