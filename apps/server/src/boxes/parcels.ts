// Parcels (NIGHTMAIL_PARCELS=on, and only with the private boxes): a place of passage for
// the mail too long for four boxes, a long text or attachments. The app seals it with a key made for that one mail,
// cuts it in pieces and leaves the pieces here; through the box goes only a small ticket, from which the two ends work
// out the names and the keys (apps/desktop/src-tauri/src/parcel.rs: the whole format). The server holds no ticket.
//
// To the server a piece is opaque bytes under a name that says nothing:
//   name (32)   SHA-256("nightmail/parcel-name/v1" ‖ erase secret). Random to anyone without the ticket. Every piece
//               has a name and an erase secret of its own: no key, id or signature is shared by two pieces, with the
//               box of their ticket, with a mailbox or with an address.
//   piece       one of PIECE_SIZES bytes, nothing else: every piece of a parcel is the largest, but for the last one,
//               which is filled up to the smallest size that holds it.
//
// - Written once, by whoever brings the bytes and the proof of work: a second write of a name is `exists`, also after
//   the piece is gone. No stamp here: a mail spends one stamp, on the box of its ticket.
// - Read by whoever knows the name. A read deletes nothing: every device of the reader finds it.
// - Erased by whoever shows the erase secret the name was made from: the two ends of the ticket, nobody else. The row
//   stays, without its bytes, until the piece would have expired: a read says `gone` and not `absent`, so a reader
//   stops asking, and the name cannot be written again. The secret shown stays in the row and goes with every
//   `gone`: the reader checks that its name is made from it, and does not take the server's word.
// - Kept `retentionS` from the hour it was stored (rounded down: nothing finer is kept), the boxes' own time and a day
//   more: the pieces go up before their ticket, and must outlive it. A clock that jumps ahead, or a server that was
//   stopped, does not expire them early, by the same rule as the boxes (clock.ts, with a clock of their own, since this
//   is another file): otherwise the ticket would live through the jump and its pieces not. Their clock takes
//   a shorter gap for a break (`DEFAULT_PARCEL_MAX_GAP_S`), so that whatever is a break for the boxes is one for the
//   pieces too; the two can count it an hour apart, which the day more takes in. An orphan (its ticket never went, or its box
//   expired unread) is nobody's to the server, which cannot tell it from any other: its time ends it. The app erases
//   the ones it left behind itself.
// - `maxBytes` bounds the pieces held: past it a write is `full`, and the app sends that mail as before parcels.
//
// **Not held for a round.** The rounds keep a write and its first read from being paired by their times. Nobody can
// ask for a piece before its ticket is read, and the ticket is a box: it waits for its round like any other, written
// after the last piece. A round of their own would add nothing.
//
// **What the server can still put together, by time and size alone:** the pieces of one parcel are written within
// seconds of each other, all of the largest size but one, read again close together and erased together; and a box
// (the ticket) is written some minutes after the last piece and read just before the first read. On a quiet server
// that groups the pieces of a parcel, tells its size to within a step, and points at the box written next. It says
// nothing of whose they are. The app spreads the writes and the reads at random moments and in random order, each on
// a Tor circuit of its own, which blurs this with other people's parcels and does not remove it.
//
// **A file of its own**, beside the mail database: the daily compaction of that one stops the server while it
// rewrites the file, and gigabytes of pieces would make it minutes long. This file is never compacted (freed pages
// are used again, overwritten when freed: `secure_delete`) and is not in the daily copy for backups: a server put
// back from a copy has lost the parcels on their way, whose senders are told in time that they were not delivered.
// Its key is a random number, so the rows keep no order of arrival; the file's pages may, as the boxes' do between
// two compactions.
import { createHash, randomBytes, timingSafeEqual } from 'node:crypto';
import { type Database, inTransaction } from '../storage/db.ts';
import { StoreClock } from './clock.ts';
import { DEFAULT_BOX_RETENTION_S } from './store.ts';

export const PIECE_NAME_BYTES = 32;
export const PIECE_SECRET_BYTES = 32;
/** The lengths a piece may have: 32 KiB doubled up to 2 MiB. */
export const PIECE_SIZES: readonly number[] = [32_768, 65_536, 131_072, 262_144, 524_288, 1_048_576, 2_097_152];
export const MAX_PIECE_BYTES = 2_097_152;
const NAME_DOMAIN = Buffer.from('nightmail/parcel-name/v1', 'utf8');
const HOUR_S = 3600;

