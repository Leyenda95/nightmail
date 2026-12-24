// MailboxStore: sealed envelopes per addrKey; no user table, nothing links two mailboxes.
// Per message: a random `id` (a counter would leak volume and order), a per-mailbox `seq` cursor (no
// rowid, so no global arrival order), `received_at` set by the server, not the sender, and rounded down to the
// minute (the exact minute is shown; the hour rounding is dropped), `size` for the
// quota (only its bucket is exposed), and `is_read`: read or not as the owner last said (NULL until it says), so a
// restore on another device shows the same mail as read. The app sends these marks in batches at random moments,
// never as it reads, so the server learns little about when someone reads.
// The owner can also delete messages (`delete`): the row goes for good. `seq` comes from `mailbox_seq`, the last one
// each box was given, so a deleted message's `seq` is never given again: a client whose cursor already passed it
// would otherwise never list the new message. `secure_delete` overwrites the freed bytes in the database file. Copies
// can still sit in old WAL frames (automatic checkpoints do not truncate it) until they are overwritten or the daily
// `compact` (VACUUM and `wal_checkpoint(TRUNCATE)`) runs; they stay in the daily snapshot (up to 1 day) and in the
// encrypted daily backups of preprod (the last 3 days): gone from every copy within 4 days.
// `origin` is 'smtp' for mail the server took in by SMTP and NULL for envelopes posted to /deliver. Anyone can seal
// an envelope for a box and post it, so only the server can say a MIME mail came through its SMTP intake; the app
// treats MIME without this mark as from an unchecked sender. The cost: at rest the database tells SMTP mail apart.
// With `drawer` (drawer.ts) each message stored also gets a row in `undownloaded` until it is served once, and what is
// in the mailbox's drawer counts toward its quota; every message, downloaded or not, goes 60 days after it arrived.
import { randomBytes } from 'node:crypto';
import { bucketOfEnvelope } from '@nightmail/core-ts';
import { type Database, inTransaction } from '../storage/db.ts';
import { DRAWER_SCHEMA, TRANCHE_BYTES } from './drawer.ts';

/** Per-mailbox quota, in envelope bytes. Provisional default. */
export const DEFAULT_MAILBOX_QUOTA_BYTES = 300 * 1024 * 1024;
/** Granularity of the stored receipt time: the minute, which is what the interface shows.
 *  The earlier hour rounding is dropped. */
export const RECEIVED_AT_GRANULARITY_SECONDS = 60;

const ADDR_KEY_BYTES = 32;
const ID_BYTES = 16;
const ID_HEX = /^[0-9a-f]{32}$/;

const SCHEMA = `
CREATE TABLE IF NOT EXISTS message (
  addr_key BLOB NOT NULL CHECK (length(addr_key) = ${ADDR_KEY_BYTES}),
  seq INTEGER NOT NULL,
  id BLOB NOT NULL UNIQUE CHECK (length(id) = ${ID_BYTES}),
  received_at INTEGER NOT NULL,
  size INTEGER NOT NULL,
  envelope BLOB NOT NULL,
  is_read INTEGER CHECK (is_read IN (0, 1)),
  origin TEXT CHECK (origin = 'smtp'),
  PRIMARY KEY (addr_key, seq)
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS mailbox_seq (
  addr_key BLOB PRIMARY KEY CHECK (length(addr_key) = ${ADDR_KEY_BYTES}),
  last INTEGER NOT NULL
) WITHOUT ROWID, STRICT;`;

/**
 * Brings `mailbox_seq` up to every box's highest stored `seq`, on every open. Idempotent; it covers a database
 * written before the table existed (every box gets its row, also one that receives nothing afterwards) and one an
 * older server wrote to in between. `WHERE true` keeps the upsert unambiguous to SQLite's parser.
 */
const SYNC_SEQ = `INSERT INTO mailbox_seq (addr_key, last) SELECT addr_key, max(seq) FROM message WHERE true GROUP BY addr_key
  ON CONFLICT (addr_key) DO UPDATE SET last = max(last, excluded.last)`;

