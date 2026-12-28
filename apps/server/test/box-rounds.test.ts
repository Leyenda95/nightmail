// The boxes of a round, whole and the same for every app: which files there are and what each holds (boxes/news.ts),
// their format (boxes/format.ts) and their route (api/boxes.ts).
import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { createDecipheriv, createHash, generateKeyPairSync, type KeyObject, randomBytes, sign } from 'node:crypto';
import type { AddressInfo } from 'node:net';
import { MemoryNonceStore } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { createApiServer } from '../src/api/mailbox-api.ts';
import { Boxes, parseBoxRoute } from '../src/api/boxes.ts';
import { BOX_RECORD_BYTES, collectTagFor, ROUND_ENTRY_BYTES, ROUND_HEADER_BYTES } from '../src/boxes/format.ts';
import { BoxNews, type BoxNewsOptions, boxNewsGroup, boxNewsTag, DEFAULT_BOX_NEWS, NEWS_ENTRY_BYTES, NEWS_HEADER_BYTES, ROUNDS_KEPT } from '../src/boxes/news.ts';
import { BoxStore } from '../src/boxes/store.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { type Database, MEMORY, openDatabase } from '../src/storage/db.ts';
import { silentLogger } from '../src/log.ts';
import { cheapPow } from './pow-helpers.ts';

const HOST = 'mail.nightmail.test';
const T0 = 1_794_873_600; // seconds: a whole day, hour and round
const ROUND_S = 30;
const N0 = T0 / ROUND_S;

type TestBox = { id: Buffer; key: KeyObject; secret: Buffer; record: Buffer };

function newBox(): TestBox {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const id = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32);
  const secret = randomBytes(32);
  const [bind, tag, rest] = [randomBytes(32), collectTagFor(id, secret), randomBytes(BOX_RECORD_BYTES - 128)];
  const signature = sign(null, Buffer.concat([Buffer.from('nightmail/box/v1'), id, bind, tag, rest]), privateKey);
  return { id, key: privateKey, secret, record: Buffer.concat([bind, tag, signature, rest]) };
}

const tombstoneOf = (box: TestBox) => sign(null, Buffer.concat([Buffer.from('nightmail/box-tombstone/v1'), box.id]), box.key);
const tagOf = (box: TestBox) => boxNewsTag(box.id).toString('hex');

type File = { run: string; round: number; until: number; tags: string[]; body: Buffer };

function parse(body: Buffer | undefined): File {
  assert.ok(body, 'there is a file');
  assert.equal(body.subarray(0, 4).toString('latin1'), 'NMR1');
  const count = body.readUInt32BE(44);
  assert.equal(body.length, ROUND_HEADER_BYTES + count * ROUND_ENTRY_BYTES);
  const tags = Array.from({ length: count }, (_, i) => body.subarray(ROUND_HEADER_BYTES + i * ROUND_ENTRY_BYTES).subarray(0, 8).toString('hex'));
  assert.deepEqual(tags, [...tags].sort(), 'sorted by tag');
  return { run: body.subarray(4, 12).toString('hex'), round: Number(body.readBigUInt64BE(12)), until: Number(body.readBigUInt64BE(20)), tags, body };
}

/** The recent tranche: its run, its last round and its tags. */
function tranche(news: BoxNews, at: number): { run: string; round: number; tags: string[] } {
  const body = news.serve(at * 1000)!;
  const tags = Array.from({ length: body.readUInt32BE(44) }, (_, i) => body.subarray(NEWS_HEADER_BYTES + i * NEWS_ENTRY_BYTES).subarray(0, 8).toString('hex'));
  return { run: body.subarray(28, 36).toString('hex'), round: Number(body.readBigUInt64BE(36)), tags };
}

