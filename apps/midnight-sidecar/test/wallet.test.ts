import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { ShieldedWallet, WalletSeeds } from '@midnightntwrk/wallet-sdk';
import { AppError, codes } from '../src/codes.ts';
import {
  abortable, balanceOf, cancelled, configuration, currentState, findInError, insufficientFunds, isInsufficientFunds,
  quietHistory, quietShieldedWallet, restoreOr, serialQueue, shieldedKeys, syncedState, syncPercent, waitForSync,
  walletUnavailable, wipeSeeds, withPersistence, withTimeout,
  type OpenWallet, type Shielded,
} from '../src/wallet.ts';
import { type SavedWallet, WalletFiles } from '../src/walletFiles.ts';
import { amountOf, walletHandlers } from '../src/walletHandlers.ts';
import { createHandlers } from '../src/handlers.ts';
import { appError, ctx, json, type Notification } from './helpers.ts';

/** The SDK's sync progress: `isStrictlyComplete` once every relevant event is applied. */
const progress = (applied: bigint, highest: bigint) =>
  ({ appliedIndex: applied, highestRelevantWalletIndex: highest, isStrictlyComplete: () => highest > 0n && applied >= highest });

// --- syncPercent ---------------------------------------------------------------------------------

test('syncPercent gives null while the highest index is 0', () => {
  assert.equal(syncPercent({ progress: progress(0n, 0n) }), null);
});

test('syncPercent gives the percentage and does not exceed 100', () => {
  assert.equal(syncPercent({ progress: progress(10n, 100n) }), 10);
  assert.equal(syncPercent({ progress: progress(1n, 3n) }), 33);
  assert.equal(syncPercent({ progress: progress(300n, 100n) }), 100);
});

// --- balanceOf -----------------------------------------------------------------------------------

test('balanceOf gives the non-empty shielded tokens in decimal, and nothing else', () => {
  const state = { progress: progress(5n, 5n), balances: { aa: 10n, bb: 0n, cc: 18446744073709551615n } };
  assert.deepEqual(balanceOf(state as never), {
    synced: true, tokens: [{ color: 'aa', amount: '10' }, { color: 'cc', amount: '18446744073709551615' }],
  });
});

test('balanceOf without tokens gives an empty list, and not synced while it lags', () => {
  assert.deepEqual(balanceOf({ progress: progress(1n, 5n), balances: {} } as never), { synced: false, tokens: [] });
});

// --- errors --------------------------------------------------------------------------------------

test('isInsufficientFunds recognizes the SDK tag inside the error, not in text', () => {
  assert.equal(isInsufficientFunds({ _tag: 'Wallet.InsufficientFunds', tokenType: 'ab'.repeat(32) }), true);
  assert.equal(isInsufficientFunds(new Error('x', { cause: { _tag: 'Wallet.InsufficientFunds' } })), true);
  assert.equal(isInsufficientFunds({ [Symbol('cause')]: { _tag: 'Wallet.InsufficientFunds' } }), true);
  assert.equal(isInsufficientFunds(new Error('Wallet.InsufficientFunds')), false);
  assert.equal(isInsufficientFunds(null), false);
  assert.equal(isInsufficientFunds('texto'), false);
});

test('findInError finds the object, respects the depth limit and does not get lost in cycles', () => {
  const target = { hit: true };
  const isHit = (o: Record<PropertyKey, unknown>) => o.hit === true;
  assert.equal(findInError({ a: { b: target } }, isHit), target);
  assert.equal(findInError(target, isHit), target);
  assert.equal(findInError('texto', isHit), undefined);
  assert.equal(findInError(null, isHit), undefined);
  // depth: with depth 8 it reaches 8 levels of nesting, not 9
  const nest = (n: number) => { let o: object = target; for (let i = 0; i < n; i++) o = { next: o }; return o; };
  assert.equal(findInError(nest(8), isHit), target);
  assert.equal(findInError(nest(9), isHit), undefined);
  assert.equal(findInError(nest(3), isHit, 2), undefined);
  assert.equal(findInError(nest(2), isHit, 2), target);
  // cycles
  const a: Record<string, unknown> = {};
  const b: Record<string, unknown> = { a };
  a.b = b;
  assert.equal(findInError(a, isHit), undefined);
  a.c = target;
  assert.equal(findInError(a, isHit), target);
  // does not look inside message or stack
  assert.equal(findInError({ message: target, stack: target }, isHit), undefined);
});

