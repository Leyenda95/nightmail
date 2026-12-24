// Backpacks API (only with NIGHTMAIL_BOXES=on; boxes/packs.ts). Anonymous, like the private boxes:
// the pack's id and the upload are all a request names.
//
//   GET  /v1/packs/<id>                 200 `{"max_chunks", "current": null | {"upload","chunks","expires"}, "staged": null |
//                                       {"upload","chunks","expires","missing":[<positions>]}}`. Never 404: an id with
//                                       nothing says so.
//   The three signed requests end in time (8, big-endian seconds: the server's, rounded down to ten minutes) ‖
//   signature, over this server's mail domain too (boxes/packs.ts). 400 `stale` for one signed for
//   another time: the app asks the time (`/v1/time`) and signs again.
//   POST /v1/packs/<id>/begin           body upload ‖ chunks (4, big-endian) ‖ time ‖ signature. 200 `{"status":"begun"}`, also
//                                       for one begun already; 413 pack_too_large with `max_chunks`; 507 packs_full;
//                                       409 pack_exists (the upload is another's); 428 the proof of work, always asked
//                                       (at least level 1, admission.ts WRITE_BASE_LEVEL).
//   POST /v1/packs/<id>/<upload>/<n>    chunk `n`, exactly PACK_CHUNK_BYTES. 200 `{"status":"stored"}`; 404 not begun
//                                       (its body is read and dropped, and counts nothing); 507 packs_full (no room
//                                       for one more chunk: boxes/packs.ts); 429 rate_limited (everyone's cap, or this
//                                       pack's chunks written too many times). No proof of work: the app does not
//                                       answer a 428 here.
//   POST /v1/packs/<id>/commit          body upload ‖ digest ‖ time ‖ signature. 200 `{"status":"committed"}`; 409 incomplete.
//   GET  /v1/packs/<id>/<upload>/<n>    200 the chunk of the pack in place; 404; 429 busy with every place to send
//                                       one taken (`readsAtOnce`: each chunk is held in memory until it is sent).
//   POST /v1/packs/<id>/delete          body upload ‖ time ‖ signature. 200 `{"status":"gone"}`, also if it was not there.
//
// The reads, commits and deletions share a cap from everyone; past it, 428 and the proof of work (admission.ts
// `FreeFirstAdmission`), and also while more than half of `readsAtOnce` is taken, as for the parcels (api/parcels.ts). Pending for a product, as for the lists: one pack per plan, shown with a zero-knowledge proof.
import type { IncomingMessage } from 'node:http';
import { PACK_CHUNK_BYTES, type PackOp, type PackState, type PackStore, packOpBytes, signedPackOp } from '../boxes/packs.ts';
import { GlobalCap, type RateLimit, Slots } from '../limits.ts';
import type { Logger } from '../log.ts';
import type { PowService } from '../pow.ts';
import { admitThrough, FreeFirstAdmission, HALF_SENDING_LEVEL, type OpenLimit, PowAdmission, WRITE_BASE_LEVEL } from './admission.ts';
import { dropBody, exactBody } from './boxes.ts';
import { BUSY, json, NOT_FOUND, rateLimited, type Reply } from './reply.ts';

export type PackLimits = {
  /** Packs begun by everyone, counted once admitted. */
  begins: RateLimit;
  /** Chunks written by everyone. */
  writes: RateLimit;
  /** Chunks and states read by everyone, commits and deletions; past it, with the proof of work (admission.ts). */
  reads: OpenLimit;
  /** Chunks being sent at once: each is held in memory until the client has it. */
  readsAtOnce: number;
  bodyTimeoutMs: number;
  pruneEveryMs: number;
};

const MINUTE_MS = 60_000;

export const DEFAULT_PACK_LIMITS: PackLimits = {
  begins: { limit: 120, windowMs: 60 * MINUTE_MS },
  writes: { limit: 600, windowMs: MINUTE_MS },
  reads: { limit: 1_200, windowMs: MINUTE_MS, paid: 120 },
  // 32 MiB in memory at most; work past 64.
  readsAtOnce: 128,
  // 256 KiB over Tor.
  bodyTimeoutMs: 2 * MINUTE_MS,
  pruneEveryMs: 10 * MINUTE_MS,
};

export type PackRoute =
  | { kind: 'state'; id: string }
  | { kind: PackOp; id: string }
  | { kind: 'chunk'; id: string; upload: string; position: number };

