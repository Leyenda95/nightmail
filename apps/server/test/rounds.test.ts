// Rounds and the sink of cover traffic (NIGHTMAIL_ROUNDS=on).
import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { generateKeyPairSync, type KeyObject, randomBytes, sign } from 'node:crypto';
import { statSync } from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import type { AddressInfo } from 'node:net';
import { MemoryNonceStore } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { type ApiDeps, createApiServer } from '../src/api/mailbox-api.ts';
import { Boxes } from '../src/api/boxes.ts';
import { SINK_HEX, Sink, WriteTimes } from '../src/api/sink.ts';
import { foldJournal, publishLeft } from '../src/mail-server.ts';
import { BOX_RECORD_BYTES, collectTagFor } from '../src/boxes/format.ts';
import { BoxStore } from '../src/boxes/store.ts';
import { Bulletin, bulletinTag, BULLETIN_HEADER_BYTES, TAG_BYTES } from '../src/mailbox/bulletin.ts';
import { HeldMailboxes, nextRoundMs, startRounds } from '../src/mailbox/rounds.ts';
import { MailboxStore, QuotaExceeded } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { type Database, MEMORY, openDatabase } from '../src/storage/db.ts';
import { silentLogger } from '../src/log.ts';
import { mailbox, sealTo, type TestAddress } from './mail-fixtures.ts';
import { capturingLogger } from './smtp-helpers.ts';
import type { PowChallenge } from '../src/pow.ts';
import { cheapPow, powHeader } from './pow-helpers.ts';
import { tempDir } from './temp-dir.ts';

const HOST = 'mail.nightmail.test';
const T0 = 1_794_873_600; // seconds, a whole hour (and a whole round of 5 minutes)

const envelopeFor = (address: TestAddress, text: string) => sealTo(address, text);
const count = (db: Database, table: string) => (db.prepare(`SELECT count(*) AS n FROM ${table}`).get() as { n: number }).n;

/** The tags of a bulletin, as numbers. */
function tagsOf(body: Buffer): Set<bigint> {
  const n = body.readUInt32BE(28);
  return new Set(Array.from({ length: n }, (_, i) => body.readBigUInt64BE(BULLETIN_HEADER_BYTES + i * TAG_BYTES)));
}

// ---------- Held envelopes ----------

const tombstoneOf = (box: TestBox) => sign(null, Buffer.concat([Buffer.from('nightmail/box-tombstone/v1'), box.id]), box.key);

test('held envelopes: answered and checked as before, invisible until the round, then all under its minute', () => {
  const db = openDatabase(MEMORY);
  let bulletin: Bulletin | undefined;
  const inner = new MailboxStore(db, { onDelivered: (key, at) => bulletin?.delivered(key, at) });
  bulletin = new Bulletin(db, T0);
  const held = new HeldMailboxes(db, inner);
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');

  held.deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan, 'uno') }], T0 + 17);
  held.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana, 'para ana') }, { addrKey: juan.addrKey, envelope: envelopeFor(juan, 'dos') }], T0 + 130);
  assert.equal(held.held(), 3);
  assert.equal(held.list(juan.addrKey, 0, 10).messages.length, 0, 'nothing to list yet');
  assert.equal(tagsOf(bulletin.serve((T0 + 200) * 1000, true)).size, 0, 'nor in the bulletin');

  // The held rows say nothing of when they came: no time column, no rowid.
  const columns = (db.prepare("SELECT name FROM pragma_table_info('held_envelope')").all() as { name: string }[]).map((c) => c.name);
  assert.deepEqual(columns, ['id', 'addr_key', 'envelope', 'origin']);

  assert.deepEqual(held.flush(T0 + 300), { published: 3, dropped: 0 });
  assert.equal(held.held(), 0);
  const listed = held.list(juan.addrKey, 0, 10).messages;
  assert.equal(listed.length, 2);
  assert.ok(listed.every((m) => m.receivedAt === T0 + 300), 'both under the round, whatever their own minute');
  const key = Buffer.from(bulletin.keyOf(juan.addrKey), 'hex');
  const tags = tagsOf(bulletin.serve((T0 + 301) * 1000, false));
  assert.ok(tags.has(bulletinTag(key, (T0 + 300) / 60).readBigUInt64BE()), 'the bulletin tells the round minute');
  assert.ok(!tags.has(bulletinTag(key, Math.floor((T0 + 17) / 60)).readBigUInt64BE()), 'never the arrival minute');
  assert.equal(tags.size, 2, 'one tag per mailbox for the round');
  db.close();
});

