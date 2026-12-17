// News of the private boxes (only with NIGHTMAIL_BOXES=on and NIGHTMAIL_ROUNDS=on): which
// boxes the server holds, told so that only whoever already knows a box's id can recognise it.
//
// Why: an app that waits for mail asks for the next box of each of its conversations round after round, with decoys
// (app `mail::cover`). The server sees, per id, that somebody waits for it and since when, and ids asked together. With
// this list the app downloads the same bytes as everybody, unsigned, and only asks for a box whose tag is in them: the
// server then sees reads of boxes it already held, not waits. It is the bulletin of the mailboxes (mailbox/
// bulletin.ts) for the boxes; no key is handed out, because a box id is itself a secret of its channel.
//
// - **Tag**: the first 8 bytes of `SHA-256("nightmail/box-news/v1" ‖ id)`, `id` being the 32 bytes of the box. Whoever
//   knows the id works it out; from a tag nobody gets the id back, so the list opens no box (`GET /v1/boxes/<id>` needs
//   the whole id). Two tags of one channel are as unrelated as their ids. A box is written once: one tag per box.
// - **What is listed**: every row of `private_box`, the boxes of the profile board too (they are boxes like any
//   other: left out, they would be the ones nobody lists), and the boxes already collected or taken back by their
//   writer (a reader on another device still has to find them gone, 410, to go on to the next one). A tag leaves
//   when its box expires (boxes/store.ts, 67 days). Writes to the sink (api/sink.ts) are never stored: never listed.
//   Conversation lists and backpacks are not boxes and are not listed.
// - **When**: at the round that makes the box readable, in the same call, never when it is received; a box taken back
//   before its round is listed, as gone, at that round too. Nothing finer than the hour is kept: the tags are worked
//   out again at every start from `private_box` (id and `stored_hour`, which it already held). Inside a tranche the
//   tags go sorted by their bytes: neither the order nor the hour of each shows.
// - **Padding**: each round adds made-up tags until what it added is a multiple of `padTo` (8 for rounds of 5
//   minutes or longer; at least that many, also in a round with no box). Without them, whoever downloads the list every
//   round would count the real writes of each round, and so tell apart real writes from cover traffic on a quiet
//   server. A made-up tag is `HMAC-SHA256(secret, "nightmail/box-news/pad/v1" ‖ hour (8) ‖ n (4))`, first 8 bytes;
//   only how many each hour has is stored (`box_news_pad`), so they are the same after a restart. They match no box.
//
// The tranches, the same for everybody (`GET`, unsigned, `application/octet-stream`; 404 without the news; 429 past
// `limits.news`, from everyone):
//
//   /v1/boxes/news          the recent one: from the start of the hour before the current one (1 to 2 hours).
//   /v1/boxes/news/<day>    one UTC day (`day` = Unix seconds / 86400, in decimal), today's included. 404 for a day
//                           wholly before what is held, or after today.
//
//       "NMC1" ‖ now (8) ‖ from (8) ‖ until (8) ‖ count (4) ‖ count × tag (8)        (big-endian; times in Unix seconds)
//
//   `now` is the server's time. `from` is a whole hour: the tranche holds the tag of every box made readable (or
//   gone) from `from` up to `until`, that the server still holds. `until` is `now`, or the first second of the next
//   day for a day already over. `from` is later than the tranche's own start when older boxes have expired or the
//   list was cut for size (`maxTags`: the oldest hours go first).
//
// How a reader uses it (app):
// - It keeps the `until` of the last tranche it took in. The next recent tranche continues it if its `from` is not
//   later than that `until` (a tranche always holds the whole hour its `from` is in, so the hour of that `until` comes
//   again). If it is later (the app was away, or the list was cut), there is a hole: it downloads the days from that
//   `until`'s day to today, each continuing the one before by the same rule, and what no day covers (404, or a `from`
//   later than what it needed) it asks box by box, as before the news.
// - An id it starts to wait for (a new conversation, the next box of a channel, a new week) may have been written
//   before the tranches it holds: it looks it up in every tag it has kept since the id could first be written, or asks
//   for that box once.
// - A tag that matches and a box that answers 404 is a box that expired meanwhile, or one chance in 2^64 per pair.
// - Rounds end at whole multiples of the round's length since 1970 (`/v1/time` tells the length, `round`); a tranche
//   only changes then, and when an hour's boxes expire.
//
// What each one learns. The server: that somebody downloaded a tranche (which one tells how long somebody was away,
// nothing of who), and reads of boxes that exist, each some time after its round. Whoever downloads the list: how
// many boxes each round added, in steps of `padTo`, and when they expire; no id, no reader, no writer, nor which boxes
// go together. Whoever knows an id (the two ends of its channel) sees in which round it appeared, as by reading it.
import { createHmac, hash, randomBytes } from 'node:crypto';
import type { Database } from '../storage/db.ts';
import type { BoxStore } from './store.ts';