const PACK_PATH = /^\/v1\/packs\/([0-9a-f]{64})(?:\/(begin|commit|delete)|\/([0-9a-f]{32})\/(0|[1-9][0-9]{0,5}))?$/;

export function parsePackRoute(url: string | undefined): PackRoute | undefined {
  const match = url === undefined ? null : PACK_PATH.exec(url);
  if (!match) return undefined;
  const id = match[1]!;
  if (match[2]) return { kind: match[2] as PackOp, id };
  return match[3] ? { kind: 'chunk', id, upload: match[3], position: Number(match[4]) } : { kind: 'state', id };
}

/** `readPow`: the proof of work of the reads past their cap (default: `pow`). */
/** `server`: this server's mail domain, which every signed request names. */
export type PackDeps = { store: PackStore; server: string; log: Logger; now: () => number; pow: PowService; readPow?: PowService; limits?: Partial<PackLimits> };

const OK = {
  begun: json(200, { status: 'begun' }),
  stored: json(200, { status: 'stored' }),
  committed: json(200, { status: 'committed' }),
  gone: json(200, { status: 'gone' }),
};
/** Chunks deleted per turn: some ten milliseconds. */
const SWEEP_CHUNKS = 8;
const BAD_REQUEST = json(400, { error: 'bad_request' });
const STALE = json(400, { error: 'stale' });
const FULL = json(507, { error: 'packs_full' });
const EXISTS = json(409, { error: 'pack_exists' });
const INCOMPLETE = json(409, { error: 'incomplete' });
const methodNotAllowed = (allow: string) => json(405, { error: 'method_not_allowed' }, { Allow: allow });

const shown = (pack: PackState) => ({ upload: Buffer.from(pack.upload).toString('hex'), chunks: pack.chunks, expires: pack.expiresAt });

export class Packs {
  private readonly deps: PackDeps;
  private readonly limits: PackLimits;
  private readonly begins: GlobalCap;
  private readonly writes: GlobalCap;
  private readonly reads: FreeFirstAdmission;
  private readonly admission: PowAdmission;
  private readonly sending: Slots;
  private prunedAt = Number.NEGATIVE_INFINITY;
  private sweeping = false;

  constructor(deps: PackDeps) {
    this.deps = deps;
    this.limits = { ...DEFAULT_PACK_LIMITS, ...deps.limits };
    this.begins = new GlobalCap('pack-begins', this.limits.begins, deps.log);
    this.writes = new GlobalCap('pack-writes', this.limits.writes, deps.log);
    this.sending = new Slots(this.limits.readsAtOnce);
    this.reads = new FreeFirstAdmission(deps.readPow ?? deps.pow, 'pack-reads', this.limits.reads, deps.log, 1, () => (this.sending.fill >= 0.5 ? HALF_SENDING_LEVEL : 0));
    this.admission = new PowAdmission(deps.pow, 'pack-begin', [this.begins], { base: WRITE_BASE_LEVEL });
  }

  /** Deletes the chunks of the packs gone, a few per turn of the event loop so that nobody waits for it. */
  private sweep(): void {
    if (this.sweeping) return;
    this.sweeping = true;
    const turn = () => {
      try {
        if (this.deps.store.sweep(SWEEP_CHUNKS) === SWEEP_CHUNKS) return void setImmediate(turn);
      } catch {
        // The store closed meanwhile: the next start goes on.
      }
      this.sweeping = false;
    };
    setImmediate(turn);
  }

