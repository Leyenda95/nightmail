// News of the private boxes (boxes/news.ts), and the round told in /v1/time.
import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { generateKeyPairSync, type KeyObject, randomBytes, sign } from 'node:crypto';
import path from 'node:path';
import type { AddressInfo } from 'node:net';
import { MemoryNonceStore } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { type ApiDeps, createApiServer } from '../src/api/mailbox-api.ts';
import { Boxes, parseBoxRoute } from '../src/api/boxes.ts';
import { SINK_HEX, Sink } from '../src/api/sink.ts';
import { BOX_RECORD_BYTES, collectTagFor } from '../src/boxes/format.ts';
import { BoxNews, type BoxNewsOptions, boxNewsTag, NEWS_HEADER_BYTES, NEWS_TAG_BYTES, padForRound } from '../src/boxes/news.ts';
import { BoxStore, DEFAULT_BOX_RETENTION_S } from '../src/boxes/store.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { type Database, MEMORY, openDatabase } from '../src/storage/db.ts';
import { silentLogger } from '../src/log.ts';
import { cheapPow } from './pow-helpers.ts';
import { tempDir } from './temp-dir.ts';

const HOST = 'mail.nightmail.test';
const T0 = 1_794_873_600; // seconds: a whole day, hour and round
const DAY = T0 / 86_400;
const HOUR_S = 3600;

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

type Tranche = { now: number; from: number; until: number; tags: string[] };

function parse(body: Buffer | undefined): Tranche {
  assert.ok(body);
  assert.equal(body.subarray(0, 4).toString('latin1'), 'NMC1');
  const count = body.readUInt32BE(28);
  assert.equal(body.length, NEWS_HEADER_BYTES + count * NEWS_TAG_BYTES);
  const tags = Array.from({ length: count }, (_, i) => body.subarray(NEWS_HEADER_BYTES + i * NEWS_TAG_BYTES, NEWS_HEADER_BYTES + (i + 1) * NEWS_TAG_BYTES).toString('hex'));
  assert.deepEqual(tags, [...tags].sort(), 'sorted by their bytes');
  return { now: Number(body.readBigUInt64BE(4)), from: Number(body.readBigUInt64BE(12)), until: Number(body.readBigUInt64BE(20)), tags };
}

const tagOf = (box: TestBox) => boxNewsTag(box.id).toString('hex');
const has = (tranche: Tranche, box: TestBox) => tranche.tags.includes(tagOf(box));

/** A store with rounds and its news; without padding unless asked, so that the tests can count. */
function open(db: Database, nowSeconds: number, options: BoxNewsOptions = {}, maxBoxes = 1000) {
  const store = new BoxStore(db, { held: true, maxBoxes });
  const news = new BoxNews(db, store, nowSeconds, { padTo: 0, cacheMs: 0, ...options });
  return { store, news };
}

/** Writes boxes and publishes them in a round at `at`. */
function publishAt(at: number, store: BoxStore, news: BoxNews, howMany: number): TestBox[] {
  const boxes = Array.from({ length: howMany }, newBox);
  for (const box of boxes) assert.equal(store.write(box.id, recordOf(box), at - 1), 'stored');
  assert.equal(news.publish(at), howMany);
  return boxes;
}

// ---------- The round ----------

test('round: a box is listed when its round makes it readable, never when it is received; no order, no hour', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = open(db, T0);
  const [a, b, c] = [newBox(), newBox(), newBox()];
  store.write(a.id, recordOf(a), T0 + 10);
  store.write(b.id, recordOf(b), T0 + 200);
  assert.deepEqual(parse(news.serve((T0 + 250) * 1000)).tags, [], 'received, not published: not listed');
  assert.equal(news.publish(T0 + 300), 2);
  const first = parse(news.serve((T0 + 301) * 1000));
  assert.deepEqual(first.tags, [tagOf(a), tagOf(b)].sort(), 'the tag is 8 bytes of a hash of the id, and nothing else');
  assert.deepEqual([first.now, first.from, first.until], [T0 + 301, T0 - HOUR_S, T0 + 301]);
  assert.equal(boxNewsTag(a.id).length, 8);
  assert.ok(!first.tags.some((tag) => a.id.toString('hex').includes(tag)), 'no piece of the id');

  store.write(c.id, recordOf(c), T0 + 310);
  assert.ok(!has(parse(news.serve((T0 + 599) * 1000)), c));
  news.publish(T0 + 600);
  assert.equal(parse(news.serve((T0 + 600) * 1000)).tags.length, 3);
  // Nothing new is kept about a box: the news store their secret and how many made-up tags each hour has.
  const tables = (db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").all() as { name: string }[]).map((t) => t.name);
  assert.deepEqual(tables.filter((name) => name.includes('news')), ['box_news_pad', 'box_news_secret']);
  assert.deepEqual((db.prepare("SELECT name FROM pragma_table_info('box_news_pad')").all() as { name: string }[]).map((x) => x.name), ['stored_hour', 'pads']);
  db.close();
});

