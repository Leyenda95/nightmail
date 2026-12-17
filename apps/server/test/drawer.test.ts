// The drawer of mail nobody downloaded in a week (NIGHTMAIL_DRAWER=on): store, sweep and routes.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { encodeAuthHeaders, envelopeLengthForV2, type MailboxRequest, MemoryNonceStore, signRequest } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { createApiServer, DRAWER_READ, parseRoute } from '../src/api/mailbox-api.ts';
import { silentLogger } from '../src/log.ts';
import { Drawer, MAX_TAKEN, packTranches, startDrawer, sweepDrawers, TRANCHE_BYTES, TRANCHE_DATA_BYTES } from '../src/mailbox/drawer.ts';
import { HeldMailboxes } from '../src/mailbox/rounds.ts';
import { MailboxStore, type Origin, QuotaExceeded } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { compact, type Database, MEMORY, openDatabase } from '../src/storage/db.ts';
import { alias, kemKeysOf, openedBy, sealTo, type TestAddress } from './mail-fixtures.ts';
import { tempDir } from './temp-dir.ts';
import path from 'node:path';

const T0 = 1_794_873_600; // the start of a UTC day
const DAY = 86_400;
const HOST = 'mail.nightmail.test';
type Mail = { id: string; receivedAt: number; marks: number; text: string };

const rows = (db: Database, table: string) => (db.prepare(`SELECT count(*) AS n FROM ${table}`).get() as { n: number }).n;

/** What the app does with a drawer whole: opens each tranche and cuts the messages out. */
function unpack(a: TestAddress, tranches: Uint8Array[]): Mail[] {
  const mails: Mail[] = [];
  const data = Buffer.concat(tranches.map((tranche) => {
    assert.equal(tranche.length, TRANCHE_BYTES);
    const plain = openedBy(a, tranche);
    assert.equal(plain[0], 1);
    return plain.subarray(9, 9 + plain.readUInt32BE(5));
  }));
  for (let at = 0; at < data.length;) {
    const length = data.readUInt32BE(at + 25);
    const envelope = data.subarray(at + 29, at + 29 + length);
    mails.push({
      id: data.subarray(at, at + 16).toString('hex'), receivedAt: Number(data.readBigUInt64BE(at + 16)), marks: data[at + 24]!,
      text: openedBy(a, envelope).toString(),
    });
    at += 29 + length;
  }
  return mails;
}

function setup(addresses: TestAddress[] = [alias()], db: Database = openDatabase(MEMORY), options = {}, withKey = addresses) {
  const store = new MailboxStore(db, { drawer: true, ...options });
  const drawer = new Drawer(db);
  const index = new ResolutionIndex();
  index.addBlock(1, addresses.map((a) => a.entry));
  const directory = new AddressDirectory(index);
  const kemKeys = kemKeysOf(db, withKey);
  const kemKeyOf = (key: Uint8Array) => {
    const box = directory.box(Buffer.from(key).toString('hex'));
    return box && kemKeys.keyOf(box);
  };
  const sweep = (seconds: number) => sweepDrawers({ drawer, kemKeyOf, now: () => seconds * 1000, log: silentLogger });
  const put = (a: TestAddress, text: string, at: number, origin?: Origin) => store.deliver([{ addrKey: a.addrKey, envelope: sealTo(a, text), ...(origin && { origin }) }], at);
  const all = (a: TestAddress, at: number) => {
    const out: Uint8Array[] = [];
    for (const id of drawer.list(a.addrKey, at)) out.push(drawer.read(a.addrKey, id, 1, at)[0]!.sealed);
    return unpack(a, out);
  };
  return { db, store, drawer, directory, kemKeys, kemKeyOf, sweep, put, all, a: addresses[0]! };
}

