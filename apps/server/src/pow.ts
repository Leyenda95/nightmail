// Proof of work asked of the apps when a limited route is under heavy use (design in docs, fase5-5-5b).
// Off by default: with the level at 0 nothing is asked and nothing is computed.
//
// One `PowService` per service (mail, issuer, relayer), each with its own random key and memory, and one `PowGate`
// per route with its own level. A route that wants work answers 428 with `gate.challenge(now)`; the app solves it and
// repeats the same request with the `NightMail-PoW` header, which the service checks once (`service.check`).
//
//   seed   (32 bytes, opaque to the app) = salt (8, random) ‖ expiry (u32, Unix s) ‖ 0 (4) ‖ mac (16)
//            mac = HMAC-SHA256(key, "nightmail/pow-seed/v1" ‖ service ‖ salt ‖ expiry)[0..16]
//   header NightMail-PoW: v1.<seed 64 hex>.<effort, decimal>.<nonce 32 hex>.<solution 32 hex>
//
// The calculation (Equi-X and the effort rule) is packages/core-ts/src/pow.ts; the spec packages/test-vectors/pow.
// In memory and timer-free like limits.ts: the caller passes the time in milliseconds. Nothing per request is logged,
// only level changes. The key is random per process and service: restarting invalidates pending challenges (the app
// gets a new 428 and repeats), and no secret goes to the .env or the disk.
import { createHmac, randomBytes, timingSafeEqual } from 'node:crypto';
import { POW_NONCE_LENGTH, POW_SEED_LENGTH, POW_SOLUTION_LENGTH, verifyPow } from '@nightmail/core-ts';
import { Alarm, type GlobalCap } from './limits.ts';
import type { Logger } from './log.ts';

/** The request header with the solution (HTTP headers are case-insensitive; Node gives them in lower case). */
export const POW_HEADER = 'nightmail-pow';
/** How long a challenge can be used. The app stops solving 10 s before it ends. */
export const POW_TTL_S = 600;
/** Effort for each level (index): level 0 asks nothing; each level is 4 times the one before. */
export const POW_EFFORTS = [0, 64, 256, 1024, 4096, 16384, 65536] as const;
export const MAX_POW_LEVEL = POW_EFFORTS.length - 1;
/** Default levels: never asked unless the gate turns itself on, and at most level 4. */
export const DEFAULT_POW_MIN_LEVEL = 0;
export const DEFAULT_POW_MAX_LEVEL = 4;
/** Levels that never ask for work: what a route gets when it is built without a service (unit tests of its caps). */
export const POW_OFF: PowLevels = Object.freeze({ minLevel: 0, maxLevel: 0 });
/** A watched cap at or above this part of its window turns the gate on (level 1) and keeps it from going down. */
export const POW_ON_FILL = 0.5;
/** At most one raise per gate in this time, and only after a cap refused a request that brought its work. */
export const POW_RAISE_EVERY_MS = 5 * 60_000;
/** One level down per this much time with no watched cap at or above POW_ON_FILL. */
export const POW_CALM_MS = 60 * 60_000;
/** Used seeds remembered per service; when full, a paid request is refused as busy (and the alarm goes off). */
export const DEFAULT_MAX_USED_SEEDS = 200_000;

/** Text the server watch looks for when a gate goes up (WARN) and when it is off again (INFO). */
export const POW_RAISED_ALARM = 'limits: proof of work raised';
export const POW_OFF_NOTICE = 'limits: proof of work off';

const SEED_DOMAIN = 'nightmail/pow-seed/v1';
const SALT_LENGTH = 8;
const MAC_LENGTH = 16;
const HEADER_PATTERN = /^v1\.([0-9a-f]{64})\.([1-9][0-9]{0,9})\.([0-9a-f]{32})\.([0-9a-f]{32})$/;

export type PowServiceName = 'mail' | 'issuer' | 'relayer';

/** The challenge as the app receives it, in a 428 body or in `GET /v1/pow`. */
export type PowChallenge = { v: 1; seed: string; effort: number; ttlS: number };

/**
 * A checked solution: the effort it pays for, its seed, and whether a gate already spent it on this request (one
 * proof can pass several gates of the same request, e.g. relay and then relay-mint, and is spent once).
 */
export type PowProof = { readonly seed: string; readonly effort: number; spent: boolean };

/** What a gate says about a request: go on, answer 428 with a new challenge, or answer busy (memory full). */
export type PowAdmission = 'ok' | 'required' | 'busy';

/** The 428 body. */
export function powRequiredBody(challenge: PowChallenge): { error: 'pow_required'; pow: PowChallenge } {
  return { error: 'pow_required', pow: challenge };
}

export type PowLevels = { minLevel: number; maxLevel: number };

