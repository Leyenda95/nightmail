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
// - **Group**: beside each tag, in 3 bytes, the number of the group its box is in (boxes/store.ts),
//   which is what a reader asks for instead of the box (`GET /v1/boxes/group/<n>`, api/boxes.ts). It goes masked:
//   `group XOR` bytes 8 to 10 of that same SHA-256, so only whoever knows the id reads it. To anyone else the 11
//   bytes of a box are as random as those of a made-up tag (which has 3 random bytes there too): the list does not
//   say which boxes go in a group, how many groups there are, nor when one fills up, which would count the real
//   writes 20 at a time. Group 0 is no group: a box readable before its round (next point), which is in none yet.
// - **A box written to be read at once** (`POST /v1/boxes/<id>/now`, the steps of a pairing: boxes/store.ts) is listed
//   at once too (`listNow`), in the recent tranche and today's, and from its round on like any other. So a device
//   whose user looks at their devices finds a pairing's first step by the list, downloaded every couple of seconds,
//   instead of asking for the same box again and again. The price: whoever downloads the list sees, between
//   two rounds, that one such box was written just then (the server already knew), nothing of whose.
// - **Padding**: each round adds made-up tags until what it added is a multiple of `padTo` (8 for rounds of 5
//   minutes or longer, 2 for shorter ones: `padForRound`; at least that many, also in a round with no box). Without
//   them, whoever downloads the list every round would count the real writes of each round, and so tell apart real
//   writes from cover traffic on a quiet server; with them a round tells only its step of `padTo`. A made-up tag is
//   `HMAC-SHA256(secret, "nightmail/box-news/pad/v1" ‖ hour (8) ‖ n (4))`, first 8 bytes; only how many each hour
//   has is stored (`box_news_pad`), so they are the same after a restart. They match no box. The 3 bytes after it
//   are the next 3 of that HMAC.
//
// The tranches, the same for everybody (`GET`, unsigned, `application/octet-stream`; 404 without the news; 429 past
// `limits.news`, from everyone):
//
//   /v1/boxes/news          the recent one: from the start of the hour before the current one (1 to 2 hours).
//   /v1/boxes/news/<day>    one UTC day (`day` = Unix seconds / 86400, in decimal), today's included. 404 for a day
//                           wholly before what is held, or after today.
//
//       "NMC3" ‖ now (8) ‖ from (8) ‖ until (8) ‖ run (8) ‖ round (8) ‖ count (4) ‖
//       count × (tag (8) ‖ masked group (3))                                  (big-endian; times in Unix seconds)
//
//   `run` and `round`, in the recent one: the last round whose file (below) is all in the tranche. Zeros in a day.
//   `now` is the server's time. `from` is a whole hour: the tranche holds the tag of every box made readable (or
//   gone) from `from` up to `until`, that the server still holds. `until` is `now`, or the first second of the next
//   day for a day already over. `from` is later than the tranche's own start when older boxes have expired or the
//   list was cut for size (`maxTags`: the oldest hours go first).
//
// The boxes of one round, whole (`GET /v1/boxes/round/<n>`; the format: boxes/format.ts):
//
// - **Why**: with the list alone, an app with mail downloads a group right after a round and one without does not, and
//   whoever watches a connection sees who receives. Every app downloads the file of every round instead, the same
//   bytes, and finds its boxes in it: receiving asks for nothing more.
// - `n` is the multiple of the round's length at which it ends (Unix seconds / `roundS`). The file has an entry for
//   every tag of the round, made-up ones too, with the padding of the list and no other: were they padded apart, one
//   would tell the real count of the other.
// - **No holes**: file `n` holds everything published after file `n - 1` was built, up to its own. What a publication
//   lists without building a file (the one at the start, or one under a number already used because the clock stepped
//   back a little) waits for the next file, and is in the recent tranche meanwhile. A number nobody published at (the
//   server was stopped or busy) has no file: 404, and the reader takes the recent tranche.
// - `run`: 8 random bytes, drawn at each start and whenever the clock goes back past the files kept. Numbers follow
//   each other only inside a run, so a file never seems to continue what another run had published.
// - Kept in memory only, the last `ROUNDS_KEPT` and at most `ROUNDS_KEPT_BYTES`. A file past `maxRoundBytes` is not
//   served; the writes a round takes are capped at what fits in it (`roundCap`, `hasRoom`), or a burst of them would
//   leave every app without the file. One served never changes: a box deleted later stays in it, sealed, for whoever knows its id.
//
// How a reader uses it (app):
// - After each round it downloads its file, and those it lacks since the last one it took in. If one is missing or is of
//   another run, and once an hour in any case, the recent tranche. If a download fails it reads nothing and asks again
//   the next round, and takes the recent tranche after a few in a row.
// - It keeps the `until` of the last tranche it took in. The next recent tranche continues it if its `from` is not
//   later than that `until` (a tranche always holds the whole hour its `from` is in, so the hour of that `until` comes
//   again). If it is later (the app was away, or the list was cut), there is a hole: it downloads the days from that
//   `until`'s day to today, each continuing the one before by the same rule, and what no day covers (404, or a `from`
//   later than what it needed) it asks box by box, as before the news.
// - An id it starts to wait for (a new conversation, the next box of a channel, a new week) may have been written
//   before the tranches it holds: it looks it up in every tag it has kept since the id could first be written, or asks
//   for that box once.
// - A tag that matches and a group that does not hold the box is a box that expired meanwhile, or one chance in 2^64
//   per pair.
// - Rounds end at whole multiples of the round's length since 1970 (`/v1/time` tells the length, `round`); a tranche
//   only changes then, and when an hour's boxes expire.
//
// What each one learns. The server: that somebody downloaded a tranche (which one tells how long somebody was away,
// nothing of who), and reads of groups that hold boxes, each some time after a round. Whoever downloads the list: how
// many boxes each round added, in steps of `padTo`, and when they expire; no id, no reader, no writer, nor which boxes
// go together or in which group. Whoever knows an id (the two ends of its channel) sees in which round it appeared
// and its group, as by reading it.
import { createHmac, hash, randomBytes } from 'node:crypto';
import type { Database } from '../storage/db.ts';
import { DEFAULT_ROUND_S } from '../mailbox/rounds.ts';
import type { RateLimit } from '../limits.ts';
import { ROUND_ENTRY_BYTES, ROUND_HEADER_BYTES, type RoundEntry, roundFile } from './format.ts';
import { type BoxStore, DEFAULT_BOX_RETENTION_S, DEFAULT_MAX_BOXES, MAX_GROUP } from './store.ts';

