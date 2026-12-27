// Private boxes (NIGHTMAIL_BOXES=on): the store, the routes and the write admissions.
import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, generateKeyPairSync, type KeyObject, randomBytes, sign } from 'node:crypto';
import { readFileSync } from 'node:fs';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { MemoryNonceStore } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { type Admission, AdmissionSpent, type Ticket } from '../src/api/admission.ts';
import { type BoxLimits, Boxes, parseBoxRoute } from '../src/api/boxes.ts';
import { createApiServer } from '../src/api/mailbox-api.ts';
import { json } from '../src/api/reply.ts';
import { BOX_RECORD_BYTES, collectTagFor, collectTagOf, groupSlot, isSignedRecord, isStampFor, isTombstone, roundSlot, signedBy } from '../src/boxes/format.ts';
import { BoxStore, DEFAULT_BOX_RETENTION_S } from '../src/boxes/store.ts';
import { StampNullifiers } from '../src/stamp/nullifiers.ts';
import { type StampMode, StampService } from '../src/stamp/stamps.ts';
import type { StampVerifier } from '../src/stamp/verifier.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import type { PowChallenge, PowService } from '../src/pow.ts';
import { silentLogger } from '../src/log.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { type Database, MEMORY, openDatabase } from '../src/storage/db.ts';
import { capturingLogger } from './smtp-helpers.ts';
import { CHEAP_EFFORTS, cheapPow, powHeader } from './pow-helpers.ts';

const T0 = 1_794_873_600; // seconds, a whole hour
const DAY = 86_400;
/** A store whose clock never sees a break: these tests jump days at once (the clock has tests of its own). */
const NO_BREAKS = Number.MAX_SAFE_INTEGER;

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
  const store = new BoxStore(db, { maxGapS: NO_BREAKS });
  const [a, b, c] = [newBox(), newBox(), newBox()];
  const record = recordOf(a);
  assert.equal(store.write(a.id, record, T0 + 100), 'stored');
  assert.equal(store.write(a.id, recordOf(a), T0 + 200), 'exists');
  assert.deepEqual(store.read(a.id), { kind: 'record', record: new Uint8Array(record) });
  assert.deepEqual(store.read(b.id), { kind: 'absent' });

  assert.equal(store.collect(a.id, randomBytes(32)), 'refused');
  assert.equal(store.collect(a.id, a.secret), 'gone');
  assert.equal(store.collect(a.id, a.secret), 'gone', 'a repeat is harmless');
  assert.deepEqual(store.read(a.id), { kind: 'gone', proof: new Uint8Array(a.secret) }, 'with the secret that collected it');
  assert.equal(store.write(a.id, record, T0 + 300), 'exists', 'a gone box is not written again');
  assert.equal(store.collect(b.id, b.secret), 'absent');

  assert.equal(store.write(b.id, recordOf(b), T0 + 3 * DAY), 'stored');
  assert.equal(store.tombstone(b.id, tombstoneOf(b)), 'gone');
  assert.equal(store.tombstone(c.id, tombstoneOf(c)), 'absent');

  // Kept 67 days from its stored hour (rounded down), then deleted, tombstones too.
  assert.equal(store.prune(T0 + 67 * DAY + 3599), 0);
  assert.equal(store.prune(T0 + 67 * DAY + 3600), 1);
  assert.deepEqual(store.read(a.id), { kind: 'absent' });
  assert.deepEqual(store.read(b.id), { kind: 'gone', proof: new Uint8Array(tombstoneOf(b)) }, 'with its tombstone');
  assert.equal(store.prune(T0 + 71 * DAY), 1);
  assert.equal(store.count(), 0);
  db.close();
});

/** Prunes every half hour from `from` to before `to`; returns how many went. */
function walkPruning(store: BoxStore, from: number, to: number): number {
  let removed = 0;
  for (let t = from; t < to; t += 1800) removed += store.prune(t);
  return removed;
}