// --- abortable / withTimeout ---------------------------------------------------------------------

test('abortable gives the value of the promise, or its rejection', async () => {
  const signal = new AbortController().signal;
  assert.equal(await abortable(Promise.resolve(3), signal), 3);
  const boom = new Error('boom');
  await assert.rejects(abortable(Promise.reject(boom), signal), (e) => e === boom);
});

test('abortable: aborting gives CANCELLED and a later rejection of the promise is ignored', async () => {
  const abort = new AbortController();
  let fail!: (e: Error) => void;
  const p = abortable(new Promise<number>((_, reject) => { fail = reject; }), abort.signal);
  abort.abort();
  assert.equal((await appError(p)).code, codes.CANCELLED);
  fail(new Error('tarde'));
  await tick();
});

test('abortable with the signal already aborted gives CANCELLED', async () => {
  const abort = new AbortController();
  abort.abort();
  assert.equal((await appError(abortable(new Promise(() => {}), abort.signal))).code, codes.CANCELLED);
});

test('withTimeout gives the value, or the given error if it does not finish in time', async () => {
  assert.equal(await withTimeout(Promise.resolve('ok'), 1000, () => new Error('tarde')), 'ok');
  const late = new Error('tarde');
  await assert.rejects(withTimeout(new Promise(() => {}), 20, () => late), (e) => e === late);
  await assert.rejects(withTimeout(Promise.reject(new Error('boom')), 1000, () => new Error('tarde')), /boom/);
});

// --- wipeSeeds -----------------------------------------------------------------------------------

test('wipeSeeds zeroes every Uint8Array of the object and leaves the rest', () => {
  const seeds = { a: new Uint8Array([1, 2, 3]), b: Uint8Array.from([4, 5]), name: 'x', n: 5 };
  wipeSeeds(seeds);
  assert.deepEqual([...seeds.a], [0, 0, 0]);
  assert.deepEqual([...seeds.b], [0, 0]);
  assert.equal(seeds.name, 'x');
  assert.equal(seeds.n, 5);
});

test('the public wallet errors carry their code and data', () => {
  const u = walletUnavailable('not-synced');
  assert.ok(u instanceof AppError);
  assert.equal(u.code, codes.WALLET_UNAVAILABLE);
  assert.deepEqual(u.data, { reason: 'not-synced' });
  const f = insufficientFunds();
  assert.equal(f.code, codes.INSUFFICIENT_FUNDS);
  assert.deepEqual(f.data, { asset: 'token' }, 'the token is the only asset the user ever holds');
  assert.equal(cancelled().code, codes.CANCELLED);
});

// --- currentState / waitForSync ------------------------------------------------------------------

/** Fake wallet: its `state` observable emits the given values, one per tick, on subscription. */
function fakeWallet(states: unknown[]) {
  const tracker = { unsubscribed: 0 };
  const wallet = {
    state: {
      subscribe: (observer: ((s: unknown) => void) | { next: (s: unknown) => void }) => {
        const next = typeof observer === 'function' ? observer : observer.next;
        let stopped = false;
        (async () => {
          for (const s of states) {
            await new Promise((r) => setImmediate(r));
            if (stopped) return;
            next(s);
          }
        })();
        return { unsubscribe: () => { stopped = true; tracker.unsubscribed++; } };
      },
    },
  };
  return { wallet: wallet as unknown as Shielded, tracker };
}

const tick = () => new Promise((r) => setImmediate(r));
const unsynced = (a: bigint, h: bigint) => ({ progress: progress(a, h) });
const synced = () => ({ progress: progress(1n, 1n) });