export const NEWS_MAGIC = Buffer.from('NMC3', 'latin1');
export const NEWS_HEADER_BYTES = 48;
export const NEWS_TAG_BYTES = 8;
/** The masked group after each tag. */
export const NEWS_GROUP_BYTES = 3;
export const NEWS_ENTRY_BYTES = NEWS_TAG_BYTES + NEWS_GROUP_BYTES;
const SECRET_BYTES = 32;
const RUN_BYTES = 8;
/** Files of rounds kept (10 minutes of rounds of 30 s: an app a few rounds behind catches up by them). */
export const ROUNDS_KEPT = 20;
/** Bytes of those files at most: past it the oldest go. The writes taken in an hour (4800) are 20 MB. */
export const ROUNDS_KEPT_BYTES = 64 * 1_048_576;
const HOUR_S = 3600;
const DAY_HOURS = 24;
const TAG_LABEL = Buffer.from('nightmail/box-news/v1', 'utf8');
const PAD_LABEL = Buffer.from('nightmail/box-news/pad/v1', 'utf8');
const DAY_S = DAY_HOURS * HOUR_S;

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
  /** Seconds in a round: a round's number is its end divided by this (default 30). */
  roundS?: number;
  /** The largest file of a round served (default 8 MiB, some 2000 boxes): a larger one takes an app longer than a round. */
  maxRoundBytes?: number;
  /** Each round adds a multiple of this many tags, never none (default 8; 0: no padding). */
  padTo?: number;
  /** Most tags kept; past it the oldest hours are dropped and `from` moves up (default 2,000,000: 22 MB). */
  maxTags?: number;
  /** A built tranche is served again for this long before it is built anew (default 2 s). */
  cacheMs?: number;
};