function checkLevels({ minLevel, maxLevel }: PowLevels): void {
  const ok = (n: number) => Number.isSafeInteger(n) && n >= 0 && n <= MAX_POW_LEVEL;
  if (!ok(minLevel) || !ok(maxLevel)) throw new RangeError(`proof of work: levels are integers from 0 to ${MAX_POW_LEVEL}`);
  if (minLevel > maxLevel) throw new RangeError('proof of work: the minimum level is above the maximum');
}

/**
 * One service's challenges and the memory of the seeds already used. A seed can pay for one admitted request:
 * `check` says what a header pays, `spend` marks the seed used when the request is admitted, `refund` gives it back
 * where the request is refused for reasons that are not the client's (busy, a full byte budget).
 */
export class PowService {
  readonly name: PowServiceName;
  readonly levels: PowLevels;
  private readonly log: Pick<Logger, 'info' | 'warn'>;
  private readonly key: Buffer;
  private readonly maxUsed: number;
  private readonly full: Alarm;
  // Two generations rotated every POW_TTL_S: a seed spent at t stays remembered until at least t + ttl, after its
  // expiry (it was issued before t with a ttl from then).
  private current = new Set<string>();
  private previous = new Set<string>();
  private rotateAt = Number.NEGATIVE_INFINITY;

  /** Effort per level: POW_EFFORTS, or a cheaper table in tests (solving here is interpreted and slow). */
  readonly efforts: readonly number[];

  constructor(
    name: PowServiceName, levels: PowLevels, log: Pick<Logger, 'info' | 'warn'>,
    { maxUsed = DEFAULT_MAX_USED_SEEDS, efforts = POW_EFFORTS }: { maxUsed?: number; efforts?: readonly number[] } = {},
  ) {
    checkLevels(levels);
    if (!Number.isSafeInteger(maxUsed) || maxUsed < 1) throw new RangeError('proof of work: expected a positive memory size');
    if (efforts.length !== POW_EFFORTS.length || efforts[0] !== 0 || !efforts.slice(1).every((e) => Number.isSafeInteger(e) && e >= 1)) {
      throw new RangeError('proof of work: one effort per level, 0 for level 0');
    }
    this.name = name;
    this.levels = { ...levels };
    this.efforts = efforts;
    this.log = log;
    this.key = randomBytes(32);
    this.maxUsed = maxUsed;
    this.full = new Alarm(log, `pow-${name}-seeds`, `${maxUsed} solutions in ${POW_TTL_S} s`);
  }

  /**
   * A gate for one route, watching these caps (a gate with no caps only follows the operator's minimum). With
   * `loadOnly` the gate ignores the operator's minimum and only follows its caps (still within the maximum): for work
   * that is normally exempt, such as checking a send stamp, which the manual "under attack" switch must not tax.
   * `floor` gives a level the gate never goes below at that moment (still within the maximum, also with `loadOnly`):
   * a route can ask the most work while one of its caps is full instead of shutting everyone out (relayer.ts), or keep
   * a fixed minimum of its own (the free plan, issuer-api.ts). `base` is a level the gate always asks (within the
   * maximum) and rests at: unlike a `floor` it is where the gate starts, so reaching it is not announced as a raise
   * (the writes that would otherwise cost nothing: boxes, lists, packs, parcels).
   */
  gate(
    name: string, caps: readonly GlobalCap[],
    { loadOnly = false, floor, base = 0 }: { loadOnly?: boolean; floor?: (now: number) => number; base?: number } = {},
  ): PowGate {
    return new PowGate(this, name, caps, this.log, loadOnly, floor, base);
  }

  private mac(salt: Uint8Array, expiry: Uint8Array): Buffer {
    return createHmac('sha256', this.key).update(SEED_DOMAIN).update(this.name).update(salt).update(expiry).digest()
      .subarray(0, MAC_LENGTH);
  }

  /** A fresh seed (hex), valid for POW_TTL_S from `now`. */
  newSeed(now: number): string {
    const salt = randomBytes(SALT_LENGTH);
    const expiry = Buffer.alloc(4);
    expiry.writeUInt32BE(Math.floor(now / 1000) + POW_TTL_S);
    return Buffer.concat([salt, expiry, Buffer.alloc(4), this.mac(salt, expiry)]).toString('hex');
  }

  private rotate(now: number): void {
    if (now < this.rotateAt) return;
    // More than two periods idle: both generations are past every seed's expiry.
    this.previous = now - this.rotateAt >= POW_TTL_S * 1000 ? new Set() : this.current;
    this.current = new Set();
    this.rotateAt = now + POW_TTL_S * 1000;
  }

  private isUsed(seed: string): boolean {
    return this.current.has(seed) || this.previous.has(seed);
  }