/** A day more than a box: see the header. */
export const DEFAULT_PARCEL_RETENTION_S = DEFAULT_BOX_RETENTION_S + 24 * HOUR_S;
/**
 * The longest time between two ticks that is not a break (clock.ts). The server prunes the pieces, which is a tick,
 * every 10 minutes whatever the requests (api/parcels.ts `startPruning`): half the hour of the boxes, so that a gap
 * their rounds see as over an hour is over this one here, whichever of the two ticked last.
 */
export const DEFAULT_PARCEL_MAX_GAP_S = 1800;
/** 8 GiB. Provisional. */
export const DEFAULT_MAX_PARCEL_BYTES = 8 * 1024 * 1024 * 1024;

/** The name the erase secret `secret` was made into. */
export function pieceName(secret: Uint8Array): Buffer {
  return createHash('sha256').update(NAME_DOMAIN).update(secret).digest();
}

/** The erase secret of a piece erased. */
const SECRET_COLUMN = `secret BLOB CHECK (secret IS NULL OR length(secret) = ${PIECE_SECRET_BYTES})`;

const SCHEMA = `
CREATE TABLE IF NOT EXISTS parcel_piece (
  at INTEGER PRIMARY KEY,
  name BLOB NOT NULL UNIQUE CHECK (length(name) = ${PIECE_NAME_BYTES}),
  stored_hour INTEGER NOT NULL,
  bytes INTEGER NOT NULL CHECK (bytes >= 0),
  piece BLOB CHECK ((piece IS NULL) = (bytes = 0)),
  ${SECRET_COLUMN}
) STRICT;
CREATE INDEX IF NOT EXISTS parcel_piece_hour ON parcel_piece (stored_hour);`;

export type ParcelStoreOptions = {
  retentionS?: number;
  maxBytes?: number;
  /** The longest time between two ticks that is not a break (default DEFAULT_PARCEL_MAX_GAP_S). */
  maxGapS?: number;
};
export type PieceWrite = 'stored' | 'exists' | 'full';
/** `secret`: the erase secret it was erased with; null only for a row left by a server from before it was kept. */
export type PieceRead = { kind: 'piece'; piece: Uint8Array } | { kind: 'gone'; secret: Uint8Array | null } | { kind: 'absent' };
export type PieceErase = 'gone' | 'absent' | 'refused';

export class ParcelStore {
  readonly retentionS: number;
  readonly maxBytes: number;
  private readonly db: Database;
  private readonly clock: StoreClock;
  /** Bytes of the pieces held, kept here; put right at each `prune` that finds nothing more. */
  private held: number;

  constructor(db: Database, options: ParcelStoreOptions = {}) {
    this.db = db;
    this.retentionS = options.retentionS ?? DEFAULT_PARCEL_RETENTION_S;
    this.maxBytes = options.maxBytes ?? DEFAULT_MAX_PARCEL_BYTES;
    if (!Number.isSafeInteger(this.retentionS) || this.retentionS < HOUR_S) throw new RangeError('parcels: retention of at least one hour');
    if (!Number.isSafeInteger(this.maxBytes) || this.maxBytes < MAX_PIECE_BYTES) throw new RangeError('parcels: room for one piece at least');
    db.exec(SCHEMA);
    this.clock = new StoreClock(db, 'parcel', this.retentionS, options.maxGapS ?? DEFAULT_PARCEL_MAX_GAP_S);
    // A file from before the secrets were kept.
    const columns = db.prepare("SELECT name FROM pragma_table_info('parcel_piece')").all() as { name: string }[];
    if (!columns.some((column) => column.name === 'secret')) db.exec(`ALTER TABLE parcel_piece ADD COLUMN ${SECRET_COLUMN}`);
    db.exec('PRAGMA secure_delete = ON');
    this.held = this.sum();
  }

  private sum(): number {
    return (this.db.prepare('SELECT coalesce(sum(bytes), 0) AS n FROM parcel_piece').get() as { n: number }).n;
  }

