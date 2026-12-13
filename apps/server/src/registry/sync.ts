// RegistrySync keeps the resolution index up to date with the contract, block by block in chain order.
// The action subscription only says which blocks matter (full state is tens of KiB); the registry state at
// each such block is then fetched and passed to `addBlock`.
//
// Invariants (the first-registrant suffix rule in resolution.ts depends on them): never skip or merge a
// block; if one cannot be read, retry with backoff without advancing. Index and height are saved together
// after each block; resume starts at the saved height (indexer offsets are inclusive).
// Retries follow the network policy (retry.ts): growing waits up to one attempt every 5 min, and after 1 h without an
// answer `run` gives up (GaveUpError) so the process can stop instead of retrying forever.
//
// The registry state comes from the indexer as is, without a proof. The contract only ever adds addresses, so
// every block's state must hold every address already indexed, unchanged. Each read checks that: an address missing or
// with other keys means the indexer contradicts what it said before. The index keeps what it saw first (`addBlock`
// ignores entries it already has) and the server logs REGISTRY_CONTRADICTION_ALARM, which the preprod watch reports.
// This cannot catch a lie about an address the server sees for the first time; an indexer of our own (before mainnet)
// and the app checking that its own mail is sealed to its key cover that.
//
// The contract's circuits are watched too: its maintenance authority can add a circuit that rewrites
// addresses. A maintenance update logs REGISTRY_MAINTENANCE_ALARM whoever made it (the operator knows whether it was
// theirs: bin/maintenance.ts), and a state whose circuits or verifier keys this build does not know, or whose
// maintenance counter is not an expected one, logs REGISTRY_CIRCUITS_ALARM (@nightmail/midnight circuits.ts). The
// preprod watch reports both.
import { circuitsProblem, circuitsTrusted, type RegistryAddress, type RegistryAt, type ResolutionIndex } from '@nightmail/midnight';
import type { Logger } from '../log.ts';
import { DEFAULT_RETRY_POLICY, durationText, GaveUpError, giveUpMessage, RetryClock, type RetryPolicy } from '../retry.ts';

/**
 * A contract action: the block holding its resulting state and the circuit called (null: deploy or maintenance).
 * `update` marks a maintenance update (the indexer's ContractUpdate).
 */
export type ActionNotice = { height: number; hash: string; entryPoint: string | null; update?: true };
/**
 * Contract actions from block `fromHeight` (inclusive) onwards, in order; never ends on its own.
 * `alive` is called whenever there is evidence the connection is still alive (each indexer pong).
 */
export type ActionSource = (fromHeight: number, signal: AbortSignal, alive: () => void) => AsyncIterable<ActionNotice>;
export type FetchRegistryAt = (height: number) => Promise<RegistryAt | null>;

export type SyncStore = {
  /** Atomically saves the index and the processed height. */
  saveIndex(index: ResolutionIndex, cursor: number): void;
  saveCursor(cursor: number): void;
};

/**
 * Circuits that do not touch addresses: their blocks are not read. Any other (`createAlias`, `registerMailbox` and
 * any future circuit) forces a read of its block's state. When in doubt, read: skipping a block with addresses would
 * break the ordering.
 */
export const CIRCUITS_NOT_READ: ReadonlySet<string> = new Set(['issueBono', 'buyBono', 'setPrice']);

/** Logged (warn) when the indexer's registry state contradicts the index: see the header. */
export const REGISTRY_CONTRADICTION_ALARM = 'registry: the indexer contradicts the index';

/** Logged (warn) for every maintenance update of the contract: circuits or authority changed at that block. */
export const REGISTRY_MAINTENANCE_ALARM = 'registry: MAINTENANCE UPDATE of the contract';
/** Logged (warn) when the contract runs something this build does not know, or was maintained without notice. */
export const REGISTRY_CIRCUITS_ALARM = 'registry: THE CONTRACT IS NOT THE KNOWN ONE';

/** Logs the alarm if the state's circuits or maintenance counter are not the known ones; returns whether it did. */
export function checkCircuits(at: Pick<RegistryAt, 'circuits' | 'blockHeight'>, log: Logger): boolean {
  if (circuitsTrusted(at.circuits)) return false;
  log.warn(`${REGISTRY_CIRCUITS_ALARM}: block ${at.blockHeight}, ${circuitsProblem(at.circuits)}; apps refuse to use it`);
  return true;
}

const sameEntry = (a: RegistryAddress, b: RegistryAddress) =>
  a.encPk === b.encPk && a.authPk === b.authPk && a.kind === b.kind && a.nameCipher === b.nameCipher && a.slotNul === b.slotNul;

/** How many indexed addresses `addresses` (a registry state) leaves out or gives other keys. */
export function contradictions(index: ResolutionIndex, addresses: readonly RegistryAddress[]): { missing: number; changed: number } {
  const given = new Map(addresses.map((a) => [a.addrKey, a]));
  let missing = 0;
  let changed = 0;
  for (const known of index.exportState().addresses) {
    const now = given.get(known.addrKey);
    if (!now) missing++;
    else if (!sameEntry(known, now)) changed++;
  }
  return { missing, changed };
}

