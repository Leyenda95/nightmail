// Backpacks (NIGHTMAIL_BOXES=on): the store and the routes.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, generateKeyPairSync, type KeyObject, randomBytes, sign } from 'node:crypto';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { MemoryNonceStore } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { createApiServer } from '../src/api/mailbox-api.ts';
import { Packs, parsePackRoute } from '../src/api/packs.ts';
import { PACK_CHUNK_BYTES, packDigest, type PackOp, PackStore, signedPackOp } from '../src/boxes/packs.ts';
import { silentLogger } from '../src/log.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';
import { cheapPow } from './pow-helpers.ts';

const T0 = 1_794_873_600;
const DAY = 86_400;
type Owner = { id: Buffer; key: KeyObject };

function newOwner(): Owner {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  return { id: publicKey.export({ format: 'der', type: 'spki' }).subarray(-32), key: privateKey };
}

function signed(owner: Owner, op: PackOp, upload: Buffer, argument: Buffer = Buffer.alloc(0)): Buffer {
  const body = Buffer.concat([upload, argument]);
  const code = { begin: 1, commit: 2, delete: 3 }[op];
  return Buffer.concat([body, sign(null, Buffer.concat([Buffer.from('nightmail/pack/v1'), Buffer.of(code), owner.id, body]), owner.key)]);
}
const count = (n: number): Buffer => { const b = Buffer.alloc(4); b.writeUInt32BE(n); return b; };
const chunksOf = (n: number): Buffer[] => Array.from({ length: n }, () => randomBytes(PACK_CHUNK_BYTES));
const digestOf = (chunks: Buffer[]): Buffer => packDigest(chunks.map((c) => createHash('sha256').update(c).digest()));

test('a request is signed by the pack id, for one operation and one upload', () => {
  const owner = newOwner();
  const upload = randomBytes(16);
  const body = signed(owner, 'begin', upload, count(3));
  assert.deepEqual(signedPackOp('begin', owner.id, body), { upload, argument: count(3) });
  assert.equal(signedPackOp('begin', newOwner().id, body), null);
  for (const at of [0, 19, 40]) {
    const changed = Buffer.from(body);
    changed[at]! ^= 1;
    assert.equal(signedPackOp('begin', owner.id, changed), null, `byte ${at}`);
  }
  const gone = signed(owner, 'delete', upload);
  assert.ok(signedPackOp('delete', owner.id, gone));
  assert.equal(signedPackOp('commit', owner.id, gone), null);
});

test('store: the pack there stays whole until the new one is complete, then goes at once', () => {
  const db = openDatabase(MEMORY);
  const store = new PackStore(db, { maxChunks: 3, maxTotalChunks: 5 });
  const { id } = newOwner();
  const [one, two, three] = [randomBytes(16), randomBytes(16), randomBytes(16)];
  const [first, second] = [chunksOf(2), chunksOf(3)];
  const rows = () => (db.prepare('SELECT count(*) AS n FROM pack_chunk').get() as { n: number }).n;

  assert.equal(store.put(id, one, 0, first[0]!), 'absent', 'not begun');
  assert.equal(store.begin(id, one, 4, T0), 'too_large');
  assert.equal(store.begin(id, one, 2, T0), 'begun');
  assert.equal(store.begin(newOwner().id, one, 2, T0), 'exists', "another's upload");
  assert.equal(store.put(id, one, 1, first[1]!), 'stored');
  assert.equal(store.put(id, one, 2, first[1]!), 'absent', 'beyond its last chunk');
  assert.equal(store.begin(id, one, 2, T0), 'begun', 'taken up again, with what it had');
  assert.deepEqual(store.state(id).staged?.missing, [0]);
  assert.equal(store.commit(id, one, digestOf(first), T0), 'incomplete');
  assert.equal(store.read(id, one, 1), undefined, 'not to be read before it is whole');
  store.put(id, one, 0, randomBytes(PACK_CHUNK_BYTES));
  assert.equal(store.commit(id, one, digestOf(first), T0), 'incomplete', 'not those chunks');
  store.put(id, one, 0, first[0]!);
  assert.equal(store.commit(id, one, digestOf(first), T0), 'committed');
  assert.equal(store.commit(id, one, digestOf(first), T0), 'committed', 'asked again');
  assert.equal(store.put(id, one, 0, second[0]!), 'absent', 'nothing changes it any more');

  assert.equal(store.begin(id, two, 3, T0), 'begun');
  assert.equal(store.begin(newOwner().id, three, 1, T0), 'full');
  second.forEach((chunk, n) => n < 2 && store.put(id, two, n, chunk));
  assert.deepEqual(store.read(id, one, 0), new Uint8Array(first[0]!), 'the one before, meanwhile');
  store.put(id, two, 2, second[2]!);
  assert.equal(store.commit(id, two, digestOf(second), T0 + DAY), 'committed');
  assert.equal(store.read(id, one, 0), undefined);
  assert.equal(store.sweep(1), 1);
  assert.equal(store.begin(id, one, 2, T0), 'exists', 'nor does what is still to be swept come back');
  assert.equal(store.sweep(8), 1);
  assert.equal(rows(), 3, 'nothing left of the one before');

  // Kept seven days from its commit, to the hour; deleted sooner when its owner says.
  assert.equal(store.prune(T0 + 8 * DAY - 1), 0);
  assert.equal(store.prune(T0 + 8 * DAY), 1);
  assert.deepEqual(store.state(id), { current: null, staged: null });
  store.begin(id, three, 1, T0);
  store.put(id, three, 0, first[0]!);
  assert.equal(store.delete(newOwner().id, three), false);
  assert.equal(store.delete(id, three), true);
  store.sweep(8);
  store.begin(id, three, 1, T0);
  assert.equal(store.prune(T0 + 2 * DAY), 1, 'one never committed');
  assert.equal(rows(), 0);
  db.close();
});

