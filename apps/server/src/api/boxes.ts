// Private boxes API (only with NIGHTMAIL_BOXES=on; without it these paths are a 404 like any
// unknown one). Every route is unsigned and anonymous: the box id is all a request names, and whoever does not hold
// a channel's capability cannot tell whose a box is, nor which boxes go together (boxes/format.ts).
//
//   POST /v1/boxes/<id>            writes the box: body `application/octet-stream`, exactly BOX_RECORD_BYTES, signed
//                                  by the key `<id>`. It goes through the write admissions (admission.ts: a send
//                                  stamp in `NightMail-Stamp`, or else the proof of work, always at least level 1
//                                  (admission.ts WRITE_BASE_LEVEL: 428 without it). A stamp must be
//                                  for this box: its key is the record's `bind` field and signs the id in `NightMail-Stamp-For` (128 hex, format.ts);
//                                  otherwise 400 stamp_invalid.
//                                  200 `{"status":"stored"}`; 400 bad_request (length, signature, bind); 409
//                                  box_exists (written before, whatever became of it; nothing is spent); 429
//                                  rate_limited | busy | stamp_required; 507 boxes_full; the stamp answers of a
//                                  delivery (400 stamp_invalid | stamp_stale, 409 stamp_used, 503).
//   GET  /v1/boxes/pow             the proof of work a write without a stamp needs now: `{"pow":null}` or
//                                  `{"pow":{v,seed,effort,ttlS}}`, as `GET /v1/parcels/pow`. So that an app can pay
//                                  before sending (and its cover traffic do the same) instead of meeting a 428.
//   POST /v1/boxes/<id>/now        the same write, readable at once instead of after its round (with
//                                  NIGHTMAIL_ROUNDS=on; without rounds every write is). For two devices of one profile
//                                  pairing in front of their user (app `mail::devices`): each step would otherwise wait
//                                  a round. Listed in the news at its round like any other box.
//   GET  /v1/boxes/group/<n>       only with NIGHTMAIL_ROUNDS=on too (404 without it): the group `<n>` of boxes (1 to
//                                  16777215, in decimal), whole: how an app reads a box the news announce, without
//                                  saying which one it wants. Always 200 and GROUP_BYTES bytes (some
//                                  83 KB), for any number: 20 slots, each sealed under its box's id, so that only
//                                  whoever knows an id gets that box's record, or what deleted it; a number no group
//                                  has gives 20 slots of random bytes, as an empty group would (boxes/format.ts:
//                                  the format; boxes/store.ts: which boxes make a group; boxes/news.ts: how a reader
//                                  learns the number). What the server sees is the number.
//   GET  /v1/boxes/<id>            for what no group holds or the news cannot tell: a box that may not be there (a
//                                  writer looking for the next free one, a reader with no news of that stretch), the
//                                  steps of a pairing, a server without rounds.
//                                  200 the record, as stored; 404 not_found (never written, or expired); 410 with
//                                  what deleted it as its body: the tombstone (64 bytes) or the collect secret (32)
//                                  (deleted by its writer or collected by a reader). Past the cap on reads, 428
//                                  (the proof of work; see Limits) and 429 past its paid part, as the next three.
//   POST /v1/boxes/<id>/tombstone  body: the writer's tombstone signature (64 bytes). 200 `{"status":"gone"}`.
//   POST /v1/boxes/<id>/collect    body: the collect secret (32 bytes) a reader of the channel knows.
//                                  200 `{"status":"gone"}`. Both: 404 for a box that is not there, 403 for a
//                                  signature or a secret that is not the box's; a repeat finds it gone (200).
//   GET  /v1/boxes/news            only with NIGHTMAIL_ROUNDS=on too (404 without it): the news of the boxes, the same
//   GET  /v1/boxes/news/<day>      bytes for whoever asks (boxes/news.ts: the format, the tranches and their use).
//   GET  /v1/boxes/round/<n>       only with NIGHTMAIL_ROUNDS=on too: every box of the round that ended at `n` times its
//                                  length, whole, the same bytes for whoever asks (boxes/news.ts, boxes/format.ts):
//                                  what every app downloads after each round, with mail or without. 404 for a round
//                                  not over yet, older than those kept, from before a restart, or too large.
//
// Limits: a cap from everyone on writes (watched by the proof of work, which writes without a stamp always pay), and
// with rounds another on those of one round, of every kind alike: what fits in its file (boxes/news.ts `roundCap`; past
// it, 429 rate_limited with the length of a round); one on reads, one on removals, one on the
// downloads of the news, one on those of the rounds and one on the reads of groups, these five free while they have room and then with the proof of work (admission.ts
// `FreeFirstAdmission`: 428 with a challenge); nothing per client (the server reads no IP) and nothing per box or
// channel (it knows none). A group is 20 times a box: its cap is a twentieth of the boxes' (the same bytes a minute),
// and past it the work asked starts a level higher (GROUP_POW_LEVEL: four times a box's).
//
// **A store that fills up** (the caps alone let anybody fill it in some nine days of cheap work, and a full
// one refuses everybody's mail):
//   - the work of a write without a stamp rises with the fill (admission.ts `levelForFill`): level 2 past a half, 3
//     past three quarters. Below a half it is what an empty store asks;
//   - with the stamps on, the last fifth is only for writes that bring one (STAMPED_ONLY): without a stamp, 507
//     boxes_full from there, whatever the work. A stamp is a day's quota of a registered address, so nobody takes that
//     part with work alone. What goes without one waits then and is tried again by the app (it keeps it, and says so
//     as with a full store): mail past the day's stamps, the channel between the devices of one profile, and a
//     pairing (`/now`). No exception for these: the server cannot tell them from anybody's boxes. Without stamps in
//     the server nobody could use that part, and it is not kept.
// Expired boxes are deleted every `pruneEveryMs`, on requests and from a timer (`startPruning`).
import type { IncomingMessage } from 'node:http';
import { Alarm, GlobalCap, type RateLimit } from '../limits.ts';
import { errorKind, type Logger } from '../log.ts';
import type { PowService } from '../pow.ts';
import type { StampService } from '../stamp/stamps.ts';
import { BOX_COLLECT_SECRET_BYTES, BOX_RECORD_BYTES, BOX_SIGNATURE_BYTES, bindOf, groupAnswer, isSignedRecord, isStampFor, isTombstone } from '../boxes/format.ts';
import type { BoxNews } from '../boxes/news.ts';
import { type BoxStore, MAX_GROUP } from '../boxes/store.ts';
import { STAMP_HEADER } from '../stamp/stamps.ts';
import { type Admission, AdmissionSpent, admitThrough, FreeFirstAdmission, levelForFill, type OpenLimit, PowAdmission, StampAdmission, WRITE_BASE_LEVEL } from './admission.ts';
import { untilDone } from './deliver.ts';
import type { WriteTimes } from './sink.ts';
import { json, NOT_FOUND, rateLimited, type Reply } from './reply.ts';

