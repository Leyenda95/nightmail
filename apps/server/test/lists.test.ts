// Conversation lists (NIGHTMAIL_BOXES=on): the store and the routes.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { generateKeyPairSync, type KeyObject, randomBytes, sign } from 'node:crypto';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { MemoryNonceStore } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { Lists, parseListRoute } from '../src/api/lists.ts';
import { createApiServer } from '../src/api/mailbox-api.ts';
import { LIST_RECORD_BYTES, ListStore, signedRevision } from '../src/boxes/lists.ts';
import { levelForFill, type PowAdmission } from '../src/api/admission.ts';
import { silentLogger } from '../src/log.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';
import type { PowChallenge } from '../src/pow.ts';
import { CHEAP_EFFORTS, cheapPow, powHeader } from './pow-helpers.ts';

const T0 = 1_794_873_600;
const DAY = 86_400;

type Owner = { id: Buffer; key: KeyObject };

function newOwner(): Owner {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  return { id: publicKey.export({ format: 'der', type: 'spki' }).subarray(-32), key: privateKey };
}

/** A record as the app builds it: revision ‖ signature ‖ the rest (random here). */
function recordOf(owner: Owner, revision: number): Buffer {
  const head = Buffer.alloc(8);
  head.writeBigUInt64BE(BigInt(revision));
  const rest = randomBytes(LIST_RECORD_BYTES - 72);
  return Buffer.concat([head, sign(null, Buffer.concat([Buffer.from('nightmail/list/v1'), owner.id, head, rest]), owner.key), rest]);
}

test('a record is signed by its id, revision and all', () => {
  const owner = newOwner();
  const record = recordOf(owner, 3);
  assert.equal(signedRevision(owner.id, record), 3);
  assert.equal(signedRevision(newOwner().id, record), null, 'another id');
  for (const at of [7, 20, 80, LIST_RECORD_BYTES - 1]) {
    const changed = Buffer.from(record);
    changed[at]! ^= 1;
    assert.equal(signedRevision(owner.id, changed), null, `byte ${at} changed`);
  }
  assert.equal(signedRevision(owner.id, record.subarray(1)), null);
  assert.equal(signedRevision(owner.id, recordOf(owner, 0)), null, 'revisions start at 1');
});

test('store: only the next revision replaces a list; pruned long after its last write; full', () => {
  const db = openDatabase(MEMORY);
  const store = new ListStore(db, { maxLists: 1 });
  const owner = newOwner();
  const [one, two] = [recordOf(owner, 1), recordOf(owner, 2)];
  assert.equal(store.read(owner.id), undefined);
  assert.equal(store.write(owner.id, 2, two, T0), 'changed', 'a new list starts at 1');
  assert.equal(store.write(owner.id, 1, one, T0), 'stored');
  assert.equal(store.write(owner.id, 1, one, T0), 'changed');
  assert.equal(store.write(owner.id, 2, two, T0 + DAY), 'stored');
  assert.equal(store.write(owner.id, 1, one, T0), 'changed', 'an old one does not come back');
  assert.deepEqual(store.read(owner.id), new Uint8Array(two));
  assert.equal(store.write(newOwner().id, 1, one, T0), 'full');
  const row = db.prepare('SELECT written_day FROM conversation_list').get() as { written_day: number };
  assert.equal(row.written_day, Math.floor(T0 / DAY) + 1, 'the day and nothing finer');
  assert.equal(store.prune(T0 + 401 * DAY), 0);
  assert.equal(store.prune(T0 + 402 * DAY), 1);
  db.close();
});