test('currentState gives the first value and cancels the subscription', async () => {
  const { wallet, tracker } = fakeWallet([{ n: 1 }, { n: 2 }]);
  assert.deepEqual(await currentState(wallet), { n: 1 });
  await tick();
  assert.equal(tracker.unsubscribed, 1);
});

test('currentState without a value in time gives APP_INTERNAL', async () => {
  const { wallet } = fakeWallet([]);
  const e = await appError(currentState(wallet, 20));
  assert.equal(e.code, codes.APP_INTERNAL);
});

test('waitForSync reports progress only when it changes and returns the synced state', async () => {
  const done = synced();
  const { wallet, tracker } = fakeWallet([unsynced(0n, 0n), unsynced(0n, 0n), unsynced(10n, 100n), unsynced(10n, 100n), unsynced(50n, 100n), done]);
  const sent: Notification[] = [];
  const state = await waitForSync(wallet, ctx(undefined, sent));
  assert.equal(state as unknown, done);
  assert.deepEqual(sent.map((n) => n.params), [
    { requestId: 7, stage: 'syncing', percent: null },
    { requestId: 7, stage: 'syncing', percent: 10, applied: 10, highest: 100 },
    { requestId: 7, stage: 'syncing', percent: 50, applied: 50, highest: 100 },
  ]);
  assert.ok(sent.every((n) => n.method === 'progress'));
  await tick();
  assert.equal(tracker.unsubscribed, 1);
});

test('waitForSync repeats its last progress while the percentage does not move, and stops when synced', async () => {
  let push: (s: unknown) => void = () => {};
  const subscribe = (o: { next: (s: unknown) => void }) => ((push = o.next), { unsubscribe: () => {} });
  const wallet = { state: { subscribe } };
  const sent: Notification[] = [];
  const waiting = waitForSync(wallet as unknown as Shielded, ctx(undefined, sent), 5);
  push(unsynced(550n, 1000n));
  await new Promise((r) => setTimeout(r, 30));
  const repeats = sent.length;
  assert.ok(repeats >= 3, `the heartbeat repeated the progress (${repeats})`);
  assert.ok(sent.every((n) => JSON.stringify(n.params) === JSON.stringify(sent[0].params)));
  assert.deepEqual(sent[0].params, { requestId: 7, stage: 'syncing', percent: 55, applied: 550, highest: 1000 });
  push(synced());
  await waiting;
  const after = sent.length;
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(sent.length, after, 'no repeats once synced');
});

test('waitForSync rejects with the error of the state stream and stops repeating its progress', async () => {
  let observer: { next: (s: unknown) => void; error: (e: unknown) => void } | undefined;
  const wallet = { state: { subscribe: (o: typeof observer) => ((observer = o), { unsubscribe: () => {} }) } };
  const sent: Notification[] = [];
  const waiting = waitForSync(wallet as unknown as Shielded, ctx(undefined, sent), 5);
  observer?.next(unsynced(1n, 10n));
  const broken = new Error('stream');
  observer?.error(broken);
  await assert.rejects(waiting, (e) => e === broken);
  const after = sent.length;
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(sent.length, after, 'no repeats after the error');
});

test('waitForSync cancelled gives CANCELLED and unsubscribes', async () => {
  const { wallet, tracker } = fakeWallet([unsynced(1n, 10n), unsynced(2n, 10n), unsynced(3n, 10n)]);
  const abort = new AbortController();
  const p = waitForSync(wallet, ctx(abort.signal));
  setTimeout(() => abort.abort(), 0);
  assert.equal((await appError(p)).code, codes.CANCELLED);
  await tick();
  assert.equal(tracker.unsubscribed, 1);
});

test('waitForSync with the signal already cancelled gives CANCELLED', async () => {
  const { wallet } = fakeWallet([synced()]);
  const abort = new AbortController();
  abort.abort();
  assert.equal((await appError(waitForSync(wallet, ctx(abort.signal)))).code, codes.CANCELLED);
});

