// The watch over the registry's circuits (src/circuits.ts): a circuit or a verifier key this build does
// not know, or a maintenance update nobody announced, is told apart from the contract as it was compiled.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import {
  ContractMaintenanceAuthority, ContractOperation, type ContractState, sampleSigningKey, signatureVerifyingKey,
} from '@midnight-ntwrk/compact-runtime';
import {
  type CircuitsManifest, circuitsProblem, circuitsTrusted, decodeState, fetchRegistry, inspectCircuits, REGISTRY_CIRCUITS, REGISTRY_DIR,
  requireKnownCircuits, UntrustedCircuits,
} from '../src/index.ts';
import { contractStateOf, deploy, hex } from './helpers.ts';

const KEYS = `${REGISTRY_DIR}keys/`;
const compiled = existsSync(KEYS);
const skip = compiled ? false : 'the registry is not compiled with keys (npm run compile -w contracts)';
const ADDRESS = 'ad'.repeat(32);
const PINNED = 'c0'.repeat(32);
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');
const circuits = () => readdirSync(KEYS).filter((f) => f.endsWith('.verifier')).map((f) => f.slice(0, -'.verifier'.length)).sort();
const keyOf = (circuit: string) => readFileSync(`${KEYS}${circuit}.verifier`);

function withKey(state: ContractState, circuit: string, key: Uint8Array): void {
  const op = new ContractOperation();
  op.verifierKey = key;
  state.setOperation(circuit, op);
}

/** A simulator contract as it is on chain: with the compiled verifier key of every circuit. */
async function deployed(): Promise<ContractState> {
  const state = contractStateOf(await deploy());
  for (const circuit of circuits()) withKey(state, circuit, keyOf(circuit));
  return state;
}

const authority = (counter: bigint) => new ContractMaintenanceAuthority([signatureVerifyingKey(sampleSigningKey())], 1, counter);

test('the list names the compiled key of every circuit first', { skip }, () => {
  assert.deepEqual(Object.keys(REGISTRY_CIRCUITS.circuits).sort(), circuits(), 'run `npm run circuits -w packages/midnight`');
  for (const circuit of circuits()) {
    assert.equal(REGISTRY_CIRCUITS.circuits[circuit]![0], sha256(keyOf(circuit)), `${circuit}: run \`npm run circuits -w packages/midnight\``);
  }
  for (const [address, d] of Object.entries(REGISTRY_CIRCUITS.deployments)) {
    assert.match(address, /^[0-9a-f]{64}$/);
    assert.ok(d.counters.length > 0 && d.counters.every((c) => Number.isSafeInteger(c) && c >= 0), address);
  }
});

test('the contract as compiled is trusted, and so is one with circuits missing', { skip }, async () => {
  const state = await deployed();
  const verdict = requireKnownCircuits(state, ADDRESS);
  assert.deepEqual({ unknown: verdict.unknown, changed: verdict.changed, counterKnown: verdict.counterKnown }, { unknown: [], changed: [], counterKnown: true });
  assert.equal(circuitsProblem(verdict), '');
  // Fewer circuits (a simulator state has none): nothing can be done with a circuit that is not there.
  assert.ok(circuitsTrusted(inspectCircuits(contractStateOf(await deploy()), ADDRESS)));
});

test('a circuit this build never heard of is reported, whatever its key', { skip }, async () => {
  const state = await deployed();
  withKey(state, 'rekey', keyOf('setPrice')); // a key that is known, under a name that is not
  const verdict = inspectCircuits(state, ADDRESS);
  assert.deepEqual(verdict.unknown, ['rekey']);
  assert.deepEqual(verdict.changed, []);
  assert.equal(circuitsTrusted(verdict), false);
  assert.throws(() => requireKnownCircuits(state, ADDRESS), (e: unknown) =>
    e instanceof UntrustedCircuits && e.message === 'contract: unknown circuit(s) rekey' && e.verdict.unknown[0] === 'rekey');
  // A name given as bytes is never a known one.
  const raw = await deployed();
  const op = new ContractOperation();
  op.verifierKey = keyOf('setPrice');
  raw.setOperation(new Uint8Array([1, 2]), op);
  assert.deepEqual(inspectCircuits(raw, ADDRESS).unknown, ['0x0102']);
});

test('a known circuit with a key that is not listed for it is reported', { skip }, async () => {
  const state = await deployed();
  withKey(state, 'createAlias', keyOf('registerMailbox')); // a valid key, of another circuit
  const verdict = inspectCircuits(state, ADDRESS);
  assert.deepEqual(verdict.changed, ['createAlias']);
  assert.equal(circuitsProblem(verdict), 'unknown verifier key for createAlias');
  assert.equal(circuitsTrusted(verdict), false);
});

test('an earlier key of a circuit is still a known one', { skip }, async () => {
  const state = await deployed();
  const earlier: CircuitsManifest = {
    circuits: { ...REGISTRY_CIRCUITS.circuits, issueBono: [sha256(keyOf('issueBono')), sha256(keyOf('setPrice'))] }, deployments: {},
  };
  withKey(state, 'issueBono', keyOf('setPrice'));
  assert.equal(circuitsTrusted(inspectCircuits(state, ADDRESS)), false);
  assert.equal(circuitsTrusted(inspectCircuits(state, ADDRESS, earlier)), true);
});

test('the maintenance counter gives away an update nobody announced, where the deployment is pinned', { skip }, async () => {
  const known: CircuitsManifest = { circuits: REGISTRY_CIRCUITS.circuits, deployments: { [PINNED]: { network: 'preprod', counters: [0, 1] } } };
  const state = await deployed();
  assert.ok(circuitsTrusted(inspectCircuits(state, PINNED, known)), 'never maintained');
  state.maintenanceAuthority = authority(1n);
  const announced = inspectCircuits(state, PINNED, known);
  assert.ok(circuitsTrusted(announced), 'the announced update');
  assert.deepEqual({ threshold: announced.authority.threshold, counter: announced.authority.counter, committee: announced.authority.committee.length },
    { threshold: 1, counter: 1, committee: 1 });
  // Same circuits and keys as compiled, yet something was changed and changed back in between.
  state.maintenanceAuthority = authority(3n);
  const verdict = inspectCircuits(state, PINNED, known);
  assert.equal(circuitsTrusted(verdict), false);
  assert.equal(circuitsProblem(verdict), 'maintenance counter 3 is not an expected one');
  // A deployment that is not pinned (a local one) is judged by its circuits alone.
  assert.ok(circuitsTrusted(inspectCircuits(state, ADDRESS, known)));
});

test('fetchRegistry carries the verdict of the state it read', { skip }, async () => {
  const state = await deployed();
  withKey(state, 'rekey', keyOf('setPrice'));
  const stateHex = hex(state.serialize());
  assert.deepEqual(inspectCircuits(decodeState(stateHex), ADDRESS).unknown, ['rekey'], 'survives serialization');
  const at = await fetchRegistry(async (_query, variables) => ('offset' in variables
    ? { data: { block: { height: 7, hash: '00'.repeat(32), timestamp: 1 }, contract: { state: stateHex } } }
    : { data: { block: { height: 7 } } }), ADDRESS);
  assert.deepEqual(at?.circuits.unknown, ['rekey']);
});