test('mail nobody downloaded goes whole to the drawer a week later, with its id, date and marks only inside', async () => {
  const { db, store, drawer, sweep, put, all, a } = setup();
  put(a, 'first', T0 + 3600, 'smtp');
  put(a, 'second', T0 + 7200);
  put(a, 'downloaded', T0 + 7260);
  const listed = store.list(a.addrKey, 0, 10).messages;
  store.setRead(a.addrKey, [], [listed[1]!.id]);
  assert.ok(store.get(a.addrKey, listed[2]!.id));
  await sweep(T0 + 8 * DAY - 1);
  assert.equal(store.list(a.addrKey, 0, 10).messages.length, 3, 'not before the day that began a week ago is later than the mail');
  await sweep(T0 + 8 * DAY);
  assert.deepEqual(store.list(a.addrKey, 0, 10).messages.map((m) => m.id), [listed[2]!.id], 'downloaded once: it stays');
  assert.deepEqual(all(a, T0 + 8 * DAY), [
    { id: listed[0]!.id, receivedAt: T0 + 3600, marks: 1, text: 'first' },
    { id: listed[1]!.id, receivedAt: T0 + 7200, marks: 2, text: 'second' },
  ]);
  assert.equal(rows(db, 'undownloaded'), 0);
  // What is left outside the seal: the mailbox, the order, a random id, the week of the move and a fixed length.
  const kept = db.prepare('SELECT * FROM drawer_tranche').all() as Record<string, unknown>[];
  assert.deepEqual(kept.map((row) => [Object.keys(row), row['position'], row['week']]), [[['addr_key', 'position', 'id', 'week', 'sealed'], 1, Math.floor((T0 + 8 * DAY) / (7 * DAY))]]);
  for (const { id } of listed) assert.ok(!Buffer.from(kept[0]!['sealed'] as Uint8Array).includes(Buffer.from(id, 'hex')));
  assert.equal(store.usedBytes(a.addrKey), envelopeLengthForV2(1) + TRANCHE_BYTES, 'the quota counts the drawer');
  assert.equal(drawer.newest(alias().addrKey, T0 + 8 * DAY), undefined);
});

test('every tranche is as long as the others and says where its first message starts', () => {
  const mail = (length: number) => ({ id: randomBytes(16), receivedAt: T0, smtp: false, read: null, envelope: randomBytes(length) });
  assert.deepEqual(packTranches([]), []);
  const firsts = (mails: ReturnType<typeof mail>[]) => packTranches(mails).map((t) => {
    assert.equal(t.length, TRANCHE_DATA_BYTES + 9);
    return [t.readUInt32BE(1), t.readUInt32BE(5)];
  });
  const none = 0xffff_ffff;
  assert.deepEqual(firsts([mail(100), mail(200)]), [[0, 358]]);
  assert.deepEqual(firsts([mail(3 * TRANCHE_DATA_BYTES - 29), mail(1)]), [[0, TRANCHE_DATA_BYTES], [none, TRANCHE_DATA_BYTES], [none, TRANCHE_DATA_BYTES], [0, 30]]);
  assert.deepEqual(firsts([mail(TRANCHE_DATA_BYTES), mail(1)]), [[0, TRANCHE_DATA_BYTES], [29, 59]]);
});

test('a confirmation deletes the tranches it names and nothing that came meanwhile, nor anything when repeated', async () => {
  const { drawer, sweep, put, all, a } = setup();
  const other = alias();
  put(a, 'one', T0);
  await sweep(T0 + 8 * DAY);
  const had = drawer.list(a.addrKey, T0 + 8 * DAY);
  put(a, 'two', T0 + DAY);
  await sweep(T0 + 9 * DAY);
  assert.equal(drawer.taken(other.addrKey, had), 0, "another mailbox's");
  assert.equal(drawer.taken(a.addrKey, had), 1);
  assert.deepEqual(all(a, T0 + 9 * DAY).map((m) => m.text), ['two']);
  assert.equal(drawer.taken(a.addrKey, had), 0);
  drawer.taken(a.addrKey, drawer.list(a.addrKey, T0 + 9 * DAY));
  assert.equal(drawer.newest(a.addrKey, T0 + 9 * DAY), undefined);
  // The positions start again: the old confirmation, late, still finds nothing.
  put(a, 'three', T0 + 2 * DAY);
  await sweep(T0 + 10 * DAY);
  assert.equal(drawer.taken(a.addrKey, had), 0);
  assert.deepEqual(all(a, T0 + 10 * DAY).map((m) => m.text), ['three']);
});

