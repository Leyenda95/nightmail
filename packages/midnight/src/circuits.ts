// Watch over the registry's circuits. A contract's maintenance authority can add a circuit or replace
// the verifier key of one, and such a circuit can do anything to the state: hand an address's keys to someone else,
// for one. Nothing in the contract state says so afterwards, so the app and the server compare what the deployed
// contract runs with what this build knows, every time they read it:
//
// - the circuits: `registry-circuits.json` lists every circuit of NightMailRegistry and the SHA-256 of each verifier
//   key it has ever had (the first is the compiled one, `npm run circuits -w packages/midnight` rewrites it). A
//   circuit that is not listed, or a listed one with another key, was put there by a maintenance update this build
//   was not told about;
// - the authority's counter: every maintenance update adds one to it (the ledger's replay protection), so it also
//   gives away a circuit that was added, used and removed again. It is only pinned for the deployments listed in the
//   file (the public networks); a local deployment has its own address and is judged by its circuits alone.
//
// A circuit that is missing is not an alarm (nothing can be done with it; calling it fails as CONTRACT_MISMATCH).
// A maintenance update that is announced (contracts/README.md, "Maintenance") ships its keys and its counter in this
// file before it is applied, so an updated app sees nothing strange and one that was not updated stops and says so.
import { createHash } from 'node:crypto';
import type { ContractState } from '@midnight-ntwrk/compact-runtime';
import manifest from './registry-circuits.json' with { type: 'json' };

export type CircuitsManifest = {
  /** Circuit name → SHA-256 (hex) of each known verifier key; the first is the one compiled into this build. */
  circuits: Record<string, string[]>;
  /** Contract address (hex) → the maintenance counters this build expects there. */
  deployments: Record<string, { network: string; counters: number[] }>;
};

export const REGISTRY_CIRCUITS: CircuitsManifest = manifest;

/** What a deployed contract runs, next to what this build knows. */
export type CircuitsVerdict = {
  /** Circuits this build has never heard of. */
  unknown: string[];
  /** Known circuits whose verifier key is none of the known ones. */
  changed: string[];
  /** The maintenance authority: who can change the circuits, how many of them must sign, and how often it happened. */
  authority: { committee: string[]; threshold: number; counter: number };
  /** False if this deployment's counter is pinned and the contract's is not one of the expected ones. */
  counterKnown: boolean;
};

const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');
/**
 * A circuit's name as it can be logged and shown: the ledger takes any bytes for a name, so anything but plain
 * printable ASCII comes out as hex (and is then never a known name).
 */
function nameOf(operation: string | Uint8Array): string {
  if (typeof operation === 'string' && /^[\x21-\x7e]{1,64}$/.test(operation)) return operation;
  return `0x${Buffer.from(operation).toString('hex')}`;
}

/** Compares the circuits and the maintenance counter of the contract at `address` with `known`. Never throws. */
export function inspectCircuits(state: ContractState, address: string, known: CircuitsManifest = REGISTRY_CIRCUITS): CircuitsVerdict {
  const unknown: string[] = [];
  const changed: string[] = [];
  for (const operation of state.operations()) {
    const name = nameOf(operation);
    const keys = Object.hasOwn(known.circuits, name) ? known.circuits[name]! : undefined;
    if (!keys) unknown.push(name);
    else if (!keys.includes(sha256(state.operation(operation)?.verifierKey ?? new Uint8Array()))) changed.push(name);
  }
  const { committee, threshold, counter } = state.maintenanceAuthority;
  const pinned = Object.hasOwn(known.deployments, address) ? known.deployments[address]! : undefined;
  return {
    unknown: unknown.sort(),
    changed: changed.sort(),
    authority: { committee: committee.map((key) => key.value), threshold, counter: Number(counter) },
    counterKnown: pinned === undefined || pinned.counters.includes(Number(counter)),
  };
}

/** Whether the contract runs nothing but what this build knows. */
export const circuitsTrusted = (v: CircuitsVerdict) => v.unknown.length === 0 && v.changed.length === 0 && v.counterKnown;

/** One line for a log: what is wrong with the contract's circuits ('' if nothing). No secrets in it. */
export function circuitsProblem(v: CircuitsVerdict): string {
  const parts: string[] = [];
  if (v.unknown.length) parts.push(`unknown circuit(s) ${v.unknown.join(', ')}`);
  if (v.changed.length) parts.push(`unknown verifier key for ${v.changed.join(', ')}`);
  if (!v.counterKnown) parts.push(`maintenance counter ${v.authority.counter} is not an expected one`);
  return parts.join('; ');
}

/** The registry at that address runs circuits this build does not know: nothing read from it can be trusted. */
export class UntrustedCircuits extends Error {
  readonly verdict: CircuitsVerdict;
  constructor(verdict: CircuitsVerdict) {
    super(`contract: ${circuitsProblem(verdict)}`);
    this.verdict = verdict;
  }
}

/** Throws UntrustedCircuits unless the contract runs only what this build knows. */
export function requireKnownCircuits(state: ContractState, address: string, known: CircuitsManifest = REGISTRY_CIRCUITS): CircuitsVerdict {
  const verdict = inspectCircuits(state, address, known);
  if (!circuitsTrusted(verdict)) throw new UntrustedCircuits(verdict);
  return verdict;
}
