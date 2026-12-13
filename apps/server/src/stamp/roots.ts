// What a send stamp is checked against in NightMailRegistry: the roots of the last
// checkpoints of its `bonos` tree, and its period.
//
// A checkpoint is the tree with its first m leaves, m a multiple of 16 (packages/midnight/src/checkpoint.ts): every
// app proves against the last one, read on a calendar of its own, so everyone up to date shows the same root. Only
// RECENT checkpoint roots are accepted: the last `keep` ones, and older ones for `graceMs` after this server saw
// them superseded. A root that is not a checkpoint, or an old one, is refused: whoever serves the registry's state to
// an app cannot hand it a root of its own choice (an old one, or the one right after its bono) to tell its stamps
// apart. The stamp's period must be the registry's (the proof shows the bono was not expired at it), or the one
// before during `graceMs` after this server saw the period move.
//
// The registry sync (registry/sync.ts) does not read the blocks of `issueBono`/`buyBono`, the only ones that change
// the tree; so the registry's whole state is read here: at startup, when a stamp brings a root or a period not seen
// yet (at most once per `minRefreshMs`: a made-up root cannot make the server query the indexer more often), and in
// the background when a stamp is checked and the last read is older than `maxAgeMs`, so that old roots and the old
// period stop being accepted. One read at a time: requests arriving meanwhile wait for it.
import { bonoPositions, CHECKPOINT_LEAVES, checkpointLeaves, checkpointRoot, decodeState, type GraphQL, IndexerError, registryPeriod, rootHex } from '@nightmail/midnight';
import type { Logger } from '../log.ts';

export { rootHex };

/** The registry as a stamp needs it: how many bonos leaves, its period and the root of a checkpoint (64 hex digits). */
export type StampRegistry = { leaves: number; period: number; rootAt(leaves: number): string };

const STATE = `query ($address: HexEncoded!) { contract(address: $address) { state } }`;

/** The registry's latest state at the indexer. */
export function indexerStampRegistry(gql: GraphQL, registryAddress: string): () => Promise<StampRegistry> {
  return async () => {
    const body = (await gql(STATE, { address: registryAddress })) as { data?: { contract?: { state?: unknown } | null } } | null;
    const hex = body?.data?.contract?.state;
    if (typeof hex !== 'string') throw new IndexerError('indexer: no registry state');
    const state = decodeState(hex);
    return {
      leaves: bonoPositions(state).leafCount,
      period: registryPeriod(state),
      rootAt: (leaves) => rootHex(checkpointRoot(state, leaves)),
    };
  };
}

/**
 * `known` (a recent checkpoint root, and the period is the registry's); `stale` (a checkpoint root or a period no
 * longer accepted: the app must read the registry again); `unknown` (neither, as of a read made for it);
 * `unavailable` (unknown, and that read failed); or, for a root or a period unknown while the last read is too
 * recent to read again, in how many milliseconds it may be read again: it may be newer than that read, so it is not
 * taken as invalid (the sender can come back).
 */
export type RootCheck = 'known' | 'stale' | 'unknown' | 'unavailable' | { readableInMs: number };

export type BonoRootsOptions = {
  /** Shortest time between two reads made for something unknown. */
  minRefreshMs?: number;
  /** A stamp checked with a last read older than this starts a read in the background. */
  maxAgeMs?: number;
  /** The last checkpoints whose roots are accepted whatever their age. */
  keep?: number;
  /** For how long an older checkpoint root, and the period before, are accepted after they were seen superseded. */
  graceMs?: number;
};

/** The app reads the registry every 5 to 10 minutes and the sidecar holds a read 20 minutes at most. */
export const DEFAULT_ROOT_GRACE_MS = 30 * 60_000;
export const DEFAULT_ROOTS_KEPT = 3;
/** Roots remembered at most (to answer `stale` rather than `unknown`). */
const MAX_REMEMBERED = 256;

export class BonoRoots {
  private readonly load: () => Promise<StampRegistry>;
  private readonly log: Pick<Logger, 'info' | 'warn'>;
  private readonly options: Required<BonoRootsOptions>;
  /** Checkpoint root → its leaves and when it was first seen not to be among the last `keep` (undefined: it is). */
  private readonly roots = new Map<string, { leaves: number; supersededAt: number | undefined }>();
  private leaves = 0;
  private period: number | undefined;
  /** When the period was seen to move (never, for the one of the first read). */
  private periodSince = Number.NEGATIVE_INFINITY;
  private loading: Promise<boolean> | undefined;
  private lastAttempt = Number.NEGATIVE_INFINITY;
  private lastRead = Number.NEGATIVE_INFINITY;

