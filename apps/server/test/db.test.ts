import { test } from 'node:test';
import assert from 'node:assert/strict';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { compact, type Database, DatabaseInUse, inTransaction, MEMORY, openDatabase, snapshot, snapshotInTurns } from '../src/storage/db.ts';

function inTempDir(work: (dir: string) => void): void {
  const dir = mkdtempSync(path.join(tmpdir(), 'nightmail-db-'));
  try {
    work(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test('a database is opened by one process only: the second open fails with DatabaseInUse until the first is closed', () => {
  inTempDir((dir) => {
    const file = path.join(dir, 'mail.sqlite');
    const first = openDatabase(file);
    assert.throws(() => openDatabase(file), DatabaseInUse);
    assert.throws(() => openDatabase(file), DatabaseInUse, 'and keeps failing');
    first.close();
    openDatabase(file).close();
  });
});

test('an existing directory with other permissions ends up 0700, the file is created 0600', () => {
  inTempDir((dir) => {
    const folder = path.join(dir, 'server');
    mkdirSync(folder, { mode: 0o755 });
    chmodSync(folder, 0o755);
    const file = path.join(folder, 'mail.sqlite');
    openDatabase(file).close();
    assert.equal(statSync(folder).mode & 0o777, 0o700);
    assert.equal(statSync(file).mode & 0o777, 0o600);
  });
});

test('compact rewrites the database in key order: the arrival order is no longer visible in the file', () => {
  inTempDir((dir) => {
    const file = path.join(dir, 'mail.sqlite');
    const db = openDatabase(file);
    db.exec('CREATE TABLE t (k INTEGER PRIMARY KEY, v BLOB NOT NULL) STRICT');
    // Inserted interleaved (2, 1, 4, 3...), each row large enough (8 KiB) to need overflow pages.
    const marker = (k: number) => Buffer.alloc(8192, `<${String(k).padStart(3, '0')}>`);
    for (const k of [2, 1, 4, 3, 6, 5]) inTransaction(db, () => db.prepare('INSERT INTO t VALUES (?, ?)').run(k, marker(k)));
    db.exec('PRAGMA wal_checkpoint(TRUNCATE)');
    const order = () => {
      const bytes = readFileSync(file);
      return [1, 2, 3, 4, 5, 6].sort((a, b) => bytes.indexOf(`<00${a}>`) - bytes.indexOf(`<00${b}>`));
    };
    // SQLite may lay pages out in forward or reverse order; what matters is whether they follow key or arrival.
    const byKey = (seen: number[]) => [[1, 2, 3, 4, 5, 6], [6, 5, 4, 3, 2, 1]].some((o) => o.every((k, i) => seen[i] === k));
    const byArrival = (seen: number[]) => [[2, 1, 4, 3, 6, 5], [5, 6, 3, 4, 1, 2]].some((o) => o.every((k, i) => seen[i] === k));
    const before = order();
    assert.ok(byArrival(before) && !byKey(before), `before: the file follows arrival order (${before})`);
    compact(db);
    const after = order();
    assert.ok(byKey(after), `after: it depends only on the key (${after})`);
    assert.equal(statSync(`${file}-wal`, { throwIfNoEntry: false })?.size ?? 0, 0, 'and the WAL is empty');
    db.close();
  });
});

test('snapshot: while the database is open and being written, the copy is a complete, valid database equal to the live one', () => {
  inTempDir((dir) => {
    const file = path.join(dir, 'mail.sqlite');
    const copy = path.join(dir, 'snapshots', 'mail.sqlite');
    const db = openDatabase(file);
    db.exec('CREATE TABLE t (k INTEGER PRIMARY KEY, v BLOB NOT NULL) STRICT');
    const insert = (k: number) => inTransaction(db, () => db.prepare('INSERT INTO t VALUES (?, ?)').run(k, Buffer.alloc(5000, k)));
    for (let k = 1; k <= 50; k++) insert(k);
    db.exec('PRAGMA wal_checkpoint(TRUNCATE)');
    for (let k = 51; k <= 80; k++) insert(k); // these are only in the WAL
    assert.ok(statSync(`${file}-wal`).size > 0);
    const rows = (from: Database) => from.prepare('SELECT k, hex(v) AS v FROM t ORDER BY k').all();
    const live = rows(db);

    const size = snapshot(db, copy);
    assert.equal(size, statSync(copy).size);
    assert.equal(statSync(copy).mode & 0o777, 0o600);
    assert.equal(statSync(path.dirname(copy)).mode & 0o777, 0o700);
    for (let k = 81; k <= 90; k++) insert(k); // the live database keeps working; the copy does not change

    const opened = new DatabaseSync(copy, { readOnly: true });
    assert.equal((opened.prepare('PRAGMA integrity_check').get() as { integrity_check: string }).integrity_check, 'ok');
    assert.deepEqual(rows(opened), live);
    opened.close();
    assert.equal(rows(db).length, 90);
    db.close();
  });
});

test('snapshot: replaces the previous copy by rename, removes a leftover temporary file, and a failure leaves the previous copy intact', () => {
  inTempDir((dir) => {
    const db = openDatabase(path.join(dir, 'mail.sqlite'));
    db.exec('CREATE TABLE t (k INTEGER PRIMARY KEY) STRICT');
    const copy = path.join(dir, 'snapshots', 'mail.sqlite');
    const count = () => {
      const opened = new DatabaseSync(copy, { readOnly: true });
      const { n } = opened.prepare('SELECT count(*) AS n FROM t').get() as { n: number };
      opened.close();
      return n;
    };
    db.prepare('INSERT INTO t VALUES (1)').run();
    snapshot(db, copy);
    const first = statSync(copy).ino;
    writeFileSync(`${copy}.tmp`, 'half a copy left by a crash');
    db.prepare('INSERT INTO t VALUES (2)').run();
    snapshot(db, copy);
    assert.equal(count(), 2);
    assert.notEqual(statSync(copy).ino, first, 'a new file renamed over the old one, never rewritten in place');
    assert.equal(existsSync(`${copy}.tmp`), false);

    mkdirSync(`${copy}.tmp`); // the temporary name cannot be used: the attempt fails
    db.prepare('INSERT INTO t VALUES (3)').run();
    assert.throws(() => snapshot(db, copy));
    assert.equal(count(), 2, 'the previous copy is still there and valid');
    rmSync(`${copy}.tmp`, { recursive: true });
    snapshot(db, copy);
    assert.equal(count(), 3);
    db.close();
  });
});

test('snapshot in turns: the server keeps serving meanwhile, and what is written then is in the copy too', async () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'nightmail-db-'));
  try {
    const file = path.join(dir, 'mail.sqlite');
    const copy = path.join(dir, 'snapshots', 'mail.sqlite');
    const db = openDatabase(file);
    db.exec('CREATE TABLE t (k INTEGER PRIMARY KEY, v BLOB NOT NULL) STRICT');
    const insert = (k: number) => inTransaction(db, () => db.prepare('INSERT INTO t VALUES (?, ?)').run(k, Buffer.alloc(5000, k)));
    for (let k = 1; k <= 3000; k++) insert(k); // some 15 MB: many turns
    let k = 3000;
    let turns = 0;
    const writer = setInterval(() => insert(++k), 1);
    const ticker = setInterval(() => turns++, 1);
    const size = await snapshotInTurns(db, copy);
    clearInterval(writer);
    clearInterval(ticker);
    assert.ok(turns > 0, 'the event loop turned while the copy was made');
    assert.equal(size, statSync(copy).size);
    assert.equal(statSync(copy).mode & 0o777, 0o600);
    assert.equal(existsSync(`${copy}.tmp`), false);
    const opened = new DatabaseSync(copy, { readOnly: true });
    assert.equal((opened.prepare('PRAGMA integrity_check').get() as { integrity_check: string }).integrity_check, 'ok');
    const copied = (opened.prepare('SELECT count(*) AS n FROM t').get() as { n: number }).n;
    opened.close();
    assert.ok(copied >= 3000 && copied <= k, `the copy has what was there (${copied} of ${k})`);
    db.close();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('inTransaction rolls everything back if the work fails', () => {
  const db = openDatabase(MEMORY);
  db.exec('CREATE TABLE t (k INTEGER PRIMARY KEY) STRICT');
  assert.throws(() => inTransaction(db, () => {
    db.prepare('INSERT INTO t VALUES (1)').run();
    throw new Error('a medias');
  }), /a medias/);
  assert.equal((db.prepare('SELECT count(*) AS n FROM t').get() as { n: number }).n, 0);
});

test('a file that is not a database fails with its own error, not with DatabaseInUse', () => {
  inTempDir((dir) => {
    const file = path.join(dir, 'mail.sqlite');
    writeFileSync(file, 'esto no es una base de datos SQLite, aunque lo parezca por el nombre del archivo'.repeat(20));
    assert.throws(() => openDatabase(file), (error: Error) => !(error instanceof DatabaseInUse) && /not a database/i.test(error.message));
  });
});
