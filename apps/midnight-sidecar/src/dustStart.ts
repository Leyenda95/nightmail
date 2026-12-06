// Where the DUST part of the embedded wallet starts syncing.
//
// A chain that crossed the ledger-v9 fork (preprod) re-emitted every DUST coin as ledger-v9 events when it crossed. At
// that hand-over the SDK throws the whole ledger-v8 DUST state away (`makeCrossLedgerMigration`, dust-wallet
// v2/Migration.js) and rebuilds the DUST from those re-emitted events. So the ledger-v8 part of the DUST history is
// replayed only to be discarded: with `skipLedgerV8DustHistory` the SDK finds where the fork is and starts there with
// the same empty state the hand-over would leave (`parkedStateAt`, dust-wallet DustWallet.js). The balance and the
// spendable coins come out the same, for a new seed and for a restored one. What is lost is the ledger-v8 DUST
// transaction history, which this wallet keeps only in memory and never shows.
import {
  CustomForkingDustWallet, DustWallet, dustVariantConfigurations, dustWalletProbes, peekProtocolVersion, type DustTimelineStartProbe,
} from '@midnightntwrk/wallet-sdk/dust';
import { V1Builder } from '@midnightntwrk/wallet-sdk/dust/v1';
import { V2Builder } from '@midnightntwrk/wallet-sdk/dust/v2';

type DustConfiguration = Parameters<typeof DustWallet>[0];
type TimelineStart = Awaited<ReturnType<DustTimelineStartProbe>>;

/** The SDK's own cap on the same search during a fresh start (`timelineStartTimeout`, dust-wallet DustWallet.js). */
const SEARCH_MS = 30_000;

/** The wallet configuration with the ledger-v8 DUST history skipped on fresh starts (a restore is unaffected). */
export function skippingLedgerV8Dust<T extends object>(cfg: T): T & { skipLedgerV8DustHistory: true } {
  return { ...cfg, skipLedgerV8DustHistory: true };
}

/**
 * Is this saved DUST state one the hand-over at the fork throws away? It declares a protocol version below
 * `forks.v9`: either a ledger-v8 state still replaying the old history, or an empty state that never synced (version
 * 0). A state that declares no version (unreadable, or older than the field) is left to the normal restore.
 */
export function discardedAtFork(serialized: string, forks: { v9: bigint }): boolean {
  const version = peekProtocolVersion(serialized);
  return version._tag === 'Some' && version.value < forks.v9;
}

/**
 * Where the DUST timeline crosses `forks.v9`, or null if the search finds nothing, fails or takes too long (a chain
 * born on ledger-v9, one still below the fork, an indexer that does not answer).
 */
export async function findForkStart(
  cfg: DustConfiguration,
  search: DustTimelineStartProbe | null = dustWalletProbes(skippingLedgerV8Dust(cfg)).dustTimelineStartProbe ?? null,
  timeoutMs = SEARCH_MS,
): Promise<TimelineStart | null> {
  if (!search) return null;
  let timer: NodeJS.Timeout | undefined;
  const timeout = new Promise<null>((resolve) => { timer = setTimeout(() => resolve(null), timeoutMs); });
  try {
    const found = await Promise.race([search().catch(() => null), timeout]);
    return found?._tag === 'Some' ? found : null;
  } finally {
    clearTimeout(timer);
  }
}

/**
 * The SDK's `DustWallet(cfg)`, built the way its docs show for a composition (`dustWalletProbes`), whose fresh start
 * begins at `start` (already searched) instead of searching again.
 */
export function dustWalletAt(cfg: DustConfiguration, start: TimelineStart) {
  const { v1, v2, migration } = dustVariantConfigurations(cfg);
  return CustomForkingDustWallet(
    { ...cfg, ...dustWalletProbes(cfg), dustTimelineStartProbe: async () => start },
    { builder: new V1Builder().withDefaults(), configuration: v1 },
    { builder: new V2Builder().withDefaults().withMigration(migration), configuration: v2 },
  );
}
