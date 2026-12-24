import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { envelopeLengthForV2 } from '@nightmail/core-ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';
import {
  DEFAULT_MAILBOX_QUOTA_BYTES, MAX_DELETES, MAX_READ_MARKS, MailboxStore, QuotaExceeded, RECEIVED_AT_GRANULARITY_SECONDS,
} from '../src/mailbox/store.ts';

const SMALL = envelopeLengthForV2(10); // 62 + 4096
const key = (byte: number) => new Uint8Array(32).fill(byte);
const envelope = (length = SMALL, fill = 1) => new Uint8Array(length).fill(fill);
const NOW = 1_794_873_600; // multiple of 3600

function storeWith(options: { quotaBytes?: number; ids?: Uint8Array[] } = {}) {
  let n = 0;
  const randomId = options.ids ? () => options.ids![n++]! : undefined;
  return new MailboxStore(openDatabase(MEMORY), {
    ...(options.quotaBytes !== undefined && { quotaBytes: options.quotaBytes }), ...(randomId && { randomId }),
  });
}

test('stores the envelope as is and returns it only to its box', () => {
  const store = storeWith();
  const sealed = envelope(SMALL, 7);
  store.deliver([{ addrKey: key(1), envelope: sealed }], NOW);
  const [message] = store.list(key(1), 0, 10).messages;
  assert.ok(message);
  assert.deepEqual(store.get(key(1), message.id), sealed);
  assert.equal(store.get(key(2), message.id), undefined, 'the id from another box does not work');
  assert.equal(store.get(key(1), 'ff'.repeat(16)), undefined);
  assert.deepEqual(store.list(key(2), 0, 10), { messages: [], next: 0 });
});

test('envelopeSize: the envelope length without reading it, only in its box', () => {
  const store = storeWith();
  store.deliver([{ addrKey: key(1), envelope: envelope(SMALL) }], NOW);
  const [message] = store.list(key(1), 0, 10).messages;
  assert.equal(store.envelopeSize(key(1), message!.id), SMALL);
  assert.equal(store.envelopeSize(key(2), message!.id), undefined);
  assert.equal(store.envelopeSize(key(1), 'ff'.repeat(16)), undefined);
  assert.equal(store.envelopeSize(key(1), 'no-es-hex'), undefined);
});

test('the list gives a random 16-byte id, bucketed size and rounded date, never the envelope', () => {
  const store = storeWith();
  store.deliver([{ addrKey: key(1), envelope: envelope(envelopeLengthForV2(5000)) }], NOW + 59);
  const { messages, next } = store.list(key(1), 0, 10);
  assert.equal(next, 1);
  assert.equal(messages.length, 1);
  assert.deepEqual(Object.keys(messages[0]!).sort(), ['id', 'receivedAt', 'size']);
  assert.match(messages[0]!.id, /^[0-9a-f]{32}$/);
  assert.equal(messages[0]!.size, 8192, 'the bucket, not the envelope length');
  assert.equal(messages[0]!.receivedAt, NOW, 'rounded down to the minute');
  assert.equal(RECEIVED_AT_GRANULARITY_SECONDS, 60);
});

test('a date on an exact minute does not change and one second earlier falls in the previous minute', () => {
  const store = storeWith();
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW - 1);
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW + 59);
  assert.deepEqual(store.list(key(1), 0, 10).messages.map((m) => m.receivedAt), [NOW - 60, NOW]);
});

test('a clock that steps back over the edge of a minute does not store under the minute already over; one further back is followed', () => {
  const store = storeWith();
  for (const at of [NOW, NOW - 1, NOW - 61, NOW + 5]) store.deliver([{ addrKey: key(1), envelope: envelope() }], at);
  assert.deepEqual(store.list(key(1), 0, 10).messages.map((m) => m.receivedAt), [NOW, NOW, NOW - 120, NOW]);
});

test('the ids are distinct and do not come from a counter', () => {
  const store = storeWith();
  for (let i = 0; i < 20; i++) store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  const ids = store.list(key(1), 0, 100).messages.map((m) => m.id);
  assert.equal(new Set(ids).size, 20);
  assert.notDeepEqual(ids, [...ids].sort(), 'they are not in ascending order');
});