export const DEFAULT_BOX_NEWS = { recentHours: 1, roundS: DEFAULT_ROUND_S, maxRoundBytes: 8 * 1_048_576, padTo: 8, maxTags: 2_000_000, cacheMs: 2000 } as const;

/**
 * The padding for rounds of `roundS` seconds: 8 tags a round from 5 minutes up, 2 for shorter rounds, so that a round
 * with 1 or 2 real writes looks like an empty one. Every made-up tag costs each app 4.2 KB in the file of its round:
 * with 2 and the default round (30 s), 24 MB a day on an idle server. In the list, some 5,800 tags a day (63 KB; the
 * recent tranche, of 1 to 2 hours, holds at most some 480, under 6 KB).
 */
export const padForRound = (roundS: number): number => (roundS >= 300 ? 8 : 2);

/**
 * The `maxTags` that holds every box of a full store and the padding of every round they may still be listed for
 * (their retention and two days of breaks), with rounds of `roundS` seconds: never under the default. With rounds of
 * 30 s the default holds it; with rounds of 10 s the padding alone would pass it and push out hours that still have
 * boxes.
 */
export function maxTagsFor(roundS: number, maxBoxes = DEFAULT_MAX_BOXES, retentionS = DEFAULT_BOX_RETENTION_S): number {
  const rounds = Math.ceil((retentionS + 2 * DAY_S) / roundS);
  return Math.max(DEFAULT_BOX_NEWS.maxTags, maxBoxes + rounds * padForRound(roundS));
}

/** The tag of the box `id`. */
export const boxNewsTag = (id: Uint8Array): Buffer => hash('sha256', Buffer.concat([TAG_LABEL, id]), 'buffer').subarray(0, NEWS_TAG_BYTES);

/** What follows the tag of the box `id`, of group `group` (0: none yet), as a number: the group masked for whoever lacks the id. */
export const boxNewsGroup = (id: Uint8Array, group: number): number =>
  (group ^ hash('sha256', Buffer.concat([TAG_LABEL, id]), 'buffer').readUIntBE(NEWS_TAG_BYTES, NEWS_GROUP_BYTES)) & MAX_GROUP;

/** The tags of an hour and, at the same place, the masked group of each. */
type Listed = { tags: BigUint64Array; groups: Uint32Array };
type Entry = readonly [tag: bigint, group: number];

type Built = { at: number; body: Buffer };
/** A day already over, as built: good while `fromHour` (where what is held begins, within it) stays the same. */
type BuiltDay = { fromHour: number; body: Buffer };

/** What the news use of the store. */
type NewsStore = Pick<BoxStore, 'publish' | 'keptFromHour' | 'row' | 'waiting'>;

export class BoxNews {
  private readonly db: Database;
  private readonly store: NewsStore;
  private readonly secret: Buffer;
  private readonly options: Required<BoxNewsOptions>;
  /** The tags of each hour (Unix hours), made-up ones included, as 64-bit numbers in no order, each with its group. */
  private readonly hours = new Map<number, Listed>();
  private count = 0;
  /** Hours before this one are no longer held (expired, or dropped for `maxTags`). */
  private heldFrom = 0;
  /** What the store kept from at the last look (`prune`): one clearly earlier now is a clock that was set back. */
  private keptFrom = 0;
  /** The recent tranche and today's, each built at most every `cacheMs`. */
  private readonly built = new Map<string, Built>();
  /**
   * The days already over, kept once built: nothing is added to them any more, and what they hold only
   * changes when their first hours go. Before, 16 tranches were kept in all, and asking 17 days in turn had every
   * request sort a whole day. At most one per day still held (some 69), together the size of the tags held.
   */
  private readonly days = new Map<number, BuiltDay>();
  /** The boxes readable before their round (`listNow`), until that round lists them with the rest: in no group. */
  private readonly early = new Map<bigint, number>();
  /** See the header: the numbers of the rounds follow each other within one. */
  private run = randomBytes(RUN_BYTES);
  /** The last round whose file is all listed. It moves with the files, never with the clock alone. */
  private round: number;
  /** Listed since that file was built, for the next one: boxes by their ids, and made-up tags. */
  private pending: { ids: Uint8Array[]; pads: Entry[] } = { ids: [], pads: [] };
  /** The files of the last rounds, by number, oldest first. */
  private readonly files = new Map<number, Buffer>();

