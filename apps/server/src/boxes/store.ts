// BoxStore: the private boxes (boxes/format.ts), in the mail server database. Created only with NIGHTMAIL_BOXES=on.
//
// Per box: its id (the key of the table, so the file keeps no arrival order once compacted), the record as it came,
// and the hour it was stored in (rounded down: nothing finer is kept). Nothing says whose a box is or which boxes go
// together; there is no mailbox, no sequence and no counter per anything.
//
// - Written once: a second write to the same id is refused (`exists`), also after the box is gone.
// - Kept `retentionS` (67 days, the same for every box) from its stored hour, then deleted: a reader may be away 60
//   days, and reads a channel a week at a time from the week's first box, which may be 7 days older. A read deletes
//   nothing: every device of the reader finds it.
// - Deleted earlier by the writer's tombstone or by a reader's collect secret ("downloaded": format.ts). The row stays
//   without its record until the box would have expired, so a read says `gone` instead of `absent` (the writer can
//   see its box was collected) and the id cannot be written again. `secure_delete` (set by MailboxStore) overwrites
//   the freed bytes. What deleted it is kept in the row as its `proof` (the tombstone's signature, 64 bytes, or the
//   collect secret, 32) and given with every `gone`: a reader checks it and does not take the server's word for it.
//   Both were shown to the server already, and say nothing more to whoever knows the id.
// - `maxBoxes` bounds the table (records and tombstones together): past it writes are refused as `full`.
// - With `held` (rounds: mailbox/rounds.ts) a write waits in `held_box` until the next round
//   (`publish`): until then a read finds nothing (`absent`), a second write of the id is still `exists`, a collect
//   finds nothing and a tombstone marks it (`held_gone`), so that the round stores it as gone: nothing of a box, not
//   even that its writer took it back, shows before its round. `held_box` and `held_gone` have no time column and no
//   rowid, and are empty after each round. (The journal keeps the order of this round's writes until the round folds
//   it: mailbox/rounds.ts.) Every row of `private_box` is then born in a round, under that round's
//   hour: the news of the boxes (boxes/news.ts) counts on it.
// - **A clock that jumps ahead does not expire boxes early** (clock.ts, with the pieces of the parcels): every round
//   and every prune is a tick of `box_clock`, and after more than `maxGapS` (an hour) without one the boxes stored
//   until then live that much longer.
// - **Groups** (read by `GET /v1/boxes/group/<n>`, api/boxes.ts). Every row born in a round is put in a
//   group as it is born: the groups are filled one after the other, `GROUP_SIZE` rows each, in the order of the
//   rounds (inside a round, in a random order). A row never changes group and a group never takes a row once it is
//   full, so a group is the same set for whoever asks, whenever: the boxes published around the same time, however
//   long that took. Only the last group is still filling: one closed half empty would hide each of its boxes among
//   fewer. The group is kept in the row (`grp`), with an index of its own, so reading one is 20 rows by key, and where
//   the filling stands in `box_group`. A row stored without rounds has none until a start with rounds gives it one
//   (`groupLeft`).
// - **The number of a group is drawn at random**, from 1 to `MAX_GROUP` and none that a row still has: it
//   says nothing of when the group began, nor how many there have been. When they went one after the other, whoever
//   wrote two boxes of their own, a week apart, read in their two numbers how many boxes the server had taken in
//   between. What can still be counted: whoever has a box of their own in **every** group sees each one end (the
//   number their next box gets is another), and each is 20 boxes, theirs included. So it takes a box of one's own at
//   least every 20, each with its stamp or its work, for as long as the count goes on, and it stops where they stop;
//   with fewer, only that at least so many went by. Whoever writes many a round narrows it further, down to some
//   rounds when most of the boxes are their own. Only groups that do not go on from one round to the next would end
//   it, and on a quiet server those are groups of one.
import { randomInt, timingSafeEqual } from 'node:crypto';
import { shuffled } from '../mailbox/rounds.ts';
import { type Database, inTransaction } from '../storage/db.ts';
import { StoreClock } from './clock.ts';
import { BOX_COLLECT_SECRET_BYTES, BOX_ID_BYTES, BOX_RECORD_BYTES, BOX_SIGNATURE_BYTES, collectTagFor, collectTagOf } from './format.ts';

