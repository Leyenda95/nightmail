// Parcels of long mail (NIGHTMAIL_PARCELS=on): the store and the routes.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { EventEmitter } from 'node:events';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import path from 'node:path';
import { MemoryNonceStore } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { createApiServer } from '../src/api/mailbox-api.ts';
import { levelForFill } from '../src/api/admission.ts';
import { DEFAULT_PARCEL_LIMITS, Parcels, parseParcelRoute } from '../src/api/parcels.ts';
import { json, send, sendDeadlineMs } from '../src/api/reply.ts';
import { DEFAULT_PARCEL_RETENTION_S, MAX_PIECE_BYTES, ParcelStore, PIECE_SIZES, pieceName } from '../src/boxes/parcels.ts';
import { BoxStore, DEFAULT_BOX_RETENTION_S } from '../src/boxes/store.ts';
import { silentLogger } from '../src/log.ts';
import { parcelFile } from '../src/mail-server.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';
import { CHEAP_EFFORTS, cheapPow, powHeader } from './pow-helpers.ts';
import { tempDir } from './temp-dir.ts';

const T0 = 1_794_873_600;
const DAY = 86_400;
const SMALL = PIECE_SIZES[0]!;

/** A piece of `bytes` bytes with the secret that erases it and the name it goes under. */
function piece(bytes = SMALL): { secret: Buffer; name: Buffer; body: Buffer } {
  const secret = randomBytes(32);
  return { secret, name: pieceName(secret), body: randomBytes(bytes) };
}

test('store: a piece is written once, read by its name and erased only by the secret its name was made from', () => {
  const db = openDatabase(MEMORY);
  const store = new ParcelStore(db);
  const one = piece();
  assert.deepEqual(store.read(one.name), { kind: 'absent' });
  assert.equal(store.write(one.name, one.body, T0), 'stored');
  assert.equal(store.write(one.name, randomBytes(SMALL), T0), 'exists');
  const read = store.read(one.name);
  assert.ok(read.kind === 'piece' && Buffer.from(read.piece).equals(one.body));
  assert.equal(store.bytes(), SMALL);
  // Reading deletes nothing; neither does another piece's secret, nor one of another length.
  assert.equal(store.erase(one.name, piece().secret), 'refused');
  assert.equal(store.erase(one.name, one.secret.subarray(1)), 'refused');
  assert.equal(store.read(one.name).kind, 'piece');
  assert.equal(store.erase(one.name, one.secret), 'gone');
  assert.equal(store.erase(one.name, one.secret), 'gone', 'a repeat is harmless');
  assert.deepEqual(store.read(one.name), { kind: 'gone', secret: new Uint8Array(one.secret) }, 'with the secret that erased it');
  assert.equal(store.bytes(), 0);
  assert.equal(store.write(one.name, one.body, T0), 'exists', 'never again under that name');
  const never = piece();
  assert.equal(store.erase(never.name, never.secret), 'absent');
  db.close();
});

test('store: every size of piece and no other; nothing of when it came but the hour, nor in which order', () => {
  const db = openDatabase(MEMORY);
  const store = new ParcelStore(db);
  for (const bytes of PIECE_SIZES) assert.equal(store.write(piece().name, randomBytes(bytes), T0 + 1234), 'stored');
  for (const bytes of [0, 1, SMALL - 1, SMALL + 1, MAX_PIECE_BYTES * 2]) {
    assert.throws(() => store.write(piece().name, Buffer.alloc(bytes), T0), RangeError, String(bytes));
  }
  assert.equal(store.bytes(), PIECE_SIZES.reduce((sum, bytes) => sum + bytes, 0));
  const columns = (db.prepare('PRAGMA table_info(parcel_piece)').all() as { name: string }[]).map((column) => column.name);
  assert.deepEqual(columns, ['at', 'name', 'stored_hour', 'bytes', 'piece', 'secret']);
  const rows = db.prepare('SELECT stored_hour FROM parcel_piece').all() as { stored_hour: number }[];
  assert.ok(rows.every((row) => row.stored_hour === Math.floor((T0 + 1234) / 3600)));
  // The key is drawn at random: read in key order, the rows are not in the order they came in.
  const manyDb = openDatabase(MEMORY);
  const many = new ParcelStore(manyDb);
  const names = Array.from({ length: 64 }, () => piece().name.toString('hex'));
  for (const name of names) many.write(Buffer.from(name, 'hex'), randomBytes(SMALL), T0);
  const kept = (manyDb.prepare('SELECT name FROM parcel_piece ORDER BY at').all() as { name: Uint8Array }[]).map((row) => Buffer.from(row.name).toString('hex'));
  assert.deepEqual([...kept].sort(), [...names].sort());
  assert.notDeepEqual(kept, names);
  manyDb.close();
  db.close();
});

