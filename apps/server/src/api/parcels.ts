// Parcels API (only with NIGHTMAIL_BOXES and NIGHTMAIL_PARCELS, both on by default: without them
// these paths are a 404 like any unknown one, and the long mail of the conversations waits in the apps). Unsigned and
// anonymous, like the private boxes: the name of one piece is all a request tells (boxes/parcels.ts).
//
//   GET  /v1/parcels/pow            the proof of work a piece needs now: `{"pow":null}` or `{"pow":{v,seed,effort,ttlS}}`.
//                                   The app asks it before each piece, so that it never sends two megabytes to be told
//                                   428.
//   POST /v1/parcels/<name>         writes the piece: body `application/octet-stream`, one of PIECE_SIZES bytes, with
//                                   the proof of work (428 without it, from the headers alone). 200 `{"status":"stored"}`; 400
//                                   bad_request (another length); 409 piece_exists (written before, whatever became
//                                   of it: nothing is spent, and to the app that wrote it, it is there); 429
//                                   rate_limited | busy; 507 parcels_full.
//   GET  /v1/parcels/<name>         200 the piece, as stored; 404 not_found (never written, or expired); 410 erased,
//                                   with the erase secret (32 bytes) as its body; 429 busy, a piece over 256 KiB with no room to send one
//                                   (`largeReadBytesAtOnce`: each is held in memory until the client has it).
//   POST /v1/parcels/<name>/erase   body: the erase secret (32 bytes) the name was made from. 200 `{"status":"gone"}`,
//                                   also for one erased before; 404 not there; 403 not this piece's secret.
//   The reads and the erasures have a cap from everyone each; past it, 428 and the same request with the proof of
//   work (admission.ts `FreeFirstAdmission`), and 429 past its paid part. The reads pay as well while more than half
//   of `largeReadBytesAtOnce` is taken: some connections that ask for a piece and never read it take all
//   there is to send with, and nobody gets a long mail. That half is more than was ever sent at once before, so usual
//   reads do not meet it. Each connection ends in reply.ts `sendDeadlineMs` at the latest.
//
// **Admission.** A piece brings no send stamp: its mail spends one, on the box of its ticket, and a stamp here would
// tie the piece to that box. What keeps the store from being anybody's free disk:
//   - the proof of work, always asked (level 1 at least, within the operator's maximum) and more as the store fills:
//     level 2 past a half, 3 past three quarters, 4 past nine tenths; and as any gate, more when the cap is pressed;
//   - a cap from everyone on the bytes written per hour, and one on the bodies being received at once (each is held
//     in memory until it is whole; a place is only given to a request whose proof of work is good, and spends it);
//   - the store's own bound (`maxBytes`), and the time every piece ends at.
// None of them is per sender: the server knows none. Whoever pays the work may fill what the caps leave, as with the
// boxes; a piece costs the same work whatever its size, so the bytes are what the caps count.
//
// Nothing per request is logged, and never a name. Expired pieces are deleted every `pruneEveryMs` (on requests and
// from a timer, `startPruning`: each is a tick of the store's clock, boxes/clock.ts), one per turn of the event loop so that nobody waits for a day's worth of them.
import type { IncomingMessage } from 'node:http';
import { MAX_PIECE_BYTES, type ParcelStore, PIECE_SECRET_BYTES, PIECE_SIZES } from '../boxes/parcels.ts';
import { GlobalCap, type RateLimit, Slots } from '../limits.ts';
import type { Logger } from '../log.ts';
import type { PowService } from '../pow.ts';
import { FreeFirstAdmission, HALF_SENDING_LEVEL, levelForFill, type OpenLimit, PowAdmission, WRITE_BASE_LEVEL } from './admission.ts';
import { exactBody } from './boxes.ts';
import { BUSY, json, NOT_FOUND, rateLimited, type Reply } from './reply.ts';

/** What the cap on writes counts: 32 KiB, the smallest piece. */
const UNIT_BYTES = 32_768;

export type ParcelLimits = {
  /** Written by everyone, in units of 32 KiB, counted once admitted. */
  writes: RateLimit;
  /** Pieces read by everyone; past it, with the proof of work (admission.ts `FreeFirstAdmission`). */
  reads: OpenLimit;
  /** Erasures from everyone; past it, with the proof of work. */
  erases: OpenLimit;
  /** Bodies of pieces being received at once: each takes its length in memory until it is whole. */
  uploadsAtOnce: number;
  /** Bytes of pieces over `largeReadBytes` being sent at once: each is held in memory until the client has it. */
  largeReadBytesAtOnce: number;
  largeReadBytes: number;
  /** Deadline to receive a body: 2 MiB over Tor. Below the HTTP server's own for a whole request. */
  bodyTimeoutMs: number;
  pruneEveryMs: number;
};