export const DEFAULT_BOX_RETENTION_S = 67 * 24 * 3600;
/**
 * Worked out on 2026-12-16 for 67 days, measured with a file of 1,000,000 boxes: 4,650 bytes each on disk (4,735 before
 * the daily compaction), so 4.65 GB full, and three times that for a moment at each compaction (the file, its rewrite
 * and the snapshot). Room: 1,000,000 / 68 days = 14,700 boxes a day. A person who writes 10 mails a day of 1.5 boxes,
 * with 5 more for the other devices of the profile, takes 20: some 700 such people. Both figures of use are assumed,
 * not measured. What keeps it from being higher is the compaction, which nobody is served during: 1 min 40 s when full
 * (measured again on 2026-12-18: VACUUM 103-117 s; the copy for backups, 14-27 s more until then, no longer stops the
 * server: storage/db.ts `snapshotInTurns`).
 */
export const DEFAULT_MAX_BOXES = 1_000_000;
/**
 * The longest time between two ticks that is not a break (clock.ts). The rounds tick every 30 s and the server
 * prunes every 10 minutes whatever the requests (mail-server.ts), so an hour is only reached by a stopped server or a
 * clock that jumped.
 */
export const DEFAULT_BOX_MAX_GAP_S = 3600;
const HOUR_S = 3600;
/** Rows in a group (see the header): what one read of a group brings, whichever of them was wanted. */
export const GROUP_SIZE = 20;
/** Group numbers are drawn from 1 to this (what 3 bytes hold: boxes/news.ts). */
export const MAX_GROUP = 0xff_ff_ff;

/** What deleted a box: its writer's tombstone signature or a reader's collect secret. */
const PROOF_COLUMN = `proof BLOB CHECK (proof IS NULL OR length(proof) IN (${BOX_COLLECT_SECRET_BYTES}, ${BOX_SIGNATURE_BYTES}))`;

const SCHEMA = `
CREATE TABLE IF NOT EXISTS private_box (
  id BLOB PRIMARY KEY CHECK (length(id) = ${BOX_ID_BYTES}),
  stored_hour INTEGER NOT NULL,
  record BLOB CHECK (record IS NULL OR length(record) = ${BOX_RECORD_BYTES}),
  ${PROOF_COLUMN},
  grp INTEGER
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS box_group (
  one INTEGER PRIMARY KEY CHECK (one = 1),
  grp INTEGER NOT NULL,
  filled INTEGER NOT NULL
) STRICT;`;

/**
 * By hour, with the group beside it: the news of the boxes read the three (hour, group, id) from the index alone, not
 * the records. By group: the 20 rows of one.
 */
const INDEXES = `
CREATE INDEX IF NOT EXISTS private_box_hour ON private_box (stored_hour, grp);
CREATE INDEX IF NOT EXISTS private_box_group ON private_box (grp);`;

/** Boxes written in this round, published at its end (only with `held`). */
const HELD_SCHEMA = `
CREATE TABLE IF NOT EXISTS held_box (
  id BLOB PRIMARY KEY CHECK (length(id) = ${BOX_ID_BYTES}),
  record BLOB NOT NULL CHECK (length(record) = ${BOX_RECORD_BYTES})
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS held_gone (
  id BLOB PRIMARY KEY CHECK (length(id) = ${BOX_ID_BYTES}),
  ${PROOF_COLUMN}
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS held_now (
  id BLOB PRIMARY KEY CHECK (length(id) = ${BOX_ID_BYTES})
) WITHOUT ROWID, STRICT;`;

