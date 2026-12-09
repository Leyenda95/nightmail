// The sidecar's embedded wallet: only the shielded part (the token the plan is paid with). There is no NIGHT and no
// DUST here: our sponsor (the relayer's payer) adds the DUST fee to the transactions the app seals (buyBono.ts,
// the test-token faucet in walletHandlers.ts), so the wallet never connects to the node and never submits anything.
//
// - The core passes the wallet seed and the state key in `wallet.open`. The seed is wiped as soon as the SDK has
//   derived its keys (WalletSeeds does not keep it; the shielded seed becomes the SDK's key objects at `start` and is
//   wiped too). What stays in memory while open is the SDK's key objects (they cannot be wiped from outside).
//   `wallet.close` stops the SDK and wipes the state key.
// - The synced state is stored encrypted in the folder chosen by the core (walletFiles.ts), every minute, after each
//   purchase is sealed and on close. A state that cannot be read or restored is set aside and the wallet resyncs from
//   scratch. A state saved before 0.3 (three wallets: shielded, NIGHT, DUST) keeps its shielded part.
// - One open wallet per process, plus a single-instance lock per folder (two processes with the same wallet
//   would pick the same coins).
// - Spending operations run serially (`exclusive`), and only while they spend: waiting for a purchase to land stays
//   outside. `close` aborts whatever is running (`signal`), waits for the queue and only then saves, stops the SDK
//   and wipes the key.
// - Network: the SDK uses the global fetch/WebSocket, not net.ts; they go through Tor on the wallet's own circuit
//   (the global dispatcher, egress.ts). It only talks to the indexer: one subscription to the global stream of shielded events (no viewing key, no
//   address: the wallet finds its coins locally) and a periodic read of the latest block. The per-transaction
//   history queries the SDK makes by default (one per transaction that touches the wallet) are switched off
//   (`quietHistory`). Proving the spends goes to the local proof server through prover.ts.
import * as ledger from '@midnightntwrk/ledger-v9';
import {
  InMemoryTransactionHistoryStorage, MidnightBech32m, ProtocolVersion, type ShieldedWalletAPI, type ShieldedWalletState,
  WalletEntrySchema, WalletSeeds, CustomForkingShieldedWallet,
} from '@midnightntwrk/wallet-sdk';
import * as ledgerV8 from '@midnightntwrk/wallet-sdk/ledger/v8';
import { V1Builder } from '@midnightntwrk/wallet-sdk/shielded/v1';
import { Migration, V2Builder } from '@midnightntwrk/wallet-sdk/shielded/v2';
import { makeIndexerChainVersionProbe } from '@midnightntwrk/wallet-sdk-capabilities/chainVersion';
import { Effect } from 'effect';
import { acquireLock, WalletInUseError } from '@nightmail/midnight';
import { AppError, codes } from './codes.ts';
import type { HandlerContext } from './rpc.ts';
import type { InitializeParams } from './protocol/InitializeParams.ts';
import type { WalletBalance } from './protocol/WalletBalance.ts';
import type { WalletProblem } from './protocol/WalletProblem.ts';
import { WalletFiles } from './walletFiles.ts';

const SAVE_EVERY_MS = 60_000;
/** How long `close` waits for in-flight work to finish before closing anyway. */
const DRAIN_TIMEOUT_MS = 30_000;
/** Maximum time to read the current state (the wallet emits it on subscription). */
const STATE_READ_MS = 10_000;

export const walletUnavailable = (reason: WalletProblem) => new AppError(codes.WALLET_UNAVAILABLE, 'Wallet unavailable', { reason });
export const insufficientFunds = () => new AppError(codes.INSUFFICIENT_FUNDS, 'Insufficient funds', { asset: 'token' });
export const cancelled = () => new AppError(codes.CANCELLED, 'Cancelled');

/** The promise or the abort of `signal` (CANCELLED), whichever comes first. A later rejection of the promise is ignored. */
export function abortable<T>(promise: Promise<T>, signal: AbortSignal): Promise<T> {
  promise.catch(() => {});
  if (signal.aborted) return Promise.reject(cancelled());
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => reject(cancelled());
    signal.addEventListener('abort', onAbort, { once: true });
    promise.then(resolve, reject).finally(() => signal.removeEventListener('abort', onAbort));
  });
}