  /** Reads (or creates) the secret and works out the tags of the boxes held. `store` must be one with rounds (`held`). */
  constructor(db: Database, store: NewsStore, nowSeconds: number, options: BoxNewsOptions = {}) {
    this.db = db;
    this.store = store;
    this.options = { ...DEFAULT_BOX_NEWS, ...options };
    const { recentHours, padTo, maxTags, roundS, maxRoundBytes } = this.options;
    const whole = [recentHours, padTo, maxTags, roundS, maxRoundBytes].every(Number.isSafeInteger);
    if (!whole || recentHours < 1 || padTo < 0 || maxTags < 1 || roundS < 1) throw new RangeError('box news: invalid options');
    this.round = Math.floor(nowSeconds / roundS);
    db.exec(SCHEMA);
    db.prepare('INSERT OR IGNORE INTO box_news_secret (one, secret) VALUES (1, ?)').run(randomBytes(SECRET_BYTES));
    this.secret = Buffer.from((db.prepare('SELECT secret FROM box_news_secret WHERE one = 1').get() as { secret: Uint8Array }).secret);
    this.heldFrom = this.oldestKept(nowSeconds);
    this.load(this.heldFrom);
    this.prune(nowSeconds);
    // The ones that waited for their round when the server stopped.
    if (db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'held_now'").get() !== undefined) {
      for (const { id } of db.prepare('SELECT id FROM held_now').all() as { id: Uint8Array }[]) this.listEarly(id);
    }
  }

  /** The box `id` was written to be read before its round (`BoxStore.write`, `readableNow`): listed from now on. */
  listNow(id: Uint8Array): void {
    this.listEarly(id);
    this.built.clear();
  }

  /**
   * The boxes a round takes: what fits in its largest file, less the most padding a publication adds (`padTo`). With
   * the defaults, 2001 in 30 s (`padForRound`).
   */
  get roundCap(): RateLimit {
    const { maxRoundBytes, padTo, roundS } = this.options;
    return { limit: Math.floor((maxRoundBytes - ROUND_HEADER_BYTES) / ROUND_ENTRY_BYTES) - padTo, windowMs: roundS * 1000 };
  }

  /** Whether the next file has room for one more box, with those that wait for the round and what is listed in no file yet. */
  hasRoom(): boolean {
    const { ids, pads } = this.pending;
    return ids.length + pads.length + this.store.waiting() < this.roundCap.limit;
  }

  private listEarly(id: Uint8Array): void {
    this.early.set(boxNewsTag(id).readBigUInt64BE(), boxNewsGroup(id, 0));
  }

  /** Tags held, made-up ones included. */
  get size(): number {
    return this.count;
  }

  /**
   * The first hour whose boxes the store may still keep at `nowSeconds` (the rule of `BoxStore.prune`, with the
   * hours a server stopped or a clock that jumped ahead added to them).
   */
  private oldestKept(nowSeconds: number): number {
    return this.store.keptFromHour(nowSeconds);
  }

  private pad(hour: number, n: number): Entry {
    const which = Buffer.alloc(12);
    which.writeBigUInt64BE(BigInt(hour));
    which.writeUInt32BE(n, 8);
    const made = createHmac('sha256', this.secret).update(PAD_LABEL).update(which).digest();
    return [made.readBigUInt64BE(), made.readUIntBE(NEWS_TAG_BYTES, NEWS_GROUP_BYTES)];
  }

