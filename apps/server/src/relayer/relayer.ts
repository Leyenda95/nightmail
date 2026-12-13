// Public relayer: checks only a transaction's structure (the node checks proof and execution for free),
// queues it under a ticket the client polls, and forwards it to the local payer as soon as a slot is free
// (at most `maxInFlight` at once). There is no added delay: mailbox creation waits on chain time, and every
// second here would add to it.
//
// Abuse: every limit is a cap shared by every client (the server never reads client addresses: through the onion
// service every client is tor itself), and reaching one raises the operator's alarm (limits.ts). Attempts are
// counted before deserializing, the expensive step. Node rejections cost the sender nothing, so each one refunds
// the accepted quota but counts in a cap of its own (`rejected`) and raises the proof of work, like a cap refusing a
// request that did its work.
// The two caps that junk can fill, attempts and rejections, never close the service (100
// transactions the node rejects used to leave the relayer busy for everyone for the rest of the hour): while either
// is full, every new submission must bring the proof of work at the operator's maximum level, and one that does goes
// on without counting in the attempts. So each junk transaction costs its sender the dearest work there is, while an
// honest app still gets through by doing it. Only with the proof of work switched off (maximum level 0) does a full
// cap refuse, as before. The accepted cap, which bounds the operator's DUST, always refuses.
// Proofs are still checked by the node, not here: verifying them would need the Rust ledger with the registry's and
// the token's verifier keys (as apps/server/stamp-verifier does for send stamps); that is left for later. Test-token mints (the faucet) have their own cap inside the accepted one, so the faucet cannot use the
// whole hour of plain relays (the payer also caps their DUST per hour). Proof of work (pow.ts) otherwise comes only
// under heavy use: the `relay` gate is checked before the attempt is counted and watches the attempts, accepted and
// rejected caps; the `relay-mint` gate, after deserializing (only then is a mint known), watches the mint cap, so
// abusing the faucet does not make creating addresses or buying harder. A request that needs work gets `pow-required`
// with a challenge (HTTP 428).
//
// Privacy: IPs and tickets are never logged, nor are the hashes of included transactions (only those of transactions
// with an unknown or failed outcome, which the operator must follow up). The payer, a separate process, logs one line
// per relayed transaction without its hash (kind, outcome, fee and time to block; payer.ts); with the log's timestamp
// that line can be matched to the transaction on chain, which is public anyway, so it tells nothing about the client.
import { createHash, randomBytes } from 'node:crypto';
import { GlobalCap } from '../limits.ts';
import { errorKind, type Logger, silentLogger } from '../log.ts';
import { POW_OFF, type PowChallenge, type PowGate, type PowProof, PowService } from '../pow.ts';
import { offerKindOf, onlyCall, type TxStage } from '../chain/relayable.ts';
import { checkRelayable, intentTtlMs, MAX_PURCHASE_TX_BYTES, type RelayContracts, type RelayRefusal } from './validate.ts';

export type RelayerLimits = {
  /** Accepted submissions per hour in total (a node rejection refunds it). */
  globalPerHour: number;
  /** Submissions that reach deserialization per hour in total, valid or not. */
  attemptsPerHour: number;
  /** Rejections (node, or payer 422 but fee-over-cap) per hour in total; while full, every submission must bring the most work. */
  rejectedPerHour: number;
  /** Accepted test-token mints per hour in total (also counted in `globalPerHour`, and refunded like it). */
  mintsPerHour: number;
};

/** A deserialized client transaction and how it came: proved only ('Unbound') or also sealed ('Finalized'). */
export type ParsedTx = { tx: object; stage: TxStage };

export type RelayerDeps = {
  payer: { relay(txHex: string): Promise<{ status: number; body: unknown }> };
  /** Address (hex) of our registry. */
  registry: string;
  /** The test token (address and color, hex) on test networks, whose `mint` is relayed; absent or null elsewhere. */
  token?: { address: string; color: string } | null;
  /** Deserializes a transaction at whichever stage it is; throws if the bytes are not one. */
  parse(bytes: Uint8Array): ParsedTx;
  /** Missing ones default to DEFAULT_RELAYER_LIMITS. */
  limits?: Partial<RelayerLimits>;
  maxInFlight?: number;
  now?: () => number;
  log?: Logger;
  /** Called each time a forward ends `included` (registry/settling.ts: the index may not hold its address yet). */
  onIncluded?: () => void;
  /** The relayer's proof of work (default: off; the server's start passes the operator's). */
  pow?: PowService;
};

