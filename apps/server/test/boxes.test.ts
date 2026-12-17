// Private boxes (NIGHTMAIL_BOXES=on): the store, the routes and the write admissions.
import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { generateKeyPairSync, type KeyObject, randomBytes, sign } from 'node:crypto';
import { readFileSync } from 'node:fs';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { MemoryNonceStore } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { type Admission, AdmissionSpent, type Ticket } from '../src/api/admission.ts';
import { type BoxLimits, Boxes, parseBoxRoute } from '../src/api/boxes.ts';
import { createApiServer } from '../src/api/mailbox-api.ts';
import { json } from '../src/api/reply.ts';
import { BOX_RECORD_BYTES, collectTagFor, collectTagOf, isSignedRecord, isStampFor, isTombstone } from '../src/boxes/format.ts';
import { BoxStore } from '../src/boxes/store.ts';
import { StampNullifiers } from '../src/stamp/nullifiers.ts';
import { type StampMode, StampService } from '../src/stamp/stamps.ts';
import type { StampVerifier } from '../src/stamp/verifier.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import type { PowChallenge, PowService } from '../src/pow.ts';
import { silentLogger } from '../src/log.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { type Database, MEMORY, openDatabase } from '../src/storage/db.ts';
import { capturingLogger } from './smtp-helpers.ts';
import { cheapPow, powHeader } from './pow-helpers.ts';

const T0 = 1_794_873_600; // seconds, a whole hour
const DAY = 86_400;

type TestBox = { id: Buffer; key: KeyObject; secret: Buffer };

function newBox(): TestBox {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  return { id: publicKey.export({ format: 'der', type: 'spki' }).subarray(-32), key: privateKey, secret: randomBytes(32) };
}

/** A record of `box` as the app builds it: bind ‖ collect tag ‖ signature ‖ the rest (random here). */
function recordOf(box: TestBox, bind: Buffer = randomBytes(32)): Buffer {
  const tag = collectTagFor(box.id, box.secret);
  const rest = randomBytes(BOX_RECORD_BYTES - 128);
  const signature = sign(null, Buffer.concat([Buffer.from('nightmail/box/v1'), box.id, bind, tag, rest]), box.key);
  return Buffer.concat([bind, tag, signature, rest]);
}

const tombstoneOf = (box: TestBox) => sign(null, Buffer.concat([Buffer.from('nightmail/box-tombstone/v1'), box.id]), box.key);

test('format: a record is signed by its id, over the id and everything but the signature', () => {
  const box = newBox();
  const record = recordOf(box);
  assert.equal(record.length, BOX_RECORD_BYTES);
  assert.ok(isSignedRecord(box.id, record));
  assert.ok(!isSignedRecord(newBox().id, record), 'another id');
  for (const at of [0, 40, 100, 200, BOX_RECORD_BYTES - 1]) {
    const changed = Buffer.from(record);
    changed[at]! ^= 1;
    assert.ok(!isSignedRecord(box.id, changed), `byte ${at} changed`);
  }
  assert.ok(!isSignedRecord(box.id, record.subarray(1)));
  assert.ok(!isSignedRecord(Buffer.alloc(32, 0xff), record), 'not a key');
  assert.ok(isTombstone(box.id, tombstoneOf(box)));
  assert.ok(!isTombstone(newBox().id, tombstoneOf(box)));
  // A record's signature is not a tombstone, nor the other way round (different domains).
  assert.ok(!isTombstone(box.id, record.subarray(64, 128)));
});