test('store: a clock that jumps ahead (or a server stopped) does not expire boxes early: each keeps the time it had left', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db, { retentionS: DEFAULT_BOX_RETENTION_S });
  const [a, b, d] = [newBox(), newBox(), newBox()];
  assert.equal(store.write(a.id, recordOf(a), T0), 'stored');
  const walk = (from: number, to: number) => walkPruning(store, from, to);
  assert.equal(walk(T0, T0 + 10 * DAY), 0, 'ticks every half hour: no break');
  const last = T0 + 10 * DAY - 1800;
  const jump = last + 365 * DAY;
  assert.equal(store.prune(jump), 0, 'a year ahead: nothing goes');
  assert.equal(store.read(a.id).kind, 'record');
  assert.ok(store.keptFromHour(jump) <= Math.floor(T0 / 3600), 'the news keep its tag');
  assert.equal(store.write(b.id, recordOf(b), jump), 'stored');
  // `a` had 57 days and an hour left at the last tick before the jump: it keeps them on the new clock.
  const end = (Math.floor(T0 / 3600) + 1) * 3600 + DEFAULT_BOX_RETENTION_S + 365 * DAY;
  assert.equal(walk(jump, end), 0);
  assert.equal(store.prune(end), 1, 'gone when its time is over, not before');
  assert.equal(store.read(b.id).kind, 'record', 'a box stored after the jump has its own whole term');
  assert.equal((db.prepare('SELECT count(*) AS n FROM box_shift').get() as { n: number }).n, 0, 'the shift goes with the last box before it');
  // A clock set back is followed: a box written then has its whole term (and never less).
  const back = end - 30 * DAY;
  assert.equal(store.prune(back), 0);
  assert.equal(store.write(d.id, recordOf(d), back), 'stored');
  assert.equal(walk(back, back + DEFAULT_BOX_RETENTION_S), 1, 'b, on its term by the clock it was stored with');
  assert.equal(store.read(d.id).kind, 'record');
  db.close();
});

test('store: a jump shorter than the gap is followed as time; one longer only lengthens what was stored before it', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db, { maxGapS: 3600 });
  const [a, b] = [newBox(), newBox()];
  store.write(a.id, recordOf(a), T0);
  store.prune(T0);
  assert.equal(store.tick(T0 + 3600), 0, 'an hour: not a break');
  assert.equal(store.tick(T0 + 3600 + 3601), 2, 'over an hour: its hours, rounded up, are added');
  store.write(b.id, recordOf(b), T0 + 3 * 3600);
  // Without the break `a` would go at T0 + 1 h + 67 days; it goes two hours later, and `b` on its own term.
  const aEnds = T0 + 3 * 3600 + DEFAULT_BOX_RETENTION_S;
  assert.equal(walkPruning(store, T0 + 3 * 3600, aEnds), 0);
  assert.equal(store.prune(aEnds), 1);
  assert.equal(store.read(b.id).kind, 'record');
  assert.equal(store.prune(aEnds + 1800), 0);
  assert.equal(store.prune(aEnds + 3600), 1, 'b, stored after the break, on its own term');
  db.close();
});

test('store: nothing but the id, the hour and the record is kept; a failed admission stores nothing; full', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db, { maxBoxes: 2 });
  const columns = (db.prepare("SELECT name FROM pragma_table_info('private_box')").all() as { name: string }[]).map((c) => c.name);
  // And its group: the order of the rounds, 20 boxes at a time. None without rounds.
  assert.deepEqual(columns, ['id', 'stored_hour', 'record', 'proof', 'grp']);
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
  assert.deepEqual(parseBoxRoute('/v1/boxes/pow'), { kind: 'pow' });
  assert.deepEqual(parseBoxRoute(`/v1/boxes/${id}/collect`), { kind: 'collect', id });
  for (const path of [`/v1/boxes/${id}/`, `/v1/boxes/${id.toUpperCase()}`, `/v1/boxes/${id.slice(2)}`, `/v1/boxes/${id}?x=1`, '/v1/boxes', undefined]) {
    assert.equal(parseBoxRoute(path), undefined);
  }
});

