// Private boxes API (only with NIGHTMAIL_BOXES=on; without it these paths are a 404 like any
// unknown one). Every route is unsigned and anonymous: the box id is all a request names, and whoever does not hold
// a channel's capability cannot tell whose a box is, nor which boxes go together (boxes/format.ts).
//
//   POST /v1/boxes/<id>            writes the box: body `application/octet-stream`, exactly BOX_RECORD_BYTES, signed
//                                  by the key `<id>`. It goes through the write admissions (admission.ts: a send
//                                  stamp in `NightMail-Stamp`, or the proof of work if asked, 428), exactly as a
//                                  delivery to a mailbox does. A stamp must be for this box: its key is the record's
//                                  `bind` field and signs the id in `NightMail-Stamp-For` (128 hex, format.ts);
//                                  otherwise 400 stamp_invalid.
//                                  200 `{"status":"stored"}`; 400 bad_request (length, signature, bind); 409
//                                  box_exists (written before, whatever became of it; nothing is spent); 429
//                                  rate_limited | busy | stamp_required; 507 boxes_full; the stamp answers of a
//                                  delivery (400 stamp_invalid | stamp_stale, 409 stamp_used, 503).
//   GET  /v1/boxes/<id>            200 the record, as stored; 404 not_found (never written, or expired); 410 gone
//                                  (deleted by its writer or collected by a reader).
//   POST /v1/boxes/<id>/tombstone  body: the writer's tombstone signature (64 bytes). 200 `{"status":"gone"}`.
//   POST /v1/boxes/<id>/collect    body: the collect secret (32 bytes) a reader of the channel knows.
//                                  200 `{"status":"gone"}`. Both: 404 for a box that is not there, 403 for a
//                                  signature or a secret that is not the box's; a repeat finds it gone (200).
//   GET  /v1/boxes/news            only with NIGHTMAIL_ROUNDS=on too (404 without it): the news of the boxes, the same
//   GET  /v1/boxes/news/<day>      bytes for whoever asks (boxes/news.ts: the format, the tranches and their use).
//
// Limits: a cap from everyone on writes (watched by the proof of work), one on reads, one on removals and one on the
// downloads of the news; nothing per client (the server reads no IP) and nothing per box or channel (it knows none).
// Expired boxes are deleted every `pruneEveryMs` (checked on requests: no timer).
import type { IncomingMessage } from 'node:http';
import { GlobalCap, type RateLimit } from '../limits.ts';
import type { Logger } from '../log.ts';
import type { PowService } from '../pow.ts';
import type { StampService } from '../stamp/stamps.ts';
import { BOX_COLLECT_SECRET_BYTES, BOX_RECORD_BYTES, BOX_SIGNATURE_BYTES, bindOf, isSignedRecord, isStampFor, isTombstone } from '../boxes/format.ts';
import type { BoxNews } from '../boxes/news.ts';
import type { BoxStore } from '../boxes/store.ts';
import { type Admission, AdmissionSpent, admitThrough, PowAdmission, StampAdmission } from './admission.ts';
import { untilDone } from './deliver.ts';
import { json, NOT_FOUND, rateLimited, type Reply } from './reply.ts';

export type BoxLimits = {
  /** Box writes from everyone, counted once admitted. */
  writes: RateLimit;
  /** Box reads from everyone. */
  reads: RateLimit;
  /** Tombstones and collects from everyone. */
  removals: RateLimit;
  /** Downloads of the news of the boxes, from everyone. */
  news: RateLimit;
  /** Failed stamp checks on writes, from everyone (as `stampFailures` of a delivery). */
  stampFailures: RateLimit;
  /** Deadline to receive a body. */
  bodyTimeoutMs: number;
  /** How often expired boxes are deleted. */
  pruneEveryMs: number;
};

const HOUR_MS = 3_600_000;

export const DEFAULT_BOX_LIMITS: BoxLimits = {
  // A mail by channel is 1 to 4 boxes: four times the delivery attempts of deliver.ts.
  writes: { limit: 4800, windowMs: HOUR_MS },
  // An app asks for the next box of each of its conversations about once a minute.
  reads: { limit: 60_000, windowMs: 60_000 },
  removals: { limit: 6000, windowMs: 60_000 },
  // As the bulletin of the mailboxes: an app downloads the recent tranche once a round.
  news: { limit: 6000, windowMs: 60_000 },
  stampFailures: { limit: 600, windowMs: HOUR_MS },
  bodyTimeoutMs: 10_000,
  pruneEveryMs: 10 * 60_000,
};

export type BoxRoute =
  | { kind: 'box'; id: string }
  | { kind: 'tombstone'; id: string }
  | { kind: 'collect'; id: string }
  /** The news of the boxes: the recent tranche, or the one of a UTC day. */
  | { kind: 'news'; day?: number };