test('store: written once, read back, gone by tombstone or collect, pruned after the retention', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db);
  const [a, b, c] = [newBox(), newBox(), newBox()];
  const record = recordOf(a);
  assert.equal(store.write(a.id, record, T0 + 100), 'stored');
  assert.equal(store.write(a.id, recordOf(a), T0 + 200), 'exists');
  assert.deepEqual(store.read(a.id), { kind: 'record', record: new Uint8Array(record) });
  assert.deepEqual(store.read(b.id), { kind: 'absent' });

  assert.equal(store.collect(a.id, randomBytes(32)), 'refused');
  assert.equal(store.collect(a.id, a.secret), 'gone');
  assert.equal(store.collect(a.id, a.secret), 'gone', 'a repeat is harmless');
  assert.deepEqual(store.read(a.id), { kind: 'gone' });
  assert.equal(store.write(a.id, record, T0 + 300), 'exists', 'a gone box is not written again');
  assert.equal(store.collect(b.id, b.secret), 'absent');

  assert.equal(store.write(b.id, recordOf(b), T0 + 3 * DAY), 'stored');
  assert.equal(store.tombstone(b.id), 'gone');
  assert.equal(store.tombstone(c.id), 'absent');

  // Kept 67 days from its stored hour (rounded down), then deleted, tombstones too.
  assert.equal(store.prune(T0 + 67 * DAY + 3599), 0);
  assert.equal(store.prune(T0 + 67 * DAY + 3600), 1);
  assert.deepEqual(store.read(a.id), { kind: 'absent' });
  assert.deepEqual(store.read(b.id), { kind: 'gone' });
  assert.equal(store.prune(T0 + 71 * DAY), 1);
  assert.equal(store.count(), 0);
  db.close();
});

test('store: nothing but the id, the hour and the record is kept; a failed admission stores nothing; full', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db, { maxBoxes: 2 });
  const columns = (db.prepare("SELECT name FROM pragma_table_info('private_box')").all() as { name: string }[]).map((c) => c.name);
  assert.deepEqual(columns, ['id', 'stored_hour', 'record']);
  const a = newBox();
  assert.throws(() => store.write(a.id, recordOf(a), T0 + 59 * 60, () => { throw new Error('spent'); }), /spent/);
  assert.equal(store.count(), 0);
  assert.equal(store.write(a.id, recordOf(a), T0 + 59 * 60 + 59), 'stored');
  const row = db.prepare('SELECT stored_hour FROM private_box').get() as { stored_hour: number };
  assert.equal(row.stored_hour * 3600, T0, 'the hour, rounded down');
  const b = newBox();
  assert.equal(store.write(b.id, recordOf(b), T0), 'stored');
  const c = newBox();
  assert.equal(store.write(c.id, recordOf(c), T0), 'full');
  db.close();
});

test('routes: only the three box paths', () => {
  const id = 'ab'.repeat(32);
  assert.deepEqual(parseBoxRoute(`/v1/boxes/${id}`), { kind: 'box', id });
  assert.deepEqual(parseBoxRoute(`/v1/boxes/${id}/tombstone`), { kind: 'tombstone', id });
  assert.deepEqual(parseBoxRoute(`/v1/boxes/${id}/collect`), { kind: 'collect', id });
  for (const path of [`/v1/boxes/${id}/`, `/v1/boxes/${id.toUpperCase()}`, `/v1/boxes/${id.slice(2)}`, `/v1/boxes/${id}?x=1`, '/v1/boxes', undefined]) {
    assert.equal(parseBoxRoute(path), undefined);
  }
});

// ---------- Through the API server ----------

type Api = { port: number; db: Database; boxes: BoxStore | undefined; logs: string[]; clock: { ms: number }; close(): Promise<void> };
type Answer = { status: number; headers: http.IncomingHttpHeaders; body: Buffer };
type Options = { boxes?: boolean; limits?: Partial<BoxLimits>; pow?: PowService; admissions?: readonly Admission[]; maxBoxes?: number; stamps?: (db: Database) => StampService };

const open: Api[] = [];
afterEach(async () => {
  for (const api of open.splice(0)) await api.close();
});

async function apiWith(options: Options = {}): Promise<Api> {
  const db = openDatabase(MEMORY);
  const logs: string[] = [];
  const log = capturingLogger(logs);
  const clock = { ms: (T0 + 1234) * 1000 };
  const now = () => clock.ms;
  const pow = options.pow ?? cheapPow('mail', { minLevel: 0, maxLevel: 0 }, log);
  const boxes = options.boxes === false ? undefined : new BoxStore(db, options.maxBoxes === undefined ? {} : { maxBoxes: options.maxBoxes });
  const server = createApiServer({
    hosts: () => ['mail.nightmail.test'], directory: new AddressDirectory(new ResolutionIndex()), store: new MailboxStore(db),
    nonceStore: new MemoryNonceStore(T0 - 10_000), log, now, pow,
    ...(boxes && {
      boxes: new Boxes({
        store: boxes, log, now, pow,
        ...(options.limits && { limits: options.limits }), ...(options.admissions && { admissions: options.admissions }),
        ...(options.stamps && { stamps: options.stamps(db) }),
      }),
    }),
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const api: Api = {
    port: (server.address() as AddressInfo).port, db, boxes, logs, clock,
    close: () => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => { db.close(); resolve(); }); }),
  };
  open.push(api);
  return api;
}