/** What whoever knows the id of `box` finds in `file`: its group, and its record or what deleted it. */
function open(file: File, box: TestBox): { group: number; record?: Buffer; gone?: Buffer } | undefined {
  const i = file.tags.indexOf(tagOf(box));
  if (i < 0) return undefined;
  const entry = file.body.subarray(ROUND_HEADER_BYTES + i * ROUND_ENTRY_BYTES, ROUND_HEADER_BYTES + (i + 1) * ROUND_ENTRY_BYTES);
  const key = createHash('sha256').update('nightmail/box-round/v1').update(box.id).update(file.body.subarray(28, 44)).digest();
  const decipher = createDecipheriv('chacha20-poly1305', key, Buffer.alloc(12), { authTagLength: 16 });
  decipher.setAuthTag(entry.subarray(-16));
  const plain = Buffer.concat([decipher.update(entry.subarray(11, -16)), decipher.final()]);
  const group = boxNewsGroup(box.id, entry.readUIntBE(8, 3));
  return plain[0] === 1 ? { group, record: plain.subarray(1) } : { group, gone: plain.subarray(2, 2 + plain[1]!) };
}

function openNews(db: Database, nowSeconds: number, options: BoxNewsOptions = {}) {
  const store = new BoxStore(db, { held: true, maxGapS: Number.MAX_SAFE_INTEGER });
  return { store, news: new BoxNews(db, store, nowSeconds, { roundS: ROUND_S, padTo: 0, cacheMs: 0, ...options }) };
}

/** A box written now, published by whatever publication comes next. */
function write(store: BoxStore, at: number): TestBox {
  const box = newBox();
  assert.equal(store.write(box.id, box.record, at), 'stored');
  return box;
}

test('round: its file brings each box of it whole, sealed for whoever knows its id, with the tag and group of the list', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = openNews(db, T0);
  const [kept, taken] = [write(store, T0 + 3), write(store, T0 + 4)];
  assert.equal(store.tombstone(taken.id, tombstoneOf(taken)), 'gone');
  assert.equal(news.serveRound(N0 + 1), undefined, 'not over yet');
  news.publish(T0 + 30);
  const file = parse(news.serveRound(N0 + 1));
  assert.deepEqual([file.round, file.until, file.tags], [N0 + 1, T0 + 30, [kept, taken].map(tagOf).sort()]);
  const [grp, takenGrp] = [kept, taken].map((box) => store.row(box.id)!.grp);
  assert.ok(grp! > 0);
  assert.deepEqual(open(file, kept), { group: grp, record: kept.record });
  assert.deepEqual(open(file, taken), { group: takenGrp, gone: tombstoneOf(taken) }, 'taken back before its round: gone, with its proof');
  const listed = tranche(news, T0 + 31);
  assert.deepEqual([listed.run, listed.round, listed.tags], [file.run, N0 + 1, file.tags]);
  // Nothing of a box in the clear, and nothing written down.
  assert.equal(file.body.indexOf(kept.id), -1);
  assert.equal(file.body.indexOf(kept.record.subarray(0, 64)), -1);
  const tables = (db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").all() as { name: string }[]).map((t) => t.name);
  assert.ok(!tables.some((name) => name.includes('round')), tables.join(' '));
  // The same bytes for good, whatever becomes of its boxes.
  const before = Buffer.from(file.body);
  assert.equal(store.collect(kept.id, kept.secret), 'gone');
  news.publish(T0 + 60);
  assert.deepEqual(news.serveRound(N0 + 1), before);
  db.close();
});

test('padding: a round of 0, 1 or 2 boxes has the same size, with the made-up tags of the list and random bytes for their boxes', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = openNews(db, T0, { padTo: 2 });
  news.publish(T0 + 1); // the one at the start: its padding goes in the first file too
  news.publish(T0 + 30);
  const sizes: number[] = [];
  let seen = tranche(news, T0 + 30).tags;
  assert.deepEqual(parse(news.serveRound(N0 + 1)).tags, seen);
  for (const [n, boxes] of [0, 1, 2, 3].entries()) {
    const at = T0 + 30 * (n + 2);
    for (let i = 0; i < boxes; i++) write(store, at - 1);
    news.publish(at);
    const file = parse(news.serveRound(N0 + 2 + n));
    sizes.push(file.tags.length);
    const now = tranche(news, at).tags;
    assert.deepEqual(file.tags, now.filter((tag) => !seen.includes(tag)), 'what the list gained, and nothing else');
    seen = now;
  }
  assert.deepEqual(sizes, [2, 2, 2, 4]);
  db.close();
});