/** Rejects with `error()` if the promise does not finish within `ms`. */
export function withTimeout<T>(promise: Promise<T>, ms: number, error: () => Error): Promise<T> {
  promise.catch(() => {});
  let timer: NodeJS.Timeout | undefined;
  const timeout = new Promise<never>((_, reject) => { timer = setTimeout(() => reject(error()), ms); });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

/**
 * Searches an SDK error (Effect FiberFailure, causes, AggregateError...) for an object satisfying `match`, walking
 * its properties (symbol keys too, where Effect keeps the cause). Structural: no text matching on traces.
 */
export function findInError(e: unknown, match: (o: Record<PropertyKey, unknown>) => boolean, depth = 8, seen = new Set<unknown>()): Record<PropertyKey, unknown> | undefined {
  // Bytes (a transaction's txData: up to MBs) are not walked index by index.
  if (typeof e !== 'object' || e === null || depth < 0 || seen.has(e) || ArrayBuffer.isView(e)) return undefined;
  seen.add(e);
  const o = e as Record<PropertyKey, unknown>;
  if (match(o)) return o;
  for (const key of [...Object.getOwnPropertyNames(o), ...Object.getOwnPropertySymbols(o)]) {
    if (key === 'stack' || key === 'message') continue;
    let value: unknown;
    try {
      value = o[key]; // a throwing getter must not mask the original error
    } catch {
      continue;
    }
    const found = findInError(value, match, depth - 1, seen);
    if (found) return found;
  }
  return undefined;
}

/** The ledger keys the shielded wallet syncs and spends with, one per ledger version either side of the fork. */
export type ShieldedKeys = { v8: ledgerV8.ZswapSecretKeys; v9: ledger.ZswapSecretKeys };
/** The shielded wallet as this sidecar uses it (the SDK's API, quiet history). */
export type Shielded = ShieldedWalletAPI<ShieldedKeys>;
export type ShieldedState = ShieldedWalletState;

export type OpenWallet = {
  wallet: Shielded;
  files: WalletFiles;
  shieldedAddress: string;
  restored: boolean;
  /** Saves now (it also runs every minute). */
  save: () => Promise<void>;
  /** Runs `spend` when no other spending operation is in progress. */
  exclusive: <T>(spend: () => Promise<T>) => Promise<T>;
  /** Aborted when the wallet closes: whatever is in flight stops (combine it with each request's signal). */
  signal: AbortSignal;
  close: () => Promise<void>;
};

type Opened = { seed: Uint8Array; stateKey: Uint8Array; stateDir: string };

/** What the shielded wallet needs: the indexer and the fork schedule. No node, no proof server (prover.ts proves). */
export function configuration(init: InitializeParams) {
  const ep = init.endpoints;
  return {
    networkId: init.network,
    // Where the chain hands over to ledger-v9 (the SDK's preset for the 2.x node line).
    forks: ProtocolVersion.V9NativeForkSchedule,
    indexerClientConnection: { indexerHttpUrl: ep.indexer, indexerWsUrl: ep.indexerWs },
    txHistoryStorage: new InMemoryTransactionHistoryStorage(WalletEntrySchema),
  };
}

/**
 * A transaction history that stores nothing and asks nothing. The SDK's default one queries the indexer for the
 * details of every transaction that touches the wallet (which tells the indexer which transactions are ours); this
 * wallet shows no history, so it never needs them.
 */
export const quietHistory = () => ({
  put: () => Effect.void,
  getTransactionDetails: (hash: string) =>
    Effect.succeed({ hash, block: { hash: '', height: 0, timestamp: 0 }, status: 'SUCCESS' as const, identifiers: [] as readonly string[] }),
});

/**
 * The SDK's `ShieldedWallet(cfg)` (same variants, same cross-ledger migration, same chain probe) with `quietHistory`.
 * Its saved state is the same, so a state saved by the SDK's default wallet (or by the facade before 0.3) restores here.
 */
export function quietShieldedWallet(cfg: ReturnType<typeof configuration>) {
  return CustomForkingShieldedWallet(
    { ...cfg, chainVersionProbe: makeIndexerChainVersionProbe(cfg) },
    { builder: new V1Builder().withDefaults().withTransactionHistory(quietHistory), configuration: cfg },
    {
      builder: new V2Builder().withDefaults().withTransactionHistory(quietHistory).withMigration(() => Migration.makeCrossLedgerMigration()),
      configuration: cfg,
    },
  );
}

/** Keys of the shielded seed for both ledger versions; the public one identifies the saved state (walletFiles.ts). */
export function shieldedKeys(shieldedSeed: Uint8Array): ShieldedKeys {
  return { v8: ledgerV8.ZswapSecretKeys.fromSeed(shieldedSeed), v9: ledger.ZswapSecretKeys.fromSeed(shieldedSeed) };
}

/** Restores the saved state; if it cannot be, the state is set aside and the wallet starts from scratch. */
export async function restoreOr<T>(files: WalletFiles, saved: string | null, restore: (s: string) => T, fresh: () => T | Promise<T>): Promise<T> {
  if (saved !== null) {
    try {
      return restore(saved);
    } catch {
      files.discardWallet();
    }
  }
  return fresh();
}

/** Single-slot queue: spending operations never pick coins at the same time. */
export function serialQueue() {
  let tail: Promise<unknown> = Promise.resolve();
  return <T>(spend: () => Promise<T>): Promise<T> => {
    const next = tail.then(spend);
    tail = next.catch(() => {});
    return next;
  };
}

export async function openWallet(init: InitializeParams, { seed, stateKey, stateDir }: Opened): Promise<OpenWallet> {
  let files: WalletFiles;
  let release: () => void;
  try {
    files = new WalletFiles(stateDir, stateKey);
  } catch (e) {
    seed.fill(0);
    throw e;
  }
  try {
    release = acquireLock(stateDir, 'wallet');
  } catch (e) {
    seed.fill(0);
    files.wipe();
    if (e instanceof WalletInUseError) throw walletUnavailable('in-use');
    throw e;
  }
  let wallet: Shielded | undefined;
  let seeds: object | undefined;
  try {
    const derived = WalletSeeds.fromMasterSeed(seed);
    seeds = derived;
    seed.fill(0);
    const keys = shieldedKeys(derived.shielded);
    const owner = keys.v9.coinPublicKey;
    const Wallet = quietShieldedWallet(configuration(init));
    const saved = files.readWallet(owner);
    wallet = await restoreOr(files, saved, (s) => Wallet.restore(s), () => Wallet.startWithSeed(derived.shielded)) as Shielded;
    await wallet.start(keys);
    wipeSeeds(derived);
    const restored = saved !== null && !files.discarded;
    files.readJournal(); // on open: an unreadable journal already puts its barrier and shows up in `stateDiscarded`
    const shieldedAddress = MidnightBech32m.encode(init.network as never, (await currentState(wallet)).address).asString();
    return withPersistence({ wallet, files, owner, shieldedAddress, restored }, release);
  } catch (e) {
    seed.fill(0);
    if (seeds) wipeSeeds(seeds);
    await wallet?.stop().catch(() => {});
    release();
    files.wipe();
    throw e;
  }
}

/** Wipes the derived seeds (Uint8Array) returned by WalletSeeds once the SDK has created its keys. */
export function wipeSeeds(seeds: object): void {
  for (const value of Object.values(seeds)) if (value instanceof Uint8Array) value.fill(0);
}

type Base = Omit<OpenWallet, 'save' | 'exclusive' | 'close' | 'signal'> & { owner: string };

/** Adds periodic saving, the spend queue and close. Saves are chained so none writes after close. */
export function withPersistence({ owner, ...base }: Base, release: () => void): OpenWallet {
  let closed = false;
  const closing = new AbortController();
  const exclusive = serialQueue();
  let chain: Promise<void> = Promise.resolve();
  const doSave = async () => {
    base.files.writeWallet({ owner, shielded: await base.wallet.serializeState() });
  };
  const enqueueSave = () => {
    const next = chain.then(doSave);
    chain = next.catch(() => {});
    return next;
  };
  const timer = setInterval(() => {
    if (!closed) enqueueSave().catch(() => console.error('[sidecar] wallet: could not save state'));
  }, SAVE_EVERY_MS);
  timer.unref();
  return {
    ...base,
    save: async () => {
      if (closed) throw walletUnavailable('not-open');
      await enqueueSave();
    },
    exclusive,
    signal: closing.signal,
    close: async () => {
      if (closed) return;
      closed = true;
      clearInterval(timer);
      closing.abort();
      // In-flight work sees the abort; wait (with a cap) for the queue to drain before touching the files.
      await withTimeout(exclusive(async () => {}), DRAIN_TIMEOUT_MS, () => new Error('drain')).catch(() => {});
      try {
        await enqueueSave();
      } finally {
        await base.wallet.stop().catch(() => {});
        base.files.wipe();
        release();
      }
    },
  };
}

type Observer = { next: (s: ShieldedState) => void; error: (e: unknown) => void };
type Subscribe = (observer: ((s: ShieldedState) => void) | Observer) => { unsubscribe: () => void };
type Observed = { state: { subscribe: Subscribe } };

/** The wallet's current state (synced or not). */
export function currentState(wallet: Observed, timeoutMs = STATE_READ_MS): Promise<ShieldedState> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      queueMicrotask(() => sub.unsubscribe());
      reject(new AppError(codes.APP_INTERNAL, 'Internal error'));
    }, timeoutMs);
    const sub = wallet.state.subscribe((s) => {
      clearTimeout(timer);
      queueMicrotask(() => sub.unsubscribe());
      resolve(s);
    });
  });
}

