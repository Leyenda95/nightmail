// Groups of private boxes: which boxes make one (boxes/store.ts), how one is answered (boxes/format.ts)
// and its route (api/boxes.ts). How a reader learns a box's group is in box-news.test.ts.
import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import crypto, { createDecipheriv, createHash, generateKeyPairSync, type KeyObject, randomBytes, sign } from 'node:crypto';
import { syncBuiltinESMExports } from 'node:module';
import type { AddressInfo } from 'node:net';
import { MemoryNonceStore } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { type ApiDeps, createApiServer } from '../src/api/mailbox-api.ts';
import { Boxes, GROUP_POW_LEVEL, parseBoxRoute } from '../src/api/boxes.ts';
import { BOX_RECORD_BYTES, collectTagFor, GROUP_BYTES, GROUP_SLOT_BYTES, GROUP_SLOTS, groupAnswer } from '../src/boxes/format.ts';
import { BoxNews } from '../src/boxes/news.ts';
import { BoxStore, GROUP_SIZE, MAX_GROUP } from '../src/boxes/store.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { type Database, MEMORY, openDatabase } from '../src/storage/db.ts';
import { silentLogger } from '../src/log.ts';
import { POW_EFFORTS, type PowChallenge } from '../src/pow.ts';
import { CHEAP_EFFORTS, cheapPow, powHeader } from './pow-helpers.ts';

const HOST = 'mail.nightmail.test';
const T0 = 1_794_873_600; // seconds: a whole day, hour and round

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

const tombstoneOf = (box: TestBox) => sign(null, Buffer.concat([Buffer.from('nightmail/box-tombstone/v1'), box.id]), box.key);

/** What whoever knows `id` finds in a group's answer, as the app does: the one slot that opens under it. */
function open(answer: Buffer, id: Buffer): { record: Buffer } | { gone: Buffer } | undefined {
  assert.equal(answer.length, GROUP_BYTES);
  assert.equal(answer.subarray(0, 4).toString('latin1'), 'NMG1');
  const nonce = answer.subarray(4, 20);
  const key = createHash('sha256').update('nightmail/box-group/v1').update(id).update(nonce).digest();
  let found: { record: Buffer } | { gone: Buffer } | undefined;
  for (let n = 0; n < GROUP_SLOTS; n++) {
    const slot = answer.subarray(20 + n * GROUP_SLOT_BYTES, 20 + (n + 1) * GROUP_SLOT_BYTES);
    const decipher = createDecipheriv('chacha20-poly1305', key, Buffer.alloc(12), { authTagLength: 16 });
    decipher.setAuthTag(slot.subarray(-16));
    let plain: Buffer;
    try {
      plain = Buffer.concat([decipher.update(slot.subarray(0, -16)), decipher.final()]);
    } catch {
      continue;
    }
    assert.equal(found, undefined, 'one slot at most opens under an id');
    found = plain[0] === 1 ? { record: plain.subarray(1) } : { gone: plain.subarray(2, 2 + plain[1]!) };
  }
  return found;
}

/** Writes `howMany` boxes and publishes them in a round at `at`. */
function publish(store: BoxStore, at: number, howMany: number): TestBox[] {
  const boxes = Array.from({ length: howMany }, newBox);
  for (const box of boxes) assert.equal(store.write(box.id, recordOf(box), at - 1), 'stored');
  assert.equal(store.publish(at), howMany);
  return boxes;
}

const groupsOf = (db: Database) =>
  new Map((db.prepare('SELECT hex(id) AS id, grp FROM private_box').all() as { id: string; grp: number | null }[]).map((row) => [row.id.toLowerCase(), row.grp]));
const ids = (boxes: readonly { id: Uint8Array }[]) => boxes.map((box) => Buffer.from(box.id).toString('hex')).sort();

// ---------- Which boxes make a group ----------

/** The number of the group `box` is in, as the database has it (0: none). */
const numberOf = (db: Database, box: TestBox) => groupsOf(db).get(box.id.toString('hex')) ?? 0;

