// Mailbox API responses: fixed bodies with no details, sent under a deadline on a connection that closes.
import type { ServerResponse } from 'node:http';
import type { RateLimit } from '../limits.ts';

/** A response; `release` is called once it is fully sent or cut off (frees its slot). */
export type Reply = { status: number; type: string; body: Uint8Array; headers?: Record<string, string>; release?: () => void };

export const json = (status: number, value: unknown, headers?: Record<string, string>): Reply =>
  ({ status, type: 'application/json', body: Buffer.from(JSON.stringify(value), 'utf8'), ...(headers && { headers }) });

// Errors shared by every route: fixed body, no details.
export const NOT_FOUND = json(404, { error: 'not_found' });
export const BUSY = json(429, { error: 'busy' }, { 'Retry-After': '1' });
export const INTERNAL_ERROR = json(500, { error: 'internal' });
export const rateLimited = (limit: RateLimit): Reply =>
  json(429, { error: 'rate_limited' }, { 'Retry-After': String(Math.ceil(limit.windowMs / 1000)) });

/** A client has this long, and what the body takes at this pace, to receive an answer; never over the route's own deadline. */
const SEND_GRACE_MS = 30_000;
const SEND_BYTES_PER_S = 10 * 1024;
/** What is left of a request answered before its body was all in is discarded for this long before closing. */
const DISCARD_MS = 1000;

/**
 * The deadline to send `length` bytes, `mostMs` at most: in proportion to the body, so that a place to send
 * something small is not held for as long as one to send two megabytes. The largest keep `mostMs`: with 120 s, 2 MiB
 * go down at 18 KB/s, and 256 KiB (some 56 s) at 5 KB/s, far under what Tor gives.
 */
export const sendDeadlineMs = (length: number, mostMs: number): number =>
  Math.min(mostMs, SEND_GRACE_MS + Math.ceil((length * 1000) / SEND_BYTES_PER_S));

/**
 * Sends the response under an absolute deadline (`sendDeadlineMs`, `timeoutMs` at most). The slot is freed exactly once: on finish or cut-off
 * (`'close'`), or when the deadline fires in case `'close'` is never emitted.
 */
export function send(res: ServerResponse, reply: Reply, timeoutMs: number): void {
  let done = false;
  const finish = () => {
    if (done) return;
    done = true;
    clearTimeout(deadline);
    reply.release?.();
  };
  const deadline = setTimeout(() => {
    res.destroy();
    finish();
  }, sendDeadlineMs(reply.body.length, timeoutMs));
  deadline.unref();
  res.once('close', finish);
  res.writeHead(reply.status, {
    'Content-Type': reply.type,
    'Content-Length': reply.body.length,
    'Cache-Control': 'no-store',
    'X-Content-Type-Options': 'nosniff',
    Connection: 'close',
    ...reply.headers,
  });
  const req = res.req;
  if (req.complete || req.destroyed) return void res.end(reply.body);
  // Closing with unread data resets the connection, and the client may never read the reply.
  res.write(reply.body);
  const end = () => res.end();
  const discard = setTimeout(end, DISCARD_MS);
  discard.unref();
  res.once('close', () => clearTimeout(discard));
  req.once('end', end).resume();
}
