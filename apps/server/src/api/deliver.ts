// Anonymous delivery: `POST /v1/box/<addrKey>/deliver` stores an envelope already sealed by the sender's app
// to the box's X-Wing public key (version 2, core-ts mailbox-v2.ts; no other version is taken).
//
// The sender is neither authenticated nor recorded. Its IP is not read at all (through the onion service every
// sender is tor itself), and no request header other than Content-Type, Content-Length, Transfer-Encoding,
// NightMail-PoW (a proof of work, only asked under heavy use: pow.ts) and NightMail-Stamp (an anonymous send stamp:
// stamp/stamps.ts) is read. The server cannot open the envelope and does not try: it only checks what is public, that its length is a bucket of
// the table (62 bytes + 4 KiB..32 MiB, so the padding is already in it) and that it
// starts with version and suite 0x02 0x01 (checked as soon as those two bytes arrive: a wrong one gets its 400
// without waiting for the rest). It is then stored exactly like mail received by SMTP
// (`MailboxStore.deliver`: own row, random id, date rounded to the minute, size), so the two cannot be told
// apart afterwards.
//
// Checks go from the cheapest: headers (400 / 413; a malformed stamp header is 400 stamp_invalid), then either the
// send stamp or the proof of work. Without a stamp, `required` stamp mode answers 429 stamp_required at once, and
// otherwise the `deliver` gate may ask for work (428 with a challenge, sent at once without reading the body: the app
// asks `GET /v1/pow` before sending, so it rarely meets it). With one, the stamp is checked first, before any
// delivery cap (stamp/stamps.ts: shape, ctx, day, root, the proof and, last, the nullifier; 400 stamp_invalid,
// 400 stamp_stale for a root or a period no longer accepted, 409 stamp_used and 503 are sent after discarding the
// body, so the app can read them; a stamp made for another envelope is 400 stamp_invalid once the body is in, and
// spends nothing), and only a valid stamp
// replaces the proof of work: one that is not counts against a cap of its own and never against the delivery caps,
// and once those failures pile up a stamp is looked at only with the proof of work as well (see `stamped`). Then
// the global cap on delivery attempts from everyone, the box (404, or 503 while the address index is stale; past a
// global number of unknown boxes those get 429 at once, without reading their body), the global byte cap (checked,
// not yet counted), upload slots and uploads in flight to that box (429 busy, which gives back the attempt: a full
// server is not the sender's fault). Only then is the body read into a buffer of the declared length, under a deadline that grows
// with that length (a few seconds for a small envelope, so a client that declares one and sends nothing does not
// hold its slot for long). Bytes, per box and from everyone, are counted only once the whole body is in: a declared
// Content-Length that never arrives (or is refused) costs nothing, so it cannot use up the global byte cap.
// The box's own limits (deliveries and bytes per hour) and its quota are looked at only once the body is in, and a
// delivery they refuse gets the same answer as one stored, 200 delivered, and is dropped:
// answering 429 or 507, before the body or after it, told anyone who asked whether a box had received many megabytes
// this hour or was nearly full. The price is that a sender to a full box is not told; its owner sees the box full.
// A stamp's nullifier is recorded in the same transaction that stores the envelope: a delivery not stored for any
// reason (box limits once the body is in, a full mailbox, an upload cut) does not spend the stamp, and of two
// deliveries racing with the same stamp only one is stored (the other gets 409 stamp_used).
// Small envelopes, most mail, have many slots of their own; larger ones share a few, and the largest fewer still.
// Reaching a global cap, or finding every slot of a size taken, raises the operator's alarm (limits.ts). Which boxes
// exist is public anyway (the registry is on chain), so the unknown-box cap only bounds the work.
//
// Uploads in flight to one box are counted apart for small envelopes and for the rest: slow large uploads (up to two
// minutes each) aimed at one person cannot hold back their ordinary mail, and small ones are cut within seconds.
// Senders are anonymous, so nothing tells a known sender apart; the slot deadline is what frees a box.
//
// Answers to malformed or rate-limited requests are sent at once and close the connection without reading the
// body. 404 and 503 are sent after discarding the body, so a well-behaved client can read them; that
// discarding holds one of a few discard slots and has the same deadline as an upload of that length, so it cannot
// hold connections longer. The API server also caps its open connections (`maxConnections`).
import type { IncomingMessage } from 'node:http';
import {
  bucketOfEnvelope, ENVELOPE_LENGTH_OVER_BUCKET, ENVELOPE_V2_STAMP_KEY_OFFSET, ENVELOPE_V2_SUITE, ENVELOPE_V2_VERSION,
  envelopeLengthForV2, KEY_LENGTH, MAX_ENVELOPE_LENGTH,
} from '@nightmail/core-ts';
import { Alarm, GlobalCap, RateLimiter, type RateLimit, Slots } from '../limits.ts';
import type { Logger } from '../log.ts';
import { POW_OFF, POW_HEADER, type PowChallenge, type PowGate, type PowProof, powRequiredBody, PowService } from '../pow.ts';
import { type MailboxStore, QuotaExceeded } from '../mailbox/store.ts';
import type { AddressDirectory, DirectoryEntry } from '../registry/directory.ts';
import { secondsToNextDay, STAMP_HEADER, stampHeader, type StampService } from '../stamp/stamps.ts';
import { BUSY, json, NOT_FOUND, rateLimited, type Reply } from './reply.ts';

