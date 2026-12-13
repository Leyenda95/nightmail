// Anonymous send stamps on deliveries.
//
// A delivery may carry `NightMail-Stamp: <base64url, no padding, of the stamp>`: a zero-knowledge proof made by the
// sender's app that it holds a bono of NightMailRegistry's `bonos` tree and that this is its send number k of day D
// with k below its plan's daily quota, plus the nullifier n = H("nightmail:send:", ctx, s, D, k). The server learns
// neither the bono, nor the plan, nor k, and two stamps cannot be linked. A valid stamp with an unused n exempts the
// delivery from the proof of work; n is kept so it cannot be used twice. The proof also binds the stamp to the
// ephemeral key of ONE envelope and to ONE mail server: whoever sees a stamp on its way cannot use it
// for another envelope, nor at another server; and it shows the bono was not expired at a registry period.
//
// Mode (NIGHTMAIL_STAMP): `off` ignores the header (deliveries as before); `optional` (default) accepts stamps and
// falls back to the proof of work without one; `required` refuses a delivery without one (429 stamp_required).
//
// Checks, from the cheapest: the header's length and alphabet; then the verifier process without the proof
// (`inspect`: shape, fixed SendStamp address, the transcript, TTL = end of day D); then here: ctx = the registry's,
// the server = this one, D = today (UTC, server time) or yesterday during the first hour of today, the root one of
// the last checkpoint roots of `bonos` and the period the registry's (roots.ts); then the proof (`verify`, ~5 ms);
// and only then whether n was used. «Used» is answered only for a stamp whose proof holds, so nobody but its holder
// learns whether a nullifier was spent. A root not known yet while the last read of the registry is too recent is
// `later` (the sender may come back once it can be read again), not `invalid`; a root or a period no longer
// accepted is `stale` (the app reads the registry again and makes new stamps). The envelope's ephemeral key is
// compared by the delivery once the body is in, and the nullifier is recorded in the same transaction as the stored
// envelope (deliver.ts), so a stamp is spent only by mail really stored. Checks that do not end valid have a cap of
// their own (deliver.ts).
import { stampServerId, toHex } from '@nightmail/midnight';
import type { Logger } from '../log.ts';
import type { BonoRoots } from './roots.ts';
import type { StampNullifiers } from './nullifiers.ts';
import { type StampAnswer, type StampVerifier, VerifierBusy } from './verifier.ts';

/** The request header (Node gives header names in lower case). */
export const STAMP_HEADER = 'nightmail-stamp';
export const STAMP_MODES = ['off', 'optional', 'required'] as const;
export type StampMode = (typeof STAMP_MODES)[number];
export const DEFAULT_STAMP_MODE: StampMode = 'optional';

/** Longest header accepted: base64url of the verifier's largest stamp (12 KiB); a real one is about 7.9 KB. */
export const MAX_STAMP_HEADER_LENGTH = Math.ceil((12 * 1024 * 4) / 3);
const BASE64URL = /^[A-Za-z0-9_-]+$/;

export const DAY_MS = 86_400_000;
/** During this first part of a day (UTC), stamps of the day before are still accepted. */
export const YESTERDAY_GRACE_MS = 3_600_000;

/** Days since 1970-01-01 UTC. */
export const dayOf = (ms: number): number => Math.floor(ms / DAY_MS);

/** The stamp days accepted at `now`: today, and yesterday during the first hour of today. */
export function acceptedDays(now: number): number[] {
  const today = dayOf(now);
  return now - today * DAY_MS < YESTERDAY_GRACE_MS ? [today, today - 1] : [today];
}

/** Seconds until the next UTC day starts (Retry-After of stamp_required: a new day brings a new quota). */
export const secondsToNextDay = (now: number): number => Math.max(1, Math.ceil(((dayOf(now) + 1) * DAY_MS - now) / 1000));

/** The header if well formed (length and base64url without padding), else undefined. */
export function stampHeader(value: string | string[] | undefined): string | undefined {
  if (typeof value !== 'string' || value.length > MAX_STAMP_HEADER_LENGTH || value.length % 4 === 1 || !BASE64URL.test(value)) return undefined;
  return value;
}

/**
 * What a stamp is worth: `valid` (unused n, to be recorded with the delivery of the envelope whose ephemeral key is
 * `eph`), `used`, `invalid` (any check failed; `reason` only reaches the debug log), `stale` (its checkpoint root
 * or its period is no longer accepted), `later` (its root or period is not known yet and the registry cannot be
 * read again for `retryAfterS` seconds), `busy` (too many waiting for the verifier) or `unavailable` (the verifier
 * or the registry cannot be checked now).
 */
