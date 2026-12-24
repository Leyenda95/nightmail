// Backpacks (NIGHTMAIL_BOXES=on): a sealed copy of a profile's history, uploaded only when its
// owner asks (or pairs a new device) and kept a few days. One per profile.
//
// To the server a pack is some opaque chunks of one size under a name that says nothing:
//   pack id (32)   an Ed25519 public key only the profile's 24 words give (apps/desktop/src-tauri/src/mail/packs.rs).
//                  It is no address's key, nor derived from one, nor the conversation list's.
//   upload (16)    random, one per pack made. Whoever knows it may put and read its chunks: only the profile does.
//   chunk          PACK_CHUNK_BYTES, always; the app fills the last one up.
//
// - Begun, filled and committed: the new pack is put beside the one there, in any order and over as many connections
//   as it takes, and only a commit naming the digest of every chunk puts it in its place, all at once. Cut half way,
//   the one before it is still whole; the rest can follow later (`missing`).
// - Beginning, committing and deleting are signed by the id and name the upload, so one seen on its way is of no use
//   for any other pack. What is signed also names this server (its mail domain) and the server's time, rounded down
//   to PACK_OP_WINDOW_S: an order kept is of no use on another server, nor here after some twenty minutes.
// - A pack lives `retentionS` (7 days) from its commit, whatever is done with it; one never committed, `stagingS`.
// - A pack goes at once (its row), its chunks a few at a time (`sweep`): overwriting 256 MiB in one go would hold the
//   whole server for over a second.
// - **Room**. `maxChunks` bounds a pack and `maxTotalChunks` all of them. A pack in place counts all its
//   chunks. One being uploaded counts the chunks it has, and while it is *held* `reserveChunks` more (up to its
//   size): it is held for `holdS` (an hour, to the hour) from its begin and from each new chunk. So a pack begun and
//   left counts nothing after its hold, but its own chunks, and one being uploaded always finds room for its next
//   ones unless everything is really taken. Before, a begin held its whole size for two days, and forty begins with
//   keys of their own, never followed by a chunk, left no room for anybody. A begin again (the app does one each
//   time it goes on) holds it again, if there is room; a chunk that finds none is refused as `full`.
// - A pack's chunks may be written `2 × chunks + 16` times at most (repeats included): one upload cannot spend the cap
//   of everyone's chunk writes alone.
// - **A file of its own** (`packFile`), as the parcels (boxes/parcels.ts): never compacted nor copied for
//   backups, so up to 10 GiB of chunks neither lengthen the daily compaction that stops the server nor the copy. A
//   server put back from a copy has lost the packs, which their apps upload again. The chunks have a random key and
//   the packs no rowid: the rows keep no order of arrival.
import { createHash, randomBytes } from 'node:crypto';
import { type Database, inTransaction } from '../storage/db.ts';
import { signedBy } from './format.ts';

export const PACK_ID_BYTES = 32;
export const PACK_UPLOAD_BYTES = 16;
export const PACK_CHUNK_BYTES = 262_144;
export const PACK_DIGEST_BYTES = 32;
const SIGNATURE_BYTES = 64;
const TIME_BYTES = 8;
const DOMAIN = Buffer.from('nightmail/pack/v2', 'utf8');
/** What the time of a signed request is rounded down to; one of this window, the one before or the one after is good. */
export const PACK_OP_WINDOW_S = 600;
const HOUR_S = 3_600;
const DAY_S = 24 * HOUR_S;

export const DEFAULT_PACK_RETENTION_S = 7 * DAY_S;
export const DEFAULT_PACK_STAGING_S = 2 * DAY_S;
/** How long a pack being uploaded holds its room after its begin or its last new chunk (see the header). */
export const DEFAULT_PACK_HOLD_S = HOUR_S;
/** Chunks a pack being uploaded holds beyond the ones it has, while it is held: 16 MiB. */
export const DEFAULT_PACK_RESERVE_CHUNKS = 64;
/** Writes of chunks a pack may take, repeats included. */
export const maxPutsOf = (chunks: number): number => 2 * chunks + 16;
/** 256 MiB. Provisional. */
export const DEFAULT_MAX_PACK_CHUNKS = 1_024;
/** 10 GiB. Provisional. */
export const DEFAULT_MAX_TOTAL_CHUNKS = 40_960;

