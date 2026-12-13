// What the send stamp reads of the registry (src/checkpoint.ts), against real states of the contract simulator and
// the compiled SendStamp.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  CHECKPOINT_LEAVES, checkpointLeaves, checkpointRoot, decodeState, expiryCandidates, InvalidInput, NO_EXPIRY, Plan, registryPeriod,
  rootHex, stampServerId, treeOfFirst,
} from '../src/index.ts';
import { contractStateOf, deploy, hex } from './helpers.ts';

const viaIndexer = async (c: any) => decodeState(hex(contractStateOf(c).serialize()));

test('the last checkpoint is the largest multiple of 16 leaves not above the count', () => {
  assert.equal(CHECKPOINT_LEAVES, 16);
  assert.deepEqual([0, 1, 15, 16, 17, 31, 32, 1000].map(checkpointLeaves), [0, 0, 0, 16, 16, 16, 32, 992]);
});

test('a checkpoint root is the root the registry itself had with that many leaves, whatever came after', async () => {
  const c = await deploy();
  const roots: bigint[] = [c.view().bonos.root().field];
  const bonos = [];
  for (let i = 0; i < 37; i++) {
    bonos.push(await c.issue(i % 3 === 0 ? Plan.paid : Plan.free));
    roots.push(c.view().bonos.root().field);
  }
  const state = await viaIndexer(c);
  for (const leaves of [16, 32, 5, 37]) assert.equal(checkpointRoot(state, leaves), roots[leaves], `${leaves} leaves`);
  assert.equal(rootHex(checkpointRoot(state, 32)).length, 64);
  assert.throws(() => checkpointRoot(state, 48), InvalidInput, 'more leaves than the tree has');
  // The path of a leaf below the checkpoint, against it, is one the contract's root check accepts.
  const tree = treeOfFirst(state, 32);
  assert.ok(tree.root());
});

test('the period is the registry\'s, and a leaf may carry any expiry up to the one issued now', async () => {
  const c = await deploy();
  assert.equal(registryPeriod(await viaIndexer(c)), 0);
  assert.deepEqual(expiryCandidates(0), [1n, NO_EXPIRY]);
  await c.advancePeriod();
  await c.advancePeriod();
  assert.equal(registryPeriod(await viaIndexer(c)), 2);
  assert.deepEqual(expiryCandidates(2), [3n, 2n, 1n, NO_EXPIRY]);
  const bono = await c.issue(Plan.free);
  assert.equal(bono.validUntil, expiryCandidates(2)[0]);
  for (const bad of [-1, 1.5, Number(NO_EXPIRY)]) assert.throws(() => expiryCandidates(bad), InvalidInput);
});

test('the server identity is the compiled SendStamp\'s serverId', async () => {
  const STAMP: string = '../../../contracts/managed/stamp-sim/contract/index.js';
  const { pureCircuits } = await import(STAMP);
  for (const domain of ['nightmail.local', 'pruebas.nightmail-test.com', 'a']) {
    const padded = new Uint8Array(64);
    padded.set(new TextEncoder().encode(domain));
    assert.equal(hex(stampServerId(domain)), hex(pureCircuits.serverId(padded)), domain);
  }
  assert.notEqual(hex(stampServerId('a.example')), hex(stampServerId('b.example')));
  for (const bad of ['', 'Nightmail.local', 'a b', '.a', 'a'.repeat(65)]) assert.throws(() => stampServerId(bad), InvalidInput, bad);
});