/** Logs the alarm if `addresses` contradicts the index; returns whether it did. */
export function checkAgainstIndex(index: ResolutionIndex, addresses: readonly RegistryAddress[], height: number, log: Logger): boolean {
  const { missing, changed } = contradictions(index, addresses);
  if (missing === 0 && changed === 0) return false;
  log.warn(`${REGISTRY_CONTRADICTION_ALARM}: block ${height}, ${missing} address(es) missing and ${changed} with other keys; the index keeps what it saw first`);
  return true;
}

// A maintenance update is read as well: it may have added a circuit, and what it did to the state is unknown.
const needsState = (notice: ActionNotice) =>
  notice.update === true || (notice.entryPoint !== null && !CIRCUITS_NOT_READ.has(notice.entryPoint));

const isHeight = (value: unknown) => Number.isSafeInteger(value) && (value as number) >= 0;

/** Waits `ms`, or until the signal aborts. Never rejects. */
export function sleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve();
    const done = () => {
      clearTimeout(timer);
      signal.removeEventListener('abort', done);
      resolve();
    };
    const timer = setTimeout(done, ms);
    signal.addEventListener('abort', done);
  });
}

/** With no sign of life for this long, the sync is no longer healthy. Provisional default. */
export const DEFAULT_STALE_AFTER_MS = 120_000;

export type RegistrySyncDeps = {
  index: ResolutionIndex;
  /** Height of the last processed block (-1: none). */
  cursor: number;
  /** Height of the last block read and added to the index (-1: none). */
  fetched: number;
  store: SyncStore;
  source: ActionSource;
  fetchAt: FetchRegistryAt;
  log: Logger;
  backoff?: RetryPolicy;
  sleep?: (ms: number, signal: AbortSignal) => Promise<void>;
  /** See `healthy`. */
  staleAfterMs?: number;
  /** Current time in milliseconds. */
  now?: () => number;
};

export type SyncStatus = { cursor: number; fetched: number; addresses: number; healthy: boolean };

export class RegistrySync {
  private readonly deps: RegistrySyncDeps;
  private readonly now: () => number;
  private readonly staleAfterMs: number;
  private cursor: number;
  private fetched: number;
  /** Last sign of life with the sync up to date (startup counts as one, since startup checks the head). */
  private lastGood: number;
  /**
   * A block could not be read or saved and there has been no progress since, so connection liveness signals
   * do not count. Only an advance clears it (a redelivery on resume is not one).
   */
  private stuck = false;
  /** Height of the action whose processing failed last (while `stuck`). */
  private stuckAt = -1;
  /** Backoff and give-up clock of the running `run`. */
  private retry: RetryClock | undefined;

  constructor(deps: RegistrySyncDeps) {
    this.deps = deps;
    this.now = deps.now ?? Date.now;
    this.staleAfterMs = deps.staleAfterMs ?? DEFAULT_STALE_AFTER_MS;
    this.cursor = deps.cursor;
    this.fetched = deps.fetched;
    this.lastGood = this.now();
  }

  get status(): SyncStatus {
    return { cursor: this.cursor, fetched: this.fetched, addresses: this.deps.index.size, healthy: this.healthy() };
  }

  /**
   * Whether SMTP can trust that an unknown address does not exist. Only if within the last `staleAfterMs`
   * there was an advance, or a subscription pong with no block stuck. Otherwise the index may be behind and
   * the honest answer is `451` (retry) rather than `550` (no such user).
   */
  healthy(): boolean {
    return this.now() - this.lastGood <= this.staleAfterMs;
  }

  /** A pong while no block is stuck: the indexer answers, so it is a success (resets the backoff and the clock). */
  private readonly alive = (): void => {
    if (this.stuck) return;
    this.lastGood = this.now();
    this.retry?.succeeded();
  };

  /** Processes an action and records the result for `healthy`: a failure marks it stuck, an advance clears that. */
  private async step(notice: ActionNotice): Promise<boolean> {
    let advanced: boolean;
    try {
      advanced = await this.process(notice);
    } catch (error) {
      this.stuck = true;
      this.stuckAt = notice.height;
      throw error;
    }
    if (advanced) {
      this.stuck = false;
      this.lastGood = this.now();
    }
    return advanced;
  }

