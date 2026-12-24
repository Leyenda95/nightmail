// The clock of a store that keeps things for a fixed time from the hour they came in: the private boxes (store.ts) and
// the pieces of the parcels (parcels.ts), each with its own tables. **A clock that jumps ahead expires nothing early**
// (the rule of the mailboxes' drawer, mailbox/drawer.ts):
//
// - Every round and every prune is a tick of `<name>_clock`, which keeps the time of the last one. More than `maxGapS`
//   between two ticks is a break: the server was stopped, or its clock jumped ahead, and the two cannot be told apart.
//   Then everything stored until then has the gap added to its life, written in `<name>_shift` as "what was stored
//   before this hour lives this many hours more": each keeps, on the new clock, the time it had left (never more than
//   a whole retention from then). The rows themselves are not touched, so their hour still says when they came.
// - A clock set back is followed (what was stored meanwhile lives that much longer), and a shift that pointed at hours
//   now in the future is brought back to the present. So a row can live longer than its term, never shorter, but for a
//   jump of less than `maxGapS`. A shift goes once nothing stored before it is left.
import type { Database } from '../storage/db.ts';

const HOUR_S = 3600;

const schema = (name: string) => `
CREATE TABLE IF NOT EXISTS ${name}_clock (
  one INTEGER PRIMARY KEY CHECK (one = 1),
  swept INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS ${name}_shift (
  before_hour INTEGER PRIMARY KEY,
  hours INTEGER NOT NULL CHECK (hours > 0)
) STRICT;`;

type Shift = { before_hour: number; hours: number };

export class StoreClock {
  private readonly db: Database;
  private readonly name: 'box' | 'parcel';
  private readonly retentionS: number;
  private readonly maxGapS: number;

  constructor(db: Database, name: 'box' | 'parcel', retentionS: number, maxGapS: number) {
    if (!(maxGapS > 0)) throw new RangeError(`${name} clock: expected a positive gap`);
    this.db = db;
    this.name = name;
    this.retentionS = retentionS;
    this.maxGapS = maxGapS;
    db.exec(schema(name));
  }

  /** The hours a break that ends at `nowSeconds` adds (0: none since the last tick). */
  private gap(nowSeconds: number, last: number | undefined): number {
    return last !== undefined && nowSeconds - last > this.maxGapS ? Math.ceil((nowSeconds - last) / HOUR_S) : 0;
  }

  private last(): number | undefined {
    return (this.db.prepare(`SELECT swept FROM ${this.name}_clock`).get() as { swept: number } | undefined)?.swept;
  }

  /** A tick at `nowSeconds`: after a break, what is stored lives the gap longer. Returns the hours added (0: no break). */
  tick(nowSeconds: number): number {
    const last = this.last();
    this.db.prepare(`INSERT OR REPLACE INTO ${this.name}_clock (one, swept) VALUES (1, ?)`).run(nowSeconds);
    if (last === undefined) return 0;
    const hour = Math.floor(nowSeconds / HOUR_S);
    const merge = `INSERT INTO ${this.name}_shift (before_hour, hours) VALUES (?, ?) ON CONFLICT (before_hour) DO UPDATE SET hours = hours + excluded.hours`;
    if (nowSeconds < last) {
      // Set back: a shift for "stored before an hour still to come" would cover what is stored from now on.
      const ahead = this.db.prepare(`DELETE FROM ${this.name}_shift WHERE before_hour > ? RETURNING hours`).all(hour) as { hours: number }[];
      const hours = ahead.reduce((sum, row) => sum + row.hours, 0);
      if (hours > 0) this.db.prepare(merge).run(hour, hours);
      return 0;
    }
    const hours = this.gap(nowSeconds, last);
    // What was stored under the clock before the break has an hour up to that of the last tick and a gap more; what
    // came after it (this hour on) has its whole term already.
    if (hours > 0) this.db.prepare(merge).run(Math.min(hour, Math.floor((last + this.maxGapS) / HOUR_S) + 1), hours);
    return hours;
  }

  /** The breaks, oldest first, each with the hours added to what was stored before it (its own and the later ones'). */
  private shifts(): { before: number; hours: number }[] {
    const rows = this.db.prepare(`SELECT before_hour, hours FROM ${this.name}_shift ORDER BY before_hour DESC`).all() as Shift[];
    let later = 0;
    return rows.map(({ before_hour: before, hours }) => ({ before, hours: (later += hours) })).reverse();
  }

  /** The first hour of what is stored after every break and still kept at `nowSeconds`. */
  private oldestKept(nowSeconds: number): number {
    return Math.floor((nowSeconds - this.retentionS) / HOUR_S);
  }

  /**
   * The first hour anything may still be kept from at `nowSeconds`: the rule of `over` for the oldest rows (with every
   * shift). A break no tick has seen yet counts as well: the first tick after it is up to a round away, and
   * whoever asks meanwhile would be told that nearly everything has expired.
   */
  keptFromHour(nowSeconds: number): number {
    return this.oldestKept(nowSeconds) - (this.shifts()[0]?.hours ?? 0) - this.gap(nowSeconds, this.last());
  }

  /**
   * The hours whose rows are over at `nowSeconds` (`from` to `until`, not included), after a tick: each stretch between
   * two breaks has its own end, since what was stored before a break lives its hours more.
   */
  over(nowSeconds: number): { from: number; until: number }[] {
    const oldestKept = this.oldestKept(nowSeconds);
    const stretches = [...this.shifts().map(({ before, hours }) => ({ end: before, kept: oldestKept - hours })), { end: Number.MAX_SAFE_INTEGER, kept: oldestKept }];
    let from = Number.MIN_SAFE_INTEGER;
    return stretches.flatMap(({ end, kept }) => {
      const stretch = { from, until: Math.min(end, kept) };
      from = end;
      return stretch.until > stretch.from ? [stretch] : [];
    });
  }

  /** Forgets the breaks before which nothing is left (`left`: whether anything is, stored before that hour). */
  forget(left: (beforeHour: number) => boolean): void {
    for (const { before } of this.shifts()) {
      if (left(before)) return;
      this.db.prepare(`DELETE FROM ${this.name}_shift WHERE before_hour = ?`).run(before);
    }
  }
}