test('round: each one adds a multiple of the padding, also an empty one, so the list does not count the real writes', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = open(db, T0, { padTo: 8 });
  const size = (at: number) => parse(news.serve(at * 1000)).tags.length;
  news.publish(T0 + 300);
  assert.equal(size(T0 + 300), 8, 'a round with no box');
  const one = publishAt(T0 + 600, store, news, 1);
  assert.equal(size(T0 + 600), 16, 'a round with one box grows as much');
  publishAt(T0 + 900, store, news, 8);
  assert.equal(size(T0 + 900), 24);
  publishAt(T0 + 1200, store, news, 9);
  assert.equal(size(T0 + 1200), 40, 'the next step');
  assert.ok(has(parse(news.serve((T0 + 1200) * 1000)), one[0]!));
  assert.equal(news.size, 40);
  assert.deepEqual([padForRound(10), padForRound(60), padForRound(300), padForRound(3600)], [1, 1, 8, 8]);
  db.close();
});

// ---------- Restart ----------

test('restart: the same list again, made-up tags and all, and what waited is listed at the first round', (t) => {
  const file = path.join(tempDir(t), 'news.sqlite');
  let db = openDatabase(file);
  let { store, news } = open(db, T0, { padTo: 8 });
  const before = publishAt(T0 + 300, store, news, 3);
  publishAt(T0 + 2 * HOUR_S, store, news, 2);
  const waiting = newBox();
  store.write(waiting.id, recordOf(waiting), T0 + 2 * HOUR_S + 20);
  const at = (T0 + 2 * HOUR_S + 30) * 1000;
  const [recent, day] = [news.serve(at)!, news.serve(at, DAY)!];
  assert.equal(parse(day).tags.length, 16);
  db.close();

  db = openDatabase(file);
  ({ store, news } = open(db, T0 + 2 * HOUR_S + 30, { padTo: 8 }));
  assert.deepEqual(news.serve(at), recent, 'byte for byte');
  assert.deepEqual(news.serve(at, DAY), day);
  assert.ok(!has(parse(news.serve(at, DAY)), waiting), 'still waiting');
  assert.equal(news.publish(T0 + 2 * HOUR_S + 31), 1);
  const after = parse(news.serve(at + 1000, DAY));
  assert.ok(has(after, waiting) && before.every((box) => has(after, box)));
  assert.equal(after.tags.length, 24);
  db.close();
});

// ---------- The API: the sink, the same bytes for everybody, a server without rounds ----------

type Api = { port: number; store: BoxStore; news?: BoxNews; close(): Promise<void> };
type Answer = { status: number; body: Buffer; type: string | null };

const opened: Api[] = [];
afterEach(async () => {
  for (const api of opened.splice(0)) await api.close();
});

async function apiWith(options: { rounds: boolean; newsLimit?: number }): Promise<Api> {
  const db = openDatabase(MEMORY);
  const now = () => (T0 + 42) * 1000;
  const store = new BoxStore(db, { held: options.rounds });
  const news = options.rounds ? new BoxNews(db, store, T0, { padTo: 0 }) : undefined;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 4 }, silentLogger);
  const limits = options.newsLimit ? { news: { limit: options.newsLimit, windowMs: 60_000 } } : {};
  const deps: ApiDeps = {
    hosts: () => [HOST], directory: new AddressDirectory(new ResolutionIndex()), store: new MailboxStore(db), nonceStore: new MemoryNonceStore(T0 - 10_000),
    log: silentLogger, now, pow,
    boxes: new Boxes({ store, log: silentLogger, now, pow, limits, ...(news && { news }) }),
    ...(options.rounds && { sink: new Sink(silentLogger), roundS: 300 }),
  };
  const server = createApiServer(deps);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const api: Api = {
    port: (server.address() as AddressInfo).port, store, ...(news && { news }),
    close: () => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }),
  };
  opened.push(api);
  return api;
}