test('a move that fails half way leaves the mail in the list; cut at any point, the file has it in one place', async (t) => {
  const file = path.join(tempDir(t), 'mail.sqlite');
  const a = alias();
  const before = setup([a], openDatabase(file));
  for (let n = 0; n < 40; n++) before.put(a, `m${n}`, T0 + n * 60);
  before.db.exec(`CREATE TRIGGER fail BEFORE DELETE ON message WHEN (SELECT count(*) FROM message) < 25 BEGIN SELECT RAISE(ABORT, 'cut'); END`);
  await before.sweep(T0 + 8 * DAY);
  assert.deepEqual([rows(before.db, 'message'), rows(before.db, 'drawer_tranche'), rows(before.db, 'undownloaded')], [40, 0, 40]);
  before.db.exec('DROP TRIGGER fail');
  // Moved a few at a time, the server stops in the middle of it.
  assert.ok(before.drawer.move(a.addrKey, a.kemKey, T0 + 8 * DAY, 1) === 1);
  before.db.close();
  const after = setup([a], openDatabase(file));
  t.after(() => after.db.close());
  assert.deepEqual([rows(after.db, 'message'), after.all(a, T0 + 8 * DAY).length], [39, 1]);
  await after.sweep(T0 + 8 * DAY);
  compact(after.db);
  assert.deepEqual(after.all(a, T0 + 8 * DAY).map((m) => m.text), Array.from({ length: 40 }, (_, n) => `m${n}`));
});

test('kept at least 60 days from its arrival and at most 68, then gone; nobody reads it meanwhile expiring', async () => {
  for (const offset of [0, 3, 6]) {
    const start = T0 + offset * DAY;
    const { db, drawer, sweep, put, a } = setup();
    put(a, 'x', start + DAY - 60);
    let day = 0;
    for (; day <= 8; day++) await sweep(start + day * DAY);
    assert.equal(rows(db, 'drawer_tranche'), 1);
    for (; drawer.newest(a.addrKey, start + day * DAY) !== undefined; day++) {
      await sweep(start + day * DAY);
      assert.equal(rows(db, 'drawer_tranche'), 1);
    }
    assert.ok(day >= 61 && day <= 69, `${day}`);
    await sweep(start + day * DAY);
    assert.equal(rows(db, 'drawer_tranche'), 0);
  }
});

test('mail from before the switch, or while it was off, is never moved; served or deleted while off, it no longer counts', async () => {
  const db = openDatabase(MEMORY);
  const a = alias();
  const off = new MailboxStore(db);
  const put = (store: MailboxStore, text: string) => store.deliver([{ addrKey: a.addrKey, envelope: sealTo(a, text) }], T0);
  put(off, 'old');
  assert.equal((db.prepare("SELECT count(*) AS n FROM sqlite_schema WHERE name IN ('undownloaded', 'drawer_tranche')").get() as { n: number }).n, 0, 'off: not even its tables');
  const on = setup([a], db);
  put(on.store, 'served');
  put(on.store, 'deleted');
  put(on.store, 'waits');
  const again = new MailboxStore(db);
  const ids = again.list(a.addrKey, 0, 10).messages.map((m) => m.id);
  again.get(a.addrKey, ids[1]!);
  again.delete(a.addrKey, [ids[2]!]);
  put(again, 'while off');
  await on.sweep(T0 + 30 * DAY);
  assert.deepEqual(on.all(a, T0 + 30 * DAY).map((m) => m.text), ['waits']);
  assert.equal(on.store.list(a.addrKey, 0, 10).messages.length, 3);
  assert.equal(again.drawersLeft(), true);
});

test('the sweep goes by small turns, skips a mailbox whose key is not known and takes large mail whole', async () => {
  const [a, unknown] = [alias(), alias()];
  const s = setup([a]);
  const large = randomBytes(1_900_000).toString('base64').slice(0, 2_000_000);
  s.put(a, large, T0);
  for (let n = 0; n < 30; n++) s.put(a, 'y'.repeat(60_000), T0 + 60);
  s.put(unknown, 'kept in the list', T0);
  let turns = 0;
  let done = false;
  const count = () => {
    if (done) return;
    turns += 1;
    setImmediate(count);
  };
  setImmediate(count);
  await s.sweep(T0 + 8 * DAY);
  done = true;
  assert.ok(turns >= 3, `others were served meanwhile (${turns})`);
  assert.equal(s.store.list(a.addrKey, 0, 100).messages.length, 0);
  assert.equal(s.store.list(unknown.addrKey, 0, 100).messages.length, 1);
  const mails = s.all(a, T0 + 8 * DAY);
  assert.equal(mails.length, 31);
  assert.equal(mails[0]!.text, large);
});

