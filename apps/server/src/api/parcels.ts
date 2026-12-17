// Parcels API (only with NIGHTMAIL_BOXES=on and NIGHTMAIL_PARCELS=on: without them these
// paths are a 404 like any unknown one, and that is how an app learns there is no such store). Unsigned and
// anonymous, like the private boxes: the name of one piece is all a request tells (boxes/parcels.ts).
//
//   GET  /v1/parcels/pow            the proof of work a piece needs now: `{"pow":null}` or `{"pow":{v,seed,effort,ttlS}}`.
//                                   The app asks it before each piece, so that it never sends two megabytes to be told
//                                   428.
//   POST /v1/parcels/<name>         writes the piece: body `application/octet-stream`, one of PIECE_SIZES bytes, with
//                                   the proof of work (428 without it, when asked). 200 `{"status":"stored"}`; 400
//                                   bad_request (another length); 409 piece_exists (written before, whatever became
//                                   of it: nothing is spent, and to the app that wrote it, it is there); 429
//                                   rate_limited | busy; 507 parcels_full.
//   GET  /v1/parcels/<name>         200 the piece, as stored; 404 not_found (never written, or expired); 410 gone
//                                   (erased).
//   POST /v1/parcels/<name>/erase   body: the erase secret (32 bytes) the name was made from. 200 `{"status":"gone"}`,
//                                   also for one erased before; 404 not there; 403 not this piece's secret.
//
// **Admission.** A piece brings no send stamp: its mail spends one, on the box of its ticket, and a stamp here would
// tie the piece to that box. What keeps the store from being anybody's free disk:
//   - the proof of work, always asked (level 1 at least, within the operator's maximum) and more as the store fills:
//     level 2 past a half, 3 past three quarters, 4 past nine tenths; and as any gate, more when the cap is pressed;
//   - a cap from everyone on the bytes written per hour, and one on the bodies being received at once (each is held
//     in memory until it is whole);
//   - the store's own bound (`maxBytes`), and the time every piece ends at.
// None of them is per sender: the server knows none. Whoever pays the work may fill what the caps leave, as with the
// boxes; a piece costs the same work whatever its size, so the bytes are what the caps count.
//
// Nothing per request is logged, and never a name. Expired pieces are deleted every `pruneEveryMs` (checked on
// requests: no timer), one per turn of the event loop so that nobody waits for a day's worth of them.
import type { IncomingMessage } from 'node:http';
import { MAX_PIECE_BYTES, type ParcelStore, PIECE_SECRET_BYTES, PIECE_SIZES } from '../boxes/parcels.ts';
import { GlobalCap, type RateLimit } from '../limits.ts';
import type { Logger } from '../log.ts';
import { POW_HEADER, type PowGate, powRequiredBody, type PowService } from '../pow.ts';
import { exactBody } from './boxes.ts';
import { BUSY, json, NOT_FOUND, rateLimited, type Reply } from './reply.ts';

/** What the cap on writes counts: 32 KiB, the smallest piece. */
const UNIT_BYTES = 32_768;

export type ParcelLimits = {
  /** Written by everyone, in units of 32 KiB, counted once admitted. */
  writes: RateLimit;
  /** Pieces read by everyone. */
  reads: RateLimit;
  /** Erasures from everyone. */
  erases: RateLimit;
  /** Bodies of pieces being received at once: each takes its length in memory until it is whole. */
  uploadsAtOnce: number;
  /** Deadline to receive a body: 2 MiB over Tor. Below the HTTP server's own for a whole request. */
  bodyTimeoutMs: number;
  pruneEveryMs: number;
};

const HOUR_MS = 3_600_000;