test('an id of small order is refused: anyone can sign for it', () => {
  // The neutral point: R = it and S = 0 make a signature it takes for any message (Ed25519 as Node verifies it).
  const neutral = Buffer.concat([Buffer.of(1), Buffer.alloc(31)]);
  const forged = Buffer.concat([neutral, Buffer.alloc(32)]);
  const record = randomBytes(BOX_RECORD_BYTES);
  forged.copy(record, 64);
  assert.equal(isSignedRecord(neutral, record), false);
  assert.equal(isTombstone(neutral, forged), false);
  assert.equal(signedBy(neutral, Buffer.from('anything'), forged), false);
  assert.equal(signedBy(Buffer.alloc(32), Buffer.from('anything'), forged), false, 'the sink\'s name, of order 4');
  const box = newBox();
  assert.ok(isSignedRecord(box.id, recordOf(box)), 'a real key still signs');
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
  const boxes = options.boxes === false ? undefined : new BoxStore(db, { maxGapS: NO_BREAKS, ...(options.maxBoxes !== undefined && { maxBoxes: options.maxBoxes }) });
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
  // Gone with its proof: the secret that collected it, which the reader compares with its own.
  const gone = await request(api, 'GET', pathOf(box));
  assert.equal(gone.status, 410);
  assert.ok(gone.body.equals(box.secret));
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
  // Gone with its proof: the tombstone, which anyone who knows the id can check.
  const gone = await request(api, 'GET', pathOf(box));
  assert.equal(gone.status, 410);
  assert.ok(isTombstone(box.id, gone.body));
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

/** A write without a stamp, with the proof of work `GET /v1/boxes/pow` asks for (none if it asks none). */
async function paidWrite(api: Api, box: TestBox): Promise<Answer> {
  const { pow: challenge } = JSON.parse((await request(api, 'GET', '/v1/boxes/pow')).body.toString('utf8')) as { pow: PowChallenge | null };
  return request(api, 'POST', pathOf(box), recordOf(box), challenge ? { 'nightmail-pow': powHeader(challenge) } : {});
}

test('a write without a stamp always pays the proof of work, level 1 at least; the writes have a cap from everyone', async () => {
  const logs: string[] = [];
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 2 }, capturingLogger(logs));
  const api = await apiWith({ pow, limits: { writes: { limit: 4, windowMs: 3_600_000 } } });
  const write = (headers: Record<string, string> = {}) => {
    const box = newBox();
    return request(api, 'POST', pathOf(box), recordOf(box), headers);
  };
  // Nothing written yet: the first write is asked for its work as well, and `GET /v1/boxes/pow` tells it before.
  const told = JSON.parse((await request(api, 'GET', '/v1/boxes/pow')).body.toString('utf8')) as { pow: PowChallenge };
  assert.equal(told.pow.effort, 1);
  assert.equal((await request(api, 'POST', '/v1/boxes/pow')).status, 405);
  const asked = await write();
  assert.equal(asked.status, 428);
  const { pow: challenge } = JSON.parse(asked.body.toString('utf8')) as { pow: PowChallenge };
  assert.equal(challenge.effort, 1);
  assert.equal((await write({ 'nightmail-pow': powHeader(challenge) })).status, 200);
  assert.equal((await write({ 'nightmail-pow': powHeader(challenge) })).status, 428, 'a proof pays once');
  assert.equal((await write({ 'nightmail-pow': powHeader(told.pow) })).status, 200, 'the challenge told before pays too');
  assert.equal(api.boxes!.count(), 2);
  assert.ok(!logs.some((line) => line.includes('proof of work raised')), 'the base level is no alarm');
  // Without the proof of work (its maximum at 0) nothing is asked, as before.
  const off = await apiWith({ limits: { writes: { limit: 1, windowMs: 3_600_000 } } });
  assert.deepEqual(JSON.parse((await request(off, 'GET', '/v1/boxes/pow')).body.toString('utf8')), { pow: null });
  const box = newBox();
  assert.equal((await request(off, 'POST', pathOf(box), recordOf(box))).status, 200);
  const late = newBox();
  assert.equal((await request(off, 'POST', pathOf(late), recordOf(late))).status, 429, 'the cap');
});

test('the operator is told when the store of boxes passes 80 %', async () => {
  const api = await apiWith({ maxBoxes: 5 });
  for (let n = 0; n < 4; n++) {
    const box = newBox();
    assert.equal((await request(api, 'POST', pathOf(box), recordOf(box))).status, 200);
    assert.equal(api.logs.some((line) => line.includes('boxes-filling')), n === 3, `after ${n + 1}`);
  }
});