const BOX_PATH = /^\/v1\/boxes\/([0-9a-f]{64})(\/tombstone|\/collect)?$/;
const NEWS_PATH = /^\/v1\/boxes\/news(?:\/([1-9][0-9]{0,5}))?$/;

export function parseBoxRoute(url: string | undefined): BoxRoute | undefined {
  if (url === undefined) return undefined;
  const news = NEWS_PATH.exec(url);
  if (news) return news[1] === undefined ? { kind: 'news' } : { kind: 'news', day: Number(news[1]) };
  const match = BOX_PATH.exec(url);
  if (!match) return undefined;
  const kind = match[2] === '/tombstone' ? 'tombstone' : match[2] === '/collect' ? 'collect' : 'box';
  return { kind, id: match[1]! };
}

export type BoxDeps = {
  store: BoxStore;
  /** The news of the boxes (with rounds; default: none, and its paths answer 404 like any unknown one). */
  news?: Pick<BoxNews, 'serve'>;
  log: Logger;
  now: () => number;
  /** The mail service's proof of work (the same service deliveries use, a gate of its own). */
  pow: PowService;
  /** Send stamps (absent: off). The same nullifiers as deliveries: a stamp is one envelope or one box. */
  stamps?: StampService;
  limits?: Partial<BoxLimits>;
  /** Other write admissions, instead of the stamp and the proof of work (tests, and the rounds). */
  admissions?: readonly Admission[];
};

/** With a send stamp: the stamp key's signature over this box's id (boxes/format.ts), 128 lowercase hex digits. */
export const STAMP_FOR_HEADER = 'nightmail-stamp-for';

function stampFor(header: string | string[] | undefined): Buffer | null {
  return typeof header === 'string' && /^[0-9a-f]{128}$/.test(header) ? Buffer.from(header, 'hex') : null;
}

/** Expired boxes deleted per turn: some 25 ms in a full table. */
const PRUNE_BOXES = 50;

const STORED = json(200, { status: 'stored' });
const GONE_NOW = json(200, { status: 'gone' });
const GONE = json(410, { error: 'gone' });
const BAD_REQUEST = json(400, { error: 'bad_request' });
const FORBIDDEN = json(403, { error: 'forbidden' });
const EXISTS = json(409, { error: 'box_exists' });
const FULL = json(507, { error: 'boxes_full' });
const methodNotAllowed = (allow: string) => json(405, { error: 'method_not_allowed' }, { Allow: allow });
const CONTENT_TYPE = 'application/octet-stream';

/** The body if it is exactly `length` bytes, declared so and received in time; `bad` for another framing or length. */
export async function exactBody(req: IncomingMessage, length: number, timeoutMs: number): Promise<Buffer | 'bad' | null> {
  const { 'content-type': type, 'content-length': declared, 'transfer-encoding': encoding } = req.headers;
  if (encoding !== undefined || type?.toLowerCase() !== CONTENT_TYPE || declared !== String(length)) return 'bad';
  const body = Buffer.alloc(length);
  let received = 0;
  const how = await untilDone(req, timeoutMs, (chunk) => {
    if (received + chunk.length > length) return 'cut';
    chunk.copy(body, received);
    received += chunk.length;
    return 'more';
  });
  return how === 'end' && received === length ? body : null;
}

export class Boxes {
  private readonly deps: BoxDeps;
  private readonly limits: BoxLimits;
  private readonly writes: GlobalCap;
  private readonly reads: GlobalCap;
  private readonly removals: GlobalCap;
  private readonly newsReads: GlobalCap;
  private readonly admissions: readonly Admission[];
  private prunedAt = Number.NEGATIVE_INFINITY;

  constructor(deps: BoxDeps) {
    this.deps = deps;
    this.limits = { ...DEFAULT_BOX_LIMITS, ...deps.limits };
    const { writes, reads, removals, news, stampFailures } = this.limits;
    this.newsReads = new GlobalCap('box-news', news, deps.log);
    this.writes = new GlobalCap('box-writes', writes, deps.log);
    this.reads = new GlobalCap('box-reads', reads, deps.log);
    this.removals = new GlobalCap('box-removals', removals, deps.log);
    this.admissions = deps.admissions ?? [
      ...(deps.stamps
        ? [new StampAdmission(deps.stamps, deps.pow, 'box-stamp', new GlobalCap('box-stamp-failures', stampFailures, deps.log), stampFailures.windowMs)]
        : []),
      new PowAdmission(deps.pow, 'box-write', [this.writes]),
    ];
  }

  private prune(time: number): void {
    if (time - this.prunedAt < this.limits.pruneEveryMs) return;
    this.prunedAt = time;
    this.pruneSome(Math.floor(time / 1000));
  }

