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
//   the freed bytes.
// - `maxBoxes` bounds the table (records and tombstones together): past it writes are refused as `full`.
// - With `held` (rounds: mailbox/rounds.ts) a write waits in `held_box` until the next round
//   (`publish`): until then a read finds nothing (`absent`), a second write of the id is still `exists`, a collect
//   finds nothing and a tombstone marks it (`held_gone`), so that the round stores it as gone: nothing of a box, not
//   even that its writer took it back, shows before its round. `held_box` and `held_gone` have no time column and no
//   rowid, and are empty after each round. Every row of `private_box` is then born in a round, under that round's
//   hour: the news of the boxes (boxes/news.ts) counts on it.
import { timingSafeEqual } from 'node:crypto';
import { type Database, inTransaction } from '../storage/db.ts';
import { BOX_ID_BYTES, BOX_RECORD_BYTES, collectTagFor, collectTagOf } from './format.ts';

export const DEFAULT_BOX_RETENTION_S = 67 * 24 * 3600;
/**
 * Worked out on 2026-12-16 for 67 days, measured with a file of 1,000,000 boxes: 4,650 bytes each on disk (4,735 before
 * the daily compaction), so 4.65 GB full, and three times that for a moment at each compaction (the file, its rewrite
 * and the snapshot). Room: 1,000,000 / 68 days = 14,700 boxes a day. A person who writes 10 mails a day of 1.5 boxes,
 * with 5 more for the other devices of the profile, takes 20: some 700 such people. Both figures of use are assumed,
 * not measured. What keeps it from being higher is the compaction, which nobody is served during: 1 min 40 s when full.
 */
export const DEFAULT_MAX_BOXES = 1_000_000;
const HOUR_S = 3600;

const SCHEMA = `
CREATE TABLE IF NOT EXISTS private_box (
  id BLOB PRIMARY KEY CHECK (length(id) = ${BOX_ID_BYTES}),
  stored_hour INTEGER NOT NULL,
  record BLOB CHECK (record IS NULL OR length(record) = ${BOX_RECORD_BYTES})
) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS private_box_hour ON private_box (stored_hour);`;

/** Boxes written in this round, published at its end (only with `held`). */
const HELD_SCHEMA = `
CREATE TABLE IF NOT EXISTS held_box (
  id BLOB PRIMARY KEY CHECK (length(id) = ${BOX_ID_BYTES}),
  record BLOB NOT NULL CHECK (length(record) = ${BOX_RECORD_BYTES})
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS held_gone (
  id BLOB PRIMARY KEY CHECK (length(id) = ${BOX_ID_BYTES})
) WITHOUT ROWID, STRICT;`;

export type BoxStoreOptions = {
  retentionS?: number;
  maxBoxes?: number;
  /** Writes wait for the next round (`publish`) before anyone can read them (NIGHTMAIL_ROUNDS=on). */
  held?: boolean;
};
export type BoxWrite = 'stored' | 'exists' | 'full';
export type BoxRead = { kind: 'record'; record: Uint8Array } | { kind: 'gone' } | { kind: 'absent' };
/** What a tombstone or a collect did: `gone` also when it already was (a repeat is harmless). */
export type BoxRemoval = 'gone' | 'absent' | 'refused';

type Row = { record: Uint8Array | null };

