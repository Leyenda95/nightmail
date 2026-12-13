// The historic roots of NightMailRegistry's `bonos` tree: a send stamp proves membership against one of
// them. Any historic root is accepted: bonos are never revoked and the stamp's nullifier carries its day, so an old
// root gives nothing more (the app uses a "checkpoint" root shared by 16 bonos, for privacy).
//
// The registry sync (registry/sync.ts) does not read the blocks of `issueBono`/`buyBono`, the only ones that change
// the tree, and its states carry only the current root; so the roots are read here, from the registry's whole state
// (`bonos.history()`), at startup and again when a stamp brings a root not seen yet, at most once per
// `minRefreshMs` (a stamp with a made-up root cannot make the server query the indexer more often). One read at a
// time: requests arriving meanwhile wait for it. The set only grows (one root per bono issued, at most 2^20).
import { decodeState, type GraphQL, IndexerError, ledger } from '@nightmail/midnight';
import type { Logger } from '../log.ts';

/** A root as the verifier gives it: the field element in 64 hex digits, most significant first. */
export const rootHex = (field: bigint): string => field.toString(16).padStart(64, '0');

const STATE = `query ($address: HexEncoded!) { contract(address: $address) { state } }`;

/** Every root the registry's `bonos` tree has had, from its latest state at the indexer. */
export function indexerBonoRoots(gql: GraphQL, registryAddress: string): () => Promise<string[]> {
  return async () => {
    const body = (await gql(STATE, { address: registryAddress })) as { data?: { contract?: { state?: unknown } | null } } | null;
    const state = body?.data?.contract?.state;
    if (typeof state !== 'string') throw new IndexerError('indexer: no registry state');
    const history = ledger(decodeState(state).data).bonos.history();
    const roots: string[] = [];
    for (let next = history.next(); !next.done; next = history.next()) roots.push(rootHex(next.value.field));
    return roots;
  };
}

/**
 * `known`; `unknown` (not a root as of a read made for it); `unavailable` (unknown, and that read failed); or, for a
 * root unknown while the last read is too recent to read again, in how many milliseconds it may be read again: the
 * root may be newer than that read (a bono issued since), so it is not taken as invalid (the sender can come back).
 */
export type RootCheck = 'known' | 'unknown' | 'unavailable' | { readableInMs: number };

export class BonoRoots {
  private readonly load: () => Promise<Iterable<string>>;
  private readonly log: Pick<Logger, 'info' | 'warn'>;
  private readonly minRefreshMs: number;
  private readonly roots = new Set<string>();
  private loading: Promise<boolean> | undefined;
  private lastAttempt = Number.NEGATIVE_INFINITY;

  constructor(load: () => Promise<Iterable<string>>, log: Pick<Logger, 'info' | 'warn'>, { minRefreshMs = 30_000 } = {}) {
    this.load = load;
    this.log = log;
    this.minRefreshMs = minRefreshMs;
  }

  get size(): number {
    return this.roots.size;
  }

  /** Reads them again now (or joins the read in flight); false if it failed. Never rejects. */
  refresh(now: number): Promise<boolean> {
    if (this.loading) return this.loading;
    this.lastAttempt = now;
    this.loading = this.load()
      .then((roots) => {
        const before = this.roots.size;
        for (const root of roots) this.roots.add(root);
        if (this.roots.size !== before) this.log.info(`stamps: ${this.roots.size} bonos roots known`);
        return true;
      })
      .catch((error: unknown) => {
        this.log.warn(`stamps: cannot read the bonos roots (${error instanceof Error ? error.constructor.name : 'error'})`);
        return false;
      })
      .finally(() => {
        this.loading = undefined;
      });
    return this.loading;
  }

  /**
   * Whether `root` is a root of the tree: read again if unknown and the last read is older than `minRefreshMs`
   * (or one is in flight). `unavailable`: unknown, and that read failed. `{ readableInMs }`: unknown, and too soon
   * to read again.
   */
  async check(root: string, now: number): Promise<RootCheck> {
    if (this.roots.has(root)) return 'known';
    if (!this.loading && now - this.lastAttempt < this.minRefreshMs) return { readableInMs: this.lastAttempt + this.minRefreshMs - now };
    const ok = await this.refresh(now);
    if (this.roots.has(root)) return 'known';
    return ok ? 'unknown' : 'unavailable';
  }
}