async function call(api: Api, target: string, method = 'GET', body?: Uint8Array): Promise<Answer> {
  const headers = body ? { 'content-type': 'application/octet-stream', 'content-length': String(body.length) } : undefined;
  const res = await fetch(`http://127.0.0.1:${api.port}${target}`, { method, ...(headers && { headers }), ...(body && { body: Buffer.from(body) }) });
  return { status: res.status, body: Buffer.from(await res.arrayBuffer()), type: res.headers.get('content-type') };
}

test('a fake box (the sink) is never listed; a real one is, and the list opens no box', async () => {
  const api = await apiWith({ rounds: true });
  const real = newBox();
  assert.equal((await call(api, `/v1/boxes/${real.id.toString('hex')}`, 'POST', recordOf(real))).status, 200);
  for (let n = 0; n < 5; n++) assert.equal((await call(api, `/v1/boxes/${SINK_HEX}`, 'POST', randomBytes(BOX_RECORD_BYTES))).status, 200);
  api.news!.publish(T0 + 300);
  const listed = await call(api, '/v1/boxes/news');
  assert.deepEqual([listed.status, listed.type], [200, 'application/octet-stream']);
  const tranche = parse(listed.body);
  assert.deepEqual(tranche.tags, [tagOf(real)], 'the real one alone');
  assert.ok(!tranche.tags.includes(boxNewsTag(Buffer.alloc(32)).toString('hex')), 'not the sink\'s name');
  // With the tag alone nobody reads the box: its path takes the whole id.
  assert.equal(parseBoxRoute(`/v1/boxes/${tranche.tags[0]}`), undefined);
  assert.equal((await call(api, `/v1/boxes/${tranche.tags[0]}${'0'.repeat(48)}`)).status, 404);
  assert.equal((await call(api, `/v1/boxes/${real.id.toString('hex')}`)).status, 200);
});

test('tranches: the same bytes for whoever asks, with nothing to sign; recent and by UTC day', async () => {
  const api = await apiWith({ rounds: true });
  const boxes = Array.from({ length: 4 }, newBox);
  for (const box of boxes) api.store.write(box.id, recordOf(box), T0);
  api.news!.publish(T0 + 5);
  const [one, other] = [await call(api, '/v1/boxes/news'), await call(api, '/v1/boxes/news')];
  assert.deepEqual(one.body, other.body);
  const signedLike = await fetch(`http://127.0.0.1:${api.port}/v1/boxes/news`, { headers: { 'nightmail-address': 'aa'.repeat(32), 'user-agent': 'other' } });
  assert.deepEqual(Buffer.from(await signedLike.arrayBuffer()), one.body, 'no header changes them');
  const day = await call(api, `/v1/boxes/news/${DAY}`);
  assert.deepEqual(parse(day.body), { now: T0 + 42, from: T0, until: T0 + 42, tags: boxes.map(tagOf).sort() });
  assert.equal((await call(api, `/v1/boxes/news/${DAY + 1}`)).status, 404, 'a day to come');
  assert.equal((await call(api, `/v1/boxes/news/${DAY - 68}`)).status, 404, 'a day nothing is held of');
  assert.deepEqual(parse((await call(api, `/v1/boxes/news/${DAY - 1}`)).body), { now: T0 + 42, from: T0 - 86_400, until: T0, tags: [] });
  assert.equal((await call(api, '/v1/boxes/news', 'POST', randomBytes(8))).status, 405);
  for (const bad of ['/v1/boxes/news/', '/v1/boxes/news/0', '/v1/boxes/news/01', '/v1/boxes/news/1234567', '/v1/boxes/news/full', '/v1/boxes/news?x=1']) {
    assert.equal((await call(api, bad)).status, 404, bad);
  }
  assert.deepEqual(parseBoxRoute('/v1/boxes/news'), { kind: 'news' });
  assert.deepEqual(parseBoxRoute(`/v1/boxes/news/${DAY}`), { kind: 'news', day: DAY });
});