test('store: groups fill in the order of the rounds, 20 boxes each; a full one takes no more, and none ever changes', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db, { held: true });
  const first = publish(store, T0 + 30, 7);
  const one = numberOf(db, first[0]!);
  assert.deepEqual(ids(store.group(one)), ids(first), 'a group still filling: what it has so far');
  const before = groupsOf(db);
  const second = publish(store, T0 + 60, 30);
  // The 13 it lacked come from the next round, and the other 17 start the next group.
  const full = store.group(one);
  assert.equal(full.length, GROUP_SIZE);
  for (const box of first) assert.ok(ids(full).includes(box.id.toString('hex')), 'whoever was in it stays in it');
  const two = numberOf(db, second.find((box) => numberOf(db, box) !== one)!);
  assert.equal(store.group(two).length, 17);
  assert.deepEqual(ids([...full, ...store.group(two)]), ids([...first, ...second]));
  for (const [id, grp] of before) assert.equal(groupsOf(db).get(id), grp, 'no box changes group');
  const third = publish(store, T0 + 90, 5);
  assert.deepEqual(ids(store.group(one)), ids(full), 'a full group is the same set for good');
  assert.equal(store.group(two).length, GROUP_SIZE);
  const last = third.filter((box) => numberOf(db, box) !== two);
  assert.equal(last.length, 2);
  assert.deepEqual(ids(store.group(numberOf(db, last[0]!))), ids(last));
  // Which box of a round goes where follows neither the ids nor the order they came in.
  const inOne = second.filter((box) => numberOf(db, box) === one);
  assert.equal(inOne.length, 13);
  assert.notDeepEqual(ids(inOne), ids(second).slice(0, 13));
  assert.notDeepEqual(ids(inOne), ids(second.slice(0, 13)));
  db.close();
});

test('store: the filling goes on after a restart; a box collected or taken back keeps its place, also one taken back before its round', () => {
  const db = openDatabase(MEMORY);
  let store = new BoxStore(db, { held: true });
  const first = publish(store, T0 + 30, 19);
  store = new BoxStore(db, { held: true });
  const early = newBox();
  assert.equal(store.write(early.id, recordOf(early), T0 + 40), 'stored');
  assert.equal(store.tombstone(early.id, tombstoneOf(early)), 'gone');
  const later = newBox();
  assert.equal(store.write(later.id, recordOf(later), T0 + 41), 'stored');
  assert.equal(store.publish(T0 + 60), 1);
  const one = numberOf(db, first[0]!);
  const [ofEarly, ofLater] = [numberOf(db, early), numberOf(db, later)];
  assert.equal(store.group(one).length, GROUP_SIZE, 'the group left at 19 took one more, not a new start');
  assert.ok((ofEarly === one) !== (ofLater === one), 'and the other one starts the next');
  const gone = store.group(ofEarly).find((row) => Buffer.from(row.id).equals(early.id))!;
  assert.deepEqual([gone.record, Buffer.from(gone.proof!)], [null, tombstoneOf(early)]);
  assert.equal(store.collect(first[0]!.id, first[0]!.secret), 'gone');
  const collected = store.group(one).find((row) => Buffer.from(row.id).equals(first[0]!.id))!;
  assert.deepEqual([collected.record, Buffer.from(collected.proof!)], [null, first[0]!.secret]);
  db.close();
});

test('store: boxes stored without rounds get their groups at the first start with them, oldest hour first; expired ones leave theirs', () => {
  const db = openDatabase(MEMORY);
  const plain = new BoxStore(db, { maxGapS: Number.MAX_SAFE_INTEGER });
  const old = Array.from({ length: 25 }, newBox);
  old.forEach((box, i) => assert.equal(plain.write(box.id, recordOf(box), T0 + (i < 20 ? 0 : 3600)), 'stored'));
  assert.ok([...groupsOf(db).values()].every((grp) => grp === null));
  const store = new BoxStore(db, { held: true, maxGapS: Number.MAX_SAFE_INTEGER });
  const [one, two] = [numberOf(db, old[0]!), numberOf(db, old[20]!)];
  assert.deepEqual(ids(store.group(one)), ids(old.slice(0, 20)));
  assert.deepEqual(ids(store.group(two)), ids(old.slice(20)));
  const next = publish(store, T0 + 7200, 1);
  assert.equal(numberOf(db, next[0]!), two, 'and the rounds go on from there');
  // The first hour's boxes expire: their group is empty.
  store.prune(T0 + store.retentionS + 3600);
  assert.deepEqual(store.group(one), []);
  assert.equal(store.group(two).length, 6);
  db.close();
});