test('held envelopes: the quota counts what waits (the answers stay the route\'s), and a failed admission holds nothing', () => {
  const db = openDatabase(MEMORY);
  const juan = mailbox('juan.perez');
  const one = envelopeFor(juan, 'x');
  const inner = new MailboxStore(db, { quotaBytes: 2 * one.length });
  const held = new HeldMailboxes(db, inner);
  held.deliver([{ addrKey: juan.addrKey, envelope: one }], T0);
  assert.ok(held.hasRoomFor(juan.addrKey, one.length));
  held.deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan, 'y') }], T0);
  assert.ok(!held.hasRoomFor(juan.addrKey, one.length), 'two waiting fill it');
  assert.throws(() => held.deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan, 'z') }], T0), QuotaExceeded);
  assert.throws(() => held.deliver([{ addrKey: mailbox('ana').addrKey, envelope: envelopeFor(juan, 'w') }], T0, () => {
    throw new Error('stamp used');
  }), /stamp used/);
  assert.equal(held.held(), 2, 'the refused ones left nothing');
  assert.deepEqual(held.flush(T0 + 300), { published: 2, dropped: 0 });
  db.close();
});

test('held envelopes: published in a random order, and what waits survives a restart', (t) => {
  const file = path.join(tempDir(t), 'mail.sqlite');
  const juan = mailbox('juan.perez');
  let db = openDatabase(file);
  let held = new HeldMailboxes(db, new MailboxStore(db));
  const sent = Array.from({ length: 24 }, (_, i) => envelopeFor(juan, `mensaje ${i}`));
  for (const envelope of sent) held.deliver([{ addrKey: juan.addrKey, envelope }], T0);
  db.close();

  db = openDatabase(file);
  const inner = new MailboxStore(db);
  held = new HeldMailboxes(db, inner);
  assert.equal(held.held(), 24);
  held.flush(T0 + 300);
  const order = held.list(juan.addrKey, 0, 100).messages.map((m) => Buffer.from(inner.get(juan.addrKey, m.id)!).toString('hex'));
  assert.equal(order.length, 24);
  assert.notDeepEqual(order, sent.map((e) => e.toString('hex')), 'not the arrival order (1 in 24! to fail)');
  db.close();
});

test('rounds: aligned on multiples of the round, the first one at start, and they stop', async () => {
  assert.equal(nextRoundMs(T0 * 1000, 300), (T0 + 300) * 1000);
  assert.equal(nextRoundMs(T0 * 1000 + 1, 300), (T0 + 300) * 1000);
  assert.equal(nextRoundMs((T0 + 299) * 1000, 300), (T0 + 300) * 1000);
  const runs: number[] = [];
  let ms = (T0 + 299) * 1000 + 990; // 10 ms before a boundary
  const stop = startRounds(300, (s) => runs.push(s), () => ms, silentLogger);
  assert.deepEqual(runs, [T0 + 299], 'at start');
  ms = (T0 + 300) * 1000;
  await new Promise((resolve) => setTimeout(resolve, 60));
  assert.deepEqual(runs, [T0 + 299, T0 + 300], 'at the boundary');
  stop();
  assert.throws(() => startRounds(5, () => {}, () => ms, silentLogger), RangeError);
});

// ---------- Held boxes ----------

type TestBox = { id: Buffer; key: KeyObject; secret: Buffer };

