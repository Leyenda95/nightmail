import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { encodeAuthHeaders, type MailboxRequest, MemoryNonceStore, signRequest } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { type ApiLimits, createApiServer, DEFAULT_API_LIMITS, parseRoute } from '../src/api/mailbox-api.ts';
import { Bulletin, BULLETIN_HEADER_BYTES, bulletinTag, DEFAULT_BULLETIN, FROM_STEP_S, type BulletinOptions } from '../src/mailbox/bulletin.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { type Database, MEMORY, openDatabase } from '../src/storage/db.ts';
import { mailbox, sealTo, type TestAddress } from './mail-fixtures.ts';
import { capturingLogger } from './smtp-helpers.ts';

const HOST = 'mail.nightmail.test';
const T0 = 1_794_873_600; // seconds, a whole minute
const M0 = T0 / 60;

type Parsed = { id: string; now: number; from: number; tags: string[] };

function parse(body: Buffer): Parsed {
  assert.equal(body.subarray(0, 4).toString('latin1'), 'NMB1');
  const count = body.readUInt32BE(28);
  assert.equal(body.length, BULLETIN_HEADER_BYTES + count * 8);
  const tags = Array.from({ length: count }, (_, i) => body.subarray(32 + i * 8, 40 + i * 8).toString('hex'));
  return { id: body.subarray(4, 12).toString('hex'), now: Number(body.readBigUInt64BE(12)), from: Number(body.readBigUInt64BE(20)), tags };
}

const envelopeFor = (address: TestAddress) => sealTo(address, 'hello');
/** The tag the owner of `address` works out for `minute` from the key its listing gave it. */
const tagOf = (bulletin: Bulletin, address: TestAddress, minute: number) =>
  bulletinTag(Buffer.from(bulletin.keyOf(address.addrKey), 'hex'), minute).toString('hex');

function storeWith(db: Database, at: number, options?: BulletinOptions): { store: MailboxStore; bulletin: Bulletin } {
  let bulletin: Bulletin | undefined;
  const store = new MailboxStore(db, { onDelivered: (addrKey, receivedAt) => bulletin?.delivered(addrKey, receivedAt) });
  bulletin = new Bulletin(db, at, options);
  return { store, bulletin };
}

test('a delivery puts the mailbox\'s tag of that minute in the bulletin; only its key tells whose it is', () => {
  const { store, bulletin } = storeWith(openDatabase(MEMORY), T0);
  const [ana, bob] = [mailbox('ana'), mailbox('bob')];
  assert.deepEqual(parse(bulletin.serve(T0 * 1000, false)).tags, []);
  store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0 + 61);
  store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0 + 119); // same minute: the same tag
  const recent = parse(bulletin.serve((T0 + 120) * 1000, false));
  assert.deepEqual(recent.tags, [tagOf(bulletin, ana, M0 + 1)]);
  assert.equal(recent.id, bulletin.id);
  assert.equal(recent.now, T0 + 120);
  assert.equal(recent.from, T0 + 120 - DEFAULT_BULLETIN.recentS);
  // Another mailbox's key gives another tag, and so does another minute of the same mailbox.
  assert.notEqual(tagOf(bulletin, bob, M0 + 1), recent.tags[0]);
  assert.notEqual(tagOf(bulletin, ana, M0 + 2), recent.tags[0]);
  assert.match(bulletin.keyOf(ana.addrKey), /^[0-9a-f]{64}$/);
  assert.notEqual(bulletin.keyOf(ana.addrKey), bulletin.keyOf(bob.addrKey));
});

test('a delivery that does not get stored leaves no tag', () => {
  const { store, bulletin } = storeWith(openDatabase(MEMORY), T0);
  const ana = mailbox('ana');
  assert.throws(() => store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0, () => {
    throw new Error('refused');
  }));
  assert.deepEqual(parse(bulletin.serve(T0 * 1000, true)).tags, []);
});