  /**
   * Follows the chain until the signal aborts. Retries if the subscription drops or anything fails, waiting longer
   * each time. An advance, or a pong with no block stuck, is an answer (a redelivery on resume is not). Rejects with
   * GaveUpError after `backoff.giveUpMs` without one.
   */
  async run(signal: AbortSignal): Promise<void> {
    const policy = this.deps.backoff ?? DEFAULT_RETRY_POLICY;
    const wait = this.deps.sleep ?? sleep;
    const retry = new RetryClock(policy, this.now);
    this.retry = retry;
    try {
      while (!signal.aborted) {
        let failure: unknown;
        try {
          for await (const notice of this.deps.source(Math.max(this.cursor, 0), signal, this.alive)) {
            if (await this.step(notice)) retry.succeeded();
          }
          this.deps.log.debug('registry sync: the subscription ended');
        } catch (error) {
          failure = error ?? new Error('unknown error');
        }
        if (signal.aborted) break;
        const delay = retry.failed();
        if (delay === null) {
          // The indexer may be answering (pongs) while one block cannot be read: say which, not "no answer".
          throw new GaveUpError(this.stuck
            ? `registry sync: could not read block ${this.stuckAt} for ${durationText(policy.giveUpMs)}, stopping; start it again by hand`
            : `registry sync: stuck at block ${this.cursor}, ${giveUpMessage('the indexer', policy.giveUpMs)}`);
        }
        // Name and message only; errors on this path carry no user data.
        if (failure !== undefined) this.deps.log.warn(`registry sync: stopped at block ${this.cursor}, retrying in ${delay} ms (${describe(failure)})`);
        await wait(delay, signal);
      }
    } finally {
      this.retry = undefined;
    }
  }

  /**
   * Processes an action and returns whether it advanced (a redelivery does not). Throws if its block
   * cannot be read; the caller retries without advancing.
   */
  async process(notice: ActionNotice): Promise<boolean> {
    if (!isHeight(notice.height)) throw new Error('registry sync: action without a valid block height');
    if (needsState(notice) && notice.height > this.fetched) {
      if (notice.update) this.deps.log.warn(`${REGISTRY_MAINTENANCE_ALARM}: block ${notice.height}; if the operator did not send it, the maintenance keys are compromised`);
      await this.readBlock(notice);
      return true;
    }
    if (notice.height <= this.cursor) return false;
    this.deps.store.saveCursor(notice.height); // disk first: if this fails, do not advance
    this.cursor = notice.height;
    return true;
  }

  /**
   * Reads the block, adds it to the index and saves it; only then advances. If saving fails, `fetched` and
   * `cursor` stay put: the redelivered block is read again (`addBlock` ignores what it already has), and the
   * disk never holds a height ahead of an index missing that block's addresses.
   */
  private async readBlock(notice: ActionNotice): Promise<void> {
    const { index, store, fetchAt, log } = this.deps;
    const at = await fetchAt(notice.height);
    if (!at) throw new Error('registry sync: the indexer has no registry at that block');
    if (at.blockHash !== notice.hash) throw new Error('registry sync: the block changed between the action and its state');
    checkAgainstIndex(index, at.snapshot.addresses, notice.height, log);
    checkCircuits(at, log);
    const before = index.size;
    index.addBlock(notice.height, at.snapshot.addresses); // already-seen entries are ignored, leaving this block's
    const cursor = Math.max(this.cursor, notice.height);
    store.saveIndex(index, cursor);
    this.fetched = notice.height;
    this.cursor = cursor;
    const added = index.size - before;
    if (added > 0) log.info(`registry sync: block ${notice.height}, ${added} new address(es), ${index.size} in total (state of ${at.stateBytes} bytes)`);
    else log.debug(`registry sync: block ${notice.height}, no new addresses (state of ${at.stateBytes} bytes)`);
  }
}

function describe(error: unknown): string {
  return error instanceof Error ? `${error.name}: ${error.message}` : 'unknown error';
}

export type HeadWait = {
  signal: AbortSignal;
  log: Logger;
  pollMs?: number;
  /** How often to log that it is still waiting (with `progress`). */
  reportEveryMs?: number;
  /** Sync progress for that log line (no user data). */
  progress?: () => string;
  sleep?: (ms: number, signal: AbortSignal) => Promise<void>;
};

/**
 * Waits until the index holds every address currently on chain (`fetchHead`: the registry state at the
 * latest block). The server does not open its ports before this, or it would answer `550` (permanent
 * rejection) for an address created while it was down. Throws if there is no registry at the configured
 * address. Logs periodically while waiting, so a stuck sync does not leave the process silently "starting".
 */
export async function waitForHead(index: ResolutionIndex, fetchHead: () => Promise<RegistryAt | null>, options: HeadWait): Promise<void> {
  const { signal, log, pollMs = 250, reportEveryMs = 30_000, progress } = options;
  const wait = options.sleep ?? sleep;
  const head = await fetchHead();
  if (!head) throw new Error('There is no registry contract at the configured address');
  checkAgainstIndex(index, head.snapshot.addresses, head.blockHeight, log);
  checkCircuits(head, log);
  const missing = () => head.snapshot.addresses.filter((a) => !index.get(a.addrKey)).length;
  log.info(`registry sync: chain head is block ${head.blockHeight} with ${head.snapshot.addresses.length} address(es), ${missing()} to sync`);
  const pollsPerReport = Math.max(1, Math.round(reportEveryMs / pollMs));
  for (let polls = 1; missing() > 0 && !signal.aborted; polls++) {
    await wait(pollMs, signal);
    if (polls % pollsPerReport === 0 && missing() > 0) {
      log.warn(`registry sync: still waiting for ${missing()} address(es) of block ${head.blockHeight}${progress ? ` (${progress()})` : ''}`);
    }
  }
}