test('store: the number of a group is drawn at random, so two of them do not say how many boxes came between', () => {
  const db = openDatabase(MEMORY);
  const store = new BoxStore(db, { held: true });
  const numbers = Array.from({ length: 5 }, (_, n) => numberOf(db, publish(store, T0 + 30 * (n + 1), GROUP_SIZE)[0]!));
  assert.equal(new Set(numbers).size, 5);
  assert.ok(numbers.every((grp) => Number.isSafeInteger(grp) && grp >= 1 && grp <= MAX_GROUP), 'what 3 bytes hold, and never 0');
  // Five numbers in a row of 16 million: one chance in 10^28 or so.
  assert.ok(numbers.some((grp, i) => i > 0 && Math.abs(grp - numbers[i - 1]!) > GROUP_SIZE), numbers.join(' '));
  assert.throws(() => new BoxStore(openDatabase(MEMORY), { maxBoxes: GROUP_SIZE * MAX_GROUP }), /groups can number/);
  db.close();
});

test('store: a number some box still has is not drawn again', (t) => {
  const drawn = [5, 5, 9, 5];
  t.mock.method(crypto, 'randomInt', () => drawn.shift());
  syncBuiltinESMExports();
  try {
    const db = openDatabase(MEMORY);
    const store = new BoxStore(db, { held: true, maxGapS: Number.MAX_SAFE_INTEGER });
    // Twenty rows of group 5 and then one more: no order to draw with one box a round.
    const boxes = Array.from({ length: GROUP_SIZE + 1 }, (_, n) => publish(store, T0 + 30 * (n + 1), 1)[0]!);
    assert.deepEqual([numberOf(db, boxes[0]!), numberOf(db, boxes[GROUP_SIZE - 1]!), numberOf(db, boxes[GROUP_SIZE]!)], [5, 5, 9]);
    assert.deepEqual(drawn, [5], 'drawn twice for the second group');
    db.close();
  } finally {
    t.mock.restoreAll();
    syncBuiltinESMExports();
  }
});

// ---------- The answer ----------

test('answer: one size whatever it holds; a slot opens under its box\'s id and no other; a box gone brings what deleted it', () => {
  const [kept, collected, deleted, bare] = [newBox(), newBox(), newBox(), newBox()];
  const record = recordOf(kept);
  const boxes = [
    { id: kept.id, record, proof: null },
    { id: collected.id, record: null, proof: collected.secret },
    { id: deleted.id, record: null, proof: tombstoneOf(deleted) },
    { id: bare.id, record: null, proof: null },
  ];
  const answer = groupAnswer(boxes);
  assert.deepEqual(open(answer, kept.id), { record });
  assert.deepEqual(open(answer, collected.id), { gone: collected.secret });
  assert.deepEqual(open(answer, deleted.id), { gone: tombstoneOf(deleted) });
  assert.deepEqual(open(answer, bare.id), { gone: Buffer.alloc(0) }, 'a row from before the proofs were kept: gone, with nothing to show');
  assert.equal(open(answer, newBox().id), undefined, 'no slot for an id that is not in it');
  assert.equal(groupAnswer([]).length, GROUP_BYTES);
  assert.equal(groupAnswer(Array.from({ length: GROUP_SLOTS }, () => boxes[0]!)).length, GROUP_BYTES);
  assert.throws(() => groupAnswer(Array.from({ length: GROUP_SLOTS + 1 }, () => boxes[0]!)), RangeError);
  // The record is nowhere in it as it is stored, nor is any id.
  assert.equal(answer.indexOf(record.subarray(0, 64)), -1);
  assert.equal(answer.indexOf(record.subarray(-64)), -1);
  assert.equal(answer.indexOf(kept.id), -1);
  assert.equal(answer.indexOf(collected.secret), -1);
});

