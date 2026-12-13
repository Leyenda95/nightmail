// The watch over the registry's circuits: with a circuit the app was never told about in the deployed
// contract, no method that reads the registry answers anything but CONTRACT_UNTRUSTED. Such a circuit can rewrite the
// keys of any address, so neither the directory, nor the bonos tree, nor a proof against that contract is worth
// anything. (`wallet.buyBono` runs the same check, `requireTrustedRegistry`, before reading and before paying.)
import { test, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { ContractMaintenanceAuthority, ContractOperation, type ContractState, sampleSigningKey, signatureVerifyingKey } from '@midnight-ntwrk/compact-runtime';
import { inspectCircuits, Plan, REGISTRY_DIR } from '@nightmail/midnight';
import { codes } from '../src/codes.ts';
import { requireTrusted } from '../src/contract.ts';
import { setFetchForTests } from '../src/net.ts';
import { contractStateOf, deploy, hex } from '../../../packages/midnight/test/helpers.ts';
import { appError, ctx, deployedState, fakeChain, ready } from './helpers.ts';

afterEach(() => setFetchForTests((...args) => fetch(...args)));

const keyOf = (circuit: string) => readFileSync(new URL(`keys/${circuit}.verifier`, `file://${REGISTRY_DIR}`));

/** A deployed registry with one bono, to which the maintenance authority added a circuit nobody announced. */
async function tampered(change: (state: ContractState) => void) {
  const c = await deploy();
  const bono = await c.issue(Plan.free);
  const state = contractStateOf(c);
  deployedState(state);
  change(state);
  return { c, bono, state: hex(state.serialize()) };
}

function addRekey(state: ContractState): void {
  const op = new ContractOperation();
  op.verifierKey = keyOf('createAlias');
  state.setOperation('rekey', op);
}

const untrusted = { code: codes.CONTRACT_UNTRUSTED, message: 'Contract not trusted' };

test('with an unknown circuit in the contract nothing is read from it: snapshot, findBonos, stamp.checkpoint and proveCall refuse', async () => {
  const { c, bono, state } = await tampered(addRekey);
  const requests = fakeChain({ state, prover: () => assert.fail('nothing is proved') });
  const h = await ready();
  assert.deepEqual(await appError(h['contract.snapshot']!({ contractAddress: c.address }, ctx())), untrusted);
  assert.deepEqual(await appError(h['contract.findBonos']!({ contractAddress: c.address, leaves: ['ee'.repeat(32)] }, ctx())), untrusted);
  assert.deepEqual(await appError(h['stamp.checkpoint']!({ contractAddress: c.address }, ctx())), untrusted);
  const call = {
    contractAddress: c.address, circuit: 'createAlias', args: { encPk: 'e1'.repeat(32), authPk: 'a7'.repeat(32) },
    witnesses: { s: hex(bono.s), k: Number(bono.k), plan: 'free', validUntil: Number(bono.validUntil), j: 0 },
  };
  assert.deepEqual(await appError(h['contract.proveCall']!(call, ctx())), untrusted);
  assert.ok(requests.length > 0 && requests.every((r) => !r.url.includes('6300')), 'only the indexer was asked');
  // The refused snapshot left nothing behind for a later page to be served from.
  const page = h['contract.snapshot']!({ contractAddress: c.address, cursor: { blockHeight: 100, slotNullifiers: 0, addresses: 0 } }, ctx());
  assert.equal((await appError(page)).code, codes.SNAPSHOT_EXPIRED);
});

test('the same contract without the extra circuit is read as always', async () => {
  const { c, state } = await tampered(() => {});
  fakeChain({ state });
  const h = await ready();
  const page = (await h['contract.snapshot']!({ contractAddress: c.address }, ctx())) as { blockHeight: number };
  assert.equal(page.blockHeight, 100);
});

test('a maintenance update nobody announced on a pinned deployment is not trusted either, and the debug log says why', async () => {
  const { c, state } = await tampered((s) => {
    s.maintenanceAuthority = new ContractMaintenanceAuthority([signatureVerifyingKey(sampleSigningKey())], 1, 7n);
  });
  const { decodeState } = await import('@nightmail/midnight');
  const pinned = { circuits: (await import('@nightmail/midnight')).REGISTRY_CIRCUITS.circuits, deployments: { [c.address]: { network: 'preprod', counters: [0] } } };
  const lines: string[] = [];
  assert.throws(() => requireTrusted(inspectCircuits(decodeState(state), c.address, pinned), (line) => lines.push(line)),
    (e: any) => e.code === codes.CONTRACT_UNTRUSTED && e.data === undefined);
  assert.deepEqual(lines, ['contract not trusted: maintenance counter 7 is not an expected one']);
  // Not pinned (a local deployment): only the circuits count.
  requireTrusted(inspectCircuits(decodeState(state), c.address));
});