export type BoxLimits = {
  /** Box writes from everyone, counted once admitted. */
  writes: RateLimit;
  /** Box reads from everyone; past it, with the proof of work (admission.ts `FreeFirstAdmission`). */
  reads: OpenLimit;
  /** Tombstones and collects from everyone; past it, with the proof of work. */
  removals: OpenLimit;
  /** Downloads of the news of the boxes, from everyone; past it, with the proof of work. */
  news: OpenLimit;
  /** Downloads of the boxes of a round, from everyone; past it, with the proof of work. */
  rounds: OpenLimit;
  /** Reads of groups of boxes, from everyone; past it, with the proof of work, from GROUP_POW_LEVEL. */
  groups: OpenLimit;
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
  // With the news, an app only asks for the boxes they announce; without them, 16 a round of 5 minutes.
  reads: { limit: 60_000, windowMs: 60_000, paid: 6000 },
  removals: { limit: 6000, windowMs: 60_000, paid: 600 },
  // As the bulletin of the mailboxes. An app downloads the recent tranche once an hour, and whenever a round's file
  // cannot be had: then all of them do, once a round (30 s): 3000 apps at once, and half as many again paying.
  news: { limit: 6000, windowMs: 60_000, paid: 3000 },
  // One an app and round, for as many apps as the news. A cap of its own: the rounds are asked for all at once, seconds
  // after each ends, and must not use up the news, which are what is left when a round cannot be had. Some 8.4 KB each
  // on a quiet server (50 MB a minute at the cap).
  rounds: { limit: 6000, windowMs: 60_000, paid: 3000 },
  // A group is the bytes of 20 boxes (83 KB): a twentieth of `reads`, the same 250 MB a minute at most. An app asks
  // for one for each box of its own that is in none of the rounds it keeps, mostly at its opening; a store
  // at its cap takes in some 10 boxes a minute.
  groups: { limit: 3000, windowMs: 60_000, paid: 300 },
  stampFailures: { limit: 600, windowMs: HOUR_MS },
  bodyTimeoutMs: 10_000,
  pruneEveryMs: 10 * 60_000,
};