export type SubmitResult =
  | { ticket: string }
  | { error: 'bad-request' | 'invalid-tx' | 'duplicate' }
  | { error: 'not-relayable'; reason: RelayRefusal }
  | { error: 'busy'; retryAfterS: number }
  /** Solve the challenge and send the same transaction again with the NightMail-PoW header. */
  | { error: 'pow-required'; pow: PowChallenge }
  /** `limit: 'mint'`: only the test-token mint cap (other submissions are still accepted); absent for the other caps. */
  | { error: 'rate-limited'; retryAfterS: number; limit?: 'mint' };

/** How a forward ended (what the client sees in `status`). */
export type RelayOutcome =
  | { outcome: 'included'; txHash: string }
  | { outcome: 'rejected'; code: number | null }
  | { outcome: 'unknown'; txHash?: string; validUntil?: number }
  | { outcome: 'failed'; status: string; txHash: string }
  | { outcome: 'refused'; error: string }
  | { outcome: 'busy'; retryAfterS: number }
  /** Too little time left to land in a block when it left the queue: not sent (the client must prove again). */
  | { outcome: 'expired' };

export type TicketStatus = { state: 'queued' } | ({ state: 'done' } & RelayOutcome);

/**
 * Provisional values: production limits are not decided yet. Attempts are twice the accepted cap (a retry or a
 * refusal each); mints stay below what the payer's default mint DUST cap pays in an hour (10 DUST, about 0.45 each).
 */
export const DEFAULT_RELAYER_LIMITS: RelayerLimits = {
  globalPerHour: 300, attemptsPerHour: 600, rejectedPerHour: 100, mintsPerHour: 20,
};
/**
 * Largest transaction read at all (a purchase, see validate.ts): each kind then has its own cap, 32 KiB for the rest.
 * Real calls are ~6 KiB, purchases 21.5 KB with one input. The payer accepts up to 256 KiB of JSON.
 */
export const MAX_TX_BYTES = MAX_PURCHASE_TX_BYTES;

const HOUR_MS = 3_600_000;
const HOUR_S = 3600;
const BUSY_RETRY_S = 60;
const UNKNOWN_GRACE_MS = 60_000;
/** Max lifetime of a sent transaction with no clear answer (the validity the payer sets). */
const SENT_VALIDITY_MS = 30 * 60_000;
/** A rejection may be state-dependent: the same bytes may be valid shortly after. */
const REJECTED_HOLD_MS = 2 * 60_000;
const CLOSE_TIMEOUT_MS = 60_000;
/**
 * With less than this left until its ttl when leaving the queue, it is not sent: the payer still has its own
 * queue (up to maxInFlight forwards in series at ~20 s each) and must balance and submit.
 */
const SEND_MARGIN_MS = 3 * 60_000;
const HEX_RE = /^(?:[0-9a-f]{2})*$/;
/** Connection errors that guarantee the payer received nothing. */
const NOT_SENT_CODES = new Set(['ECONNREFUSED', 'ENOENT']);

type Refused = Exclude<SubmitResult, { ticket: string }>;
const rateLimited = (retryAfterS: number): Refused => ({ error: 'rate-limited', retryAfterS });
const RATE_LIMITED = rateLimited(HOUR_S);
const BUSY: Refused = { error: 'busy', retryAfterS: BUSY_RETRY_S };
const seconds = (ms: number) => Math.max(1, Math.ceil(ms / 1000));
/** Loggable reason of a refusal: fixed words only (the error, the not-relayable reason, the retry delay). */
export function refusalText(r: Refused): string {
  if (r.error === 'not-relayable') return `not-relayable (${r.reason})`;
  if (r.error === 'rate-limited' && r.limit === 'mint') return `rate-limited, mints (retry in ${r.retryAfterS} s)`;
  if (r.error === 'rate-limited' || r.error === 'busy') return `${r.error} (retry in ${r.retryAfterS} s)`;
  return r.error;
}

/**
 * How an outcome is charged: never sent costs no quota; a rejection (node or payer) refunds the global quota
 * and is a client fault; anything sent is charged. Except the payer's `fee-over-cap`: that is the operator's limit
 * (per-transaction or hourly), not a bad transaction, so it is charged like `busy` (no fault, nothing in `rejected`).
 */