/** Delivery limits. The defaults are provisional. */
export type DeliverLimits = {
  /** Delivery attempts from everyone, counted before the body is read. */
  global: RateLimit;
  /** Stored envelope bytes from everyone, counted once the whole body is in (checked against the declared length first). */
  bytesGlobal: RateLimit;
  /** Stored deliveries per destination box. */
  perBox: RateLimit;
  /** Stored envelope bytes per destination box. */
  bytesPerBox: RateLimit;
  /**
   * Stored envelope bytes per destination box over a longer time (a day). A send stamp counts messages, not bytes:
   * without this, one bono's daily stamps could fill a box in a few hours.
   */
  bytesPerBoxDay: RateLimit;
  /** Deliveries to a box that does not exist, from everyone; past it they get 429 at once (other boxes are not affected). */
  unknownBoxes: RateLimit;
  /**
   * Send stamps checked that did not turn out valid (invalid, used, root not known yet), from everyone. Past half of
   * it a delivery with a stamp must bring the proof of work too; once full, stamps are not checked (see `stamped`).
   */
  stampFailures: RateLimit;
  /** Largest envelope accepted (413 above it). */
  maxEnvelopeBytes: number;
  /** Up to this envelope size, an upload holds a "small" slot instead of a general one. */
  smallEnvelopeBytes: number;
  /** Concurrent small uploads. */
  smallSlots: number;
  /** Above this envelope size, an upload also holds a "large" slot while it is received. */
  largeEnvelopeBytes: number;
  /** Concurrent uploads above the small size (large ones included). */
  slots: number;
  /** Concurrent large uploads (at most `slots`). */
  largeSlots: number;
  /** Concurrent uploads to one same box, counted apart for small envelopes and the rest. */
  inFlightPerBox: number;
  /** Concurrent body discards before a 404 or 503 (no memory held); with none free the reply goes at once. */
  discardSlots: number;
  /** Fixed part of the deadline to receive a body. */
  bodyGraceMs: number;
  /** Slowest upload accepted: the deadline adds the time to receive the declared length at this rate. */
  minUploadBytesPerSecond: number;
  /** Longest deadline to receive a body, whatever its length; past its deadline the connection is cut. */
  bodyTimeoutMs: number;
};

const HOUR_MS = 3_600_000;
const KIB = 1024;
const MIB = 1024 * KIB;