test('without the key of its mailbox, mail stays in the list as it came and goes to the drawer once the key is there', async () => {
  const a = alias();
  const b = alias();
  const { db, store, drawer, directory, kemKeys, sweep, put, all } = setup([a, b], openDatabase(MEMORY), {}, [b]);
  put(a, 'waits', T0);
  put(b, 'moves', T0);
  const [listed] = store.list(a.addrKey, 0, 10).messages;
  await sweep(T0 + 8 * DAY);
  assert.deepEqual(store.list(a.addrKey, 0, 10).messages, [listed], 'the same row');
  assert.deepEqual([drawer.newest(a.addrKey, T0 + 8 * DAY), rows(db, 'undownloaded')], [undefined, 1]);
  assert.deepEqual(all(b, T0 + 8 * DAY).map((m) => m.text), ['moves'], 'one without a key does not stop the others');
  assert.equal(kemKeys.put(directory.box(a.entry.addrKey)!, a.kemKey), 'stored');
  await sweep(T0 + 8 * DAY + 3600);
  assert.equal(store.list(a.addrKey, 0, 10).messages.length, 0);
  assert.deepEqual(all(a, T0 + 8 * DAY + 3600).map((m) => [m.id, m.text]), [[listed!.id, 'waits']]);
});

test('a tranche fills the 64 KiB envelope exactly', () => {
  assert.equal(TRANCHE_BYTES, 62 + 65_536);
  assert.equal(TRANCHE_DATA_BYTES, 64_415, '1108 bytes fewer than with version 1');
  assert.equal(envelopeLengthForV2(TRANCHE_DATA_BYTES + 9 + 1), 62 + 131_072, 'one byte more would not fit');
});

test('with rounds, held mail is followed from its round on', async () => {
  const { db, store, sweep, all, a } = setup();
  const held = new HeldMailboxes(db, store);
  held.deliver([{ addrKey: a.addrKey, envelope: sealTo(a, 'held') }], T0);
  assert.equal(rows(db, 'undownloaded'), 0);
  held.flush(T0 + 300);
  await sweep(T0 + 8 * DAY);
  assert.deepEqual(all(a, T0 + 8 * DAY).map((m) => [m.text, m.receivedAt]), [['held', T0 + 300]]);
});

test('a full drawer refuses new mail like a full mailbox', async () => {
  const { store, sweep, put, a } = setup([alias()], openDatabase(MEMORY), { quotaBytes: TRANCHE_BYTES + 5000 });
  put(a, 'x', T0);
  await sweep(T0 + 8 * DAY);
  put(a, 'fits', T0 + 8 * DAY);
  assert.equal(store.hasRoomFor(a.addrKey, 4158), false);
  assert.throws(() => put(a, 'does not', T0 + 8 * DAY), QuotaExceeded);
});

test('startDrawer sweeps at once and again, and stops', async () => {
  const { drawer, kemKeyOf, put, a } = setup();
  put(a, 'x', T0);
  let ms = T0 * 1000;
  const stop = startDrawer({ drawer, kemKeyOf, now: () => ms, log: silentLogger, everyMs: 5 });
  ms += 8 * DAY * 1000;
  for (let n = 0; n < 200 && !drawer.newest(a.addrKey, T0 + 8 * DAY); n++) await new Promise((resolve) => setTimeout(resolve, 5));
  assert.ok(drawer.newest(a.addrKey, T0 + 8 * DAY));
  stop();
});

// ---------- The term of the mailbox list ----------

/** Sweeps once a day from `from` to `to` (both included), as a server that is always on does more often. */
async function daily(sweep: (seconds: number) => Promise<void>, from: number, to: number) {
  for (let at = from; at < to; at += DAY) await sweep(at);
  await sweep(to);
}
const texts = (s: ReturnType<typeof setup>) =>
  s.store.list(s.a.addrKey, 0, 100).messages.map(({ id }) => openedBy(s.a, s.store.get(s.a.addrKey, id)!).toString());