export type PackOp = 'begin' | 'commit' | 'delete';
const OP_BYTE: Record<PackOp, number> = { begin: 1, commit: 2, delete: 3 };
/** What each signed request carries after the upload: the number of chunks, the digest, nothing. */
const OP_ARGUMENT: Record<PackOp, number> = { begin: 4, commit: PACK_DIGEST_BYTES, delete: 0 };

/** Bytes of the body of a signed request: upload ‖ argument ‖ time (8, big-endian seconds) ‖ signature. */
export const packOpBytes = (op: PackOp): number => PACK_UPLOAD_BYTES + OP_ARGUMENT[op] + TIME_BYTES + SIGNATURE_BYTES;

/** What a request is signed over: domain ‖ op ‖ id ‖ length of the server's name (1) ‖ name ‖ upload ‖ argument ‖ time. */
export function packOpMessage(op: PackOp, id: Uint8Array, server: string, signed: Uint8Array): Buffer {
  const name = Buffer.from(server.toLowerCase(), 'utf8');
  if (name.length > 255) throw new RangeError('packs: a server name of at most 255 bytes');
  return Buffer.concat([DOMAIN, Buffer.of(OP_BYTE[op]), id, Buffer.of(name.length), name, signed]);
}

/**
 * The upload and the argument of a request signed by the key `id` for the server `server` (its mail domain) at a time
 * near `nowSeconds`; `stale` for one rightly signed for another time (the app asks the time and signs again); null
 * for anything else.
 */
export function signedPackOp(
  op: PackOp,
  id: Uint8Array,
  body: Uint8Array,
  server: string,
  nowSeconds: number,
): { upload: Buffer; argument: Buffer } | 'stale' | null {
  if (id.length !== PACK_ID_BYTES || body.length !== packOpBytes(op)) return null;
  const signed = body.subarray(0, body.length - SIGNATURE_BYTES);
  if (!signedBy(id, packOpMessage(op, id, server, signed), body.subarray(signed.length))) return null;
  const said = Buffer.from(signed.subarray(signed.length - TIME_BYTES)).readBigUInt64BE();
  const window = BigInt(nowSeconds - (nowSeconds % PACK_OP_WINDOW_S));
  const apart = said > window ? said - window : window - said;
  if (said % BigInt(PACK_OP_WINDOW_S) !== 0n || apart > BigInt(PACK_OP_WINDOW_S)) return 'stale';
  const argument = signed.subarray(PACK_UPLOAD_BYTES, signed.length - TIME_BYTES);
  return { upload: Buffer.from(signed.subarray(0, PACK_UPLOAD_BYTES)), argument: Buffer.from(argument) };
}

/** The digest a commit names: SHA-256 of the SHA-256 of every chunk, in order. */
export function packDigest(chunkDigests: readonly Uint8Array[]): Buffer {
  const hash = createHash('sha256');
  for (const digest of chunkDigests) hash.update(digest);
  return hash.digest();
}

const SCHEMA = `
CREATE TABLE IF NOT EXISTS pack (
  id BLOB NOT NULL CHECK (length(id) = ${PACK_ID_BYTES}),
  committed INTEGER NOT NULL CHECK (committed IN (0, 1)),
  upload BLOB NOT NULL UNIQUE CHECK (length(upload) = ${PACK_UPLOAD_BYTES}),
  chunks INTEGER NOT NULL CHECK (chunks >= 1),
  uploaded INTEGER NOT NULL CHECK (uploaded >= 0 AND uploaded <= chunks),
  puts INTEGER NOT NULL CHECK (puts >= 0),
  digest BLOB CHECK ((digest IS NOT NULL) = (committed = 1)),
  expires_at INTEGER NOT NULL,
  held_until INTEGER NOT NULL,
  PRIMARY KEY (id, committed)
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS pack_chunk (
  at INTEGER PRIMARY KEY,
  upload BLOB NOT NULL,
  position INTEGER NOT NULL CHECK (position >= 0),
  digest BLOB NOT NULL CHECK (length(digest) = 32),
  chunk BLOB NOT NULL CHECK (length(chunk) = ${PACK_CHUNK_BYTES}),
  UNIQUE (upload, position)
) STRICT;`;