test('no holes: what is published at the start, or under a number already used, is in the next file too, and each box in one alone', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = openNews(db, T0 + 5);
  const boxes = [write(store, T0 + 5)];
  news.publish(T0 + 5);
  assert.equal(news.serveRound(N0), undefined, 'the publication at the start is no round');
  assert.deepEqual(tranche(news, T0 + 6), { run: tranche(news, T0 + 6).run, round: N0, tags: [tagOf(boxes[0]!)] }, 'listed at once');
  boxes.push(write(store, T0 + 20));
  news.publish(T0 + 30);
  const first = Buffer.from(news.serveRound(N0 + 1)!);
  assert.deepEqual(parse(first).tags, boxes.map(tagOf).sort());
  // The clock steps back a little: the same number again, and then one before it.
  boxes.push(write(store, T0 + 31));
  news.publish(T0 + 31);
  boxes.push(write(store, T0 + 29));
  news.publish(T0 + 29);
  assert.deepEqual(news.serveRound(N0 + 1), first, 'a file served is never written again');
  assert.deepEqual([tranche(news, T0 + 31).round, tranche(news, T0 + 31).tags.length], [N0 + 1, 4], 'listed meanwhile');
  boxes.push(write(store, T0 + 59));
  news.publish(T0 + 60);
  assert.deepEqual(parse(news.serveRound(N0 + 2)).tags, boxes.slice(2).map(tagOf).sort());
  db.close();
});

test('no holes: rounds nobody published at have no file, so what they lacked is asked of the list', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = openNews(db, T0);
  news.publish(T0 + 30);
  const late = write(store, T0 + 40);
  news.publish(T0 + 121); // three rounds later
  for (const n of [2, 3]) assert.equal(news.serveRound(N0 + n), undefined, String(n));
  assert.ok(open(parse(news.serveRound(N0 + 4)), late));
  assert.deepEqual([tranche(news, T0 + 122).round, tranche(news, T0 + 122).tags], [N0 + 4, [tagOf(late)]]);
  db.close();
});

test('no holes: another start is another run, with no file of the one before', () => {
  const db = openDatabase(MEMORY);
  let { store, news } = openNews(db, T0);
  news.publish(T0 + 30);
  const { run } = parse(news.serveRound(N0 + 1));
  // Published under a number already used, and the server stops before the next one: in no file of that run.
  const lost = write(store, T0 + 31);
  news.publish(T0 + 31);
  ({ store, news } = openNews(db, T0 + 40));
  news.publish(T0 + 40);
  assert.equal(news.serveRound(N0 + 1), undefined);
  const waited = write(store, T0 + 41);
  news.publish(T0 + 60);
  const file = parse(news.serveRound(N0 + 2));
  assert.deepEqual(file.tags, [tagOf(waited)]);
  assert.notEqual(file.run, run, 'it does not continue what an app had');
  assert.ok(tranche(news, T0 + 61).tags.includes(tagOf(lost)), 'and the list has everything');
  assert.equal(tranche(news, T0 + 61).run, file.run);
  db.close();
});

test('a clock that goes back past the files kept drops them and begins another run', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = openNews(db, T0 + 3600);
  news.publish(T0 + 3630);
  const { run, round } = parse(news.serveRound(N0 + 121));
  const box = write(store, T0 + 1);
  news.publish(T0 + 1);
  assert.equal(news.serveRound(round), undefined);
  assert.equal(tranche(news, T0 + 2).round, N0);
  news.publish(T0 + 30);
  const file = parse(news.serveRound(N0 + 1));
  assert.notEqual(file.run, run);
  assert.ok(open(file, box), 'what the first publication listed is in the first file');
  db.close();
});

