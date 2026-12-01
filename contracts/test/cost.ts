// Cost of a call's public transcript against the guaranteed budget, the way midnight-js splits it.
// midnight-js (and our sidecar) call the ledger's `partitionTranscripts` with the chain's
// LedgerParameters: the transcript goes to the guaranteed part only if its gas (times 1.2) plus the
// application overhead fits what is left of max(time_to_dismiss_per_byte * size, min_time_to_dismiss)
// after the validation of the rest of the transaction. The relayer only relays guaranteed-only calls.
//
// The ledger does not expose that budget, so it is measured: cheap read-only padding (`dup 0; idx 0;
// pop`, an uncached read of the state root) is prepended until the call stops fitting. The padding
// adds ~20 bytes per step, which only raises the allowance when the transaction is above
// min_time_to_dismiss / time_to_dismiss_per_byte (7.5 kB on devnet); ours are below, so the measured
// budget is the exact budget, up to one padding step (~0.2 ms).
import { readFileSync } from 'node:fs';
import * as ledger from '@midnightntwrk/ledger-v9';
import { CompactTypeBytes, StateMap, StateValue } from '@midnight-ntwrk/compact-runtime';
import { createHash } from 'node:crypto';
import { rand as randomBytes } from './sim.ts';

/**
 * The cost model and limits of the local devnet chain (fixtures/devnet-ledger-parameters.json, with
 * the block it was read from). Much heavier than `initialParameters()`: state writes and reads cost
 * 2-3x more, and the per-write state bookkeeping (update/gc of the reference-count map) dominates.
 */
export const devnetParams = (): any => ledger.LedgerParameters.deserialize(Buffer.from(
  JSON.parse(readFileSync(new URL('./fixtures/devnet-ledger-parameters.json', import.meta.url), 'utf8')).ledgerParameters, 'hex'));
export const initialParams = (): any => ledger.LedgerParameters.initialParameters();

/** Ledger QueryContext built from the one the runtime leaves in the call trace. */
function ledgerContext(runtimeContext: any): any {
  const q: any = new ledger.QueryContext(
    new ledger.ChargedState(ledger.StateValue.decode(runtimeContext.state.state.encode())), runtimeContext.address);
  q.block = runtimeContext.block;
  q.effects = runtimeContext.effects;
  return q;
}

/** The last call of an executed circuit: its initial context (fresh each time) and transcript. */
export function callOf(executed: any) {
  const call = executed.context.callProofDataTrace.at(-1);
  const context = () => [...call.finalQueryContext.comIndices]
    .reduce((q: any, [commitment, index]: [string, bigint]) => q.insertCommitment(commitment, index), ledgerContext(call.initialQueryContext));
  return { circuitId: call.circuitId as string, program: [...call.publicTranscript] as any[], context };
}

/** What midnight-js builds for a program: [guaranteed, fallible]. */
export function partitionProgram(context: () => any, program: any[], params: any): [any, any] {
  return ledger.partitionTranscripts([new ledger.PreTranscript(context(), program)], params)[0]! as [any, any];
}

/** Modelled time (µs) of a partitioned transcript: its gas already carries the 1.2 overhead. */
const timeUs = ([g, f]: [any, any]) => {
  const gas = (g ?? f).gas;
  return Number(gas.computeTime > gas.readTime ? gas.computeTime : gas.readTime) / 1e6;
};

const ROOT_KEY = { tag: 'value', value: { value: [new Uint8Array()], alignment: [{ tag: 'atom', value: { tag: 'bytes', length: 1 } }] } };
const padding = (n: number) => Array.from({ length: n }, () =>
  [{ dup: { n: 0 } }, { idx: { cached: false, pushPath: false, path: [ROOT_KEY] } }, 'pop']).flat();

export type Usage = { circuit: string; ops: number; costUs: number; budgetUs: number; usage: number; guaranteed: boolean };

/**
 * Share of the guaranteed budget the call's transcript uses (> 1: it goes to the fallible part).
 * `knownBudgetUs`: the budget measured earlier for the same circuit. It depends on the size of the
 * transaction, not on the state, and measuring it against a large state is slow (each probe decodes it).
 */
