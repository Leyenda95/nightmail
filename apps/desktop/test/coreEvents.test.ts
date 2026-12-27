// UI state of the background wallet sync and of locking: `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';
import type { AppEvent } from '../src/bindings/AppEvent.ts';
import { IDLE_PASS } from '../src/pending.ts';
import { INITIAL, reduce, sendingBeforeExit, sendingBeforeExitFailed, withoutSession, withTorRead, type CoreState } from '../src/useCoreEvents.ts';

const run = (events: AppEvent[], from: CoreState = INITIAL) => events.reduce(reduce, from);
const sync = (percent: number | null): AppEvent => ({ kind: 'walletBackgroundSync', percent });
const ended: AppEvent = { kind: 'walletBackgroundSyncEnded' };

test('the background wallet sync: shown from its start, its percentage follows, its end clears it', () => {
  assert.equal(INITIAL.walletSync, null);
  const started = run([sync(null)]);
  assert.deepEqual(started.walletSync, { percent: null }, 'shown from the start, before any percentage');
  assert.deepEqual(run([sync(null), sync(12), sync(57)]).walletSync, { percent: 57 }, 'the latest percentage');
  assert.equal(run([sync(null), sync(40), ended]).walletSync, null, 'its end clears it');
  assert.equal(run([ended]).walletSync, null, 'an end without a start changes nothing');
  assert.deepEqual(run([sync(null), ended, sync(3)]).walletSync, { percent: 3 }, 'a later one (next session) shows again');
});

test('the balance the background sync read is kept for the wallet card, and forgotten on locking', () => {
  assert.equal(INITIAL.walletRead, null);
  const wallet = { token: '40', faucet: true };
  const read: AppEvent = { kind: 'walletBackgroundSynced', wallet };
  const state = run([sync(null), sync(90), read, ended]);
  assert.deepEqual(state.walletRead, wallet);
  assert.equal(state.walletSync, null, 'its end still clears the progress');
  assert.equal(run([sync(null), ended]).walletRead, null, 'a failed sync brings no balance');
  assert.equal(withoutSession(state).walletRead, null);
});

test('the background wallet sync is not an operation: it never reaches the per-operation progress', () => {
  const state = run([sync(null), sync(80), ended]);
  assert.deepEqual(state.progress, {}, 'no operation card shows it as its own progress');
  // The other state is untouched too.
  assert.deepEqual({ ...state, walletSync: null }, INITIAL);
  // An operation's own sync still goes through `progress`, apart from the background one.
  const op: AppEvent = { kind: 'progress', event: { op: 7, progress: { stage: 'walletSyncing', percent: 20 } } };
  const both = run([sync(50), op]);
  assert.deepEqual(both.progress, { 7: { stage: 'walletSyncing', percent: 20 } });
  assert.deepEqual(both.walletSync, { percent: 50 });
});

test('only the wallet card shows the background sync', () => {
  const dir = new URL('../src/screens/', import.meta.url);
  const users = readdirSync(dir)
    .filter((f) => f.endsWith('.tsx'))
    .filter((f) => /<BackgroundWalletSync\b/.test(readFileSync(new URL(f, dir), 'utf8')));
  assert.deepEqual(users, ['WalletSection.tsx']);
  const app = readFileSync(new URL('../src/App.tsx', import.meta.url), 'utf8');
  assert.ok(!/<BackgroundWalletSync\b|walletSync/.test(app), 'App.tsx does not show it');
});

test('locking forgets the background sync (its end never arrives) and the resume notice, nothing else', () => {
  const failed: AppEvent = { kind: 'resumeFailed', error: { code: 'internal' } };
  const before = run([sync(null), sync(33), { kind: 'resumeStarted' }, failed, { kind: 'pendingChanged' }]);
  assert.notEqual(before.walletSync, null);
  assert.notEqual(before.resumeError, null);
  const after = withoutSession(before);
  assert.equal(after.walletSync, null, 'cleared on lock');
  assert.deepEqual([after.resume, after.resumeError, after.resumePass], [null, null, IDLE_PASS]);
  assert.equal(after.pendingTick, before.pendingTick, 'the rest stays');
  assert.equal(withoutSession(INITIAL).walletSync, null, 'nothing running: still nothing');
  // After the lock, the next session starts its own sync.
  assert.deepEqual(reduce(after, sync(null)).walletSync, { percent: null });
});