export type BoxRoute =
  | { kind: 'box'; id: string; now?: boolean }
  | { kind: 'tombstone'; id: string }
  | { kind: 'collect'; id: string }
  /** The news of the boxes: the recent tranche, or the one of a UTC day. */
  | { kind: 'news'; day?: number }
  /** Every box of a round. */
  | { kind: 'round'; round: number }
  /** The proof of work a write without a stamp needs now. */
  | { kind: 'pow' }
  /** A group of boxes, whole. */
  | { kind: 'group'; group: number };

/** The least level of the proof of work a read of a group pays past its cap: one above a box's, four times its work. */
export const GROUP_POW_LEVEL = 2;

const POW_PATH = '/v1/boxes/pow';
const BOX_PATH = /^\/v1\/boxes\/([0-9a-f]{64})(\/tombstone|\/collect|\/now)?$/;
const NEWS_PATH = /^\/v1\/boxes\/news(?:\/([1-9][0-9]{0,5}))?$/;
const ROUND_PATH = /^\/v1\/boxes\/round\/([1-9][0-9]{0,10})$/;
const GROUP_PATH = /^\/v1\/boxes\/group\/([1-9][0-9]{0,7})$/;

export function parseBoxRoute(url: string | undefined): BoxRoute | undefined {
  if (url === undefined) return undefined;
  if (url === POW_PATH) return { kind: 'pow' };
  const news = NEWS_PATH.exec(url);
  if (news) return news[1] === undefined ? { kind: 'news' } : { kind: 'news', day: Number(news[1]) };
  const round = ROUND_PATH.exec(url);
  if (round) return { kind: 'round', round: Number(round[1]) };
  const group = GROUP_PATH.exec(url);
  if (group) return Number(group[1]) <= MAX_GROUP ? { kind: 'group', group: Number(group[1]) } : undefined;
  const match = BOX_PATH.exec(url);
  if (!match) return undefined;
  if (match[2] === '/now') return { kind: 'box', id: match[1]!, now: true };
  const kind = match[2] === '/tombstone' ? 'tombstone' : match[2] === '/collect' ? 'collect' : 'box';
  return { kind, id: match[1]! };
}

export type BoxDeps = {
  store: BoxStore;
  /** The news of the boxes (with rounds; default: none, and its paths answer 404 like any unknown one). */
  news?: Pick<BoxNews, 'serve' | 'serveRound' | 'listNow' | 'hasRoom' | 'roundCap'>;
  log: Logger;
  now: () => number;
  /** The mail service's proof of work (the same service deliveries use, a gate of its own). */
  pow: PowService;
  /** Send stamps (absent: off). The same nullifiers as deliveries: a stamp is one envelope or one box. */
  stamps?: StampService;
  limits?: Partial<BoxLimits>;
  /** Other write admissions, instead of the stamp and the proof of work (tests, and the rounds). */
  admissions?: readonly Admission[];
  /** The proof of work of the reads and removals past their caps (default: `pow`; the server gives them one of their own). */
  readPow?: PowService;
  /** Where the time real writes take is noted, for the sink to answer as late (api/sink.ts; default: nowhere). */
  times?: WriteTimes;
};

/** Past this part of `maxBoxes` the operator is told (once an hour): the store is filling up. */
export const BOXES_FILLING = 0.8;

/** Past this part of `maxBoxes` only writes with a stamp are taken, with the stamps on (see the header). */
export const STAMPED_ONLY = 0.8;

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

