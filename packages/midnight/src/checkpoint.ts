// What the send stamp (contracts/src/SendStamp.compact) needs from the registry's state, the same for the app's
// sidecar, which proves stamps, and for the mail server, which checks them: the «checkpoint» roots of the `bonos`
// tree, the registry's period, the expiries a leaf may have and the identity of a mail server in a stamp.
//
// A checkpoint is the tree with only its first `m` leaves, `m` a multiple of CHECKPOINT_LEAVES. Every app proves
// against the root of the last one (so the root says neither when the stamp was made nor who just got a bono) and the
// server takes only the roots of the last few (stamp/roots.ts): whoever serves the state to an app cannot hand it a
// root of its own choice to tell its stamps apart.
import { createHash } from 'node:crypto';
import { CompactTypeMerkleTreeDigest, type ContractState, StateValue } from '@midnight-ntwrk/compact-runtime';
import { ledger } from './contract.ts';
import { NO_EXPIRY } from './hashes.ts';
import { InvalidInput } from './input.ts';
import { NotRegistryState } from './snapshot.ts';

/** The checkpoint step: a checkpoint is the tree of the first multiple of this many leaves. */
export const CHECKPOINT_LEAVES = 16;

/** The leaf count of the last checkpoint of a tree of `leafCount` leaves (0: none yet). */
export const checkpointLeaves = (leafCount: number): number => Math.floor(leafCount / CHECKPOINT_LEAVES) * CHECKPOINT_LEAVES;

/** `bonos` in the registry's state: field 3, and the tree in its slot 0 (as snapshot.ts's bonoPositions). */
const BONOS_TREE = [3, 0] as const;

function bonosTree(state: ContractState) {
  try {
    const tree = BONOS_TREE.reduce((value, i) => value.asArray()![i]!, state.data.state).encode();
    if (tree.tag !== 'boundedMerkleTree') throw new Error('bonos: not a tree');
    return tree.content;
  } catch {
    throw new NotRegistryState('state: not a NightMailRegistry contract state');
  }
}

/**
 * The `bonos` tree with only its first `leaves` leaves, rebuilt from the leaves stored in `state` (the same stored
 * leaves, so the same hashes the registry had at that moment).
 */
export function treeOfFirst(state: ContractState, leaves: number) {
  const [height, all] = bonosTree(state);
  const first = new Map([...all].filter(([at]) => at < BigInt(leaves)));
  if (first.size !== leaves) throw new InvalidInput('bonos: fewer leaves than the checkpoint');
  return StateValue.decode({ tag: 'boundedMerkleTree', content: [height, first] }).asBoundedMerkleTree()!.rehash();
}

/** The root (field element) the `bonos` tree had with its first `leaves` leaves. */
export function checkpointRoot(state: ContractState, leaves: number): bigint {
  return CompactTypeMerkleTreeDigest.fromValue(treeOfFirst(state, leaves).root()!.value).field;
}

/** A root as the stamp verifier gives it: the field element in 64 hex digits, most significant first. */
export const rootHex = (field: bigint): string => field.toString(16).padStart(64, '0');

/** The registry's current period (advancePeriod): a stamp must be proved for it. */
export function registryPeriod(state: ContractState): number {
  let period: bigint;
  try {
    period = ledger(state.data).period;
  } catch {
    throw new NotRegistryState('state: not a NightMailRegistry contract state');
  }
  if (period >= NO_EXPIRY) throw new InvalidInput('period: out of range');
  return Number(period);
}

/** Periods a leaf stays good after the one it is issued in (`bonoPeriods` in the contract). */
export const BONO_PERIODS = 1;

/**
 * Every validUntil a leaf of the registry may have as of `period`, the likeliest first: the one of a leaf issued in
 * the current period, back to the first period, and «no expiry» (leaves from before periods). The app does not know
 * in which period a leaf it asked for was inserted (the period may move in between), nor which ones a seed being
 * restored got: it looks for all of them. A handful of hashes per period (twelve a year).
 */
export function expiryCandidates(period: number): bigint[] {
  if (!Number.isSafeInteger(period) || period < 0 || BigInt(period) >= NO_EXPIRY - BigInt(BONO_PERIODS)) throw new InvalidInput('period: out of range');
  const out: bigint[] = [];
  for (let until = period + BONO_PERIODS; until >= BONO_PERIODS; until--) out.push(BigInt(until));
  out.push(NO_EXPIRY);
  return out;
}

const DOMAIN = /^[a-z0-9](?:[a-z0-9.-]{0,62}[a-z0-9])?$/;
const SERVER_DOMAIN_SEPARATOR = 'nightmail:stamp-server:';

/**
 * The identity of the mail server of `mailDomain` in a stamp: SendStamp's `serverId`, that is SHA-256 of the domain
 * string "nightmail:stamp-server:" and the mail domain (lower case), each zero-padded to 64 bytes. A test checks it
 * against the compiled contract's pure circuit.
 */
export function stampServerId(mailDomain: string): Uint8Array {
  if (typeof mailDomain !== 'string' || !DOMAIN.test(mailDomain)) throw new InvalidInput('mailDomain: expected a domain name in lower case, at most 64 characters');
  const block = (text: string) => {
    const out = new Uint8Array(64);
    out.set(new TextEncoder().encode(text));
    return out;
  };
  return new Uint8Array(createHash('sha256').update(block(SERVER_DOMAIN_SEPARATOR)).update(block(mailDomain)).digest());
}