test('answer: two answers for the same group share no slot, and the slots change places', () => {
  const boxes = Array.from({ length: 5 }, newBox).map((box) => ({ id: box.id, record: recordOf(box), proof: null }));
  const slotsOf = (answer: Buffer) => Array.from({ length: GROUP_SLOTS }, (_, n) => answer.subarray(20 + n * GROUP_SLOT_BYTES, 20 + (n + 1) * GROUP_SLOT_BYTES).toString('hex'));
  const place = (answer: Buffer) => {
    // Where the first box's slot is: the one slot its id opens.
    const nonce = answer.subarray(4, 20);
    const key = createHash('sha256').update('nightmail/box-group/v1').update(boxes[0]!.id).update(nonce).digest();
    return slotsOf(answer).findIndex((slot) => {
      const decipher = createDecipheriv('chacha20-poly1305', key, Buffer.alloc(12), { authTagLength: 16 });
      decipher.setAuthTag(Buffer.from(slot, 'hex').subarray(-16));
      try {
        decipher.update(Buffer.from(slot, 'hex').subarray(0, -16));
        decipher.final();
        return true;
      } catch {
        return false;
      }
    });
  };
  const [one, other] = [groupAnswer(boxes), groupAnswer(boxes)];
  const seen = new Set(slotsOf(one));
  assert.ok(slotsOf(other).every((slot) => !seen.has(slot)), 'nothing to compare between two downloads');
  const places = new Set(Array.from({ length: 40 }, () => place(groupAnswer(boxes))));
  assert.ok(places.size > 5, 'a slot is not always at the same place');
  // A slot of random bytes and one with a box cannot be told apart by their bytes: both are as likely to have any bit set.
  const ones = (bytes: Buffer) => bytes.reduce((sum, byte) => sum + byte.toString(2).split('1').length - 1, 0) / (bytes.length * 8);
  for (const answer of [groupAnswer(boxes), groupAnswer([])]) assert.ok(Math.abs(ones(answer.subarray(20)) - 0.5) < 0.01);
});

// ---------- The route ----------

type Api = { port: number; db: Database; store: BoxStore; news?: BoxNews; close: () => Promise<void> };
type Answer = { status: number; body: Buffer; type: string | null };

const opened: Api[] = [];
afterEach(async () => {
  for (const api of opened.splice(0)) await api.close();
});

async function apiWith(options: { rounds: boolean; groupLimit?: number }): Promise<Api> {
  const db = openDatabase(MEMORY);
  const now = () => (T0 + 42) * 1000;
  const store = new BoxStore(db, { held: options.rounds });
  const news = options.rounds ? new BoxNews(db, store, T0, { padTo: 0 }) : undefined;
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 4 }, silentLogger);
  const limits = options.groupLimit ? { groups: { limit: options.groupLimit, windowMs: 60_000 } } : {};
  const deps: ApiDeps = {
    hosts: () => [HOST], directory: new AddressDirectory(new ResolutionIndex()), store: new MailboxStore(db), nonceStore: new MemoryNonceStore(T0 - 10_000),
    log: silentLogger, now, pow,
    boxes: new Boxes({ store, log: silentLogger, now, pow, limits, ...(news && { news }) }),
    ...(options.rounds && { roundS: 300 }),
  };
  const server = createApiServer(deps);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const api: Api = {
    port: (server.address() as AddressInfo).port, db, store, ...(news && { news }),
    close: () => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }),
  };
  opened.push(api);
  return api;
}

async function call(api: Api, target: string, method = 'GET', headers: Record<string, string> = {}): Promise<Answer> {
  const res = await fetch(`http://127.0.0.1:${api.port}${target}`, { method, headers });
  return { status: res.status, body: Buffer.from(await res.arrayBuffer()), type: res.headers.get('content-type') };
}