export const NEWS_MAGIC = Buffer.from('NMC1', 'latin1');
export const NEWS_HEADER_BYTES = 32;
export const NEWS_TAG_BYTES = 8;
const SECRET_BYTES = 32;
const HOUR_S = 3600;
const DAY_HOURS = 24;
const TAG_LABEL = Buffer.from('nightmail/box-news/v1', 'utf8');
const PAD_LABEL = Buffer.from('nightmail/box-news/pad/v1', 'utf8');
/** Built tranches kept at most. */
const MAX_BUILT = 16;

const SCHEMA = `
CREATE TABLE IF NOT EXISTS box_news_secret (
  one INTEGER PRIMARY KEY CHECK (one = 1),
  secret BLOB NOT NULL CHECK (length(secret) = ${SECRET_BYTES})
) STRICT;
CREATE TABLE IF NOT EXISTS box_news_pad (
  stored_hour INTEGER PRIMARY KEY,
  pads INTEGER NOT NULL
) STRICT;`;

export type BoxNewsOptions = {
  /** Whole hours before the current one in the recent tranche (default 1). */
  recentHours?: number;
  /** Each round adds a multiple of this many tags, never none (default 8; 0: no padding). */
  padTo?: number;
  /** Most tags kept; past it the oldest hours are dropped and `from` moves up (default 2,000,000: 16 MB). */
  maxTags?: number;
  /** A built tranche is served again for this long before it is built anew (default 2 s). */
  cacheMs?: number;
};

export const DEFAULT_BOX_NEWS = { recentHours: 1, padTo: 8, maxTags: 2_000_000, cacheMs: 2000 } as const;

/**
 * The padding for rounds of `roundS` seconds: 8 tags a round from 5 minutes up, fewer for shorter rounds, so that an
 * idle server adds some 2,300 made-up tags a day at most whatever its round.
 */
export const padForRound = (roundS: number): number => Math.min(8, Math.max(1, Math.floor((8 * roundS) / 300)));

/** The tag of the box `id`. */
export const boxNewsTag = (id: Uint8Array): Buffer => hash('sha256', Buffer.concat([TAG_LABEL, id]), 'buffer').subarray(0, NEWS_TAG_BYTES);

type Built = { at: number; body: Buffer };

export class BoxNews {
  private readonly db: Database;
  private readonly store: Pick<BoxStore, 'publish' | 'retentionS'>;
  private readonly secret: Buffer;
  private readonly options: Required<BoxNewsOptions>;
  /** The tags of each hour (Unix hours), made-up ones included, as 64-bit numbers in no order. */
  private readonly hours = new Map<number, BigUint64Array>();
  private count = 0;
  /** Hours before this one are no longer held (expired, or dropped for `maxTags`). */
  private heldFrom = 0;
  private readonly built = new Map<string, Built>();