// Upload memory is bounded by smallSlots × smallEnvelopeBytes + (slots - largeSlots) × largeEnvelopeBytes +
// largeSlots × maxEnvelopeBytes: with the defaults 4 MiB + 6 MiB + 64 MiB, about 74 MiB.
export const DEFAULT_DELIVER_LIMITS: DeliverLimits = {
  // 20 times the old per-IP limit (60 an hour): a few dozen testers sending a mail every few minutes, each with its
  // copy to the sender's own address, stay well below it.
  global: { limit: 1200, windowMs: HOUR_MS },
  // Four times the old per-IP budget (256 MiB): the most the disk can grow through this route in a day is 24 GiB,
  // and filling it takes many boxes (each one takes at most 40 MiB an hour, below).
  bytesGlobal: { limit: 1024 * MIB, windowMs: HOUR_MS },
  perBox: { limit: 120, windowMs: HOUR_MS },
  // One largest envelope (a 25 MiB message) plus 8 MiB of other mail per hour: filling the 300 MiB quota of
  // an empty box takes at least 7.5 hours, whatever the number of senders (see the known risk in mailbox-api.ts).
  bytesPerBox: { limit: 40 * MIB, windowMs: HOUR_MS },
  // A third of the 300 MiB quota a day: filling an empty box takes three days whatever the number of senders or of
  // send stamps, and a day still has room for four of the largest messages. Kept in memory: a restart forgets it.
  bytesPerBoxDay: { limit: 100 * MIB, windowMs: 24 * HOUR_MS },
  // An app only delivers to addresses it found in the registry; a box that does not exist is a typo or a probe.
  unknownBoxes: { limit: 120, windowMs: 60_000 },
  // The app never sends a made-up stamp: an honest failure is a stamp used by another device with the same bono, or
  // a root a few seconds newer than the server's last read. Each failure costs at most one proof check (~5 ms).
  stampFailures: { limit: 600, windowMs: HOUR_MS },
  // A 25 MiB message (the SMTP limit) lands in the 32 MiB bucket, the largest one.
  maxEnvelopeBytes: MAX_ENVELOPE_LENGTH,
  // Most mail is text: up to the 64 KiB bucket, many short uploads at once, so a few clients holding the
  // general slots do not stop ordinary mail.
  smallEnvelopeBytes: ENVELOPE_LENGTH_OVER_BUCKET + 64 * KIB,
  smallSlots: 64,
  largeEnvelopeBytes: MIB,
  slots: 8,
  largeSlots: 2,
  // Mail to one person rarely goes out twice at the same instant; 2 leaves room for a retry still open.
  inFlightPerBox: 2,
  discardSlots: 16,
  // A 4 KiB envelope gets about 5 s, 1 MiB about 21 s, 4 MiB about 69 s, and from the 8 MiB bucket on 120 s.
  bodyGraceMs: 5000,
  minUploadBytesPerSecond: 64 * KIB,
  bodyTimeoutMs: 120_000,
};

const isPositiveInteger = (n: number) => Number.isSafeInteger(n) && n > 0;

/** The limits with the defaults filled in, checked for consistency (throws RangeError). */
export function deliverLimitsOf(overrides: Partial<DeliverLimits> = {}): DeliverLimits {
  const limits = { ...DEFAULT_DELIVER_LIMITS, ...overrides };
  const { maxEnvelopeBytes, bytesGlobal, bytesPerBox, bytesPerBoxDay, smallEnvelopeBytes, largeEnvelopeBytes, slots, largeSlots } = limits;
  if (!Number.isSafeInteger(maxEnvelopeBytes) || maxEnvelopeBytes < envelopeLengthForV2(0) || maxEnvelopeBytes > MAX_ENVELOPE_LENGTH) {
    throw new RangeError('maxEnvelopeBytes: outside the envelope sizes');
  }
  if (bytesGlobal.limit < maxEnvelopeBytes || bytesPerBox.limit < maxEnvelopeBytes || bytesPerBoxDay.limit < maxEnvelopeBytes) {
    throw new RangeError('byte limits: smaller than the largest envelope');
  }
  const positive = [
    smallEnvelopeBytes, limits.smallSlots, largeEnvelopeBytes, slots, largeSlots, limits.inFlightPerBox, limits.discardSlots,
    limits.bodyGraceMs, limits.minUploadBytesPerSecond, limits.bodyTimeoutMs,
  ];
  if (!positive.every(isPositiveInteger)) throw new RangeError('deliver limits: expected positive integers');
  if (smallEnvelopeBytes > largeEnvelopeBytes) throw new RangeError('smallEnvelopeBytes: above largeEnvelopeBytes');
  if (largeSlots > slots) throw new RangeError('largeSlots: more than slots (each large upload also holds a slot)');
  return limits;
}

/** Deadline for a body of `length` bytes: the grace plus its time at the slowest accepted rate, capped. */
export function bodyDeadlineMs(limits: Pick<DeliverLimits, 'bodyGraceMs' | 'minUploadBytesPerSecond' | 'bodyTimeoutMs'>, length: number): number {
  return Math.min(limits.bodyTimeoutMs, limits.bodyGraceMs + Math.ceil((length * 1000) / limits.minUploadBytesPerSecond));
}

export type DeliverDeps = {
  directory: Pick<AddressDirectory, 'box'>;
  store: Pick<MailboxStore, 'deliver'>;
  log: Logger;
  limits?: Partial<DeliverLimits>;
  /** Current time in milliseconds. */
  now: () => number;
  /** Whether the address index is up to date (`RegistrySync.healthy`; always true by default). */
  directoryHealthy?: () => boolean;
  /** The mail service's proof of work (default: off; the server's start passes the operator's). */
  pow?: PowService;
  /** Send stamps (default: none, as mode `off`). */
  stamps?: StampService;
};

