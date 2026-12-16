// Conversation lists API (only with NIGHTMAIL_BOXES=on; boxes/lists.ts). Anonymous, like the
// private boxes: the list's id is all a request names.
//
//   GET  /v1/lists/<id>   200 the record, as stored; 404 not_found.
//   POST /v1/lists/<id>   body `application/octet-stream`, exactly LIST_RECORD_BYTES, signed by the key `<id>`.
//                         200 `{"status":"stored"}`; 400 bad_request (length, revision, signature); 409 list_changed
//                         (another device wrote meanwhile: read it again); 428 the proof of work, if asked;
//                         429 rate_limited | busy; 507 lists_full.
//
// No send stamp: it would tie the write to a day's quota of mail. Pending for a product: one list per plan, shown with
// a zero-knowledge proof, so that nobody fills the table with lists of their own.
import type { IncomingMessage } from 'node:http';
import { GlobalCap, type RateLimit } from '../limits.ts';
import type { Logger } from '../log.ts';
import type { PowService } from '../pow.ts';
import { LIST_RECORD_BYTES, type ListStore, signedRevision } from '../boxes/lists.ts';
import { admitThrough, PowAdmission } from './admission.ts';
import { exactBody } from './boxes.ts';
import { json, NOT_FOUND, rateLimited, type Reply } from './reply.ts';

export type ListLimits = {
  /** Writes from everyone, counted once admitted. */
  writes: RateLimit;
  /** Reads from everyone. */
  reads: RateLimit;
  bodyTimeoutMs: number;
  pruneEveryMs: number;
};

const HOUR_MS = 3_600_000;

export const DEFAULT_LIST_LIMITS: ListLimits = {
  writes: { limit: 1200, windowMs: HOUR_MS },
  reads: { limit: 600, windowMs: 60_000 },
  // 64 KiB over Tor.
  bodyTimeoutMs: 60_000,
  pruneEveryMs: HOUR_MS,
};

const LIST_PATH = /^\/v1\/lists\/([0-9a-f]{64})$/;

export function parseListRoute(url: string | undefined): string | undefined {
  return url === undefined ? undefined : LIST_PATH.exec(url)?.[1];
}

export type ListDeps = {
  store: ListStore;
  log: Logger;
  now: () => number;
  pow: PowService;
  limits?: Partial<ListLimits>;
};

const STORED = json(200, { status: 'stored' });
const BAD_REQUEST = json(400, { error: 'bad_request' });
const CHANGED = json(409, { error: 'list_changed' });
const FULL = json(507, { error: 'lists_full' });
const METHODS = json(405, { error: 'method_not_allowed' }, { Allow: 'GET, POST' });

export class Lists {
  private readonly deps: ListDeps;
  private readonly limits: ListLimits;
  private readonly writes: GlobalCap;
  private readonly reads: GlobalCap;
  private readonly admission: PowAdmission;
  private prunedAt = Number.NEGATIVE_INFINITY;

  constructor(deps: ListDeps) {
    this.deps = deps;
    this.limits = { ...DEFAULT_LIST_LIMITS, ...deps.limits };
    this.writes = new GlobalCap('list-writes', this.limits.writes, deps.log);
    this.reads = new GlobalCap('list-reads', this.limits.reads, deps.log);
    this.admission = new PowAdmission(deps.pow, 'list-write', [this.writes]);
  }

  handle(req: IncomingMessage, idHex: string, time: number): Reply | Promise<Reply | null> {
    if (time - this.prunedAt >= this.limits.pruneEveryMs) {
      this.prunedAt = time;
      this.deps.store.prune(Math.floor(time / 1000));
    }
    const id = Buffer.from(idHex, 'hex');
    if (req.method === 'GET') {
      if (!this.reads.hit(time)) return rateLimited(this.limits.reads);
      const record = this.deps.store.read(id);
      return record ? { status: 200, type: 'application/octet-stream', body: record } : NOT_FOUND;
    }
    return req.method === 'POST' ? this.write(req, id, time) : METHODS;
  }

  private async write(req: IncomingMessage, id: Buffer, time: number): Promise<Reply | null> {
    const record = await exactBody(req, LIST_RECORD_BYTES, this.limits.bodyTimeoutMs);
    if (record === null) return null;
    const revision = record === 'bad' ? null : signedRevision(id, record);
    if (record === 'bad' || revision === null) return BAD_REQUEST;
    const admitted = await admitThrough([this.admission], { headers: req.headers, time });
    if (admitted.kind === 'refused') return admitted.reply;
    const now = this.deps.now();
    if (!this.writes.hit(now)) {
      admitted.ticket.capRefused(now);
      return rateLimited(this.limits.writes);
    }
    const written = this.deps.store.write(id, revision, record, Math.floor(now / 1000));
    if (written === 'stored') return STORED;
    this.writes.refund(now);
    admitted.ticket.refund();
    return written === 'changed' ? CHANGED : FULL;
  }
}
