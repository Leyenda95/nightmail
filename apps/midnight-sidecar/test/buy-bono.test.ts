// wallet.buyBono: the idempotency logic (journal + wait) with fake dependencies, and wallet.releasePurchase (with the
// ledger's own revert of a reloaded balancing). The
// real purchase (proof, payment and seal) is covered by test-devnet/buy-bono.devnet.ts.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { AppError, codes } from '../src/codes.ts';
import {
  type Deps, EXPIRY_MARGIN_MS, MAX_READ_FAILURES, orderOf, POLL_MS, purchase, releaseDeps, releaseOf, releasePurchase, type Seen,
} from '../src/buyBono.ts';
import {
  createShieldedCoinInfo, sampleRawTokenType, Transaction, ZswapLocalState, ZswapOffer, ZswapSecretKeys,
} from '@midnightntwrk/ledger-v9';
import type { OpenWallet } from '../src/wallet.ts';
import { readUnproven } from '../src/walletCall.ts';
import { BARRIER_ID, type Purchase } from '../src/walletFiles.ts';
import { ADDRESS, appError } from './helpers.ts';

const ID = '11'.repeat(32);
const order = () => orderOf({ contractAddress: ADDRESS, id: ID, amount: '100' });
const NOW = 1_800_000_000_000;
const TTL = NOW + 20 * 60_000;
const hex = (bytes: Uint8Array) => Buffer.from(bytes).toString('hex');

type Opts = { journal?: Purchase[]; ttl?: number; reads?: (() => Promise<Partial<Seen>>)[] };

/** Fake chain and wallet: each read takes the next state from `seen` (the last one repeats). */
function fake(seen: Partial<Seen>[], opts: Opts = {}) {
  let journal: Purchase[] = opts.journal ?? [];
  const log: string[] = [];
  const notes: { stage: string; data?: Record<string, unknown> }[] = [];
  const controller = new AbortController();
  let reads = 0;
  let sealed = 0;
  const deps: Deps = {
    read: async () => {
      const i = reads++;
      const custom = opts.reads?.[i];
      const s = custom ? await custom() : seen[Math.min(i, seen.length - 1)];
      return { blockHeight: 10 + reads, blockTimestamp: NOW, included: false, ...s };
    },
    seal: async () => {
      const n = ++sealed;
      log.push('seal');
      return { sealed: new Uint8Array([0xa0 + n]), balancing: new Uint8Array([0xb0 + n]), ttl: opts.ttl ?? TTL };
    },
    giveBack: async (balancing) => { log.push(`giveBack ${hex(balancing)}`); },
    save: async () => { log.push(`save with journal=${journal.length}`); },
    journal: { read: () => journal, write: (p) => { journal = p; } },
    exclusive: async (run) => { log.push('lock'); return run(); },
    wait: async (ms) => { log.push(`wait ${ms}`); },
    signal: controller.signal,
    notify: (stage, data) => notes.push({ stage, data }),
  };
  return { deps, log, notes, controller, journal: () => journal };
}
const entry = (over: Partial<Purchase> = {}): Purchase => ({ id: ID, contractAddress: ADDRESS, ttl: TTL, balancing: 'b1', ...over });

test('orderOf validates contract, id and amount and computes the expected leaf', () => {
  const o = order();
  assert.equal(o.amount, 100n);
  assert.match(o.leaf, /^[0-9a-f]{64}$/);
  for (const bad of [null, { contractAddress: ADDRESS, id: 'zz', amount: '1' }, { contractAddress: ADDRESS, id: ID, amount: '0' }]) {
    assert.throws(() => orderOf(bad));
  }
});

test('if the leaf is already there, it seals nothing (included)', async () => {
  const f = fake([{ included: true }]);
  assert.deepEqual(await purchase(order(), f.deps), { outcome: 'included', blockHeight: 11 });
  assert.deepEqual(f.log, ['lock']);
});

test('without a purchase in flight it seals one, records it BEFORE handing it out, and saves the wallet', async () => {
  const f = fake([{}]);
  assert.deepEqual(await purchase(order(), f.deps), { outcome: 'sealed', tx: 'a1', expiresAt: TTL });
  assert.deepEqual(f.log, ['lock', 'seal', 'save with journal=1']);
  assert.deepEqual(f.journal(), [{ id: ID, contractAddress: ADDRESS, ttl: TTL, balancing: 'b1' }]);
  assert.deepEqual(f.notes, [], 'nothing to wait for');
});

test('with a purchase of the same id in flight (TTL not expired) it waits OUTSIDE the queue and does not seal again', async () => {
  const f = fake([{}, {}, { included: true }], { journal: [entry()] });
  assert.deepEqual(await purchase(order(), f.deps), { outcome: 'included', blockHeight: 13 });
  assert.deepEqual(f.log, ['lock', `wait ${POLL_MS}`, 'lock', `wait ${POLL_MS}`, 'lock']);
  assert.deepEqual(f.journal(), [entry()], 'the entry stays until it expires');
  assert.deepEqual(f.notes, [{ stage: 'waiting-inclusion', data: { expiresAt: TTL } }]);
});