function newBox(): TestBox {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  return { id: publicKey.export({ format: 'der', type: 'spki' }).subarray(-32), key: privateKey, secret: randomBytes(32) };
}

function recordOf(box: TestBox): Buffer {
  const bind = randomBytes(32);
  const tag = collectTagFor(box.id, box.secret);
  const rest = randomBytes(BOX_RECORD_BYTES - 128);
  const signature = sign(null, Buffer.concat([Buffer.from('nightmail/box/v1'), box.id, bind, tag, rest]), box.key);
  return Buffer.concat([bind, tag, signature, rest]);
}

test('held boxes: unreadable until the round, still written once, a tombstone drops one waiting', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db, { held: true, maxBoxes: 3 });
  const [a, b, c, d] = [newBox(), newBox(), newBox(), newBox()];
  assert.equal(store.write(a.id, recordOf(a), T0 + 10), 'stored');
  assert.deepEqual(store.read(a.id), { kind: 'absent' }, 'nobody reads it before the round');
  assert.equal(store.write(a.id, recordOf(a), T0 + 20), 'exists', 'its id is taken already');
  assert.equal(store.collect(a.id, a.secret), 'absent');
  assert.equal(store.write(b.id, recordOf(b), T0 + 30), 'stored');
  assert.equal(store.tombstone(b.id, tombstoneOf(b)), 'gone');
  assert.deepEqual(store.read(b.id), { kind: 'absent' }, 'nothing of it shows before its round');
  assert.equal(store.tombstone(b.id, tombstoneOf(b)), 'gone', 'a repeat is harmless');
  assert.equal(store.write(b.id, recordOf(b), T0 + 50), 'exists', 'nor after its tombstone');
  assert.equal(store.write(c.id, recordOf(c), T0 + 60), 'stored');
  assert.equal(store.write(d.id, recordOf(d), T0 + 70), 'full', 'waiting boxes count toward the cap');
  const columns = (db.prepare("SELECT name FROM pragma_table_info('held_box')").all() as { name: string }[]).map((x) => x.name);
  assert.deepEqual(columns, ['id', 'record']);

  assert.equal(store.publish(T0 + 3600 + 5), 2);
  assert.equal(store.waiting(), 0);
  assert.equal(store.read(a.id).kind, 'record');
  assert.equal(store.read(b.id).kind, 'gone');
  const hours = db.prepare('SELECT stored_hour FROM private_box WHERE id = ?').get(a.id) as { stored_hour: number };
  assert.equal(hours.stored_hour * 3600, T0 + 3600, 'the hour of the round, not of the write');
  db.close();
});

test('held boxes written to be read now (a pairing): readable at once, still listed at their round, written once', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db, { held: true });
  const [a, b, c] = [newBox(), newBox(), newBox()];
  const record = recordOf(a);
  assert.equal(store.write(a.id, record, T0 + 10, undefined, true), 'stored');
  const early = store.read(a.id);
  assert.ok(early.kind === 'record' && Buffer.from(early.record).equals(record), 'read before its round');
  assert.equal(store.write(a.id, recordOf(a), T0 + 20, undefined, true), 'exists');
  assert.equal(store.write(b.id, recordOf(b), T0 + 30), 'stored');
  assert.deepEqual(store.read(b.id), { kind: 'absent' }, 'any other one still waits');
  assert.equal(store.write(c.id, recordOf(c), T0 + 40, undefined, true), 'stored');
  assert.equal(store.tombstone(c.id, tombstoneOf(c)), 'gone');
  assert.deepEqual(store.read(c.id), { kind: 'gone', proof: new Uint8Array(tombstoneOf(c)) }, 'taken back before its round, with its tombstone');
  assert.equal(store.waiting(), 3, 'all three wait for the round');
  assert.equal(store.publish(T0 + 300), 2, 'as any round counts them');
  assert.equal(count(db, 'held_now'), 0);
  assert.equal(store.read(a.id).kind, 'record');
  assert.equal(store.read(c.id).kind, 'gone');
  db.close();
});

