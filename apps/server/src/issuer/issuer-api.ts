// Issuer API, separate from the Mailbox API (own port and lifecycle):
//
//   POST /v1/bono/free    {id, captchaToken}              free plan after CAPTCHA (simulated in the MVP)
//   POST /v1/bono/fiat    {id, cardToken}                 simulated paid plan (Night Plus, no period). Clients from
//                                                         before still send period = monthly | annual: accepted, ignored
//   POST /v1/bono/status  {id}                            receipt and state of a request
//
// The id never goes in the URL, where proxy logs would pair it with the IP.
// Order: validate -> known id (same receipt, skips CAPTCHA and limits; other plan: 409) -> proof of work, when the
// plan's gate asks one (428 with a challenge; the app solves it and repeats with the NightMail-PoW header, pow.ts)
// -> too many pending (503, so no receipt is signed that the payer cannot honor in time; gives the work back)
// -> CAPTCHA/card (checks.ts; an asynchronous check holds one of a few check slots) -> rate limits -> create.
// The paid plan can be switched off (`paidPlan`: 402 payment_unavailable before anything else),
// which is the default outside the local network while the card check is a public word, and the free plan can ask a
// fixed proof of work of its own on top of the load-driven one (`freePowLevel`).
// A failed request is not "known": a new POST goes through CAPTCHA and limits again.
// The limits are caps shared by every client: the server never reads client addresses (through the onion service
// every client is tor itself). Per bono, the id is the key: asking again for a known id costs no quota. A refusal by
// a full cap raises the operator's alarm (limits.ts). Errors have a fixed body.
// Requests that lead nowhere (an unreadable or malformed body, the status of an unknown id, a failed CAPTCHA or card)
// count against the `all` cap once the body is read; past it they get 429. Nothing else counts against it: an id
// is 32 random bytes, so junk can never touch the status of a real request, and new sign-ups have their own caps and
// proof of work. Junk can then no longer stop an app from following the plan it is waiting for.
import http, { type IncomingMessage, type ServerResponse } from 'node:http';
import { GlobalCap, type RateLimit } from '../limits.ts';
import type { Logger } from '../log.ts';
import { POW_OFF, POW_HEADER, type PowGate, type PowProof, powRequiredBody, PowService } from '../pow.ts';
import { Slots } from '../limits.ts';
import type { SignupChecks } from './checks.ts';
import { fail, json, readJsonObject, type Reply, respond } from './http.ts';
import type { Issuer } from './issuer.ts';
import type { IssuePlan } from './payer-client.ts';
import type { ReceiptSigner } from './receipt.ts';
import type { BonoRequest } from './store.ts';

/** Limits. The defaults are provisional. */
export type IssuerLimits = {
  /**
   * Requests to a real route that lead nowhere (unreadable or malformed body, unknown id, failed CAPTCHA or card),
   * from everyone, counted once the body is read; past it those get 429. A known id and new sign-ups never count.
   */
  all: RateLimit;
  /** Free-plan sign-ups from everyone. */
  free: RateLimit;
  /** Paid-plan sign-ups from everyone (separate counter, since the demo token is public). */
  paid: RateLimit;
  /** Sign-ups (free and paid) from everyone: bounds DUST spending. */
  global: RateLimit;
  /** With this many pending (queued + retrying), new sign-ups get 503 busy. */
  maxPending: number;
  /** retryAfterS for that 503. */
  busyRetryAfterS: number;
  maxConnections: number;
  maxBodyBytes: number;
  responseTimeoutMs: number;
  /** CAPTCHA or payment checks waiting at once (only asynchronous ones hold a slot); past it, 503 busy. */
  checkSlots: number;
};

export const DEFAULT_ISSUER_LIMITS: IssuerLimits = {
  // Five times the old per-IP limit (600 a minute): an app polls a pending request every few seconds.
  all: { limit: 3000, windowMs: 60_000 },
  // Ten times the old per-IP limits (3 an hour each), and together below the total: one kind of plan cannot use the
  // whole hour, so a flood of free sign-ups still leaves room for paid ones and the other way round.
  free: { limit: 30, windowMs: 3_600_000 },
  paid: { limit: 30, windowMs: 3_600_000 },
  global: { limit: 100, windowMs: 3_600_000 },
  maxPending: 100,
  busyRetryAfterS: 300,
  maxConnections: 256,
  maxBodyBytes: 4096,
  responseTimeoutMs: 30_000,
  checkSlots: 16,
};