export type BoxStoreOptions = {
  retentionS?: number;
  maxBoxes?: number;
  /** Writes wait for the next round (`publish`) before anyone can read them (NIGHTMAIL_ROUNDS=on). */
  held?: boolean;
  /** The longest time between two ticks that is not a break (default DEFAULT_BOX_MAX_GAP_S). */
  maxGapS?: number;
};
export type BoxWrite = 'stored' | 'exists' | 'full';
/** `proof`: what deleted the box (see the header); null only for a row left by a server from before it was kept. */
export type BoxRead = { kind: 'record'; record: Uint8Array } | { kind: 'gone'; proof: Uint8Array | null } | { kind: 'absent' };
/** What a tombstone or a collect did: `gone` also when it already was (a repeat is harmless). */
export type BoxRemoval = 'gone' | 'absent' | 'refused';

type Row = { record: Uint8Array | null; proof: Uint8Array | null };
/** A row of a group: a box with its record, or one gone with what deleted it. */
export type GroupRow = { id: Uint8Array; record: Uint8Array | null; proof: Uint8Array | null };

export class BoxStore {
  private readonly db: Database;
  readonly retentionS: number;
  readonly maxBoxes: number;
  private readonly held: boolean;
  private readonly clock: StoreClock;
  /** Rows held, kept here because counting a full table takes 8 ms; put right at each `prune`. */
  private rows: number;
  /** The hour of the last round published (`roundHour`). */
  private lastHour = 0;

  constructor(db: Database, options: BoxStoreOptions = {}) {
    this.db = db;
    this.retentionS = options.retentionS ?? DEFAULT_BOX_RETENTION_S;
    this.maxBoxes = options.maxBoxes ?? DEFAULT_MAX_BOXES;
    if (!Number.isSafeInteger(this.retentionS) || this.retentionS < HOUR_S) throw new RangeError('boxes: retention of at least one hour');
    if (!Number.isSafeInteger(this.maxBoxes) || this.maxBoxes < 1) throw new RangeError('boxes: expected a positive number of boxes');
    // Half the numbers there are: one drawn is free at the first or second try, however full the store.
    if (this.maxBoxes > (GROUP_SIZE * MAX_GROUP) / 2) throw new RangeError('boxes: more boxes than the groups can number');
    this.held = options.held ?? false;
    db.exec(SCHEMA);
    this.clock = new StoreClock(db, 'box', this.retentionS, options.maxGapS ?? DEFAULT_BOX_MAX_GAP_S);
    if (this.held) db.exec(HELD_SCHEMA);
    // A file from before the proofs were kept, or from before the groups.
    const lacks = (table: string, name: string) => {
      const columns = db.prepare(`SELECT name FROM pragma_table_info('${table}')`).all() as { name: string }[];
      return columns.length > 0 && !columns.some((column) => column.name === name);
    };
    for (const table of ['private_box', 'held_gone']) if (lacks(table, 'proof')) db.exec(`ALTER TABLE ${table} ADD COLUMN ${PROOF_COLUMN}`);
    if (lacks('private_box', 'grp')) db.exec('ALTER TABLE private_box ADD COLUMN grp INTEGER; DROP INDEX IF EXISTS private_box_hour');
    db.exec(INDEXES);
    db.exec('PRAGMA secure_delete = ON');
    if (this.held) this.groupLeft();
    this.rows = this.count();
  }

  /** Rows held, gone boxes and boxes waiting for the round included. */
  count(): number {
    const stored = (this.db.prepare('SELECT count(*) AS n FROM private_box').get() as { n: number }).n;
    return stored + this.waiting();
  }

  /** How full the store is, from 0 to 1 (gone boxes and boxes waiting for the round included). */
  fill(): number {
    return Math.min(1, this.rows / this.maxBoxes);
  }

  /** Boxes waiting for the round (0 without `held`). */
  waiting(): number {
    return this.held ? (this.db.prepare('SELECT count(*) AS n FROM held_box').get() as { n: number }).n : 0;
  }

  private isWaiting(id: Uint8Array): boolean {
    return this.held && this.db.prepare('SELECT 1 FROM held_box WHERE id = ?').get(id) !== undefined;
  }

