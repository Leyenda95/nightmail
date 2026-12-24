// The drawer (NIGHTMAIL_DRAWER=on): mail nobody has downloaded in a week leaves the mailbox
// list and waits, all together, in one sealed block per mailbox.
//
// Why: a mailbox whose owner is away keeps a row per message: how many came, when (to the minute), how large, by which
// way. After `waitS` (7 days) those rows go, and what is left is "this mailbox has a drawer of this many tranches".
//
// - **Only mail never downloaded, and only since the switch was on.** `undownloaded` (store.ts) has one row per message
//   stored with the switch on, gone once the message is served. Mail without a row (downloaded once, or older than the
//   switch) is never moved: it stays in the list as before.
// - **Tranches.** The block is a run of sealed tranches, all `TRANCHE_BYTES` long, filled up with zeros before sealing.
//   Each one is sealed by this server to the mailbox's X-Wing key (`sealMailboxV2`, what it does with SMTP mail), so
//   nobody who reads the database, this server included, can tell afterwards how many messages it holds, their dates,
//   ids or marks (only how many days had mail, and how much: see below): those travel inside, for the app, which
//   shows the mail as if it had come by the list. The envelopes go in as they are: the server cannot open them.
//
//       tranche = sealMailboxV2(addrKey, its key, version (1) = 1 ‖ first (4) ‖ used (4) ‖ data, zeros to TRANCHE_DATA_BYTES)
//       data    = a piece of: id (16) ‖ received_at (8) ‖ marks (1) ‖ length (4) ‖ envelope, one after another
//
//   Numbers are big-endian. `first`: where in `data` the first message that begins in this tranche starts
//   (0xffffffff: none), so a damaged tranche only costs the messages it has a piece of. `marks`: 1 it came by SMTP, 2
//   its owner set a read mark, 4 that mark is "read". Every move begins a tranche of its own, so a message is never
//   split over two moves.
// - **No key, no drawer.** Mail of a mailbox whose X-Wing key is not here yet (registry/kem-keys.ts) stays in the list,
//   where it already is sealed by its senders, and each sweep tries again: nothing is sealed any other way. What is lost
//   meanwhile is only what the drawer hides. Its 60 days count the same.
// - **All or nothing.** A move puts the tranches and takes the messages out of the list in one transaction.
// - **Moved once a day**: what arrived before the UTC day that began `waitS` ago, so mail of one day shares its
//   tranches and the moment of a move says nothing of when a message came.
// - **What the tranches still tell**. Each move begins tranches of its own, all stamped with the week of
//   the move and numbered in a row, so whoever reads the database sees how many tranches each move of a mailbox made:
//   at least how many days of that week brought mail its owner did not download, and how much, in steps of a tranche.
//   Not how many messages, nor which day each came, nor anything inside. Moving once a week would hide the days but
//   keep the rows of the list (minutes, sizes) a week longer; filling every move to a fixed number of tranches would
//   cost room for every mailbox. Neither was taken.
// - **Confirmed by name.** The app says which tranches it has (random ids), so what came to the drawer after its
//   download is never deleted by the confirmation, nor is anything by one repeated late.
// - **Kept the same for everybody**: until `retentionS` (60 days) after the mail arrived, and up to 8 more, as the only
//   date of a tranche is the week it was moved in.
// - **The mailbox list has the same term**: every message still in it goes 60 days after it arrived, downloaded or not
//   (`expire`; one its owner's app deletes goes earlier). Its row in `undownloaded` goes with it, its read mark is in
//   the row itself, and `mailbox_seq` (store.ts) stays, so no `seq` is ever given again.
// - **Nothing expires, here or in the list, until the switch has been on for `retentionS` without a break** (`tick`):
//   mail from before the switch has its 60 days from then. `drawer_clock` keeps that moment and the time of the last
//   sweep. More than a day between two sweeps is a break (the switch was off, the server was stopped, or its clock
//   jumped ahead), and so is a clock behind that moment: the 60 days start again for everything stored. A clock that
//   jumps ahead less than a day can expire mail that much early; mail that arrives under a clock ahead of time is kept
//   that much longer.
// - Moving and expiring go in small turns (`startDrawer`): nothing holds the server for long.
import { randomBytes } from 'node:crypto';
import { ENVELOPE_LENGTH_OVER_BUCKET, ENVELOPE_V2_OVERHEAD, envelopeLengthForV2, sealMailboxV2 } from '@nightmail/core-ts';
import { errorKind, type Logger } from '../log.ts';
import { type Database, inTransaction } from '../storage/db.ts';

