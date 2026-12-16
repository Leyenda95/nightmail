// Conversation lists (NIGHTMAIL_BOXES=on): one sealed block of a fixed size per profile, where its
// app keeps which conversations it has, so that the 24 words alone find their private boxes again. It holds no mail.
//
// To the server a list is an opaque record under a name that says nothing:
//   list id (32)  an Ed25519 public key only the profile's 24 words give (apps/desktop/src-tauri/src/mail/
//                 conversations.rs). It is no address's key, nor derived from one.
//   record (LIST_RECORD_BYTES, always): revision (8, big-endian) ‖ signature (64) ‖ nonce (12) ‖ ciphertext ‖ tag (16)
//     signature   Ed25519 by the id over "nightmail/list/v1" ‖ id ‖ record without the signature.
//
// - Replaced, never edited: a write is taken only if its revision is the stored one plus one (1 for a new list), so
//   of two devices writing at once the second is told (`changed`), reads the other's and writes both's. An old record
//   seen on its way cannot be put back.
// - Kept until `retentionS` (400 days) after its last write; only the day of that write is stored.
// - `maxLists` bounds the table.
import { createPublicKey, verify } from 'node:crypto';
import { type Database, inTransaction } from '../storage/db.ts';

export const LIST_ID_BYTES = 32;
export const LIST_RECORD_BYTES = 65_536;
const REVISION_BYTES = 8;
const SIGNATURE_END = REVISION_BYTES + 64;
const RECORD_DOMAIN = Buffer.from('nightmail/list/v1', 'utf8');
/** DER prefix of an Ed25519 SubjectPublicKeyInfo: the 32 raw key bytes follow. */
const ED25519_SPKI = Buffer.from('302a300506032b6570032100', 'hex');
const DAY_S = 86_400;

export const DEFAULT_LIST_RETENTION_S = 400 * DAY_S;
/** About 1.3 GB of records. Provisional. */
export const DEFAULT_MAX_LISTS = 20_000;

/** The revision of a whole record signed by the key `id`; null for anything else. */
export function signedRevision(id: Uint8Array, record: Uint8Array): number | null {
  if (id.length !== LIST_ID_BYTES || record.length !== LIST_RECORD_BYTES) return null;
  const revision = Buffer.from(record.subarray(0, REVISION_BYTES)).readBigUInt64BE();
  if (revision < 1n || revision > BigInt(Number.MAX_SAFE_INTEGER)) return null;
  const message = Buffer.concat([RECORD_DOMAIN, id, record.subarray(0, REVISION_BYTES), record.subarray(SIGNATURE_END)]);
  try {
    const key = createPublicKey({ key: Buffer.concat([ED25519_SPKI, id]), format: 'der', type: 'spki' });
    return verify(null, message, key, record.subarray(REVISION_BYTES, SIGNATURE_END)) ? Number(revision) : null;
  } catch {
    return null;
  }
}

const SCHEMA = `
CREATE TABLE IF NOT EXISTS conversation_list (
  id BLOB PRIMARY KEY CHECK (length(id) = ${LIST_ID_BYTES}),
  revision INTEGER NOT NULL,
  written_day INTEGER NOT NULL,
  record BLOB NOT NULL CHECK (length(record) = ${LIST_RECORD_BYTES})
) WITHOUT ROWID, STRICT;`;

export type ListStoreOptions = { retentionS?: number; maxLists?: number };
export type ListWrite = 'stored' | 'changed' | 'full';

export class ListStore {
  private readonly db: Database;
  private readonly retentionS: number;
  private readonly maxLists: number;

  constructor(db: Database, options: ListStoreOptions = {}) {
    this.db = db;
    this.retentionS = options.retentionS ?? DEFAULT_LIST_RETENTION_S;
    this.maxLists = options.maxLists ?? DEFAULT_MAX_LISTS;
    if (!Number.isSafeInteger(this.retentionS) || this.retentionS < DAY_S) throw new RangeError('lists: retention of at least one day');
    if (!Number.isSafeInteger(this.maxLists) || this.maxLists < 1) throw new RangeError('lists: expected a positive number of lists');
    db.exec(SCHEMA);
    db.exec('PRAGMA secure_delete = ON');
  }

  read(id: Uint8Array): Uint8Array | undefined {
    return (this.db.prepare('SELECT record FROM conversation_list WHERE id = ?').get(id) as { record: Uint8Array } | undefined)?.record;
  }

  /** Puts a record already checked (`signedRevision`) in place of the one before it, all or nothing. */
  write(id: Uint8Array, revision: number, record: Uint8Array, nowSeconds: number): ListWrite {
    return inTransaction(this.db, () => {
      const stored = this.db.prepare('SELECT revision FROM conversation_list WHERE id = ?').get(id) as { revision: number } | undefined;
      if (revision !== (stored?.revision ?? 0) + 1) return 'changed';
      if (!stored && (this.db.prepare('SELECT count(*) AS n FROM conversation_list').get() as { n: number }).n >= this.maxLists) return 'full';
      this.db
        .prepare(`INSERT INTO conversation_list (id, revision, written_day, record) VALUES (?, ?, ?, ?)
                  ON CONFLICT (id) DO UPDATE SET revision = excluded.revision, written_day = excluded.written_day, record = excluded.record`)
        .run(id, revision, Math.floor(nowSeconds / DAY_S), record);
      return 'stored';
    });
  }

  /** Deletes every list not written for `retentionS`. Returns how many. */
  prune(nowSeconds: number): number {
    const oldestKept = Math.floor((nowSeconds - this.retentionS) / DAY_S);
    return Number(this.db.prepare('DELETE FROM conversation_list WHERE written_day < ?').run(oldestKept).changes);
  }
}