test('store: a bound on the bytes held, freed by an erasure; a piece lasts a day more than a box and then goes', () => {
  const db = openDatabase(MEMORY);
  assert.throws(() => new ParcelStore(db, { maxBytes: MAX_PIECE_BYTES - 1 }), RangeError);
  assert.throws(() => new ParcelStore(db, { retentionS: 60 }), RangeError);
  assert.equal(DEFAULT_PARCEL_RETENTION_S, DEFAULT_BOX_RETENTION_S + DAY);
  const store = new ParcelStore(db, { maxBytes: MAX_PIECE_BYTES + SMALL, maxGapS: Number.MAX_SAFE_INTEGER }); // the test jumps days at once
  const [large, small, more] = [piece(MAX_PIECE_BYTES), piece(), piece()];
  assert.equal(store.write(large.name, large.body, T0), 'stored');
  assert.equal(store.write(small.name, small.body, T0 + 3 * DAY), 'stored');
  assert.equal(store.fill(), 1);
  assert.equal(store.write(more.name, more.body, T0), 'full');
  assert.equal(store.erase(small.name, small.secret), 'gone');
  assert.equal(store.write(more.name, more.body, T0 + 3 * DAY), 'stored');
  // 68 days from its hour, whatever was done with it; one at a time, so that nobody waits.
  assert.equal(store.prune(T0 + DEFAULT_PARCEL_RETENTION_S), 0);
  assert.equal(store.prune(T0 + DEFAULT_PARCEL_RETENTION_S + 3600, 1), 1);
  assert.deepEqual(store.read(large.name), { kind: 'absent' });
  assert.equal(store.read(more.name).kind, 'piece');
  assert.equal(store.prune(T0 + 3 * DAY + DEFAULT_PARCEL_RETENTION_S + 3600, 1), 1);
  assert.equal(store.prune(T0 + 3 * DAY + DEFAULT_PARCEL_RETENTION_S + 3600, 1), 1);
  assert.equal(store.prune(T0 + 3 * DAY + DEFAULT_PARCEL_RETENTION_S + 3600, 1), 0);
  assert.equal(store.bytes(), 0);
  // The name of an erased piece can be written again only once its row has expired.
  assert.equal(store.write(small.name, small.body, T0 + 100 * DAY), 'stored');
  db.close();
});

test('the work a piece costs grows as the store fills', () => {
  assert.deepEqual([0, 0.49, 0.5, 0.74, 0.75, 0.89, 0.9, 1].map(levelForFill), [1, 1, 2, 2, 3, 3, 4, 4]);
});

type Answer = { status: number; body: Buffer };

function ask(server: http.Server, method: string, target: string, body?: Buffer, headers: Record<string, string> = {}): Promise<Answer> {
  return new Promise((resolve, reject) => {
    const framing = body && { 'content-type': 'application/octet-stream', 'content-length': String(body.length) };
    const req = http.request(
      { host: '127.0.0.1', port: (server.address() as AddressInfo).port, path: target, method, agent: false, headers: { ...framing, ...headers } },
      (res) => {
        const parts: Buffer[] = [];
        res.on('data', (part) => parts.push(part));
        res.on('end', () => resolve({ status: res.statusCode!, body: Buffer.concat(parts) }));
      },
    );
    req.on('error', reject);
    req.end(body);
  });
}