// Fixed bodies, no details.
const DELIVERED = json(200, { status: 'delivered' });
const BAD_REQUEST = json(400, { error: 'bad_request' });
const TOO_LARGE = json(413, { error: 'too_large' });
const UNAVAILABLE = json(503, { error: 'unavailable' }, { 'Retry-After': '30' });
const STAMP_INVALID = json(400, { error: 'stamp_invalid' });
/** A stamp of a checkpoint root or a period no longer accepted: the app reads the registry again and makes new ones. */
const STAMP_STALE = json(400, { error: 'stamp_stale' });
const STAMP_USED = json(409, { error: 'stamp_used' });
/** A stamp whose root is not known yet, in `required` mode: come back once the roots can be read again. */
const rootUnknown = (retryAfterS: number) => json(503, { error: 'root_unknown' }, { 'Retry-After': String(retryAfterS) });
/** Without a stamp in `required` mode: a new UTC day brings a new quota. */
const stampRequired = (now: number) => json(429, { error: 'stamp_required' }, { 'Retry-After': String(secondsToNextDay(now)) });

/** A valid stamp's nullifier, recorded with the envelope, and the ephemeral key of the one envelope it is for. */
type StampClaim = { day: number; nul: string; eph: string };
/** Where an envelope carries its ephemeral X25519 public key: after the ML-KEM ciphertext (core-ts mailbox-v2.ts). */
const ENVELOPE_EPH_START = ENVELOPE_V2_STAMP_KEY_OFFSET;
const ENVELOPE_EPH_END = ENVELOPE_EPH_START + KEY_LENGTH;
/** Thrown inside the storing transaction when the stamp was used meanwhile: rolls the envelope back. */
class StampUsed extends Error {}

const CONTENT_TYPE = 'application/octet-stream';
const CONTENT_LENGTH = /^[1-9][0-9]{0,9}$/;

/** Declared body length if the framing is the only one accepted (Content-Length, no Transfer-Encoding). */
function declaredLength(req: IncomingMessage): number | undefined {
  const { 'content-type': type, 'content-length': length, 'transfer-encoding': encoding } = req.headers;
  if (encoding !== undefined || type?.toLowerCase() !== CONTENT_TYPE) return undefined;
  return length !== undefined && CONTENT_LENGTH.test(length) ? Number(length) : undefined;
}

export function isEnvelopeLength(length: number): boolean {
  try {
    bucketOfEnvelope(length);
    return true;
  } catch {
    return false;
  }
}

/**
 * How reading a body ends: whole (`end`), refused early so it can be answered while the rest is dropped unread
 * (`answer`), or with the connection cut (`cut`). After each chunk the reader says `more`, `answer` or `cut`.
 */
export type BodyEnd = 'end' | 'answer' | 'cut';

/** Waits for a body until `timeoutMs`; on time-out (or `cut`) the connection is cut. */
export function untilDone(req: IncomingMessage, timeoutMs: number, onData: (chunk: Buffer) => 'more' | Exclude<BodyEnd, 'end'>): Promise<BodyEnd> {
  return new Promise((resolve) => {
    let settled = false;
    const finish = (how: BodyEnd) => {
      if (settled) return;
      settled = true;
      clearTimeout(deadline);
      if (how === 'cut') req.socket.destroy();
      resolve(how);
    };
    const deadline = setTimeout(() => finish('cut'), timeoutMs);
    deadline.unref();
    req.on('data', (chunk: Buffer) => {
      if (settled) return; // already answered: the rest is dropped
      const next = onData(chunk);
      if (next !== 'more') finish(next);
    });
    req.once('end', () => finish('end'));
    req.once('close', () => finish('cut')); // only effective if it closes before 'end'
    req.once('error', () => finish('cut'));
  });
}

/**
 * The whole body (exactly `length` bytes); `bad-header` as soon as its first two bytes are not version and suite
 * 0x02 0x01 (the rest is not waited for); null if it did not arrive in time or whole.
 */
async function readBody(req: IncomingMessage, length: number, timeoutMs: number): Promise<Buffer | 'bad-header' | null> {
  const body = Buffer.alloc(length);
  let received = 0;
  const how = await untilDone(req, timeoutMs, (chunk) => {
    if (received + chunk.length > length) return 'cut';
    chunk.copy(body, received);
    const headerSeen = received >= 2;
    received += chunk.length;
    if (!headerSeen && received >= 2 && (body[0] !== ENVELOPE_V2_VERSION || body[1] !== ENVELOPE_V2_SUITE)) return 'answer';
    return 'more';
  });
  if (how === 'answer') return 'bad-header';
  return how === 'end' && received === length ? body : null;
}