  /** Reads (or creates) the secret and works out the tags of the boxes held. `store` must be one with rounds (`held`). */
  constructor(db: Database, store: Pick<BoxStore, 'publish' | 'retentionS'>, nowSeconds: number, options: BoxNewsOptions = {}) {
    this.db = db;
    this.store = store;
    this.options = { ...DEFAULT_BOX_NEWS, ...options };
    const { recentHours, padTo, maxTags } = this.options;
    if (![recentHours, padTo, maxTags].every(Number.isSafeInteger) || recentHours < 1 || padTo < 0 || maxTags < 1) throw new RangeError('box news: invalid options');
    db.exec(SCHEMA);
    db.prepare('INSERT OR IGNORE INTO box_news_secret (one, secret) VALUES (1, ?)').run(randomBytes(SECRET_BYTES));
    this.secret = Buffer.from((db.prepare('SELECT secret FROM box_news_secret WHERE one = 1').get() as { secret: Uint8Array }).secret);
    this.heldFrom = this.oldestKept(nowSeconds);
    this.load(this.heldFrom);
    this.prune(nowSeconds);
  }

  /** Tags held, made-up ones included. */
  get size(): number {
    return this.count;
  }

  /** The first hour whose boxes the store still keeps at `nowSeconds` (the rule of `BoxStore.prune`). */
  private oldestKept(nowSeconds: number): number {
    return Math.floor((nowSeconds - this.store.retentionS) / HOUR_S);
  }

  private padTag(hour: number, n: number): bigint {
    const which = Buffer.alloc(12);
    which.writeBigUInt64BE(BigInt(hour));
    which.writeUInt32BE(n, 8);
    return createHmac('sha256', this.secret).update(PAD_LABEL).update(which).digest().readBigUInt64BE();
  }

  /** Works out again, from the database, the tags of `fromHour` and every later hour. */
  private load(fromHour: number): void {
    const first = Math.max(fromHour, this.heldFrom);
    for (const [hour, tags] of this.hours) {
      if (hour < first) continue;
      this.count -= tags.length;
      this.hours.delete(hour);
    }
    const add = (hour: number, tags: bigint[]) => {
      if (tags.length === 0) return;
      const held = this.hours.get(hour);
      const all = new BigUint64Array((held?.length ?? 0) + tags.length);
      if (held) all.set(held);
      tags.forEach((tag, i) => (all[(held?.length ?? 0) + i] = tag));
      this.hours.set(hour, all);
      this.count += tags.length;
    };
    // The index holds the hour and the id, in the order of the hours: the records (4 KB each) are not read.
    const boxes = this.db
      .prepare('SELECT stored_hour, id FROM private_box INDEXED BY private_box_hour WHERE stored_hour >= ? ORDER BY stored_hour')
      .iterate(first) as Iterable<{ stored_hour: number; id: Uint8Array }>;
    const labelled = Buffer.concat([TAG_LABEL, Buffer.alloc(32)]);
    let [ofHour, tags]: [number, bigint[]] = [first, []];
    for (const { stored_hour: hour, id } of boxes) {
      if (hour !== ofHour) {
        add(ofHour, tags);
        [ofHour, tags] = [hour, []];
      }
      labelled.set(id, TAG_LABEL.length);
      tags.push(hash('sha256', labelled, 'buffer').readBigUInt64BE());
    }
    add(ofHour, tags);
    const pads = this.db.prepare('SELECT stored_hour, pads FROM box_news_pad WHERE stored_hour >= ?').all(first) as { stored_hour: number; pads: number }[];
    for (const { stored_hour: hour, pads: n } of pads) add(hour, Array.from({ length: n }, (_, i) => this.padTag(hour, i)));
  }