type Progress = { appliedIndex: bigint; highestRelevantWalletIndex: bigint };

/** Is the wallet synced? Every relevant event applied (the facade's own rule for each of its wallets). */
export const isSynced = (s: { progress: { isStrictlyComplete(): boolean } }): boolean => s.progress.isStrictlyComplete();

/** Sync percentage, or null if not known yet. */
export function syncPercent(s: { progress: unknown }): number | null {
  const p = s.progress as Progress;
  if (p.highestRelevantWalletIndex <= 0n) return null;
  return Math.min(Number((p.appliedIndex * 100n) / p.highestRelevantWalletIndex), 100);
}

/** How often a sync still running repeats its last progress, so the core can log how it goes even when the
 * percentage stays put (the slow stretch of a cold sync). */
export const SYNC_HEARTBEAT_MS = 30_000;

/** The progress notification of a sync: the percentage and, once known, the indices it comes from. The core only
 * writes them to its local log, to diagnose slow syncs. They are event indices: no keys, addresses or balances, though
 * the highest relevant index roughly reflects the wallet's latest relevant activity on chain. */
function syncProgress(requestId: HandlerContext['requestId'], s: { progress: unknown } | undefined) {
  if (s === undefined) return { requestId, stage: 'syncing', percent: null };
  const p = s.progress as Progress;
  const percent = syncPercent(s);
  if (percent === null) return { requestId, stage: 'syncing', percent };
  const [applied, highest] = [Number(p.appliedIndex), Number(p.highestRelevantWalletIndex)];
  return { requestId, stage: 'syncing', percent, applied, highest };
}