const ADDR_KEY_BYTES = 32;
const ID_BYTES = 16;
const DAY_S = 24 * 3600;
const WEEK_S = 7 * DAY_S;

/** How long mail waits in the mailbox list for its first download. */
export const DEFAULT_DRAWER_WAIT_S = WEEK_S;
/** The least that mail nobody downloads is kept, from its arrival. */
export const DEFAULT_DRAWER_RETENTION_S = 60 * DAY_S;

const HEADER_BYTES = 9;
const FRAME_HEADER_BYTES = 29;
const NO_FIRST = 0xffff_ffff;
const VERSION = 1;
/** What fits in a tranche: an envelope of the 64 KiB bucket less what the envelope takes, its length and the header. */
export const TRANCHE_DATA_BYTES = ENVELOPE_LENGTH_OVER_BUCKET + 65_536 - ENVELOPE_V2_OVERHEAD - 4 - HEADER_BYTES;
/** A sealed tranche. */
export const TRANCHE_BYTES = envelopeLengthForV2(HEADER_BYTES + TRANCHE_DATA_BYTES);
/** Most tranches one request confirms: with them the signed path stays within its 2048 characters. */
export const MAX_TAKEN = 60;

/** The longest time between two sweeps that is not a break. */
const MAX_GAP_S = DAY_S;
/** `received_at` is rounded down to the minute: the mail may have come this much later. */
const RECEIVED_AT_SLACK_S = 60;

/** Messages of the list expired in one turn: how many, their envelopes in bytes, and the time it takes. */
const EXPIRE_TURN = { messages: 50, bytes: 1024 * 1024, ms: 20 };
/** Envelopes moved in one turn, in bytes (at least one message). */
const MOVE_BYTES = 1024 * 1024;
/** Tranches expired in one turn. */
const PRUNE_TRANCHES = 16;
const SWEEP_EVERY_MS = 3_600_000;

/**
 * Created after the `message` table (store.ts). Sealed tranches (`position` only orders those of one mailbox, and
 * starts again once its drawer is empty), the mail nobody has downloaded, and since when things can expire (`tick`).
 */
export const DRAWER_SCHEMA = `
CREATE TABLE IF NOT EXISTS drawer_tranche (
  addr_key BLOB NOT NULL CHECK (length(addr_key) = ${ADDR_KEY_BYTES}),
  position INTEGER NOT NULL,
  id BLOB NOT NULL UNIQUE CHECK (length(id) = ${ID_BYTES}),
  week INTEGER NOT NULL,
  sealed BLOB NOT NULL CHECK (length(sealed) = ${TRANCHE_BYTES}),
  PRIMARY KEY (addr_key, position)
) WITHOUT ROWID, STRICT;
CREATE INDEX IF NOT EXISTS drawer_tranche_week ON drawer_tranche (week);
CREATE TABLE IF NOT EXISTS undownloaded (
  addr_key BLOB NOT NULL,
  id BLOB NOT NULL,
  received_at INTEGER NOT NULL,
  PRIMARY KEY (addr_key, id)
) WITHOUT ROWID, STRICT;
CREATE TABLE IF NOT EXISTS drawer_clock (
  one INTEGER PRIMARY KEY CHECK (one = 1),
  since INTEGER NOT NULL,
  swept INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS message_received_at ON message (received_at);`;

export type DrawerMail = { id: Uint8Array; receivedAt: number; smtp: boolean; read: boolean | null; envelope: Uint8Array };

function frame({ id, receivedAt, smtp, read, envelope }: DrawerMail): Buffer {
  const header = Buffer.alloc(FRAME_HEADER_BYTES);
  header.set(id, 0);
  header.writeBigUInt64BE(BigInt(receivedAt), 16);
  header[24] = (smtp ? 1 : 0) | (read === null ? 0 : 2) | (read ? 4 : 0);
  header.writeUInt32BE(envelope.length, 25);
  return Buffer.concat([header, envelope]);
}