export class BoxStore {
  private readonly db: Database;
  readonly retentionS: number;
  private readonly maxBoxes: number;
  private readonly held: boolean;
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
    this.held = options.held ?? false;
    db.exec(SCHEMA);
    if (this.held) db.exec(HELD_SCHEMA);
    db.exec('PRAGMA secure_delete = ON');
    this.rows = this.count();
  }

  /** Rows held, gone boxes and boxes waiting for the round included. */
  count(): number {
    const stored = (this.db.prepare('SELECT count(*) AS n FROM private_box').get() as { n: number }).n;
    return stored + this.waiting();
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
   */
  write(id: Uint8Array, record: Uint8Array, nowSeconds: number, alsoInTransaction?: () => void): BoxWrite {
    if (id.length !== BOX_ID_BYTES || record.length !== BOX_RECORD_BYTES) throw new RangeError('boxes: bad id or record length');
    const written = inTransaction(this.db, () => {
      if (this.db.prepare('SELECT 1 FROM private_box WHERE id = ?').get(id) !== undefined || this.isWaiting(id)) return 'exists';
      if (this.rows >= this.maxBoxes) return 'full';
      if (this.held) this.db.prepare('INSERT INTO held_box (id, record) VALUES (?, ?)').run(id, record);
      else this.db.prepare('INSERT INTO private_box (id, stored_hour, record) VALUES (?, ?, ?)').run(id, Math.floor(nowSeconds / HOUR_S), record);
      alsoInTransaction?.();
      return 'stored';
    });
    if (written === 'stored') this.rows += 1;
    return written;
  }

  read(id: Uint8Array): BoxRead {
    const row = this.db.prepare('SELECT record FROM private_box WHERE id = ?').get(id) as Row | undefined;
    if (!row) return { kind: 'absent' };
    return row.record ? { kind: 'record', record: row.record } : { kind: 'gone' };
  }

  private remove(id: Uint8Array, allowed: (record: Uint8Array) => boolean): BoxRemoval {
    return inTransaction(this.db, () => {
      const read = this.read(id);
      if (read.kind !== 'record') return read.kind;
      if (!allowed(read.record)) return 'refused';
      this.db.prepare('UPDATE private_box SET record = NULL WHERE id = ?').run(id);
      return 'gone';
    });
  }

  /**
   * The writer's tombstone, its signature already checked (format.ts `isTombstone`). A box still waiting for its round
   * is marked: the round stores it as gone, without its record, so the id cannot be written again.
   */
  tombstone(id: Uint8Array): BoxRemoval {
    if (this.isWaiting(id)) {
      this.db.prepare('INSERT OR IGNORE INTO held_gone (id) VALUES (?)').run(id);
      return 'gone';
    }
    return this.remove(id, () => true);
  }

  /** A reader's "I have it": deletes the record if `secret` opens its collect tag. */
  collect(id: Uint8Array, secret: Uint8Array): BoxRemoval {
    return this.remove(id, (record) => timingSafeEqual(collectTagFor(id, secret), collectTagOf(record)));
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
   * `alsoInTransaction` hears, in that transaction, of the hour and of how many rows the round added.
   */
  publish(nowSeconds: number, alsoInTransaction?: (hour: number, added: number) => void): number {
    if (!this.held) return 0;
    const hour = this.roundHour(nowSeconds);
    return inTransaction(this.db, () => {
      const into = 'INSERT INTO private_box (id, stored_hour, record) SELECT id, ?,';
      const gone = Number(this.db.prepare(`${into} NULL FROM held_gone WHERE true ON CONFLICT (id) DO NOTHING`).run(hour).changes);
      const readable = Number(this.db.prepare(`${into} record FROM held_box WHERE true ON CONFLICT (id) DO NOTHING`).run(hour).changes);
      this.db.exec('DELETE FROM held_box; DELETE FROM held_gone');
      alsoInTransaction?.(hour, gone + readable);
      return readable;
    });
  }

  /**
   * Deletes boxes (records or tombstones) whose retention is over at `nowSeconds`, up to `most` (each takes about half a
   * millisecond in a full table). Returns how many: fewer than `most`, none is left.
   */
  prune(nowSeconds: number, most = Number.MAX_SAFE_INTEGER): number {
    const oldestKept = Math.floor((nowSeconds - this.retentionS) / HOUR_S);
    const sql = 'DELETE FROM private_box WHERE id IN (SELECT id FROM private_box WHERE stored_hour < ? LIMIT ?)';
    const removed = Number(this.db.prepare(sql).run(oldestKept, most).changes);
    if (removed < most) this.rows = this.count();
    return removed;
  }
}
