// One-line log for the wallet SDK's sync errors (wallet/syncLog.ts): the SDK prints each failed sync pass with
// `Console.error(error)` before retrying it, which dumped a 13-line stack with "[object ErrorEvent]" and no prefix.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Data } from 'effect';
import { describeWalletSyncError, installWalletSyncLog } from '../src/wallet/syncLog.ts';

// The same shape as the SDK's SyncWalletError (Data.TaggedError('Wallet.Sync')) wrapping the indexer client's error.
class SyncWalletError extends Data.TaggedError('Wallet.Sync')<{ message: string; cause?: unknown }> {}

const PKG = {
  shielded: 'wallet-sdk-shielded/dist/v2/Sync.js:332:169',
  unshielded: 'wallet-sdk-unshielded-wallet/dist/v2/Sync.js:96:261',
  dust: 'wallet-sdk-dust-wallet/dist/v2/Sync.js:505:240',
};

function syncError(message: string, at: string | undefined, cause?: unknown): SyncWalletError {
  const err = new SyncWalletError(cause === undefined ? { message } : { message, cause });
  err.stack = `Wallet.Sync: ${message}\n${at ? `    at file:///app/node_modules/@midnightntwrk/${at}\n` : ''}`
    + '    at file:///app/node_modules/effect/dist/esm/internal/cause.js:280:78';
  return err;
}

test('a WebSocket error event: which wallet, what happened, and that it retries', () => {
  assert.equal(describeWalletSyncError([syncError('[object ErrorEvent]', PKG.shielded)]),
    'wallet sync (shielded) lost connection: WebSocket error (the SDK keeps no detail), retrying');
  assert.equal(describeWalletSyncError([syncError('[object ErrorEvent]', PKG.unshielded)]),
    'wallet sync (unshielded) lost connection: WebSocket error (the SDK keeps no detail), retrying');
  assert.equal(describeWalletSyncError([syncError('[object CloseEvent]', PKG.dust)]),
    'wallet sync (dust) lost connection: WebSocket closed, retrying');
});

test('any other sync failure: its first line, with URLs cut to the host, and its cause', () => {
  const key = 'previewKEYkeyKEY123';
  const err = syncError(`connect failed to wss://indexer.example.io/api/v4/graphql/ws?project_id=${key}\nsecond line`,
    PKG.dust, new TypeError('fetch failed'));
  const line = describeWalletSyncError([err]);
  assert.equal(line, 'wallet sync (dust) interrupted: connect failed to wss://indexer.example.io/…, '
    + 'cause TypeError: fetch failed, retrying');
  assert.ok(!line?.includes(key));
  assert.equal(describeWalletSyncError([syncError('Sync subscription ended', undefined)]),
    'wallet sync interrupted: Sync subscription ended, retrying', 'without the package in the stack, no wallet name');
  const long = describeWalletSyncError([syncError('x'.repeat(1000), PKG.shielded)]) ?? '';
  assert.ok(long.length < 300, 'a long message is cut');
});

test('anything else is not touched', () => {
  assert.equal(describeWalletSyncError([new Error('boom')]), undefined);
  assert.equal(describeWalletSyncError(['[payer] fatal:', 'x']), undefined);
  assert.equal(describeWalletSyncError([syncError('[object ErrorEvent]', PKG.shielded), 'more']), undefined);
  assert.equal(describeWalletSyncError([{ _tag: 'Wallet.Sync', message: 'not an Error' }]), undefined);
});

test('installWalletSyncLog: sync errors become one line, everything else reaches console.error unchanged', () => {
  const printed: unknown[][] = [];
  const target = { error: (...args: unknown[]) => { printed.push(args); } };
  const lines: string[] = [];
  installWalletSyncLog((line) => lines.push(line), target);
  target.error(syncError('[object ErrorEvent]', PKG.unshielded));
  target.error('[payer] DUST registration failed, will retry:', 'Error: x');
  assert.deepEqual(lines, ['wallet sync (unshielded) lost connection: WebSocket error (the SDK keeps no detail), retrying']);
  assert.deepEqual(printed, [['[payer] DUST registration failed, will retry:', 'Error: x']]);
});

test('non-string message or cause message does not throw and still gives one line', () => {
  const err = syncError('x', PKG.shielded, Object.assign(new Error('c'), { message: { a: 1 } }));
  (err as { message: unknown }).message = 42;
  const line = describeWalletSyncError([err]);
  assert.equal(typeof line, 'string');
  assert.ok(!line?.includes('\n'));
});

test('installWalletSyncLog: a failing write falls back to the original console.error', () => {
  const printed: unknown[][] = [];
  const target = { error: (...args: unknown[]) => { printed.push(args); } };
  installWalletSyncLog(() => { throw new Error('disk full'); }, target);
  const err = syncError('[object ErrorEvent]', PKG.dust);
  assert.doesNotThrow(() => target.error(err));
  assert.deepEqual(printed, [[err]]);
});