test('mail of the list goes 60 days after it arrived, downloaded or not, and not a second before; nothing of it is left', async () => {
  const s = setup([alias()]);
  const unknown = alias(); // no key known: its mail never goes to the drawer and waits in the list
  await s.sweep(T0 - 60 * DAY);
  await daily(s.sweep, T0 - 59 * DAY, T0);
  const at = T0 + 3600 + 59; // stored as T0 + 3600: the rounding never takes a second from it
  s.put(s.a, 'downloaded', at, 'smtp');
  s.put(unknown, 'never downloaded', at);
  s.put(s.a, 'later', at + 60);
  const [first] = s.store.list(s.a.addrKey, 0, 10).messages;
  s.store.setRead(s.a.addrKey, [first!.id], []);
  assert.deepEqual(texts(s), ['downloaded', 'later']);
  await daily(s.sweep, T0 + DAY, at + 60 * DAY);
  assert.deepEqual(texts(s), ['downloaded', 'later']);
  assert.equal(s.store.list(unknown.addrKey, 0, 10).messages.length, 1);
  assert.equal(rows(s.db, 'undownloaded'), 1);
  await s.sweep(at + 60 * DAY + 1);
  assert.deepEqual(texts(s), ['later']);
  assert.deepEqual(s.store.list(unknown.addrKey, 0, 10), { messages: [], next: 0 });
  assert.equal(rows(s.db, 'undownloaded'), 0);
  assert.equal(s.store.usedBytes(unknown.addrKey), 0, 'the quota is free again');
  assert.equal(s.store.get(s.a.addrKey, first!.id), undefined);
  assert.equal(s.store.setRead(s.a.addrKey, [first!.id], []) + s.store.delete(s.a.addrKey, [first!.id]), 0, 'late marks and deletions are harmless');
  // The app's cursor stays good: no `seq` is given again, not even in a mailbox left empty.
  s.put(unknown, 'new', at + 61 * DAY);
  assert.equal(s.store.list(unknown.addrKey, 1, 10).messages.length, 1);
});

test('mail from before the switch has 60 days from the moment it was on, across restarts', async (t) => {
  const file = path.join(tempDir(t), 'mail.sqlite');
  const a = alias();
  let db = openDatabase(file);
  const off = new MailboxStore(db);
  off.deliver([{ addrKey: a.addrKey, envelope: sealTo(a, 'old') }], T0 - 400 * DAY);
  const on = T0 + 1234;
  for (let day = 0; day < 60; day += 1) { // a restart every day
    db.close();
    db = openDatabase(file);
    const s = setup([a], db);
    await s.sweep(on + day * DAY);
    if (day === 30) s.put(a, 'new', on + day * DAY);
  }
  db.close();
  const s = setup([a], openDatabase(file));
  t.after(() => s.db.close());
  await s.sweep(on + 60 * DAY - 1);
  assert.equal(s.store.list(a.addrKey, 0, 10).messages.length, 1);
  assert.deepEqual(texts(s), ['old']);
  await s.sweep(on + 60 * DAY);
  assert.deepEqual([texts(s), s.all(a, on + 60 * DAY).map((m) => m.text)], [[], ['new']]);
});

test('off, nothing expires, also where it was on; on again after more than a day, everything stored has 60 days from then', async () => {
  const db = openDatabase(MEMORY);
  const a = alias();
  const s = setup([a], db);
  s.put(a, 'in the drawer', T0);
  s.put(a, 'downloaded', T0 + 60);
  s.store.get(a.addrKey, s.store.list(a.addrKey, 0, 10).messages[1]!.id);
  await daily(s.sweep, T0, T0 + 50 * DAY);
  const off = new MailboxStore(db); // and no sweep
  assert.deepEqual([off.list(a.addrKey, 0, 10).messages.length, off.drawersLeft()], [1, true]);
  const again = T0 + 300 * DAY;
  const back = setup([a], db);
  await daily(back.sweep, again, again + 60 * DAY - 1);
  assert.deepEqual(texts(back), ['downloaded']);
  assert.deepEqual(back.all(a, again + 60 * DAY - 1).map((m) => m.text), ['in the drawer'], 'nobody could get it while off');
  await back.sweep(again + 60 * DAY);
  assert.deepEqual([rows(db, 'message'), rows(db, 'drawer_tranche')], [0, 0]);
});

test('off for a moment, or a restart of less than a day, does not start the 60 days again', async () => {
  const db = openDatabase(MEMORY);
  const a = alias();
  const s = setup([a], db);
  s.put(a, 'x', T0);
  s.store.get(a.addrKey, s.store.list(a.addrKey, 0, 10).messages[0]!.id);
  await daily(s.sweep, T0, T0 + 59 * DAY);
  new MailboxStore(db);
  const back = setup([a], db);
  await back.sweep(T0 + 60 * DAY);
  assert.equal(rows(db, 'message'), 1, 'it may have come up to a minute after T0');
  await back.sweep(T0 + 60 * DAY + 60);
  assert.equal(rows(db, 'message'), 0);
});