export type IssuerApiDeps = {
  issuer: Pick<Issuer, 'submit' | 'lookup' | 'pendingCount'>;
  /** Ed25519 public key and contract of the receipts. */
  signer: Pick<ReceiptSigner, 'publicKey' | 'contract'>;
  /** CAPTCHA and card checks (simulated in the MVP: checks.ts). */
  checks: SignupChecks;
  /** Whether the paid plan can be had (default: yes). Off: 402 payment_unavailable. */
  paidPlan?: boolean;
  /** Lowest proof-of-work level a free sign-up must always bring (default 0; never above the operator's maximum). */
  freePowLevel?: number;
  log: Logger;
  limits?: Partial<IssuerLimits>;
  now?: () => number;
  /** The issuer's proof of work (default: off; the server's start passes the operator's). */
  pow?: PowService;
};

type RouteKind = 'free' | 'fiat' | 'status';
type Signup = { plan: IssuePlan; id: string; token: string };

const ID_RE = /^[0-9a-f]{64}$/;
/** The `period` that clients from before Night Plus still send on `fiat` (validated, then ignored). */
const LEGACY_PERIODS: readonly string[] = ['monthly', 'annual'];
const ROUTES = new Map<string, RouteKind>([
  ['/v1/bono/free', 'free'], ['/v1/bono/fiat', 'fiat'], ['/v1/bono/status', 'status'],
]);

export const parseRoute = (url: string | undefined): RouteKind | undefined => ROUTES.get(url ?? '');

const NOT_FOUND = fail(404, 'not_found');
const BAD_REQUEST = fail(400, 'bad_request');
const CONFLICT = fail(409, 'id_conflict');
const PAYMENT_UNAVAILABLE = fail(402, 'payment_unavailable');
const CHECKS_BUSY = json(503, { error: 'busy', retryAfterS: 30 }, { 'Retry-After': '30' });
const METHOD_NOT_ALLOWED = fail(405, 'method_not_allowed', { Allow: 'POST' });
const rateLimited = (limit: RateLimit) => fail(429, 'rate_limited', { 'Retry-After': String(Math.ceil(limit.windowMs / 1000)) });

const hasExactly = (value: Record<string, unknown>, keys: string[]) =>
  Object.keys(value).length === keys.length && keys.every((k) => typeof value[k] === 'string');

/** Sign-up fields, or undefined if any field is extra, missing or invalid. */
function parseSignup(kind: 'free' | 'fiat', body: Record<string, unknown>): Signup | undefined {
  const free = kind === 'free';
  const legacy = !free && 'period' in body;
  const keys = free ? ['id', 'captchaToken'] : legacy ? ['id', 'cardToken', 'period'] : ['id', 'cardToken'];
  if (!hasExactly(body, keys)) return undefined;
  const id = body['id'] as string;
  if (!ID_RE.test(id) || (legacy && !LEGACY_PERIODS.includes(body['period'] as string))) return undefined;
  return { plan: free ? 'free' : 'paid', id, token: body[free ? 'captchaToken' : 'cardToken'] as string };
}

class IssuerApi {
  private readonly deps: IssuerApiDeps;
  private readonly limits: IssuerLimits;
  private readonly now: () => number;
  private readonly all: GlobalCap;
  private readonly perPlan: Record<IssuePlan, { cap: GlobalCap; limit: RateLimit }>;
  private readonly global: GlobalCap;
  private readonly pow: PowService;
  private readonly gates: Record<IssuePlan, PowGate>;
  private readonly checkSlots: Slots;