function request(api: Api, method: string, path: string, body?: Uint8Array, headers: Record<string, string> = {}): Promise<Answer> {
  return new Promise((resolve, reject) => {
    const all = { ...(body && { 'content-type': 'application/octet-stream', 'content-length': String(body.length) }), ...headers };
    const req = http.request({ host: '127.0.0.1', port: api.port, path, method, headers: all, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => resolve({ status: res.statusCode!, headers: res.headers, body: Buffer.concat(chunks) }));
    });
    req.on('error', reject);
    req.end(body);
  });
}

const pathOf = (box: TestBox, suffix = '') => `/v1/boxes/${box.id.toString('hex')}${suffix}`;
const errorOf = (answer: Answer) => (JSON.parse(answer.body.toString('utf8')) as { error?: string; status?: string });

test('with the switch off the box paths do not exist', async () => {
  const api = await apiWith({ boxes: false });
  const box = newBox();
  for (const [method, path] of [['GET', pathOf(box)], ['POST', pathOf(box)], ['POST', pathOf(box, '/collect')], ['POST', pathOf(box, '/tombstone')]] as const) {
    const answer = await request(api, method, path, method === 'POST' ? recordOf(box) : undefined);
    assert.equal(answer.status, 404);
    assert.deepEqual(errorOf(answer), { error: 'not_found' });
  }
  const tables = api.db.prepare("SELECT name FROM sqlite_master WHERE name = 'private_box'").all();
  assert.deepEqual(tables, [], 'no table either');
});

test('a box is written, read by anyone who knows its id, collected by a reader and then gone', async () => {
  const api = await apiWith();
  const box = newBox();
  const record = recordOf(box);
  assert.equal((await request(api, 'GET', pathOf(box))).status, 404);

  const stored = await request(api, 'POST', pathOf(box), record);
  assert.equal(stored.status, 200);
  assert.deepEqual(errorOf(stored), { status: 'stored' });
  assert.equal(stored.headers.connection, 'close');

  const read = await request(api, 'GET', pathOf(box));
  assert.equal(read.status, 200);
  assert.equal(read.headers['content-type'], 'application/octet-stream');
  assert.ok(read.body.equals(record));

  const again = await request(api, 'POST', pathOf(box), recordOf(box));
  assert.equal(again.status, 409);
  assert.deepEqual(errorOf(again), { error: 'box_exists' });

  assert.equal((await request(api, 'POST', pathOf(box, '/collect'), randomBytes(32))).status, 403);
  assert.equal((await request(api, 'POST', pathOf(box, '/collect'), randomBytes(31))).status, 400);
  const collected = await request(api, 'POST', pathOf(box, '/collect'), box.secret);
  assert.equal(collected.status, 200);
  assert.deepEqual(errorOf(collected), { status: 'gone' });
  assert.equal((await request(api, 'GET', pathOf(box))).status, 410);
  assert.equal((await request(api, 'POST', pathOf(box, '/collect'), box.secret)).status, 200, 'a repeat finds it gone');
  assert.equal((await request(api, 'POST', pathOf(box), record)).status, 409);
  // Nothing in the log names a box.
  assert.ok(!api.logs.some((line) => line.includes(box.id.toString('hex'))));
});

test('the writer deletes its box with a tombstone; nobody else can', async () => {
  const api = await apiWith();
  const [box, other] = [newBox(), newBox()];
  await request(api, 'POST', pathOf(box), recordOf(box));
  assert.equal((await request(api, 'POST', pathOf(box, '/tombstone'), tombstoneOf(other))).status, 403);
  assert.equal((await request(api, 'POST', pathOf(box, '/tombstone'), randomBytes(64))).status, 403);
  assert.equal((await request(api, 'GET', pathOf(box))).status, 200);
  assert.equal((await request(api, 'POST', pathOf(box, '/tombstone'), tombstoneOf(box))).status, 200);
  assert.equal((await request(api, 'GET', pathOf(box))).status, 410);
  assert.equal((await request(api, 'POST', pathOf(other, '/tombstone'), tombstoneOf(other))).status, 404);
});

