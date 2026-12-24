// Bulletin of news: which mailboxes got mail lately, told so that only each mailbox's owner can recognise its own.
//
// Why: an app that asks every one of its mailboxes "anything new?" every few seconds shows the server, per mailbox, when
// its owner is connected, and mailboxes that come and go together belong to one person.
// With the bulletin the app downloads one list, the same for everybody and unsigned, and only asks a mailbox when the
// list says it has mail: the server then sees reads of mailboxes it already knew had mail, not sessions.
//
// - **Tag key**: each mailbox has a 32-byte key only its owner and this server know:
//   `HMAC-SHA256(secret, "nightmail/bulletin/key/v1" ‖ addrKey)`, `secret` being 32 random bytes this server keeps
//   (table `bulletin_secret`). The owner learns it in its signed listing (`bulletin.key`, mailbox-api.ts), never
//   anyone else.
// - **Tag**: a message that arrives in minute `m` (its stored `received_at` / 60, already rounded: store.ts) puts
//   the first 8 bytes of `HMAC-SHA256(key, "nightmail/bulletin/tag/v1" ‖ m as 8 bytes big-endian)` in the bulletin.
//   Without the key a tag is noise: nobody else can tell whose it is, nor that two tags (two minutes) are one mailbox's.
//   Two messages to one mailbox in one minute give one tag.
// - **The bulletin** (`GET /v1/bulletin`: the last `recentS`, 2 hours; `GET /v1/bulletin/full`: the last `windowS`,
//   7 days; `GET /v1/bulletin?from=<s>`: only from `s` on, what an app already following it needs), `application/octet-stream`:
//
//       "NMB1" ‖ id (8) ‖ now (8, big-endian Unix seconds) ‖ from (8, same) ‖ count (4, big-endian) ‖ count × tag (8)
//
//   `id` names the secret (the app's keys are for that one: another id means asking for them again), `from` is a
//   whole minute: the bulletin holds every tag of that minute and later ones. Tags go sorted by their bytes, so
//   neither the arrival order nor the minute of each shows.
// - **The operator's notice** (detour.ts), when there is one: its 90 bytes after the tags, in every bulletin alike. It
//   goes here because every app downloads this all the time, whatever it has waiting, and without the store of boxes.
//
// - **Only what is new** (`from`): an app that read a bulletin a moment ago needs only the minutes since, not the
//   2 hours again (with 10,000 tags in 2 hours, every 20 s: ~230 MB a day of the same tags). `from` must be a whole
//   multiple of `FROM_STEP_S` (5 minutes since 1970), so the apps online at one time all ask for the same one or two
//   values and a request does not tell when that app read the one before: what it asks for is the last such moment
//   before the minute it had read up to. A `from` older than `recentS` gets the short bulletin (the same one, from
//   the same cache), one ahead of the clock the bulletin from this moment's step; so there are some 25 values, each
//   built once and served to everybody for `cacheMs`.
//
// Nothing new is stored but the secret: the tags are worked out from `message` (mailbox and minute, which it already
// holds) at start, and from each delivery afterwards, and kept in memory. A deleted message's tag stays until it is
// `windowS` old or the server restarts; it only costs its owner one read that finds nothing. A clock that was ahead and
// is put right has them worked out again from `message`, once (`prune`).
import { createHmac, randomBytes } from 'node:crypto';
import type { Database } from '../storage/db.ts';

export const BULLETIN_MAGIC = Buffer.from('NMB1', 'latin1');
export const BULLETIN_HEADER_BYTES = 32;
export const TAG_BYTES = 8;
const SECRET_BYTES = 32;
const MINUTE_S = 60;
/** A `from` (`GET /v1/bulletin?from=`) is a whole multiple of this many seconds. */
export const FROM_STEP_S = 300;
const KEY_LABEL = Buffer.from('nightmail/bulletin/key/v1', 'utf8');
const TAG_LABEL = Buffer.from('nightmail/bulletin/tag/v1', 'utf8');
const ID_LABEL = Buffer.from('nightmail/bulletin/id/v1', 'utf8');

const SCHEMA = `
CREATE TABLE IF NOT EXISTS bulletin_secret (
  one INTEGER PRIMARY KEY CHECK (one = 1),
  secret BLOB NOT NULL CHECK (length(secret) = ${SECRET_BYTES})
) STRICT;`;