  /**
   * Stores a record already checked (format.ts) under `id`, unless the id was ever written (while its row lives) or
   * the store is full. `alsoInTransaction` runs in the same transaction once it is in (the write's admission, e.g. a
   * stamp's nullifier): if it throws, nothing is stored and the error goes to the caller.
   *
   * `readableNow` (with `held`; `POST /v1/boxes/<id>/now`): the box can be read at once instead of after its round,
   * for two devices of one profile pairing in front of their user. It still waits in `held_box` and is listed in the
   * news at its round like any other: only its reads come before.
   *
   * `most`: the rows past which this write finds the store full (at most `maxBoxes`, the default).
   */
  write(id: Uint8Array, record: Uint8Array, nowSeconds: number, alsoInTransaction?: () => void, readableNow = false, most = this.maxBoxes): BoxWrite {
    if (id.length !== BOX_ID_BYTES || record.length !== BOX_RECORD_BYTES) throw new RangeError('boxes: bad id or record length');
    const written = inTransaction(this.db, () => {
      if (this.db.prepare('SELECT 1 FROM private_box WHERE id = ?').get(id) !== undefined || this.isWaiting(id)) return 'exists';
      if (this.rows >= Math.min(most, this.maxBoxes)) return 'full';
      if (this.held) {
        this.db.prepare('INSERT INTO held_box (id, record) VALUES (?, ?)').run(id, record);
        if (readableNow) this.db.prepare('INSERT INTO held_now (id) VALUES (?)').run(id);
      } else this.db.prepare('INSERT INTO private_box (id, stored_hour, record) VALUES (?, ?, ?)').run(id, Math.floor(nowSeconds / HOUR_S), record);
      alsoInTransaction?.();
      return 'stored';
    });
    if (written === 'stored') this.rows += 1;
    return written;
  }

  read(id: Uint8Array): BoxRead {
    const row = this.db.prepare('SELECT record, proof FROM private_box WHERE id = ?').get(id) as Row | undefined;
    if (!row) return this.readEarly(id);
    return row.record ? { kind: 'record', record: row.record } : { kind: 'gone', proof: row.proof };
  }

  /** A box written to be read before its round (`readableNow`), while it waits for it. */
  private readEarly(id: Uint8Array): BoxRead {
    if (!this.held) return { kind: 'absent' };
    const sql = 'SELECT b.record FROM held_now n JOIN held_box b ON b.id = n.id WHERE n.id = ?';
    const row = this.db.prepare(sql).get(id) as { record: Uint8Array } | undefined;
    if (!row) return { kind: 'absent' };
    const gone = this.db.prepare('SELECT proof FROM held_gone WHERE id = ?').get(id) as { proof: Uint8Array | null } | undefined;
    return gone ? { kind: 'gone', proof: gone.proof } : { kind: 'record', record: row.record };
  }

  /**
   * The rows of group `grp` still held, at most `GROUP_SIZE`: 20 rows by key, whatever the table holds. A box that
   * waits for its round is in none yet.
   */
  group(grp: number): GroupRow[] {
    const sql = 'SELECT id, record, proof FROM private_box INDEXED BY private_box_group WHERE grp = ? LIMIT ?';
    return this.db.prepare(sql).all(grp, GROUP_SIZE) as GroupRow[];
  }

  /** The box `id` as a group's row, with its group (0: none yet); undefined if it is not held. */
  row(id: Uint8Array): (GroupRow & { grp: number }) | undefined {
    const sql = 'SELECT id, record, proof, coalesce(grp, 0) AS grp FROM private_box WHERE id = ?';
    return this.db.prepare(sql).get(id) as (GroupRow & { grp: number }) | undefined;
  }

  /** The group being filled and how many rows it has (see the header); before the first one, as if it were full. */
  private filling(): { grp: number; filled: number } {
    const row = this.db.prepare('SELECT grp, filled FROM box_group WHERE one = 1').get() as { grp: number; filled: number } | undefined;
    return row ?? { grp: 0, filled: GROUP_SIZE };
  }

