// Rounds (NIGHTMAIL_ROUNDS=on): what the server receives is published in fixed rounds, every
// `roundS` seconds (5 minutes by default), instead of at once.
//
// Why: with mail visible the instant it is stored, whoever watches when an envelope (or a private box) is written and
// when it is first read can pair sender and reader by their times. Within a round every arrival is held back and
// they all appear together at the round's end, under the same minute, in an order that says nothing of the order they
// came in: the times only say "some time in those five minutes".
//
// - **Held envelopes** (`HeldMailboxes`): a delivery (API or SMTP) is checked exactly as before (deliver.ts, smtp/
//   ingress.ts: stamps, caps, the box's limits and its quota) and answered as before, but stored in `held_envelope`
//   instead of `message`: invisible to the listing, the download and the bulletin of news. Its quota counts what is
//   stored and what is held. A stamp's nullifier goes in the same transaction as the held row (as before:
//   a delivery not held spends nothing). At the round each held envelope moves to `message` in its own
//   transaction (insert and delete together: a crash leaves it in one place), in a random order, all with the
//   round's time; the bulletin hears of them then (bulletin.ts). An envelope that no longer fits (it cannot happen
//   unless the quota changed meanwhile) is dropped, as one over the quota is when it arrives.
// - **Held boxes** (boxes/store.ts with `held: true`): the same for private boxes, in `held_box`.
// - `held_envelope` and `held_box` have no time column and no rowid (a random key): a copy of the database taken in
//   the middle of a round shows what waits, never when it came nor in which order. Both tables are empty right after
//   each round and exist only with the switch on.
// - The rounds are aligned on multiples of `roundS` since 1970 (so a restart does not move them), and the first one
//   runs at start: what was held when the server stopped is published then.
import { randomBytes, randomInt } from 'node:crypto';
import { bucketOfEnvelope } from '@nightmail/core-ts';
import { errorKind, type Logger } from '../log.ts';
import { type Database, inTransaction } from '../storage/db.ts';
import { type Delivery, type MailboxStore, QuotaExceeded } from './store.ts';

/** Default length of a round (NIGHTMAIL_ROUND_S). */
export const DEFAULT_ROUND_S = 300;
/** Shortest and longest round accepted. */
export const MIN_ROUND_S = 10;
export const MAX_ROUND_S = 3600;

const ID_BYTES = 16;
const ADDR_KEY_BYTES = 32;

const SCHEMA = `
CREATE TABLE IF NOT EXISTS held_envelope (
  id BLOB PRIMARY KEY CHECK (length(id) = ${ID_BYTES}),
  addr_key BLOB NOT NULL CHECK (length(addr_key) = ${ADDR_KEY_BYTES}),
  envelope BLOB NOT NULL,
  origin TEXT CHECK (origin = 'smtp')
) WITHOUT ROWID, STRICT;`;

type HeldRow = { addr_key: Uint8Array; envelope: Uint8Array; origin: string | null };

/** The store parts held mail goes through: the deliveries are held, everything else is the mailbox's own. */
export type MailboxParts = Pick<MailboxStore, 'list' | 'get' | 'envelopeSize' | 'deliver' | 'hasRoomFor' | 'setRead' | 'delete'>;

/** Fisher–Yates with a cryptographic source: the published order says nothing of the arrival order. */
export function shuffled<T>(items: T[]): T[] {
  for (let i = items.length - 1; i > 0; i--) {
    const j = randomInt(i + 1);
    [items[i], items[j]] = [items[j]!, items[i]!];
  }
  return items;
}

/**
 * The mailbox store with its deliveries held until the next round. Reads, read marks and deletions go straight to
 * the store; a held envelope is not there yet for any of them.
 */
export class HeldMailboxes implements MailboxParts {
  private readonly db: Database;
  private readonly inner: MailboxStore;

  constructor(db: Database, inner: MailboxStore) {
    this.db = db;
    this.inner = inner;
    db.exec(SCHEMA);
  }

  /** Envelopes waiting for the round. */
  held(): number {
    return (this.db.prepare('SELECT count(*) AS n FROM held_envelope').get() as { n: number }).n;
  }

  private heldBytes(addrKey: Uint8Array): number {
    const row = this.db.prepare('SELECT coalesce(sum(length(envelope)), 0) AS n FROM held_envelope WHERE addr_key = ?').get(addrKey) as { n: number };
    return row.n;
  }