// --- amountOf ------------------------------------------------------------------------------------

test('amountOf accepts decimals from 1 to 2^64-1', () => {
  assert.equal(amountOf('1'), 1n);
  assert.equal(amountOf('18446744073709551615'), 18446744073709551615n);
});

test('amountOf rejects 0, negatives, leading zeros, non-strings and more than 2^64-1', () => {
  for (const bad of ['0', '-1', '01', '1.5', '', ' 1', '1e3', '18446744073709551616', '99999999999999999999', 1, 1n, null, undefined, {}]) {
    assert.throws(() => amountOf(bad), (e: unknown) => e instanceof Error, `should reject ${String(bad)}`);
  }
});

// --- wallet.* with no wallet open ----------------------------------------------------------------

async function ready() {
  const h = createHandlers({ initialized: null });
  await h.initialize(json('rpc/initialize.json'), ctx());
  return h;
}

const GOOD_OPEN = { seed: '00'.repeat(32), stateKey: '11'.repeat(32), stateDir: '/tmp/nm-never-created' };
const FAUCET = { tokenAddress: 'ab'.repeat(32), amount: '1' };
const RELEASE = { contractAddress: 'ab'.repeat(32), id: 'cd'.repeat(32), expiresAt: 1_800_000_000_000 };

test('wallet.balance, sync, faucet and releasePurchase without an open wallet give WALLET_UNAVAILABLE not-open', async () => {
  const h = await ready();
  for (const [method, params] of [['wallet.balance', null], ['wallet.sync', null], ['wallet.faucet', FAUCET],
    ['wallet.releasePurchase', RELEASE]] as const) {
    const e = await appError(h[method](params, ctx()));
    assert.equal(e.code, codes.WALLET_UNAVAILABLE, method);
    assert.deepEqual(e.data, { reason: 'not-open' }, method);
  }
});

test('wallet.close without an open wallet gives {}', async () => {
  const h = await ready();
  assert.deepEqual(await h['wallet.close'](null, ctx()), {});
});

test('the wallet.* methods before initialize give NOT_INITIALIZED', async () => {
  const h = createHandlers({ initialized: null });
  for (const [method, params] of [['wallet.open', GOOD_OPEN], ['wallet.close', null], ['wallet.sync', null], ['wallet.balance', null],
    ['wallet.releasePurchase', RELEASE]] as const) {
    assert.equal((await appError(h[method](params, ctx()))).code, codes.NOT_INITIALIZED, method);
  }
});

test('wallet.open rejects invalid params', async () => {
  const h = await ready();
  const bad: unknown[] = [
    null, 'x', [], {},
    { ...GOOD_OPEN, seed: undefined },
    { ...GOOD_OPEN, seed: '00'.repeat(31) },
    { ...GOOD_OPEN, seed: 'zz'.repeat(32) },
    { ...GOOD_OPEN, stateKey: undefined },
    { ...GOOD_OPEN, stateKey: '11'.repeat(16) },
    { ...GOOD_OPEN, stateKey: 'xy'.repeat(32) },
    { ...GOOD_OPEN, stateDir: 'relativa/dir' },
    { ...GOOD_OPEN, stateDir: undefined },
    { ...GOOD_OPEN, stateDir: 5 },
  ];
  for (const params of bad) {
    assert.equal((await appError(h['wallet.open'](params, ctx()))).code, codes.INVALID_PARAMS, JSON.stringify(params));
  }
});

// --- wallet.open / wallet.close while the wallet is still opening ---------------------------------

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

/** A fake open wallet that counts its closes; `closeGate` holds its close until resolved. */
function fakeOpenWallet(name: string, closeGate?: Promise<void>) {
  const state = { closed: 0 };
  const wallet = {
    shieldedAddress: `s-${name}`, restored: false, files: { discarded: false },
    close: async () => { await closeGate; state.closed++; },
  } as unknown as OpenWallet;
  return { wallet, state };
}