const HOUR_MS = 3_600_000;

export const DEFAULT_PARCEL_LIMITS: ParcelLimits = {
  // 2 GiB an hour: some eighty mails of 25 MiB.
  writes: { limit: 65_536, windowMs: HOUR_MS },
  reads: { limit: 6000, windowMs: 60_000, paid: 600 },
  erases: { limit: 6000, windowMs: 60_000, paid: 600 },
  // 32 MiB in memory at most.
  uploadsAtOnce: 16,
  // 128 MiB in memory at most for those (64 of the largest; work past 32); the smaller ones are bounded by the server's
  // connections (512 × 256 KiB).
  largeReadBytesAtOnce: 128 * 1_048_576,
  largeReadBytes: 262_144,
  bodyTimeoutMs: 120_000,
  pruneEveryMs: 10 * 60_000,
};

export type ParcelRoute = { kind: 'pow' } | { kind: 'piece'; name: string } | { kind: 'erase'; name: string };

const PIECE_PATH = /^\/v1\/parcels\/([0-9a-f]{64})(\/erase)?$/;
const POW_PATH = '/v1/parcels/pow';

export function parseParcelRoute(url: string | undefined): ParcelRoute | undefined {
  if (url === POW_PATH) return { kind: 'pow' };
  const match = url === undefined ? null : PIECE_PATH.exec(url);
  if (!match) return undefined;
  return { kind: match[2] ? 'erase' : 'piece', name: match[1]! };
}

/** `readPow`: the proof of work of the reads and erasures past their caps (default: `pow`). */
export type ParcelDeps = { store: ParcelStore; log: Logger; now: () => number; pow: PowService; readPow?: PowService; limits?: Partial<ParcelLimits> };

const STORED = json(200, { status: 'stored' });
const GONE_NOW = json(200, { status: 'gone' });
const GONE = json(410, { error: 'gone' });
const BAD_REQUEST = json(400, { error: 'bad_request' });
const FORBIDDEN = json(403, { error: 'forbidden' });
const EXISTS = json(409, { error: 'piece_exists' });
const FULL = json(507, { error: 'parcels_full' });
const methodNotAllowed = (allow: string) => json(405, { error: 'method_not_allowed' }, { Allow: allow });
const CONTENT_TYPE = 'application/octet-stream';

export class Parcels {
  private readonly deps: ParcelDeps;
  private readonly limits: ParcelLimits;
  private readonly writes: GlobalCap;
  private readonly reads: FreeFirstAdmission;
  private readonly erases: FreeFirstAdmission;
  private readonly admission: PowAdmission;
  private readonly sending: Slots;
  private uploading = 0;
  private prunedAt = Number.NEGATIVE_INFINITY;
  private pruning = false;

  constructor(deps: ParcelDeps) {
    this.deps = deps;
    this.limits = { ...DEFAULT_PARCEL_LIMITS, ...deps.limits };
    this.writes = new GlobalCap('parcel-writes', this.limits.writes, deps.log);
    const readPow = deps.readPow ?? deps.pow;
    this.sending = new Slots(this.limits.largeReadBytesAtOnce);
    this.reads = new FreeFirstAdmission(readPow, 'parcel-reads', this.limits.reads, deps.log, 1, () => (this.sending.fill >= 0.5 ? HALF_SENDING_LEVEL : 0));
    this.erases = new FreeFirstAdmission(readPow, 'parcel-erases', this.limits.erases, deps.log);
    this.admission = new PowAdmission(deps.pow, 'parcel-write', [this.writes], { base: WRITE_BASE_LEVEL, floor: () => levelForFill(deps.store.fill()) });
  }

  /** Prunes every `pruneEveryMs` whatever the requests, the first time now. Returns the stop function. */
  startPruning(): () => void {
    this.prune(this.deps.now());
    const timer = setInterval(() => this.prune(this.deps.now()), this.limits.pruneEveryMs);
    timer.unref();
    return () => clearInterval(timer);
  }

  /** Deletes the expired pieces one per turn of the event loop. */
  private prune(time: number): void {
    // A clock set back is seen at once: the last time is ahead of it.
    if (this.pruning || (time >= this.prunedAt && time - this.prunedAt < this.limits.pruneEveryMs)) return;
    this.prunedAt = time;
    this.pruning = true;
    const seconds = Math.floor(time / 1000);
    let removed = 0;
    const turn = () => {
      try {
        if (this.deps.store.prune(seconds, 1) === 1) {
          removed += 1;
          return void setImmediate(turn);
        }
      } catch {
        // The store closed meanwhile: the next start goes on.
      }
      this.pruning = false;
      if (removed > 0) this.deps.log.debug(`parcels: ${removed} expired pieces deleted`);
    };
    setImmediate(turn);
  }

