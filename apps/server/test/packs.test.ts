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
import { maxPutsOf, PACK_CHUNK_BYTES, PACK_OP_WINDOW_S, packDigest, type PackOp, packOpMessage, PackStore, signedPackOp } from '../src/boxes/packs.ts';
import { silentLogger } from '../src/log.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';
import type { PowChallenge } from '../src/pow.ts';
import { cheapPow, powHeader } from './pow-helpers.ts';

const T0 = 1_794_873_600;
const DAY = 86_400;
type Owner = { id: Buffer; key: KeyObject };

function newOwner(): Owner {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  return { id: publicKey.export({ format: 'der', type: 'spki' }).subarray(-32), key: privateKey };
}

const SERVER = 'nightmail.test';
/** As the app signs it: for `server`, at the server's time `at` rounded down to ten minutes. */
function signed(owner: Owner, op: PackOp, upload: Buffer, argument: Buffer = Buffer.alloc(0), at = T0, server = SERVER): Buffer {
  const time = Buffer.alloc(8);
  time.writeBigUInt64BE(BigInt(at - (at % PACK_OP_WINDOW_S)));
  const body = Buffer.concat([upload, argument, time]);
  return Buffer.concat([body, sign(null, packOpMessage(op, owner.id, server, body), owner.key)]);
}
const count = (n: number): Buffer => { const b = Buffer.alloc(4); b.writeUInt32BE(n); return b; };
const chunksOf = (n: number): Buffer[] => Array.from({ length: n }, () => randomBytes(PACK_CHUNK_BYTES));
const digestOf = (chunks: Buffer[]): Buffer => packDigest(chunks.map((c) => createHash('sha256').update(c).digest()));

test('a request is signed by the pack id, for one operation and one upload', () => {
  const owner = newOwner();
  const upload = randomBytes(16);
  const body = signed(owner, 'begin', upload, count(3));
  assert.deepEqual(signedPackOp('begin', owner.id, body, SERVER, T0), { upload, argument: count(3) });
  assert.equal(signedPackOp('begin', newOwner().id, body, SERVER, T0), null);
  for (const at of [0, 19, 40]) {
    const changed = Buffer.from(body);
    changed[at]! ^= 1;
    assert.equal(signedPackOp('begin', owner.id, changed, SERVER, T0), null, `byte ${at}`);
  }
  const gone = signed(owner, 'delete', upload);
  assert.ok(signedPackOp('delete', owner.id, gone, SERVER, T0));
  assert.equal(signedPackOp('commit', owner.id, gone, SERVER, T0), null);
});

test('a request is signed for one server and for the time it is made at', () => {
  const owner = newOwner();
  const upload = randomBytes(16);
  const body = signed(owner, 'begin', upload, count(3), T0 + 700);
  const good = { upload, argument: count(3) };
  // Its own ten minutes, the ten before and the ten after (the two clocks, and the time it takes on its way).
  for (const now of [T0 + 600, T0 + 1199, T0, T0 + 599, T0 + 1200, T0 + 1799]) assert.deepEqual(signedPackOp('begin', owner.id, body, SERVER, now), good, String(now));
  // Kept and sent again later, or made for a time to come: no use.
  for (const now of [T0 + 1800, T0 + 86_400, T0 - 1, T0 - 86_400]) assert.equal(signedPackOp('begin', owner.id, body, SERVER, now), 'stale', String(now));
  // A time that is not rounded says more of its maker's clock than it needs to.
  const time = Buffer.alloc(8);
  time.writeBigUInt64BE(BigInt(T0 + 7));
  const exact = Buffer.concat([upload, count(3), time]);
  const unrounded = Buffer.concat([exact, sign(null, packOpMessage('begin', owner.id, SERVER, exact), owner.key)]);
  assert.equal(signedPackOp('begin', owner.id, unrounded, SERVER, T0 + 7), 'stale');
  // Seen by one server, of no use on another; the name is not case sensitive.
  assert.equal(signedPackOp('begin', owner.id, body, 'other.test', T0 + 700), null);
  assert.deepEqual(signedPackOp('begin', owner.id, body, 'NightMail.Test', T0 + 700), good);
  assert.equal(signedPackOp('begin', owner.id, signed(owner, 'begin', upload, count(3), T0 + 700, 'other.test'), SERVER, T0 + 700), null);
});