test('reads and removals: free while their caps have room; past them, 428 and the same request with the proof of work', async () => {
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 2 }, silentLogger);
  const api = await apiWith({ pow, limits: { reads: { limit: 1, windowMs: 60_000 }, removals: { limit: 1, windowMs: 60_000 } } });
  const box = newBox();
  assert.equal((await paidWrite(api, box)).status, 200);
  assert.equal((await request(api, 'GET', pathOf(box))).status, 200);
  const asked = await request(api, 'GET', pathOf(box));
  assert.equal(asked.status, 428);
  const { pow: challenge } = JSON.parse(asked.body.toString('utf8')) as { pow: PowChallenge };
  const paid = await request(api, 'GET', pathOf(box), undefined, { 'nightmail-pow': powHeader(challenge) });
  assert.deepEqual([paid.status, paid.body.length], [200, BOX_RECORD_BYTES]);
  assert.equal((await request(api, 'GET', pathOf(box), undefined, { 'nightmail-pow': powHeader(challenge) })).status, 428, 'once');
  const other = newBox();
  assert.equal((await request(api, 'POST', pathOf(other, '/collect'), other.secret)).status, 404);
  assert.equal((await request(api, 'POST', pathOf(box, '/collect'), box.secret)).status, 428);
  // Without the proof of work (its maximum at 0), a full cap refuses as before.
  const off = await apiWith({ limits: { reads: { limit: 1, windowMs: 60_000 } } });
  assert.equal((await request(off, 'GET', pathOf(box))).status, 404);
  assert.equal((await request(off, 'GET', pathOf(box))).status, 429);
});