export type PackStoreOptions = {
  retentionS?: number;
  stagingS?: number;
  maxChunks?: number;
  maxTotalChunks?: number;
  holdS?: number;
  reserveChunks?: number;
};
export type PackBegin = 'begun' | 'too_large' | 'full' | 'exists';
/** `full`: no room for one more chunk; `limited`: this pack's chunks were written `maxPutsOf` times already. */
export type PackPut = 'stored' | 'absent' | 'full' | 'limited';
export type PackCommit = 'committed' | 'incomplete' | 'absent';
export type PackState = { upload: Uint8Array; chunks: number; expiresAt: number };
type Row = {
  id: Uint8Array; committed: number; upload: Uint8Array; chunks: number; uploaded: number; puts: number;
  digest: Uint8Array | null; expires_at: number; held_until: number;
};
const NO_UPLOAD = Buffer.alloc(0);

export class PackStore {
  readonly maxChunks: number;
  private readonly db: Database;
  private readonly retentionS: number;
  private readonly stagingS: number;
  private readonly maxTotalChunks: number;
  private readonly holdS: number;
  private readonly reserveChunks: number;

  constructor(db: Database, options: PackStoreOptions = {}) {
    this.db = db;
    this.retentionS = options.retentionS ?? DEFAULT_PACK_RETENTION_S;
    this.stagingS = options.stagingS ?? DEFAULT_PACK_STAGING_S;
    this.maxChunks = options.maxChunks ?? DEFAULT_MAX_PACK_CHUNKS;
    this.maxTotalChunks = options.maxTotalChunks ?? DEFAULT_MAX_TOTAL_CHUNKS;
    this.holdS = options.holdS ?? DEFAULT_PACK_HOLD_S;
    this.reserveChunks = options.reserveChunks ?? DEFAULT_PACK_RESERVE_CHUNKS;
    if (!Number.isSafeInteger(this.reserveChunks) || this.reserveChunks < 1) throw new RangeError('packs: expected a positive reserve');
    for (const seconds of [this.retentionS, this.stagingS, this.holdS]) {
      if (!Number.isSafeInteger(seconds) || seconds < HOUR_S) throw new RangeError('packs: kept at least one hour');
    }
    if (!Number.isSafeInteger(this.maxChunks) || this.maxChunks < 1 || !Number.isSafeInteger(this.maxTotalChunks) || this.maxTotalChunks < this.maxChunks) {
      throw new RangeError('packs: expected a positive number of chunks, all packs together no fewer than one');
    }
    db.exec(SCHEMA);
    db.exec('PRAGMA secure_delete = ON');
  }

  private row(id: Uint8Array, committed: 0 | 1): Row | undefined {
    return this.db.prepare('SELECT * FROM pack WHERE id = ? AND committed = ?').get(id, committed) as Row | undefined;
  }

  private drop(upload: Uint8Array): void {
    this.db.prepare('DELETE FROM pack WHERE upload = ?').run(upload);
  }

  /** The hour its time is over, rounded up: nothing finer about when its owner was here is kept. */
  private until(nowSeconds: number, seconds: number): number {
    return Math.ceil((nowSeconds + seconds) / HOUR_S) * HOUR_S;
  }

  /** What a pack being uploaded counts against `maxTotalChunks` while it is held (see the header). */
  private weight(chunks: number, uploaded: number): number {
    return Math.min(chunks, uploaded + this.reserveChunks);
  }

