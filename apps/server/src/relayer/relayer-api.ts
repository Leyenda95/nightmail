// Public relayer API, on its own port, separate from the Mailbox and Issuer APIs:
//
//   POST /v1/relay         {tx}       -> 202 {ticket}   (tx: the proved transaction without its fee, lowercase hex:
//                                                        unsealed for registerMailbox/createAlias, sealed for buyBono,
//                                                        either for the test token's mint; up to 64 KiB for a purchase,
//                                                        32 KiB otherwise)
//   POST /v1/relay/status  {ticket}   -> 200 {state: 'queued'} | {state: 'done', outcome, ...} | 404 {error: 'not-found'}
//     outcome: included | rejected | unknown | failed | refused | busy | expired (never sent; prove again)
//   428 {error: 'pow_required', pow: {v, seed, effort, ttlS}}: under heavy use, solve it (pow.ts) and send the same
//   request again with the NightMail-PoW header
//
// Asynchronous because the payer queue can take minutes and proxies cut at ~60 s. The ticket never goes in the
// URL. 409 means the same intent is already in progress with other bytes. Client addresses are never read: every
// limit is a cap shared by every client (relayer.ts). Requests that lead nowhere (an unreadable or malformed body,
// an unknown ticket) count against the `all` cap once the body is read; past it they get 429. Nothing else counts
// against it: a ticket is 16 random bytes, so junk can never touch the status of a real relay, and submissions have
// their own caps and proof of work (relayer.ts, counted before deserializing). Junk can then no longer stop an app
// from following the address it is creating.
import http, { type IncomingMessage, type ServerResponse } from 'node:http';
import { fail, json, readJsonObject, type Reply, respond } from '../issuer/http.ts';
import { GlobalCap, type RateLimit } from '../limits.ts';
import type { Logger } from '../log.ts';
import { POW_HEADER, powRequiredBody } from '../pow.ts';
import { MAX_TX_BYTES, type Relayer, type SubmitResult } from './relayer.ts';

export type RelayerApiLimits = {
  /**
   * Requests to a real route that lead nowhere (unreadable or malformed body, unknown ticket), from everyone, counted
   * once the body is read; past it those get 429. A known ticket and submissions never count.
   */
  all: RateLimit;
  maxConnections: number;
  /** Hex of a MAX_TX_BYTES transaction (twice the length) plus the JSON around it. */
  maxBodyBytes: number;
  responseTimeoutMs: number;
};

export const DEFAULT_RELAYER_API_LIMITS: RelayerApiLimits = {
  // Five times the old per-IP limit (600 a minute): an app polls its ticket every few seconds while it waits.
  all: { limit: 3000, windowMs: 60_000 },
  maxConnections: 256,
  maxBodyBytes: MAX_TX_BYTES * 2 + 1024,
  responseTimeoutMs: 30_000,
};

export type RelayerApiDeps = {
  relayer: Pick<Relayer, 'submit' | 'status'>;
  log: Logger;
  limits?: Partial<RelayerApiLimits>;
  now?: () => number;
};

type RouteKind = 'submit' | 'status';

const ROUTES = new Map<string, RouteKind>([['/v1/relay', 'submit'], ['/v1/relay/status', 'status']]);
const TICKET_RE = /^[0-9a-f]{32}$/;

const NOT_FOUND = fail(404, 'not_found');
const TICKET_NOT_FOUND = fail(404, 'not-found');
const BAD_REQUEST = fail(400, 'bad_request');
const METHOD_NOT_ALLOWED = fail(405, 'method_not_allowed', { Allow: 'POST' });

/** `limit: 'mint'` (only the test-token cap): the client holds back only its mints, not its other relays. */
const retryReply = (status: number, error: string, retryAfterS: number, limit?: 'mint') =>
  json(status, { error, retryAfterS, ...(limit && { limit }) }, { 'Retry-After': String(retryAfterS) });

/** The body has exactly this one field, and it is a string. */
const onlyString = (body: Record<string, unknown>, key: string): string | undefined =>
  Object.keys(body).length === 1 && typeof body[key] === 'string' ? (body[key] as string) : undefined;