test('tranches: a cap from everyone on the downloads', async () => {
  const api = await apiWith({ rounds: true, newsLimit: 2 });
  assert.equal((await call(api, '/v1/boxes/news')).status, 200);
  assert.equal((await call(api, `/v1/boxes/news/${DAY}`)).status, 200);
  assert.equal((await call(api, '/v1/boxes/news')).status, 429);
});

test('/v1/time tells the length of the round; a server without rounds tells nothing and has no news', async () => {
  const withRounds = await apiWith({ rounds: true });
  assert.deepEqual(JSON.parse((await call(withRounds, '/v1/time')).body.toString()), { time: T0 + 42, round: 300 });
  const without = await apiWith({ rounds: false });
  assert.equal((await call(without, '/v1/time')).body.toString(), `{"time":${T0 + 42}}`, 'as a server of develop, byte for byte');
  assert.equal((await call(without, '/v1/boxes/news')).status, 404);
  assert.equal((await call(without, `/v1/boxes/news/${DAY}`)).status, 404);
  // Its boxes work as before: readable at once.
  const box = newBox();
  assert.equal((await call(without, `/v1/boxes/${box.id.toString('hex')}`, 'POST', recordOf(box))).status, 200);
  assert.equal((await call(without, `/v1/boxes/${box.id.toString('hex')}`)).status, 200);
});

// ---------- Tranches over time ----------

test('tranches: each day holds its own hours, the recent one the hour before and the current one', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = open(db, T0);
  const yesterday = publishAt(T0 - 5 * HOUR_S, store, news, 2);
  const lastHour = publishAt(T0 + 9 * HOUR_S + 300, store, news, 2);
  const thisHour = publishAt(T0 + 10 * HOUR_S + 600, store, news, 3);
  const at = T0 + 10 * HOUR_S + 700;
  assert.deepEqual(parse(news.serve(at * 1000)), { now: at, from: T0 + 9 * HOUR_S, until: at, tags: [...lastHour, ...thisHour].map(tagOf).sort() });
  assert.deepEqual(parse(news.serve(at * 1000, DAY)), { now: at, from: T0, until: at, tags: [...lastHour, ...thisHour].map(tagOf).sort() });
  assert.deepEqual(parse(news.serve(at * 1000, DAY - 1)), { now: at, from: T0 - 86_400, until: T0, tags: yesterday.map(tagOf).sort() });
  // A reader that took the recent tranche at 9:10 and comes back at 10:11 has no hole: the hour of its `until` is there.
  assert.ok(parse(news.serve(at * 1000)).from <= T0 + 9 * HOUR_S + 600);
  // Two hours later the recent tranche no longer reaches back: its `from` says so, and the day has them all.
  const later = parse(news.serve((at + 2 * HOUR_S) * 1000));
  assert.deepEqual([later.from, later.tags], [T0 + 11 * HOUR_S, []]);
  assert.equal(parse(news.serve((at + 2 * HOUR_S) * 1000, DAY)).tags.length, 5);
  db.close();
});

// ---------- Expiry ----------

test('expiry: a tag leaves with its box, 67 days after its hour, and `from` says from when the list holds', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = open(db, T0, { padTo: 8 });
  const [old] = publishAt(T0 + 300, store, news, 1) as [TestBox];
  const [newer] = publishAt(T0 + 30 * HOUR_S, store, news, 1) as [TestBox];
  const last = T0 + DEFAULT_BOX_RETENTION_S + HOUR_S - 1; // the last second the first box is kept
  assert.equal(store.prune(last), 0);
  const still = parse(news.serve(last * 1000, DAY));
  assert.ok(has(still, old));
  assert.equal(still.from, T0, 'the whole day, to whoever was away 67 days');

  assert.equal(store.prune(last + 1), 1);
  const gone = parse(news.serve((last + 1) * 1000, DAY));
  assert.deepEqual([gone.from, gone.tags], [T0 + HOUR_S, []], 'its made-up tags too');
  assert.ok(has(parse(news.serve((last + 1) * 1000, DAY + 1)), newer));
  assert.equal(news.serve((last + 1 + 23 * HOUR_S) * 1000, DAY), undefined, 'nothing is held of that day any more');
  // The next round forgets how many made-up tags the expired hours had.
  news.publish(last + 1);
  const hours = (db.prepare('SELECT stored_hour FROM box_news_pad ORDER BY stored_hour').all() as { stored_hour: number }[]).map((row) => row.stored_hour * HOUR_S);
  assert.deepEqual(hours, [T0 + 30 * HOUR_S, T0 + DEFAULT_BOX_RETENTION_S + HOUR_S]);
  db.close();
});