test('since is a per-box cursor: returns what comes after, in arrival order, in pages', () => {
  const store = storeWith();
  for (let i = 1; i <= 5; i++) store.deliver([{ addrKey: key(1), envelope: envelope(SMALL, i) }], NOW);
  store.deliver([{ addrKey: key(2), envelope: envelope(SMALL, 9) }], NOW);
  const first = store.list(key(1), 0, 2);
  assert.equal(first.messages.length, 2);
  assert.equal(first.next, 2);
  const second = store.list(key(1), first.next, 2);
  assert.equal(second.next, 4);
  const third = store.list(key(1), second.next, 2);
  assert.equal(third.messages.length, 1);
  assert.equal(third.next, 5);
  assert.deepEqual(store.list(key(1), third.next, 2), { messages: [], next: 5 }, 'with nothing new, the cursor does not move');
  const all = [...first.messages, ...second.messages, ...third.messages];
  assert.deepEqual(all.map((m) => store.get(key(1), m.id)![0]), [1, 2, 3, 4, 5]);
  assert.equal(store.list(key(2), 0, 10).next, 1, 'each box numbers on its own');
});

test('per-box quota counted by envelope size: fits up to the exact limit and not one byte more', () => {
  const store = storeWith({ quotaBytes: 2 * SMALL });
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  assert.equal(store.usedBytes(key(1)), SMALL);
  assert.equal(store.hasRoomFor(key(1), SMALL), true);
  assert.equal(store.hasRoomFor(key(1), SMALL + 1), false);
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  assert.equal(store.usedBytes(key(1)), 2 * SMALL);
  assert.throws(() => store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW), QuotaExceeded);
  assert.equal(store.list(key(1), 0, 10).messages.length, 2);
  assert.equal(store.hasRoomFor(key(2), 2 * SMALL), true, 'the quota is per box');
  store.deliver([{ addrKey: key(2), envelope: envelope() }], NOW);
});

test('a delivery to several boxes is all or nothing', () => {
  const store = storeWith({ quotaBytes: SMALL });
  store.deliver([{ addrKey: key(2), envelope: envelope() }], NOW); // slot 2 is now full
  assert.throws(
    () => store.deliver([{ addrKey: key(1), envelope: envelope() }, { addrKey: key(2), envelope: envelope() }], NOW),
    QuotaExceeded,
  );
  assert.equal(store.usedBytes(key(1)), 0, 'box 1 was rolled back');
  store.deliver([{ addrKey: key(1), envelope: envelope() }, { addrKey: key(3), envelope: envelope() }], NOW);
  assert.equal(store.usedBytes(key(1)), SMALL);
  assert.equal(store.usedBytes(key(3)), SMALL);
});

test('two deliveries to the same box in a single call both count toward the quota', () => {
  const store = storeWith({ quotaBytes: SMALL });
  const twice = [{ addrKey: key(1), envelope: envelope() }, { addrKey: key(1), envelope: envelope() }];
  assert.throws(() => store.deliver(twice, NOW), QuotaExceeded);
  assert.equal(store.usedBytes(key(1)), 0);
});

test('deliveries are consumed one at a time (sealing can happen on the fly)', () => {
  const store = storeWith();
  const order: string[] = [];
  function* lazy() {
    for (const byte of [1, 2]) {
      order.push(`sella ${byte}`);
      yield { addrKey: key(byte), envelope: envelope() };
      order.push(`guardado ${byte} (${store.usedBytes(key(byte))})`);
    }
  }
  store.deliver(lazy(), NOW);
  assert.deepEqual(order, ['sella 1', `guardado 1 (${SMALL})`, 'sella 2', `guardado 2 (${SMALL})`]);
});

test('a repeated id (should not happen) fails and leaves nothing half done', () => {
  const same = new Uint8Array(16).fill(5);
  const store = storeWith({ ids: [same, new Uint8Array(16).fill(6), same] });
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  assert.throws(() => store.deliver([{ addrKey: key(2), envelope: envelope() }, { addrKey: key(1), envelope: envelope() }], NOW));
  assert.equal(store.usedBytes(key(2)), 0);
  assert.equal(store.list(key(1), 0, 10).messages.length, 1);
});

test('rejects malformed keys, ids, cursors and envelopes', () => {
  const store = storeWith();
  assert.throws(() => store.deliver([{ addrKey: new Uint8Array(31), envelope: envelope() }], NOW), RangeError);
  assert.throws(() => store.deliver([{ addrKey: key(1), envelope: new Uint8Array(100) }], NOW), RangeError, 'not a bucket');
  assert.equal(store.usedBytes(key(1)), 0);
  assert.equal(store.get(key(1), 'XYZ'), undefined);
  assert.equal(store.get(key(1), 'AB'.repeat(16)), undefined, 'uppercase hex is not an id');
  assert.throws(() => store.list(key(1), -1, 10), RangeError);
  assert.throws(() => store.list(key(1), 0.5, 10), RangeError);
  assert.throws(() => store.list(key(1), 0, 0), RangeError);
});