test('boxes without rounds: no held table, written boxes readable at once', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db);
  const a = newBox();
  assert.equal(store.write(a.id, recordOf(a), T0), 'stored');
  assert.equal(store.read(a.id).kind, 'record');
  assert.equal(store.publish(T0 + 300), 0);
  assert.equal(count(db, "sqlite_master WHERE name = 'held_box'"), 0);
  db.close();
});

// ---------- The API: held deliveries and the sink ----------

type Api = { port: number; db: Database; inner: MailboxStore; held: HeldMailboxes; boxStore: BoxStore; logs: string[]; close(): Promise<void> };
type Answer = { status: number; body: string; length: string | undefined };

const open: Api[] = [];
afterEach(async () => {
  for (const api of open.splice(0)) await api.close();
});

async function apiWith(addresses: TestAddress[], options: { sink?: boolean; sinkLimit?: number } = {}): Promise<Api> {
  const db = openDatabase(MEMORY);
  const inner = new MailboxStore(db);
  const held = new HeldMailboxes(db, inner);
  const index = new ResolutionIndex();
  index.addBlock(1, addresses.map((a) => a.entry));
  const logs: string[] = [];
  const log = capturingLogger(logs);
  const now = () => (T0 + 42) * 1000;
  const boxStore = new BoxStore(db, { held: true });
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 4 }, log);
  const deps: ApiDeps = {
    hosts: () => [HOST], directory: new AddressDirectory(index), store: held, nonceStore: new MemoryNonceStore(T0 - 10_000), log, now, pow,
    boxes: new Boxes({ store: boxStore, log, now, pow }),
    ...(options.sink !== false && { sink: new Sink(log, options.sinkLimit ? { writes: { limit: options.sinkLimit, windowMs: 3_600_000 } } : {}) }),
  };
  const server = createApiServer(deps);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const api: Api = {
    port: (server.address() as AddressInfo).port, db, inner, held, boxStore, logs,
    close: () => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }),
  };
  open.push(api);
  return api;
}

function post(api: Api, path: string, body: Uint8Array, headers: Record<string, string> = {}): Promise<Answer> {
  return new Promise((resolve, reject) => {
    const all = { 'content-type': 'application/octet-stream', 'content-length': String(body.length), ...headers };
    const req = http.request({ host: '127.0.0.1', port: api.port, path, method: 'POST', headers: all, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => resolve({ status: res.statusCode!, body: Buffer.concat(chunks).toString('utf8'), length: res.headers['content-length'] }));
    });
    req.on('error', reject);
    req.end(body);
  });
}

/** A box write without a stamp, with the proof of work `GET /v1/boxes/pow` asks for (always). */
async function paidPost(api: Api, path: string, body: Uint8Array): Promise<Answer> {
  const asked = await fetch(`http://127.0.0.1:${api.port}/v1/boxes/pow`);
  const { pow } = (await asked.json()) as { pow: PowChallenge };
  return post(api, path, body, { 'nightmail-pow': powHeader(pow) });
}

/** A fake envelope as the app's cover sends it: the smallest envelope's length, version and suite, random bytes. */
function coverEnvelope(): Buffer {
  const body = randomBytes(4158);
  body[0] = 0x02;
  body[1] = 0x01;
  return body;
}

test('API with rounds: a box written at /now is read at once, one written as always waits for the round', async () => {
  const api = await apiWith([]);
  const [now, later] = [newBox(), newBox()];
  const first = await paidPost(api, `/v1/boxes/${Buffer.from(now.id).toString('hex')}/now`, recordOf(now));
  assert.deepEqual([first.status, first.body], [200, '{"status":"stored"}']);
  assert.equal(api.boxStore.read(now.id).kind, 'record');
  const second = await paidPost(api, `/v1/boxes/${Buffer.from(later.id).toString('hex')}`, recordOf(later));
  assert.equal(second.status, 200);
  assert.equal(api.boxStore.read(later.id).kind, 'absent');
  const again = await paidPost(api, `/v1/boxes/${Buffer.from(now.id).toString('hex')}/now`, recordOf(now));
  assert.equal(again.status, 409, 'written once');
});