/** Added after the first deployments: a database made before it gets the column, NULL (never said) everywhere. */
const ADD_IS_READ = 'ALTER TABLE message ADD COLUMN is_read INTEGER CHECK (is_read IN (0, 1))';
/** Added later still, the same way: mail stored before it has NULL (not known to come from SMTP). */
const ADD_ORIGIN = "ALTER TABLE message ADD COLUMN origin TEXT CHECK (origin = 'smtp')";

/** Most ids one request may mark (`setRead`): with them the signed path stays within its 2048 characters. */
export const MAX_READ_MARKS = 60;
/** Most ids one request may delete (`delete`), for the same reason. */
export const MAX_DELETES = 60;

/** The envelope does not fit in the mailbox quota. */
export class QuotaExceeded extends Error {}

/** Where a message came in: 'smtp' when the server's own SMTP intake sealed it. */
export type Origin = 'smtp';
export type Delivery = { addrKey: Uint8Array; envelope: Uint8Array; origin?: Origin };
/** What a listing shows of a message: id, size bucket, rounded date (Unix seconds), once the owner has said it
 *  whether it is read, and `origin: 'smtp'` for mail taken in by SMTP. */
export type MessageSummary = { id: string; size: number; receivedAt: number; read?: boolean; origin?: Origin };
export type MessagePage = { messages: MessageSummary[]; /** Cursor for the next request. */ next: number };

export type MailboxStoreOptions = {
  quotaBytes?: number;
  randomId?: () => Uint8Array;
  /** Keeps track of the mail nobody has downloaded, for its `Drawer` (NIGHTMAIL_DRAWER=on). */
  drawer?: boolean;
  /** Told of each envelope once it is stored for good, with its `received_at` (the bulletin of news: bulletin.ts). */
  onDelivered?: (addrKey: Uint8Array, receivedAt: number) => void;
};

function requireAddrKey(addrKey: Uint8Array): Uint8Array {
  if (!(addrKey instanceof Uint8Array) || addrKey.length !== ADDR_KEY_BYTES) throw new RangeError('addrKey: expected 32 bytes');
  return addrKey;
}

const isCount = (value: number) => Number.isSafeInteger(value) && value >= 0;

type Row = { seq: number; id: Uint8Array; received_at: number; size: number; is_read: number | null; origin: string | null };

export class MailboxStore {
  private readonly db: Database;
  private readonly quotaBytes: number;
  private readonly randomId: () => Uint8Array;
  private readonly onDelivered: MailboxStoreOptions['onDelivered'];
  private readonly drawer: boolean;
  /** The drawer's tables are there: now in use, or left from when it was. */
  private readonly drawerTables: boolean;
  /** The `received_at` of the last delivery (`deliver`). */
  private lastReceivedAt = 0;

  constructor(db: Database, options: MailboxStoreOptions = {}) {
    this.db = db;
    this.quotaBytes = options.quotaBytes ?? DEFAULT_MAILBOX_QUOTA_BYTES;
    this.randomId = options.randomId ?? (() => randomBytes(ID_BYTES));
    this.onDelivered = options.onDelivered;
    this.drawer = options.drawer ?? false;
    db.exec(SCHEMA);
    if (this.drawer) db.exec(DRAWER_SCHEMA);
    this.drawerTables = db.prepare("SELECT 1 FROM sqlite_schema WHERE name = 'undownloaded'").get() !== undefined;
    const columns = db.prepare("SELECT name FROM pragma_table_info('message')").all() as { name: string }[];
    if (!columns.some((column) => column.name === 'is_read')) db.exec(ADD_IS_READ);
    if (!columns.some((column) => column.name === 'origin')) db.exec(ADD_ORIGIN);
    // Deleted envelopes are overwritten with zeros in the file instead of left in free pages.
    db.exec('PRAGMA secure_delete = ON');
    inTransaction(db, () => db.exec(SYNC_SEQ));
  }