function apiWith(parcels?: Parcels, now: () => number = () => T0 * 1000): http.Server {
  const db = openDatabase(MEMORY);
  return createApiServer({
    hosts: () => ['mail.nightmail.test'], directory: new AddressDirectory(new ResolutionIndex()), store: new MailboxStore(db),
    nonceStore: new MemoryNonceStore(T0 - 10_000), log: silentLogger, now, pow: cheapPow('mail', { minLevel: 0, maxLevel: 0 }, silentLogger),
    ...(parcels && { parcels }),
  });
}

const listening = async (...servers: http.Server[]) => {
  for (const server of servers) await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
};
const closed = (...servers: http.Server[]) => Promise.all(servers.map((server) => new Promise((resolve) => server.close(resolve))));
const at = (name: Buffer, what = '') => `/v1/parcels/${name.toString('hex')}${what}`;

test('routes: a piece goes up, comes down to whoever knows its name and is erased by whoever holds its secret', async () => {
  const hex = 'ab'.repeat(32);
  assert.deepEqual(parseParcelRoute('/v1/parcels/pow'), { kind: 'pow' });
  assert.deepEqual(parseParcelRoute(`/v1/parcels/${hex}`), { kind: 'piece', name: hex });
  assert.deepEqual(parseParcelRoute(`/v1/parcels/${hex}/erase`), { kind: 'erase', name: hex });
  for (const bad of ['/v1/parcels', `/v1/parcels/${hex}/x`, `/v1/parcels/${hex.slice(2)}`, `/v1/parcels/${hex.toUpperCase()}`]) {
    assert.equal(parseParcelRoute(bad), undefined, bad);
  }
  const now = () => T0 * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 0 }, silentLogger);
  const store = new ParcelStore(openDatabase(MEMORY), { maxBytes: MAX_PIECE_BYTES + 2 * SMALL });
  const on = apiWith(new Parcels({ store, log: silentLogger, now, pow }));
  const off = apiWith();
  await listening(on, off);
  try {
    const [one, large, more] = [piece(), piece(MAX_PIECE_BYTES), piece(2 * SMALL)];
    // A server without the store: every path is the 404 of an unknown one. That is how an app learns it.
    for (const [method, target] of [['GET', '/v1/parcels/pow'], ['GET', at(one.name)], ['POST', at(one.name)], ['POST', at(one.name, '/erase')]] as const) {
      assert.equal((await ask(off, method, target, method === 'POST' ? one.secret : undefined)).status, 404, `${method} ${target}`);
    }
    assert.deepEqual(JSON.parse((await ask(on, 'GET', '/v1/parcels/pow')).body.toString()), { pow: null });
    assert.equal((await ask(on, 'GET', at(one.name))).status, 404, 'a ticket whose pieces are not there yet');
    assert.deepEqual(JSON.parse((await ask(on, 'POST', at(one.name), one.body)).body.toString()), { status: 'stored' });
    assert.equal((await ask(on, 'POST', at(large.name), large.body)).status, 200);
    const again = await ask(on, 'POST', at(one.name), randomBytes(SMALL));
    assert.deepEqual([again.status, JSON.parse(again.body.toString())], [409, { error: 'piece_exists' }]);
    const full = await ask(on, 'POST', at(more.name), more.body);
    assert.deepEqual([full.status, JSON.parse(full.body.toString())], [507, { error: 'parcels_full' }]);
    // Any other length, or a body that is not octets, is refused before anything is stored.
    // (Answered from the headers alone: a client still sending a long body may see the connection cut instead.)
    const early = (answer: Promise<Answer>) => answer.then(({ status }) => status, () => 400);
    for (const bytes of [1, SMALL - 1, SMALL + 1]) {
      const odd = piece();
      assert.equal(await early(ask(on, 'POST', at(odd.name), randomBytes(bytes))), 400, String(bytes));
      assert.deepEqual(store.read(odd.name), { kind: 'absent' });
    }
    assert.equal(await early(ask(on, 'POST', at(piece().name), one.body, { 'content-type': 'text/plain' })), 400);
    const down = await ask(on, 'GET', at(large.name));
    assert.ok(down.status === 200 && down.body.equals(large.body));
    assert.equal((await ask(on, 'DELETE', at(one.name))).status, 405);
    assert.equal((await ask(on, 'GET', at(one.name, '/erase'))).status, 405);
    // Erasing: not with another's secret, not a piece that is not there; then gone for every reader, and for good.
    assert.equal((await ask(on, 'POST', at(one.name, '/erase'), large.secret)).status, 403);
    assert.equal((await ask(on, 'POST', at(more.name, '/erase'), more.secret)).status, 404);
    assert.equal((await ask(on, 'POST', at(one.name, '/erase'), one.secret.subarray(1))).status, 400);
    assert.deepEqual(JSON.parse((await ask(on, 'POST', at(one.name, '/erase'), one.secret)).body.toString()), { status: 'gone' });
    assert.equal((await ask(on, 'POST', at(one.name, '/erase'), one.secret)).status, 200);
    // Gone with its proof: the secret its name is made from.
    const gone = await ask(on, 'GET', at(one.name));
    assert.equal(gone.status, 410);
    assert.ok(gone.body.equals(one.secret));
    assert.equal((await ask(on, 'POST', at(one.name), one.body)).status, 409);
    assert.equal((await ask(on, 'POST', at(more.name), more.body)).status, 200, 'the erasure made room');
  } finally {
    await closed(on, off);
  }
});

