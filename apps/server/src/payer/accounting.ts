// Payer DUST accounting: a hard hourly spending cap and a lost-fee metric. In memory and timer-free:
// callers pass the current time (ms). Amounts are DUST in base units (10^-15), as the wallet reports them.

const HOUR_MS = 60 * 60_000;
const DUST_DECIMALS = 15;

/** Base units as whole DUST for the log, exact and without trailing zeros: 377000000000000n is '0.377'. */
export function dustText(units: bigint): string {
  const sign = units < 0n ? '-' : '';
  const digits = (units < 0n ? -units : units).toString().padStart(DUST_DECIMALS + 1, '0');
  const fraction = digits.slice(-DUST_DECIMALS).replace(/0+$/, '');
  return `${sign}${digits.slice(0, -DUST_DECIMALS)}${fraction ? `.${fraction}` : ''}`;
}

/**
 * Spending cap over a sliding window (one hour). Only the serial queue uses it, so checking and
 * recording within one job is atomic.
 */
export class HourlyCap {
  readonly cap: bigint;
  private readonly windowMs: number;
  private spends: { at: number; amount: bigint }[] = [];

  constructor(cap: bigint, windowMs = HOUR_MS) {
    if (cap < 0n) throw new RangeError('cap: expected a non-negative amount');
    if (!Number.isSafeInteger(windowMs) || windowMs < 1) throw new RangeError('cap: expected a positive window');
    this.cap = cap;
    this.windowMs = windowMs;
  }

  private prune(now: number): void {
    this.spends = this.spends.filter((s) => now - s.at < this.windowMs);
  }

  spent(now: number): bigint {
    this.prune(now);
    return this.spends.reduce((sum, s) => sum + s.amount, 0n);
  }

  /** Whether `amount` more fits under the cap right now. Records nothing. */
  allows(amount: bigint, now: number): boolean {
    return this.spent(now) + amount <= this.cap;
  }

  /** Whether `amount` fits with an empty window. If not, waiting won't help: the cap must be raised. */
  fits(amount: bigint): boolean {
    return amount <= this.cap;
  }

  record(amount: bigint, now: number): void {
    this.spends.push({ at: now, amount });
  }

  /** Milliseconds until the oldest spend leaves the window (0 if there is none). */
  retryAfterMs(now: number): number {
    this.prune(now);
    const oldest = this.spends[0];
    return oldest ? oldest.at + this.windowMs - now : 0;
  }
}

export type LostFeesSnapshot = { count: number; dust: bigint; byCause: Record<string, { count: number; dust: bigint }> };

/**
 * Fees paid for transactions that landed in a block without applying anything (FailFallible...). The
 * cause is `<operation>:<block status>`; the exact reason is in the node log (look it up by hash).
 */
export class LostFees {
  private readonly byCause = new Map<string, { count: number; dust: bigint }>();

  add(cause: string, dust: bigint): void {
    const entry = this.byCause.get(cause) ?? { count: 0, dust: 0n };
    this.byCause.set(cause, { count: entry.count + 1, dust: entry.dust + dust });
  }

  snapshot(): LostFeesSnapshot {
    const entries = [...this.byCause].map(([cause, e]) => [cause, { ...e }] as const);
    return {
      count: entries.reduce((n, [, e]) => n + e.count, 0),
      dust: entries.reduce((sum, [, e]) => sum + e.dust, 0n),
      byCause: Object.fromEntries(entries),
    };
  }
}

const DAY_MS = 24 * HOUR_MS;

/** What `DailyCap` keeps (and the payer writes to disk): DUST spent per hour, keyed by the hour's start (Unix ms). */
export type DailySpends = ReadonlyMap<number, bigint>;

/**
 * Spending cap over the last 24 hours, for every kind together, kept by the hour so that it can be written to disk
 * and survive a restart (`onChange` is told after each spend; payer/spend-log.ts saves it). Only the hour of each
 * spend is kept, never its exact time: it is the operator's own figure, and the chain has the transactions anyway.
 * The window is counted in whole hours: a spend leaves it 24 to 25 hours later.
 */
export class DailyCap {
  readonly cap: bigint;
  private readonly hours = new Map<number, bigint>();
  private readonly onChange: (spends: DailySpends) => void;

  constructor(cap: bigint, saved: DailySpends = new Map(), onChange: (spends: DailySpends) => void = () => {}) {
    if (cap < 0n) throw new RangeError('cap: expected a non-negative amount');
    this.cap = cap;
    this.onChange = onChange;
    for (const [hour, amount] of saved) if (amount > 0n) this.hours.set(hour, amount);
  }

  private static hourOf(now: number): number {
    return Math.floor(now / HOUR_MS) * HOUR_MS;
  }

  /** Drops the hours that ended a day ago or more (a spend counts for at least 24 hours). */
  private prune(now: number): void {
    for (const hour of this.hours.keys()) if (hour + DAY_MS + HOUR_MS <= now) this.hours.delete(hour);
  }

  spent(now: number): bigint {
    this.prune(now);
    let sum = 0n;
    for (const amount of this.hours.values()) sum += amount;
    return sum;
  }

  /** Whether `amount` more fits under the cap right now. Records nothing. */
  allows(amount: bigint, now: number): boolean {
    return this.spent(now) + amount <= this.cap;
  }

  /** Whether `amount` fits with an empty window. If not, waiting won't help: the cap must be raised. */
  fits(amount: bigint): boolean {
    return amount <= this.cap;
  }

  /** Records a spend in its hour and tells `onChange` (which may throw: the spend stays recorded in memory). */
  record(amount: bigint, now: number): void {
    this.prune(now);
    const hour = DailyCap.hourOf(now);
    this.hours.set(hour, (this.hours.get(hour) ?? 0n) + amount);
    this.onChange(new Map(this.hours));
  }

  /** Milliseconds until the oldest hour leaves the window (0 if there is none). */
  retryAfterMs(now: number): number {
    this.prune(now);
    const oldest = Math.min(...this.hours.keys());
    return Number.isFinite(oldest) ? Math.max(1, oldest + DAY_MS + HOUR_MS - now) : 0;
  }
}