test('a write is refused unless it is a whole record signed by its id', async () => {
  const api = await apiWith();
  const box = newBox();
  const record = recordOf(box);
  assert.equal((await request(api, 'POST', pathOf(box), record.subarray(1))).status, 400);
  assert.equal((await request(api, 'POST', pathOf(box), Buffer.concat([record, Buffer.alloc(1)]))).status, 400);
  assert.equal((await request(api, 'POST', pathOf(newBox()), record)).status, 400, 'signed by another key');
  assert.equal((await request(api, 'POST', pathOf(box), record, { 'content-type': 'text/plain' })).status, 400);
  assert.equal((await request(api, 'PUT', pathOf(box), record)).status, 405);
  assert.equal((await request(api, 'GET', pathOf(box, '/collect'))).status, 405);
  assert.equal(api.boxes!.count(), 0);
});

test('boxes expire 67 days after they were stored', async () => {
  const api = await apiWith();
  const box = newBox();
  await request(api, 'POST', pathOf(box), recordOf(box));
  api.clock.ms += 66 * DAY * 1000;
  assert.equal((await request(api, 'GET', pathOf(box))).status, 200);
  api.clock.ms += (DAY + 3600) * 1000;
  assert.equal((await request(api, 'GET', pathOf(box))).status, 404);
  assert.equal(api.boxes!.count(), 0);
});

test('writes have a cap from everyone, and past half of it the proof of work is asked', async () => {
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 2 }, silentLogger);
  const api = await apiWith({ pow, limits: { writes: { limit: 4, windowMs: 3_600_000 } } });
  const write = (headers: Record<string, string> = {}) => {
    const box = newBox();
    return request(api, 'POST', pathOf(box), recordOf(box), headers);
  };
  assert.equal((await write()).status, 200);
  assert.equal((await write()).status, 200);
  const asked = await write();
  assert.equal(asked.status, 428);
  const { pow: challenge } = JSON.parse(asked.body.toString('utf8')) as { pow: PowChallenge };
  assert.equal((await write({ 'nightmail-pow': powHeader(challenge) })).status, 200);
  assert.equal(api.boxes!.count(), 3);
});

/** The app's vectors: boxes of one channel, all written with the same send stamp key (`stampKey`). */
type Vectors = {
  stampKey: string;
  boxes: { id: string; record: string; collectSecret: string; tombstone: string; stampFor: string }[];
  /** Records for the first box that the app's reader refuses by their collect tag; `signed`: by the box's key. */
  refused: { name: string; record: string; signed: boolean }[];
};
const VECTORS = JSON.parse(readFileSync(new URL('../../../packages/test-vectors/crypto/box.json', import.meta.url), 'utf8')) as Vectors;