export const DEFAULT_PARCEL_LIMITS: ParcelLimits = {
  // 2 GiB an hour: some eighty mails of 25 MiB.
  writes: { limit: 65_536, windowMs: HOUR_MS },
  reads: { limit: 6000, windowMs: 60_000 },
  erases: { limit: 6000, windowMs: 60_000 },
  // 32 MiB in memory at most.
  uploadsAtOnce: 16,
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

export type ParcelDeps = { store: ParcelStore; log: Logger; now: () => number; pow: PowService; limits?: Partial<ParcelLimits> };

const STORED = json(200, { status: 'stored' });
const GONE_NOW = json(200, { status: 'gone' });
const GONE = json(410, { error: 'gone' });
const BAD_REQUEST = json(400, { error: 'bad_request' });
const FORBIDDEN = json(403, { error: 'forbidden' });
const EXISTS = json(409, { error: 'piece_exists' });
const FULL = json(507, { error: 'parcels_full' });
const methodNotAllowed = (allow: string) => json(405, { error: 'method_not_allowed' }, { Allow: allow });
const CONTENT_TYPE = 'application/octet-stream';

/** The level of work a piece costs while the store is this full: see the header. */
export function levelForFill(fill: number): number {
  return fill >= 0.9 ? 4 : fill >= 0.75 ? 3 : fill >= 0.5 ? 2 : 1;
}

export class Parcels {
  private readonly deps: ParcelDeps;
  private readonly limits: ParcelLimits;
  private readonly writes: GlobalCap;
  private readonly reads: GlobalCap;
  private readonly erases: GlobalCap;
  private readonly gate: PowGate;
  private uploading = 0;
  private prunedAt = Number.NEGATIVE_INFINITY;
  private pruning = false;

  constructor(deps: ParcelDeps) {
    this.deps = deps;
    this.limits = { ...DEFAULT_PARCEL_LIMITS, ...deps.limits };
    this.writes = new GlobalCap('parcel-writes', this.limits.writes, deps.log);
    this.reads = new GlobalCap('parcel-reads', this.limits.reads, deps.log);
    this.erases = new GlobalCap('parcel-erases', this.limits.erases, deps.log);
    this.gate = deps.pow.gate('parcel-write', [this.writes], { floor: () => levelForFill(deps.store.fill()) });
  }

  /** Deletes the expired pieces one per turn of the event loop. */
  private prune(time: number): void {
    if (this.pruning || time - this.prunedAt < this.limits.pruneEveryMs) return;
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
      return json(200, { pow: this.gate.effort(time) > 0 ? this.gate.challenge(time) : null });
    }
    const name = Buffer.from(route.name, 'hex');
    if (route.kind === 'piece' && req.method === 'GET') return this.read(name, time);
    if (req.method !== 'POST') return methodNotAllowed(route.kind === 'piece' ? 'GET, POST' : 'POST');
    return route.kind === 'piece' ? this.write(req, name) : this.erase(req, name, time);
  }

  private read(name: Buffer, time: number): Reply {
    if (!this.reads.hit(time)) return rateLimited(this.limits.reads);
    const read = this.deps.store.read(name);
    if (read.kind === 'absent') return NOT_FOUND;
    if (read.kind === 'gone') return GONE;
    return { status: 200, type: CONTENT_TYPE, body: read.piece };
  }

  /**
   * The length is looked at before a byte of the body is read, and only so many bodies are received at once. Then
   * the body, whole (an answer sent while the app still writes is lost with the connection); then what costs nothing
   * to refuse (written before, no room), the proof of work, the cap, and the store.
   */
  private async write(req: IncomingMessage, name: Buffer): Promise<Reply | null> {
    const length = Number(req.headers['content-length']);
    if (!PIECE_SIZES.includes(length) || length > MAX_PIECE_BYTES) return BAD_REQUEST;
    if (this.uploading >= this.limits.uploadsAtOnce) return BUSY;
    this.uploading += 1;
    let piece: Buffer | 'bad' | null;
    try {
      piece = await exactBody(req, length, this.limits.bodyTimeoutMs);
    } finally {
      this.uploading -= 1;
    }
    if (piece === null) return null;
    if (piece === 'bad') return BAD_REQUEST;
    const { store, pow } = this.deps;
    if (store.has(name)) return EXISTS;
    if (!store.hasRoomFor(length)) return FULL;
    const now = this.deps.now();
    const proof = pow.check(req.headers[POW_HEADER], now);
    const admission = this.gate.admit(proof, now);
    if (admission === 'required') return json(428, powRequiredBody(this.gate.challenge(now)));
    if (admission === 'busy') return BUSY;
    const cost = length / UNIT_BYTES;
    if (!this.writes.hit(now, cost)) {
      if (proof?.spent) this.gate.paidRefused(now);
      return rateLimited(this.limits.writes);
    }
    const written = store.write(name, piece, Math.floor(now / 1000));
    if (written === 'stored') return STORED;
    // Not stored through no fault of the sender: what it paid is given back.
    this.writes.refund(now, cost);
    pow.refund(proof);
    return written === 'exists' ? EXISTS : FULL;
  }

  private async erase(req: IncomingMessage, name: Buffer, time: number): Promise<Reply | null> {
    if (!this.erases.hit(time)) return rateLimited(this.limits.erases);
    const secret = await exactBody(req, PIECE_SECRET_BYTES, this.limits.bodyTimeoutMs);
    if (secret === null) return null;
    if (secret === 'bad') return BAD_REQUEST;
    const erased = this.deps.store.erase(name, secret);
    return erased === 'gone' ? GONE_NOW : erased === 'absent' ? NOT_FOUND : FORBIDDEN;
  }
}