test('routes: a list is written, read by whoever knows its id, and replaced only by its owner', async () => {
  assert.equal(parseListRoute(`/v1/lists/${'ab'.repeat(32)}`), 'ab'.repeat(32));
  for (const path of ['/v1/lists', `/v1/lists/${'AB'.repeat(32)}`, `/v1/lists/${'ab'.repeat(32)}/x`]) assert.equal(parseListRoute(path), undefined);

  const db = openDatabase(MEMORY);
  const now = () => T0 * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 0 }, silentLogger);
  const base = {
    hosts: () => ['mail.nightmail.test'], directory: new AddressDirectory(new ResolutionIndex()), store: new MailboxStore(db),
    nonceStore: new MemoryNonceStore(T0 - 10_000), log: silentLogger, now, pow,
  };
  const on = createApiServer({ ...base, lists: new Lists({ store: new ListStore(db), log: silentLogger, now, pow, limits: { writes: { limit: 3, windowMs: 3_600_000 } } }) });
  const off = createApiServer(base);
  const ask = (server: http.Server, method: string, path: string, body?: Buffer) =>
    new Promise<{ status: number; body: Buffer }>((resolve, reject) => {
      const headers = body && { 'content-type': 'application/octet-stream', 'content-length': String(body.length) };
      const req = http.request({ host: '127.0.0.1', port: (server.address() as AddressInfo).port, path, method, agent: false, ...(headers && { headers }) }, (res) => {
        const chunks: Buffer[] = [];
        res.on('data', (chunk) => chunks.push(chunk));
        res.on('end', () => resolve({ status: res.statusCode!, body: Buffer.concat(chunks) }));
      });
      req.on('error', reject);
      req.end(body);
    });
  for (const server of [on, off]) await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const owner = newOwner();
    const path = `/v1/lists/${owner.id.toString('hex')}`;
    const first = recordOf(owner, 1);
    assert.equal((await ask(off, 'GET', path)).status, 404);
    assert.equal((await ask(off, 'POST', path, first)).status, 404, 'without the switch the path does not exist');
    assert.equal((await ask(on, 'GET', path)).status, 404);
    assert.equal((await ask(on, 'POST', path, first)).status, 200);
    const read = await ask(on, 'GET', path);
    assert.equal(read.status, 200);
    assert.ok(read.body.equals(first));
    const again = await ask(on, 'POST', path, first);
    assert.equal(again.status, 409);
    assert.deepEqual(JSON.parse(again.body.toString()), { error: 'list_changed' });
    assert.equal((await ask(on, 'POST', path, recordOf(newOwner(), 2))).status, 400, 'not its owner');
    assert.equal((await ask(on, 'POST', path, first.subarray(1))).status, 400);
    assert.equal((await ask(on, 'POST', path, recordOf(owner, 2))).status, 200);
    assert.equal((await ask(on, 'DELETE', path)).status, 405);
    // What was refused spent nothing of the cap; the third stored write is its last.
    assert.equal((await ask(on, 'POST', path, recordOf(owner, 3))).status, 200);
    assert.equal((await ask(on, 'POST', path, recordOf(owner, 4))).status, 429);
  } finally {
    for (const server of [on, off]) {
      server.closeAllConnections();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
    db.close();
  }
});

test('a list written by an id of small order is refused: anyone can sign for it', () => {
  const neutral = Buffer.concat([Buffer.of(1), Buffer.alloc(31)]);
  const record = randomBytes(LIST_RECORD_BYTES);
  record.writeBigUInt64BE(1n, 0);
  Buffer.concat([neutral, Buffer.alloc(32)]).copy(record, 8);
  assert.equal(signedRevision(neutral, record), null);
});

test('routes: every list write pays the proof of work, level 1 at least', async () => {
  const db = openDatabase(MEMORY);
  const now = () => T0 * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 2 }, silentLogger);
  const server = createApiServer({
    hosts: () => ['mail.nightmail.test'], directory: new AddressDirectory(new ResolutionIndex()), store: new MailboxStore(db),
    nonceStore: new MemoryNonceStore(T0 - 10_000), log: silentLogger, now, pow,
    lists: new Lists({ store: new ListStore(db), log: silentLogger, now, pow }),
  });
  const post = (path: string, body: Buffer, headers: Record<string, string> = {}) =>
    new Promise<{ status: number; body: Buffer }>((resolve, reject) => {
      const all = { 'content-type': 'application/octet-stream', 'content-length': String(body.length), ...headers };
      const req = http.request({ host: '127.0.0.1', port: (server.address() as AddressInfo).port, path, method: 'POST', agent: false, headers: all }, (res) => {
        const chunks: Buffer[] = [];
        res.on('data', (chunk) => chunks.push(chunk));
        res.on('end', () => resolve({ status: res.statusCode!, body: Buffer.concat(chunks) }));
      });
      req.on('error', reject);
      req.end(body);
    });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const owner = newOwner();
    const path = `/v1/lists/${owner.id.toString('hex')}`;
    const first = recordOf(owner, 1);
    const asked = await post(path, first);
    assert.equal(asked.status, 428, 'the very first write');
    const { pow: challenge } = JSON.parse(asked.body.toString()) as { pow: PowChallenge };
    assert.equal(challenge.effort, 1);
    assert.equal((await post(path, first, { 'nightmail-pow': powHeader(challenge) })).status, 200);
  } finally {
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    db.close();
  }
});

test('the work a new list costs grows as the table fills; below a half it is what an empty one asks', () => {
  const db = openDatabase(MEMORY);
  const store = new ListStore(db, { maxLists: 10 });
  const now = () => T0 * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 4 }, silentLogger);
  const lists = new Lists({ store, log: silentLogger, now, pow });
  const admission = (lists as unknown as { admission: PowAdmission }).admission;
  const asked: number[] = [];
  for (let n = 0; n <= 10; n++) {
    asked.push(admission.challenge(now())!.effort);
    const owner = newOwner();
    assert.equal(store.write(owner.id, 1, recordOf(owner, 1), T0), n < 10 ? 'stored' : 'full');
  }
  assert.deepEqual(asked, [0, 0, 0, 0, 0, 0.5, 0.5, 0.5, 0.8, 0.9, 1].map((fill) => CHEAP_EFFORTS[levelForFill(fill)]!));
  // What expires gives the room back, and the table is counted again.
  assert.equal(store.prune(T0 + 500 * 86_400), 10);
  assert.equal(store.fill(), 0);
  assert.equal(new ListStore(db).fill(), 0);
  db.close();
});