test('tags go sorted by their bytes, not in arrival order; the short bulletin holds 2 hours, the full one 7 days', () => {
  const { store, bulletin } = storeWith(openDatabase(MEMORY), T0);
  const boxes = Array.from({ length: 12 }, (_, i) => mailbox(`box${i}`));
  boxes.forEach((box, i) => store.deliver([{ addrKey: box.addrKey, envelope: envelopeFor(box) }], T0 + i * 3600));
  const at = T0 + 11 * 3600 + 30;
  const full = parse(bulletin.serve(at * 1000, true));
  assert.equal(full.tags.length, 12);
  assert.deepEqual(full.tags, [...full.tags].sort());
  assert.equal(full.from, at - 30 - DEFAULT_BULLETIN.windowS);
  const recent = parse(bulletin.serve(at * 1000, false));
  // Hours 9 (exactly 2 h before the minute of `at`), 10 and 11.
  assert.deepEqual(recent.tags, [9, 10, 11].map((i) => tagOf(bulletin, boxes[i]!, M0 + i * 60)).sort());
  // A week later all of it is gone.
  assert.deepEqual(parse(bulletin.serve((at + DEFAULT_BULLETIN.windowS + 60) * 1000, true)).tags, []);
});

test('after a restart the secret, the keys and the tags of the stored mail are the same; a deleted mail\'s tag is gone', () => {
  const db = openDatabase(MEMORY);
  const first = storeWith(db, T0);
  const [ana, bob] = [mailbox('ana'), mailbox('bob')];
  first.store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0 + 5);
  first.store.deliver([{ addrKey: bob.addrKey, envelope: envelopeFor(bob) }], T0 + 65);
  const before = parse(first.bulletin.serve((T0 + 120) * 1000, true));
  first.store.delete(bob.addrKey, [first.store.list(bob.addrKey, 0, 10).messages[0]!.id]);
  const second = storeWith(db, T0 + 120);
  assert.equal(second.bulletin.id, first.bulletin.id);
  assert.equal(second.bulletin.keyOf(ana.addrKey), first.bulletin.keyOf(ana.addrKey));
  const after = parse(second.bulletin.serve((T0 + 120) * 1000, true));
  assert.equal(before.tags.length, 2);
  assert.deepEqual(after.tags, [tagOf(first.bulletin, ana, M0)]);
  // Another database has another secret.
  assert.notEqual(storeWith(openDatabase(MEMORY), T0).bulletin.id, first.bulletin.id);
});

test('past maxTags the oldest minutes go and `from` says so', () => {
  const { store, bulletin } = storeWith(openDatabase(MEMORY), T0, { maxTags: 2 });
  const ana = mailbox('ana');
  for (let i = 0; i < 4; i += 1) store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0 + i * 60);
  const full = parse(bulletin.serve((T0 + 240) * 1000, true));
  assert.deepEqual(full.tags, [tagOf(bulletin, ana, M0 + 2), tagOf(bulletin, ana, M0 + 3)].sort());
  assert.equal(full.from, T0 + 120);
});

test('a built bulletin is served again for a moment, but never without a delivery made since', () => {
  const { store, bulletin } = storeWith(openDatabase(MEMORY), T0, { cacheMs: 2000 });
  const ana = mailbox('ana');
  const first = bulletin.serve(T0 * 1000, false);
  assert.equal(bulletin.serve(T0 * 1000 + 1999, false), first);
  assert.notEqual(bulletin.serve(T0 * 1000 + 2000, false), first);
  const second = bulletin.serve(T0 * 1000 + 2100, false);
  store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0 + 2);
  const third = bulletin.serve(T0 * 1000 + 2200, false);
  assert.notEqual(third, second);
  assert.equal(parse(third).tags.length, 1);
});