test('route: a group is read whole, names no box and gives each box only to whoever knows its id', async () => {
  const api = await apiWith({ rounds: true });
  const boxes = Array.from({ length: 3 }, newBox);
  const records = boxes.map(recordOf);
  boxes.forEach((box, i) => assert.equal(api.store.write(box.id, records[i]!, T0), 'stored'));
  // Before its round a box is in no group: the answer is the same in size, and opens for nobody.
  const before = await call(api, '/v1/boxes/group/1');
  assert.deepEqual([before.status, before.type, before.body.length], [200, 'application/octet-stream', GROUP_BYTES]);
  assert.equal(open(before.body, boxes[0]!.id), undefined);
  api.news!.publish(T0 + 30);
  const grp = numberOf(api.db, boxes[0]!);
  const answer = await call(api, `/v1/boxes/group/${grp}`);
  assert.deepEqual([answer.status, answer.body.length], [200, GROUP_BYTES]);
  boxes.forEach((box, i) => assert.deepEqual(open(answer.body, box.id), { record: records[i] }));
  // Collected: the group says so to whoever knows the id, with the secret, as the box's own route does.
  assert.equal(api.store.collect(boxes[1]!.id, boxes[1]!.secret), 'gone');
  assert.deepEqual(open((await call(api, `/v1/boxes/group/${grp}`)).body, boxes[1]!.id), { gone: boxes[1]!.secret });
  // A number no group has answers like one that has: there is nothing to count by asking.
  for (const group of [2, 77, MAX_GROUP].filter((n) => n !== grp)) {
    const none = await call(api, `/v1/boxes/group/${group}`);
    assert.deepEqual([none.status, none.type, none.body.length], [200, 'application/octet-stream', GROUP_BYTES], String(group));
  }
  assert.equal((await call(api, '/v1/boxes/group/1', 'POST')).status, 405);
  for (const bad of ['/v1/boxes/group', '/v1/boxes/group/', '/v1/boxes/group/0', '/v1/boxes/group/01', `/v1/boxes/group/${MAX_GROUP + 1}`, '/v1/boxes/group/1/2', '/v1/boxes/group/1?x=1']) {
    assert.equal((await call(api, bad)).status, 404, bad);
  }
  assert.deepEqual(parseBoxRoute('/v1/boxes/group/12'), { kind: 'group', group: 12 });
  // No header changes what is answered: nothing ties two reads to one another.
  const signedLike = await call(api, `/v1/boxes/group/${grp}`, 'GET', { 'nightmail-address': 'aa'.repeat(32) });
  assert.deepEqual(open(signedLike.body, boxes[0]!.id), { record: records[0] });
});

test('route: without rounds there are no groups; with them, a cap from everyone and past it more work than a box asks', async () => {
  const without = await apiWith({ rounds: false });
  assert.equal((await call(without, '/v1/boxes/group/1')).status, 404);
  const api = await apiWith({ rounds: true, groupLimit: 2 });
  assert.equal((await call(api, '/v1/boxes/group/1')).status, 200);
  assert.equal((await call(api, '/v1/boxes/group/2')).status, 200);
  const asked = await call(api, '/v1/boxes/group/1');
  assert.equal(asked.status, 428);
  const { error, pow } = JSON.parse(asked.body.toString()) as { error: string; pow: PowChallenge };
  assert.equal(error, 'pow_required');
  const box = JSON.parse((await call(api, '/v1/boxes/pow')).body.toString()) as { pow: PowChallenge };
  assert.equal(GROUP_POW_LEVEL, 2);
  assert.equal(pow.effort, CHEAP_EFFORTS[GROUP_POW_LEVEL], 'a level above what a box pays past its own cap');
  assert.ok(pow.effort > box.pow.effort && POW_EFFORTS[GROUP_POW_LEVEL] === 4 * POW_EFFORTS[1]);
  const paid = await call(api, '/v1/boxes/group/1', 'GET', { 'nightmail-pow': powHeader(pow) });
  assert.deepEqual([paid.status, paid.body.length], [200, GROUP_BYTES]);
  // The reads of single boxes have a cap of their own: the groups do not use it up.
  assert.equal((await call(api, `/v1/boxes/${'ab'.repeat(32)}`)).status, 404);
});