  /** A number for a new group: at random, and no row's (see the header). */
  private drawGroup(): number {
    const taken = this.db.prepare('SELECT 1 FROM private_box INDEXED BY private_box_group WHERE grp = ? LIMIT 1');
    for (;;) {
      const grp = randomInt(1, MAX_GROUP + 1);
      if (taken.get(grp) === undefined) return grp;
    }
  }

  /** Puts the rows `ids`, already stored, in the groups, in that order, from where the filling stands. */
  private place(ids: readonly Uint8Array[]): void {
    if (ids.length === 0) return;
    let { grp, filled } = this.filling();
    const put = this.db.prepare('UPDATE private_box SET grp = ? WHERE id = ?');
    for (const id of ids) {
      if (filled >= GROUP_SIZE) [grp, filled] = [this.drawGroup(), 0];
      put.run(grp, id);
      filled += 1;
    }
    this.db.prepare('INSERT OR REPLACE INTO box_group (one, grp, filled) VALUES (1, ?, ?)').run(grp, filled);
  }

  /**
   * The rows without a group (stored by a server without rounds, or from before the groups) get one, oldest hour
   * first: once, at the start of a store with rounds.
   */
  private groupLeft(): void {
    inTransaction(this.db, () => {
      const sql = 'SELECT id FROM private_box INDEXED BY private_box_group WHERE grp IS NULL ORDER BY stored_hour, random()';
      this.place((this.db.prepare(sql).all() as { id: Uint8Array }[]).map((row) => row.id));
    });
  }

  /** `proof`: what the box is deleted with, kept for its readers (see the header). */
  private remove(id: Uint8Array, proof: Uint8Array, allowed: (record: Uint8Array) => boolean): BoxRemoval {
    return inTransaction(this.db, () => {
      const read = this.read(id);
      if (read.kind !== 'record') return read.kind;
      if (!allowed(read.record)) return 'refused';
      // One read before its round is still waiting: its round stores it as gone.
      if (this.isWaiting(id)) this.db.prepare('INSERT OR IGNORE INTO held_gone (id, proof) VALUES (?, ?)').run(id, proof);
      else this.db.prepare('UPDATE private_box SET record = NULL, proof = ? WHERE id = ?').run(proof, id);
      return 'gone';
    });
  }

  /**
   * The writer's tombstone, its `signature` already checked (format.ts `isTombstone`). A box still waiting for its
   * round is marked: the round stores it as gone, without its record, so the id cannot be written again.
   */
  tombstone(id: Uint8Array, signature: Uint8Array): BoxRemoval {
    if (signature.length !== BOX_SIGNATURE_BYTES) throw new RangeError('boxes: bad tombstone length');
    if (this.isWaiting(id)) {
      this.db.prepare('INSERT OR IGNORE INTO held_gone (id, proof) VALUES (?, ?)').run(id, signature);
      return 'gone';
    }
    return this.remove(id, signature, () => true);
  }

  /** A reader's "I have it": deletes the record if `secret` opens its collect tag. */
  collect(id: Uint8Array, secret: Uint8Array): BoxRemoval {
    if (secret.length !== BOX_COLLECT_SECRET_BYTES) return this.read(id).kind === 'absent' ? 'absent' : 'refused';
    return this.remove(id, secret, (record) => timingSafeEqual(collectTagFor(id, secret), collectTagOf(record)));
  }

  /**
   * The hour a round at `nowSeconds` stores its boxes under. A clock that steps back over the edge of an hour between
   * two rounds does not take the hour back with it: a list of news already served up to the later hour would miss
   * what came under the earlier one. A clock further back than that is followed.
   */
  private roundHour(nowSeconds: number): number {
    const hour = Math.floor(nowSeconds / HOUR_S);
    this.lastHour = this.lastHour - hour === 1 ? this.lastHour : hour;
    return this.lastHour;
  }