/** The plain tranches (all of one length) holding `mails`, in order. */
export function packTranches(mails: readonly DrawerMail[]): Buffer[] {
  const frames = mails.map(frame);
  const data = Buffer.concat(frames);
  const starts: number[] = [];
  let at = 0;
  for (const { length } of frames) {
    starts.push(at);
    at += length;
  }
  const tranches: Buffer[] = [];
  let next = 0;
  for (let from = 0; from < data.length; from += TRANCHE_DATA_BYTES) {
    const piece = data.subarray(from, from + TRANCHE_DATA_BYTES);
    const tranche = Buffer.alloc(HEADER_BYTES + TRANCHE_DATA_BYTES);
    while (next < starts.length && starts[next]! < from) next += 1;
    const first = next < starts.length && starts[next]! < from + piece.length ? starts[next]! - from : NO_FIRST;
    tranche[0] = VERSION;
    tranche.writeUInt32BE(first, 1);
    tranche.writeUInt32BE(piece.length, 5);
    tranche.set(piece, HEADER_BYTES);
    tranches.push(tranche);
  }
  return tranches;
}

export type DrawerOptions = { waitS?: number; retentionS?: number };
export type Tranche = { id: Uint8Array; sealed: Uint8Array };
type MailRow = { received_at: number; is_read: number | null; origin: string | null; envelope: Uint8Array };

/** The drawers of the mailboxes of a `MailboxStore` opened with `drawer: true` on the same database. */
export class Drawer {
  readonly waitS: number;
  readonly retentionS: number;
  private readonly db: Database;
  /** When the switch was turned on, or the last break since (Unix seconds); undefined before the first `tick`. */
  private since: number | undefined;

  constructor(db: Database, options: DrawerOptions = {}) {
    this.db = db;
    this.waitS = options.waitS ?? DEFAULT_DRAWER_WAIT_S;
    this.retentionS = options.retentionS ?? DEFAULT_DRAWER_RETENTION_S;
    if (!Number.isSafeInteger(this.waitS) || this.waitS < DAY_S || !Number.isSafeInteger(this.retentionS) || this.retentionS < this.waitS) {
      throw new RangeError('drawer: a wait of at least a day, and a retention no shorter');
    }
    db.exec(DRAWER_SCHEMA);
    this.since = this.clock()?.since;
  }

  private clock(): { since: number; swept: number } | undefined {
    return this.db.prepare('SELECT since, swept FROM drawer_clock').get() as { since: number; swept: number } | undefined;
  }

  /** A sweep starts at `nowSeconds`. Returns whether there was a break, so that the 60 days start again. */
  tick(nowSeconds: number): boolean {
    const last = this.clock();
    const broken = last !== undefined && (nowSeconds < last.since || nowSeconds - last.swept > MAX_GAP_S);
    const since = last === undefined || broken ? nowSeconds : last.since;
    this.db.prepare('INSERT OR REPLACE INTO drawer_clock (one, since, swept) VALUES (1, ?, ?)').run(since, nowSeconds);
    this.since = since;
    return broken;
  }

  /** Whether the switch has been on long enough for anything to expire. */
  private expires(nowSeconds: number): boolean {
    return this.since !== undefined && nowSeconds - this.since >= this.retentionS;
  }

  /**
   * Deletes messages of the mailbox lists, downloaded or not, that arrived `retentionS` ago: at least one, and no more
   * once any limit of `turn` is reached. Returns how many: 0, none is left.
   */
  expire(nowSeconds: number, turn = EXPIRE_TURN): number {
    if (!this.expires(nowSeconds)) return 0;
    const start = performance.now();
    return inTransaction(this.db, () => {
      // Answered by the index alone: reaching a row can cost reading a large envelope next to it.
      const over = this.db
        .prepare('SELECT addr_key, seq FROM message WHERE received_at <= ? ORDER BY received_at LIMIT ?')
        .all(nowSeconds - this.retentionS - RECEIVED_AT_SLACK_S, turn.messages) as { addr_key: Uint8Array; seq: number }[];
      const unlist = this.db.prepare('DELETE FROM message WHERE addr_key = ? AND seq = ? RETURNING id, size');
      const unwait = this.db.prepare('DELETE FROM undownloaded WHERE addr_key = ? AND id = ?');
      let gone = 0;
      let bytes = 0;
      for (const { addr_key, seq } of over) {
        const { id, size } = unlist.get(addr_key, seq) as { id: Uint8Array; size: number };
        unwait.run(addr_key, id);
        gone += 1;
        bytes += size;
        if (bytes >= turn.bytes || performance.now() - start >= turn.ms) break;
      }
      return gone;
    });
  }