function submitReply(result: SubmitResult): Reply {
  if ('ticket' in result) return json(202, result);
  switch (result.error) {
    case 'bad-request': return BAD_REQUEST;
    case 'invalid-tx': return fail(422, 'invalid-tx');
    case 'duplicate': return fail(409, 'duplicate');
    case 'not-relayable': return json(422, result);
    case 'rate-limited': return retryReply(429, 'rate-limited', result.retryAfterS, result.limit);
    case 'busy': return retryReply(503, 'busy', result.retryAfterS);
    case 'pow-required': return json(428, powRequiredBody(result.pow));
  }
}

class RelayerApi {
  private readonly deps: RelayerApiDeps;
  private readonly limits: RelayerApiLimits;
  private readonly now: () => number;
  private readonly all: GlobalCap;

  constructor(deps: RelayerApiDeps) {
    this.deps = deps;
    this.limits = { ...DEFAULT_RELAYER_API_LIMITS, ...deps.limits };
    this.now = deps.now ?? Date.now;
    this.all = new GlobalCap('relayer-requests', this.limits.all, deps.log);
  }

  /** A request that led nowhere: its answer, or 429 once too many did (see `all`). */
  private miss(reply: Reply): Reply {
    if (this.all.hit(this.now())) return reply;
    this.deps.log.info('relayer: refused, rate-limited (requests that lead nowhere)');
    return retryReply(429, 'rate-limited', Math.ceil(this.limits.all.windowMs / 1000));
  }

  private submit(body: Record<string, unknown>, powHeader: string | string[] | undefined): Reply {
    const tx = onlyString(body, 'tx');
    if (tx === undefined) {
      this.deps.log.info('relayer: refused, bad-request (body)');
      return this.miss(BAD_REQUEST);
    }
    const result = this.deps.relayer.submit(tx, powHeader); // the relayer logs its refusals
    return 'error' in result && result.error === 'bad-request' ? this.miss(BAD_REQUEST) : submitReply(result);
  }

  private status(body: Record<string, unknown>): Reply {
    const ticket = onlyString(body, 'ticket');
    if (ticket === undefined || !TICKET_RE.test(ticket)) return this.miss(BAD_REQUEST);
    const status = this.deps.relayer.status(ticket);
    return status ? json(200, status) : this.miss(TICKET_NOT_FOUND);
  }

  /** The body is bounded (`maxBodyBytes`) and has a deadline; the server caps its connections. */
  private async dispatch(req: IncomingMessage, kind: RouteKind): Promise<Reply> {
    const body = await readJsonObject(req, this.limits.maxBodyBytes);
    if (!body.ok && kind === 'submit') this.deps.log.info(`relayer: refused, unreadable body (HTTP ${body.reply.status})`);
    if (!body.ok) return this.miss(body.reply);
    return kind === 'status' ? this.status(body.value) : this.submit(body.value, req.headers[POW_HEADER]);
  }

  private async route(req: IncomingMessage): Promise<Reply> {
    const kind = ROUTES.get(req.url ?? '');
    if (!kind) return NOT_FOUND;
    if (req.method !== 'POST') return METHOD_NOT_ALLOWED;
    return this.dispatch(req, kind);
  }

  handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
    return respond(res, async () => this.route(req), { label: 'relayer-api', log: this.deps.log, timeoutMs: this.limits.responseTimeoutMs });
  }
}

export function createRelayerApi(deps: RelayerApiDeps): (req: IncomingMessage, res: ServerResponse) => Promise<void> {
  const api = new RelayerApi(deps);
  return (req, res) => api.handle(req, res);
}

/** Relayer HTTP server; the caller does `listen(port, '127.0.0.1')`. */
export function createRelayerServer(deps: RelayerApiDeps): http.Server {
  const server = http.createServer(
    { maxHeaderSize: 8192, headersTimeout: 5000, requestTimeout: 30_000, keepAliveTimeout: 5000, connectionsCheckingInterval: 1000 },
    createRelayerApi(deps),
  );
  server.maxConnections = deps.limits?.maxConnections ?? DEFAULT_RELAYER_API_LIMITS.maxConnections;
  return server;
}