  /** Forgets the hours whose boxes have expired, and the oldest ones while there are more than `maxTags`. */
  private prune(nowSeconds: number): void {
    this.heldFrom = Math.max(this.heldFrom, this.oldestKept(nowSeconds));
    const over = () => this.count > this.options.maxTags;
    let dropped = false;
    for (const hour of [...this.hours.keys()].sort((a, b) => a - b)) {
      if (hour >= this.heldFrom && !over()) break;
      this.count -= this.hours.get(hour)!.length;
      this.hours.delete(hour);
      this.heldFrom = Math.max(this.heldFrom, hour + 1);
      dropped = true;
    }
    if (dropped) this.built.clear();
  }

  /**
   * The round: publishes what waits in the store (`BoxStore.publish`) and lists it, with its padding, before anyone
   * can be served. Returns how many boxes became readable.
   */
  publish(nowSeconds: number): number {
    const { padTo } = this.options;
    let roundHour: number | undefined;
    const readable = this.store.publish(nowSeconds, (hour, added) => {
      roundHour = hour;
      const pads = padTo === 0 ? 0 : Math.max(padTo, Math.ceil(added / padTo) * padTo) - added;
      const sql = 'INSERT INTO box_news_pad (stored_hour, pads) VALUES (?, ?) ON CONFLICT (stored_hour) DO UPDATE SET pads = pads + excluded.pads';
      if (pads > 0) this.db.prepare(sql).run(hour, pads);
      this.db.prepare('DELETE FROM box_news_pad WHERE stored_hour < ?').run(this.oldestKept(nowSeconds));
    });
    if (roundHour !== undefined) this.load(roundHour);
    this.built.clear();
    this.prune(nowSeconds);
    return readable;
  }

  /** The tranche of the hours `fromHour` to `endHour` (not included; absent: every later one), told as reaching `until`. */
  private build(nowSeconds: number, fromHour: number, endHour: number | undefined, until: number): Buffer {
    const parts: BigUint64Array[] = [];
    for (const [hour, tags] of this.hours) if (hour >= fromHour && (endHour === undefined || hour < endHour)) parts.push(tags);
    const sorted = new BigUint64Array(parts.reduce((n, part) => n + part.length, 0));
    let at = 0;
    for (const part of parts) {
      sorted.set(part, at);
      at += part.length;
    }
    sorted.sort();
    const body = Buffer.alloc(NEWS_HEADER_BYTES + sorted.length * NEWS_TAG_BYTES);
    NEWS_MAGIC.copy(body, 0);
    body.writeBigUInt64BE(BigInt(nowSeconds), 4);
    body.writeBigUInt64BE(BigInt(fromHour * HOUR_S), 12);
    body.writeBigUInt64BE(BigInt(until), 20);
    body.writeUInt32BE(sorted.length, 28);
    for (let i = 0; i < sorted.length; i++) body.writeBigUInt64BE(sorted[i]!, NEWS_HEADER_BYTES + i * NEWS_TAG_BYTES);
    return body;
  }

  /** The recent tranche at `nowMs`, or the one of the UTC day `day`; undefined for a day of which nothing is held. */
  serve(nowMs: number, day?: number): Buffer | undefined {
    const key = day === undefined ? 'recent' : String(day);
    const cached = this.built.get(key);
    if (cached && nowMs >= cached.at && nowMs - cached.at < this.options.cacheMs) return cached.body;
    const nowSeconds = Math.floor(nowMs / 1000);
    this.prune(nowSeconds);
    const nowHour = Math.floor(nowSeconds / HOUR_S);
    let body: Buffer;
    if (day === undefined) {
      body = this.build(nowSeconds, Math.max(this.heldFrom, nowHour - this.options.recentHours), undefined, nowSeconds);
    } else {
      const fromHour = Math.max(this.heldFrom, day * DAY_HOURS);
      const endHour = (day + 1) * DAY_HOURS;
      if (fromHour >= endHour || day * DAY_HOURS > nowHour) return undefined;
      body = this.build(nowSeconds, fromHour, endHour, Math.min(nowSeconds, endHour * HOUR_S));
    }
    if (this.built.size >= MAX_BUILT) this.built.clear();
    this.built.set(key, { at: nowMs, body });
    return body;
  }
}