test('only what is new: from a moment on, never further back than the short one nor ahead of this minute', () => {
  const { store, bulletin } = storeWith(openDatabase(MEMORY), T0);
  const ana = mailbox('ana');
  store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0 - 600);
  store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0 + 30);
  const at = (T0 + 50) * 1000;
  const recent = parse(bulletin.serve(at, false));
  assert.equal(recent.tags.length, 2);
  // From T0 - 300: only the later tag, and `from` says where it starts.
  const fresh = parse(bulletin.serve(at, false, T0 - FROM_STEP_S));
  assert.deepEqual(fresh, { ...recent, from: T0 - FROM_STEP_S, tags: [tagOf(bulletin, ana, M0)] });
  // Further back than the short one: the short one's span.
  assert.deepEqual(parse(bulletin.serve(at, false, T0 - 3 * 3600)), recent);
  // Ahead of the clock: from this moment's step, which holds the tag of this minute.
  assert.deepEqual(parse(bulletin.serve(at, false, T0 + 3600)), { ...recent, from: T0, tags: [tagOf(bulletin, ana, M0)] });
  // Those are not bulletins of their own: the same cached body as the short one, or as this step's, whatever `from`
  // (a value per request would make the server build and keep one per request).
  const short = bulletin.serve(at, false);
  for (const old of [0, FROM_STEP_S, T0 - 3 * 3600, T0 - DEFAULT_BULLETIN.recentS]) assert.equal(bulletin.serve(at, false, old), short, `from=${old}`);
  const step = bulletin.serve(at, false, T0);
  for (const ahead of [T0 + FROM_STEP_S, T0 + 3600, 999_999_999_900]) assert.equal(bulletin.serve(at, false, ahead), step, `from=${ahead}`);
  // Each is built once for everybody, and built again after a delivery.
  const once = bulletin.serve(at, false, T0 - FROM_STEP_S);
  assert.equal(bulletin.serve(at + 1000, false, T0 - FROM_STEP_S), once);
  store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0 + 51);
  assert.notEqual(bulletin.serve(at + 1500, false, T0 - FROM_STEP_S), once);
  // The full one ignores it.
  assert.equal(parse(bulletin.serve(at + 1500, true, T0)).from, T0 - DEFAULT_BULLETIN.windowS);
});

test('a bulletin of ~10,000 tags in 2 hours: the short one every 20 s against only what is new', () => {
  const { store, bulletin } = storeWith(openDatabase(MEMORY), T0);
  const boxes = Array.from({ length: 50 }, (_, i) => mailbox(`m${i}`));
  // 10,000 distinct (mailbox, minute) pairs over 2 hours: ~83 a minute.
  for (let minute = 0; minute < 120; minute += 1) {
    for (let i = 0; i < 84; i += 1) {
      const box = boxes[(minute * 7 + i) % boxes.length]!;
      store.deliver([{ addrKey: box.addrKey, envelope: envelopeFor(box) }], T0 + minute * 60 + (i % 60));
    }
  }
  const end = T0 + 120 * 60;
  const short = bulletin.serve(end * 1000, false).length;
  const stepped = Math.floor((end - 20) / 60 / 5) * 5 * 60;
  const fresh = bulletin.serve(end * 1000, false, stepped).length;
  assert.ok(fresh * 10 < short, `${fresh} against ${short}`);
});

test('options that make no sense are refused', () => {
  assert.throws(() => new Bulletin(openDatabase(MEMORY), T0, { windowS: 60, recentS: 120 }), RangeError);
  assert.throws(() => new Bulletin(openDatabase(MEMORY), T0, { maxTags: 0 }), RangeError);
});

// The API.

type Api = { port: number; store: MailboxStore; bulletin: Bulletin; clock: { ms: number }; logs: string[]; close(): Promise<void> };
type Answer = { status: number; headers: http.IncomingHttpHeaders; body: Buffer };
const open: Api[] = [];
afterEach(async () => {
  for (const api of open.splice(0)) await api.close();
});

async function apiWith(addresses: TestAddress[], options: { limits?: Partial<ApiLimits>; withBulletin?: boolean } = {}): Promise<Api> {
  const { store, bulletin } = storeWith(openDatabase(MEMORY), T0);
  const index = new ResolutionIndex();
  index.addBlock(1, addresses.map((a) => a.entry));
  const clock = { ms: T0 * 1000 + 500 };
  const logs: string[] = [];
  const server = createApiServer({
    hosts: () => [HOST], directory: new AddressDirectory(index), store, nonceStore: new MemoryNonceStore(T0 - 10_000),
    log: capturingLogger(logs), now: () => clock.ms, limits: { newAddressWaitMs: 0, ...options.limits },
    ...(options.withBulletin !== false && { bulletin }),
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const api: Api = {
    port: (server.address() as AddressInfo).port, store, bulletin, clock, logs,
    close: () => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }),
  };
  open.push(api);
  return api;
}