  /** Works out again, from the database, the tags of `fromHour` and every later hour. */
  private load(fromHour: number): void {
    const first = Math.max(fromHour, this.heldFrom);
    for (const [hour, { tags }] of this.hours) {
      if (hour < first) continue;
      this.count -= tags.length;
      this.hours.delete(hour);
    }
    const add = (hour: number, entries: Entry[]) => {
      if (entries.length === 0) return;
      const held = this.hours.get(hour);
      const before = held?.tags.length ?? 0;
      const all: Listed = { tags: new BigUint64Array(before + entries.length), groups: new Uint32Array(before + entries.length) };
      if (held) {
        all.tags.set(held.tags);
        all.groups.set(held.groups);
      }
      entries.forEach(([tag, group], i) => {
        all.tags[before + i] = tag;
        all.groups[before + i] = group;
      });
      this.hours.set(hour, all);
      this.count += entries.length;
    };
    // The index holds the hour, the group and the id, in the order of the hours: the records (4 KB each) are not read.
    const boxes = this.db
      .prepare('SELECT stored_hour, id, grp FROM private_box INDEXED BY private_box_hour WHERE stored_hour >= ? ORDER BY stored_hour')
      .iterate(first) as Iterable<{ stored_hour: number; id: Uint8Array; grp: number | null }>;
    const labelled = Buffer.concat([TAG_LABEL, Buffer.alloc(32)]);
    let [ofHour, entries]: [number, Entry[]] = [first, []];
    for (const { stored_hour: hour, id, grp } of boxes) {
      if (hour !== ofHour) {
        add(ofHour, entries);
        [ofHour, entries] = [hour, []];
      }
      labelled.set(id, TAG_LABEL.length);
      const digest = hash('sha256', labelled, 'buffer');
      entries.push([digest.readBigUInt64BE(), ((grp ?? 0) ^ digest.readUIntBE(NEWS_TAG_BYTES, NEWS_GROUP_BYTES)) & MAX_GROUP]);
    }
    add(ofHour, entries);
    const pads = this.db.prepare('SELECT stored_hour, pads FROM box_news_pad WHERE stored_hour >= ?').all(first) as { stored_hour: number; pads: number }[];
    for (const { stored_hour: hour, pads: n } of pads) add(hour, Array.from({ length: n }, (_, i) => this.pad(hour, i)));
  }

  /**
   * Forgets the hours whose boxes have expired, and the oldest ones while there are more than `maxTags`.
   *
   * `heldFrom` only grows, but for one case: a clock that was ahead and is put right (or a server started
   * with it ahead). What was let go meanwhile is held by the store still, and `heldFrom` may even be in the future,
   * which no reader takes. Then everything is worked out again, as at a start: once, not at each request, since the
   * next look compares with this one. An hour's step back is not that (a small correction, a break counted in whole
   * hours).
   */
  private prune(nowSeconds: number): void {
    const kept = this.oldestKept(nowSeconds);
    if (kept < this.keptFrom - 1 && kept < this.heldFrom) {
      this.hours.clear();
      this.days.clear();
      this.built.clear();
      this.count = 0;
      this.heldFrom = kept;
      this.load(kept);
    }
    this.keptFrom = kept;
    this.heldFrom = Math.max(this.heldFrom, kept);
    const over = () => this.count > this.options.maxTags;
    let dropped = false;
    for (const hour of [...this.hours.keys()].sort((a, b) => a - b)) {
      if (hour >= this.heldFrom && !over()) break;
      this.count -= this.hours.get(hour)!.tags.length;
      this.hours.delete(hour);
      this.heldFrom = Math.max(this.heldFrom, hour + 1);
      dropped = true;
    }
    if (dropped) {
      this.built.clear();
      const firstDay = Math.floor(this.heldFrom / DAY_HOURS);
      for (const day of this.days.keys()) if (day < firstDay) this.days.delete(day);
    }
  }