  /** Envelope bytes used by the mailbox. */
  usedBytes(addrKey: Uint8Array): number {
    const row = this.db
      .prepare('SELECT coalesce(sum(size), 0) AS used FROM message WHERE addr_key = ?')
      .get(requireAddrKey(addrKey)) as { used: number };
    if (!this.drawerTables) return row.used;
    const { n } = this.db.prepare('SELECT count(*) AS n FROM drawer_tranche WHERE addr_key = ?').get(addrKey) as { n: number };
    return row.used + n * TRANCHE_BYTES;
  }

  /** Whether there is mail in any drawer. */
  drawersLeft(): boolean {
    return this.drawerTables && this.db.prepare('SELECT 1 FROM drawer_tranche LIMIT 1').get() !== undefined;
  }

  /** Whether an envelope of that length fits in the mailbox. */
  hasRoomFor(addrKey: Uint8Array, envelopeLength: number): boolean {
    return this.usedBytes(addrKey) + envelopeLength <= this.quotaBytes;
  }

  /**
   * Stores one envelope per mailbox, all or none. Deliveries are consumed one at a time so the caller
   * can seal lazily instead of holding every envelope in memory at once.
   * Throws QuotaExceeded if any does not fit. `alsoInTransaction` runs in the same transaction once they are in
   * (a delivery's stamp nullifier, deliver.ts): if it throws, nothing is stored and the error goes to the caller.
   * `nowSeconds` must be the time of this call, not of when the envelope started to arrive: the bulletin of news
   * (bulletin.ts) counts on no envelope ever being stored under a minute that is already over. For the same reason a
   * clock that steps back over the edge of a minute does not take the minute back with it (as `BoxStore.roundHour`
   * with the hour); one further back is followed.
   */
  deliver(deliveries: Iterable<Delivery>, nowSeconds: number, alsoInTransaction?: () => void): void {
    const minute = nowSeconds - (nowSeconds % RECEIVED_AT_GRANULARITY_SECONDS);
    const receivedAt = this.lastReceivedAt - minute === RECEIVED_AT_GRANULARITY_SECONDS ? this.lastReceivedAt : minute;
    const stored: Uint8Array[] = [];
    inTransaction(this.db, () => {
      for (const delivery of deliveries) {
        this.insert(delivery, receivedAt);
        stored.push(delivery.addrKey);
      }
      alsoInTransaction?.();
    });
    this.lastReceivedAt = receivedAt;
    if (this.onDelivered) for (const addrKey of stored) this.onDelivered(addrKey, receivedAt);
  }

  private insert({ addrKey, envelope, origin }: Delivery, receivedAt: number): void {
    bucketOfEnvelope(envelope.length); // only envelope lengths of the table are stored (throws on others)
    if (this.usedBytes(addrKey) + envelope.length > this.quotaBytes) throw new QuotaExceeded('mailbox quota exceeded');
    // Inside `deliver`'s transaction: a failed insert gives the number back too.
    const { last } = this.db
      .prepare(`INSERT INTO mailbox_seq (addr_key, last) VALUES (?, 1)
        ON CONFLICT (addr_key) DO UPDATE SET last = last + 1 RETURNING last`)
      .get(addrKey) as { last: number };
    const id = this.randomId();
    this.db
      .prepare('INSERT INTO message (addr_key, seq, id, received_at, size, envelope, origin) VALUES (?, ?, ?, ?, ?, ?, ?)')
      .run(addrKey, last, id, receivedAt, envelope.length, envelope, origin === 'smtp' ? 'smtp' : null);
    if (this.drawer) this.db.prepare('INSERT INTO undownloaded (addr_key, id, received_at) VALUES (?, ?, ?)').run(addrKey, id, receivedAt);
  }

  /** The message is served (or deleted): it will never go to the drawer. */
  private downloaded(addrKey: Uint8Array, id: Uint8Array): void {
    if (this.drawerTables) this.db.prepare('DELETE FROM undownloaded WHERE addr_key = ? AND id = ?').run(addrKey, id);
  }

