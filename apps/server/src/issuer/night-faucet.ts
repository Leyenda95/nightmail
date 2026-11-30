// Test NIGHT for the app's "Request test NIGHT" button. Local devnet (undeployed) only: operator-services.ts creates
// it only on that network, and the payer refuses the transfer on any other.
//
// A request is accepted at once and sent in the background through the payer (POST /send-night), which answers only
// when the transfer is final (it waits its turn in the payer's queue, then for the block). The app does not wait on
// the request: it watches its own balance.
//
// Limits: once per address while this process runs (in memory: a restart forgets them, acceptable on a test
// network), and a global cap per hour that bounds what the operator wallet gives away even if addresses rotate.
// A send that surely did not happen is forgotten, and its global slot returned, so the same address can ask again.
// One whose result is unknown (the payer says `night-unknown`, or the connection to it broke mid-request) may still
// land: the address is kept as served and the slot is not returned, so it never gets a second transfer.
// Addresses are never logged (see log.ts).
import { RateLimiter, type RateLimit } from '../limits.ts';
import { errorKind, type Logger } from '../log.ts';

/** What the faucet sends: 5000 NIGHT (10^6 base units each). */
export const FAUCET_NIGHT_UNITS = 5000n * 10n ** 6n;

/** Default global cap: transfers accepted per hour. */
export const DEFAULT_NIGHT_PER_HOUR = 20;

/**
 * An unshielded local devnet address, lowercase bech32m. Only its shape: the payer decodes it fully before sending.
 * The mail server does not load the wallet SDK for this.
 */
const ADDRESS_RE = /^mn_addr_undeployed1[02-9ac-hj-np-z]{20,200}$/;

const HEALTH_TIMEOUT_MS = 5_000;
/** Addresses remembered at most; the oldest is dropped beyond that (the hourly cap keeps it far away). */
const MAX_ADDRESSES = 10_000;

type Reply = { status: number; body: unknown };

/** The subset of the payer client (payer/client.ts) the faucet uses. */
export type NightPayer = {
  health(): Promise<Reply>;
  sendNight(address: string, amount: bigint): Promise<Reply>;
};

export type FaucetAnswer =
  /** Accepted now, or already on its way for this address: the NIGHT arrives in a while. */
  | { status: 'sending' }
  /** This address already got its NIGHT. */
  | { status: 'already-sent' }
  | { status: 'rate-limited'; retryAfterS: number }
  /** The payer is not ready to send (still syncing, no DUST, unreachable). */
  | { status: 'unavailable' }
  | { status: 'bad-address' };

/** The payer could not be reached at all (no socket, nobody listening): the request never got to it. */
function neverReached(error: unknown): boolean {
  const code = (error as { code?: unknown } | null)?.code;
  return code === 'ENOENT' || code === 'ECONNREFUSED';
}

export const isFaucetAddress = (address: string): boolean => ADDRESS_RE.test(address);

export class NightFaucet {
  private readonly payer: NightPayer;
  private readonly log: Logger;
  private readonly now: () => number;
  private readonly global: RateLimiter;
  private readonly healthTimeoutMs: number;
  private readonly addresses = new Map<string, 'sending' | 'sent'>();
  private readonly inFlight = new Set<Promise<void>>();

  constructor(deps: { payer: NightPayer; log: Logger; limit: RateLimit; now?: () => number; healthTimeoutMs?: number }) {
    this.payer = deps.payer;
    this.log = deps.log;
    this.now = deps.now ?? Date.now;
    this.global = new RateLimiter({ ...deps.limit, maxKeys: 1 });
    this.healthTimeoutMs = deps.healthTimeoutMs ?? HEALTH_TIMEOUT_MS;
  }

  async request(address: string): Promise<FaucetAnswer> {
    if (!isFaucetAddress(address)) return { status: 'bad-address' };
    const known = this.addresses.get(address);
    if (known) return { status: known === 'sent' ? 'already-sent' : 'sending' };
    const time = this.now();
    if (!this.global.hit('all', time)) {
      return { status: 'rate-limited', retryAfterS: Math.max(1, Math.ceil(this.global.resetIn('all', time) / 1000)) };
    }
    // Claimed before the first await, so two requests for the same address cannot both send.
    this.remember(address, 'sending');
    if (!(await this.payerReady())) {
      this.addresses.delete(address);
      this.global.refund('all', time);
      return { status: 'unavailable' };
    }
    this.track(this.send(address, time));
    return { status: 'sending' };
  }

  /** Waits for the transfers still running (tests, orderly shutdown). */
  async idle(): Promise<void> {
    while (this.inFlight.size) await Promise.allSettled([...this.inFlight]);
  }

  private async payerReady(): Promise<boolean> {
    let timer: NodeJS.Timeout | undefined;
    const late = new Promise<undefined>((resolve) => {
      timer = setTimeout(() => resolve(undefined), this.healthTimeoutMs);
      timer.unref();
    });
    try {
      const reply = await Promise.race([this.payer.health(), late]);
      const body = reply?.body;
      return reply?.status === 200 && typeof body === 'object' && body !== null && (body as { ready?: unknown }).ready === true;
    } catch {
      return false;
    } finally {
      clearTimeout(timer);
    }
  }

  private async send(address: string, acceptedAt: number): Promise<void> {
    let outcome: string;
    try {
      const reply = await this.payer.sendNight(address, FAUCET_NIGHT_UNITS);
      const body = reply.body as { status?: unknown; error?: unknown } | null;
      if (reply.status === 200 && body?.status === 'sent') {
        this.addresses.set(address, 'sent');
        this.log.info('faucet: test NIGHT sent');
        return;
      }
      outcome = typeof body?.error === 'string' && /^[a-z0-9-]{1,40}$/.test(body.error) ? body.error : `http-${reply.status}`;
      if (outcome === 'night-unknown') return this.unknown(address, outcome);
    } catch (error) {
      outcome = errorKind(error);
      if (!neverReached(error)) return this.unknown(address, outcome);
    }
    this.addresses.delete(address);
    this.global.refund('all', acceptedAt);
    this.log.warn(`faucet: the payer did not send the test NIGHT (${outcome}); the address may ask again`);
  }

  /** The transfer may still land: the address counts as served and its slot stays spent. */
  private unknown(address: string, outcome: string): void {
    this.addresses.set(address, 'sent');
    this.log.warn(`faucet: the test NIGHT may or may not have been sent (${outcome}); the address will not get another`);
  }

  private remember(address: string, state: 'sending' | 'sent'): void {
    if (this.addresses.size >= MAX_ADDRESSES) this.addresses.delete(this.addresses.keys().next().value!);
    this.addresses.set(address, state);
  }

  private track(job: Promise<void>): void {
    this.inFlight.add(job);
    void job.finally(() => this.inFlight.delete(job));
  }
}