test('routes: a piece always costs its proof of work, more as the store fills, and the bytes written have a cap', async () => {
  const now = () => T0 * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 4 }, silentLogger);
  const store = new ParcelStore(openDatabase(MEMORY), { maxBytes: 2 * MAX_PIECE_BYTES });
  // The cap: five of the smallest pieces an hour.
  const parcels = new Parcels({ store, log: silentLogger, now, pow, limits: { writes: { limit: 5, windowMs: 3_600_000 } } });
  const api = apiWith(parcels, now);
  await listening(api);
  try {
    const challenge = async () => JSON.parse((await ask(api, 'GET', '/v1/parcels/pow')).body.toString()).pow;
    const one = piece();
    const first = await challenge();
    assert.equal(first.effort, 1, 'level 1 with nobody there');
    const bare = await ask(api, 'POST', at(one.name), one.body);
    assert.equal(bare.status, 428);
    assert.equal(JSON.parse(bare.body.toString()).error, 'pow_required');
    assert.deepEqual(store.read(one.name), { kind: 'absent' });
    const paid = { 'nightmail-pow': powHeader(first) };
    assert.equal((await ask(api, 'POST', at(one.name), one.body, paid)).status, 200);
    // Written before: said at once, before any work is asked or spent. And a proof pays for one piece.
    assert.equal((await ask(api, 'POST', at(one.name), one.body)).status, 409);
    assert.equal((await ask(api, 'POST', at(piece().name), one.body, paid)).status, 428);
    // A piece of 128 KiB counts four against the cap, and with the one before fills it.
    const four = piece(4 * SMALL);
    assert.equal((await ask(api, 'POST', at(four.name), four.body, { 'nightmail-pow': powHeader(await challenge()) })).status, 200);
    const over = await ask(api, 'POST', at(piece().name), one.body, { 'nightmail-pow': powHeader(await challenge()) });
    assert.deepEqual([over.status, JSON.parse(over.body.toString()).error], [429, 'rate_limited']);
    // Past half full the work doubles its level.
    store.write(piece().name, randomBytes(MAX_PIECE_BYTES), T0);
    assert.ok(store.fill() >= 0.5 && (await challenge()).effort >= 2);
  } finally {
    await closed(api);
  }
});

test('routes: only so many bodies are received at once, and a body that never ends is cut', async () => {
  const now = () => T0 * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 0 }, silentLogger);
  const store = new ParcelStore(openDatabase(MEMORY));
  const api = apiWith(new Parcels({ store, log: silentLogger, now, pow, limits: { uploadsAtOnce: 1, bodyTimeoutMs: 300 } }), now);
  await listening(api);
  try {
    const { port } = api.address() as AddressInfo;
    const slow = piece();
    // One body begun and left half way holds the only place.
    const hanging = http.request({ host: '127.0.0.1', port, path: at(slow.name), method: 'POST', agent: false, headers: { 'content-type': 'application/octet-stream', 'content-length': String(SMALL) } });
    hanging.on('error', () => {});
    hanging.write(slow.body.subarray(0, 100));
    await new Promise((resolve) => setTimeout(resolve, 50));
    const other = piece();
    const refused = await ask(api, 'POST', at(other.name), other.body).catch(() => ({ status: 429, body: Buffer.alloc(0) }));
    assert.equal(refused.status, 429);
    await new Promise((resolve) => setTimeout(resolve, 400));
    hanging.destroy();
    assert.deepEqual(store.read(slow.name), { kind: 'absent' }, 'nothing of a piece cut half way');
    assert.equal((await ask(api, 'POST', at(other.name), other.body)).status, 200, 'and its place is free again');
  } finally {
    api.closeAllConnections();
    await closed(api);
  }
});