export type BulletinOptions = {
  /** How far back the full bulletin goes, in seconds (default 7 days). */
  windowS?: number;
  /** How far back the short bulletin goes, in seconds (default 2 hours). */
  recentS?: number;
  /** Most tags kept; past it the oldest minutes are dropped and `from` moves up (default 2,000,000: 16 MB). */
  maxTags?: number;
  /** A built bulletin is served again for this long before it is built anew (default 2 s). */
  cacheMs?: number;
};

export const DEFAULT_BULLETIN = { windowS: 7 * 24 * 3600, recentS: 2 * 3600, maxTags: 2_000_000, cacheMs: 2000 } as const;

const hmac = (key: Uint8Array, ...parts: Uint8Array[]) => {
  const mac = createHmac('sha256', key);
  for (const part of parts) mac.update(part);
  return mac.digest();
};

/** A mailbox's tag key under `secret`. */
export const bulletinKey = (secret: Uint8Array, addrKey: Uint8Array): Buffer => hmac(secret, KEY_LABEL, addrKey);

/** The tag of the mailbox with that key for `minute` (Unix minutes). */
export function bulletinTag(key: Uint8Array, minute: number): Buffer {
  const m = Buffer.alloc(8);
  m.writeBigUInt64BE(BigInt(minute));
  return hmac(key, TAG_LABEL, m).subarray(0, TAG_BYTES);
}

type Built = { at: number; body: Buffer };

export class Bulletin {
  private readonly db: Database;
  private readonly secret: Buffer;
  /** Names the secret: 16 hex digits. */
  readonly id: string;
  private readonly options: Required<BulletinOptions>;
  /** Tags per minute (Unix minutes), as 64-bit numbers. */
  private readonly minutes = new Map<number, Set<bigint>>();
  private count = 0;
  /** Minutes before this one are no longer held (dropped for `maxTags`). */
  private heldFrom = 0;
  /** Where the window began at the last look (`prune`). */
  private windowFrom = 0;
  /** Built bulletins by what they were asked for: `full`, `recent` or a `from` in seconds. */
  private built = new Map<string, Built>();
  private notice: Buffer | undefined;

  /** Reads (or creates) the secret and works out the tags of the mail stored in the last `windowS`. */
  constructor(db: Database, nowSeconds: number, options: BulletinOptions = {}) {
    this.db = db;
    this.options = { ...DEFAULT_BULLETIN, ...options };
    const { windowS, recentS, maxTags } = this.options;
    if (!(windowS >= recentS && recentS >= MINUTE_S) || !(maxTags >= 1)) throw new RangeError('bulletin: invalid options');
    db.exec(SCHEMA);
    db.prepare('INSERT OR IGNORE INTO bulletin_secret (one, secret) VALUES (1, ?)').run(randomBytes(SECRET_BYTES));
    this.secret = Buffer.from((db.prepare('SELECT secret FROM bulletin_secret WHERE one = 1').get() as { secret: Uint8Array }).secret);
    this.id = hmac(this.secret, ID_LABEL).subarray(0, 8).toString('hex');
    this.load(nowSeconds);
    this.prune(nowSeconds);
  }

  /** The tags of the mail stored in the last `windowS`. */
  private load(nowSeconds: number): void {
    const rows = this.db
      .prepare('SELECT DISTINCT addr_key, received_at FROM message WHERE received_at >= ?')
      .iterate(nowSeconds - this.options.windowS - MINUTE_S) as Iterable<{ addr_key: Uint8Array; received_at: number }>;
    for (const row of rows) this.add(row.addr_key, row.received_at);
  }

  /** The tag key of a mailbox, in hex: only for its owner. */
  keyOf(addrKey: Uint8Array): string {
    return bulletinKey(this.secret, addrKey).toString('hex');
  }

  private add(addrKey: Uint8Array, receivedAt: number): void {
    const minute = Math.floor(receivedAt / MINUTE_S);
    if (minute < this.heldFrom) return;
    const tag = bulletinTag(bulletinKey(this.secret, addrKey), minute).readBigUInt64BE();
    let tags = this.minutes.get(minute);
    if (!tags) this.minutes.set(minute, (tags = new Set()));
    if (!tags.has(tag)) {
      tags.add(tag);
      this.count += 1;
    }
  }