  constructor(deps: IssuerApiDeps) {
    this.deps = deps;
    this.limits = { ...DEFAULT_ISSUER_LIMITS, ...deps.limits };
    this.now = deps.now ?? Date.now;
    const { log } = deps;
    this.all = new GlobalCap('issuer-requests', this.limits.all, log);
    const plan = (name: string, limit: RateLimit) => ({ cap: new GlobalCap(name, limit, log), limit });
    this.perPlan = { free: plan('issuer-free-signups', this.limits.free), paid: plan('issuer-paid-signups', this.limits.paid) };
    this.global = new GlobalCap('issuer-signups', this.limits.global, log);
    this.pow = deps.pow ?? new PowService('issuer', POW_OFF, log);
    // Each plan watches its own cap and the total: a flood of free sign-ups does not make buying harder.
    const freeFloor = deps.freePowLevel ?? 0;
    this.gates = {
      free: this.pow.gate('bono-free', [this.perPlan.free.cap, this.global], { floor: () => freeFloor }),
      paid: this.pow.gate('bono-paid', [this.perPlan.paid.cap, this.global]),
    };
    this.checkSlots = new Slots(this.limits.checkSlots);
  }

  /** 428 with a challenge, 503 busy (memory of used work full), or undefined (go on; the proof, if needed, spent). */
  private work(plan: IssuePlan, proof: PowProof | null, time: number): Reply | undefined {
    const gate = this.gates[plan];
    const admission = gate.admit(proof, time);
    if (admission === 'ok') return undefined;
    if (admission === 'required') return json(428, powRequiredBody(gate.challenge(time)));
    return json(503, { error: 'busy', retryAfterS: 30 }, { 'Retry-After': '30' });
  }

  private receipt(request: BonoRequest): Reply {
    const { publicKey, contract } = this.deps.signer;
    return json(200, {
      id: request.id, plan: request.plan, state: request.state,
      receipt: {
        contract, period: request.period ?? 'none', insertBy: request.insertBy,
        signature: request.signature.toString('hex'), publicKey: publicKey.toString('hex'),
      },
    });
  }

  /** What is known about the id: its receipt, 409 for the other plan, or undefined (unknown or failed: continue sign-up). */
  private known(signup: Signup): Reply | undefined {
    const existing = this.deps.issuer.lookup(signup.id);
    if (!existing) return undefined;
    if (existing.plan !== signup.plan) return CONFLICT;
    return existing.state === 'failed' ? undefined : this.receipt(existing);
  }

  /** 503 when so many requests are pending that the payer couldn't meet a new receipt's deadline. */
  private busy(): Reply | undefined {
    if (this.deps.issuer.pendingCount() < this.limits.maxPending) return undefined;
    const retryAfterS = this.limits.busyRetryAfterS;
    return json(503, { error: 'busy', retryAfterS }, { 'Retry-After': String(retryAfterS) });
  }

  /**
   * The CAPTCHA or card check: undefined if it passed, its refusal (to count as a miss) or `busy` with every check
   * slot taken. A check that throws is a refusal (its error is not logged: it might carry the token).
   */
  private async unpaid(signup: Signup): Promise<Reply | 'busy' | undefined> {
    const { checks } = this.deps;
    const failed = signup.plan === 'free' ? fail(403, 'captcha_failed') : fail(402, 'payment_failed');
    let answer: boolean | Promise<boolean>;
    try {
      answer = signup.plan === 'free' ? checks.captcha(signup.token) : checks.card(signup.token);
    } catch {
      return failed;
    }
    if (typeof answer === 'boolean') return answer ? undefined : failed;
    if (!this.checkSlots.tryAcquire()) {
      answer.catch(() => {});
      return 'busy';
    }
    try {
      return (await answer) === true ? undefined : failed;
    } catch {
      return failed;
    } finally {
      this.checkSlots.release();
    }
  }