type Charge = 'not-sent' | 'fault' | 'sent';
const CHARGE: Record<RelayOutcome['outcome'], Charge> = {
  busy: 'not-sent', expired: 'not-sent', rejected: 'fault', refused: 'fault', included: 'sent', failed: 'sent', unknown: 'sent',
};
const chargeOf = (result: RelayOutcome): Charge =>
  result.outcome === 'refused' && result.error === 'fee-over-cap' ? 'not-sent' : CHARGE[result.outcome];
const INVALID_TX: Refused = { error: 'invalid-tx' };

type Entry = { state: 'queued' } | { state: 'done'; result: RelayOutcome; expires: number };
/**
 * Held bytes: `until` is null while queued or in flight; once answered, until when the same ticket is returned
 * without forwarding again. `ids`: the transaction identifiers (the same intent with other bytes is a duplicate).
 */
type Hold = { ticket: string; until: number | null; ids: string[] };
type Job = { ticket: string; hash: string; txHex: string; acceptedAt: number; ttl: number; ids: string[]; mint: boolean };
type Reply = { status: number; body: unknown };
/** `mint`: a test-token mint (also counted against `mintsPerHour`). */
type Inspected = { ids: string[]; ttl: number; mint: boolean };

const field = (body: unknown, key: string): unknown => (typeof body === 'object' && body !== null ? (body as Record<string, unknown>)[key] : undefined);
const text = (body: unknown, key: string) => (typeof field(body, key) === 'string' ? (field(body, key) as string) : undefined);
const number = (body: unknown, key: string) => (typeof field(body, key) === 'number' ? (field(body, key) as number) : undefined);
const retryAfter = (body: unknown) => number(body, 'retryAfterS') ?? BUSY_RETRY_S;
const notSent = (error: unknown) => NOT_SENT_CODES.has(String((error as { code?: unknown } | null)?.code));
const freeTx = (tx: object) => (tx as { free?: () => void }).free?.();
/** Lowercase, even-length, non-empty hex of at most MAX_TX_BYTES. */
const wellFormedHex = (txHex: string) => txHex !== '' && txHex.length <= MAX_TX_BYTES * 2 && HEX_RE.test(txHex);

/** Maps a payer 200 reply to an outcome; undefined if it doesn't have the expected shape. */
function sentOutcome(body: unknown): RelayOutcome | undefined {
  const status = text(body, 'status');
  const txHash = text(body, 'txHash');
  if (status === 'rejected') return { outcome: 'rejected', code: number(body, 'code') ?? null };
  if (status === undefined || txHash === undefined) return undefined;
  if (status === 'SucceedEntirely') return { outcome: 'included', txHash };
  const validUntil = number(body, 'validUntil');
  if (status === 'unknown') return { outcome: 'unknown', txHash, ...(validUntil !== undefined && { validUntil }) };
  return { outcome: 'failed', status, txHash };
}

/** The payer's error code as a loggable word: its fixed codes are lowercase words and dashes; anything else is not logged. */
const errorWord = (error: string) => (/^[a-z-]{1,40}$/.test(error) ? error : 'other');

/** Maps a payer reply to a ticket outcome; undefined if unrecognized (becomes `unknown`, with a warning). */
function mapReply({ status, body }: Reply): RelayOutcome | undefined {
  if (status === 200) return sentOutcome(body);
  if (status === 422) return { outcome: 'refused', error: text(body, 'error') ?? 'unknown' };
  if (status === 429 || status === 503) return { outcome: 'busy', retryAfterS: retryAfter(body) };
  return undefined;
}

export class Relayer {
  private readonly deps: RelayerDeps;
  private readonly contracts: RelayContracts;
  private readonly maxInFlight: number;
  private readonly now: () => number;
  private readonly log: Logger;
  private readonly global: GlobalCap;
  private readonly attempts: GlobalCap;
  private readonly rejected: GlobalCap;
  /** Accepted test-token mints. */
  private readonly mints: GlobalCap;
  private readonly pow: PowService;
  private readonly relayGate: PowGate;
  private readonly mintGate: PowGate;
  private readonly tickets = new Map<string, Entry>();
  private readonly holds = new Map<string, Hold>();
  /** Transaction identifier -> hash of the held bytes that carry it. */
  private readonly heldIds = new Map<string, string>();
  private readonly queue: Job[] = [];
  private readonly running = new Set<Promise<void>>();
  private closing = false;

