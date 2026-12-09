import { after, test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, unlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { OnionHost } from '../src/onion-host.ts';
import { capturingLogger } from './smtp-helpers.ts';

const root = mkdtempSync(path.join(tmpdir(), 'nightmail-onion-'));
after(() => rmSync(root, { recursive: true, force: true }));

const A = `${'a2'.repeat(28)}.onion`;
const B = `${'b3'.repeat(28)}.onion`;

test('no file: no address and one warning; the address is taken once the file appears', () => {
  const file = path.join(mkdtempSync(path.join(root, 'd-')), 'correo');
  const logs: string[] = [];
  const onion = new OnionHost(file, capturingLogger(logs));
  onion.refresh();
  onion.refresh();
  assert.equal(onion.host, undefined);
  assert.equal(logs.filter((l) => l.startsWith('warn ')).length, 1, 'warned once, not on every read');
  assert.match(logs[0]!, /\(ENOENT\): running without the onion address/);
  writeFileSync(file, `${A}\n`);
  onion.refresh();
  assert.equal(onion.host, A);
  assert.ok(logs.some((l) => l === `info onion address ${A}: requests signed for it are accepted`));
});

test('a missing or broken file keeps the last valid address; a new valid one replaces it', () => {
  const file = path.join(mkdtempSync(path.join(root, 'd-')), 'correo');
  const logs: string[] = [];
  const onion = new OnionHost(file, capturingLogger(logs));
  writeFileSync(file, A);
  onion.refresh();
  unlinkSync(file); // tor removes it at every start before writing it again
  onion.refresh();
  assert.equal(onion.host, A);
  assert.match(logs.at(-1)!, new RegExp(`still accepting ${A}`));
  writeFileSync(file, 'not an onion address');
  onion.refresh();
  assert.equal(onion.host, A);
  writeFileSync(file, `${B}\n`); // restored or new keys
  onion.refresh();
  assert.equal(onion.host, B);
});

test('start reads at once and then on its timer; the returned function stops it', async () => {
  const file = path.join(mkdtempSync(path.join(root, 'd-')), 'correo');
  const onion = new OnionHost(file, capturingLogger([]));
  const stop = onion.start(5);
  assert.equal(onion.host, undefined);
  writeFileSync(file, A);
  await new Promise((resolve) => setTimeout(resolve, 40));
  assert.equal(onion.host, A);
  stop();
  writeFileSync(file, B);
  await new Promise((resolve) => setTimeout(resolve, 40));
  assert.equal(onion.host, A, 'stopped: not read again');
});