/** The app's vectors: boxes of one channel, all written with the same send stamp key (`stampKey`). */
type Vectors = {
  stampKey: string;
  boxes: { id: string; record: string; collectSecret: string; tombstone: string; stampFor: string }[];
  /** Records for the first box that the app's reader refuses by their collect tag; `signed`: by the box's key. */
  refused: { name: string; record: string; signed: boolean }[];
  /** The SHA-256 of the slots of the first box (its record) and the second (gone, collected) in a group's answer with `nonce`. */
  group: { nonce: string; recordSlot: string; goneSlot: string };
  /** The same two in the file of a round with `nonce`. */
  round: { nonce: string; recordSlot: string; goneSlot: string };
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
    admit: ({ headers }) => (headers['x-ticket'] === 'yes' ? { kind: 'admitted', ticket } : { kind: 'refused', reply: json(429, { error: 'stamp_required' }), reason: 'test' }),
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

/** Stamps for the vectors' key: any header is a valid one, its nullifier the header's first letter. */
function stampsForVectors() {
  const DAY = 20_000;
  const values = { ctx: 'cc'.repeat(32), root: '11'.repeat(32), day: DAY, period: 3, eph: VECTORS.stampKey, server: '55'.repeat(32) };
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
  return { DAY, stamps, spent: () => nullifiers.count() };
}

test('a send stamp admits one box, the one its key signed for, and is spent with it', async () => {
  const { DAY, stamps, spent } = stampsForVectors();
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
  assert.equal(spent(), 0, 'nothing spent');

  assert.equal((await request(api, 'POST', first!.path, first!.record, stamped('AAAA', first!.proof))).status, 200);
  assert.equal(spent(), 1);
  // Spent: not good for another box, even one its key signed for. A new stamp is.
  const again = await request(api, 'POST', next!.path, next!.record, stamped('AAAA', next!.proof));
  assert.deepEqual([again.status, errorOf(again)], [409, { error: 'stamp_used' }]);
  assert.equal((await request(api, 'POST', next!.path, next!.record, stamped('BBBB', next!.proof))).status, 200);
  assert.deepEqual([spent(), api.boxes!.count()], [2, 2]);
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
  // A group's answer: the slots the server makes are the ones the app opens.
  const nonce = Buffer.from(vectors.group.nonce, 'hex');
  const [first, second] = vectors.boxes.map((box) => ({ id: Buffer.from(box.id, 'hex'), record: Buffer.from(box.record, 'hex'), secret: Buffer.from(box.collectSecret, 'hex') }));
  const digest = (slot: Buffer) => createHash('sha256').update(slot).digest('hex');
  assert.equal(digest(groupSlot({ id: first!.id, record: first!.record, proof: null }, nonce)), vectors.group.recordSlot);
  assert.equal(digest(groupSlot({ id: second!.id, record: null, proof: second!.secret }, nonce)), vectors.group.goneSlot);
  // And those of the file of a round.
  const ofRound = Buffer.from(vectors.round.nonce, 'hex');
  assert.equal(digest(roundSlot({ id: first!.id, record: first!.record, proof: null }, ofRound)), vectors.round.recordSlot);
  assert.equal(digest(roundSlot({ id: second!.id, record: null, proof: second!.secret }, ofRound)), vectors.round.goneSlot);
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

test('store: a file from before the proofs were kept gets the column, and its gone boxes answer without one', () => {
  const db = openDatabase(MEMORY);
  db.exec('CREATE TABLE private_box (id BLOB PRIMARY KEY, stored_hour INTEGER NOT NULL, record BLOB) WITHOUT ROWID, STRICT');
  const [old, box] = [newBox(), newBox()];
  db.prepare('INSERT INTO private_box (id, stored_hour, record) VALUES (?, ?, NULL)').run(old.id, Math.floor(T0 / 3600));
  const store = new BoxStore(db, { maxGapS: NO_BREAKS });
  assert.deepEqual(store.read(old.id), { kind: 'gone', proof: null });
  assert.equal(store.write(box.id, recordOf(box), T0), 'stored');
  assert.equal(store.collect(box.id, box.secret.subarray(1)), 'refused', 'not a secret');
  assert.equal(store.collect(box.id, box.secret), 'gone');
  assert.deepEqual(store.read(box.id), { kind: 'gone', proof: new Uint8Array(box.secret) });
  db.close();
});

/** Boxes put straight in the store, past the caps and the work. */
function fillWith(api: Api, howMany: number): void {
  for (let n = 0; n < howMany; n++) {
    const box = newBox();
    assert.equal(api.boxes!.write(box.id, recordOf(box), T0), 'stored');
  }
}

test('the work a write without a stamp costs grows as the store fills; below a half it is what an empty one asks', async () => {
  const api = await apiWith({ maxBoxes: 20, pow: cheapPow('mail', { minLevel: 0, maxLevel: 4 }, silentLogger) });
  const asked = async () => (JSON.parse((await request(api, 'GET', '/v1/boxes/pow')).body.toString('utf8')) as { pow: PowChallenge }).pow.effort;
  const seen = [await asked()];
  for (const more of [9, 1, 5, 3]) {
    fillWith(api, more);
    seen.push(await asked());
  }
  // 0, 45, 50, 75 and 90 % full.
  assert.deepEqual(seen, [1, 1, 2, 3, 4].map((level) => CHEAP_EFFORTS[level]!));
});

test('with the stamps on, the last fifth of the store is for the writes that bring one', async () => {
  const { DAY, stamps } = stampsForVectors();
  const api = await apiWith({ maxBoxes: 10, stamps: stamps('optional') });
  api.clock.ms = DAY * 86_400_000 + 7_200_000;
  const bare = (suffix = '') => {
    const box = newBox();
    return request(api, 'POST', pathOf(box, suffix), recordOf(box));
  };
  fillWith(api, 7);
  assert.equal((await bare()).status, 200, 'the eighth, up to 80 %');
  for (const suffix of ['', '/now']) {
    const refused = await bare(suffix);
    assert.deepEqual([refused.status, errorOf(refused)], [507, { error: 'boxes_full' }], suffix);
  }
  assert.ok(api.logs.some((line) => line.includes('boxes-filling')), 'the operator is told');
  VECTORS.boxes.slice(0, 2).forEach((box) => assert.ok(box.stampFor));
  for (const [box, stamp] of [[VECTORS.boxes[0]!, 'AAAA'], [VECTORS.boxes[1]!, 'BBBB']] as const) {
    const stored = await request(api, 'POST', `/v1/boxes/${box.id}`, Buffer.from(box.record, 'hex'), { 'nightmail-stamp': stamp, 'nightmail-stamp-for': box.stampFor });
    assert.equal(stored.status, 200);
  }
  assert.equal(api.boxes!.fill(), 1);
  // Without stamps in the server, or with them off, nobody could use that part: it is anybody's.
  for (const other of [await apiWith({ maxBoxes: 10 }), await apiWith({ maxBoxes: 10, stamps: stamps('off') })]) {
    fillWith(other, 9);
    const box = newBox();
    assert.equal((await request(other, 'POST', pathOf(box), recordOf(box))).status, 200);
  }
});