test('routes: a place to receive a body costs its proof of work, looked at before the body, and one proof holds one place', async () => {
  const now = () => T0 * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 4 }, silentLogger);
  const store = new ParcelStore(openDatabase(MEMORY));
  const api = apiWith(new Parcels({ store, log: silentLogger, now, pow, limits: { uploadsAtOnce: 1, bodyTimeoutMs: 1500 } }), now);
  await listening(api);
  try {
    const { port } = api.address() as AddressInfo;
    const challenge = async () => JSON.parse((await ask(api, 'GET', '/v1/parcels/pow')).body.toString()).pow;
    /** A POST that sends 100 bytes of its body and waits: the status if one comes before `waitMs`, else null. */
    const hang = (name: Buffer, headers: Record<string, string> = {}, waitMs = 150) => {
      const req = http.request({ host: '127.0.0.1', port, path: at(name), method: 'POST', agent: false, headers: { 'content-type': 'application/octet-stream', 'content-length': String(SMALL), ...headers } });
      const status = new Promise<number | null>((resolve) => {
        req.on('response', (res) => {
          res.resume();
          resolve(res.statusCode!);
        });
        req.on('error', () => resolve(null));
        setTimeout(() => resolve(null), waitMs);
      });
      req.write(randomBytes(100));
      return { req, status };
    };
    // Without a proof: 428 at once, from the headers, and no place taken.
    const unpaid = hang(piece().name);
    assert.equal(await unpaid.status, 428);
    unpaid.req.destroy();
    // A good proof takes the only place while its body comes...
    const header = powHeader(await challenge());
    const slow = hang(piece().name, { 'nightmail-pow': header });
    assert.equal(await slow.status, null, 'still receiving');
    // ...the same proof again is spent already: 428, not a second place.
    const twice = hang(piece().name, { 'nightmail-pow': header });
    assert.equal(await twice.status, 428);
    twice.req.destroy();
    // Another good proof finds the place taken: 429 busy, and its proof is given back for the next try.
    const other = piece();
    const next = { 'nightmail-pow': powHeader(await challenge()) };
    const busy = await ask(api, 'POST', at(other.name), other.body, next).catch(() => ({ status: 429, body: Buffer.alloc(0) }));
    assert.equal(busy.status, 429);
    // The slow body is cut at its deadline (long enough for the proof solved meanwhile): the place is free again, and
    // the proof it spent is not given back.
    await new Promise((resolve) => setTimeout(resolve, 1600));
    slow.req.destroy();
    assert.equal((await ask(api, 'POST', at(other.name), other.body, next)).status, 200, 'the proof refused as busy pays now');
    assert.equal((await ask(api, 'POST', at(piece().name), other.body, { 'nightmail-pow': header })).status, 428, 'a proof whose body was cut is spent');
  } finally {
    api.closeAllConnections();
    await closed(api);
  }
});