/** Waits for the wallet to be synced; reports progress when it changes, and repeats it every `heartbeatMs` while
 * it does not; cancellable. */
export function waitForSync(
  wallet: Observed,
  context: HandlerContext,
  heartbeatMs = SYNC_HEARTBEAT_MS,
): Promise<ShieldedState> {
  return new Promise((resolve, reject) => {
    let last: number | null | undefined;
    let latest: { progress: unknown } | undefined;
    const heartbeat = setInterval(() => {
      if (last !== undefined) context.notify('progress', syncProgress(context.requestId, latest));
    }, heartbeatMs);
    heartbeat.unref();
    const done = () => {
      clearInterval(heartbeat);
      context.signal.removeEventListener('abort', onAbort);
      queueMicrotask(() => sub.unsubscribe());
    };
    const onAbort = () => {
      done();
      reject(new AppError(codes.CANCELLED, 'Cancelled'));
    };
    context.signal.addEventListener('abort', onAbort, { once: true });
    const sub = wallet.state.subscribe({
      next: (s) => {
        if (isSynced(s)) {
          done();
          resolve(s);
          return;
        }
        latest = s;
        const percent = syncPercent(s);
        if (percent !== last) context.notify('progress', syncProgress(context.requestId, s));
        last = percent;
      },
      // The state stream failed: no more heartbeats, and the sync ends with that error.
      error: (e) => {
        done();
        reject(e);
      },
    });
    if (context.signal.aborted) onAbort();
  });
}

/** The shielded tokens held (non-empty), in decimal. Coins booked by a purchase in flight are not counted. */
export function balanceOf(s: Pick<ShieldedState, 'balances'> & { progress: { isStrictlyComplete(): boolean } }): WalletBalance {
  const tokens = Object.entries(s.balances as unknown as Record<string, bigint>)
    .filter(([, amount]) => amount > 0n)
    .map(([color, amount]) => ({ color, amount: amount.toString() }));
  return { synced: isSynced(s), tokens };
}

/** Synced state, or WALLET_UNAVAILABLE not-synced (no spending from a lagging wallet). */
export async function syncedState(wallet: Pick<OpenWallet, 'wallet'>): Promise<ShieldedState> {
  const s = await currentState(wallet.wallet);
  if (!isSynced(s)) throw walletUnavailable('not-synced');
  return s;
}

/** Is the shielded balance short? The SDK's tagged error, looked for inside the Effect wrapper. */
export function isInsufficientFunds(e: unknown): boolean {
  return findInError(e, (o) => o._tag === 'Wallet.InsufficientFunds') !== undefined;
}