test('a zero quota lets nothing in (not mistaken for "unset")', () => {
  const store = storeWith({ quotaBytes: 0 });
  assert.equal(store.hasRoomFor(key(1), 1), false);
  assert.throws(() => store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW), QuotaExceeded);
});

test('the default quota is 300 MiB', () => {
  assert.equal(DEFAULT_MAILBOX_QUOTA_BYTES, 300 * 1024 * 1024);
  const store = storeWith();
  assert.equal(store.hasRoomFor(key(1), DEFAULT_MAILBOX_QUOTA_BYTES), true);
  assert.equal(store.hasRoomFor(key(1), DEFAULT_MAILBOX_QUOTA_BYTES + 1), false);
});

test('on disk: file 0600 in directory 0700, and a 32 MiB envelope survives close and reopen', () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'nightmail-store-'));
  try {
    const file = path.join(dir, 'server', 'mail.sqlite');
    const big = envelope(envelopeLengthForV2(25 * 1024 * 1024), 3);
    let db = openDatabase(file);
    new MailboxStore(db).deliver([{ addrKey: key(1), envelope: big }], NOW);
    db.close();
    assert.equal(statSync(file).mode & 0o777, 0o600);
    assert.equal(statSync(path.dirname(file)).mode & 0o777, 0o700);
    db = openDatabase(file);
    const store = new MailboxStore(db);
    const [message] = store.list(key(1), 0, 10).messages;
    assert.equal(message!.size, 33_554_432);
    const read = store.get(key(1), message!.id)!;
    assert.equal(read.length, big.length);
    assert.ok(read.every((byte) => byte === 3));
    db.close();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('read marks: unset until the owner says, then read or unread, only in its own box', () => {
  const store = storeWith();
  for (let i = 0; i < 3; i++) store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  store.deliver([{ addrKey: key(2), envelope: envelope() }], NOW);
  const [a, b, c] = store.list(key(1), 0, 10).messages.map((m) => m.id);
  const [other] = store.list(key(2), 0, 10).messages.map((m) => m.id);
  assert.equal(store.setRead(key(1), [a!, b!, other!], [c!]), 3, 'the id from another box is not found');
  assert.deepEqual(store.list(key(1), 0, 10).messages.map((m) => m.read), [true, true, false]);
  assert.deepEqual(Object.keys(store.list(key(2), 0, 10).messages[0]!).sort(), ['id', 'receivedAt', 'size'], 'still unset');
  assert.equal(store.setRead(key(1), [], [a!]), 1);
  assert.deepEqual(store.list(key(1), 0, 10).messages.map((m) => m.read), [false, true, false]);
  assert.equal(store.setRead(key(1), ['ff'.repeat(16)], []), 0);
});

test('read marks: at most MAX_READ_MARKS ids, none twice, all hex; a bad call changes nothing', () => {
  const store = storeWith();
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  const [id] = store.list(key(1), 0, 10).messages.map((m) => m.id);
  assert.equal(MAX_READ_MARKS, 60);
  const many = Array.from({ length: MAX_READ_MARKS }, (_, i) => i.toString(16).padStart(32, '0'));
  assert.equal(store.setRead(key(1), many, []), 0);
  assert.throws(() => store.setRead(key(1), [...many, id!], []), RangeError);
  assert.throws(() => store.setRead(key(1), [id!], [id!]), RangeError);
  assert.throws(() => store.setRead(key(1), [id!.toUpperCase()], []), RangeError);
  assert.throws(() => store.setRead(new Uint8Array(31), [id!], []), RangeError);
  assert.equal(store.list(key(1), 0, 10).messages[0]!.read, undefined);
});

test('a database made before read marks gets the column, with every message unset', () => {
  const db = openDatabase(MEMORY);
  db.exec(`CREATE TABLE message (
    addr_key BLOB NOT NULL CHECK (length(addr_key) = 32), seq INTEGER NOT NULL, id BLOB NOT NULL UNIQUE CHECK (length(id) = 16),
    received_at INTEGER NOT NULL, size INTEGER NOT NULL, envelope BLOB NOT NULL, PRIMARY KEY (addr_key, seq)
  ) WITHOUT ROWID, STRICT;`);
  db.prepare('INSERT INTO message VALUES (?, 1, ?, ?, ?, ?)').run(key(1), new Uint8Array(16).fill(9), NOW, SMALL, envelope());
  const store = new MailboxStore(db);
  const [message] = store.list(key(1), 0, 10).messages;
  assert.equal(message!.read, undefined);
  assert.equal(store.setRead(key(1), [message!.id], []), 1);
  assert.equal(store.list(key(1), 0, 10).messages[0]!.read, true);
  assert.doesNotThrow(() => new MailboxStore(db), 'opening it again adds nothing twice');
});

const ids = (store: MailboxStore, box: number) => store.list(key(box), 0, 100).messages.map((m) => m.id);
const seqs = (db: ReturnType<typeof openDatabase>, box: number) =>
  (db.prepare('SELECT seq FROM message WHERE addr_key = ? ORDER BY seq').all(key(box)) as { seq: number }[]).map((r) => r.seq);

test('delete: only in its own box, unknown ids ignored, the bytes stop counting toward the quota', () => {
  const store = storeWith({ quotaBytes: 2 * SMALL });
  for (let i = 1; i <= 2; i++) store.deliver([{ addrKey: key(1), envelope: envelope(SMALL, i) }], NOW);
  store.deliver([{ addrKey: key(2), envelope: envelope() }], NOW);
  const [a, b] = ids(store, 1);
  const [other] = ids(store, 2);
  assert.throws(() => store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW), QuotaExceeded, 'full');
  assert.equal(store.delete(key(1), [a!, other!, 'ff'.repeat(16)]), 1, 'the id from another box and an unknown id are ignored');
  assert.deepEqual(ids(store, 1), [b]);
  assert.equal(store.get(key(1), a!), undefined);
  assert.deepEqual(ids(store, 2), [other], 'the other box is untouched');
  assert.equal(store.usedBytes(key(1)), SMALL, 'quota freed at once');
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  assert.equal(store.delete(key(1), [a!]), 0, 'a repeat finds nothing');
  assert.equal(store.delete(key(1), []), 0);
});