/** `wallet.*` handlers whose opens are the given promises, one per open, in order. */
function slowOpens(...opens: Promise<OpenWallet>[]) {
  const started = { count: 0 };
  const { handlers } = walletHandlers(() => ({}) as never, () => {
    const next = opens[started.count++];
    if (!next) throw new Error('unexpected open');
    return next;
  });
  return { h: handlers, started };
}

test('wallet.close while the wallet is still opening waits for the open and closes it: no wallet stays open', async () => {
  const first = deferred<OpenWallet>();
  const { h, started } = slowOpens(first.promise);
  const opening = h['wallet.open'](GOOD_OPEN, ctx());
  await tick();
  assert.equal(started.count, 1);
  let closed = false;
  const closing = h['wallet.close'](null, ctx()).then((r) => { closed = true; return r; });
  await tick();
  assert.equal(closed, false, 'the close waits for the open');
  const fake = fakeOpenWallet('a');
  first.resolve(fake.wallet);
  assert.deepEqual(await opening, { shieldedAddress: 's-a', restored: false, stateDiscarded: false });
  assert.deepEqual(await closing, {});
  assert.equal(fake.state.closed, 1, 'the wallet that finished opening was closed');
  assert.deepEqual((await appError(h['wallet.balance'](null, ctx()))).data, { reason: 'not-open' });
});

test('wallet.close during an open that fails closes nothing and a later open starts afresh', async () => {
  const first = deferred<OpenWallet>();
  const fake = fakeOpenWallet('b');
  const { h, started } = slowOpens(first.promise, Promise.resolve(fake.wallet));
  const opening = h['wallet.open'](GOOD_OPEN, ctx());
  await tick();
  const closing = h['wallet.close'](null, ctx());
  first.reject(walletUnavailable('in-use'));
  assert.deepEqual((await appError(opening)).data, { reason: 'in-use' });
  assert.deepEqual(await closing, {});
  assert.equal((await h['wallet.open'](GOOD_OPEN, ctx()) as { shieldedAddress: string }).shieldedAddress, 's-b');
  assert.equal(started.count, 2);
});

test('a wallet.open asked again while the first is still opening gets the same wallet, not already-open', async () => {
  const first = deferred<OpenWallet>();
  const { h, started } = slowOpens(first.promise);
  const opening = h['wallet.open'](GOOD_OPEN, ctx());
  await tick();
  const retried = h['wallet.open'](GOOD_OPEN, ctx());
  await tick();
  assert.equal(started.count, 1, 'one open only');
  first.resolve(fakeOpenWallet('c').wallet);
  const [a, b] = await Promise.all([opening, retried]);
  assert.deepEqual(a, b);
  assert.equal((a as { shieldedAddress: string }).shieldedAddress, 's-c');
  // Once open, another open is `already-open` as before.
  assert.deepEqual((await appError(h['wallet.open'](GOOD_OPEN, ctx()))).data, { reason: 'already-open' });
});

test('a wallet.open while the wallet is closing waits for the close and opens again', async () => {
  const closeGate = deferred<void>();
  const old = fakeOpenWallet('d', closeGate.promise);
  const fresh = fakeOpenWallet('e');
  const { h, started } = slowOpens(Promise.resolve(old.wallet), Promise.resolve(fresh.wallet));
  await h['wallet.open'](GOOD_OPEN, ctx());
  const closing = h['wallet.close'](null, ctx());
  const reopening = h['wallet.open'](GOOD_OPEN, ctx());
  await tick();
  assert.equal(started.count, 1, 'the new open waits for the close (the folder lock)');
  closeGate.resolve();
  await closing;
  assert.equal((await reopening as { shieldedAddress: string }).shieldedAddress, 's-e');
  assert.equal(started.count, 2);
  assert.equal(old.state.closed, 1);
});