  /**
   * The round: publishes what waits in the store (`BoxStore.publish`) and lists it, with its padding, before anyone
   * can be served. Returns how many boxes became readable. The file of the round is built here too, once and for all.
   */
  publish(nowSeconds: number): number {
    const { padTo } = this.options;
    let roundHour: number | undefined;
    let ids: readonly Uint8Array[] = [];
    let made: Entry[] = [];
    const readable = this.store.publish(nowSeconds, (hour, added) => {
      roundHour = hour;
      ids = added;
      const pads = padTo === 0 ? 0 : Math.max(padTo, Math.ceil(added.length / padTo) * padTo) - added.length;
      const before = (this.db.prepare('SELECT pads FROM box_news_pad WHERE stored_hour = ?').get(hour) as { pads: number } | undefined)?.pads ?? 0;
      made = Array.from({ length: pads }, (_, n) => this.pad(hour, before + n));
      const sql = 'INSERT INTO box_news_pad (stored_hour, pads) VALUES (?, ?) ON CONFLICT (stored_hour) DO UPDATE SET pads = pads + excluded.pads';
      if (pads > 0) this.db.prepare(sql).run(hour, pads);
      this.db.prepare('DELETE FROM box_news_pad WHERE stored_hour < ?').run(this.oldestKept(nowSeconds));
    });
    // Before anything that may fail: what is published and in no file must never be missed in silence.
    for (const id of ids) this.pending.ids.push(id);
    for (const pad of made) this.pending.pads.push(pad);
    if (roundHour !== undefined) {
      this.load(roundHour);
      // A clock set back may add to a day that looked over.
      for (const day of this.days.keys()) if (day >= Math.floor(roundHour / DAY_HOURS)) this.days.delete(day);
    }
    // Listed with their round from here on.
    this.early.clear();
    this.built.clear();
    this.prune(nowSeconds);
    this.closeRound(nowSeconds);
    return readable;
  }

  /**
   * Builds the file of the round that ends at `nowSeconds` with everything listed since the last one. Under a number
   * already used it builds nothing, and what was listed waits for the next (see the header).
   */
  private closeRound(nowSeconds: number): void {
    const { roundS, maxRoundBytes } = this.options;
    const round = Math.floor(nowSeconds / roundS);
    if (round < this.round - ROUNDS_KEPT) {
      // The clock went back past everything kept: the numbers to come were used, for other boxes.
      this.files.clear();
      this.run = randomBytes(RUN_BYTES);
      this.round = round;
      return;
    }
    if (round <= this.round) return;
    const { ids, pads } = this.pending;
    if (ROUND_HEADER_BYTES + (ids.length + pads.length) * ROUND_ENTRY_BYTES <= maxRoundBytes) {
      const entries: RoundEntry[] = pads.map(([tag, group]) => ({ tag, group, box: null }));
      for (const id of ids) {
        const box = this.store.row(id);
        if (box) entries.push({ tag: boxNewsTag(id).readBigUInt64BE(), group: boxNewsGroup(id, box.grp), box });
      }
      this.files.set(round, roundFile(this.run, round, nowSeconds, entries));
    }
    this.pending = { ids: [], pads: [] };
    this.round = round;
    let bytes = [...this.files.values()].reduce((sum, file) => sum + file.length, 0);
    for (const [old, file] of this.files) {
      if (old > round - ROUNDS_KEPT && bytes <= ROUNDS_KEPT_BYTES) break;
      this.files.delete(old);
      bytes -= file.length;
    }
  }

  /** The file of round `round`, the same bytes each time; undefined if there is none (see the header). */
  serveRound(round: number): Buffer | undefined {
    return this.files.get(round);
  }