  /**
   * What the header pays for: its effort if it is well formed, its seed was issued by this service and has not
   * expired nor been used, and the solution is valid for that effort; otherwise null. Whether the effort is enough
   * is the gate's to say. Never throws.
   */
  check(header: string | string[] | undefined, now: number): PowProof | null {
    if (typeof header !== 'string') return null;
    const m = HEADER_PATTERN.exec(header);
    if (!m) return null;
    const [, seedHex, effortText, nonceHex, solutionHex] = m as unknown as [string, string, string, string, string];
    const effort = Number(effortText);
    if (effort > 0xffff_ffff) return null;
    const seed = Buffer.from(seedHex, 'hex');
    const expiry = seed.subarray(SALT_LENGTH, SALT_LENGTH + 4);
    if (seed.readUInt32BE(SALT_LENGTH + 4) !== 0) return null;
    const mac = seed.subarray(POW_SEED_LENGTH - MAC_LENGTH);
    if (!timingSafeEqual(mac, this.mac(seed.subarray(0, SALT_LENGTH), expiry))) return null;
    if (Math.floor(now / 1000) >= expiry.readUInt32BE(0)) return null;
    this.rotate(now);
    if (this.isUsed(seedHex)) return null;
    const nonce = Buffer.from(nonceHex, 'hex');
    const solution = Buffer.from(solutionHex, 'hex');
    if (nonce.length !== POW_NONCE_LENGTH || solution.length !== POW_SOLUTION_LENGTH) return null;
    return verifyPow(seed, effort, { nonce, solution }) ? { seed: seedHex, effort, spent: false } : null;
  }

  /**
   * Marks the proof's seed used, when the request it paid for is admitted: `used` if it was used meanwhile (two
   * requests with the same header at once), `full` if the memory is (the alarm goes off). Gates call it.
   */
  spend(proof: PowProof, now: number): 'ok' | 'used' | 'full' {
    if (proof.spent) return 'ok';
    this.rotate(now);
    if (this.isUsed(proof.seed)) return 'used';
    if (this.current.size + this.previous.size >= this.maxUsed) {
      this.full.raise(now, this.rotateAt);
      return 'full';
    }
    this.current.add(proof.seed);
    proof.spent = true;
    return 'ok';
  }

  /**
   * Gives a spent seed back: the request it paid for was refused for a reason that is not the client's (busy, a
   * full byte budget), so the client can repeat it without solving again. Nothing if it was not spent (or null).
   */
  refund(proof: PowProof | null): void {
    if (!proof?.spent) return;
    this.current.delete(proof.seed);
    this.previous.delete(proof.seed);
    proof.spent = false;
  }

  /** Seeds remembered (for tests). */
  get usedCount(): number {
    return this.current.size + this.previous.size;
  }
}

/**
 * One route's level. Evaluated when a request arrives (no timers): on when a watched cap passes POW_ON_FILL, one up
 * (at most every POW_RAISE_EVERY_MS) when a watched cap refuses a request that brought its work, one down per
 * POW_CALM_MS with every watched cap below POW_ON_FILL. Always within the operator's minimum (unless built
 * `loadOnly`) and maximum.
 */
export class PowGate {
  readonly name: string;
  private readonly service: PowService;
  private readonly caps: readonly GlobalCap[];
  private readonly log: Pick<Logger, 'info' | 'warn'>;
  private readonly loadOnly: boolean;
  private readonly floor: ((now: number) => number) | undefined;
  /** The level the gate always asks and rests at (`base`). */
  private readonly base: number;
  /** The route's own minimum at the last update (`floor`). */
  private floorLevel = 0;
  /** The level the load asks for, before the operator's minimum and maximum. */
  private loadLevel = 0;
  private lastRaise = Number.NEGATIVE_INFINITY;
  /** The last time a watched cap was at or above POW_ON_FILL, or the last step down. */
  private lastBusy = Number.NEGATIVE_INFINITY;
  /**
   * The level last announced in the log. Starts at the gate's `base`, so an operator minimum above it is logged at the
   * first request and the base itself never is.
   */
  private shown: number;

  constructor(
    service: PowService, name: string, caps: readonly GlobalCap[], log: Pick<Logger, 'info' | 'warn'>, loadOnly = false,
    floor?: (now: number) => number, base = 0,
  ) {
    if (!/^[a-z][a-z-]*$/.test(name)) throw new RangeError('proof of work: the gate name is lowercase words and dashes');
    if (!Number.isSafeInteger(base) || base < 0 || base > MAX_POW_LEVEL) throw new RangeError(`proof of work: the base is a level from 0 to ${MAX_POW_LEVEL}`);
    this.service = service;
    this.name = name;
    this.caps = caps;
    this.log = log;
    this.loadOnly = loadOnly;
    this.floor = floor;
    this.base = base;
    this.shown = Math.min(service.levels.maxLevel, base);
  }