  /**
   * The round (with `held`): every box waiting becomes readable, stored with the round's hour, and the ones their
   * writers took back meanwhile are stored as gone, all in one transaction. Returns how many became readable.
   * `alsoInTransaction` hears, in that transaction, of the hour and of the ids of the rows the round added.
   */
  publish(nowSeconds: number, alsoInTransaction?: (hour: number, added: readonly Uint8Array[]) => void): number {
    if (!this.held) return 0;
    return this.publishHeld(nowSeconds, alsoInTransaction);
  }

  /**
   * For a store without `held` (a server started with the rounds off): what was held when the rounds were last on is
   * published now, once, as a round would. Returns how many became readable (or gone: all rows).
   */
  publishLeft(nowSeconds: number): number {
    if (this.held) return 0;
    const exists = (table: string) => this.db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?").get(table) !== undefined;
    if (!['held_box', 'held_gone', 'held_now'].every(exists)) return 0;
    let added = 0;
    this.publishHeld(nowSeconds, (_hour, rows) => (added = rows.length));
    this.rows = this.count();
    return added;
  }

  private publishHeld(nowSeconds: number, alsoInTransaction?: (hour: number, added: readonly Uint8Array[]) => void): number {
    const hour = this.roundHour(nowSeconds);
    return inTransaction(this.db, () => {
      this.tick(nowSeconds);
      const into = 'INSERT INTO private_box (id, stored_hour, record, proof) SELECT id, ?,';
      // What this round adds, put in the groups in a random order: whoever writes chooses their ids, and by their
      // order would choose where in the round to stand.
      const added = shuffled(this.db.prepare('SELECT id FROM held_box WHERE id NOT IN (SELECT id FROM private_box)').all() as { id: Uint8Array }[]).map((row) => row.id);
      this.db.prepare(`${into} NULL, proof FROM held_gone WHERE true ON CONFLICT (id) DO NOTHING`).run(hour);
      const readable = Number(this.db.prepare(`${into} record, NULL FROM held_box WHERE true ON CONFLICT (id) DO NOTHING`).run(hour).changes);
      this.place(added);
      this.db.exec('DELETE FROM held_box; DELETE FROM held_gone; DELETE FROM held_now');
      alsoInTransaction?.(hour, added);
      return readable;
    });
  }

  /**
   * A tick at `nowSeconds` (clock.ts): after a break, what is stored lives the gap longer. Returns the hours added
   * (0: no break). Called by every round and every prune; nothing else is needed.
   */
  tick(nowSeconds: number): number {
    return this.clock.tick(nowSeconds);
  }

  /**
   * The first hour a box may still be kept from at `nowSeconds`: the rule of `prune` for the oldest boxes (with every
   * shift). The news of the boxes keeps their tags from then on.
   */
  keptFromHour(nowSeconds: number): number {
    return this.clock.keptFromHour(nowSeconds);
  }

  /**
   * Deletes boxes (records or tombstones) whose retention, and the shift of the breaks after them, is over at
   * `nowSeconds`, up to `most` (each takes about half a millisecond in a full table). A tick first. Returns how many:
   * fewer than `most`, none is left.
   */
  prune(nowSeconds: number, most = Number.MAX_SAFE_INTEGER): number {
    const sql = 'DELETE FROM private_box WHERE id IN (SELECT id FROM private_box WHERE stored_hour >= ? AND stored_hour < ? LIMIT ?)';
    return inTransaction(this.db, () => {
      this.clock.tick(nowSeconds);
      let removed = 0;
      for (const { from, until } of this.clock.over(nowSeconds)) {
        if (removed < most) removed += Number(this.db.prepare(sql).run(from, until, most - removed).changes);
      }
      if (removed < most) {
        this.rows = this.count();
        this.clock.forget((hour) => this.db.prepare('SELECT 1 FROM private_box WHERE stored_hour < ? LIMIT 1').get(hour) !== undefined);
      }
      return removed;
    });
  }
}