export class Deliveries {
  private readonly deps: DeliverDeps;
  private readonly limits: DeliverLimits;
  private readonly directoryHealthy: () => boolean;
  private readonly global: GlobalCap;
  private readonly bytesGlobal: GlobalCap;
  private readonly perBox: RateLimiter;
  private readonly bytesPerBox: RateLimiter;
  private readonly bytesPerBoxDay: RateLimiter;
  private readonly unknownBoxes: GlobalCap;
  private readonly stampFailures: GlobalCap;
  private readonly smallSlots: Slots;
  private readonly slots: Slots;
  private readonly largeSlots: Slots;
  private readonly discardSlots: Slots;
  private readonly slotsFull: Alarm;
  /** Uploads and body discards in progress per destination box (hex addrKey; memory only, dropped at 0). */
  private readonly inFlight = new Map<string, number>();
  /** Same answer for every delivery rate limit, so it does not tell which one was hit. */
  private readonly rateLimited: Reply;
  private readonly pow: PowService;
  private readonly gate: PowGate;
  /** The proof of work asked of deliveries with a stamp: only when failed stamp checks pile up. */
  private readonly stampGate: PowGate;

  constructor(deps: DeliverDeps) {
    this.deps = deps;
    this.limits = deliverLimitsOf(deps.limits);
    this.directoryHealthy = deps.directoryHealthy ?? (() => true);
    const { global, bytesGlobal, perBox, bytesPerBox, bytesPerBoxDay, unknownBoxes, stampFailures } = this.limits;
    this.global = new GlobalCap('deliver-attempts', global, deps.log);
    this.bytesGlobal = new GlobalCap('deliver-bytes', bytesGlobal, deps.log);
    this.perBox = new RateLimiter(perBox);
    this.bytesPerBox = new RateLimiter(bytesPerBox);
    this.bytesPerBoxDay = new RateLimiter(bytesPerBoxDay);
    this.unknownBoxes = new GlobalCap('deliver-unknown-boxes', unknownBoxes, deps.log);
    this.stampFailures = new GlobalCap('deliver-stamp-failures', stampFailures, deps.log);
    this.smallSlots = new Slots(this.limits.smallSlots);
    this.slots = new Slots(this.limits.slots);
    this.largeSlots = new Slots(this.limits.largeSlots);
    this.discardSlots = new Slots(this.limits.discardSlots);
    const { smallSlots, slots, largeSlots } = this.limits;
    this.slotsFull = new Alarm(deps.log, 'deliver-slots', `${smallSlots} small, ${slots} general, ${largeSlots} large uploads at once`);
    // The day-long limit is left out: its answer asks to come back as the others do (and answers the same again
    // if the day's bytes are still used up), so the wait does not tell it apart nor hold a sender for a day.
    const longest = Math.max(...[global, bytesGlobal, perBox, bytesPerBox, unknownBoxes, stampFailures].map((limit) => limit.windowMs));
    this.rateLimited = rateLimited({ limit: 1, windowMs: longest });
    this.pow = deps.pow ?? new PowService('mail', POW_OFF, deps.log);
    this.gate = this.pow.gate('deliver', [this.global, this.bytesGlobal, this.unknownBoxes]);
    // A valid stamp is exempt from the proof of work, also under the operator's manual minimum: only the load counts.
    this.stampGate = this.pow.gate('deliver-stamp', [this.stampFailures], { loadOnly: true });
  }

  /** The challenge a delivery needs now, or null if none (`GET /v1/pow`). A fresh seed each time. */
  powChallenge(now: number): PowChallenge | null {
    return this.gate.effort(now) > 0 ? this.gate.challenge(now) : null;
  }

  /** A watched cap refused a request that brought its work: the gate may go up. */
  private paidRefused(proof: PowProof | null, time: number): void {
    if (proof?.spent) this.gate.paidRefused(time);
  }

  /**
   * The reason only reaches the debug log, which is off unless NIGHTMAIL_DEBUG=1 and must stay off in
   * production: its timestamps would give the exact second of the stored dates which are kept to the minute (see the line for a stored
   * envelope). It never carries the box or a header.
   */
  private rejected(reason: string, reply: Reply): Reply {
    this.deps.log.debug(`api: delivery rejected (${reason})`);
    return reply;
  }