test('a call that reads a STALE state after another saw the leaf does not buy again (the entry stays)', async () => {
  const a = fake([{ included: true }], { journal: [entry()] });
  await purchase(order(), a.deps);
  const b = fake([{}, { included: true }], { journal: a.journal() });
  assert.deepEqual(await purchase(order(), b.deps), { outcome: 'included', blockHeight: 12 });
  assert.equal(b.log.includes('seal'), false);
});

test(`within the expiry margin (${EXPIRY_MARGIN_MS / 1000} s after the TTL) it may still get in: waits`, async () => {
  const f = fake([{}, { included: true }], { journal: [entry({ ttl: NOW - EXPIRY_MARGIN_MS })] });
  assert.deepEqual(await purchase(order(), f.deps), { outcome: 'included', blockHeight: 12 });
  assert.equal(f.log.includes('seal'), false);
});

test('an in-flight purchase of ANOTHER id or contract does not count and is kept', async () => {
  const others = [entry({ id: '22'.repeat(32) }), entry({ contractAddress: 'be'.repeat(32) })];
  const f = fake([{}], { journal: others });
  assert.equal((await purchase(order(), f.deps)).outcome, 'sealed');
  assert.deepEqual(f.journal().slice(0, 2), others);
});

test('expired without being included (block after TTL + margin): it is forgotten and a new one sealed', async () => {
  const f = fake([{}], { journal: [entry({ ttl: NOW - EXPIRY_MARGIN_MS - 1, balancing: 'old' })] });
  assert.deepEqual(await purchase(order(), f.deps), { outcome: 'sealed', tx: 'a1', expiresAt: TTL });
  assert.deepEqual(f.journal().map((p) => p.balancing), ['b1'], 'the expired one was deleted, the new one remains');
  assert.equal(f.log.some((l) => l.startsWith('giveBack')), false, 'the SDK frees an expired booking by itself');
});

test('the barrier of a lost journal blocks any id until it expires (and is not deleted on seeing another leaf)', async () => {
  const barrier: Purchase = { id: BARRIER_ID, contractAddress: BARRIER_ID, ttl: TTL };
  const f = fake([{}, {}, { included: true }], { journal: [barrier] });
  assert.deepEqual(await purchase(order(), f.deps), { outcome: 'included', blockHeight: 13 });
  assert.equal(f.log.includes('seal'), false);
  assert.deepEqual(f.journal(), [barrier]);
});

test('the expired barrier is removed and the purchase goes ahead', async () => {
  const barrier: Purchase = { id: BARRIER_ID, contractAddress: BARRIER_ID, ttl: NOW - EXPIRY_MARGIN_MS - 1 };
  const f = fake([{}], { journal: [barrier] });
  await purchase(order(), f.deps);
  assert.ok(f.log.includes('seal'));
  assert.deepEqual(f.journal().map((p) => p.id), [ID], 'the expired barrier was removed');
});

test('cancelling after sealing and before recording gives the coins back and hands nothing out', async () => {
  const f = fake([{}]);
  const seal = f.deps.seal;
  f.deps.seal = async (o) => { const s = await seal(o); f.controller.abort(); return s; };
  assert.equal((await appError(purchase(order(), f.deps))).code, codes.CANCELLED);
  assert.deepEqual(f.log, ['lock', 'seal', 'giveBack b1']);
  assert.deepEqual(f.journal(), []);
});

test('if it cannot be recorded in the journal, it gives the coins back and hands nothing out', async () => {
  const f = fake([{}]);
  f.deps.journal.write = () => { throw new Error('disk full'); };
  await assert.rejects(purchase(order(), f.deps), /disk full/);
  assert.deepEqual(f.log, ['lock', 'seal', 'giveBack b1']);
});

test('a failure while sealing (proof, funds) records nothing', async () => {
  const f = fake([{}]);
  f.deps.seal = async () => { throw new AppError(codes.INSUFFICIENT_FUNDS, 'Insufficient funds', { asset: 'token' }); };
  assert.equal((await appError(purchase(order(), f.deps))).code, codes.INSUFFICIENT_FUNDS);
  assert.deepEqual(f.journal(), []);
});

test('cancelling while waiting leaves the journal intact', async () => {
  const f = fake([{}], { journal: [entry()] });
  f.deps.wait = async () => { throw new AppError(codes.CANCELLED, 'Cancelled'); };
  assert.equal((await appError(purchase(order(), f.deps))).code, codes.CANCELLED);
  assert.deepEqual(f.journal(), [entry()]);
});

test('while waiting it tolerates transient read failures (with growing backoff)', async () => {
  const down = async () => { throw new AppError(codes.UPSTREAM_UNAVAILABLE, 'Indexer unavailable'); };
  const f = fake([{}], { journal: [entry()], reads: [async () => ({}), down, down, async () => ({ included: true })] });
  assert.deepEqual(await purchase(order(), f.deps), { outcome: 'included', blockHeight: 14 });
  assert.deepEqual(f.log.filter((l) => l.startsWith('wait')), [`wait ${POLL_MS}`, `wait ${POLL_MS}`, `wait ${2 * POLL_MS}`]);
});