test('a wallet.open waiting for a close does not open if another close is asked meanwhile (the last word was close)', async () => {
  const closeGate = deferred<void>();
  const old = fakeOpenWallet('f', closeGate.promise);
  const { h, started } = slowOpens(Promise.resolve(old.wallet), Promise.resolve(fakeOpenWallet('g').wallet));
  await h['wallet.open'](GOOD_OPEN, ctx());
  const firstClose = h['wallet.close'](null, ctx());
  const reopening = h['wallet.open'](GOOD_OPEN, ctx());
  const secondClose = h['wallet.close'](null, ctx());
  closeGate.resolve();
  assert.deepEqual(await firstClose, {});
  assert.deepEqual(await secondClose, {});
  assert.deepEqual((await appError(reopening)).data, { reason: 'not-open' });
  assert.equal(started.count, 1, 'no new open after the last close');
  assert.deepEqual((await appError(h['wallet.balance'](null, ctx()))).data, { reason: 'not-open' });
});

test('a joined wallet.open with a close asked meanwhile answers not-open, and the wallet is closed', async () => {
  const first = deferred<OpenWallet>();
  const { h } = slowOpens(first.promise);
  const opening = h['wallet.open'](GOOD_OPEN, ctx());
  await tick();
  const retried = h['wallet.open'](GOOD_OPEN, ctx());
  await tick();
  const closing = h['wallet.close'](null, ctx());
  const fake = fakeOpenWallet('h');
  first.resolve(fake.wallet);
  await opening;
  assert.deepEqual((await appError(retried)).data, { reason: 'not-open' });
  await closing;
  assert.equal(fake.state.closed, 1);
});

test('an open that never ends fails after the cap, later opens do not join it, and if it ends after all it is closed', async () => {
  const hung = deferred<OpenWallet>();
  const fresh = fakeOpenWallet('j');
  const opens = [hung.promise, Promise.resolve(fresh.wallet)];
  let count = 0;
  const { handlers: h } = walletHandlers(() => ({}) as never, () => opens[count++]!, 20);
  const e = await appError(h['wallet.open'](GOOD_OPEN, ctx()));
  assert.equal(e.code, codes.UPSTREAM_UNAVAILABLE);
  assert.equal((await h['wallet.open'](GOOD_OPEN, ctx()) as { shieldedAddress: string }).shieldedAddress, 's-j');
  assert.equal(count, 2, 'a new open, not the hung one');
  const late = fakeOpenWallet('late');
  hung.resolve(late.wallet);
  await tick();
  assert.equal(late.state.closed, 1, 'the late wallet has no owner: closed');
  assert.equal(fresh.state.closed, 0, 'the open wallet is untouched');
});

// --- restoreOr and the state saved before 0.3 ----------------------------------------------------

function tmpFiles() {
  const dir = mkdtempSync(path.join(tmpdir(), 'nm-wallet-test-'));
  return { dir, files: new WalletFiles(dir, new Uint8Array(32).fill(7)), cleanup: () => rmSync(dir, { recursive: true, force: true }) };
}

test('restoreOr without a stored state starts from scratch', async () => {
  let discards = 0;
  const files = { discardWallet: () => { discards++; } } as unknown as WalletFiles;
  assert.equal(await restoreOr(files, null, () => 'restored', () => 'fresh'), 'fresh');
  assert.equal(discards, 0);
});

test('restoreOr with a stored state restores it', async () => {
  assert.equal(await restoreOr({} as WalletFiles, 's', (s) => `restored ${s}`, () => 'fresh'), 'restored s');
});

test('restoreOr: if restoring fails it sets the state aside and starts from scratch', async () => {
  const t = tmpFiles();
  try {
    t.files.writeWallet({ owner: 'o', shielded: 's' });
    const saved = t.files.readWallet('o');
    assert.equal(await restoreOr(t.files, saved, () => { throw new Error('mal'); }, async () => 'fresh'), 'fresh');
    assert.equal(t.files.discarded, true);
    assert.equal(t.files.readWallet('o'), null);
  } finally {
    t.cleanup();
  }
});