  /** A message for `addrKey` was stored with that `received_at` (Unix seconds). */
  delivered(addrKey: Uint8Array, receivedAt: number): void {
    this.add(addrKey, receivedAt);
    this.built.clear();
  }

  /** The operator's notice (detour.ts) goes with every bulletin from now on; `undefined`: none does. */
  carry(notice: Buffer | undefined): void {
    if (notice === this.notice || (notice && this.notice?.equals(notice))) return;
    this.notice = notice;
    this.built.clear();
  }

  /**
   * Forgets what is older than the window, and the oldest minutes while there are more than `maxTags`. A window that
   * begins over an hour before it did at the last look is a clock that was ahead and is put right: what
   * went, and what came since for a minute "no longer held", is in `message` still, so the tags are worked out again,
   * once.
   */
  private prune(nowSeconds: number): void {
    const first = Math.floor((nowSeconds - this.options.windowS) / MINUTE_S);
    if (first < this.windowFrom - 60) {
      this.minutes.clear();
      this.built.clear();
      this.count = 0;
      this.heldFrom = 0;
      this.load(nowSeconds);
    }
    this.windowFrom = first;
    for (const [minute, tags] of this.minutes) {
      if (minute < first) {
        this.count -= tags.size;
        this.minutes.delete(minute);
      }
    }
    this.heldFrom = Math.max(this.heldFrom, first);
    if (this.count <= this.options.maxTags) return;
    for (const minute of [...this.minutes.keys()].sort((a, b) => a - b)) {
      if (this.count <= this.options.maxTags) break;
      this.count -= this.minutes.get(minute)!.size;
      this.minutes.delete(minute);
      this.heldFrom = minute + 1;
    }
  }

  private build(nowSeconds: number, spanS: number, fromS?: number): Buffer {
    this.prune(nowSeconds);
    let from = Math.max(this.heldFrom, Math.floor((nowSeconds - spanS) / MINUTE_S));
    if (fromS !== undefined) from = Math.max(from, Math.min(Math.floor(fromS / MINUTE_S), Math.floor(nowSeconds / MINUTE_S)));
    const tags: bigint[] = [];
    for (const [minute, ofMinute] of this.minutes) if (minute >= from) tags.push(...ofMinute);
    const sorted = BigUint64Array.from(tags).sort();
    const body = Buffer.alloc(BULLETIN_HEADER_BYTES + sorted.length * TAG_BYTES);
    BULLETIN_MAGIC.copy(body, 0);
    body.write(this.id, 4, 'hex');
    body.writeBigUInt64BE(BigInt(nowSeconds), 12);
    body.writeBigUInt64BE(BigInt(from * MINUTE_S), 20);
    body.writeUInt32BE(sorted.length, 28);
    sorted.forEach((tag, i) => body.writeBigUInt64BE(tag, BULLETIN_HEADER_BYTES + i * TAG_BYTES));
    return this.notice ? Buffer.concat([body, this.notice]) : body;
  }

  /**
   * The bulletin at `nowMs`: the whole window (`full`), or the last `recentS`, from `fromS` on if given (Unix seconds,
   * a whole multiple of `FROM_STEP_S`: the API refuses any other).
   */
  serve(nowMs: number, full: boolean, fromS?: number): Buffer {
    const nowSeconds = Math.floor(nowMs / 1000);
    // A `from` older than `recentS` is the recent bulletin, and one ahead of the clock is this step's: some 25
    // values in all, so nobody can make the server build (and keep) a bulletin per request.
    let from = fromS;
    if (from !== undefined && from <= nowSeconds - this.options.recentS) from = undefined;
    if (from !== undefined && from > nowSeconds) from = Math.floor(nowSeconds / FROM_STEP_S) * FROM_STEP_S;
    const which = full ? 'full' : from === undefined ? 'recent' : String(from);
    for (const [key, built] of this.built) {
      if (nowMs < built.at || nowMs - built.at >= this.options.cacheMs) this.built.delete(key);
    }
    const cached = this.built.get(which);
    if (cached) return cached.body;
    const body = this.build(nowSeconds, full ? this.options.windowS : this.options.recentS, full ? undefined : from);
    this.built.set(which, { at: nowMs, body });
    return body;
  }
}