function call(api: Api, path: string, headers: Record<string, string> = {}, method = 'GET'): Promise<Answer> {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port: api.port, path, method, headers, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => resolve({ status: res.statusCode!, headers: res.headers, body: Buffer.concat(chunks) }));
    });
    req.on('error', reject);
    req.end();
  });
}

function signed(address: TestAddress, path: string): Record<string, string> {
  const request: MailboxRequest = {
    host: HOST, version: 1, method: 'GET', path, addrKey: address.addrKey, timestamp: T0, nonce: new Uint8Array(randomBytes(16)),
  };
  return encodeAuthHeaders({ timestamp: request.timestamp, nonce: request.nonce, signature: signRequest(address.authSecretKey, request) });
}

const listPath = (address: TestAddress) => `/v1/box/${address.entry.addrKey}/messages`;

test('parseRoute: the bulletin, written exactly like this', () => {
  assert.deepEqual(parseRoute('/v1/bulletin'), { kind: 'bulletin', full: false });
  assert.deepEqual(parseRoute('/v1/bulletin/full'), { kind: 'bulletin', full: true });
  assert.deepEqual(parseRoute(`/v1/bulletin?from=${T0}`), { kind: 'bulletin', full: false, from: T0 });
  assert.deepEqual(parseRoute('/v1/bulletin?from=0'), { kind: 'bulletin', full: false, from: 0 });
  for (const url of [
    '/v1/bulletin/', '/v1/bulletin?full', '/v1/bulletin/full/', '/v1/bulletin/FULL', '/v1/bulletin/full?x=1', '/v1/bulletins',
    `/v1/bulletin?from=${T0 + 60}`, `/v1/bulletin?from=0${T0}`, '/v1/bulletin?from=', `/v1/bulletin?from=${T0}&x=1`,
    `/v1/bulletin/full?from=${T0}`, '/v1/bulletin?from=-300', '/v1/bulletin?from=1e3',
  ]) {
    assert.equal(parseRoute(url), undefined, url);
  }
});

test('GET /v1/bulletin: unsigned, the same bytes for everybody, uncached; only GET', async () => {
  const ana = mailbox('ana');
  const api = await apiWith([ana]);
  api.store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0);
  const one = await call(api, '/v1/bulletin');
  const other = await call(api, '/v1/bulletin', { 'User-Agent': 'someone else' });
  assert.equal(one.status, 200);
  assert.equal(one.headers['content-type'], 'application/octet-stream');
  assert.equal(one.headers['cache-control'], 'no-store');
  assert.equal(one.headers.connection, 'close');
  assert.deepEqual(one.body, other.body);
  assert.deepEqual(parse(one.body), { id: api.bulletin.id, now: T0, from: T0 - DEFAULT_BULLETIN.recentS, tags: [tagOf(api.bulletin, ana, M0)] });
  const full = await call(api, '/v1/bulletin/full');
  assert.deepEqual(parse(full.body), { ...parse(one.body), from: T0 - DEFAULT_BULLETIN.windowS });
  assert.equal((await call(api, '/v1/bulletin', {}, 'POST')).status, 405);
  const fresh = await call(api, `/v1/bulletin?from=${T0 - FROM_STEP_S}`);
  assert.deepEqual(parse(fresh.body), { ...parse(one.body), from: T0 - FROM_STEP_S });
  assert.equal((await call(api, `/v1/bulletin?from=${T0 - 60}`)).status, 404, 'not a whole step');
  // Asking for it is not logged.
  assert.deepEqual(api.logs, []);
});