/**
 * A profile from before 0.3: the facade saved its shielded part with the SDK's default `ShieldedWallet(cfg)`, next to
 * the NIGHT and DUST ones. The quiet wallet restores that shielded part as it is (same class, same keys), so the
 * profile opens without a resync. No network: a wallet is only created, serialized and restored here, never started.
 */
test('a shielded state saved by the facade before 0.3 restores in the quiet wallet unchanged', async () => {
  const t = tmpFiles();
  try {
    const cfg = configuration(json('rpc/initialize.json'));
    const seed = WalletSeeds.fromMasterSeed(new Uint8Array(32).fill(3)).shielded;
    const before = await ShieldedWallet(cfg).startWithSeed(seed);
    const oldState = await before.serializeState();
    await before.stop();
    const legacy = { address: 'mn_addr_undeployed1x', shielded: oldState, unshielded: 'u', dust: 'd' };
    t.files.writeWallet(legacy as unknown as SavedWallet);
    const owner = shieldedKeys(seed).v9.coinPublicKey;
    const saved = new WalletFiles(t.dir, new Uint8Array(32).fill(7)).readWallet(owner);
    assert.equal(saved, oldState);
    const after = quietShieldedWallet(cfg).restore(saved!);
    assert.equal(await after.serializeState(), oldState, 'the same state, nothing reset');
    const [a, b] = [await currentState(before as never), await currentState(after)];
    assert.equal(b.address.coinPublicKeyString(), a.address.coinPublicKeyString(), 'the same wallet');
    await after.stop();
  } finally {
    t.cleanup();
  }
});

test('quietHistory stores nothing and asks the indexer nothing', async () => {
  const { Effect } = await import('effect');
  const history = quietHistory();
  assert.equal(await Effect.runPromise(history.put() as never), undefined);
  const details = await Effect.runPromise(history.getTransactionDetails('ab'));
  assert.deepEqual(details.identifiers, []);
  assert.equal(details.hash, 'ab');
});

// --- serialQueue ---------------------------------------------------------------------------------

test('serialQueue does not overlap two operations', async () => {
  const run = serialQueue();
  const log: string[] = [];
  let release!: () => void;
  const gate = new Promise<void>((r) => { release = r; });
  const a = run(async () => { log.push('a-start'); await gate; log.push('a-end'); return 1; });
  const b = run(async () => { log.push('b-start'); return 2; });
  await tick();
  assert.deepEqual(log, ['a-start']);
  release();
  assert.deepEqual([await a, await b], [1, 2]);
  assert.deepEqual(log, ['a-start', 'a-end', 'b-start']);
});

test('serialQueue: a rejected operation does not block the next one', async () => {
  const run = serialQueue();
  const a = run(async () => { throw new Error('boom'); });
  const b = run(async () => 'ok');
  await assert.rejects(a, /boom/);
  assert.equal(await b, 'ok');
});

// --- withPersistence -----------------------------------------------------------------------------

function persistent() {
  const t = tmpFiles();
  const tracker = { stopped: 0, released: 0, serialized: 0 };
  const wallet = { serializeState: async () => { tracker.serialized++; return 'S'; }, stop: async () => { tracker.stopped++; } };
  const open = withPersistence({
    wallet: wallet as unknown as Shielded, files: t.files, owner: 'own', shieldedAddress: 'sh', restored: false,
  }, () => { tracker.released++; });
  return { wallet: open, tracker, ...t };
}

test('withPersistence: save writes the shielded state with its owner, and no NIGHT or DUST', async () => {
  const p = persistent();
  try {
    await p.wallet.save();
    assert.equal(p.files.readWallet('own'), 'S');
    assert.equal(p.files.readWallet('other'), null, 'another seed does not take it');
    assert.equal(await p.wallet.exclusive(async () => 5), 5);
  } finally {
    await p.wallet.close();
    p.cleanup();
  }
});