test('routes: a pack goes up by chunks, comes down and is deleted, only by its owner', async () => {
  const hex = 'ab'.repeat(32);
  assert.deepEqual(parsePackRoute(`/v1/packs/${hex}`), { kind: 'state', id: hex });
  assert.deepEqual(parsePackRoute(`/v1/packs/${hex}/begin`), { kind: 'begin', id: hex });
  assert.deepEqual(parsePackRoute(`/v1/packs/${hex}/${'cd'.repeat(16)}/12`), { kind: 'chunk', id: hex, upload: 'cd'.repeat(16), position: 12 });
  for (const path of ['/v1/packs', `/v1/packs/${hex}/x`, `/v1/packs/${hex}/${'cd'.repeat(16)}`, `/v1/packs/${hex}/${'cd'.repeat(16)}/01`]) {
    assert.equal(parsePackRoute(path), undefined, path);
  }
  const db = openDatabase(MEMORY);
  const now = () => T0 * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 0 }, silentLogger);
  const base = {
    hosts: () => ['mail.nightmail.test'], directory: new AddressDirectory(new ResolutionIndex()), store: new MailboxStore(db),
    nonceStore: new MemoryNonceStore(T0 - 10_000), log: silentLogger, now, pow,
  };
  const packs = new Packs({ store: new PackStore(db, { maxChunks: 2 }), log: silentLogger, now, pow, limits: { begins: { limit: 1, windowMs: 3_600_000 } } });
  const on = createApiServer({ ...base, packs });
  const off = createApiServer(base);
  const ask = (server: http.Server, method: string, path: string, body?: Buffer) =>
    new Promise<{ status: number; body: Buffer }>((resolve, reject) => {
      const headers = body && { 'content-type': 'application/octet-stream', 'content-length': String(body.length) };
      const req = http.request({ host: '127.0.0.1', port: (server.address() as AddressInfo).port, path, method, agent: false, ...(headers && { headers }) }, (res) => {
        const parts: Buffer[] = [];
        res.on('data', (part) => parts.push(part));
        res.on('end', () => resolve({ status: res.statusCode!, body: Buffer.concat(parts) }));
      });
      req.on('error', reject);
      req.end(body);
    });
  for (const server of [on, off]) await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const owner = newOwner();
    const path = `/v1/packs/${owner.id.toString('hex')}`;
    const upload = randomBytes(16);
    const at = (n: number) => `${path}/${upload.toString('hex')}/${n}`;
    const chunks = chunksOf(2);
    const state = async () => JSON.parse((await ask(on, 'GET', path)).body.toString());
    assert.equal((await ask(off, 'GET', path)).status, 404, 'without the switch the path does not exist');
    assert.deepEqual(await state(), { max_chunks: 2, current: null, staged: null });
    const large = await ask(on, 'POST', `${path}/begin`, signed(owner, 'begin', upload, count(3)));
    assert.equal(large.status, 413);
    assert.deepEqual(JSON.parse(large.body.toString()), { error: 'pack_too_large', max_chunks: 2 });
    assert.equal((await ask(on, 'POST', `${path}/begin`, signed(newOwner(), 'begin', upload, count(2)))).status, 400);
    assert.equal((await ask(on, 'POST', at(0), chunks[0])).status, 404, 'not begun');
    assert.equal((await ask(on, 'POST', `${path}/begin`, signed(owner, 'begin', upload, count(2)))).status, 200);
    assert.equal((await ask(on, 'POST', `${path}/begin`, signed(owner, 'begin', randomBytes(16), count(2)))).status, 429);
    assert.equal((await ask(on, 'POST', at(1), chunks[1])).status, 200);
    assert.equal((await ask(on, 'POST', at(0), chunks[0]!.subarray(0, 100))).status, 400);
    assert.deepEqual((await state()).staged.missing, [0]);
    const commit = signed(owner, 'commit', upload, digestOf(chunks));
    assert.equal((await ask(on, 'POST', `${path}/commit`, commit)).status, 409);
    assert.equal((await ask(on, 'POST', at(0), chunks[0])).status, 200);
    assert.equal((await ask(on, 'POST', `${path}/commit`, commit)).status, 200);
    assert.deepEqual(await state(), { max_chunks: 2, current: { upload: upload.toString('hex'), chunks: 2, expires: T0 + 7 * DAY }, staged: null });
    assert.ok((await ask(on, 'GET', at(1))).body.equals(chunks[1]!));
    assert.equal((await ask(on, 'GET', at(2))).status, 404);
    assert.equal((await ask(on, 'POST', path)).status, 405);
    assert.equal((await ask(on, 'GET', `${path}/commit`)).status, 405);
    assert.equal((await ask(on, 'POST', `${path}/delete`, signed(newOwner(), 'delete', upload))).status, 400);
    assert.equal((await ask(on, 'POST', `${path}/delete`, signed(owner, 'delete', upload))).status, 200);
    assert.equal((await ask(on, 'GET', at(1))).status, 404);
    assert.equal((await ask(on, 'POST', `${path}/delete`, signed(owner, 'delete', upload))).status, 200);
  } finally {
    for (const server of [on, off]) {
      server.closeAllConnections();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
    db.close();
  }
});