  /** Weeks before this one are over. */
  private oldestWeek(nowSeconds: number): number {
    if (!this.expires(nowSeconds)) return 0;
    return Math.floor((nowSeconds - (this.retentionS - this.waitS)) / WEEK_S);
  }

  /** The ids of a mailbox's tranches, in order (hex). */
  list(addrKey: Uint8Array, nowSeconds: number): string[] {
    const rows = this.db
      .prepare('SELECT id FROM drawer_tranche WHERE addr_key = ? AND week >= ? ORDER BY position')
      .all(addrKey, this.oldestWeek(nowSeconds)) as { id: Uint8Array }[];
    return rows.map((row) => Buffer.from(row.id).toString('hex'));
  }

  /** The id of a mailbox's last tranche (hex): another one says there is more to download. */
  newest(addrKey: Uint8Array, nowSeconds: number): string | undefined {
    const row = this.db
      .prepare('SELECT id FROM drawer_tranche WHERE addr_key = ? AND week >= ? ORDER BY position DESC LIMIT 1')
      .get(addrKey, this.oldestWeek(nowSeconds)) as { id: Uint8Array } | undefined;
    return row && Buffer.from(row.id).toString('hex');
  }

  /** Up to `most` tranches of a mailbox from the one with that id (hex) on; none if it is not there. */
  read(addrKey: Uint8Array, id: string, most: number, nowSeconds: number): Tranche[] {
    return this.db
      .prepare(`SELECT id, sealed FROM drawer_tranche WHERE addr_key = ?1 AND week >= ?2 AND position >=
                  (SELECT position FROM drawer_tranche WHERE id = ?3 AND addr_key = ?1) ORDER BY position LIMIT ?4`)
      .all(addrKey, this.oldestWeek(nowSeconds), Buffer.from(id, 'hex'), most) as Tranche[];
  }

  /** The owner has these tranches (hex ids, at most `MAX_TAKEN`): they go. Any other id is ignored. Returns how many. */
  taken(addrKey: Uint8Array, ids: readonly string[]): number {
    if (ids.length > MAX_TAKEN) throw new RangeError('drawer: too many tranches');
    const remove = this.db.prepare('DELETE FROM drawer_tranche WHERE id = ? AND addr_key = ?');
    return inTransaction(this.db, () => ids.reduce((n, id) => n + Number(remove.run(Buffer.from(id, 'hex'), addrKey).changes), 0));
  }

  /** Deletes up to `most` tranches whose time is over. Returns how many. */
  prune(nowSeconds: number, most: number): number {
    return Number(this.db
      .prepare('DELETE FROM drawer_tranche WHERE id IN (SELECT id FROM drawer_tranche WHERE week < ? LIMIT ?)')
      .run(this.oldestWeek(nowSeconds), most).changes);
  }

  /** The first mailbox after `after` with mail to move at `nowSeconds`. */
  due(nowSeconds: number, after: Uint8Array = new Uint8Array(0)): Uint8Array | undefined {
    const row = this.db
      .prepare('SELECT addr_key FROM undownloaded WHERE addr_key > ? AND received_at < ? ORDER BY addr_key LIMIT 1')
      .get(after, this.cutoff(nowSeconds)) as { addr_key: Uint8Array } | undefined;
    return row?.addr_key;
  }

  /** Mail received before this is moved. */
  private cutoff(nowSeconds: number): number {
    return Math.floor(nowSeconds / DAY_S) * DAY_S - this.waitS;
  }