test('a clock that jumps ahead deletes nothing, in the list or the drawer, and set right again the 60 days start anew', async () => {
  const s = setup();
  s.put(s.a, 'drawer', T0);
  s.put(s.a, 'list', T0 + 60);
  s.store.get(s.a.addrKey, s.store.list(s.a.addrKey, 0, 10).messages[1]!.id);
  await daily(s.sweep, T0 - 60 * DAY, T0 + 20 * DAY);
  const ahead = T0 + 4000 * DAY;
  await daily(s.sweep, ahead, ahead + 3 * DAY);
  assert.deepEqual([texts(s), rows(s.db, 'drawer_tranche')], [['list'], 1]);
  const right = T0 + 24 * DAY;
  await daily(s.sweep, right, right + 60 * DAY - 1);
  assert.deepEqual([texts(s), s.all(s.a, right + 60 * DAY - 1).length], [['list'], 1]);
  await s.sweep(right + 60 * DAY);
  assert.deepEqual([rows(s.db, 'message'), rows(s.db, 'drawer_tranche')], [0, 0]);
});

test('a lot of mail expires by small turns, and a stop in the middle leaves the rest for the next sweep', async () => {
  const s = setup();
  await daily(s.sweep, T0 - 60 * DAY, T0);
  const envelope = sealTo(s.a, 'x');
  const large = sealTo(s.a, randomBytes(1_000_000).toString('hex'));
  s.store.deliver((function* () {
    for (let box = 0; box < 400; box++) {
      const addrKey = randomBytes(32);
      for (let n = 0; n < 50; n++) yield { addrKey, envelope };
    }
    for (let n = 0; n < 3; n++) yield { addrKey: s.a.addrKey, envelope: large };
  })(), T0);
  s.db.exec('DELETE FROM undownloaded'); // all downloaded
  await daily(s.sweep, T0 + DAY, T0 + 60 * DAY);
  const at = T0 + 60 * DAY + 60;
  const any = { messages: 1000, bytes: Infinity, ms: Infinity };
  assert.equal(s.drawer.expire(at, { ...any, messages: 50 }), 50);
  assert.equal(s.drawer.expire(at, { ...any, bytes: 10 * envelope.length }), 10);
  assert.equal(s.drawer.expire(at, { ...any, ms: 0 }), 1);
  const left = rows(s.db, 'message');
  let asked = 0;
  await sweepDrawers({ drawer: s.drawer, kemKeyOf: () => undefined, now: () => at * 1000, log: silentLogger }, () => (asked += 1) > 10);
  assert.ok(rows(s.db, 'message') > 0 && rows(s.db, 'message') < left);
  let turns = 0;
  let done = false;
  const count = () => {
    turns += 1;
    if (!done) setImmediate(count);
  };
  setImmediate(count);
  await s.sweep(at);
  done = true;
  assert.equal(rows(s.db, 'message'), 0);
  assert.ok(turns >= 300, `others were served meanwhile (${turns})`);
});

// ---------- The routes ----------

type Answer = { status: number; body: Buffer; json(): any };

async function api(t: import('node:test').TestContext, s: ReturnType<typeof setup>, on: boolean) {
  const clock = { s: T0 };
  const server = createApiServer({
    hosts: () => [HOST], directory: s.directory, store: s.store, nonceStore: new MemoryNonceStore(T0 - 10_000), log: silentLogger,
    now: () => clock.s * 1000, limits: { newAddressWaitMs: 0 }, ...(on && { drawer: s.drawer }),
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }));
  const { port } = server.address() as AddressInfo;
  const call = (who: TestAddress, rest: string, method = 'GET', signer = who) => new Promise<Answer>((resolve, reject) => {
    const target = `/v1/box/${who.entry.addrKey}${rest}`;
    const request: MailboxRequest = { host: HOST, version: 1, method, path: target, addrKey: who.addrKey, timestamp: clock.s, nonce: new Uint8Array(randomBytes(16)) };
    const headers = encodeAuthHeaders({ timestamp: request.timestamp, nonce: request.nonce, signature: signRequest(signer.authSecretKey, request) });
    http.request({ host: '127.0.0.1', port, path: target, method, headers, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => resolve({ status: res.statusCode!, body: Buffer.concat(chunks), json: () => JSON.parse(Buffer.concat(chunks).toString()) }));
    }).on('error', reject).end();
  });
  return { clock, call };
}

