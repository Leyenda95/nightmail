// The sink (NIGHTMAIL_ROUNDS=on): where the apps' cover traffic goes, dropped without a trace.
//
// An app with the private boxes on keeps writing at a steady pace, busy or not: each moment of its pace carries a
// real box write if one waits, and otherwise a fake one (app `mail::cover`). The fake ones are an envelope delivery or
// a box write like any other, of the same size and with the same headers, sent on a Tor circuit of their own, to a
// reserved name nobody's mailbox or box can have:
//
//   POST /v1/box/<SINK>/deliver    an envelope (version and suite 0x02 0x01, a length of the table up to the small
//                                  uploads' size): 200 `{"status":"delivered"}`, as a stored delivery.
//   POST /v1/boxes/<SINK>          a box record (exactly BOX_RECORD_BYTES; only with NIGHTMAIL_BOXES=on): 200
//                                  `{"status":"stored"}`, as a stored box.
//
// `<SINK>` is 64 zeros. From outside (the network, the Tor relays) a fake write cannot be told from a real one: same
// size, same answer, same circuit rule. The server knows it (it has to, to drop it): this hides activity from whoever
// watches the user's connection, not from the operator, who can always tell the sink's requests apart.
//
// Nothing is kept: no row, no counter per anything, no log line (not even in debug). Of the headers only whether a
// stamp header is there is looked at (a fake stamp is never checked: it costs no proof check). The body is read whole
// under the deadline an upload of its length has, and dropped; a cap from everyone bounds the work (past it, the same
// 429 as a delivery).
//
// **As late as a real one**: a real write takes some milliseconds between its last byte and its answer
// (the stamp checked, the row written with fsync), a dropped one none, and whoever watches the connection could tell
// them apart by that over many samples. So the sink waits, after the body, as long as one of the last real writes of
// the same kind took (`WriteTimes`: a delivery or a box, with a stamp header or without), drawn at random.
import { randomInt } from 'node:crypto';
import type { IncomingMessage } from 'node:http';
import { ENVELOPE_LENGTH_OVER_BUCKET, ENVELOPE_V2_SUITE, ENVELOPE_V2_VERSION } from '@nightmail/core-ts';
import { BOX_RECORD_BYTES } from '../boxes/format.ts';
import { GlobalCap, type RateLimit } from '../limits.ts';
import type { Logger } from '../log.ts';
import { STAMP_HEADER } from '../stamp/stamps.ts';
import { bodyDeadlineMs, DEFAULT_DELIVER_LIMITS, isEnvelopeLength, untilDone } from './deliver.ts';
import { json, rateLimited, type Reply } from './reply.ts';

/** The reserved mailbox / box name of the sink: 32 zero bytes, in hex. */
export const SINK_HEX = '00'.repeat(32);

export type WriteKind = 'deliver' | 'box';

/** Real writes noted of each kind: the last ones, so the times follow the server's load. */
const TIMES_KEPT = 64;
/** The longest wait the sink takes (a write that took longer was held by something else). */
const MAX_WAIT_MS = 1000;

/**
 * How long the last real writes took between their last byte and their answer, per kind and per whether they brought
 * a stamp header. Only durations, in memory: nothing of which write, nor when.
 */
export class WriteTimes {
  private readonly kept = new Map<string, number[]>();
  private readonly next = new Map<string, number>();

  note(kind: WriteKind, stamped: boolean, ms: number): void {
    if (!(ms >= 0)) return;
    const key = `${kind}:${stamped}`;
    const times = this.kept.get(key) ?? [];
    const at = this.next.get(key) ?? 0;
    times[at] = Math.min(ms, MAX_WAIT_MS);
    this.kept.set(key, times);
    this.next.set(key, (at + 1) % TIMES_KEPT);
  }

  /** One of the times noted for that kind, at random; 0 while none is. */
  pick(kind: WriteKind, stamped: boolean): number {
    const times = this.kept.get(`${kind}:${stamped}`);
    return times && times.length > 0 ? times[randomInt(times.length)]! : 0;
  }
}

export type SinkLimits = {
  /** Fake writes from everyone (an app sends about one a minute). */
  writes: RateLimit;
  /** Largest fake envelope taken: the small uploads' size (the app's are the smallest envelope, 4158 bytes). */
  maxEnvelopeBytes: number;
};