  /** A reply now, or a promise of one (null: the body never arrived whole and the connection is cut). */
  handle(req: IncomingMessage, route: ParcelRoute, time: number): Reply | Promise<Reply | null> {
    this.prune(time);
    if (route.kind === 'pow') {
      if (req.method !== 'GET') return methodNotAllowed('GET');
      return json(200, { pow: this.admission.challenge(time) });
    }
    const name = Buffer.from(route.name, 'hex');
    if (route.kind === 'piece' && req.method === 'GET') return this.read(req, name, time);
    if (req.method !== 'POST') return methodNotAllowed(route.kind === 'piece' ? 'GET, POST' : 'POST');
    return route.kind === 'piece' ? this.write(req, name) : this.erase(req, name, time);
  }

  private read(req: IncomingMessage, name: Buffer, time: number): Reply {
    const refused = this.reads.check(req.headers, time);
    if (refused) return refused;
    const read = this.deps.store.read(name);
    if (read.kind === 'absent') return NOT_FOUND;
    // Gone, with the secret that erased it: the reader checks it.
    if (read.kind === 'gone') return read.secret ? { status: 410, type: CONTENT_TYPE, body: Buffer.from(read.secret) } : GONE;
    const { length } = read.piece;
    if (length <= this.limits.largeReadBytes) return { status: 200, type: CONTENT_TYPE, body: read.piece };
    if (!this.sending.tryAcquire(length)) return BUSY;
    return { status: 200, type: CONTENT_TYPE, body: read.piece, release: () => this.sending.release(length) };
  }

  /**
   * Before a byte of the body is read: the length, what costs nothing to refuse (written before, no room), and the
   * proof of work, spent then, so that a place to receive a body costs its work and one proof holds one place. Only
   * then a place, if one is free; then the body, whole (an answer sent while the app still writes is lost with the
   * connection); then the same cheap checks again (the store may have changed meanwhile), the cap, and the store. A
   * piece refused through no fault of the sender gives its proof back; one whose body never arrives whole does not.
   */
  private async write(req: IncomingMessage, name: Buffer): Promise<Reply | null> {
    const length = Number(req.headers['content-length']);
    if (!PIECE_SIZES.includes(length) || length > MAX_PIECE_BYTES) return BAD_REQUEST;
    const { store } = this.deps;
    if (store.has(name)) return EXISTS;
    if (!store.hasRoomFor(length)) return FULL;
    const admitted = this.admission.admit({ headers: req.headers, time: this.deps.now() });
    if (admitted.kind !== 'admitted') return admitted.kind === 'refused' ? admitted.reply : BUSY;
    const { ticket } = admitted;
    if (this.uploading >= this.limits.uploadsAtOnce) {
      ticket.refund();
      return BUSY;
    }
    this.uploading += 1;
    let piece: Buffer | 'bad' | null;
    try {
      piece = await exactBody(req, length, this.limits.bodyTimeoutMs);
    } finally {
      this.uploading -= 1;
    }
    if (piece === null) return null;
    if (piece === 'bad') return BAD_REQUEST;
    const now = this.deps.now();
    if (store.has(name) || !store.hasRoomFor(length)) {
      ticket.refund();
      return store.has(name) ? EXISTS : FULL;
    }
    const cost = length / UNIT_BYTES;
    if (!this.writes.hit(now, cost)) {
      ticket.capRefused(now);
      return rateLimited(this.limits.writes);
    }
    const written = store.write(name, piece, Math.floor(now / 1000));
    if (written === 'stored') return STORED;
    // Not stored through no fault of the sender: what it paid is given back.
    this.writes.refund(now, cost);
    ticket.refund();
    return written === 'exists' ? EXISTS : FULL;
  }

  private async erase(req: IncomingMessage, name: Buffer, time: number): Promise<Reply | null> {
    const refused = this.erases.check(req.headers, time);
    if (refused) return refused;
    const secret = await exactBody(req, PIECE_SECRET_BYTES, this.limits.bodyTimeoutMs);
    if (secret === null) return null;
    if (secret === 'bad') return BAD_REQUEST;
    const erased = this.deps.store.erase(name, secret);
    return erased === 'gone' ? GONE_NOW : erased === 'absent' ? NOT_FOUND : FORBIDDEN;
  }
}