  /** Mailbox messages after cursor `since` (0: all), in arrival order, up to `limit`. */
  list(addrKey: Uint8Array, since: number, limit: number): MessagePage {
    if (!isCount(since) || !isCount(limit) || limit === 0) throw new RangeError('list: invalid cursor or limit');
    const rows = this.db
      .prepare('SELECT seq, id, received_at, size, is_read, origin FROM message WHERE addr_key = ? AND seq > ? ORDER BY seq LIMIT ?')
      .all(requireAddrKey(addrKey), since, limit) as Row[];
    const messages = rows.map((row) => ({
      id: Buffer.from(row.id).toString('hex'), size: bucketOfEnvelope(row.size), receivedAt: row.received_at,
      ...(row.is_read !== null && { read: row.is_read === 1 }),
      ...(row.origin === 'smtp' && { origin: 'smtp' as const }),
    }));
    return { messages, next: rows.at(-1)?.seq ?? since };
  }

  /**
   * Marks messages of this mailbox (hex ids) as read and others as unread, all or none: at most `MAX_READ_MARKS` in
   * all, none twice. Ids that are not in this mailbox are ignored. Returns how many it found.
   */
  setRead(addrKey: Uint8Array, read: readonly string[], unread: readonly string[]): number {
    requireAddrKey(addrKey);
    const ids = [...read, ...unread];
    if (ids.length > MAX_READ_MARKS || !ids.every((id) => ID_HEX.test(id)) || new Set(ids).size !== ids.length) {
      throw new RangeError('setRead: invalid ids');
    }
    const update = this.db.prepare('UPDATE message SET is_read = ? WHERE id = ? AND addr_key = ?');
    return inTransaction(this.db, () => {
      let found = 0;
      for (const [value, list] of [[1, read], [0, unread]] as const) {
        for (const id of list) found += Number(update.run(value, Buffer.from(id, 'hex'), addrKey).changes);
      }
      return found;
    });
  }

  /**
   * Deletes messages of this mailbox (hex ids) for good, all or none: at most `MAX_DELETES`, none twice. Ids that are
   * not in this mailbox are ignored (a request repeated after a lost answer finds nothing). Their bytes stop counting
   * toward the quota at once, and their `seq` is never given again. Returns how many it deleted.
   */
  delete(addrKey: Uint8Array, ids: readonly string[]): number {
    requireAddrKey(addrKey);
    if (ids.length > MAX_DELETES || !ids.every((id) => ID_HEX.test(id)) || new Set(ids).size !== ids.length) {
      throw new RangeError('delete: invalid ids');
    }
    const remove = this.db.prepare('DELETE FROM message WHERE id = ? AND addr_key = ?');
    return inTransaction(this.db, () => {
      let found = 0;
      for (const id of ids) {
        found += Number(remove.run(Buffer.from(id, 'hex'), addrKey).changes);
        this.downloaded(addrKey, Buffer.from(id, 'hex'));
      }
      return found;
    });
  }

  /** Envelope length of a message in this mailbox (hex id), without reading it; or undefined. */
  envelopeSize(addrKey: Uint8Array, id: string): number | undefined {
    if (!ID_HEX.test(id)) return undefined;
    const row = this.db
      .prepare('SELECT size FROM message WHERE id = ? AND addr_key = ?')
      .get(Buffer.from(id, 'hex'), requireAddrKey(addrKey)) as { size: number } | undefined;
    return row?.size;
  }

  /** Encrypted envelope of a message in this mailbox (hex id), or undefined. */
  get(addrKey: Uint8Array, id: string): Uint8Array | undefined {
    if (!ID_HEX.test(id)) return undefined;
    const row = this.db
      .prepare('SELECT envelope FROM message WHERE id = ? AND addr_key = ?')
      .get(Buffer.from(id, 'hex'), requireAddrKey(addrKey)) as { envelope: Uint8Array } | undefined;
    if (row) this.downloaded(addrKey, Buffer.from(id, 'hex'));
    return row?.envelope;
  }
}