  constructor(deps: RelayerDeps) {
    this.deps = deps;
    this.contracts = { registry: deps.registry, token: deps.token ?? null };
    const limits = { ...DEFAULT_RELAYER_LIMITS, ...deps.limits };
    this.maxInFlight = deps.maxInFlight ?? 8;
    this.now = deps.now ?? Date.now;
    this.log = deps.log ?? silentLogger;
    const perHour = (name: string, limit: number) => new GlobalCap(name, { limit, windowMs: HOUR_MS }, this.log);
    this.global = perHour('relayer-accepted', limits.globalPerHour);
    this.attempts = perHour('relayer-attempts', limits.attemptsPerHour);
    this.rejected = perHour('relayer-rejected', limits.rejectedPerHour);
    this.mints = perHour('relayer-mints', limits.mintsPerHour);
    this.pow = deps.pow ?? new PowService('relayer', POW_OFF, this.log);
    // While junk fills the attempts or the rejections, the most work instead of a closed door (see the top of the file).
    this.relayGate = this.pow.gate('relay', [this.attempts, this.global, this.rejected], {
      floor: (now) => (this.junkFull(now) ? this.pow.levels.maxLevel : 0),
    });
    this.mintGate = this.pow.gate('relay-mint', [this.mints]);
  }

  /** The gate's answer as a refusal (428 or busy), or undefined to go on (the proof, if needed, spent). */
  private work(gate: PowGate, proof: PowProof | null, time: number): Refused | undefined {
    const admission = gate.admit(proof, time);
    if (admission === 'ok') return undefined;
    return admission === 'required' ? { error: 'pow-required', pow: gate.challenge(time) } : BUSY;
  }

  /** A cap refused a request that brought its work: that cap's gate may go up. */
  private paidRefused(refused: Refused, proof: PowProof | null, time: number): Refused {
    if (proof?.spent) (refused.error === 'rate-limited' && refused.limit === 'mint' ? this.mintGate : this.relayGate).paidRefused(time);
    return refused;
  }

  /**
   * Deserializes and checks the transaction, always freeing it. Returns its identifiers and ttl, or the error.
   * Top-level fields are read once: every read of a WASM object creates a copy that only the GC frees.
   */
  private inspect(bytes: Uint8Array, time: number): Inspected | Refused {
    type Tx = Record<string, unknown> & { identifiers(): unknown[]; imbalances?: (segment: number) => Map<unknown, bigint> };
    let tx: Tx;
    let stage: TxStage;
    try {
      const parsed = this.deps.parse(bytes);
      tx = parsed.tx as Tx;
      stage = parsed.stage;
    } catch {
      return INVALID_TX;
    }
    try {
      const view = {
        intents: tx['intents'], guaranteedOffer: tx['guaranteedOffer'], fallibleOffer: tx['fallibleOffer'], rewards: tx['rewards'],
        ...(typeof tx.imbalances === 'function' && { imbalances: (segment: number) => tx.imbalances!(segment) }),
      } as Parameters<typeof checkRelayable>[0];
      const reason = checkRelayable(view, this.contracts, time, { stage, bytes: bytes.length });
      if (reason) return { error: 'not-relayable', reason };
      const ids = tx.identifiers().map(String);
      const mint = offerKindOf(onlyCall(view), { registry: this.contracts.registry, token: this.contracts.token ?? null }) === 'mint';
      return ids.length > 0 ? { ids, ttl: intentTtlMs(view)!, mint } : INVALID_TX;
    } catch {
      return INVALID_TX;
    } finally {
      freeTx(tx);
    }
  }

  /** The ticket for these exact bytes if they are still held and the ticket exists. */
  private existing(hash: string): string | undefined {
    const ticket = this.holds.get(hash)?.ticket;
    return ticket !== undefined && this.tickets.has(ticket) ? ticket : undefined;
  }

  /** Whether a cap that junk can fill (attempts, rejections) is full: then the `relay` gate asks the most work. */
  private junkFull(time: number): boolean {
    return !this.attempts.allows(time) || !this.rejected.allows(time);
  }

  /**
   * The service accepts nothing right now (closing or queue full); checked before deserializing. With the proof of
   * work off, also while the rejections are full (nothing else would stop junk then).
   */
  private unavailable(time: number): Refused | undefined {
    if (this.closing || this.queue.length >= this.maxInFlight * 4) return BUSY;
    if (this.pow.levels.maxLevel > 0 || this.rejected.allows(time)) return undefined;
    return { error: 'busy', retryAfterS: seconds(this.rejected.resetIn(time)) };
  }