/** As `exactBody`, but the body is read and dropped, never held: `true` once it is all in. */
export async function dropBody(req: IncomingMessage, length: number, timeoutMs: number): Promise<true | 'bad' | null> {
  const { 'content-type': type, 'content-length': declared, 'transfer-encoding': encoding } = req.headers;
  if (encoding !== undefined || type?.toLowerCase() !== CONTENT_TYPE || declared !== String(length)) return 'bad';
  let received = 0;
  const how = await untilDone(req, timeoutMs, (chunk) => {
    received += chunk.length;
    return received > length ? 'cut' : 'more';
  });
  return how === 'end' && received === length ? true : null;
}

export class Boxes {
  private readonly deps: BoxDeps;
  private readonly limits: BoxLimits;
  private readonly writes: GlobalCap;
  private readonly reads: FreeFirstAdmission;
  private readonly removals: FreeFirstAdmission;
  private readonly newsReads: FreeFirstAdmission;
  private readonly roundReads: FreeFirstAdmission;
  private readonly groupReads: FreeFirstAdmission;
  private readonly admissions: readonly Admission[];
  private readonly powAdmission: PowAdmission;
  private readonly filling: Alarm;
  private readonly roundFull: Alarm;
  private prunedAt = Number.NEGATIVE_INFINITY;

  constructor(deps: BoxDeps) {
    this.deps = deps;
    this.limits = { ...DEFAULT_BOX_LIMITS, ...deps.limits };
    const { writes, reads, removals, news, rounds, groups, stampFailures } = this.limits;
    const readPow = deps.readPow ?? deps.pow;
    this.newsReads = new FreeFirstAdmission(readPow, 'box-news', news, deps.log);
    this.roundReads = new FreeFirstAdmission(readPow, 'box-rounds', rounds, deps.log);
    this.groupReads = new FreeFirstAdmission(readPow, 'box-groups', groups, deps.log, GROUP_POW_LEVEL);
    this.writes = new GlobalCap('box-writes', writes, deps.log);
    this.reads = new FreeFirstAdmission(readPow, 'box-reads', reads, deps.log);
    this.removals = new FreeFirstAdmission(readPow, 'box-removals', removals, deps.log);
    const failures = new GlobalCap('box-stamp-failures', stampFailures, deps.log);
    this.powAdmission = new PowAdmission(deps.pow, 'box-write', [this.writes], { base: WRITE_BASE_LEVEL, floor: () => levelForFill(deps.store.fill()) });
    this.admissions = deps.admissions ?? [
      ...(deps.stamps ? [new StampAdmission(deps.stamps, deps.pow, 'box-stamp', failures, rateLimited({ limit: 1, windowMs: stampFailures.windowMs }))] : []),
      this.powAdmission,
    ];
    this.filling = new Alarm(deps.log, 'boxes-filling', `${Math.round(BOXES_FILLING * 100)} % of the boxes the store holds`);
    this.roundFull = new Alarm(deps.log, 'box-round-writes', `${deps.news?.roundCap.limit ?? 0} per round`);
  }

  /**
   * Deletes the expired boxes, at most once every `pruneEveryMs`: on requests, and from the server's timer
   * (`startPruning`), so that the store's clock ticks also when nobody asks (boxes/store.ts: a clock that jumps).
   */
  prune(time: number): void {
    if (time - this.prunedAt < this.limits.pruneEveryMs) return;
    this.prunedAt = time;
    this.pruneSome(Math.floor(time / 1000));
  }

  /** Prunes every `pruneEveryMs` whatever the requests. Returns the stop function. */
  startPruning(): () => void {
    const timer = setInterval(() => {
      try {
        this.prune(this.deps.now());
      } catch (error) {
        this.deps.log.warn(`boxes: expired boxes could not be deleted (${errorKind(error)})`);
      }
    }, this.limits.pruneEveryMs);
    timer.unref();
    return () => clearInterval(timer);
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
    if (route.kind === 'pow') {
      if (req.method !== 'GET') return methodNotAllowed('GET');
      return json(200, { pow: this.powAdmission.challenge(time) });
    }
    if (route.kind === 'news') return this.common(req, this.newsReads, time, (news) => news.serve(time, route.day));
    if (route.kind === 'round') return this.common(req, this.roundReads, time, (news) => news.serveRound(route.round));
    if (route.kind === 'group') return this.group(req, route.group, time);
    const id = Buffer.from(route.id, 'hex');
    if (route.kind === 'box' && req.method === 'GET' && !route.now) return this.read(req, id, time);
    if (req.method !== 'POST') return methodNotAllowed(route.kind === 'box' && !route.now ? 'GET, POST' : 'POST');
    if (route.kind === 'box') return this.write(req, id, time, route.now === true);
    return this.removals.check(req.headers, time) ?? this.remove(req, id, route.kind);
  }

