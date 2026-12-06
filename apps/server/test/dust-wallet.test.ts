// twoCoinSelection (wallet/dustWallet.ts): the operator pays each fee with two DUST coins when it has two with value.
// The SDK keeps asking while the fee is not covered, passing the coins not taken yet: a first answer worth 0 makes it
// ask again (it then reads the real values by nonce).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { twoCoinSelection } from '../src/wallet/dustWallet.ts';

type Coin = { id: string; value: bigint };
const coin = (id: string, value: bigint): Coin => ({ id, value });

/**
 * Runs one payment as the SDK does: asks with the coins not taken yet until a coin with value is handed over (the fee is
 * covered by any real coin here) or the selection declines. Returns the ids handed over, or 'declined'.
 */
function pay(select: ReturnType<typeof twoCoinSelection>, wallet: Coin[]): string[] | 'declined' {
  const taken: string[] = [];
  let left = [...wallet];
  for (;;) {
    const picked = select(left);
    if (!picked) return 'declined';
    taken.push(picked.id);
    left = left.filter((c) => c.id !== picked.id);
    if (picked.value > 0n) return taken;
  }
}

test('twoCoinSelection: with two valued coins, pays with both (smallest first), every time', () => {
  const select = twoCoinSelection();
  const wallet = [coin('big', 900n), coin('small', 5n)];
  for (let i = 0; i < 4; i++) assert.deepEqual(pay(select, wallet), ['small', 'big'], `payment ${i + 1}`);
});

test('twoCoinSelection: one valued coin plus a zero-valued one pays with the valued coin every time (was: every other one declined)', () => {
  const select = twoCoinSelection();
  const wallet = [coin('zero', 0n), coin('only', 7n)];
  for (let i = 0; i < 4; i++) assert.deepEqual(pay(select, wallet), ['only'], `payment ${i + 1}`);
});

test('twoCoinSelection: a single coin pays alone; no valued coin is declined, and the next payment starts clean', () => {
  const select = twoCoinSelection();
  assert.deepEqual(pay(select, [coin('one', 3n)]), ['one']);
  assert.equal(pay(select, [coin('zero', 0n)]), 'declined');
  assert.equal(pay(select, []), 'declined');
  assert.deepEqual(pay(select, [coin('a', 2n), coin('b', 4n)]), ['a', 'b']);
});

test('twoCoinSelection: if the SDK stops after the zeroed coin, the next payment does not start half-way', () => {
  const select = twoCoinSelection();
  const first = select([coin('a', 2n), coin('b', 4n)]);
  assert.deepEqual(first, { id: 'a', value: 0n }, 'zeroed: asks for a second coin');
  // Abandoned here (e.g. balancing failed). The next payment's first answer is a real coin, never a lone zeroed one.
  const next = select([coin('a', 2n), coin('b', 4n)]);
  assert.ok(next && next.value > 0n);
});