  /** Deletes expired boxes a few per turn of the event loop, so that nobody waits for a whole day of them. */
  private pruneSome(seconds: number): void {
    const { store, log } = this.deps;
    const removed = store.prune(seconds, PRUNE_BOXES);
    if (removed > 0) log.debug(`boxes: ${removed} expired boxes deleted`);
    if (removed < PRUNE_BOXES) return;
    setImmediate(() => {
      try {
        this.pruneSome(seconds);
      } catch {
        // The store closed meanwhile: the next start goes on.
      }
    });
  }

  /** A reply now, or a promise of one (null: the body never arrived whole and the connection is cut). */
  handle(req: IncomingMessage, route: BoxRoute, time: number): Reply | Promise<Reply | null> {
    this.prune(time);
    if (route.kind === 'news') return this.news(req, route.day, time);
    const id = Buffer.from(route.id, 'hex');
    if (route.kind === 'box' && req.method === 'GET') return this.read(id, time);
    if (req.method !== 'POST') return methodNotAllowed(route.kind === 'box' ? 'GET, POST' : 'POST');
    if (route.kind === 'box') return this.write(req, id, time);
    if (!this.removals.hit(time)) return rateLimited(this.limits.removals);
    return this.remove(req, id, route.kind);
  }

  /** The news of the boxes: the same bytes for whoever asks. */
  private news(req: IncomingMessage, day: number | undefined, time: number): Reply {
    const { news } = this.deps;
    if (!news) return NOT_FOUND;
    if (req.method !== 'GET') return methodNotAllowed('GET');
    if (!this.newsReads.hit(time)) return rateLimited(this.limits.news);
    const body = news.serve(time, day);
    return body ? { status: 200, type: CONTENT_TYPE, body } : NOT_FOUND;
  }

  private read(id: Buffer, time: number): Reply {
    if (!this.reads.hit(time)) return rateLimited(this.limits.reads);
    const read = this.deps.store.read(id);
    if (read.kind === 'absent') return NOT_FOUND;
    if (read.kind === 'gone') return GONE;
    return { status: 200, type: CONTENT_TYPE, body: read.record };
  }

  /**
   * The body is read first (it is small and of one known length, under a short deadline): an answer sent while the
   * client is still writing could be lost with the connection. Then the admission, then the cap, then the store.
   */
  private async write(req: IncomingMessage, id: Buffer, time: number): Promise<Reply | null> {
    const record = await exactBody(req, BOX_RECORD_BYTES, this.limits.bodyTimeoutMs);
    if (record === null) return null;
    if (record === 'bad' || !isSignedRecord(id, record)) return BAD_REQUEST;
    const admitted = await admitThrough(this.admissions, { headers: req.headers, time });
    if (admitted.kind === 'refused') return admitted.reply;
    const { ticket } = admitted;
    const now = this.deps.now();
    // An admission good for one thing only (a send stamp) must be for this box: the record names the
    // stamp's key, and that key signed this box's id. Seen on its way, the stamp is of no use for anything else.
    if (ticket.bind !== undefined) {
      const eph = Buffer.from(ticket.bind, 'hex');
      const proof = stampFor(req.headers[STAMP_FOR_HEADER]);
      if (!eph.equals(bindOf(record)) || proof === null || !isStampFor(eph, id, proof)) return ticket.mismatched(now);
    }
    if (!this.writes.hit(now)) {
      ticket.capRefused(now);
      return rateLimited(this.limits.writes);
    }
    // Whatever is not stored gives the attempt back, and what it paid when it was not the sender's doing.
    const notStored = (reply: Reply, refund: boolean): Reply => {
      this.writes.refund(now);
      if (refund) ticket.refund();
      return reply;
    };
    try {
      const written = this.deps.store.write(id, record, Math.floor(now / 1000), ticket.claim);
      if (written === 'exists') return notStored(EXISTS, true);
      if (written === 'full') return notStored(FULL, true);
    } catch (error) {
      if (error instanceof AdmissionSpent) return notStored(error.reply, false);
      throw error;
    }
    // Debug only (off in production), and never the id.
    this.deps.log.debug('api: box stored');
    return STORED;
  }

  private async remove(req: IncomingMessage, id: Buffer, kind: 'tombstone' | 'collect'): Promise<Reply | null> {
    const length = kind === 'tombstone' ? BOX_SIGNATURE_BYTES : BOX_COLLECT_SECRET_BYTES;
    const body = await exactBody(req, length, this.limits.bodyTimeoutMs);
    if (body === null) return null;
    if (body === 'bad') return BAD_REQUEST;
    if (kind === 'tombstone' && !isTombstone(id, body)) return FORBIDDEN;
    const removed = kind === 'tombstone' ? this.deps.store.tombstone(id) : this.deps.store.collect(id, body);
    return removed === 'gone' ? GONE_NOW : removed === 'absent' ? NOT_FOUND : FORBIDDEN;
  }
}