  /**
   * Charges the sign-up against the total and its plan's cap. A refusal consumes no quota; refusing a request that
   * brought its work tells the plan's gate (it may go up).
   */
  private admit(plan: IssuePlan, proof: PowProof | null, time: number): Reply | undefined {
    const perPlan = this.perPlan[plan];
    const refused = (reply: Reply) => {
      if (proof?.spent) this.gates[plan].paidRefused(time);
      return reply;
    };
    if (!this.global.allows(time)) return refused(rateLimited(this.limits.global));
    if (!perPlan.cap.allows(time)) return refused(rateLimited(perPlan.limit));
    this.global.hit(time);
    perPlan.cap.hit(time);
    return undefined;
  }

  /** A request that led nowhere: its answer, or 429 once too many did (see `all`). */
  private miss(reply: Reply, time: number): Reply {
    return this.all.hit(time) ? reply : rateLimited(this.limits.all);
  }

  private async signup(kind: 'free' | 'fiat', body: Record<string, unknown>, powHeader: string | string[] | undefined, time: number): Promise<Reply> {
    const signup = parseSignup(kind, body);
    if (!signup) return this.miss(BAD_REQUEST, time);
    if (signup.plan === 'paid' && this.deps.paidPlan === false) return this.miss(PAYMENT_UNAVAILABLE, time);
    const known = this.known(signup);
    if (known) return known; // a retry of an admitted id does no work
    const proof = this.pow.check(powHeader, time);
    const work = this.work(signup.plan, proof, time);
    if (work) return work;
    const busy = this.busy();
    if (busy) {
      this.pow.refund(proof); // a full queue is not the client's fault
      return busy;
    }
    const unpaid = await this.unpaid(signup);
    if (unpaid === 'busy') {
      this.pow.refund(proof); // not the client's fault either
      return CHECKS_BUSY;
    }
    if (unpaid) return this.miss(unpaid, time);
    // An asynchronous check let other requests run: the same id may have been admitted meanwhile.
    const meanwhile = this.known(signup);
    if (meanwhile) {
      this.pow.refund(proof);
      return meanwhile;
    }
    const reply = this.admit(signup.plan, proof, time);
    if (reply) return reply;
    const result = this.deps.issuer.submit(signup.id, signup.plan, null);
    return result.ok ? this.receipt(result.request) : CONFLICT;
  }

  private status(body: Record<string, unknown>, time: number): Reply {
    if (!hasExactly(body, ['id']) || !ID_RE.test(body['id'] as string)) return this.miss(BAD_REQUEST, time);
    const request = this.deps.issuer.lookup(body['id'] as string);
    return request ? this.receipt(request) : this.miss(NOT_FOUND, time);
  }

  private route(req: IncomingMessage): Promise<Reply> | Reply {
    const time = this.now();
    const kind = parseRoute(req.url);
    if (!kind) return NOT_FOUND;
    if (req.method !== 'POST') return METHOD_NOT_ALLOWED;
    return this.dispatch(req, kind, time);
  }

  /** The body is small (`maxBodyBytes`) and has a deadline; the server caps its connections. */
  private async dispatch(req: IncomingMessage, kind: RouteKind, time: number): Promise<Reply> {
    const body = await readJsonObject(req, this.limits.maxBodyBytes);
    if (!body.ok) return this.miss(body.reply, time);
    return kind === 'status' ? this.status(body.value, time) : this.signup(kind, body.value, req.headers[POW_HEADER], time);
  }

  handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
    return respond(res, async () => this.route(req), { label: 'issuer-api', log: this.deps.log, timeoutMs: this.limits.responseTimeoutMs });
  }
}

export function createIssuerApi(deps: IssuerApiDeps): (req: IncomingMessage, res: ServerResponse) => Promise<void> {
  const api = new IssuerApi(deps);
  return (req, res) => api.handle(req, res);
}

/** Issuer HTTP server; the caller does `listen(port, '127.0.0.1')`. */
export function createIssuerServer(deps: IssuerApiDeps): http.Server {
  const server = http.createServer(
    { maxHeaderSize: 8192, headersTimeout: 5000, requestTimeout: 10_000, keepAliveTimeout: 5000, connectionsCheckingInterval: 1000 },
    createIssuerApi(deps),
  );
  server.maxConnections = deps.limits?.maxConnections ?? DEFAULT_ISSUER_LIMITS.maxConnections;
  return server;
}