  constructor(load: () => Promise<StampRegistry>, log: Pick<Logger, 'info' | 'warn'>, options: BonoRootsOptions = {}) {
    this.load = load;
    this.log = log;
    this.options = { minRefreshMs: 30_000, maxAgeMs: 5 * 60_000, keep: DEFAULT_ROOTS_KEPT, graceMs: DEFAULT_ROOT_GRACE_MS, ...options };
  }

  /** Checkpoint roots accepted now whatever their age. */
  get size(): number {
    return [...this.roots.values()].filter((root) => root.supersededAt === undefined).length;
  }

  /** The registry's period as of the last read (undefined before the first). */
  get currentPeriod(): number | undefined {
    return this.period;
  }

  /** Reads the registry again now (or joins the read in flight); false if it failed. Never rejects. */
  refresh(now: number): Promise<boolean> {
    if (this.loading) return this.loading;
    this.lastAttempt = now;
    this.loading = this.load()
      .then((registry) => {
        this.learn(registry, now);
        this.lastRead = now;
        return true;
      })
      .catch((error: unknown) => {
        this.log.warn(`stamps: cannot read the registry's bonos (${error instanceof Error ? error.constructor.name : 'error'})`);
        return false;
      })
      .finally(() => {
        this.loading = undefined;
      });
    return this.loading;
  }

  private learn(registry: StampRegistry, now: number): void {
    const { keep } = this.options;
    if (!Number.isSafeInteger(registry.leaves) || registry.leaves < this.leaves) throw new Error('bonos: the tree shrank');
    if (!Number.isSafeInteger(registry.period) || (this.period !== undefined && registry.period < this.period)) throw new Error('registry: the period went back');
    if (this.period !== undefined && registry.period !== this.period) {
      this.periodSince = now;
      this.log.info(`stamps: the registry is at period ${registry.period}`);
    }
    this.period = registry.period;
    const last = checkpointLeaves(registry.leaves);
    if (last === checkpointLeaves(this.leaves) && this.roots.size > 0) {
      this.leaves = registry.leaves;
      return;
    }
    this.leaves = registry.leaves;
    // The last `keep` checkpoints (computed only if new), then every other one is superseded as of now.
    const kept = new Set<string>();
    for (let leaves = last; leaves > 0 && kept.size < keep; leaves -= CHECKPOINT_LEAVES) {
      const known = [...this.roots].find(([, root]) => root.leaves === leaves)?.[0];
      const root = known ?? registry.rootAt(leaves);
      if (known === undefined) this.roots.set(root, { leaves, supersededAt: undefined });
      kept.add(root);
    }
    for (const [root, entry] of this.roots) if (!kept.has(root) && entry.supersededAt === undefined) entry.supersededAt = now;
    for (const root of this.roots.keys()) {
      if (this.roots.size <= MAX_REMEMBERED) break;
      this.roots.delete(root); // the oldest first (insertion order)
    }
    this.log.info(`stamps: the bonos tree has ${registry.leaves} leaves, last checkpoint at ${last}`);
  }

  private judge(root: string, period: number, now: number): 'known' | 'stale' | 'unknown' {
    const { graceMs } = this.options;
    const entry = this.roots.get(root);
    if (!entry || this.period === undefined || period > this.period) return 'unknown';
    if (entry.supersededAt !== undefined && now - entry.supersededAt >= graceMs) return 'stale';
    if (period === this.period) return 'known';
    return period === this.period - 1 && now - this.periodSince < graceMs ? 'known' : 'stale';
  }

  /**
   * Whether a stamp of `root` and `period` is acceptable at `now`. Something unknown is read for if the last read
   * is older than `minRefreshMs` (or one is in flight).
   */
  async check(root: string, period: number, now: number): Promise<RootCheck> {
    const verdict = this.judge(root, period, now);
    if (verdict !== 'unknown') {
      // Keep up with the registry while stamps come, so that what is superseded stops being accepted.
      if (!this.loading && now - this.lastRead >= this.options.maxAgeMs && now - this.lastAttempt >= this.options.minRefreshMs) void this.refresh(now);
      return verdict;
    }
    if (!this.loading && now - this.lastAttempt < this.options.minRefreshMs) return { readableInMs: this.lastAttempt + this.options.minRefreshMs - now };
    const ok = await this.refresh(now);
    const after = this.judge(root, period, now);
    if (after !== 'unknown') return after;
    return ok ? 'unknown' : 'unavailable';
  }
}
