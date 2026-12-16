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
//   for any other pack.
// - A pack lives `retentionS` (7 days) from its commit, whatever is done with it; one never committed, `stagingS`.
// - A pack goes at once (its row), its chunks a few at a time (`sweep`): overwriting 256 MiB in one go would hold the
//   whole server for over a second.
// - `maxChunks` bounds a pack and `maxTotalChunks` all of them, counted when a pack begins.
import { createHash, createPublicKey, verify } from 'node:crypto';
import { type Database, inTransaction } from '../storage/db.ts';

export const PACK_ID_BYTES = 32;
export const PACK_UPLOAD_BYTES = 16;
export const PACK_CHUNK_BYTES = 262_144;
export const PACK_DIGEST_BYTES = 32;
const SIGNATURE_BYTES = 64;
const DOMAIN = Buffer.from('nightmail/pack/v1', 'utf8');
/** DER prefix of an Ed25519 SubjectPublicKeyInfo: the 32 raw key bytes follow. */
const ED25519_SPKI = Buffer.from('302a300506032b6570032100', 'hex');
const HOUR_S = 3_600;
const DAY_S = 24 * HOUR_S;

export const DEFAULT_PACK_RETENTION_S = 7 * DAY_S;
export const DEFAULT_PACK_STAGING_S = 2 * DAY_S;
/** 256 MiB. Provisional. */
export const DEFAULT_MAX_PACK_CHUNKS = 1_024;
/** 10 GiB. Provisional. */
export const DEFAULT_MAX_TOTAL_CHUNKS = 40_960;

export type PackOp = 'begin' | 'commit' | 'delete';
const OP_BYTE: Record<PackOp, number> = { begin: 1, commit: 2, delete: 3 };
/** What each signed request carries after the upload: the number of chunks, the digest, nothing. */
const OP_ARGUMENT: Record<PackOp, number> = { begin: 4, commit: PACK_DIGEST_BYTES, delete: 0 };

/** Bytes of the body of a signed request: upload ‖ argument ‖ signature. */
export const packOpBytes = (op: PackOp): number => PACK_UPLOAD_BYTES + OP_ARGUMENT[op] + SIGNATURE_BYTES;

/** The upload and the argument of a request signed by the key `id`; null for anything else. */
export function signedPackOp(op: PackOp, id: Uint8Array, body: Uint8Array): { upload: Buffer; argument: Buffer } | null {
  if (id.length !== PACK_ID_BYTES || body.length !== packOpBytes(op)) return null;
  const signed = body.subarray(0, body.length - SIGNATURE_BYTES);
  const message = Buffer.concat([DOMAIN, Buffer.of(OP_BYTE[op]), id, signed]);
  try {
    const key = createPublicKey({ key: Buffer.concat([ED25519_SPKI, id]), format: 'der', type: 'spki' });
    if (!verify(null, message, key, body.subarray(signed.length))) return null;
  } catch {
    return null;
  }
  return { upload: Buffer.from(signed.subarray(0, PACK_UPLOAD_BYTES)), argument: Buffer.from(signed.subarray(PACK_UPLOAD_BYTES)) };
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
  digest BLOB CHECK ((digest IS NOT NULL) = (committed = 1)),
  expires_at INTEGER NOT NULL,
  PRIMARY KEY (id, committed)
) STRICT;
CREATE TABLE IF NOT EXISTS pack_chunk (
  upload BLOB NOT NULL,
  position INTEGER NOT NULL CHECK (position >= 0),
  digest BLOB NOT NULL CHECK (length(digest) = 32),
  chunk BLOB NOT NULL CHECK (length(chunk) = ${PACK_CHUNK_BYTES}),
  PRIMARY KEY (upload, position)
) STRICT;`;

export type PackStoreOptions = { retentionS?: number; stagingS?: number; maxChunks?: number; maxTotalChunks?: number };
export type PackBegin = 'begun' | 'too_large' | 'full' | 'exists';
export type PackPut = 'stored' | 'absent';
export type PackCommit = 'committed' | 'incomplete' | 'absent';
export type PackState = { upload: Uint8Array; chunks: number; expiresAt: number };
type Row = { id: Uint8Array; committed: number; upload: Uint8Array; chunks: number; digest: Uint8Array | null; expires_at: number };

export class PackStore {
  readonly maxChunks: number;
  private readonly db: Database;
  private readonly retentionS: number;
  private readonly stagingS: number;
  private readonly maxTotalChunks: number;

  constructor(db: Database, options: PackStoreOptions = {}) {
    this.db = db;
    this.retentionS = options.retentionS ?? DEFAULT_PACK_RETENTION_S;
    this.stagingS = options.stagingS ?? DEFAULT_PACK_STAGING_S;
    this.maxChunks = options.maxChunks ?? DEFAULT_MAX_PACK_CHUNKS;
    this.maxTotalChunks = options.maxTotalChunks ?? DEFAULT_MAX_TOTAL_CHUNKS;
    for (const seconds of [this.retentionS, this.stagingS]) {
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

  /** A pack of `chunks` chunks begins beside the one there; one begun before and not committed goes, unless it is this. */
  begin(id: Uint8Array, upload: Uint8Array, chunks: number, nowSeconds: number): PackBegin {
    if (!Number.isSafeInteger(chunks) || chunks < 1 || chunks > this.maxChunks) return 'too_large';
    return inTransaction(this.db, () => {
      const known = this.db.prepare('SELECT * FROM pack WHERE upload = ?').get(upload) as Row | undefined;
      if (known) return Buffer.from(known.id).equals(id) && known.chunks === chunks ? 'begun' : 'exists';
      const staged = this.row(id, 0);
      const { n } = this.db.prepare('SELECT coalesce(sum(chunks), 0) AS n FROM pack').get() as { n: number };
      if (n - (staged?.chunks ?? 0) + chunks > this.maxTotalChunks) return 'full';
      // An upload whose chunks are still being swept cannot come back with them.
      if (this.db.prepare('SELECT 1 FROM pack_chunk WHERE upload = ? LIMIT 1').get(upload)) return 'exists';
      if (staged) this.drop(staged.upload);
      this.db.prepare('INSERT INTO pack (id, committed, upload, chunks, expires_at) VALUES (?, 0, ?, ?, ?)')
        .run(id, upload, chunks, this.until(nowSeconds, this.stagingS));
      return 'begun';
    });
  }

  /** One chunk of a pack begun and not committed; the same position again replaces it. */
  put(id: Uint8Array, upload: Uint8Array, position: number, chunk: Uint8Array): PackPut {
    return inTransaction(this.db, () => {
      const staged = this.row(id, 0);
      if (!staged || !Buffer.from(staged.upload).equals(upload) || position >= staged.chunks) return 'absent';
      this.db
        .prepare(`INSERT INTO pack_chunk (upload, position, digest, chunk) VALUES (?, ?, ?, ?)
                  ON CONFLICT (upload, position) DO UPDATE SET digest = excluded.digest, chunk = excluded.chunk`)
        .run(upload, position, createHash('sha256').update(chunk).digest(), chunk);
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
    const sql = `DELETE FROM pack_chunk WHERE rowid IN
                 (SELECT rowid FROM pack_chunk WHERE upload NOT IN (SELECT upload FROM pack) LIMIT ?)`;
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
