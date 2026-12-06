import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DustWallet, ProtocolVersion, WalletSeeds } from '@midnightntwrk/wallet-sdk';
import { discardedAtFork, dustWalletAt, findForkStart, skippingLedgerV8Dust } from '../src/dustStart.ts';
import { configuration } from '../src/wallet.ts';
import type { InitializeParams } from '../src/protocol/InitializeParams.ts';

const forks = ProtocolVersion.V9NativeForkSchedule;
const never = {} as never;

test('the wallet configuration names the ledger-v9 fork explicitly', () => {
  const init = { network: 'preprod', endpoints: { node: 'wss://n', proofServer: 'http://p', indexer: 'https://i', indexerWs: 'wss://i' } };
  assert.deepEqual(configuration(init as unknown as InitializeParams).forks, { v9: 2000000n });
});

test('skippingLedgerV8Dust keeps the configuration and turns the skip on', () => {
  assert.deepEqual(skippingLedgerV8Dust({ networkId: 'preprod' }), { networkId: 'preprod', skipLedgerV8DustHistory: true });
});

test('discardedAtFork: a saved DUST state declaring a version below the fork (ledger-v8, or never synced) is replaced', () => {
  assert.equal(discardedAtFork(JSON.stringify({ protocolVersion: '1000000', writtenBy: 'v1' }), forks), true);
  assert.equal(discardedAtFork(JSON.stringify({ protocolVersion: '0' }), forks), true);
});

test('discardedAtFork: a state at or past the fork, or declaring no readable version, is restored as before', () => {
  assert.equal(discardedAtFork(JSON.stringify({ protocolVersion: '2000000' }), forks), false);
  assert.equal(discardedAtFork(JSON.stringify({ protocolVersion: '2001100' }), forks), false);
  assert.equal(discardedAtFork(JSON.stringify({ protocolVersion: 5 }), forks), false);
  assert.equal(discardedAtFork('{}', forks), false);
  assert.equal(discardedAtFork('not json', forks), false);
});

test('findForkStart gives the start the search found', async () => {
  const found = { _tag: 'Some', value: { version: 2000000n, cursor: 41n } };
  assert.equal(await findForkStart(never, async () => found as never), found);
});

test('findForkStart gives null when the search finds nothing, fails, takes too long or is not configured', async () => {
  assert.equal(await findForkStart(never, async () => ({ _tag: 'None' }) as never), null);
  assert.equal(await findForkStart(never, async () => { throw new Error('indexer down'); }), null);
  assert.equal(await findForkStart(never, () => new Promise(() => {}), 20), null);
  assert.equal(await findForkStart(never, null), null);
});

/** The DUST configuration of a preprod profile whose Midnight addresses are all a closed local port (nothing is dialled). */
function offlineDust() {
  const closed = '127.0.0.1:9';
  const endpoints = { node: `ws://${closed}`, proofServer: `http://${closed}`, indexer: `http://${closed}`, indexerWs: `ws://${closed}` };
  const init = { network: 'preprod', endpoints } as unknown as InitializeParams;
  return skippingLedgerV8Dust(configuration(init)) as unknown as Parameters<typeof DustWallet>[0];
}

type DustState = { writtenBy: string; protocolVersion: string; offset: string; publicKey: unknown };
const parsed = (serialized: string): DustState => JSON.parse(serialized);

test('dustWalletAt starts the DUST wallet at the fork found, with the seed keys, and that state is not replaced again', async () => {
  const cfg = offlineDust();
  const seeds = WalletSeeds.fromMasterSeed(new Uint8Array(32).fill(3));
  const start = { _tag: 'Some', value: { version: 2000000n, cursor: 41n } } as never;
  const saved = await (await dustWalletAt(cfg, start).startWithSeed(seeds.dust)).serializeState();
  const state = parsed(saved);
  assert.equal(state.writtenBy, 'v2', 'built by the ledger-v9 variant');
  assert.equal(state.protocolVersion, '2000000');
  assert.equal(state.offset, '41', 'syncs from the fork cursor');
  assert.equal(discardedAtFork(saved, forks), false, 'the next open restores it instead of searching for the fork again');
  const plain = parsed(await (await DustWallet(cfg).startWithSeed(seeds.dust)).serializeState());
  assert.deepEqual(state.publicKey, plain.publicKey, 'the same DUST keys as a normal start');
});