test('API with rounds: a delivery is answered as stored and listed only after the round', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  const answer = await post(api, `/v1/box/${juan.entry.addrKey}/deliver`, envelopeFor(juan, 'hola'));
  assert.deepEqual([answer.status, answer.body], [200, '{"status":"delivered"}']);
  assert.equal(api.inner.list(juan.addrKey, 0, 10).messages.length, 0);
  assert.equal(api.held.held(), 1);
  api.held.flush(T0 + 300);
  assert.equal(api.inner.list(juan.addrKey, 0, 10).messages.length, 1);
});

test('sink: a fake envelope or box gets the answer of a stored one, byte for byte, and leaves nothing', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  const real = await post(api, `/v1/box/${juan.entry.addrKey}/deliver`, envelopeFor(juan, 'real'));
  const fake = await post(api, `/v1/box/${SINK_HEX}/deliver`, coverEnvelope(), { 'nightmail-stamp': 'A'.repeat(7900) });
  assert.deepEqual([fake.status, fake.body, fake.length], [real.status, real.body, real.length]);

  const box = newBox();
  const realBox = await paidPost(api, `/v1/boxes/${box.id.toString('hex')}`, recordOf(box));
  const fakeBox = await post(api, `/v1/boxes/${SINK_HEX}`, randomBytes(BOX_RECORD_BYTES), { 'nightmail-stamp-for': 'ab'.repeat(64) });
  assert.deepEqual([fakeBox.status, fakeBox.body, fakeBox.length], [realBox.status, realBox.body, realBox.length]);

  // Only the two real ones are anywhere; nothing was logged about the fake ones.
  assert.deepEqual([api.held.held(), api.boxStore.waiting()], [1, 1]);
  api.held.flush(T0 + 300);
  api.boxStore.publish(T0 + 300);
  assert.equal(count(api.db, 'message'), 1);
  assert.equal(count(api.db, 'private_box'), 1);
  assert.equal(api.boxStore.read(Buffer.alloc(32)).kind, 'absent');
  assert.deepEqual(api.logs.filter((line) => !line.startsWith('debug api: box stored') && !line.startsWith('debug api: envelope')), []);
});

test('sink: malformed fakes are refused like malformed writes, and a cap from everyone bounds it', async () => {
  const api = await apiWith([], { sinkLimit: 4 }); // the bad first bytes count: they are only seen once the body comes
  const notEnvelope = coverEnvelope();
  for (const version of [0x07, 0x01]) {
    notEnvelope[0] = version;
    assert.equal((await post(api, `/v1/box/${SINK_HEX}/deliver`, notEnvelope)).status, 400, `version ${version}`);
  }
  assert.equal((await post(api, `/v1/box/${SINK_HEX}/deliver`, randomBytes(1000))).status, 400, 'not an envelope length');
  assert.equal((await post(api, `/v1/boxes/${SINK_HEX}`, randomBytes(100))).status, 400);
  assert.equal((await post(api, `/v1/box/${SINK_HEX}/deliver`, coverEnvelope())).status, 200);
  assert.equal((await post(api, `/v1/boxes/${SINK_HEX}`, randomBytes(BOX_RECORD_BYTES))).status, 200);
  const over = await post(api, `/v1/box/${SINK_HEX}/deliver`, coverEnvelope());
  assert.deepEqual([over.status, JSON.parse(over.body)], [429, { error: 'rate_limited' }]);
  assert.ok(api.logs.some((line) => line.includes('sink-writes')), 'the operator\'s alarm');
});