test('delete: at most MAX_DELETES ids, none twice, all hex; a bad call deletes nothing', () => {
  const store = storeWith();
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  const [id] = ids(store, 1);
  assert.equal(MAX_DELETES, 60);
  const many = Array.from({ length: MAX_DELETES }, (_, i) => i.toString(16).padStart(32, '0'));
  assert.equal(store.delete(key(1), many), 0);
  assert.throws(() => store.delete(key(1), [...many, id!]), RangeError);
  assert.throws(() => store.delete(key(1), [id!, id!]), RangeError);
  assert.throws(() => store.delete(key(1), [id!, id!.toUpperCase()]), RangeError);
  assert.throws(() => store.delete(new Uint8Array(31), [id!]), RangeError);
  assert.deepEqual(ids(store, 1), [id]);
});

test('a deleted seq is never given again: the next message gets a higher one and a cursor past it lists it', () => {
  const db = openDatabase(MEMORY);
  const store = new MailboxStore(db);
  for (let i = 0; i < 3; i++) store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  const [, , newest] = ids(store, 1);
  store.delete(key(1), [newest!]);
  store.deliver([{ addrKey: key(1), envelope: envelope(SMALL, 4) }], NOW);
  assert.deepEqual(seqs(db, 1), [1, 2, 4]);
  const page = store.list(key(1), 3, 10);
  assert.equal(page.messages.length, 1, 'a client whose cursor was 3 still sees it');
  assert.equal(store.get(key(1), page.messages[0]!.id)![0], 4);
  assert.equal(page.next, 4);
  for (const id of ids(store, 1)) store.delete(key(1), [id]);
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  assert.deepEqual(seqs(db, 1), [5], 'also when the box was emptied');
  new MailboxStore(db).deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  assert.deepEqual(seqs(db, 1), [5, 6], 'and after opening the store again');
});

/** A database as the server before `mailbox_seq` left it: box 1 with seq 1..3, box 2 with seq 1..2. */
function legacyDatabase() {
  const db = openDatabase(MEMORY);
  db.exec(`CREATE TABLE message (
    addr_key BLOB NOT NULL CHECK (length(addr_key) = 32), seq INTEGER NOT NULL, id BLOB NOT NULL UNIQUE CHECK (length(id) = 16),
    received_at INTEGER NOT NULL, size INTEGER NOT NULL, envelope BLOB NOT NULL, is_read INTEGER CHECK (is_read IN (0, 1)),
    PRIMARY KEY (addr_key, seq)
  ) WITHOUT ROWID, STRICT;`);
  const insert = db.prepare('INSERT INTO message VALUES (?, ?, ?, ?, ?, ?, NULL)');
  let n = 0;
  for (const [box, count] of [[1, 3], [2, 2]] as const) {
    for (let seq = 1; seq <= count; seq++) insert.run(key(box), seq, new Uint8Array(16).fill(++n), NOW, SMALL, envelope());
  }
  return db;
}