test('a retry that finishes an address or finds a plan has the lists read again; one that finishes nothing does not', () => {
  const resumed = (addresses: number, bonosIncluded: number): AppEvent => ({
    kind: 'resumed',
    report: { bonosIncluded, bonosError: null, addresses, needsName: [], failed: [] },
  });
  assert.equal(run([{ kind: 'resumeStarted' }, resumed(1, 0)]).syncTick, INITIAL.syncTick + 1, 'the address shows up');
  assert.equal(run([{ kind: 'resumeStarted' }, resumed(0, 1)]).syncTick, INITIAL.syncTick + 1, 'the plan too');
  assert.equal(run([{ kind: 'resumeStarted' }, resumed(0, 0)]).syncTick, INITIAL.syncTick);
});

test('Tor: the latest state is kept and locking does not forget it (Tor belongs to the app, not the session)', () => {
  assert.equal(INITIAL.tor, null);
  const connecting: AppEvent = {
    kind: 'tor',
    tor: { status: { state: 'connecting', percent: 40, problem: null }, localDirect: false, withoutTor: false, noInternet: false },
  };
  const ready: AppEvent = { kind: 'tor', tor: { status: { state: 'ready' }, localDirect: true, withoutTor: false, noInternet: false } };
  const state = run([connecting, ready]);
  assert.deepEqual(state.tor, { status: { state: 'ready' }, localDirect: true, withoutTor: false, noInternet: false });
  assert.deepEqual(withoutSession(state).tor, state.tor);
});

test('Tor: the state read on mounting fills in only what no event has said yet (an event is always newer)', () => {
  const read = { status: { state: 'connecting', percent: 10, problem: null }, localDirect: false, withoutTor: false, noInternet: false } as const;
  assert.deepEqual(withTorRead(INITIAL, read).tor, read, 'nothing heard yet: the read counts');
  const ready: AppEvent = { kind: 'tor', tor: { status: { state: 'ready' }, localDirect: false, withoutTor: false, noInternet: false } };
  const heard = run([ready]);
  assert.equal(withTorRead(heard, read), heard, 'an event came first: the older read is dropped');
});

test('proof of work: the notice shows while the core says it is solving, and goes with its end', () => {
  assert.equal(INITIAL.powSolving, false);
  const on: AppEvent = { kind: 'pow', solving: true };
  const off: AppEvent = { kind: 'pow', solving: false };
  assert.equal(run([on]).powSolving, true);
  assert.equal(run([on, off]).powSolving, false);
  assert.equal(run([on, off, on]).powSolving, true, 'another slow solve later');
});

test('closing with mail not sent yet only asks; a busy wallet asks and puts the exit off', () => {
  const asked = run([{ kind: 'exitDeferred', busy: 'sending' }]);
  assert.equal(asked.exitAsk, 'sending');
  assert.equal(asked.exitDeferred, null, 'no "closes on its own" strip until «Enviar ahora y cerrar»');
  const paying = run([{ kind: 'exitDeferred', busy: 'payment' }]);
  assert.equal(paying.exitAsk, 'payment');
  assert.equal(paying.exitDeferred, 'payment');
  const going = { ...INITIAL, exitDeferred: 'sending' as const };
  assert.equal(run([{ kind: 'exitDeferred', busy: 'sending' }], going), going, 'closed again while it goes: no question');
});

test('«Enviar ahora y cerrar» that does not reach the core takes the "closes on its own" strip away too', () => {
  const asked = run([{ kind: 'exitDeferred', busy: 'sending' }]);
  const going = sendingBeforeExit(asked);
  assert.deepEqual([going.exitAsk, going.exitDeferred], [null, 'sending']);
  const failed = sendingBeforeExitFailed(going);
  assert.deepEqual([failed.exitAsk, failed.exitDeferred], [null, null], 'the app stays open, and nothing says it will close');
  // A wallet operation that put the exit off meanwhile keeps its own strip.
  const paying = sendingBeforeExitFailed(run([{ kind: 'exitDeferred', busy: 'payment' }], going));
  assert.equal(paying.exitDeferred, 'payment');
  // Both screens hand the failure to it.
  for (const file of ['../src/App.tsx', '../src/screens/Main.tsx']) {
    assert.match(readFileSync(new URL(file, import.meta.url), 'utf8'), /onSendFailed=\{events\.sendingBeforeExitFailed\}/, file);
  }
  assert.match(readFileSync(new URL('../src/screens/ExitDialog.tsx', import.meta.url), 'utf8'), /sendNowAndExit\(\)\.catch\(onSendFailed\)/);
});