test('without the sink (NIGHTMAIL_ROUNDS=off) its name is an unknown mailbox and a box with a bad signature, as before', async () => {
  const api = await apiWith([], { sink: false });
  assert.equal((await post(api, `/v1/box/${SINK_HEX}/deliver`, coverEnvelope())).status, 404);
  assert.equal((await post(api, `/v1/boxes/${SINK_HEX}`, randomBytes(BOX_RECORD_BYTES))).status, 400);
});

// ---------- How a round publishes ----------

test('held envelopes: published a few per turn, the order drawn before the first', async () => {
  const db = openDatabase(MEMORY);
  const inner = new MailboxStore(db);
  const held = new HeldMailboxes(db, inner);
  const juan = mailbox('juan.perez');
  for (const text of ['uno', 'dos', 'tres', 'cuatro', 'cinco']) held.deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan, text) }], T0);
  const flushing = held.flushInTurns(() => T0 + 300, { envelopes: 2 });
  assert.equal(held.held(), 3, 'the first turn only, before anything else can run');
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(held.held(), 1, 'the second turn, after other work had its turn');
  held.deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan, 'tarde') }], T0 + 301);
  assert.deepEqual(await flushing, { published: 5, dropped: 0 });
  assert.equal(held.held(), 1, 'what came meanwhile waits for the next round');
  assert.ok(held.list(juan.addrKey, 0, 10).messages.every((m) => m.receivedAt === T0 + 300));
  // By bytes too: one envelope over the bytes of a turn goes alone.
  held.deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan, 'seis') }], T0 + 302);
  const byBytes = held.flushInTurns(() => T0 + 600, { bytes: 1 });
  assert.equal(held.held(), 1);
  assert.deepEqual(await byBytes, { published: 2, dropped: 0 });
  db.close();
});

test('held envelopes: a round that goes over the edge of a minute stores each turn under its own minute', async () => {
  const db = openDatabase(MEMORY);
  const held = new HeldMailboxes(db, new MailboxStore(db));
  const juan = mailbox('juan.perez');
  for (const text of ['uno', 'dos', 'tres']) held.deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan, text) }], T0);
  let seconds = T0 + 359;
  const flushing = held.flushInTurns(() => seconds, { envelopes: 2 });
  seconds = T0 + 360;
  await flushing;
  assert.deepEqual(held.list(juan.addrKey, 0, 10).messages.map((m) => m.receivedAt), [T0 + 300, T0 + 300, T0 + 360]);
  db.close();
});

test('a server started with the rounds off publishes what was held when they were on', () => {
  const db = openDatabase(MEMORY);
  const juan = mailbox('juan.perez');
  const inner = new MailboxStore(db);
  new HeldMailboxes(db, inner).deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan, 'retenido') }], T0);
  const [waiting, gone] = [newBox(), newBox()];
  const heldBoxes = new BoxStore(db, { held: true });
  heldBoxes.write(waiting.id, recordOf(waiting), T0);
  heldBoxes.write(gone.id, recordOf(gone), T0);
  heldBoxes.tombstone(gone.id, tombstoneOf(gone));
  // Started again without rounds:
  const logs: string[] = [];
  const boxes = new BoxStore(db);
  publishLeft(db, inner, boxes, T0 + 60, capturingLogger(logs));
  assert.equal(inner.list(juan.addrKey, 0, 10).messages.length, 1);
  assert.equal(boxes.read(waiting.id).kind, 'record');
  assert.equal(boxes.read(gone.id).kind, 'gone');
  assert.deepEqual([count(db, 'held_envelope'), count(db, 'held_box'), count(db, 'held_gone')], [0, 0, 0]);
  assert.equal(boxes.count(), 2);
  assert.ok(logs.some((line) => line.includes('1 envelopes held from before published now')));
  assert.ok(logs.some((line) => line.includes('2 boxes held from before published now')));
  // Nothing held: nothing said. With the boxes off and boxes held, the operator is told.
  const quiet: string[] = [];
  publishLeft(db, inner, boxes, T0 + 120, capturingLogger(quiet));
  assert.deepEqual(quiet, []);
  const other = newBox();
  heldBoxes.write(other.id, recordOf(other), T0 + 130);
  const told: string[] = [];
  publishLeft(db, inner, undefined, T0 + 140, capturingLogger(told));
  assert.ok(told.some((line) => line.includes('nobody can read them')));
  db.close();
});