export const DEFAULT_SINK_LIMITS: SinkLimits = {
  // A thousand apps at one a minute, with room to spare. Provisional.
  writes: { limit: 120_000, windowMs: 3_600_000 },
  maxEnvelopeBytes: ENVELOPE_LENGTH_OVER_BUCKET + 64 * 1024,
};

// The answers of a stored delivery and a stored box (deliver.ts, boxes.ts), byte for byte.
const DELIVERED = json(200, { status: 'delivered' });
const STORED = json(200, { status: 'stored' });
const BAD_REQUEST = json(400, { error: 'bad_request' });

const CONTENT_TYPE = 'application/octet-stream';
const CONTENT_LENGTH = /^[1-9][0-9]{0,9}$/;

function declared(req: IncomingMessage): number | undefined {
  const { 'content-type': type, 'content-length': length, 'transfer-encoding': encoding } = req.headers;
  if (encoding !== undefined || type?.toLowerCase() !== CONTENT_TYPE) return undefined;
  return length !== undefined && CONTENT_LENGTH.test(length) ? Number(length) : undefined;
}

export class Sink {
  private readonly limits: SinkLimits;
  private readonly writes: GlobalCap;
  private readonly times: WriteTimes | undefined;

  /** `times`: what real writes take, to answer as late (default: none, and the sink answers at once). */
  constructor(log: Pick<Logger, 'warn'>, limits: Partial<SinkLimits> = {}, times?: WriteTimes) {
    this.limits = { ...DEFAULT_SINK_LIMITS, ...limits };
    this.times = times;
    // Its only trace: the operator's alarm when everyone together goes past the cap (no count is kept otherwise).
    this.writes = new GlobalCap('sink-writes', this.limits.writes, log);
  }

  /** Reads `length` bytes and drops them; `first` checks the first two. The reply once it is all in (null: cut). */
  private async swallow(req: IncomingMessage, length: number, reply: Reply, first?: (a: number, b: number) => boolean): Promise<Reply | null> {
    let received = 0;
    let head: number[] = [];
    let bad = false;
    const how = await untilDone(req, bodyDeadlineMs(DEFAULT_DELIVER_LIMITS, length), (chunk) => {
      if (received + chunk.length > length) return 'cut';
      if (first && head.length < 2) {
        head = [...head, ...chunk.subarray(0, 2 - head.length)];
        if (head.length === 2 && !first(head[0]!, head[1]!)) {
          bad = true;
          return 'answer';
        }
      }
      received += chunk.length;
      return 'more';
    });
    if (bad) return BAD_REQUEST;
    return how === 'end' && received === length ? reply : null;
  }

  /** `reply` once as long as a real write of that kind would take has passed (nothing for a cut body). */
  private async late(req: IncomingMessage, kind: WriteKind, swallowed: Promise<Reply | null>): Promise<Reply | null> {
    const reply = await swallowed;
    if (reply === null || reply.status !== 200) return reply;
    const wait = this.times?.pick(kind, req.headers[STAMP_HEADER] !== undefined) ?? 0;
    if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait).unref());
    return reply;
  }

  /** `POST /v1/box/<SINK>/deliver`. */
  deliver(req: IncomingMessage, time: number): Reply | Promise<Reply | null> {
    const length = declared(req);
    if (length === undefined || length > this.limits.maxEnvelopeBytes || !isEnvelopeLength(length)) return BAD_REQUEST;
    if (!this.writes.hit(time)) return rateLimited(this.limits.writes);
    return this.late(req, 'deliver', this.swallow(req, length, DELIVERED, (a, b) => a === ENVELOPE_V2_VERSION && b === ENVELOPE_V2_SUITE));
  }

  /** `POST /v1/boxes/<SINK>`. */
  box(req: IncomingMessage, time: number): Reply | Promise<Reply | null> {
    if (declared(req) !== BOX_RECORD_BYTES) return BAD_REQUEST;
    if (!this.writes.hit(time)) return rateLimited(this.limits.writes);
    return this.late(req, 'box', this.swallow(req, BOX_RECORD_BYTES, STORED));
  }
}