test('reports the wait only once even over several rounds', async () => {
  const f = fake([{}, {}, {}, {}, { included: true }], { journal: [entry()] });
  await purchase(order(), f.deps);
  assert.deepEqual(f.notes, [{ stage: 'waiting-inclusion', data: { expiresAt: TTL } }]);
});

test(`…but not ${MAX_READ_FAILURES} in a row, nor before starting to wait`, async () => {
  const down = async () => { throw new AppError(codes.UPSTREAM_UNAVAILABLE, 'Indexer unavailable'); };
  const first = fake([{}], { reads: [down] });
  assert.equal((await appError(purchase(order(), first.deps))).code, codes.UPSTREAM_UNAVAILABLE);
  const many = fake([{}], { journal: [entry()], reads: [async () => ({}), ...Array(MAX_READ_FAILURES).fill(down)] });
  assert.equal((await appError(purchase(order(), many.deps))).code, codes.UPSTREAM_UNAVAILABLE);
  const other = fake([{}], { journal: [entry()], reads: [async () => ({}), async () => { throw new Error('boom'); }] });
  await assert.rejects(purchase(order(), other.deps), /boom/);
});

// --- wallet.releasePurchase ---------------------------------------------------------------------------------

test('releaseOf validates contract, id and expiresAt', () => {
  assert.deepEqual(releaseOf({ contractAddress: ADDRESS, id: ID, expiresAt: TTL }).ttl, TTL);
  for (const bad of [null, { contractAddress: ADDRESS, id: ID }, { contractAddress: ADDRESS, id: ID, expiresAt: 0 },
    { contractAddress: ADDRESS, id: ID, expiresAt: 1.5 }, { contractAddress: ADDRESS, id: 'zz', expiresAt: TTL }]) {
    assert.throws(() => releaseOf(bad));
  }
});

test('a refused purchase is forgotten and its coins given back: the next call seals a new one at once', async () => {
  const f = fake([{}], { journal: [entry({ id: '22'.repeat(32) })] });
  const first = await purchase(order(), f.deps);
  assert.equal(first.outcome, 'sealed');
  const release = releaseOf({ contractAddress: ADDRESS, id: ID, expiresAt: TTL });
  assert.deepEqual(await releasePurchase(f.deps, release), { released: true });
  assert.deepEqual(f.journal().map((p) => p.id), ['22'.repeat(32)], 'only its entry goes');
  assert.ok(f.log.includes('giveBack b1'));
  assert.deepEqual(await purchase(order(), f.deps), { outcome: 'sealed', tx: 'a2', expiresAt: TTL }, 'no wait');
});

test('releasing one that is not there (another TTL, already gone, the barrier) does nothing', async () => {
  const barrier: Purchase = { id: BARRIER_ID, contractAddress: BARRIER_ID, ttl: TTL };
  const f = fake([{}], { journal: [entry(), barrier] });
  for (const expiresAt of [TTL + 1, TTL - 1]) {
    assert.deepEqual(await releasePurchase(f.deps, releaseOf({ contractAddress: ADDRESS, id: ID, expiresAt })), { released: false });
  }
  assert.deepEqual(f.journal(), [entry(), barrier]);
  assert.deepEqual(f.log, ['lock', 'lock'], 'nothing given back or saved');
});

// The release gives the coins back from the journal's copy of the balancing (serialized, then read again), not from
// the object that booked them: the ledger matches a reverted transaction to the coins by its inputs.
test('the coins a purchase booked come back from a reloaded copy of its balancing', () => {
  const keys = ZswapSecretKeys.fromSeed(new Uint8Array(32).fill(7));
  const color = sampleRawTokenType();
  const held = new ZswapLocalState().insertCoin(keys, createShieldedCoinInfo(color, 100n));
  const [coin] = [...held.coins];
  const [booked, input] = held.spend(keys, coin, 0);
  assert.equal(booked.pendingSpends.size, 1, 'booked');
  const balancing = Transaction.fromParts('undeployed', ZswapOffer.fromInput(input, color, 100n)).serialize();
  const released = booked.revertTransaction(readUnproven(balancing));
  assert.equal(released.pendingSpends.size, 0);
  assert.deepEqual([...released.coins].map((c) => c.value), [100n], 'spendable again');
});

test('a give-back that fails is logged (without details) and does not stop the release', async () => {
  const lines: string[] = [];
  const original = console.error;
  console.error = (...args: unknown[]) => void lines.push(args.join(' '));
  try {
    const state = { subscribe: (next: (s: unknown) => void) => (next({ protocolVersion: 1n }), { unsubscribe: () => {} }) };
    const revertTransaction = () => Promise.reject(new Error('secret detail'));
    const wallet = { wallet: { state, revertTransaction }, save: async () => {} } as unknown as OpenWallet;
    await releaseDeps(wallet).giveBack(new Uint8Array([1, 2, 3]));
  } finally {
    console.error = original;
  }
  assert.deepEqual(lines, ['[sidecar] wallet: could not give back the coins of a purchase']);
});