  /**
   * The tranche of the hours `fromHour` to `endHour` (not included; absent: every later one), told as reaching `until`.
   * One that reaches the present also holds the boxes readable before their round (`listNow`).
   */
  private build(nowSeconds: number, fromHour: number, endHour: number | undefined, until: number): Buffer {
    const recent = endHour === undefined;
    const parts: Listed[] = [];
    for (const [hour, listed] of this.hours) if (hour >= fromHour && (endHour === undefined || hour < endHour)) parts.push(listed);
    if (this.early.size > 0 && (endHour === undefined || endHour * HOUR_S > nowSeconds)) {
      parts.push({ tags: BigUint64Array.from(this.early.keys()), groups: Uint32Array.from(this.early.values()) });
    }
    const count = parts.reduce((n, part) => n + part.tags.length, 0);
    const [tags, groups] = [new BigUint64Array(count), new Uint32Array(count)];
    let at = 0;
    for (const part of parts) {
      tags.set(part.tags, at);
      groups.set(part.groups, at);
      at += part.tags.length;
    }
    // In the order of the tags, each with its group: the places, sorted by what is at them.
    const order = new Uint32Array(count).map((_, i) => i).sort((a, b) => (tags[a]! < tags[b]! ? -1 : tags[a]! > tags[b]! ? 1 : 0));
    const body = Buffer.alloc(NEWS_HEADER_BYTES + count * NEWS_ENTRY_BYTES);
    NEWS_MAGIC.copy(body, 0);
    body.writeBigUInt64BE(BigInt(nowSeconds), 4);
    body.writeBigUInt64BE(BigInt(fromHour * HOUR_S), 12);
    body.writeBigUInt64BE(BigInt(until), 20);
    if (recent) {
      this.run.copy(body, 28);
      body.writeBigUInt64BE(BigInt(this.round), 36);
    }
    body.writeUInt32BE(count, 44);
    order.forEach((place, i) => {
      body.writeBigUInt64BE(tags[place]!, NEWS_HEADER_BYTES + i * NEWS_ENTRY_BYTES);
      body.writeUIntBE(groups[place]!, NEWS_HEADER_BYTES + i * NEWS_ENTRY_BYTES + NEWS_TAG_BYTES, NEWS_GROUP_BYTES);
    });
    return body;
  }

  /** The recent tranche at `nowMs`, or the one of the UTC day `day`; undefined for a day of which nothing is held. */
  serve(nowMs: number, day?: number): Buffer | undefined {
    const nowSeconds = Math.floor(nowMs / 1000);
    const nowHour = Math.floor(nowSeconds / HOUR_S);
    if (day !== undefined && (day + 1) * DAY_HOURS <= nowHour) return this.serveDay(nowSeconds, day);
    const key = day === undefined ? 'recent' : String(day);
    const cached = this.built.get(key);
    if (cached && nowMs >= cached.at && nowMs - cached.at < this.options.cacheMs) return cached.body;
    this.prune(nowSeconds);
    let body: Buffer;
    if (day === undefined) {
      body = this.build(nowSeconds, Math.max(this.heldFrom, nowHour - this.options.recentHours), undefined, nowSeconds);
    } else {
      const fromHour = Math.max(this.heldFrom, day * DAY_HOURS);
      const endHour = (day + 1) * DAY_HOURS;
      if (fromHour >= endHour || day * DAY_HOURS > nowHour) return undefined;
      body = this.build(nowSeconds, fromHour, endHour, Math.min(nowSeconds, endHour * HOUR_S));
    }
    // Only the recent tranche and today's are kept here.
    for (const other of this.built.keys()) if (other !== 'recent' && other !== key) this.built.delete(other);
    this.built.set(key, { at: nowMs, body });
    return body;
  }

  /** A day already over: built once, and then the same tags with the time of each request. */
  private serveDay(nowSeconds: number, day: number): Buffer | undefined {
    this.prune(nowSeconds);
    const fromHour = Math.max(this.heldFrom, day * DAY_HOURS);
    const endHour = (day + 1) * DAY_HOURS;
    if (fromHour >= endHour) return undefined;
    let built = this.days.get(day);
    if (built?.fromHour !== fromHour) {
      built = { fromHour, body: this.build(nowSeconds, fromHour, endHour, endHour * HOUR_S) };
      this.days.set(day, built);
    }
    const body = Buffer.from(built.body);
    body.writeBigUInt64BE(BigInt(nowSeconds), 4);
    return body;
  }
}