test('admissions are replaceable: bound to the box, spent only by a stored box, refunded when not stored', async () => {
  const bind = Buffer.from(VECTORS.stampKey, 'hex');
  const [first, next] = VECTORS.boxes.map((box) => ({ path: `/v1/boxes/${box.id}`, record: Buffer.from(box.record, 'hex'), proof: box.stampFor }));
  const seen = { claims: 0, refunds: 0, mismatches: 0, used: false };
  const ticket: Ticket = {
    bind: bind.toString('hex'),
    claim: () => {
      if (seen.used) throw new AdmissionSpent(json(409, { error: 'stamp_used' }));
      seen.claims += 1;
      seen.used = true;
    },
    refund: () => { seen.refunds += 1; },
    mismatched: () => {
      seen.mismatches += 1;
      return json(400, { error: 'stamp_invalid' });
    },
    capRefused: () => {},
  };
  const admission: Admission = {
    name: 'test',
    admit: ({ headers }) => (headers['x-ticket'] === 'yes' ? { kind: 'admitted', ticket } : { kind: 'refused', reply: json(429, { error: 'stamp_required' }) }),
  };
  const api = await apiWith({ admissions: [admission] });
  const ticketed = (proof?: string) => ({ 'x-ticket': 'yes', ...(proof !== undefined && { 'nightmail-stamp-for': proof }) });
  assert.equal((await request(api, 'POST', first!.path, first!.record)).status, 429, 'no ticket');
  // What an admission seen on its way cannot be spent on: a box of someone else's, whether its record
  // names another key or copies the stamp's; and this very box without the stamp key's word for it, or with its word
  // for another box.
  const thief = newBox();
  const stolen = [
    await request(api, 'POST', pathOf(thief), recordOf(thief), ticketed(first!.proof)),
    await request(api, 'POST', pathOf(thief), recordOf(thief, bind), ticketed(first!.proof)),
    await request(api, 'POST', pathOf(thief), recordOf(thief, bind), ticketed()),
    await request(api, 'POST', first!.path, first!.record, ticketed()),
    await request(api, 'POST', first!.path, first!.record, ticketed(next!.proof)),
    await request(api, 'POST', first!.path, first!.record, ticketed('zz'.repeat(64))),
  ];
  assert.deepEqual(stolen.map((reply) => reply.status), [400, 400, 400, 400, 400, 400]);
  assert.deepEqual([seen.mismatches, seen.claims], [6, 0]);
  assert.equal((await request(api, 'GET', pathOf(thief))).status, 404);
  assert.equal((await request(api, 'POST', first!.path, first!.record, ticketed(first!.proof))).status, 200);
  assert.deepEqual([seen.claims, seen.refunds], [1, 0]);
  // The same box again: not stored, nothing spent.
  assert.equal((await request(api, 'POST', first!.path, first!.record, ticketed(first!.proof))).status, 409);
  assert.deepEqual([seen.claims, seen.refunds], [1, 1]);
  // The admission used meanwhile by something else: the box is not stored.
  const spent = await request(api, 'POST', next!.path, next!.record, ticketed(next!.proof));
  assert.equal(spent.status, 409);
  assert.deepEqual(errorOf(spent), { error: 'stamp_used' });
  assert.equal((await request(api, 'GET', next!.path)).status, 404);
});

test('a send stamp admits one box, the one its key signed for, and is spent with it', async () => {
  const DAY = 20_000;
  const values = { ctx: 'cc'.repeat(32), root: '11'.repeat(32), day: DAY, period: 3, eph: VECTORS.stampKey, server: '55'.repeat(32) };
  // A verifier that takes any header as a valid stamp for the vectors' key, its nullifier the header's first letter.
  const verifier: StampVerifier = {
    available: () => true,
    inspect: async (header) => ({ ok: true, ...values, nul: header.charCodeAt(0).toString(16).padStart(2, '0').repeat(32) }),
    verify: async (header) => ({ ok: true, ...values, nul: header.charCodeAt(0).toString(16).padStart(2, '0').repeat(32) }),
    close: async () => {},
  };
  let nullifiers!: StampNullifiers;
  const stamps = (mode: StampMode) => (db: Database) => {
    nullifiers = new StampNullifiers(db);
    return new StampService({ mode, verifier, roots: { check: async () => 'known' }, nullifiers, ctx: values.ctx, server: values.server, log: silentLogger });
  };
  const api = await apiWith({ stamps: stamps('required') });
  api.clock.ms = DAY * 86_400_000 + 7_200_000;
  const [first, next] = VECTORS.boxes.map((box) => ({ path: `/v1/boxes/${box.id}`, record: Buffer.from(box.record, 'hex'), proof: box.stampFor }));
  const stamped = (stamp: string, proof?: string) => ({ 'nightmail-stamp': stamp, ...(proof !== undefined && { 'nightmail-stamp-for': proof }) });

  const bare = await request(api, 'POST', first!.path, first!.record);
  assert.deepEqual([bare.status, errorOf(bare)], [429, { error: 'stamp_required' }]);
  // Lifted on its way: of no use for a box of the thief's, nor for this one without the key's signature for it.
  const thief = newBox();
  for (const stolen of [
    await request(api, 'POST', pathOf(thief), recordOf(thief, Buffer.from(VECTORS.stampKey, 'hex')), stamped('AAAA', first!.proof)),
    await request(api, 'POST', first!.path, first!.record, stamped('AAAA')),
    await request(api, 'POST', first!.path, first!.record, stamped('AAAA', next!.proof)),
  ]) assert.deepEqual([stolen.status, errorOf(stolen)], [400, { error: 'stamp_invalid' }]);
  assert.equal(nullifiers.count(), 0, 'nothing spent');

  assert.equal((await request(api, 'POST', first!.path, first!.record, stamped('AAAA', first!.proof))).status, 200);
  assert.equal(nullifiers.count(), 1);
  // Spent: not good for another box, even one its key signed for. A new stamp is.
  const again = await request(api, 'POST', next!.path, next!.record, stamped('AAAA', next!.proof));
  assert.deepEqual([again.status, errorOf(again)], [409, { error: 'stamp_used' }]);
  assert.equal((await request(api, 'POST', next!.path, next!.record, stamped('BBBB', next!.proof))).status, 200);
  assert.deepEqual([nullifiers.count(), api.boxes!.count()], [2, 2]);
});

