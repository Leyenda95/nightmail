import { after, test } from 'node:test';
import assert from 'node:assert/strict';
import { createPrivateKey } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, statSync, unlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { makeKey, notice, order } from '../../../tools/detour.ts';
import { Bulletin } from '../src/mailbox/bulletin.ts';
import { detourFile, DetourNotice, NOTICE_BYTES } from '../src/mailbox/detour.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';
import { capturingLogger } from './smtp-helpers.ts';

const root = mkdtempSync(path.join(tmpdir(), 'nightmail-detour-'));
after(() => rmSync(root, { recursive: true, force: true }));
const T0 = 1_794_873_600;

/** The same vector as in the app (`mail/detour.rs`), for the key of seed 07…07. */
const VECTOR = '0101000000006b49d200000000006b49d200000000006b4a26606fdca24f89d962ef30fcfe04a3641f1f41b6ced0df21a51a6c473977d2d8874414d3d254dea9559df399e083679dd628aef731cf6fa1ea25d32ccd3ed3d0110b';

test('the operator\'s tool signs what the app reads', () => {
  const pkcs8 = Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), Buffer.alloc(32, 7)]);
  const key = createPrivateKey({ key: pkcs8, format: 'der', type: 'pkcs8' });
  const made = notice(key, 'NightMail.local', { on: true, serial: 1_800_000_000, from: 1_800_000_000, until: 1_800_021_600 });
  assert.equal(made.toString('hex'), VECTOR);
});

test('the tool: a private key only its owner reads, never written over; a day at most; each notice above the last', () => {
  const dir = path.join(root, 'key');
  assert.match(makeKey(dir, 'nightmail.local'), /^[0-9a-f]{64}$/);
  assert.equal(statSync(path.join(dir, 'detour.key')).mode & 0o777, 0o600);
  assert.throws(() => makeKey(dir, 'nightmail.local'), /ya hay una clave/);
  for (const hours of [0, -1, 24.5, Number.NaN]) assert.throws(() => order(dir, hours), /horas/);
  const first = order(dir, 24, T0 * 1000).order;
  assert.deepEqual(first, { on: true, serial: T0, from: T0, until: T0 + 86_400 });
  assert.equal(order(dir, 1, T0 * 1000 - 5000).order.serial, T0 + 1, 'a clock put back');
  const over = order(dir, undefined, T0 * 1000 + 60_000);
  assert.deepEqual([over.order.on, over.order.serial], [false, T0 + 60]);
  assert.equal(readFileSync(over.file).length, NOTICE_BYTES);
});

test('the bulletin carries the notice after its tags, the same for everybody, and stops when it is gone', () => {
  const db = openDatabase(MEMORY);
  new MailboxStore(db);
  const bulletin = new Bulletin(db, T0);
  const raw = Buffer.from(VECTOR, 'hex');
  const plain = bulletin.serve(T0 * 1000, false);
  bulletin.carry(raw);
  for (const body of [bulletin.serve(T0 * 1000, false), bulletin.serve(T0 * 1000, true), bulletin.serve(T0 * 1000, false, T0)]) {
    assert.deepEqual(body.subarray(-NOTICE_BYTES), raw, 'in all three, without waiting for the cache');
  }
  assert.deepEqual(bulletin.serve(T0 * 1000, false).subarray(0, -NOTICE_BYTES), plain);
  bulletin.carry(undefined);
  assert.deepEqual(bulletin.serve(T0 * 1000, false), plain);
});

test('the file is read again without a restart; what is not a notice is not served, and said once', async () => {
  const file = detourFile(path.join(root, 'mail.sqlite'));
  assert.equal(file, path.join(root, 'detour-notice'));
  const logs: string[] = [];
  let served: Buffer | undefined;
  const detour = new DetourNotice(file, capturingLogger(logs), (now) => (served = now));
  const stop = detour.start(5);
  assert.deepEqual([served, logs.length], [undefined, 0], 'no file: nothing to say');
  writeFileSync(file, Buffer.from(VECTOR, 'hex'));
  await new Promise((resolve) => setTimeout(resolve, 60));
  assert.equal(served?.toString('hex'), VECTOR);
  assert.deepEqual(logs, ['info detour: notice 1800000000 served, mailboxes until 2027-01-15T14:00:00.000Z']);
  stop();
  for (const bad of ['', 'x'.repeat(NOTICE_BYTES), VECTOR]) {
    writeFileSync(file, bad);
    detour.refresh();
    detour.refresh();
    assert.equal(served, undefined);
  }
  assert.equal(logs.filter((l) => l.startsWith('warn ')).length, 1);
  unlinkSync(file);
  detour.refresh();
  assert.equal(logs.at(-1), 'info detour: no notice');
});