  /** Bytes of the pieces held. */
  bytes(): number {
    return this.held;
  }

  /** How full the store is, from 0 to 1. */
  fill(): number {
    return Math.min(1, this.held / this.maxBytes);
  }

  /** Whether `name` was ever written, while its row lives. */
  has(name: Uint8Array): boolean {
    return this.db.prepare('SELECT 1 FROM parcel_piece WHERE name = ?').get(name) !== undefined;
  }

  /** Whether a piece of `length` bytes fits now. */
  hasRoomFor(length: number): boolean {
    return this.held + length <= this.maxBytes;
  }

  /** Stores a piece of one of PIECE_SIZES under `name`, unless the name was ever written or the store is full. */
  write(name: Uint8Array, piece: Uint8Array, nowSeconds: number): PieceWrite {
    if (name.length !== PIECE_NAME_BYTES || !PIECE_SIZES.includes(piece.length)) throw new RangeError('parcels: bad name or piece length');
    const written = inTransaction(this.db, () => {
      if (this.has(name)) return 'exists';
      if (!this.hasRoomFor(piece.length)) return 'full';
      const insert = this.db.prepare('INSERT OR IGNORE INTO parcel_piece (at, name, stored_hour, bytes, piece) VALUES (?, ?, ?, ?, ?)');
      // A random key: taken already once in 2^47 times, and then drawn again.
      for (;;) {
        const at = randomBytes(6).readUIntBE(0, 6);
        if (Number(insert.run(at, name, Math.floor(nowSeconds / HOUR_S), piece.length, piece).changes) === 1) return 'stored';
      }
    });
    if (written === 'stored') this.held += piece.length;
    return written;
  }

  read(name: Uint8Array): PieceRead {
    const sql = 'SELECT piece, secret FROM parcel_piece WHERE name = ?';
    const row = this.db.prepare(sql).get(name) as { piece: Uint8Array | null; secret: Uint8Array | null } | undefined;
    if (!row) return { kind: 'absent' };
    return row.piece ? { kind: 'piece', piece: row.piece } : { kind: 'gone', secret: row.secret };
  }

  /** Deletes the bytes of the piece whose name `secret` was made into. `gone` also when it already was. */
  erase(name: Uint8Array, secret: Uint8Array): PieceErase {
    if (secret.length !== PIECE_SECRET_BYTES || !timingSafeEqual(pieceName(secret), name)) return 'refused';
    return inTransaction(this.db, () => {
      const row = this.db.prepare('SELECT bytes FROM parcel_piece WHERE name = ?').get(name) as { bytes: number } | undefined;
      if (!row) return 'absent';
      if (row.bytes > 0) {
        this.db.prepare('UPDATE parcel_piece SET piece = NULL, bytes = 0, secret = ? WHERE name = ?').run(secret, name);
        this.held -= row.bytes;
      }
      return 'gone';
    });
  }

  /** A tick at `nowSeconds` (clock.ts), at each round, with the boxes' (mail-server.ts): both see the same breaks. */
  tick(nowSeconds: number): void {
    inTransaction(this.db, () => this.clock.tick(nowSeconds));
  }

  /**
   * Deletes rows (pieces, or what is left of the erased ones) whose time, and the shift of the breaks after them
   * (clock.ts), is over at `nowSeconds`, up to `most`: a piece of the largest size takes some milliseconds. A tick
   * first. Returns how many: fewer than `most`, none is left.
   */
  prune(nowSeconds: number, most = Number.MAX_SAFE_INTEGER): number {
    const sql = 'DELETE FROM parcel_piece WHERE at IN (SELECT at FROM parcel_piece WHERE stored_hour >= ? AND stored_hour < ? LIMIT ?)';
    return inTransaction(this.db, () => {
      this.clock.tick(nowSeconds);
      let removed = 0;
      for (const { from, until } of this.clock.over(nowSeconds)) {
        if (removed < most) removed += Number(this.db.prepare(sql).run(from, until, most - removed).changes);
      }
      if (removed < most) {
        this.held = this.sum();
        this.clock.forget((hour) => this.db.prepare('SELECT 1 FROM parcel_piece WHERE stored_hour < ? LIMIT 1').get(hour) !== undefined);
      }
      return removed;
    });
  }
}
