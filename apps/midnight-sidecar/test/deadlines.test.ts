// The sidecar's network deadlines (src/deadlines.ts) keep the relations that make them work through Tor.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  CONNECT_TIMEOUT_MS, HEAD_TIMEOUT_MS, INDEXER_TIMEOUT_MS, PING_INDEXER_TIMEOUT_MS, PING_PROVER_TIMEOUT_MS,
} from '../src/deadlines.ts';

test('an indexer read has room to connect through Tor and then get its answer', () => {
  assert.ok(INDEXER_TIMEOUT_MS >= CONNECT_TIMEOUT_MS + 30_000);
});

test('checks through Tor wait longer than a cold circuit took (7.6 s and 8.7 s measured)', () => {
  assert.ok(PING_INDEXER_TIMEOUT_MS >= 10_000);
  assert.ok(HEAD_TIMEOUT_MS >= 10_000);
});

test('the proof server, on this machine, is still checked quickly', () => {
  assert.ok(PING_PROVER_TIMEOUT_MS <= 5_000);
});