export function budgetUsage(executed: any, params: any, knownBudgetUs?: number): Usage {
  const { circuitId, program, context } = callOf(executed);
  const part = (prog: any[]) => partitionProgram(context, prog, params);
  const fits = (prog: any[]) => part(prog)[0] !== undefined;
  const own = part(program);
  const guaranteed = own[0] !== undefined && own[1] === undefined;
  if (knownBudgetUs !== undefined) {
    const costUs = timeUs(own);
    return { circuit: circuitId, ops: program.length, costUs, budgetUs: knownBudgetUs, usage: costUs / knownBudgetUs, guaranteed };
  }
  // Largest padding that still fits, on top of the call (or alone when the call does not fit).
  const base = guaranteed ? program : [];
  let lo = guaranteed ? 0 : 1, hi = lo + 1;
  if (!fits([...padding(lo), ...base])) throw new Error('budget probe: the bare padding does not fit');
  while (fits([...padding(hi), ...base])) { lo = hi; hi *= 2; }
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if (fits([...padding(mid), ...base])) lo = mid; else hi = mid;
  }
  const costUs = timeUs(own);
  const budgetUs = timeUs(part([...padding(lo), ...base]));
  return { circuit: circuitId, ops: program.length, costUs, budgetUs, usage: costUs / budgetUs, guaranteed };
}

// --- Pre-filling large collections without running circuits -----------------------------------------

/** Deterministic byte generator (SHA-256 in counter mode): the same seed always fills the same keys. */
export function seededRand(seed: string): (n?: number) => Uint8Array {
  let counter = 0;
  return (n = 32) => {
    const out: Buffer[] = [];
    for (let len = 0; len < n; len += 32) out.push(createHash('sha256').update(`${seed}:${counter++}`).digest());
    return new Uint8Array(Buffer.concat(out).subarray(0, n));
  };
}

/** Path (array indexes) of the first map in the state that has `key`, depth first. */
export function findMap(root: StateValue, has: (m: StateMap) => boolean, path: number[] = []): number[] | undefined {
  if (root.type() === 'map') return has(root.asMap()!) ? path : undefined;
  if (root.type() !== 'array') return undefined;
  const items = root.asArray()!;
  for (let i = 0; i < items.length; i++) {
    const found = findMap(items[i]!, has, [...path, i]);
    if (found) return found;
  }
  return undefined;
}

function updateAt(sv: StateValue, path: number[], f: (sv: StateValue) => StateValue): StateValue {
  if (path.length === 0) return f(sv);
  let out = StateValue.newArray();
  sv.asArray()!.forEach((item, i) => { out = out.arrayPush(i === path[0] ? updateAt(item, path.slice(1), f) : item); });
  return out;
}

const BYTES32 = new CompactTypeBytes(32);
/** Key that sorts nowhere in particular: random 32 bytes (or a random field element for a Field key). */
function randomKey(like: any, rand: (n: number) => Uint8Array): any {
  const atom = like.alignment[0]?.value;
  if (like.alignment.length === 1 && atom?.tag === 'bytes' && atom.length === 32) return { value: BYTES32.toValue(rand()), alignment: like.alignment };
  if (like.alignment.length === 1 && atom?.tag === 'field') {
    const b = rand(31);
    b[30] = b[30]! | 1; // canonical: no trailing zero byte, below the field modulus
    return { value: [b], alignment: like.alignment };
  }
  throw new Error(`fill: unsupported key alignment ${JSON.stringify(like.alignment)}`);
}

/** Adds `n` random keys (value: a copy of an existing entry's) to the map at `path`; `rand` makes them reproducible. */
export function fillMap(root: StateValue, path: number[], n: number, rand: (n: number) => Uint8Array = randomBytes): StateValue {
  return updateAt(root, path, (sv) => {
    let m = sv.asMap()!;
    const sample = m.keys()[0];
    if (!sample) throw new Error('fill: the map must have one entry to copy');
    const value = m.get(sample)!;
    for (let i = 0; i < n; i++) m = m.insert(randomKey(sample, rand), value);
    return StateValue.newMap(m);
  });
}
