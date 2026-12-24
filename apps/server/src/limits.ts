// Mail server limits: per-key rate (a mailbox address, a bono id), caps shared by every client, and slots for
// expensive work. In memory and timer-free: the caller passes the current time in milliseconds.
//
// No limit is keyed by the client's IP: through the onion services every client arrives from the same address
// (tor itself), so a per-IP limit would be one bucket shared by everyone.
import type { Logger } from './log.ts';

export type RateLimit = { limit: number; windowMs: number; maxKeys?: number };

const DEFAULT_MAX_KEYS = 10_000;

/**
 * At most `limit` events per key in each `windowMs` window (fixed window, starting at the first event).
 * The number of remembered keys is bounded: when full, expired windows are dropped first, then the oldest.
 */
export class RateLimiter {
  private readonly limit: number;
  private readonly windowMs: number;
  private readonly maxKeys: number;
  private readonly windows = new Map<string, { start: number; count: number }>();

  constructor({ limit, windowMs, maxKeys = DEFAULT_MAX_KEYS }: RateLimit) {
    if (![limit, windowMs, maxKeys].every((n) => Number.isSafeInteger(n) && n > 0)) {
      throw new RangeError('rate limit: expected positive integers');
    }
    this.limit = limit;
    this.windowMs = windowMs;
    this.maxKeys = maxKeys;
  }

  get size(): number {
    return this.windows.size;
  }

  private count(key: string, now: number): number {
    const window = this.windows.get(key);
    return window && now - window.start < this.windowMs ? window.count : 0;
  }

  /** Events counted for the key in its current window (0 if it has none). */
  used(key: string, now: number): number {
    return this.count(key, now);
  }

  /** The most events per key and window. */
  get max(): number {
    return this.limit;
  }

  /** Whether the key still has room for an event of that `cost` (1 by default). Does not count anything. */
  allows(key: string, now: number, cost = 1): boolean {
    return this.count(key, now) + cost <= this.limit;
  }

  /**
   * Counts an event of that `cost` (1 by default; e.g. bytes for a byte budget) if there is room and returns
   * whether there was. Rejected events are not counted.
   */
  hit(key: string, now: number, cost = 1): boolean {
    if (!Number.isSafeInteger(cost) || cost < 1) throw new RangeError('rate limit: expected a positive integer cost');
    const count = this.count(key, now);
    if (count + cost > this.limit) return false;
    if (count === 0) this.open(key, now, cost);
    else this.windows.get(key)!.count = count + cost;
    return true;
  }

  /**
   * Undoes an event of that `cost` (1 by default) counted at `at` if it belongs to the key's current window (events
   * from a closed window are left alone). Never goes below 0.
   */
  refund(key: string, at: number, cost = 1): void {
    const window = this.windows.get(key);
    if (window && at >= window.start && at - window.start < this.windowMs) window.count = Math.max(0, window.count - cost);
  }

  /** Milliseconds until the key's current window ends (0 if it has none). */
  resetIn(key: string, now: number): number {
    const window = this.windows.get(key);
    return window ? Math.max(0, window.start + this.windowMs - now) : 0;
  }

  /** Drops expired windows so keys (e.g. IPs) are not retained longer than needed. */
  sweep(now: number): void {
    for (const [key, window] of this.windows) if (now - window.start >= this.windowMs) this.windows.delete(key);
  }

  private open(key: string, now: number, count: number): void {
    this.windows.delete(key); // a reopened window moves to the end of the insertion order
    if (this.windows.size >= this.maxKeys) this.makeRoom(now);
    this.windows.set(key, { start: now, count });
  }

  private makeRoom(now: number): void {
    this.sweep(now);
    if (this.windows.size >= this.maxKeys) this.windows.delete(this.windows.keys().next().value!);
  }
}

/**
 * Slots for concurrent expensive work, or the bytes it holds (taken so many at a time). No queue: when none is free,
 * the caller rejects.
 */