  /** Chunks every pack but `except` counts now: in place, all; being uploaded, its own and, while held, its reserve. */
  private used(nowSeconds: number, except: Uint8Array = NO_UPLOAD): number {
    const sql = `SELECT coalesce(sum(CASE WHEN committed = 1 THEN chunks WHEN held_until > ? THEN min(chunks, uploaded + ?) ELSE uploaded END), 0) AS n
                 FROM pack WHERE upload != ?`;
    return (this.db.prepare(sql).get(nowSeconds, this.reserveChunks, except) as { n: number }).n;
  }

  /**
   * A pack of `chunks` chunks begins beside the one there; one begun before and not committed goes, unless it is this.
   * This one again holds it again (if its hold was over, only with room for it).
   */
  begin(id: Uint8Array, upload: Uint8Array, chunks: number, nowSeconds: number): PackBegin {
    if (!Number.isSafeInteger(chunks) || chunks < 1 || chunks > this.maxChunks) return 'too_large';
    return inTransaction(this.db, () => {
      const known = this.db.prepare('SELECT * FROM pack WHERE upload = ?').get(upload) as Row | undefined;
      if (known) {
        if (!Buffer.from(known.id).equals(id) || known.chunks !== chunks) return 'exists';
        if (known.committed === 1 || known.held_until > nowSeconds) return 'begun';
        if (this.used(nowSeconds, upload) + this.weight(known.chunks, known.uploaded) > this.maxTotalChunks) return 'full';
        this.db.prepare('UPDATE pack SET held_until = ? WHERE upload = ?').run(this.until(nowSeconds, this.holdS), upload);
        return 'begun';
      }
      const staged = this.row(id, 0);
      if (this.used(nowSeconds, staged?.upload) + this.weight(chunks, 0) > this.maxTotalChunks) return 'full';
      // An upload whose chunks are still being swept cannot come back with them.
      if (this.db.prepare('SELECT 1 FROM pack_chunk WHERE upload = ? LIMIT 1').get(upload)) return 'exists';
      if (staged) this.drop(staged.upload);
      this.db.prepare(`INSERT INTO pack (id, committed, upload, chunks, uploaded, puts, expires_at, held_until)
                       VALUES (?, 0, ?, ?, 0, 0, ?, ?)`)
        .run(id, upload, chunks, this.until(nowSeconds, this.stagingS), this.until(nowSeconds, this.holdS));
      return 'begun';
    });
  }

  /** Whether a chunk at `position` of this upload would be taken (before its body is read): begun, not committed. */
  accepts(id: Uint8Array, upload: Uint8Array, position: number): boolean {
    const staged = this.row(id, 0);
    return staged !== undefined && Buffer.from(staged.upload).equals(upload) && position < staged.chunks;
  }

  /**
   * One chunk of a pack begun and not committed; the same position again replaces it. A new one holds the pack again
   * and needs room for it (`full`); no more than `maxPutsOf` writes per pack (`limited`).
   */
  put(id: Uint8Array, upload: Uint8Array, position: number, chunk: Uint8Array, nowSeconds: number): PackPut {
    return inTransaction(this.db, () => {
      const staged = this.row(id, 0);
      if (!staged || !Buffer.from(staged.upload).equals(upload) || position >= staged.chunks) return 'absent';
      if (staged.puts >= maxPutsOf(staged.chunks)) return 'limited';
      const digest = createHash('sha256').update(chunk).digest();
      const replaced = this.db.prepare('UPDATE pack_chunk SET digest = ?, chunk = ? WHERE upload = ? AND position = ?').run(digest, chunk, upload, position);
      if (Number(replaced.changes) === 1) {
        this.db.prepare('UPDATE pack SET puts = puts + 1 WHERE upload = ?').run(upload);
        return 'stored';
      }
      if (this.used(nowSeconds, upload) + this.weight(staged.chunks, staged.uploaded + 1) > this.maxTotalChunks) return 'full';
      const insert = this.db.prepare('INSERT OR IGNORE INTO pack_chunk (at, upload, position, digest, chunk) VALUES (?, ?, ?, ?, ?)');
      // A random key, so the rows keep no order of arrival: taken already once in 2^47 times, and then drawn again.
      while (Number(insert.run(randomBytes(6).readUIntBE(0, 6), upload, position, digest, chunk).changes) !== 1);
      this.db.prepare('UPDATE pack SET uploaded = uploaded + 1, puts = puts + 1, held_until = ? WHERE upload = ?')
        .run(this.until(nowSeconds, this.holdS), upload);
      return 'stored';
    });
  }