  private clamp(level: number): number {
    const { minLevel, maxLevel } = this.service.levels;
    return Math.min(maxLevel, Math.max(this.loadOnly ? 0 : minLevel, this.base, this.floorLevel, level));
  }

  private busy(now: number): boolean {
    return this.caps.some((cap) => cap.fill(now) >= POW_ON_FILL);
  }

  private update(now: number): void {
    if (this.floor) this.floorLevel = Math.max(0, Math.min(MAX_POW_LEVEL, Math.floor(this.floor(now))));
    if (this.busy(now)) {
      this.lastBusy = now;
      if (this.loadLevel === 0) {
        this.loadLevel = 1;
        this.lastRaise = now;
      }
    } else {
      while (this.loadLevel > 0 && now - this.lastBusy >= POW_CALM_MS) {
        this.loadLevel -= 1;
        this.lastBusy += POW_CALM_MS;
      }
    }
    this.announce();
  }

  private announce(): void {
    const level = this.clamp(this.loadLevel);
    if (level === this.shown) return;
    if (level > this.shown) this.log.warn(`${POW_RAISED_ALARM}, ${this.name} (level ${level}, effort ${this.service.efforts[level]})`);
    else if (level === 0) this.log.info(`${POW_OFF_NOTICE}, ${this.name}`);
    else this.log.info(`limits: proof of work lowered, ${this.name} (level ${level}, effort ${this.service.efforts[level]})`);
    this.shown = level;
  }

  /** The level now (0 = nothing asked). */
  level(now: number): number {
    this.update(now);
    return this.shown;
  }

  /** The effort asked now (0 = nothing). */
  effort(now: number): number {
    return this.service.efforts[this.level(now)]!;
  }

  /**
   * Whether a request that paid `proof` (null: none or not valid) must be answered with a 428: the gate asks some
   * effort now and the proof does not reach it. The effort that counts is the current one, not the one in the
   * challenge: saving up cheap challenges before a raise does not help.
   */
  requires(proof: PowProof | null, now: number): boolean {
    const effort = this.effort(now);
    return effort > 0 && (proof === null || proof.effort < effort);
  }

  /**
   * The gate's decision on a request that brought `proof` (null: none or not valid). `ok` with nothing asked now, or
   * with the proof enough and now spent; `required` (answer 428 with `challenge`) if it is missing, too small or was
   * just used by another request; `busy` if the memory of used seeds is full.
   */
  admit(proof: PowProof | null, now: number): PowAdmission {
    if (this.effort(now) === 0) return 'ok';
    if (proof === null || this.requires(proof, now)) return 'required';
    const spent = this.service.spend(proof, now);
    return spent === 'ok' ? 'ok' : spent === 'used' ? 'required' : 'busy';
  }

  /** A new challenge at the current effort (call it when `requires` said yes). */
  challenge(now: number): PowChallenge {
    return { v: 1, seed: this.service.newSeed(now), effort: Math.max(1, this.effort(now)), ttlS: POW_TTL_S };
  }

  /**
   * A watched cap refused a request that brought valid work: more paid demand than room, the real sign of pressure.
   * One level up if the last raise was at least POW_RAISE_EVERY_MS ago. Requests without work never raise the level.
   */
  paidRefused(now: number): void {
    this.update(now);
    if (now - this.lastRaise < POW_RAISE_EVERY_MS) return;
    const next = Math.max(this.loadLevel, this.shown) + 1;
    if (next > this.service.levels.maxLevel) return;
    this.loadLevel = next;
    this.lastRaise = now;
    this.lastBusy = now;
    this.announce();
  }
}

/**
 * The operator's levels from NIGHTMAIL_POW_MIN_LEVEL (default 0) and NIGHTMAIL_POW_MAX_LEVEL (default 4), the same
 * for the three services. The minimum is the manual "under attack" switch (and a way to try it); a maximum of 0
 * never asks for work. Throws on a value that is not a level, or a minimum above the maximum.
 */
export function loadPowLevels(env: Record<string, string | undefined> = process.env): PowLevels {
  const level = (name: string, fallback: number) => {
    const value = env[name];
    if (value === undefined || value === '') return fallback;
    if (!/^[0-9]$/.test(value) || Number(value) > MAX_POW_LEVEL) throw new Error(`${name} must be a level from 0 to ${MAX_POW_LEVEL}`);
    return Number(value);
  };
  const levels = { minLevel: level('NIGHTMAIL_POW_MIN_LEVEL', DEFAULT_POW_MIN_LEVEL), maxLevel: level('NIGHTMAIL_POW_MAX_LEVEL', DEFAULT_POW_MAX_LEVEL) };
  if (levels.minLevel > levels.maxLevel) throw new Error('NIGHTMAIL_POW_MIN_LEVEL is above NIGHTMAIL_POW_MAX_LEVEL');
  return levels;
}