  handle(req: IncomingMessage, route: PackRoute, time: number): Reply | Promise<Reply | null> {
    if (time - this.prunedAt >= this.limits.pruneEveryMs) {
      this.prunedAt = time;
      const removed = this.deps.store.prune(Math.floor(time / 1000));
      if (removed > 0) this.deps.log.debug(`packs: ${removed} expired packs deleted`);
      this.sweep();
    }
    const id = Buffer.from(route.id, 'hex');
    const reading = req.method === 'GET' && (route.kind === 'state' || route.kind === 'chunk');
    if (!reading && (req.method !== 'POST' || route.kind === 'state')) {
      return methodNotAllowed(route.kind === 'state' ? 'GET' : route.kind === 'chunk' ? 'GET, POST' : 'POST');
    }
    if (route.kind === 'chunk' && !reading) return this.put(req, id, route);
    if (route.kind === 'begin') return this.begin(req, id, time);
    const refused = this.reads.check(req.headers, time);
    if (refused) return refused;
    if (route.kind === 'commit' || route.kind === 'delete') return this.finish(req, id, route.kind);
    if (route.kind === 'chunk') {
      const chunk = this.deps.store.read(id, Buffer.from(route.upload, 'hex'), route.position);
      if (!chunk) return NOT_FOUND;
      if (!this.sending.tryAcquire()) return BUSY;
      return { status: 200, type: 'application/octet-stream', body: chunk, release: () => this.sending.release() };
    }
    const { current, staged } = this.deps.store.state(id);
    return json(200, { max_chunks: this.deps.store.maxChunks, current: current && shown(current), staged: staged && { ...shown(staged), missing: staged.missing } });
  }

  private async begin(req: IncomingMessage, id: Buffer, time: number): Promise<Reply | null> {
    const body = await exactBody(req, packOpBytes('begin'), this.limits.bodyTimeoutMs);
    if (body === null) return null;
    const signed = body === 'bad' ? null : signedPackOp('begin', id, body, this.deps.server, Math.floor(this.deps.now() / 1000));
    if (signed === null) return BAD_REQUEST;
    if (signed === 'stale') return STALE;
    const admitted = await admitThrough([this.admission], { headers: req.headers, time });
    if (admitted.kind === 'refused') return admitted.reply;
    const now = this.deps.now();
    if (!this.begins.hit(now)) {
      admitted.ticket.capRefused(now);
      return rateLimited(this.limits.begins);
    }
    const begun = this.deps.store.begin(id, signed.upload, signed.argument.readUInt32BE(), Math.floor(now / 1000));
    if (begun === 'begun') {
      this.sweep();
      return OK.begun;
    }
    this.begins.refund(now);
    admitted.ticket.refund();
    if (begun === 'too_large') return json(413, { error: 'pack_too_large', max_chunks: this.deps.store.maxChunks });
    return begun === 'full' ? FULL : EXISTS;
  }

  /**
   * The body is read before anything is answered: an answer sent while the app still writes is lost with the
   * connection. A chunk for no pack begun is dropped as it comes, never held, and counts against nothing; only a
   * chunk stored counts against everyone's cap.
   */
  private async put(req: IncomingMessage, id: Buffer, route: { upload: string; position: number }): Promise<Reply | null> {
    const upload = Buffer.from(route.upload, 'hex');
    if (!this.deps.store.accepts(id, upload, route.position)) {
      const dropped = await dropBody(req, PACK_CHUNK_BYTES, this.limits.bodyTimeoutMs);
      return dropped === null ? null : dropped === 'bad' ? BAD_REQUEST : NOT_FOUND;
    }
    const chunk = await exactBody(req, PACK_CHUNK_BYTES, this.limits.bodyTimeoutMs);
    if (chunk === null) return null;
    if (chunk === 'bad') return BAD_REQUEST;
    const now = this.deps.now();
    if (!this.writes.allows(now)) return rateLimited(this.limits.writes);
    const put = this.deps.store.put(id, upload, route.position, chunk, Math.floor(now / 1000));
    if (put === 'stored') this.writes.hit(now);
    return put === 'stored' ? OK.stored : put === 'full' ? FULL : put === 'limited' ? rateLimited(this.limits.writes) : NOT_FOUND;
  }

  private async finish(req: IncomingMessage, id: Buffer, op: 'commit' | 'delete'): Promise<Reply | null> {
    const body = await exactBody(req, packOpBytes(op), this.limits.bodyTimeoutMs);
    if (body === null) return null;
    const signed = body === 'bad' ? null : signedPackOp(op, id, body, this.deps.server, Math.floor(this.deps.now() / 1000));
    if (signed === null) return BAD_REQUEST;
    if (signed === 'stale') return STALE;
    if (op === 'delete') {
      this.deps.store.delete(id, signed.upload);
      this.sweep();
      return OK.gone;
    }
    const committed = this.deps.store.commit(id, signed.upload, signed.argument, Math.floor(this.deps.now() / 1000));
    this.sweep();
    return committed === 'committed' ? OK.committed : committed === 'incomplete' ? INCOMPLETE : NOT_FOUND;
  }
}
