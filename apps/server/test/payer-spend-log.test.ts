// The payer's daily spending on disk: by the hour, 0600, and an unreadable file stops the payer.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DailyCap } from '../src/payer/accounting.ts';
import { readSpendLog, SpendLogUnreadableError, writeSpendLog } from '../src/payer/spend-log.ts';

const HOUR = 3_600_000;

function tempDir(t: { after(fn: () => void): void }): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'nm-spend-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test('written and read back by the hour, as decimal strings, in a 0600 file', (t) => {
  const dir = tempDir(t);
  assert.deepEqual(readSpendLog(dir), new Map(), 'no file: nothing spent');
  writeSpendLog(dir, new Map([[5 * HOUR, 10n ** 18n], [6 * HOUR, 7n]]));
  assert.deepEqual(readSpendLog(dir), new Map([[5 * HOUR, 10n ** 18n], [6 * HOUR, 7n]]));
  const file = path.join(dir, 'payer-spend.json');
  assert.deepEqual(JSON.parse(readFileSync(file, 'utf8')), { version: 1, hours: { [5 * HOUR]: '1000000000000000000', [6 * HOUR]: '7' } });
  if (process.platform !== 'win32') assert.equal(statSync(file).mode & 0o777, 0o600);
});

test('an unreadable file is an error, never a fresh day', (t) => {
  const dir = tempDir(t);
  const file = path.join(dir, 'payer-spend.json');
  for (const bad of ['{', '{"version":2,"hours":{}}', '{"version":1,"hours":{"123":"1"}}', `{"version":1,"hours":{"${HOUR}":"-1"}}`, `{"version":1,"hours":{"${HOUR}":1}}`]) {
    writeFileSync(file, bad);
    assert.throws(() => readSpendLog(dir), SpendLogUnreadableError, bad);
  }
});

test('DailyCap: a spend leaves the window 24 to 25 hours later; it tells onChange after each spend', () => {
  const saved: Map<number, bigint>[] = [];
  const cap = new DailyCap(100n, new Map([[0, 40n]]), (spends) => saved.push(new Map(spends)));
  assert.equal(cap.spent(HOUR / 2), 40n);
  cap.record(30n, 3 * HOUR + 5);
  assert.deepEqual(saved, [new Map([[0, 40n], [3 * HOUR, 30n]])]);
  assert.equal(cap.allows(30n, 3 * HOUR), true);
  assert.equal(cap.allows(31n, 3 * HOUR), false);
  assert.equal(cap.retryAfterMs(3 * HOUR), 22 * HOUR);
  assert.equal(cap.spent(24 * HOUR), 70n, 'the first hour is still in the window at its 24th hour');
  assert.equal(cap.spent(25 * HOUR), 30n);
  assert.equal(cap.fits(100n), true);
  assert.equal(cap.fits(101n), false);
});
