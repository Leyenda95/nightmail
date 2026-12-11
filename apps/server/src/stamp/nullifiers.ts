// Send stamp nullifiers already used, in the mail server database. 32 bytes per stamped delivery.
// A nullifier carries its day (it is H(..., day, k)), so one from another day never collides; the day is kept only
// to forget them: stamps of a day older than yesterday are refused anyway (stamps.ts), so their nullifiers are
// deleted (`prune`).
import type { Database } from '../storage/db.ts';

const SCHEMA = `
CREATE TABLE IF NOT EXISTS stamp_nullifier (
  nul BLOB PRIMARY KEY CHECK (length(nul) = 32),
  day INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS stamp_nullifier_day ON stamp_nullifier (day);
`;

const bytes = (nulHex: string) => {
  if (!/^[0-9a-f]{64}$/.test(nulHex)) throw new RangeError('stamp nullifier: expected 64 hex digits');
  return Buffer.from(nulHex, 'hex');
};

export class StampNullifiers {
  private readonly db: Database;

  constructor(db: Database) {
    this.db = db;
    db.exec(SCHEMA);
  }

  has(nulHex: string): boolean {
    return this.db.prepare('SELECT 1 FROM stamp_nullifier WHERE nul = ?').get(bytes(nulHex)) !== undefined;
  }

  /**
   * Records it if new: true if it was, false if it was already used. Atomic (one statement); inside a caller's
   * transaction it is undone with it.
   */
  claim(day: number, nulHex: string): boolean {
    if (!Number.isSafeInteger(day) || day < 0) throw new RangeError('stamp nullifier: bad day');
    return this.db.prepare('INSERT INTO stamp_nullifier (nul, day) VALUES (?, ?) ON CONFLICT DO NOTHING').run(bytes(nulHex), day).changes === 1;
  }

  /** Forgets the nullifiers of days before `oldestKept`. Returns how many. */
  prune(oldestKept: number): number {
    return Number(this.db.prepare('DELETE FROM stamp_nullifier WHERE day < ?').run(oldestKept).changes);
  }

  count(): number {
    return (this.db.prepare('SELECT count(*) AS n FROM stamp_nullifier').get() as { n: number }).n;
  }
}