test('an old database: every box gets its last seq when the store opens, so deleting the newest before any delivery still never reuses it (F2)', () => {
  const db = legacyDatabase();
  const store = new MailboxStore(db);
  const rows = db.prepare('SELECT addr_key, last FROM mailbox_seq ORDER BY addr_key').all() as { addr_key: Uint8Array; last: number }[];
  assert.deepEqual(rows.map((r) => [r.addr_key[0], r.last]), [[1, 3], [2, 2]], 'every box, also those that receive nothing after');
  const newest = '03'.repeat(16);
  assert.equal(store.delete(key(1), [newest]), 1);
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  assert.deepEqual(seqs(db, 1), [1, 2, 4]);
  assert.equal(store.list(key(1), 3, 10).messages.length, 1);
  store.deliver([{ addrKey: key(2), envelope: envelope() }], NOW);
  assert.deepEqual(seqs(db, 2), [1, 2, 3]);
  assert.doesNotThrow(() => new MailboxStore(db), 'opening it again changes nothing');
  assert.deepEqual((db.prepare('SELECT last FROM mailbox_seq ORDER BY addr_key').all() as { last: number }[]).map((r) => r.last), [4, 3]);
});

test('messages an older server stored after mailbox_seq existed: the next open catches up, never goes back', () => {
  const db = openDatabase(MEMORY);
  new MailboxStore(db).deliver([{ addrKey: key(1), envelope: envelope() }], NOW); // last = 1
  db.prepare('INSERT INTO message VALUES (?, 7, ?, ?, ?, ?, NULL, NULL)').run(key(1), new Uint8Array(16).fill(9), NOW, SMALL, envelope());
  const store = new MailboxStore(db);
  store.delete(key(1), ['09'.repeat(16)]);
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  assert.deepEqual(seqs(db, 1), [1, 8]);
  new MailboxStore(db);
  assert.equal((db.prepare('SELECT last FROM mailbox_seq').get() as { last: number }).last, 8, 'a lower max(seq) does not lower it');
});

test('a failed delivery gives its seq back', () => {
  const store = storeWith({ quotaBytes: SMALL });
  store.deliver([{ addrKey: key(2), envelope: envelope() }], NOW);
  assert.throws(() => store.deliver([{ addrKey: key(1), envelope: envelope() }, { addrKey: key(2), envelope: envelope() }], NOW), QuotaExceeded);
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  assert.equal(store.list(key(1), 0, 10).next, 1);
});

test('secure_delete is on, so deleted envelopes are overwritten in the file', () => {
  const db = openDatabase(MEMORY);
  new MailboxStore(db);
  assert.deepEqual({ ...(db.prepare('PRAGMA secure_delete').get() as object) }, { secure_delete: 1 });
});

test('on disk: a deleted envelope is gone from the file after a checkpoint, without VACUUM', () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'nightmail-store-'));
  try {
    const file = path.join(dir, 'mail.sqlite');
    const db = openDatabase(file);
    const store = new MailboxStore(db);
    store.deliver([{ addrKey: key(1), envelope: envelope(envelopeLengthForV2(20_000), 0xa7) }], NOW);
    store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW); // keeps the file from shrinking to nothing
    db.exec('PRAGMA wal_checkpoint(TRUNCATE)');
    const marker = Buffer.alloc(256, 0xa7);
    assert.ok(readFileSync(file).includes(marker), 'the envelope is in the file');
    store.delete(key(1), [ids(store, 1)[0]!]);
    db.exec('PRAGMA wal_checkpoint(TRUNCATE)');
    assert.ok(!readFileSync(file).includes(marker), 'overwritten, not left in free pages');
    db.close();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('origin: only mail the SMTP intake stored is listed as smtp, and an old database gets the column empty', () => {
  const db = legacyDatabase();
  const store = new MailboxStore(db);
  assert.equal(store.list(key(1), 0, 10).messages.some((m) => 'origin' in m), false, 'older mail is not marked');
  store.deliver([{ addrKey: key(1), envelope: envelope() }], NOW);
  store.deliver([{ addrKey: key(1), envelope: envelope(), origin: 'smtp' }], NOW);
  const [, , , posted, smtp] = store.list(key(1), 0, 10).messages;
  assert.equal(posted!.origin, undefined);
  assert.equal(smtp!.origin, 'smtp');
  assert.throws(() => db.prepare("UPDATE message SET origin = 'deliver'").run(), 'no other value fits');
});