test('on disk: the pieces are in a file of their own, outlive a restart, and writing or erasing 25 MiB holds nobody long', (t) => {
  const dir = tempDir(t);
  const main = path.join(dir, 'server', 'registry.sqlite');
  assert.equal(parcelFile(main), path.join(dir, 'server', 'registry.parcels.sqlite'));
  assert.equal(parcelFile(MEMORY), MEMORY);
  let db = openDatabase(parcelFile(main));
  let store = new ParcelStore(db);
  // A mail of 25 MiB: thirteen pieces of 2 MiB.
  const pieces = Array.from({ length: 13 }, () => piece(MAX_PIECE_BYTES));
  const took = (work: () => void): number => {
    const from = performance.now();
    work();
    return performance.now() - from;
  };
  const writes = pieces.map((p) => took(() => assert.equal(store.write(p.name, p.body, T0), 'stored')));
  db.close();
  db = openDatabase(parcelFile(main));
  store = new ParcelStore(db);
  assert.equal(store.bytes(), 13 * MAX_PIECE_BYTES);
  const reads = pieces.map((p) => took(() => assert.ok(Buffer.from((store.read(p.name) as { piece: Uint8Array }).piece).equals(p.body))));
  const erases = pieces.map((p) => took(() => assert.equal(store.erase(p.name, p.secret), 'gone')));
  assert.equal(store.bytes(), 0);
  db.close();
  const worst = (times: number[]) => Math.max(...times);
  t.diagnostic(`longest stop for one piece: write ${worst(writes).toFixed(1)} ms, read ${worst(reads).toFixed(1)} ms, erase ${worst(erases).toFixed(1)} ms`);
  // Each is one request: the server is held for that long at most, never for the whole mail.
  assert.ok(worst(writes) < 500 && worst(erases) < 500, 'a piece holds the server for a moment only');
});

test('reads: pieces over 256 KiB are sent so many at once, each held in memory until sent', () => {
  const now = () => T0 * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 0 }, silentLogger);
  const store = new ParcelStore(openDatabase(MEMORY));
  const parcels = new Parcels({ store, log: silentLogger, now, pow, limits: { largeReadBytesAtOnce: MAX_PIECE_BYTES } });
  const [large, other, small] = [piece(MAX_PIECE_BYTES), piece(524_288), piece()];
  for (const p of [large, other, small]) assert.equal(store.write(p.name, p.body, T0), 'stored');
  const get = (p: { name: Buffer }) => parcels.handle({ method: 'GET', headers: {} } as http.IncomingMessage, { kind: 'piece', name: p.name.toString('hex') }, now()) as { status: number; release?: () => void };
  const first = get(large);
  assert.equal(first.status, 200);
  assert.equal(get(other).status, 429, 'the place is taken');
  const quick = get(small);
  assert.deepEqual([quick.status, quick.release], [200, undefined], 'a small piece takes no place');
  first.release!();
  assert.equal(get(other).status, 200);
});

test('reads: past half of what can be sent at once each read pays its work; below it none does', () => {
  const now = () => T0 * 1000;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 4 }, silentLogger);
  const store = new ParcelStore(openDatabase(MEMORY));
  const parcels = new Parcels({ store, log: silentLogger, now, pow, limits: { largeReadBytesAtOnce: 4 * MAX_PIECE_BYTES } });
  const large = piece(MAX_PIECE_BYTES);
  assert.equal(store.write(large.name, large.body, T0), 'stored');
  const get = (headers: Record<string, string> = {}) =>
    parcels.handle({ method: 'GET', headers } as unknown as http.IncomingMessage, { kind: 'piece', name: large.name.toString('hex') }, now()) as { status: number; body: Uint8Array; release?: () => void };
  const paid = () => {
    const asked = get();
    assert.equal(asked.status, 428);
    const { pow: challenge } = JSON.parse(Buffer.from(asked.body).toString()) as { pow: { v: 1; seed: string; effort: number; ttlS: number } };
    assert.equal(challenge.effort, CHEAP_EFFORTS[2], 'one level for all');
    return get({ 'nightmail-pow': powHeader(challenge) });
  };
  const held = [get(), get()];
  assert.deepEqual(held.map((reply) => reply.status), [200, 200], 'the first half is free');
  held.push(paid(), paid());
  assert.deepEqual(held.map((reply) => reply.status), [200, 200, 200, 200]);
  assert.equal(paid().status, 429, 'and then there is no room');
  for (const reply of held.slice(1)) reply.release!();
  assert.equal(get().status, 200, 'free again');
  // By default the free half is what was sent at once in all before: 32 pieces of the largest.
  assert.equal(DEFAULT_PARCEL_LIMITS.largeReadBytesAtOnce / 2, 32 * MAX_PIECE_BYTES);
});