test('after each round the journal is folded and emptied: it keeps no order of what waited', async (t) => {
  const dir = await tempDir(t);
  const file = path.join(dir, 'mail.sqlite');
  const db = openDatabase(file);
  const held = new HeldMailboxes(db, new MailboxStore(db));
  const juan = mailbox('juan.perez');
  held.deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan, 'uno') }], T0);
  assert.ok(statSync(`${file}-wal`).size > 0);
  await held.flushInTurns(() => T0 + 300);
  foldJournal(db, silentLogger);
  assert.equal(statSync(`${file}-wal`).size, 0);
  db.close();
});

test('sink: answers as late as a real write of its kind took, stamped or not', async () => {
  const times = new WriteTimes();
  assert.equal(times.pick('box', false), 0, 'nothing noted: at once');
  for (let n = 0; n < 100; n++) times.note('deliver', false, n % 2 === 0 ? 40 : 60);
  times.note('deliver', true, 5);
  for (let n = 0; n < 20; n++) assert.ok([40, 60].includes(times.pick('deliver', false)));
  assert.equal(times.pick('deliver', true), 5);
  assert.equal(times.pick('box', false), 0, 'each kind its own');
  times.note('deliver', true, 1e9);
  assert.ok(times.pick('deliver', true) <= 1000, 'never more than a second');

  const db = openDatabase(MEMORY);
  const server = createApiServer({
    hosts: () => [HOST], directory: new AddressDirectory(new ResolutionIndex()), store: new MailboxStore(db), nonceStore: new MemoryNonceStore(T0 - 10_000),
    log: silentLogger, now: () => (T0 + 42) * 1000, pow: cheapPow('mail', { minLevel: 0, maxLevel: 0 }, silentLogger),
    sink: new Sink(silentLogger, {}, times),
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const api = { port: (server.address() as AddressInfo).port } as Api;
    const started = performance.now();
    const answer = await post(api, `/v1/box/${SINK_HEX}/deliver`, coverEnvelope());
    assert.equal(answer.status, 200);
    assert.ok(performance.now() - started >= 38, 'as late as a real one');
  } finally {
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    db.close();
  }
});

test('real writes note how long they took, for the sink: a stored box and a delivery', async () => {
  const juan = mailbox('juan.perez');
  const db = openDatabase(MEMORY);
  const index = new ResolutionIndex();
  index.addBlock(1, [juan.entry]);
  const times = new WriteTimes();
  const now = () => (T0 + 42) * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 0 }, silentLogger);
  const server = createApiServer({
    hosts: () => [HOST], directory: new AddressDirectory(index), store: new MailboxStore(db), nonceStore: new MemoryNonceStore(T0 - 10_000),
    log: silentLogger, now, pow, writeTimes: times,
    boxes: new Boxes({ store: new BoxStore(db), log: silentLogger, now, pow, times }),
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const api = { port: (server.address() as AddressInfo).port } as Api;
    const box = newBox();
    assert.equal((await post(api, `/v1/boxes/${box.id.toString('hex')}`, recordOf(box))).status, 200);
    assert.equal((await post(api, `/v1/box/${juan.entry.addrKey}/deliver`, envelopeFor(juan, 'hola'))).status, 200);
    // Noted: a pick is now one of them (a duration, maybe 0.0x ms), where before nothing was there to pick.
    const noted = (times as unknown as { kept: Map<string, number[]> }).kept;
    assert.deepEqual([...noted.keys()].sort(), ['box:false', 'deliver:false']);
  } finally {
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    db.close();
  }
});
