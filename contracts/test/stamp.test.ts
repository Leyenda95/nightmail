// SendStamp proves against NightMailRegistry's `bonos` tree: its copies of bonoId and bonoLeaf must
// stay the registry's, or no stamp could ever match a real root. Its own hash must not collide with the registry's.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { pureCircuits as stamp } from '../managed/stamp-sim/contract/index.js';
import { pc, Plan, rand } from './sim.ts';

test('SendStamp computes the registry bono id and leaf, for both plans', () => {
  for (let i = 0; i < 8; i++) {
    const [ctx, s] = [rand(), rand()];
    const k = BigInt(i);
    const id = pc.bonoId(ctx, s, k);
    assert.deepEqual(stamp.bonoId(ctx, s, k), id);
    for (const plan of [Plan.free, Plan.paid]) {
      for (const validUntil of [0n, 4294967295n]) {
        assert.deepEqual(stamp.bonoLeaf(ctx, id, plan, validUntil), pc.bonoLeaf(ctx, id, plan, validUntil));
      }
    }
  }
});

test('the send quota is 50 a day free and 1000 paid, and its nullifier depends on day and number', () => {
  assert.equal(stamp.sendLimit(Plan.free), 50n);
  assert.equal(stamp.sendLimit(Plan.paid), 1000n);
  const [ctx, s] = [rand(), rand()];
  const n = stamp.sendNullifier(ctx, s, 20433n, 0n);
  assert.notDeepEqual(stamp.sendNullifier(ctx, s, 20434n, 0n), n);
  assert.notDeepEqual(stamp.sendNullifier(ctx, s, 20433n, 1n), n);
  assert.notDeepEqual(stamp.sendNullifier(rand(), s, 20433n, 0n), n);
});