  /** The pack begun takes the place of the one there, if every chunk is here and they are the ones `digest` says. */
  commit(id: Uint8Array, upload: Uint8Array, digest: Uint8Array, nowSeconds: number): PackCommit {
    return inTransaction(this.db, () => {
      const current = this.row(id, 1);
      // Asked again: its answer was lost.
      if (current && Buffer.from(current.upload).equals(upload)) return Buffer.from(current.digest!).equals(digest) ? 'committed' : 'absent';
      const staged = this.row(id, 0);
      if (!staged || !Buffer.from(staged.upload).equals(upload)) return 'absent';
      const rows = this.db.prepare('SELECT digest FROM pack_chunk WHERE upload = ? ORDER BY position').all(upload) as { digest: Uint8Array }[];
      if (rows.length !== staged.chunks || !packDigest(rows.map((row) => row.digest)).equals(digest)) return 'incomplete';
      if (current) this.drop(current.upload);
      this.db.prepare('UPDATE pack SET committed = 1, digest = ?, expires_at = ? WHERE upload = ?')
        .run(digest, this.until(nowSeconds, this.retentionS), upload);
      return 'committed';
    });
  }

  /** Deletes that pack of `id`, committed or not. False: there was none. */
  delete(id: Uint8Array, upload: Uint8Array): boolean {
    return inTransaction(this.db, () => {
      const found = [this.row(id, 0), this.row(id, 1)].some((row) => row && Buffer.from(row.upload).equals(upload));
      if (found) this.drop(upload);
      return found;
    });
  }

  /** The pack in place, and the one begun with the positions it misses. */
  state(id: Uint8Array): { current: PackState | null; staged: (PackState & { missing: number[] }) | null } {
    const of = (row: Row | undefined): PackState | null => row ? { upload: row.upload, chunks: row.chunks, expiresAt: row.expires_at } : null;
    const staged = of(this.row(id, 0));
    if (!staged) return { current: of(this.row(id, 1)), staged: null };
    const rows = this.db.prepare('SELECT position FROM pack_chunk WHERE upload = ?').all(staged.upload) as { position: number }[];
    const here = new Set(rows.map((row) => row.position));
    const missing = Array.from({ length: staged.chunks }, (_, position) => position).filter((position) => !here.has(position));
    return { current: of(this.row(id, 1)), staged: { ...staged, missing } };
  }

  /** A chunk of the pack in place. */
  read(id: Uint8Array, upload: Uint8Array, position: number): Uint8Array | undefined {
    const row = this.db
      .prepare(`SELECT c.chunk FROM pack_chunk c JOIN pack p ON p.upload = c.upload
                WHERE p.id = ? AND p.committed = 1 AND c.upload = ? AND c.position = ?`)
      .get(id, upload, position) as { chunk: Uint8Array } | undefined;
    return row?.chunk;
  }

  /** Deletes up to `most` chunks of packs already gone. Returns how many: fewer than `most`, none is left. */
  sweep(most: number): number {
    const sql = `DELETE FROM pack_chunk WHERE at IN
                 (SELECT at FROM pack_chunk WHERE upload NOT IN (SELECT upload FROM pack) LIMIT ?)`;
    return Number(this.db.prepare(sql).run(most).changes);
  }

  /** Deletes every pack whose time is over. Returns how many. */
  prune(nowSeconds: number): number {
    return inTransaction(this.db, () => {
      const over = this.db.prepare('SELECT upload FROM pack WHERE expires_at <= ?').all(nowSeconds) as { upload: Uint8Array }[];
      for (const { upload } of over) this.drop(upload);
      return over.length;
    });
  }
}
