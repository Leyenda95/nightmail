// The registry as the payer sees it (payer/ports.ts): startup checks (contracts.json, operator-sk, the
// contract exists and the key is its operator) and what it delegates to the contract. The contract is the
// real compiled one in the simulator; only the chain connection is fake.
import { test, type TestContext } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { idK, Plan } from '@nightmail/midnight';
import type { ServerConfig } from '../src/config.ts';
import { openRegistry, overBlockLimit, PayerConfigError } from '../src/payer/ports.ts';
import { deployRegistrySim, rand } from './registry-sim.ts';
import { tempDir } from './temp-dir.ts';

const PREPARED = { bytes: new Uint8Array(3), proveMs: 1, kinds: ['dust' as const] };

async function setup(t: TestContext, o: { contracts?: boolean; opSk?: Uint8Array | null; onChain?: boolean } = {}) {
  const sim = await deployRegistrySim();
  const dataDir = path.join(tempDir(t), 'undeployed');
  mkdirSync(dataDir, { mode: 0o700 });
  if (o.contracts !== false) {
    writeFileSync(path.join(dataDir, 'contracts.json'), JSON.stringify({ network: 'undeployed', registry: { address: sim.address } }));
  }
  const opSk = o.opSk === undefined ? sim.opSk : o.opSk;
  if (opSk) writeFileSync(path.join(dataDir, 'operator-sk'), Buffer.from(opSk).toString('hex'), { mode: 0o600 });
  const calls: unknown[][] = [];
  const messages: string[] = [];
  const chain = {
    indexedTime: async () => new Date(1_234_000),
    contract: async (name: string) => {
      calls.push(['contract', name]);
      return {
        module: sim.module,
        exists: async (address: string) => o.onChain !== false && address === sim.address,
        ledgerState: async () => sim.module.ledger(sim.state()),
        state: async () => ({ data: sim.state() }),
        prepare: async (...args: unknown[]) => { calls.push(['prepare', ...args]); return PREPARED; },
      };
    },
  };
  const config = { network: 'undeployed', dataDir } as ServerConfig;
  const open = () => openRegistry(config, chain as never, { info: (m) => { messages.push(m); }, warn: () => {} });
  return { sim, dataDir, calls, messages, open };
}

test('without deployed contracts there is no registry: it says so and the payer will only relay', async (t) => {
  const s = await setup(t, { contracts: false });
  assert.equal(await s.open(), null);
  assert.match(s.messages.join('\n'), /issue is disabled/);
  assert.deepEqual(s.calls, [], 'does not even load the contract');
});

test('without operator-sk it does not start (and does not create a new key, which would not be the contract key)', async (t) => {
  const s = await setup(t, { opSk: null });
  await assert.rejects(s.open(), (e: unknown) => e instanceof PayerConfigError && /operator-sk is missing/.test(e.message));
  assert.equal(existsSync(path.join(s.dataDir, 'operator-sk')), false);
});

test('if the recorded contract is not on chain (devnet restarted) it does not start', async (t) => {
  const s = await setup(t, { onChain: false });
  await assert.rejects(s.open(), (e: unknown) => e instanceof PayerConfigError && /stale/.test(e.message));
});

test('if operator-sk is not the contract operator key it does not start', async (t) => {
  const s = await setup(t, { opSk: rand() });
  await assert.rejects(s.open(), (e: unknown) => e instanceof PayerConfigError && /not the operator key/.test(e.message));
});

test('with everything in order: proves calls with the operator key, checks the leaves in the real state', async (t) => {
  const s = await setup(t);
  const registry = await s.open();
  assert.ok(registry);
  assert.equal(registry.address, s.sim.address);
  assert.deepEqual(s.calls, [['contract', 'registry']]);

  const id = idK(s.sim.ctx, rand(), 0n);
  assert.equal(await registry.prepare('issueBono', [id, Plan.paid]), PREPARED);
  const [, address, circuit, privateState, args] = s.calls[1] as [string, string, string, { opSk: Uint8Array }, unknown[]];
  assert.deepEqual([address, circuit, args], [s.sim.address, 'issueBono', [id, Plan.paid]]);
  assert.deepEqual(privateState.opSk, s.sim.opSk);

  const bonos = [{ id, plan: Plan.paid }, { id, plan: Plan.free }];
  assert.deepEqual(await registry.hasBonos(bonos), [false, false]);
  assert.equal(await registry.period(), 0);
  await s.sim.issue(id, Plan.paid);
  assert.deepEqual(await registry.hasBonos(bonos), [true, false], 'reads the current state, not a stored one');
  // A leaf carries the period it was issued in: it is found whatever periods went by, and so is one issued later.
  await s.sim.advancePeriod();
  await s.sim.advancePeriod();
  assert.equal(await registry.period(), 2);
  const later = idK(s.sim.ctx, rand(), 0n);
  await s.sim.issue(later, Plan.free);
  assert.deepEqual(await registry.hasBonos([...bonos, { id: later, plan: Plan.free }, { id: later, plan: Plan.paid }]), [true, false, true, false]);
  assert.deepEqual(await registry.indexedTime(), new Date(1_234_000), 'the indexer time of the connection');
});

test('overBlockLimit: the ledger error for declared gas above the block limits, also as a cause; nothing else', () => {
  // Text from ledger-v9 1.0.2 (bytesWritten 60000 makes Transaction.fees throw it).
  const ledger = new Error('exceeded block limit in transaction fee computation');
  assert.equal(overBlockLimit(ledger), true);
  assert.equal(overBlockLimit('exceeded block limit in transaction fee computation'), true);
  assert.equal(overBlockLimit(new Error('fee estimate failed', { cause: ledger })), true);
  assert.equal(overBlockLimit(new Error('Transaction declares gas exceeding the block limits (compute: 2)')), true);
  for (const other of [new Error('Insufficient funds'), new Error('timeout', { cause: new Error('socket') }), undefined, null, 7]) {
    assert.equal(overBlockLimit(other), false);
  }
});