test('the owner\'s listing carries its tag key and the secret\'s id; with them it finds its tag in the bulletin', async () => {
  const [ana, bob] = [mailbox('ana'), mailbox('bob')];
  const api = await apiWith([ana, bob]);
  api.store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0);
  const listing = JSON.parse((await call(api, listPath(ana), signed(ana, listPath(ana)))).body.toString('utf8'));
  assert.equal(listing.messages.length, 1);
  assert.deepEqual(listing.bulletin, { id: api.bulletin.id, key: api.bulletin.keyOf(ana.addrKey) });
  const bulletin = parse((await call(api, '/v1/bulletin')).body);
  assert.equal(listing.bulletin.id, bulletin.id);
  assert.ok(bulletin.tags.includes(bulletinTag(Buffer.from(listing.bulletin.key, 'hex'), M0).toString('hex')));
  // Bob's key finds nothing; nobody gets a key without the mailbox's signature.
  const bobs = JSON.parse((await call(api, listPath(bob), signed(bob, listPath(bob)))).body.toString('utf8'));
  assert.ok(!bulletin.tags.includes(bulletinTag(Buffer.from(bobs.bulletin.key, 'hex'), M0).toString('hex')));
  const forged = await call(api, listPath(ana), signed(bob, listPath(ana)));
  assert.equal(forged.status, 401);
  assert.ok(!forged.body.toString('utf8').includes('key'));
});

test('a server without the bulletin: its routes are 404 and the listing is as before (what an older server answers)', async () => {
  const ana = mailbox('ana');
  const api = await apiWith([ana], { withBulletin: false });
  assert.equal((await call(api, '/v1/bulletin')).status, 404);
  assert.equal((await call(api, '/v1/bulletin/full')).status, 404);
  const listing = JSON.parse((await call(api, listPath(ana), signed(ana, listPath(ana)))).body.toString('utf8'));
  assert.deepEqual(listing, { messages: [], next: 0 });
});

test('bulletin downloads have a cap from everyone: past it 429 with Retry-After and one alarm; 6000 a minute by default', async () => {
  const api = await apiWith([], { limits: { bulletin: { limit: 2, windowMs: 60_000 } } });
  assert.equal((await call(api, '/v1/bulletin')).status, 200);
  assert.equal((await call(api, '/v1/bulletin/full')).status, 200);
  const refused = await call(api, '/v1/bulletin');
  assert.equal(refused.status, 429);
  assert.equal(refused.headers['retry-after'], '60');
  assert.equal((await call(api, '/v1/bulletin')).status, 429);
  assert.equal(api.logs.filter((line) => line.includes('api-bulletins')).length, 1);
  assert.equal((await call(api, '/v1/time')).status, 200);
  api.clock.ms += 60_000;
  assert.equal((await call(api, '/v1/bulletin')).status, 200);
  assert.deepEqual(DEFAULT_API_LIMITS.bulletin, { limit: 6000, windowMs: 60_000, paid: 3000 });
});

test('a clock ahead and put right: the tags of before and of after are there, `from` is not in the future, and `message` is read again once', () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.lopez');
  for (const started of ['right', 'ahead'] as const) {
    const db = openDatabase(MEMORY);
    const BAD = 100 * 86_400;
    if (started === 'ahead') storeWith(db, T0).store.deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan) }], T0 + 60);
    const { store, bulletin } = storeWith(db, started === 'ahead' ? T0 + BAD : T0, { cacheMs: 0 } as BulletinOptions);
    if (started === 'right') store.deliver([{ addrKey: juan.addrKey, envelope: envelopeFor(juan) }], T0 + 60);
    bulletin.serve((T0 + 90 + BAD) * 1000, false);
    store.deliver([{ addrKey: ana.addrKey, envelope: envelopeFor(ana) }], T0 + 120);
    let read = 0;
    const load = (bulletin as unknown as { load: (now: number) => void }).load.bind(bulletin);
    (bulletin as unknown as { load: (now: number) => void }).load = (now) => { read += 1; load(now); };
    for (const full of [false, true, false]) {
      const { from, now, tags } = parse(bulletin.serve((T0 + 130) * 1000, full));
      assert.ok(from <= now, `${started}: from ${from - now} s ahead`);
      assert.deepEqual([...tags].sort(), [tagOf(bulletin, juan, M0 + 1), tagOf(bulletin, ana, M0 + 2)].sort(), started);
    }
    assert.equal(read, 1);
    db.close();
  }
});