  /**
   * Moves mail of `addrKey` that is due to its drawer, up to `bytes` of it but at least one message, all in one
   * transaction. Returns how many messages.
   */
  move(addrKey: Uint8Array, kemKey: Uint8Array, nowSeconds: number, bytes = MOVE_BYTES): number {
    return inTransaction(this.db, () => {
      const waiting = this.db
        .prepare(`SELECT m.id, m.size FROM undownloaded u JOIN message m ON m.id = u.id AND m.addr_key = u.addr_key
                  WHERE u.addr_key = ? AND u.received_at < ? ORDER BY m.seq`)
        .all(addrKey, this.cutoff(nowSeconds)) as { id: Uint8Array; size: number }[];
      const load = this.db.prepare('SELECT received_at, is_read, origin, envelope FROM message WHERE id = ? AND addr_key = ?');
      const mails: DrawerMail[] = [];
      let total = 0;
      for (const { id, size } of waiting) {
        if (mails.length > 0 && total + size > bytes) break;
        const row = load.get(id, addrKey) as MailRow;
        mails.push({
          id, receivedAt: row.received_at, smtp: row.origin === 'smtp', read: row.is_read === null ? null : row.is_read === 1, envelope: row.envelope,
        });
        total += size;
      }
      const { last } = this.db.prepare('SELECT coalesce(max(position), 0) AS last FROM drawer_tranche WHERE addr_key = ?').get(addrKey) as { last: number };
      const insert = this.db.prepare('INSERT INTO drawer_tranche (addr_key, position, id, week, sealed) VALUES (?, ?, ?, ?, ?)');
      packTranches(mails).forEach((tranche, n) => {
        insert.run(addrKey, last + 1 + n, randomBytes(ID_BYTES), Math.floor(nowSeconds / WEEK_S), sealMailboxV2(addrKey, kemKey, tranche));
      });
      const unlist = this.db.prepare('DELETE FROM message WHERE id = ? AND addr_key = ?');
      const unwait = this.db.prepare('DELETE FROM undownloaded WHERE id = ? AND addr_key = ?');
      for (const { id } of mails) {
        unlist.run(id, addrKey);
        unwait.run(id, addrKey);
      }
      return mails.length;
    });
  }
}

export type DrawerSweepOptions = {
  drawer: Drawer;
  /** The X-Wing key of this mailbox; undefined: not here yet, its mail stays in the list. */
  kemKeyOf: (addrKey: Uint8Array) => Uint8Array | undefined;
  now: () => number;
  log: Logger;
  everyMs?: number;
};

/** Expires and moves what is due, a little per turn of the event loop. A failure leaves the rest for the next sweep. */
export async function sweepDrawers({ drawer, kemKeyOf, now, log }: DrawerSweepOptions, stopped: () => boolean = () => false): Promise<void> {
  const turn = () => new Promise<void>((resolve) => setImmediate(resolve));
  const seconds = Math.floor(now() / 1000);
  let mails = 0;
  let expired = 0;
  try {
    if (drawer.tick(seconds)) {
      log.warn('drawer: more than a day since the last sweep, or a clock set back: stored mail has its whole term again from now');
    }
    // Before the move: mail whose time is over does not go to the drawer.
    while (!stopped()) {
      const gone = drawer.expire(seconds);
      if (gone === 0) break;
      expired += gone;
      await turn();
    }
    while (!stopped() && drawer.prune(seconds, PRUNE_TRANCHES) === PRUNE_TRANCHES) await turn();
    let after: Uint8Array | undefined;
    while (!stopped()) {
      const addrKey = drawer.due(seconds, after);
      if (!addrKey) break;
      const kemKey = kemKeyOf(addrKey);
      const moved = kemKey ? drawer.move(addrKey, kemKey, seconds) : 0;
      mails += moved;
      if (moved === 0) after = addrKey;
      await turn();
    }
  } catch (error) {
    if (!stopped()) log.warn(`drawer: not everything could be moved or expired (${errorKind(error)}); tried again later`);
  }
  if (expired > 0) log.debug('drawer: mail whose time was over was deleted from the mailboxes');
  if (mails > 0) log.debug('drawer: mail nobody downloaded was put in its drawers');
}

/** Sweeps at start and then every hour (the move itself is due once a day). Returns the stop function. */
export function startDrawer(options: DrawerSweepOptions): () => void {
  let stopped = false;
  let sweeping = false;
  const run = () => {
    if (sweeping) return;
    sweeping = true;
    void sweepDrawers(options, () => stopped).finally(() => {
      sweeping = false;
    });
  };
  run();
  const timer = setInterval(run, options.everyMs ?? SWEEP_EVERY_MS);
  timer.unref();
  return () => {
    stopped = true;
    clearInterval(timer);
  };
}