// ---------- Deletion ----------

test('deletion: a box collected or taken back stays listed (another device must find it gone); one taken back before its round is listed at that round', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = open(db, T0);
  const [collected, tombstoned, early] = [newBox(), newBox(), newBox()];
  for (const box of [collected, tombstoned]) store.write(box.id, recordOf(box), T0);
  news.publish(T0 + 300);
  assert.equal(store.collect(collected.id, collected.secret), 'gone');
  assert.equal(store.tombstone(tombstoned.id), 'gone');
  let recent = parse(news.serve((T0 + 310) * 1000));
  assert.deepEqual(recent.tags, [collected, tombstoned].map(tagOf).sort(), 'deleting moves nothing in the list');

  store.write(early.id, recordOf(early), T0 + 320);
  assert.equal(store.tombstone(early.id), 'gone');
  assert.ok(!has(parse(news.serve((T0 + 330) * 1000)), early), 'not before its round');
  assert.equal(news.publish(T0 + 600), 0, 'nothing became readable');
  recent = parse(news.serve((T0 + 600) * 1000));
  assert.ok(has(recent, early), 'listed, so that a reader finds it gone and goes on');
  assert.deepEqual(store.read(early.id), { kind: 'gone' });
  db.close();
});

// ---------- The size cap ----------

test('size cap: past `maxTags` the oldest hours go, and `from` tells the reader there is a hole', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = open(db, T0, { maxTags: 5 });
  const first = publishAt(T0 + 300, store, news, 2);
  const second = publishAt(T0 + 2 * HOUR_S, store, news, 2);
  assert.equal(parse(news.serve((T0 + 2 * HOUR_S) * 1000, DAY)).tags.length, 4);
  const third = publishAt(T0 + 4 * HOUR_S, store, news, 2);
  const cut = parse(news.serve((T0 + 4 * HOUR_S + 1) * 1000, DAY));
  assert.deepEqual([cut.from, cut.tags], [T0 + HOUR_S, [...second, ...third].map(tagOf).sort()], 'the first hour went whole');
  assert.ok(!has(cut, first[0]!));
  assert.equal(news.size, 4);
  assert.equal(store.read(first[0]!.id).kind, 'record', 'the box itself is still there for whoever asks for it');
  // The cut holds across rounds, and a restart cuts at the same place.
  news.publish(T0 + 4 * HOUR_S + 300);
  assert.equal(parse(news.serve((T0 + 4 * HOUR_S + 301) * 1000, DAY)).from, T0 + HOUR_S);
  const again = new BoxNews(db, store, T0 + 4 * HOUR_S + 302, { padTo: 0, maxTags: 5 });
  assert.deepEqual(parse(again.serve((T0 + 4 * HOUR_S + 302) * 1000, DAY)).tags, cut.tags);
  assert.throws(() => new BoxNews(db, store, T0, { maxTags: 0 }), RangeError);
  db.close();
});

test('a clock that steps back over the edge of an hour does not file a box under an hour already told', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = open(db, T0);
  publishAt(T0 + HOUR_S + 1, store, news, 1);
  const told = parse(news.serve((T0 + HOUR_S + 2) * 1000));
  const late = publishAt(T0 + HOUR_S - 2, store, news, 1); // the clock went back three seconds
  const next = parse(news.serve((T0 + HOUR_S + 3) * 1000, DAY));
  assert.ok(has(next, late[0]!));
  const hour = (db.prepare('SELECT stored_hour FROM private_box WHERE id = ?').get(late[0]!.id) as { stored_hour: number }).stored_hour;
  assert.ok(hour * HOUR_S >= told.until - (told.until % HOUR_S), 'within the hour a reader of the earlier list asks again');
  db.close();
});