export type StampCheck =
  | { kind: 'valid'; day: number; nul: string; eph: string }
  | { kind: 'used' }
  | { kind: 'invalid'; reason: string }
  | { kind: 'stale' }
  | { kind: 'later'; retryAfterS: number }
  | { kind: 'busy' }
  | { kind: 'unavailable' };

const PUBLIC = ['ctx', 'root', 'day', 'nul', 'period', 'eph', 'server'] as const;

/** This server's identity in a stamp, in hex: the app proves its stamps for the mail domain it delivers to. */
export const serverIdOf = (mailDomain: string): string => toHex(stampServerId(mailDomain));

export type StampServiceDeps = {
  mode: StampMode;
  verifier: StampVerifier;
  roots: Pick<BonoRoots, 'check'>;
  nullifiers: StampNullifiers;
  /** ctx of the registry the bonos are from (hex): `ctx(registryAddress)`. */
  ctx: string;
  /** This server's identity in a stamp (hex): `stampServerId(mailDomain)`. */
  server: string;
  log: Pick<Logger, 'debug'>;
};

export class StampService {
  readonly mode: StampMode;
  private readonly deps: StampServiceDeps;
  private prunedFor = Number.NEGATIVE_INFINITY;

  constructor(deps: StampServiceDeps) {
    this.mode = deps.mode;
    this.deps = deps;
  }

  /** Whether stamps can be checked now: mode not off and the verifier running. */
  usable(): boolean {
    return this.mode !== 'off' && this.deps.verifier.available();
  }

  /** Checks a well-formed header (`stampHeader`) at `now`. Never rejects. */
  async check(header: string, now: number): Promise<StampCheck> {
    this.prune(now);
    try {
      const inspected = await this.deps.verifier.inspect(header);
      const cheap = await this.cheapChecks(inspected, now);
      if (cheap.kind !== 'valid') return cheap;
      const verified = await this.deps.verifier.verify(header);
      if (!verified.ok) return { kind: 'invalid', reason: verified.reason };
      // The same bytes: the same values (checked anyway).
      if (inspected.ok && PUBLIC.some((field) => verified[field] !== inspected[field])) return { kind: 'invalid', reason: 'mismatch' };
      // Only now: whether a nullifier was spent is told only to whoever holds a stamp with a valid proof for it.
      if (this.deps.nullifiers.has(cheap.nul)) return { kind: 'used' };
      return cheap;
    } catch (error) {
      return error instanceof VerifierBusy ? { kind: 'busy' } : { kind: 'unavailable' };
    }
  }

  private async cheapChecks(answer: StampAnswer, now: number): Promise<StampCheck> {
    if (!answer.ok) return { kind: 'invalid', reason: answer.reason };
    if (answer.ctx !== this.deps.ctx) return { kind: 'invalid', reason: 'ctx' };
    if (answer.server !== this.deps.server) return { kind: 'invalid', reason: 'server' };
    if (!acceptedDays(now).includes(answer.day)) return { kind: 'invalid', reason: 'day' };
    const root = await this.deps.roots.check(answer.root, answer.period, now);
    if (root === 'unavailable') return { kind: 'unavailable' };
    if (root === 'unknown') return { kind: 'invalid', reason: 'root' };
    if (root === 'stale') return { kind: 'stale' };
    if (root !== 'known') return { kind: 'later', retryAfterS: Math.max(1, Math.ceil(root.readableInMs / 1000)) };
    return { kind: 'valid', day: answer.day, nul: answer.nul, eph: answer.eph };
  }

  /**
   * Records the nullifier of a valid stamp; false if it was used meanwhile (two deliveries with the same stamp at
   * once). Called inside the transaction that stores the envelope.
   */
  claim(stamp: { day: number; nul: string }): boolean {
    return this.deps.nullifiers.claim(stamp.day, stamp.nul);
  }

  /** Once per day: forgets nullifiers of days no longer accepted. */
  private prune(now: number): void {
    const today = dayOf(now);
    if (today <= this.prunedFor) return;
    this.prunedFor = today;
    const removed = this.deps.nullifiers.prune(today - 1);
    if (removed > 0) this.deps.log.debug(`stamps: ${removed} old nullifiers forgotten`);
  }
}