test('store: the pack there stays whole until the new one is complete, then goes at once', () => {
  const db = openDatabase(MEMORY);
  const store = new PackStore(db, { maxChunks: 3, maxTotalChunks: 5 });
  const { id } = newOwner();
  const [one, two, three] = [randomBytes(16), randomBytes(16), randomBytes(16)];
  const [first, second] = [chunksOf(2), chunksOf(3)];
  const rows = () => (db.prepare('SELECT count(*) AS n FROM pack_chunk').get() as { n: number }).n;

  assert.equal(store.put(id, one, 0, first[0]!, T0), 'absent', 'not begun');
  assert.equal(store.begin(id, one, 4, T0), 'too_large');
  assert.equal(store.begin(id, one, 2, T0), 'begun');
  assert.equal(store.begin(newOwner().id, one, 2, T0), 'exists', "another's upload");
  assert.equal(store.put(id, one, 1, first[1]!, T0), 'stored');
  assert.equal(store.put(id, one, 2, first[1]!, T0), 'absent', 'beyond its last chunk');
  assert.equal(store.begin(id, one, 2, T0), 'begun', 'taken up again, with what it had');
  assert.deepEqual(store.state(id).staged?.missing, [0]);
  assert.equal(store.commit(id, one, digestOf(first), T0), 'incomplete');
  assert.equal(store.read(id, one, 1), undefined, 'not to be read before it is whole');
  store.put(id, one, 0, randomBytes(PACK_CHUNK_BYTES), T0);
  assert.equal(store.commit(id, one, digestOf(first), T0), 'incomplete', 'not those chunks');
  store.put(id, one, 0, first[0]!, T0);
  assert.equal(store.commit(id, one, digestOf(first), T0), 'committed');
  assert.equal(store.commit(id, one, digestOf(first), T0), 'committed', 'asked again');
  assert.equal(store.put(id, one, 0, second[0]!, T0), 'absent', 'nothing changes it any more');

  assert.equal(store.begin(id, two, 3, T0), 'begun');
  assert.equal(store.begin(newOwner().id, three, 1, T0), 'full');
  second.forEach((chunk, n) => n < 2 && store.put(id, two, n, chunk, T0));
  assert.deepEqual(store.read(id, one, 0), new Uint8Array(first[0]!), 'the one before, meanwhile');
  store.put(id, two, 2, second[2]!, T0);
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
  store.put(id, three, 0, first[0]!, T0);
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
  const packs = new Packs({ store: new PackStore(db, { maxChunks: 2 }), server: SERVER, log: silentLogger, now, pow, limits: { begins: { limit: 1, windowMs: 3_600_000 } } });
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

// ---------- What a pack may take ----------

const HOUR = 3_600;

test('store: a pack being uploaded holds only a reserve beyond its chunks, and only for an hour after its last new one', () => {
  const db = openDatabase(MEMORY);
  const store = new PackStore(db, { maxChunks: 4, maxTotalChunks: 6, reserveChunks: 2 });
  const [a, b, c, d] = [newOwner(), newOwner(), newOwner(), newOwner()];
  const [ua, ub, uc, ud] = [randomBytes(16), randomBytes(16), randomBytes(16), randomBytes(16)];
  // Three packs of 4 begun and left: each holds 2, and nothing is left for a fourth.
  for (const [owner, upload] of [[a, ua], [b, ub], [c, uc]] as const) assert.equal(store.begin(owner.id, upload, 4, T0), 'begun');
  assert.equal(store.begin(d.id, ud, 1, T0), 'full');
  // Their hold ends at the end of the hour after their begin: then they count only what they have (nothing).
  assert.equal(store.begin(d.id, ud, 1, T0 + HOUR - 1), 'full');
  assert.equal(store.begin(d.id, ud, 1, T0 + HOUR), 'begun');
  // Later, every hold over: a pack goes on, its next chunk holds it again (1 + 2); a begin again holds it again.
  const later = T0 + 2 * HOUR;
  const chunks = chunksOf(4);
  assert.equal(store.put(a.id, ua, 0, chunks[0]!, later), 'stored');
  assert.equal(store.begin(b.id, ub, 4, later), 'begun', '3 + 2');
  assert.equal(store.begin(c.id, uc, 4, later), 'full', 'no room to hold a third: 3 + 2 + 2');
  assert.equal(store.put(d.id, ud, 0, randomBytes(PACK_CHUNK_BYTES), later), 'stored', '3 + 2 + 1');
  // A chunk that would pass the total finds no room; one that replaces another always does.
  assert.equal(store.put(a.id, ua, 1, chunks[1]!, later), 'full');
  assert.equal(store.put(a.id, ua, 0, chunks[0]!, later), 'stored');
  // Once others let go, it goes on, to its commit.
  assert.equal(store.delete(b.id, ub), true);
  for (const n of [1, 2, 3]) assert.equal(store.put(a.id, ua, n, chunks[n]!, later), 'stored');
  assert.equal(store.commit(a.id, ua, digestOf(chunks), later), 'committed');
  assert.deepEqual(store.state(a.id).current?.chunks, 4);
  db.close();
});

test('store: a pack\'s chunks are written so many times at most; no row keeps the order of arrival', () => {
  const db = openDatabase(MEMORY);
  const store = new PackStore(db);
  const owner = newOwner();
  const upload = randomBytes(16);
  store.begin(owner.id, upload, 1, T0);
  const chunk = randomBytes(PACK_CHUNK_BYTES);
  for (let n = 0; n < maxPutsOf(1); n++) assert.equal(store.put(owner.id, upload, 0, chunk, T0), 'stored', `write ${n + 1}`);
  assert.equal(store.put(owner.id, upload, 0, chunk, T0), 'limited');
  assert.equal(store.accepts(owner.id, upload, 0), true);
  assert.equal(store.accepts(owner.id, upload, 1), false, 'beyond its last chunk');
  assert.equal(store.accepts(owner.id, randomBytes(16), 0), false, 'another upload');
  assert.throws(() => db.prepare('SELECT rowid FROM pack').get(), 'the packs have no rowid');
  const other = newOwner();
  const second = randomBytes(16);
  store.begin(other.id, second, 3, T0);
  for (const n of [0, 1, 2]) store.put(other.id, second, n, randomBytes(PACK_CHUNK_BYTES), T0);
  const keys = (db.prepare('SELECT at FROM pack_chunk').all() as { at: number }[]).map((row) => row.at);
  assert.equal(keys.length, 4);
  assert.ok(keys.every((at) => at > 1_000_000), 'random keys, not 1, 2, 3...');
  db.close();
});

test('a request signed by a pack id of small order is refused: anyone can sign for it', () => {
  const neutral = Buffer.concat([Buffer.of(1), Buffer.alloc(31)]);
  const body = Buffer.concat([randomBytes(16), count(1), Buffer.alloc(8), neutral, Buffer.alloc(32)]);
  assert.equal(signedPackOp('begin', neutral, body, SERVER, T0), null);
});

test('routes: a begin pays the proof of work; a chunk for no pack counts nothing; one with no room is 507; chunks sent so many at once', async () => {
  const db = openDatabase(MEMORY);
  let ms = T0 * 1000;
  const now = () => ms;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 2 }, silentLogger);
  const store = new PackStore(db, { maxChunks: 2, maxTotalChunks: 3, reserveChunks: 1 });
  const packs = new Packs({ store, server: SERVER, log: silentLogger, now, pow, limits: { writes: { limit: 2, windowMs: 60_000 }, readsAtOnce: 1 } });
  const server = createApiServer({
    hosts: () => ['mail.nightmail.test'], directory: new AddressDirectory(new ResolutionIndex()), store: new MailboxStore(db),
    nonceStore: new MemoryNonceStore(T0 - 10_000), log: silentLogger, now, pow, packs,
  });
  const ask = (method: string, path: string, body?: Buffer, extra: Record<string, string> = {}) =>
    new Promise<{ status: number; body: Buffer }>((resolve, reject) => {
      const headers = { ...(body && { 'content-type': 'application/octet-stream', 'content-length': String(body.length) }), ...extra };
      const req = http.request({ host: '127.0.0.1', port: (server.address() as AddressInfo).port, path, method, agent: false, headers }, (res) => {
        const parts: Buffer[] = [];
        res.on('data', (part) => parts.push(part));
        res.on('end', () => resolve({ status: res.statusCode!, body: Buffer.concat(parts) }));
      });
      req.on('error', reject);
      req.end(body);
    });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const owner = newOwner();
    const path = `/v1/packs/${owner.id.toString('hex')}`;
    const upload = randomBytes(16);
    const at = (n: number, up = upload) => `${path}/${up.toString('hex')}/${n}`;
    const begin = signed(owner, 'begin', upload, count(2));
    const asked = await ask('POST', `${path}/begin`, begin);
    assert.equal(asked.status, 428, 'the very first begin');
    const { pow: challenge } = JSON.parse(asked.body.toString()) as { pow: PowChallenge };
    assert.equal(challenge.effort, 1);
    assert.equal((await ask('POST', `${path}/begin`, begin, { 'nightmail-pow': powHeader(challenge) })).status, 200);
    // Chunks for no pack begun: 404, and the cap of everyone's chunk writes (2) is untouched.
    for (let n = 0; n < 4; n++) assert.equal((await ask('POST', at(0, randomBytes(16)), randomBytes(PACK_CHUNK_BYTES))).status, 404);
    const chunks = chunksOf(2);
    assert.equal((await ask('POST', at(0), chunks[0])).status, 200);
    // Two hours later its hold is over (it counts its one chunk), and two other packs take the rest of the room:
    // its next chunk finds none.
    ms += 2 * HOUR * 1000;
    const others = [newOwner(), newOwner()].map((o) => ({ owner: o, upload: randomBytes(16) }));
    for (const { owner: o, upload: u } of others) assert.equal(store.begin(o.id, u, 1, ms / 1000), 'begun');
    const full = await ask('POST', at(1), chunks[1]);
    assert.deepEqual([full.status, JSON.parse(full.body.toString())], [507, { error: 'packs_full' }]);
    store.delete(others[0]!.owner.id, others[0]!.upload);
    assert.equal((await ask('POST', at(1), chunks[1])).status, 200);
    assert.equal((await ask('POST', at(1), chunks[1])).status, 200, 'a repeat');
    assert.equal((await ask('POST', at(1), chunks[1])).status, 429, 'everyone\'s cap: two stored this minute');
    ms += 60_000;
    // The commit signed when the upload began, two hours ago, is stale: signed again at this time, it is good.
    const old = await ask('POST', `${path}/commit`, signed(owner, 'commit', upload, digestOf(chunks)));
    assert.deepEqual([old.status, JSON.parse(old.body.toString())], [400, { error: 'stale' }]);
    assert.equal((await ask('POST', `${path}/begin`, begin)).status, 400, 'nor does the begin of then open it again');
    assert.equal((await ask('POST', `${path}/commit`, signed(owner, 'commit', upload, digestOf(chunks), ms / 1000))).status, 200);
    // One chunk sent at a time: a second one while the first is held is asked for work (over half the places are
    // taken) and then is busy; free again, with no work, once the first is sent.
    const reply = packs.handle({ method: 'GET', headers: {} } as http.IncomingMessage, { kind: 'chunk', id: owner.id.toString('hex'), upload: upload.toString('hex'), position: 0 }, ms) as { status: number; release?: () => void };
    assert.equal(reply.status, 200);
    const pressed = await ask('GET', at(1));
    assert.equal(pressed.status, 428);
    const { pow: work } = JSON.parse(pressed.body.toString()) as { pow: PowChallenge };
    assert.equal((await ask('GET', at(1), undefined, { 'nightmail-pow': powHeader(work) })).status, 429);
    reply.release!();
    assert.ok((await ask('GET', at(1))).body.equals(chunks[1]!));
  } finally {
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    db.close();
  }
});