test('the vectors the app writes (packages/test-vectors/crypto/box.json) pass the server checks', () => {
  const vectors = VECTORS;
  const stampKey = Buffer.from(vectors.stampKey, 'hex');
  assert.ok(vectors.boxes.length >= 3);
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db);
  for (const box of vectors.boxes) {
    const [id, record] = [Buffer.from(box.id, 'hex'), Buffer.from(box.record, 'hex')];
    assert.ok(isSignedRecord(id, record));
    assert.ok(isTombstone(id, Buffer.from(box.tombstone, 'hex')));
    // The stamp key's word for this box, and for no other box nor from any other key.
    const proof = Buffer.from(box.stampFor, 'hex');
    assert.ok(isStampFor(stampKey, id, proof));
    assert.ok(!isStampFor(stampKey, Buffer.from(vectors.boxes.find((other) => other.id !== box.id)!.id, 'hex'), proof));
    assert.ok(!isStampFor(randomBytes(32), id, proof));
    assert.equal(store.write(id, record, T0), 'stored');
    assert.equal(store.collect(id, Buffer.from(box.collectSecret, 'hex')), 'gone');
  }
  assert.equal(new Set(vectors.boxes.map((box) => box.id)).size, vectors.boxes.length);
  db.close();
});

test('a box with another collect tag: the server takes what its writer signed, and the reader\'s secret does not collect it', () => {
  const first = VECTORS.boxes[0]!;
  const [id, secret, good] = [Buffer.from(first.id, 'hex'), Buffer.from(first.collectSecret, 'hex'), Buffer.from(first.record, 'hex')];
  assert.deepEqual(VECTORS.refused.map((refused) => refused.signed), [true, true, true, false, false]);
  for (const refused of VECTORS.refused) {
    const record = Buffer.from(refused.record, 'hex');
    assert.equal(record.length, BOX_RECORD_BYTES, refused.name);
    // The tag is not the one the reader's secret gives: what the app compares before it opens anything.
    assert.ok(!collectTagFor(id, secret).equals(collectTagOf(record)), refused.name);
    assert.ok(collectTagFor(id, secret).equals(collectTagOf(good)));
    // Nothing else of the record's own differs from the good box's: bind, nonce, ciphertext and tag.
    assert.ok(record.subarray(0, 32).equals(good.subarray(0, 32)) && record.subarray(128).equals(good.subarray(128)), refused.name);
    // The signature covers the tag: one changed on the way is not a box, one its writer signed is.
    assert.equal(isSignedRecord(id, record), refused.signed, refused.name);
    if (!refused.signed) continue;
    const db = openDatabase(MEMORY);
    const store = new BoxStore(db);
    assert.equal(store.write(id, record, T0), 'stored');
    assert.equal(store.collect(id, secret), 'refused', refused.name);
    assert.deepEqual(store.read(id).kind, 'record');
    db.close();
  }
});

test('store: the cap counts what is there, also after a prune by turns, a refused admission and a new start', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db, { maxBoxes: 3 });
  const put = (s: BoxStore, at: number, also?: () => void) => s.write(randomBytes(32), randomBytes(BOX_RECORD_BYTES), at, also);
  assert.throws(() => put(store, T0, () => { throw new Error('refused'); }));
  assert.deepEqual([put(store, T0), put(store, T0), put(store, T0 + DAY), put(store, T0 + DAY)], ['stored', 'stored', 'stored', 'full']);
  assert.equal(put(new BoxStore(db, { maxBoxes: 3 }), T0 + DAY), 'full');
  const over = T0 + 67 * DAY + 3600;
  assert.deepEqual([store.prune(over, 1), store.prune(over, 1), store.prune(over, 1)], [1, 1, 0]);
  assert.deepEqual([put(store, over), put(store, over), put(store, over)], ['stored', 'stored', 'full']);
});