  /**
   * A refusal a well-behaved client should be able to read (404, 503): sent once the body has been read and
   * discarded, holding a discard slot (and, for an existing `box`, one of its uploads in flight) under the deadline of
   * an upload of that length (null if it never arrived whole). Nothing is kept in memory. With no discard slot (or
   * upload of that box) free, the reply is sent at once and the connection closed without reading the body, like a
   * 400. That says nothing new (same status, same body); only a client still sending its body may miss the answer.
   */
  private afterBody(req: IncomingMessage, box: string | undefined, length: number, reason: string, reply: Reply): Reply | Promise<Reply | null> {
    this.rejected(reason, reply);
    const release = this.acquire(box === undefined ? undefined : `${box}:discard`, [this.discardSlots]);
    if (typeof release !== 'function') return reply;
    return untilDone(req, bodyDeadlineMs(this.limits, length), () => 'more').then((how) => (how === 'end' ? reply : null)).finally(release);
  }

  /** The slots an upload of that length holds while it is received. */
  private poolsFor(length: number): Slots[] {
    if (length <= this.limits.smallEnvelopeBytes) return [this.smallSlots];
    return length > this.limits.largeEnvelopeBytes ? [this.slots, this.largeSlots] : [this.slots];
  }

  /** The in-flight key of an upload of that length to a box: small envelopes and the rest are counted apart. */
  private uploadKey(addrKeyHex: string, length: number): string {
    return `${addrKeyHex}:${length <= this.limits.smallEnvelopeBytes ? 'small' : 'large'}`;
  }

