// Retry policy for everything that talks to the network: the indexer (GraphQL and WebSocket) and the node RPC. On
// preprod both go through Blockfrost, whose free quota is limited, and nothing restarts by itself (infra/preprod uses
// `restart: "no"`). So no loop may hammer them when they stop answering:
// - each retry waits twice as long as the one before, from `initialMs` up to `maxMs` (default: one attempt every 5 min);
// - after `giveUpMs` with no successful answer (default 1 h, counted from the first failure after the last success)
//   the process says so and exits with a non-zero code. The operator starts it again by hand.
// Any success resets both the wait and the clock. Devnet uses the same values (no dev-only shortcut): the first
// retries are fast (1 s, 2 s, 4 s...), so a freshly started local stack is picked up quickly.
import { parseInteger } from './env.ts';

export type RetryPolicy = {
  /** First wait after a failure. */
  initialMs: number;
  /** Longest wait between two attempts. */
  maxMs: number;
  /** With no successful answer for this long, give up (the process exits). */
  giveUpMs: number;
};

export const DEFAULT_RETRY_POLICY: RetryPolicy = { initialMs: 1000, maxMs: 5 * 60_000, giveUpMs: 60 * 60_000 };

/**
 * The policy, with the cap and the give-up time overridable: NIGHTMAIL_RETRY_MAX_S (seconds, default 300) and
 * NIGHTMAIL_GIVE_UP_MIN (minutes, default 60). A malformed value fails at startup.
 */
export function loadRetryPolicy(env: Record<string, string | undefined> = process.env): RetryPolicy {
  const maxS = parseInteger('NIGHTMAIL_RETRY_MAX_S', env['NIGHTMAIL_RETRY_MAX_S'], DEFAULT_RETRY_POLICY.maxMs / 1000, 1, 3600);
  const giveUpMin = parseInteger('NIGHTMAIL_GIVE_UP_MIN', env['NIGHTMAIL_GIVE_UP_MIN'], DEFAULT_RETRY_POLICY.giveUpMs / 60_000, 1, 7 * 24 * 60);
  return { initialMs: Math.min(DEFAULT_RETRY_POLICY.initialMs, maxS * 1000), maxMs: maxS * 1000, giveUpMs: giveUpMin * 60_000 };
}

/** The process stops: `what` has not answered for the give-up time. Its message is fixed text (no URLs, no data). */
export class GaveUpError extends Error {
  override name = 'GaveUpError';
}

export const durationText = (ms: number) => (ms % 3_600_000 === 0 ? `${ms / 3_600_000} h` : `${Math.round(ms / 60_000)} min`);

/** "no answer from the indexer for 1 h, stopping; start it again by hand" */
export const giveUpMessage = (what: string, giveUpMs: number) =>
  `no answer from ${what} for ${durationText(giveUpMs)}, stopping; start it again by hand`;

/** Fewest failures in a run before giving up, whatever time they span. */
export const MIN_FAILURES_TO_GIVE_UP = 3;

/** Exponential backoff with a give-up clock. */
export class RetryClock {
  private readonly policy: RetryPolicy;
  private readonly now: () => number;
  private delay: number;
  /** Time of the first failure since the last success (null: the last attempt succeeded). */
  private failingSince: number | null = null;
  private lastFailure = 0;
  /** Failures in the current run. */
  private failures = 0;

  constructor(policy: RetryPolicy = DEFAULT_RETRY_POLICY, now: () => number = Date.now) {
    this.policy = policy;
    this.now = now;
    this.delay = policy.initialMs;
  }

  /** A successful answer: the next failure starts again from the shortest wait and a fresh clock. */
  succeeded(): void {
    this.delay = this.policy.initialMs;
    this.failingSince = null;
    this.failures = 0;
  }

  /**
   * After a failure: how long to wait before the next attempt, or null when it is time to give up: a sustained run of
   * failures (at least `MIN_FAILURES_TO_GIVE_UP`) spanning `giveUpMs`. A failure long after the previous one (more than
   * two capped waits: calls made on demand, with nothing tried in between) starts a new run instead, so two isolated
   * failures an hour apart never stop the process.
   */
  failed(): number | null {
    const now = this.now();
    if (this.failingSince !== null && now - this.lastFailure > 2 * this.policy.maxMs) this.succeeded();
    this.failingSince ??= now;
    this.lastFailure = now;
    this.failures += 1;
    if (now - this.failingSince >= this.policy.giveUpMs && this.failures >= MIN_FAILURES_TO_GIVE_UP) return null;
    const wait = this.delay;
    this.delay = Math.min(this.delay * 2, this.policy.maxMs);
    return wait;
  }
}

/**
 * For calls made on demand (not in a loop): after a failure, further calls are refused without touching the network
 * until the backoff wait has passed; `onGiveUp` is called (once per failure past the give-up time) instead.
 */
export class RetryGate {
  private readonly clock: RetryClock;
  private readonly policy: RetryPolicy;
  private readonly now: () => number;
  private readonly onGiveUp: () => void;
  private nextAt = 0;

  constructor(options: { policy?: RetryPolicy; onGiveUp: () => void; now?: () => number }) {
    this.policy = options.policy ?? DEFAULT_RETRY_POLICY;
    this.now = options.now ?? Date.now;
    this.clock = new RetryClock(this.policy, this.now);
    this.onGiveUp = options.onGiveUp;
  }

  /** Milliseconds before the next attempt may go out (0: now). */
  waitMs(): number {
    return Math.max(0, this.nextAt - this.now());
  }

  succeeded(): void {
    this.clock.succeeded();
    this.nextAt = 0;
  }

  failed(): void {
    const wait = this.clock.failed();
    this.nextAt = this.now() + (wait ?? this.policy.maxMs);
    if (wait === null) this.onGiveUp();
  }
}

export type SilenceWatch = {
  /** Calls `onGiveUp` once if `isOk` has not been true at any check for `giveUpMs`. */
  isOk: () => boolean;
  giveUpMs: number;
  onGiveUp: () => void;
  /** How often to check. */
  everyMs?: number;
  now?: () => number;
};

/**
 * For work the process does not drive itself (the wallet SDK's own sync): checks now and then that it is
 * answering, and gives up when it has not been for `giveUpMs`. Returns a function that stops watching.
 */
export function watchSilence({ isOk, giveUpMs, onGiveUp, everyMs = 30_000, now = Date.now }: SilenceWatch): () => void {
  let lastOk = now();
  const timer = setInterval(() => {
    if (isOk()) {
      lastOk = now();
    } else if (now() - lastOk >= giveUpMs) {
      clearInterval(timer);
      onGiveUp();
    }
  }, everyMs);
  timer.unref();
  return () => clearInterval(timer);
}