export class Slots {
  private readonly total: number;
  private free: number;

  constructor(total: number) {
    if (!Number.isSafeInteger(total) || total < 1) throw new RangeError('slots: expected a positive integer');
    this.total = total;
    this.free = total;
  }

  get available(): number {
    return this.free;
  }

  /** The part taken, from 0 to 1. */
  get fill(): number {
    return 1 - this.free / this.total;
  }

  tryAcquire(n = 1): boolean {
    if (this.free < n) return false;
    this.free -= n;
    return true;
  }

  release(n = 1): void {
    this.free += n;
  }
}

/** Text the server watch (infra/preprod/watch/watch.ps1) looks for in the server log. */
export const GLOBAL_CAP_ALARM = 'limits: global cap reached';

/** "per minute", "per hour", "per day", or "per <n> s". */
function perWindow(windowMs: number): string {
  const named: Record<number, string> = { 60_000: 'minute', 3_600_000: 'hour', 86_400_000: 'day' };
  return `per ${named[windowMs] ?? `${Math.ceil(windowMs / 1000)} s`}`;
}

/**
 * The operator's alarm for a cap shared by every client: one WARN line `limits: global cap reached, <name> (<what>)`,
 * at most once until `until` (the end of the window that is full). It names the cap only, never a client, box or
 * request. The server watch turns it into an alert: reaching a global cap means everyone is being refused, which is
 * either heavy use or abuse.
 */
export class Alarm {
  private readonly log: Pick<Logger, 'warn'>;
  private readonly text: string;
  private quietUntil = Number.NEGATIVE_INFINITY;

  constructor(log: Pick<Logger, 'warn'>, name: string, what: string) {
    if (!/^[a-z][a-z-]*$/.test(name)) throw new RangeError('alarm: the name is lowercase words and dashes');
    this.log = log;
    this.text = `${GLOBAL_CAP_ALARM}, ${name} (${what})`;
  }

  /** Logs the alarm unless it already did and `now` is before the end it was given then. */
  raise(now: number, until: number): void {
    if (now < this.quietUntil) return;
    this.quietUntil = Math.max(until, now + 1);
    this.log.warn(this.text);
  }
}

/**
 * A rate cap shared by every client (one window for all), with an `Alarm` the first time it refuses in a window.
 * Same semantics as a RateLimiter with a single key.
 */
export class GlobalCap {
  private readonly limiter: RateLimiter;
  private readonly alarm: Alarm;

  constructor(name: string, rate: RateLimit, log: Pick<Logger, 'warn'>) {
    this.limiter = new RateLimiter({ limit: rate.limit, windowMs: rate.windowMs, maxKeys: 1 });
    this.alarm = new Alarm(log, name, `${rate.limit} ${perWindow(rate.windowMs)}`);
  }

  private refused(now: number): false {
    this.alarm.raise(now, now + this.limiter.resetIn('all', now));
    return false;
  }

  /** Whether there is room for an event of that `cost` (1 by default). Counts nothing; a refusal raises the alarm. */
  allows(now: number, cost = 1): boolean {
    return this.limiter.allows('all', now, cost) || this.refused(now);
  }

  /** Counts an event of that `cost` if there is room and returns whether there was; a refusal raises the alarm. */
  hit(now: number, cost = 1): boolean {
    return this.limiter.hit('all', now, cost) || this.refused(now);
  }

  /** Undoes an event counted at `at` if it belongs to the current window (see RateLimiter.refund). */
  refund(at: number, cost = 1): void {
    this.limiter.refund('all', at, cost);
  }

  /** Milliseconds until the current window ends (0 if there is none). */
  resetIn(now: number): number {
    return this.limiter.resetIn('all', now);
  }

  /** How full the current window is, from 0 (empty or no window) to 1 (full). The proof of work watches it. */
  fill(now: number): number {
    return this.limiter.used('all', now) / this.limiter.max;
  }
}