  /** Room counts what the mailbox stores and what it has waiting. */
  hasRoomFor(addrKey: Uint8Array, envelopeLength: number): boolean {
    return this.inner.hasRoomFor(addrKey, this.heldBytes(addrKey) + envelopeLength);
  }

  /**
   * Holds one envelope per mailbox until the round, all or none, with the same checks and the same transaction rule as
   * `MailboxStore.deliver` (QuotaExceeded; `alsoInTransaction` runs once they are in). No time is kept.
   */
  deliver(deliveries: Iterable<Delivery>, _nowSeconds: number, alsoInTransaction?: () => void): void {
    inTransaction(this.db, () => {
      const insert = this.db.prepare('INSERT INTO held_envelope (id, addr_key, envelope, origin) VALUES (?, ?, ?, ?)');
      for (const { addrKey, envelope, origin } of deliveries) {
        if (addrKey.length !== ADDR_KEY_BYTES) throw new RangeError('addrKey: expected 32 bytes');
        bucketOfEnvelope(envelope.length); // the same sizes as the store
        if (!this.hasRoomFor(addrKey, envelope.length)) throw new QuotaExceeded('mailbox quota exceeded');
        insert.run(randomBytes(ID_BYTES), addrKey, envelope, origin === 'smtp' ? 'smtp' : null);
      }
      alsoInTransaction?.();
    });
  }

  /**
   * Publishes everything held: each envelope moves to the mailbox in its own transaction, in a random order, with
   * `nowSeconds` as its time (rounded to the minute by the store). Returns how many were published and how many
   * dropped for want of room.
   */
  flush(nowSeconds: number): { published: number; dropped: number } {
    const ids = shuffled((this.db.prepare('SELECT id FROM held_envelope').all() as { id: Uint8Array }[]).map((row) => row.id));
    const take = this.db.prepare('SELECT addr_key, envelope, origin FROM held_envelope WHERE id = ?');
    const remove = this.db.prepare('DELETE FROM held_envelope WHERE id = ?');
    let published = 0;
    let dropped = 0;
    for (const id of ids) {
      const row = take.get(id) as HeldRow | undefined;
      if (!row) continue;
      const delivery: Delivery = { addrKey: row.addr_key, envelope: row.envelope, ...(row.origin === 'smtp' && { origin: 'smtp' as const }) };
      try {
        this.inner.deliver([delivery], nowSeconds, () => remove.run(id));
        published += 1;
      } catch (error) {
        if (!(error instanceof QuotaExceeded)) throw error;
        remove.run(id);
        dropped += 1;
      }
    }
    return { published, dropped };
  }

  list(...args: Parameters<MailboxStore['list']>) {
    return this.inner.list(...args);
  }

  get(...args: Parameters<MailboxStore['get']>) {
    return this.inner.get(...args);
  }

  envelopeSize(...args: Parameters<MailboxStore['envelopeSize']>) {
    return this.inner.envelopeSize(...args);
  }

  setRead(...args: Parameters<MailboxStore['setRead']>) {
    return this.inner.setRead(...args);
  }

  delete(...args: Parameters<MailboxStore['delete']>) {
    return this.inner.delete(...args);
  }
}

/** The next round boundary after `nowMs`, in milliseconds. */
export function nextRoundMs(nowMs: number, roundS: number): number {
  const roundMs = roundS * 1000;
  return (Math.floor(nowMs / roundMs) + 1) * roundMs;
}

/**
 * Runs `publish` at start and then at every round boundary. Returns the stop function. A publication that throws is
 * logged (its kind only) and tried again at the next round: what it did not move stays held.
 */
export function startRounds(roundS: number, publish: (nowSeconds: number) => void, now: () => number, log: Logger): () => void {
  if (!Number.isSafeInteger(roundS) || roundS < MIN_ROUND_S || roundS > MAX_ROUND_S) throw new RangeError('rounds: length outside the accepted range');
  let timer: NodeJS.Timeout | undefined;
  let stopped = false;
  const run = () => {
    try {
      publish(Math.floor(now() / 1000));
    } catch (error) {
      log.warn(`rounds: a round could not be published (${errorKind(error)}); what waits goes at the next one`);
    }
  };
  const schedule = () => {
    if (stopped) return;
    const at = now();
    timer = setTimeout(() => {
      run();
      schedule();
    }, Math.max(0, nextRoundMs(at, roundS) - at));
    timer.unref();
  };
  run();
  schedule();
  return () => {
    stopped = true;
    if (timer) clearTimeout(timer);
  };
}