test('answers: the time to send one goes with its size, and lets a slow connection end', (t) => {
  const most = 120_000;
  assert.equal(sendDeadlineMs(0, most), 30_000);
  assert.equal(sendDeadlineMs(262_144, most), 55_600);
  assert.equal(sendDeadlineMs(MAX_PIECE_BYTES, most), most, 'the largest piece keeps the time it had');
  assert.equal(sendDeadlineMs(MAX_PIECE_BYTES, 400), 400, 'never over the route\'s own');
  for (const bytes of [...PIECE_SIZES, 83_000]) assert.ok((bytes / 20_000) * 1000 < sendDeadlineMs(bytes, most), `${bytes} bytes at 20 KB/s`);
  // And it is the one a client that does not read is cut at.
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const cut = { destroyed: false, released: 0 };
  const res = Object.assign(new EventEmitter(), { req: { complete: true }, writeHead: () => {}, end: () => {}, destroy: () => { cut.destroyed = true; } });
  send(res as unknown as http.ServerResponse, { ...json(200, {}), release: () => { cut.released += 1; } }, most);
  t.mock.timers.tick(29_000);
  assert.deepEqual(cut, { destroyed: false, released: 0 });
  t.mock.timers.tick(2_000);
  assert.deepEqual(cut, { destroyed: true, released: 1 });
});

test('store: a clock that jumps ahead, or a server stopped, does not expire the pieces before their box', () => {
  const [boxDb, db] = [openDatabase(MEMORY), openDatabase(MEMORY)];
  const boxes = new BoxStore(boxDb);
  let store = new ParcelStore(db);
  const [box, one] = [randomBytes(32), piece()];
  boxes.write(box, Buffer.alloc(4158), T0);
  store.write(one.name, one.body, T0);
  const both = (at: number) => {
    boxes.tick(at);
    store.tick(at);
    boxes.prune(at);
    store.prune(at);
    return [boxes.read(box).kind, store.read(one.name).kind];
  };
  both(T0 + 30);
  // 100 days ahead for a round, and put right.
  assert.deepEqual(both(T0 + 60 + 100 * DAY), ['record', 'piece']);
  assert.deepEqual(both(T0 + 90), ['record', 'piece']);
  // Stopped for 30 days, and started again on the same file.
  store = new ParcelStore(db);
  let at = T0 + 90 + 30 * DAY;
  // From there on to the end, tick by tick: the piece is there as long as its box is, and it does end.
  let kinds = both(at);
  let days = 0;
  while (kinds[0] === 'record') {
    assert.equal(kinds[1], 'piece', `day ${days}`);
    at += 1700;
    days = Math.floor((at - T0) / DAY);
    kinds = both(at);
  }
  assert.ok(days > 67);
  for (let n = 0; n < 60 && kinds[1] === 'piece'; n++) kinds = both((at += 1700));
  assert.equal(kinds[1], 'absent', 'a day or so after');
  assert.equal((db.prepare('SELECT count(*) AS n FROM parcel_shift').get() as { n: number }).n, 0);
  boxDb.close();
  db.close();
});

test('the server ticks the clock of the pieces with nobody asking: at start and every ten minutes', async (t) => {
  t.mock.timers.enable({ apis: ['setInterval'] });
  const db = openDatabase(MEMORY);
  const clock = { ms: T0 * 1000 };
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 0 }, silentLogger);
  const parcels = new Parcels({ store: new ParcelStore(db), log: silentLogger, now: () => clock.ms, pow });
  const ticked = async () => {
    await new Promise((resolve) => setImmediate(resolve));
    return (db.prepare('SELECT swept FROM parcel_clock').get() as { swept: number }).swept;
  };
  const stop = parcels.startPruning();
  assert.equal(await ticked(), T0);
  clock.ms += 600_000;
  t.mock.timers.tick(600_000);
  assert.equal(await ticked(), T0 + 600);
  // Also when the clock is set back.
  clock.ms = (T0 - 5 * DAY) * 1000;
  t.mock.timers.tick(600_000);
  assert.equal(await ticked(), T0 - 5 * DAY);
  stop();
  db.close();
});