  /**
   * Takes one of the uploads in flight under `box` (when given: a key of a box that exists) and a slot of each pool;
   * returns their release, or which was full: `box` (that box already has its uploads) or `pool` (no slot left).
   */
  private acquire(box: string | undefined, pools: Slots[]): (() => void) | 'box' | 'pool' {
    const inFlight = box === undefined ? 0 : (this.inFlight.get(box) ?? 0);
    if (inFlight >= this.limits.inFlightPerBox) return 'box';
    const taken: Slots[] = [];
    for (const pool of pools) {
      if (!pool.tryAcquire()) {
        for (const held of taken) held.release();
        return 'pool';
      }
      taken.push(pool);
    }
    if (box !== undefined) this.inFlight.set(box, inFlight + 1);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      for (const held of taken) held.release();
      if (box === undefined) return;
      const left = (this.inFlight.get(box) ?? 1) - 1;
      if (left === 0) this.inFlight.delete(box);
      else this.inFlight.set(box, left);
    };
  }

  /**
   * Handles `POST /v1/box/<addrKeyHex>/deliver`: a reply now (body not read), or a promise of one; the promise
   * gives null when the body never arrived whole (the connection is already cut, nothing to answer).
   */
  deliver(req: IncomingMessage, addrKeyHex: string, time: number): Reply | Promise<Reply | null> {
    const length = declaredLength(req);
    if (length === undefined) return this.rejected('bad-request', BAD_REQUEST);
    if (length > this.limits.maxEnvelopeBytes) return this.rejected('too-large', TOO_LARGE);
    if (!isEnvelopeLength(length)) return this.rejected('bad-length', BAD_REQUEST);

    // A valid stamp replaces the proof of work. With stamps off the header is ignored; with the verifier not running
    // it is ignored too in `optional` mode (the proof of work applies, as without stamps), and answered 503 in `required`.
    const stamps = this.deps.stamps;
    let stamp: string | undefined;
    if (stamps && stamps.mode !== 'off' && req.headers[STAMP_HEADER] !== undefined) {
      stamp = stampHeader(req.headers[STAMP_HEADER]);
      if (stamp === undefined) return this.rejected('stamp-malformed', STAMP_INVALID);
      if (!stamps.usable()) {
        if (stamps.mode === 'required') return this.rejected('stamp-unavailable', UNAVAILABLE);
        stamp = undefined;
      }
    }
    if (stamp === undefined && stamps?.mode === 'required') return this.rejected('stamp-required', stampRequired(time));
    if (stamp !== undefined && stamps) return this.stamped(req, addrKeyHex, length, stamp, stamps, time);

    // Before any cap: a 428 costs no quota. The proof is spent here and given back below where the attempt is.
    const proof = this.pow.check(req.headers[POW_HEADER], time);
    const admission = this.gate.admit(proof, time);
    if (admission === 'required') return this.rejected('pow', json(428, powRequiredBody(this.gate.challenge(time))));
    if (admission === 'busy') return this.rejected('pow-busy', BUSY);
    return this.admitted(req, addrKeyHex, length, proof, undefined, time);
  }

  /**
   * A delivery with a stamp. The stamp is checked before any delivery cap and replaces nothing until it is known to
   * be valid: one that is not never counts against the delivery caps, so a made-up stamp cannot use them up while
   * skipping the proof of work. Checks that do not end valid have a cap of their own (`stampFailures`, counted before
   * the check and given back when it is valid or the server could not check it), watched by a gate of their own: past
   * half of it, a delivery with a stamp must also bring the proof of work before its stamp is looked at, so a stamp
   * that fails is never cheaper than sending none. Once full, `optional` answers stamp_invalid (the app sends again
   * without a stamp, through the proof of work) and `required` 429.
   */
  private stamped(
    req: IncomingMessage, addrKeyHex: string, length: number, stamp: string, stamps: StampService, time: number,
  ): Reply | Promise<Reply | null> {
    const proof = this.pow.check(req.headers[POW_HEADER], time);
    const admission = this.stampGate.admit(proof, time);
    if (admission === 'required') return this.rejected('stamp-pow', json(428, powRequiredBody(this.stampGate.challenge(time))));
    if (admission === 'busy') return this.rejected('pow-busy', BUSY);
    if (!this.stampFailures.hit(time)) {
      if (proof?.spent) this.stampGate.paidRefused(time);
      return stamps.mode === 'optional'
        ? this.afterBody(req, undefined, length, 'stamp-limit', STAMP_INVALID)
        : this.rejected('stamp-limit', this.rateLimited);
    }
    // Not the sender's fault: neither the failure counted nor its proof of work stay spent.
    const notChecked = () => {
      this.stampFailures.refund(time);
      this.pow.refund(proof);
    };
    return stamps.check(stamp, time).then((result) => {
      switch (result.kind) {
        case 'valid':
          this.stampFailures.refund(time);
          // The proof of work, if one was asked, paid for the check: the delivery goes on as one without it.
          return this.admitted(req, addrKeyHex, length, null, { day: result.day, nul: result.nul, eph: result.eph }, time);
        case 'used':
          return this.afterBody(req, undefined, length, 'stamp-used', STAMP_USED);
        case 'invalid':
          return this.afterBody(req, undefined, length, `stamp-invalid ${result.reason}`, STAMP_INVALID);
        case 'stale':
          return this.afterBody(req, undefined, length, 'stamp-stale', STAMP_STALE);
        case 'later':
          // Its root may be newer than the last read of the roots. In `optional` the stamp is not taken (the app sends
          // again without one, as with any stamp the server cannot take now); in `required` the sender is asked to
          // come back once the roots can be read again (a stamp is spent only by mail stored, so it is still good).
          if (stamps.mode === 'optional') return this.afterBody(req, undefined, length, 'stamp-root-later', STAMP_INVALID);
          return this.afterBody(req, undefined, length, 'stamp-root-later', rootUnknown(result.retryAfterS));
        case 'busy':
          notChecked();
          return this.rejected('stamp-busy', BUSY);
        case 'unavailable':
          notChecked();
          // In `optional` a stamp that cannot be checked now is not taken: the app sends again without one (proof of
          // work), as with a server without stamps, instead of failing the delivery and spending the stamp.
          if (stamps.mode === 'optional') return this.afterBody(req, undefined, length, 'stamp-unavailable', STAMP_INVALID);
          return this.afterBody(req, undefined, length, 'stamp-unavailable', UNAVAILABLE);
      }
    });
  }

  /**
   * A delivery admitted by its proof of work (`proof`, null if none was asked) or by a valid `stamp`: the global cap
   * on attempts, the box and the global byte cap, then the upload. The box's own limits and quota come after the body.
   */
  private admitted(
    req: IncomingMessage, addrKeyHex: string, length: number, proof: PowProof | null, stamp: StampClaim | undefined, time: number,
  ): Reply | Promise<Reply | null> {
    if (!this.global.hit(time)) {
      this.paidRefused(proof, time);
      return this.rejected('global-limit', this.rateLimited);
    }
    const box = this.deps.directory.box(addrKeyHex);
    if (!box) {
      if (!this.unknownBoxes.hit(time)) {
        this.paidRefused(proof, time);
        return this.rejected('unknown-limit', this.rateLimited);
      }
      return this.directoryHealthy()
        ? this.afterBody(req, undefined, length, 'unknown-box', NOT_FOUND)
        : this.afterBody(req, undefined, length, 'stale-directory', UNAVAILABLE);
    }
    if (!this.bytesGlobal.allows(time, length)) {
      this.global.refund(time); // refused for bytes, not for the attempt
      this.paidRefused(proof, time);
      this.pow.refund(proof);
      return this.rejected('global-limit', this.rateLimited);
    }
    return this.upload(req, box, addrKeyHex, length, proof, stamp, time);
  }

  /** Takes the upload slots and receives the body (or answers busy). */
  private upload(
    req: IncomingMessage, box: DirectoryEntry, addrKeyHex: string, length: number, proof: PowProof | null, stamp: StampClaim | undefined, time: number,
  ): Reply | Promise<Reply | null> {
    const release = this.acquire(this.uploadKey(addrKeyHex, length), this.poolsFor(length));
    if (typeof release !== 'function') {
      // No slot of that size left for anyone: the operator is told (one sender may be holding them all).
      if (release === 'pool') this.slotsFull.raise(time, time + 60_000);
      // Not the sender's fault: the attempt just counted, and its proof of work, are given back (a stamp is not spent).
      this.global.refund(time);
      this.pow.refund(proof);
      return this.rejected('busy', BUSY);
    }
    return this.receive(req, box, addrKeyHex, length, proof, stamp).finally(release);
  }

  private boxAllows(addrKeyHex: string, time: number, length: number): boolean {
    return this.perBox.allows(addrKeyHex, time) && this.bytesPerBox.allows(addrKeyHex, time, length) && this.bytesPerBoxDay.allows(addrKeyHex, time, length);
  }

  private async receive(
    req: IncomingMessage, box: DirectoryEntry, addrKeyHex: string, length: number, proof: PowProof | null, stamp: StampClaim | undefined,
  ): Promise<Reply | null> {
    const envelope = await readBody(req, length, bodyDeadlineMs(this.limits, length));
    if (envelope === 'bad-header') return this.rejected('bad-envelope', BAD_REQUEST);
    if (!envelope) {
      this.deps.log.debug('api: delivery rejected (incomplete-body)');
      return null;
    }
    const time = this.deps.now();
    // The stamp is for one envelope: the one whose ephemeral key the proof carries. Another one is not
    // stored and spends nothing; it counts as a failed stamp, so that sending bodies with a stamp that is never
    // spent is not cheaper than sending without one.
    if (stamp && !envelope.subarray(ENVELOPE_EPH_START, ENVELOPE_EPH_END).equals(Buffer.from(stamp.eph, 'hex'))) {
      this.stampFailures.hit(time);
      return this.rejected('stamp-invalid envelope', STAMP_INVALID);
    }
    // The box's limits only now, and a refusal is answered like a delivery (see the top of the file): nothing counted.
    if (!this.boxAllows(addrKeyHex, time, length)) return this.rejected('box-limit, dropped', DELIVERED);
    if (!this.bytesGlobal.hit(time, length)) {
      this.paidRefused(proof, time);
      this.pow.refund(proof);
      return this.rejected('global-limit', this.rateLimited);
    }
    this.perBox.hit(addrKeyHex, time);
    this.bytesPerBox.hit(addrKeyHex, time, length);
    this.bytesPerBoxDay.hit(addrKeyHex, time, length);
    // The stamp's nullifier goes in the envelope's transaction: stored together or not at all.
    const stamps = this.deps.stamps;
    const claim = stamp && stamps ? () => {
      if (!stamps.claim(stamp)) throw new StampUsed();
    } : undefined;
    try {
      this.deps.store.deliver([{ addrKey: box.addrKey, envelope }], Math.floor(time / 1000), claim);
    } catch (error) {
      if (error instanceof QuotaExceeded) {
        // Answered like a delivery too; nothing stored, so neither the bytes nor the box's counts stay.
        this.bytesGlobal.refund(time, length);
        this.perBox.refund(addrKeyHex, time);
        this.bytesPerBox.refund(addrKeyHex, time, length);
        return this.rejected('quota, dropped', DELIVERED);
      }
      if (error instanceof StampUsed) {
        this.bytesGlobal.refund(time, length);
        return this.rejected('stamp-used', STAMP_USED);
      }
      throw error;
    }
    // Debug only (off in production): the log timestamp would give the exact second of `received_at`, which is kept to the minute.
    this.deps.log.debug('api: envelope delivered');
    return DELIVERED;
  }
}