test('withPersistence: close saves, stops the SDK, deletes the key and releases only once', async () => {
  const p = persistent();
  try {
    await p.wallet.close();
    assert.deepEqual([p.tracker.serialized, p.tracker.stopped, p.tracker.released], [1, 1, 1]);
    assert.equal(new WalletFiles(p.dir, new Uint8Array(32).fill(7)).readWallet('own'), 'S');
    await p.wallet.close();
    assert.deepEqual([p.tracker.serialized, p.tracker.stopped, p.tracker.released], [1, 1, 1]);
  } finally {
    p.cleanup();
  }
});

test('withPersistence: close aborts signal and after closing the files throw not-open', async () => {
  const p = persistent();
  try {
    assert.equal(p.wallet.signal.aborted, false);
    await p.wallet.close();
    assert.equal(p.wallet.signal.aborted, true);
    assert.throws(() => p.files.readWallet('own'), (e: unknown) =>
      e instanceof AppError && e.code === codes.WALLET_UNAVAILABLE && (e.data as { reason: string }).reason === 'not-open');
  } finally {
    p.cleanup();
  }
});

test('withPersistence: close waits for what is in the queue to finish before the final save', async () => {
  const p = persistent();
  try {
    const log: string[] = [];
    let serializedAtEnd = -1;
    const op = p.wallet.exclusive(async () => {
      await new Promise<void>((resolve) => p.wallet.signal.addEventListener('abort', () => resolve(), { once: true }));
      await tick();
      serializedAtEnd = p.tracker.serialized;
      log.push('op-end');
    });
    await tick();
    const closing = p.wallet.close().then(() => log.push('closed'));
    await Promise.all([op, closing]);
    assert.deepEqual(log, ['op-end', 'closed']);
    assert.equal(serializedAtEnd, 0);
    assert.deepEqual([p.tracker.serialized, p.tracker.stopped], [1, 1]);
  } finally {
    p.cleanup();
  }
});

test('withPersistence: save after close gives WALLET_UNAVAILABLE not-open', async () => {
  const p = persistent();
  try {
    await p.wallet.close();
    const e = await appError(p.wallet.save());
    assert.equal(e.code, codes.WALLET_UNAVAILABLE);
    assert.deepEqual(e.data, { reason: 'not-open' });
  } finally {
    p.cleanup();
  }
});

test('withPersistence: close releases even if saving or stopping fail', async () => {
  const t = tmpFiles();
  let released = 0;
  const failing = { serializeState: async () => { throw new Error('serialize'); }, stop: async () => { throw new Error('stop'); } };
  const wallet = withPersistence({
    wallet: failing as unknown as Shielded, files: t.files, owner: 'own', shieldedAddress: 'sh', restored: false,
  }, () => { released++; });
  try {
    await assert.rejects(wallet.close(), /serialize/);
    assert.equal(released, 1);
  } finally {
    t.cleanup();
  }
});

// --- configuration -------------------------------------------------------------------------------

test('configuration: the indexer only (no node, no proof server) and the fork schedule', () => {
  const init = json('rpc/initialize.json');
  const c = configuration(init);
  assert.equal(c.networkId, init.network);
  assert.deepEqual(c.indexerClientConnection, { indexerHttpUrl: init.endpoints.indexer, indexerWsUrl: init.endpoints.indexerWs });
  assert.ok(c.forks && c.txHistoryStorage);
  assert.ok(!('relayURL' in c) && !('provingServerUrl' in c));
});

// --- syncedState ---------------------------------------------------------------------------------

test('syncedState with a lagging wallet gives WALLET_UNAVAILABLE not-synced', async () => {
  const { wallet } = fakeWallet([unsynced(1n, 5n)]);
  const e = await appError(syncedState({ wallet } as OpenWallet));
  assert.equal(e.code, codes.WALLET_UNAVAILABLE);
  assert.deepEqual(e.data, { reason: 'not-synced' });
});

test('syncedState with a synced wallet gives the state', async () => {
  const state = synced();
  const { wallet } = fakeWallet([state]);
  assert.equal((await syncedState({ wallet } as OpenWallet)) as unknown, state);
});