  /**
   * Too many attempts this hour, from everyone (the attempt is counted if it passes). A submission that did the most
   * work there is goes on uncounted when they are full: the work is what holds junk back then.
   */
  private overAttempts(time: number, proof: PowProof | null): Refused | undefined {
    if (this.attempts.hit(time)) return undefined;
    if (this.paidMost(proof)) return undefined;
    return rateLimited(seconds(this.attempts.resetIn(time)));
  }

  /** The proof was spent on this request and pays for the operator's maximum level (which is above 0). */
  private paidMost(proof: PowProof | null): boolean {
    const most = this.pow.efforts[this.pow.levels.maxLevel]!;
    return proof?.spent === true && most > 0 && proof.effort >= most;
  }

  /**
   * Quota refusal (without consuming quota), or undefined. Over the mint cap, the client is told when the window frees,
   * marked `limit: 'mint'` (only mints wait). The accepted cap comes first: over both, the unmarked refusal holds all.
   */
  private overQuota(time: number, mint: boolean): Refused | undefined {
    if (!this.global.allows(time)) return RATE_LIMITED;
    if (!mint || this.mints.allows(time)) return undefined;
    return { error: 'rate-limited', retryAfterS: seconds(this.mints.resetIn(time)), limit: 'mint' };
  }

  /** `powHeader`: the request's NightMail-PoW header, if any. */
  submit(txHex: string, powHeader?: string | string[]): SubmitResult {
    const result = this.decide(txHex, powHeader);
    if ('error' in result) this.log.info(`relayer: refused, ${refusalText(result)}`); // never the client or the ticket
    return result;
  }

  private decide(txHex: string, powHeader: string | string[] | undefined): SubmitResult {
    const time = this.now();
    this.purge(time);
    if (!wellFormedHex(txHex)) return { error: 'bad-request' };
    const bytes = Buffer.from(txHex, 'hex');
    const hash = createHash('sha256').update(bytes).digest('hex');
    const known = this.existing(hash);
    if (known !== undefined) return { ticket: known }; // the same bytes again: no work
    const unavailable = this.unavailable(time);
    if (unavailable) return unavailable;
    const proof = this.pow.check(powHeader, time);
    const work = this.work(this.relayGate, proof, time);
    if (work) return work;
    const over = this.overAttempts(time, proof);
    if (over) return this.paidRefused(over, proof, time);
    const inspected = this.inspect(bytes, time);
    if ('error' in inspected) return inspected;
    if (inspected.mint) {
      const mintWork = this.work(this.mintGate, proof, time);
      if (mintWork) return mintWork;
    }
    if (inspected.ids.some((id) => this.heldIds.has(id))) return { error: 'duplicate' };
    const refused = this.overQuota(time, inspected.mint);
    if (refused) return this.paidRefused(refused, proof, time);
    return this.accept({ ticket: randomBytes(16).toString('hex'), hash, txHex, acceptedAt: time, ...inspected });
  }

  private accept(job: Job): SubmitResult {
    this.global.hit(job.acceptedAt);
    if (job.mint) this.mints.hit(job.acceptedAt);
    this.tickets.set(job.ticket, { state: 'queued' });
    this.hold(job.hash, { ticket: job.ticket, until: null, ids: job.ids });
    this.queue.push(job);
    this.pump();
    return { ticket: job.ticket };
  }

  status(ticket: string): TicketStatus | undefined {
    this.purge(this.now());
    const entry = this.tickets.get(ticket);
    if (!entry) return undefined;
    return entry.state === 'queued' ? { state: 'queued' } : { state: 'done', ...entry.result };
  }

  private hold(hash: string, hold: Hold): void {
    this.holds.set(hash, hold);
    for (const id of hold.ids) this.heldIds.set(id, hash);
  }

  private release(hash: string): void {
    for (const id of this.holds.get(hash)?.ids ?? []) if (this.heldIds.get(id) === hash) this.heldIds.delete(id);
    this.holds.delete(hash);
  }

  /** Drops tickets finished over an hour ago and bytes no longer held. */
  private purge(time: number): void {
    for (const [ticket, entry] of this.tickets) if (entry.state === 'done' && entry.expires <= time) this.tickets.delete(ticket);
    for (const [hash, hold] of this.holds) if (hold.until !== null && hold.until <= time) this.release(hash);
  }

