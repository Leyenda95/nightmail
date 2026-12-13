// Closes the open group of the `bonos` tree by time.
//
// A send stamp is proved against the last checkpoint: the tree of the first multiple of 16 leaves (roots.ts). A new
// bono cannot stamp until its group of 16 is full, which with few sign-ups may take days. So when the tree has had
// the same open group for `closeAfterMs`, the operator fills it with filler leaves: `issueBono` of the free plan
// for ids drawn at random, whose secret nobody has, so they are bonos nobody can use. They go through the payer
// like any free bono (the same queue, the same hourly DUST budget), one at a time.
//
// Cost: up to 15 transactions each time, paid by the operator, and as many leaves of the 2^20 the tree holds (at
// worst 16 an hour: some 7 years). The wait is counted from when this process first saw the group open, so after a
// restart a waiting bono waits again at most `closeAfterMs` plus one check.
import { randomBytes } from 'node:crypto';
import { CHECKPOINT_LEAVES } from '@nightmail/midnight';
import type { PayerClient } from '../issuer/payer-client.ts';
import { errorKind, type Logger } from '../log.ts';

export type GroupCloserDeps = {
  /** How many leaves the `bonos` tree has now. */
  leaves: () => Promise<number>;
  /** Issues a free-plan leaf for `id` (64 hex). Idempotent per id; only `issued` means it is now in the tree. */
  issue: (id: string) => Promise<'issued' | 'later' | 'failed'>;
  log: Pick<Logger, 'info' | 'warn'>;
  /** How long a group may stay open before it is filled. */
  closeAfterMs: number;
  /** How often the tree is looked at. */
  checkEveryMs?: number;
  now?: () => number;
  /** Tests: the filler ids. */
  randomId?: () => string;
};

/** `issue` through the payer, as the issuer does for a free bono (issuer/payer-client.ts). */
export function fillerIssue(payer: Pick<PayerClient, 'issue'>): GroupCloserDeps['issue'] {
  return async (id) => {
    const outcome = await payer.issue(id, 'free');
    if (outcome.status === 'issued' || outcome.status === 'already-issued') return 'issued';
    return outcome.status === 'failed' ? 'failed' : 'later';
  };
}

const DEFAULT_CHECK_MS = 5 * 60_000;

export class GroupCloser {
  private readonly deps: Required<GroupCloserDeps>;
  /** The open group seen (its first leaf) and since when. */
  private open: { group: number; since: number } | undefined;
  /** Filler ids drawn and not known to be in the tree yet: sent again as they are, never replaced. */
  private readonly fillers: string[] = [];
  private running: Promise<void> | undefined;

  constructor(deps: GroupCloserDeps) {
    this.deps = { checkEveryMs: DEFAULT_CHECK_MS, now: Date.now, randomId: () => randomBytes(32).toString('hex'), ...deps };
  }

  /** One look at the tree (one at a time; a look in progress is joined). Never rejects. */
  tick(): Promise<void> {
    this.running ??= this.look()
      .catch((error: unknown) => this.deps.log.warn(`stamps: could not look at the open group of bonos (${errorKind(error)})`))
      .finally(() => {
        this.running = undefined;
      });
    return this.running;
  }

  private async look(): Promise<void> {
    const { leaves, issue, log, closeAfterMs, now, randomId } = this.deps;
    const count = await leaves();
    const inGroup = count % CHECKPOINT_LEAVES;
    if (inGroup === 0) {
      this.open = undefined;
      return;
    }
    const group = count - inGroup;
    if (this.open?.group !== group) this.open = { group, since: now() };
    if (now() - this.open.since < closeAfterMs) return;
    const missing = CHECKPOINT_LEAVES - inGroup;
    while (this.fillers.length < missing) this.fillers.push(randomId());
    let issued = 0;
    for (const id of this.fillers.slice(0, missing)) {
      const outcome = await issue(id);
      if (outcome === 'later') break; // the payer is busy or that issue is in flight: the same id next time
      this.fillers.splice(this.fillers.indexOf(id), 1);
      if (outcome === 'issued') issued += 1;
    }
    if (issued > 0) log.info(`stamps: ${issued} filler leaves issued to close a group of bonos open for over ${Math.round(closeAfterMs / 60_000)} min`);
  }

  /** Looks now and then every `checkEveryMs`. */
  start(): { stop(): void } {
    void this.tick();
    const timer = setInterval(() => void this.tick(), this.deps.checkEveryMs);
    timer.unref();
    return { stop: () => clearInterval(timer) };
  }
}