test('only the last files are kept, and one too large is not served', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = openNews(db, T0, { maxRoundBytes: ROUND_HEADER_BYTES + 2 * ROUND_ENTRY_BYTES });
  for (let n = 1; n <= ROUNDS_KEPT + 3; n++) news.publish(T0 + n * ROUND_S);
  assert.deepEqual([3, 4, ROUNDS_KEPT + 3].map((n) => news.serveRound(N0 + n) !== undefined), [false, true, true]);
  const next = ROUNDS_KEPT + 4;
  const many = [1, 2, 3].map(() => write(store, T0));
  news.publish(T0 + next * ROUND_S);
  assert.equal(news.serveRound(N0 + next), undefined, 'three boxes where two fit');
  assert.equal(tranche(news, T0 + next * ROUND_S).round, N0 + next);
  for (const box of many) assert.ok(tranche(news, T0 + next * ROUND_S).tags.includes(tagOf(box)), 'the list has them');
  const after = write(store, T0);
  news.publish(T0 + (next + 1) * ROUND_S);
  assert.deepEqual(parse(news.serveRound(N0 + next + 1)).tags, [tagOf(after)], 'and the next file does not repeat them');
  db.close();
});

test('a box to be read at once is only in the list until its round, and then in its file like the rest', () => {
  const db = openDatabase(MEMORY);
  const { store, news } = openNews(db, T0);
  const now = newBox();
  assert.equal(store.write(now.id, now.record, T0 + 1, undefined, true), 'stored');
  news.listNow(now.id);
  assert.deepEqual(tranche(news, T0 + 2).tags, [tagOf(now)]);
  assert.equal(news.serveRound(N0 + 1), undefined);
  news.publish(T0 + 30);
  const found = open(parse(news.serveRound(N0 + 1)), now)!;
  assert.deepEqual([found.group, found.record], [store.row(now.id)!.grp, now.record]);
  db.close();
});

// ---------- The route ----------

const closing: (() => Promise<void>)[] = [];
afterEach(async () => {
  for (const close of closing.splice(0)) await close();
});

async function apiWith(rounds: boolean, limit?: number, small?: { news: BoxNewsOptions; writes: number }) {
  const db = openDatabase(MEMORY);
  const now = () => (T0 + 42) * 1000;
  const store = new BoxStore(db, { held: rounds });
  const news = rounds ? new BoxNews(db, store, T0, { roundS: ROUND_S, padTo: 2, ...small?.news }) : undefined;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: small ? 0 : 4 }, silentLogger);
  const server = createApiServer({
    hosts: () => [HOST], directory: new AddressDirectory(new ResolutionIndex()), store: new MailboxStore(db), nonceStore: new MemoryNonceStore(T0 - 10_000),
    log: silentLogger, now, pow,
    boxes: new Boxes({ store, log: silentLogger, now, pow, ...(limit && { limits: { rounds: { limit, windowMs: 60_000 } } }),
      ...(small && { limits: { writes: { limit: small.writes, windowMs: 3_600_000 } } }), ...(news && { news }) }),
    ...(rounds && { roundS: ROUND_S }),
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  closing.push(() => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }));
  const base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  const get = async (target: string, init?: RequestInit) => {
    const res = await fetch(`${base}${target}`, init);
    return { status: res.status, type: res.headers.get('content-type'), retryAfter: res.headers.get('retry-after'), body: Buffer.from(await res.arrayBuffer()) };
  };
  return { store, news, get };
}