test('routes: the listing tells of the drawer; its tranches are read in runs and confirmed by name, only by the owner', async (t) => {
  const [a, other] = [alias(), alias()];
  const s = setup([a, other]);
  const { clock, call } = await api(t, s, true);
  for (let n = 0; n < 20; n++) s.put(a, `${n}:${'z'.repeat(60_000)}`, T0);
  assert.equal('drawer' in (await call(a, '/messages')).json(), false);
  clock.s = T0 + 8 * DAY;
  await s.sweep(clock.s);
  const list = (await call(a, '/messages')).json();
  const { tranches } = (await call(a, '/drawer')).json() as { tranches: string[] };
  assert.deepEqual([list.messages, list.drawer], [[], tranches.at(-1)]);
  assert.ok(tranches.length > DRAWER_READ, `${tranches.length}`);
  const run = await call(a, `/drawer/${tranches[0]}`);
  assert.equal(run.body.length, DRAWER_READ * (16 + TRANCHE_BYTES));
  const rest = await call(a, `/drawer/${tranches[DRAWER_READ]}`);
  const pieces = Buffer.concat([run.body, rest.body]);
  const got: Uint8Array[] = [];
  for (let at = 0; at < pieces.length; at += 16 + TRANCHE_BYTES) {
    assert.equal(pieces.subarray(at, at + 16).toString('hex'), tranches[got.length]);
    got.push(new Uint8Array(pieces.subarray(at + 16, at + 16 + TRANCHE_BYTES)));
  }
  assert.deepEqual(unpack(a, got).map((m) => m.text.split(':')[0]), Array.from({ length: 20 }, (_, n) => String(n)));

  assert.equal((await call(other, `/drawer/${tranches[0]}`)).status, 404, "another's");
  assert.equal((await call(a, '/drawer', 'GET', other)).status, 401);
  const taken = `/drawer/taken?ids=${tranches.slice(0, 3).join('')}`;
  assert.equal((await call(a, taken, 'GET')).status, 405);
  assert.equal((await call(a, taken, 'POST', other)).status, 401);
  assert.equal((await call(other, taken, 'POST')).status, 200, 'names nothing of its own');
  assert.equal((await call(a, '/drawer')).json().tranches.length, tranches.length);
  assert.deepEqual((await call(a, taken, 'POST')).json(), { status: 'deleted' });
  assert.equal((await call(a, taken, 'POST')).status, 200);
  assert.deepEqual((await call(a, '/drawer')).json().tranches, tranches.slice(3));
  assert.equal((await call(a, `/drawer/${tranches[0]}`)).status, 404);
});

test('routes: only exactly these paths, and none with the switch off', async (t) => {
  const [key, id] = ['ab'.repeat(32), 'cd'.repeat(16)];
  assert.deepEqual(parseRoute(`/v1/box/${key}/drawer`), { kind: 'drawer', addrKey: key });
  assert.deepEqual(parseRoute(`/v1/box/${key}/drawer/${id}`), { kind: 'tranches', addrKey: key, id });
  assert.deepEqual(parseRoute(`/v1/box/${key}/drawer/taken?ids=${id}`), { kind: 'taken', addrKey: key, ids: [id] });
  const many = (n: number) => Array.from({ length: n }, () => randomBytes(16).toString('hex')).join('');
  assert.equal((parseRoute(`/v1/box/${key}/drawer/taken?ids=${many(MAX_TAKEN)}`) as { ids: string[] }).ids.length, MAX_TAKEN);
  for (const bad of ['/drawer/', '/drawer?x', '/drawer/taken', '/drawer/taken?ids=', `/drawer/taken?ids=${id}${id}`, `/drawer/taken?ids=${many(MAX_TAKEN + 1)}`, `/drawer/${id}/`, `/drawer/${id.toUpperCase()}`]) {
    assert.equal(parseRoute(`/v1/box/${key}${bad}`), undefined, bad);
  }
  const s = setup();
  const { clock, call } = await api(t, s, false);
  s.put(s.a, 'x', T0);
  clock.s += 8 * DAY;
  await s.sweep(clock.s);
  assert.deepEqual((await call(s.a, '/messages')).json(), { messages: [], next: 0 });
  for (const [rest, method] of [['/drawer', 'GET'], [`/drawer/${id}`, 'GET'], [`/drawer/taken?ids=${id}`, 'POST']] as const) assert.equal((await call(s.a, rest, method)).status, 404);
});