  private pump(): void {
    while (!this.closing && this.running.size < this.maxInFlight && this.queue.length > 0) {
      const job = this.queue.shift()!;
      const done = this.run(job).finally(() => {
        this.running.delete(done);
        this.pump();
      });
      this.running.add(done);
    }
  }

  private async run(job: Job): Promise<void> {
    // A job that waited too long for a free slot is not sent: it could no longer land.
    const late = this.now() > job.ttl - SEND_MARGIN_MS;
    this.finish(job, late ? { outcome: 'expired' } : await this.forward(job.txHex));
  }

  private async forward(txHex: string): Promise<RelayOutcome> {
    let reply: Reply;
    try {
      reply = await this.deps.payer.relay(txHex);
    } catch (error) {
      this.log.warn(`relayer: payer unreachable (${errorKind(error)})`);
      // Only a failed connect guarantees it wasn't sent; a mid-request drop or timeout may have left it in the mempool.
      return notSent(error) ? { outcome: 'busy', retryAfterS: BUSY_RETRY_S } : { outcome: 'unknown' };
    }
    const outcome = mapReply(reply);
    if (!outcome) {
      this.log.warn(`relayer: unexpected payer reply (HTTP ${reply.status})`);
      return { outcome: 'unknown' };
    }
    this.warnIfOdd(outcome);
    return outcome;
  }

  /**
   * `unknown` and `failed` are logged with their hash so the operator can follow them up. Rejections (node code,
   * or the payer's fixed error word) are logged with their reason only: never the client, the ticket or the bytes.
   */
  private warnIfOdd(outcome: RelayOutcome): void {
    if (outcome.outcome === 'unknown' && outcome.txHash !== undefined) this.log.warn(`relayer: sent with unknown outcome (tx ${outcome.txHash})`);
    if (outcome.outcome === 'failed') this.log.warn(`relayer: failed in block, ${outcome.status} (tx ${outcome.txHash})`);
    if (outcome.outcome === 'rejected') this.log.info(`relayer: rejected by the node (code ${outcome.code ?? 'none'})`);
    if (outcome.outcome === 'refused') this.log.info(`relayer: refused by the payer, ${errorWord(outcome.error)}`);
  }

  /**
   * Until when bytes with this outcome return the same ticket without being forwarded again, or null if they may
   * be retried now. Resending answered bytes is pointless (the node would reject them) and could lock operator
   * DUST for 3 h (see `releaseDust` in chain/midnight.ts). Never beyond the ticket's lifetime.
   */
  private holdUntil(result: RelayOutcome, job: Job, time: number, expires: number): number | null {
    switch (result.outcome) {
      case 'busy': case 'expired': return null;
      case 'rejected': return time + REJECTED_HOLD_MS;
      case 'unknown': return Math.min(expires, (result.validUntil ?? Math.max(job.ttl, time + SENT_VALIDITY_MS)) + UNKNOWN_GRACE_MS);
      default: return expires;
    }
  }

  /** Settles the counters according to the outcome (chargeOf). */
  private settle(job: Job, result: RelayOutcome, time: number): void {
    const charge = chargeOf(result);
    if (charge === 'sent') return;
    this.global.refund(job.acceptedAt);
    if (charge === 'fault') {
      this.rejected.hit(time);
      // A rejection is a refused request too: the work asked of everyone may go up (at most every few minutes).
      this.relayGate.paidRefused(time);
      return;
    }
    if (job.mint) this.mints.refund(job.acceptedAt);
  }

  private finish(job: Job, result: RelayOutcome): void {
    // Before the client can read the ticket: from then on it may use (and share) the new address.
    if (result.outcome === 'included') this.deps.onIncluded?.();
    const time = this.now();
    const expires = time + HOUR_MS;
    this.tickets.set(job.ticket, { state: 'done', result, expires });
    this.settle(job, result, time);
    const until = this.holdUntil(result, job, time, expires);
    if (until === null) this.release(job.hash);
    else this.hold(job.hash, { ticket: job.ticket, until, ids: job.ids });
  }

  /** Stops accepting and waits for in-flight forwards (60 s at most). Queued ones are dropped unsent. */
  async close(): Promise<void> {
    this.closing = true;
    this.queue.length = 0;
    let timer: NodeJS.Timeout | undefined;
    const limit = new Promise<void>((resolve) => {
      timer = setTimeout(resolve, CLOSE_TIMEOUT_MS);
      timer.unref();
    });
    await Promise.race([Promise.allSettled([...this.running]), limit]);
    clearTimeout(timer);
  }
}