test('route: the same bytes for whoever asks, 404 for a round without a file, and a cap of its own', async () => {
  const { store, news, get } = await apiWith(true, 4);
  const box = write(store, T0 + 1);
  news!.publish(T0 + 30);
  const target = `/v1/boxes/round/${N0 + 1}`;
  const [one, other] = [await get(target), await get(target, { headers: { 'nightmail-address': 'aa'.repeat(32), 'user-agent': 'other' } })];
  assert.deepEqual([one.status, one.type], [200, 'application/octet-stream']);
  assert.deepEqual(one.body, other.body);
  assert.deepEqual(open(parse(one.body), box)!.record, box.record);
  assert.equal((await get(target, { method: 'POST', body: 'x' })).status, 405);
  for (const n of [N0, N0 + 2]) assert.equal((await get(`/v1/boxes/round/${n}`)).status, 404);
  for (const bad of ['/v1/boxes/round', '/v1/boxes/round/', '/v1/boxes/round/0', '/v1/boxes/round/01', '/v1/boxes/round/123456789012', `${target}?x=1`]) {
    assert.equal((await get(bad)).status, 404, bad);
  }
  assert.deepEqual(parseBoxRoute(target), { kind: 'round', round: N0 + 1 });
  assert.equal((await get(target)).status, 428, 'past the cap, the proof of work');
  assert.equal((await get('/v1/boxes/news')).status, 200, 'which the list does not share');
  assert.equal((await (await apiWith(false)).get(target)).status, 404, 'a server without rounds');
});

test('writes: a round takes no more boxes, of whatever kind, than its file has room for, and the next one takes more', async () => {
  // Room for five entries, two of them for the padding.
  const maxRoundBytes = ROUND_HEADER_BYTES + 5 * ROUND_ENTRY_BYTES;
  const { store, news, get } = await apiWith(true, undefined, { news: { maxRoundBytes }, writes: 5 });
  const post = async (suffix = '') => {
    const box = newBox();
    const headers = { 'content-type': 'application/octet-stream' };
    const { status, retryAfter, body } = await get(`/v1/boxes/${box.id.toString('hex')}${suffix}`, { method: 'POST', headers, body: new Uint8Array(box.record) });
    return { box, answer: [status, retryAfter, JSON.parse(body.toString('utf8'))] };
  };
  const [stored, full] = [[200, null, { status: 'stored' }], [429, String(ROUND_S), { error: 'rate_limited' }]];
  // One published in no file yet (the publication at the start), and two that wait for the round.
  const boxes = [await post()];
  news!.publish(T0 + 1);
  assert.equal(store.waiting(), 0);
  // Its padding is in the next file too.
  const padded = tranche(news!, T0 + 1).tags.length;
  assert.equal(padded, 2);
  boxes.push(await post('/now'));
  assert.deepEqual(boxes.map(({ answer }) => answer), [stored, stored]);
  assert.equal(store.tombstone(boxes[1]!.box.id, tombstoneOf(boxes[1]!.box)), 'gone');
  for (const suffix of ['', '/now', '']) assert.deepEqual((await post(suffix)).answer, full, 'one taken back keeps its place');
  news!.publish(T0 + 30);
  const file = parse(news!.serveRound(N0 + 1));
  for (const { box } of boxes) assert.ok(open(file, box));
  // Empty again; what was refused did not count in the hour's cap.
  for (const suffix of ['', '/now', '']) assert.deepEqual((await post(suffix)).answer, stored);
  assert.deepEqual((await post()).answer, full);
  news!.publish(T0 + 60);
  assert.equal(parse(news!.serveRound(N0 + 2)).tags.length, 4);
  assert.deepEqual((await post()).answer, [429, '3600', { error: 'rate_limited' }]);
});

test('writes: with the padding of any round, as many boxes as a round takes fit in its file, and no more would be safe', () => {
  const db = openDatabase(MEMORY);
  for (const padTo of [2, 8]) {
    const { news } = openNews(db, T0, { padTo });
    const { limit, windowMs } = news.roundCap;
    const bytes = (entries: number) => ROUND_HEADER_BYTES + entries * ROUND_ENTRY_BYTES;
    assert.equal(windowMs, ROUND_S * 1000);
    assert.ok(bytes(limit + padTo) <= DEFAULT_BOX_NEWS.maxRoundBytes && bytes(limit + padTo + 1) > DEFAULT_BOX_NEWS.maxRoundBytes, String(limit));
  }
  db.close();
});