  /** What the news serve, the same bytes for whoever asks: a tranche, or the boxes of a round. */
  private common(req: IncomingMessage, admission: FreeFirstAdmission, time: number, serve: (news: Pick<BoxNews, 'serve' | 'serveRound'>) => Buffer | undefined): Reply {
    const { news } = this.deps;
    if (!news) return NOT_FOUND;
    if (req.method !== 'GET') return methodNotAllowed('GET');
    const refused = admission.check(req.headers, time);
    if (refused) return refused;
    const body = serve(news);
    return body ? { status: 200, type: CONTENT_TYPE, body } : NOT_FOUND;
  }

  /**
   * A group of boxes, whole: the same answer in size and shape whatever the group holds, and for a number no group
   * has (boxes/format.ts). Only with the news: without them no reader could learn a number.
   */
  private group(req: IncomingMessage, group: number, time: number): Reply {
    if (!this.deps.news) return NOT_FOUND;
    if (req.method !== 'GET') return methodNotAllowed('GET');
    const refused = this.groupReads.check(req.headers, time);
    if (refused) return refused;
    return { status: 200, type: CONTENT_TYPE, body: groupAnswer(this.deps.store.group(group)) };
  }

  private read(req: IncomingMessage, id: Buffer, time: number): Reply {
    const refused = this.reads.check(req.headers, time);
    if (refused) return refused;
    const read = this.deps.store.read(id);
    if (read.kind === 'absent') return NOT_FOUND;
    // Gone, with what deleted it: the reader checks it.
    if (read.kind === 'gone') return read.proof ? { status: 410, type: CONTENT_TYPE, body: Buffer.from(read.proof) } : GONE;
    return { status: 200, type: CONTENT_TYPE, body: read.record };
  }

  /**
   * The body is read first (it is small and of one known length, under a short deadline): an answer sent while the
   * client is still writing could be lost with the connection. Then the admission, then the cap, then the store.
   */
  private async write(req: IncomingMessage, id: Buffer, time: number, readableNow: boolean): Promise<Reply | null> {
    const record = await exactBody(req, BOX_RECORD_BYTES, this.limits.bodyTimeoutMs);
    if (record === null) return null;
    const received = performance.now();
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
    // First, so that what the round has no room for does not use up the hour's.
    const { news } = this.deps;
    if (news && !news.hasRoom()) {
      this.roundFull.raise(now, now + news.roundCap.windowMs);
      ticket.capRefused(now);
      return rateLimited(news.roundCap);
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
    const { store, stamps } = this.deps;
    // The last part of the store is for the writes with a stamp (see the header).
    const kept = ticket.bind === undefined && stamps !== undefined && stamps.mode !== 'off';
    const most = kept ? Math.floor(store.maxBoxes * STAMPED_ONLY) : store.maxBoxes;
    const tellIfFilling = () => {
      if (store.fill() >= BOXES_FILLING) this.filling.raise(now, now + HOUR_MS);
    };
    try {
      const written = store.write(id, record, Math.floor(now / 1000), ticket.claim, readableNow, most);
      if (written === 'exists') return notStored(EXISTS, true);
      if (written === 'full') {
        tellIfFilling();
        return notStored(FULL, true);
      }
    } catch (error) {
      if (error instanceof AdmissionSpent) return notStored(error.reply, false);
      throw error;
    }
    // One to be read before its round is listed in the news at once as well (boxes/news.ts).
    if (readableNow) news?.listNow(id);
    tellIfFilling();
    this.deps.times?.note('box', req.headers[STAMP_HEADER] !== undefined, performance.now() - received);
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
    const removed = kind === 'tombstone' ? this.deps.store.tombstone(id, body) : this.deps.store.collect(id, body);
    return removed === 'gone' ? GONE_NOW : removed === 'absent' ? NOT_FOUND : FORBIDDEN;
  }
}
