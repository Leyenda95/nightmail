// Which client transactions the public relayer accepts: exactly one call to one of our contracts, to a circuit a user
// may call, with no fallible transcript and a ttl that leaves time to land in a block. Three kinds (chain/relayable.ts):
//   call      registerMailbox / createAlias on the registry: moving no value, unsealed
//   purchase  buyBono on the registry: sealed by the user, with the exact purchase offer, balanced
//   mint      mint on the test token (only when one is configured, i.e. on test networks): the exact mint offer
// The node checks the proof and execution against state: since everything is in the guaranteed part, a bad proof or a
// failing transcript is a mempool rejection with no fee (verified on devnet: test-devnet/payer.devnet.ts and the 4.0
// rehearsal). Validating them here isn't possible with the SDK (`LedgerState.updateIndex` drops the verifier keys).
// No SDK: only the shape (fields) of the ledger-v9 `Transaction` is inspected, plus `imbalances`, so test doubles work too.
import {
  circuitName, MINT_CIRCUIT, onlyCall, PURCHASE_CIRCUIT, type RelayProblem, screenSponsored, type SponsorKind,
  type SponsoredContracts, type TxShape, type TxStage,
} from '../chain/relayable.ts';

/** Registry circuits a user calls through the relayer without moving value (the rest are operator-only). */
export const RELAYABLE_CIRCUITS = ['registerMailbox', 'createAlias'] as const;

/**
 * Size caps by kind (bytes of the client transaction, before the payer adds its DUST). A plain call is ~6 KiB and a
 * mint ~11 KiB; a purchase is 21.5 KB with one input and ~5 KB more per extra input (4.0 rehearsal), so 64 KiB fits
 * MAX_PURCHASE_INPUTS (46.5 KB estimated) with room for the estimate being off.
 */
export const MAX_CALL_TX_BYTES = 32 * 1024;
export const MAX_PURCHASE_TX_BYTES = 64 * 1024;

/**
 * Allowed intent ttl relative to now. The app sets "(time of the last read block + 30 min) rounded down to
 * 10 min", i.e. 20-30 min ahead (sidecar `callTtl`, whose test checks it always fits here). Under 10 min it may
 * expire in the queue (-> `unknown`, counted against the cap without a fee and freeing the slot); the app never
 * sets more than 35 min (5 min of clock slack).
 */
export const TTL_MIN_AHEAD_MS = 10 * 60_000;
export const TTL_MAX_AHEAD_MS = 35 * 60_000;

/** Why a transaction is not forwarded to the payer. The last four came with purchases and mints. */
export type RelayRefusal =
  | 'not-one-call' | 'moves-value' | 'wrong-contract' | 'wrong-circuit' | 'fallible-transcript' | 'bad-ttl'
  | 'bad-offer' | 'unbalanced' | 'wrong-stage' | 'too-large';

/** Our contracts as the relayer sees them: the registry, and the test token on test networks (null elsewhere). */
export type RelayContracts = { registry: string; token?: { address: string; color: string } | null };

type IntentShape = { actions?: readonly unknown[]; ttl?: unknown } & Record<string, unknown>;
type Shape = TxShape & { intents?: Map<number, IntentShape> };

/** Optional facts about the bytes: how they were sealed, and their size. Absent: unsealed, size not checked. */
export type Received = { stage?: TxStage; bytes?: number };

function onlyIntent(tx: Shape): IntentShape | undefined {
  const intents = [...(tx.intents?.values() ?? [])];
  return intents.length === 1 ? intents[0] : undefined;
}

/** ttl of the only intent in Unix ms; undefined unless there is a single intent with a valid date. */
export function intentTtlMs(tx: Shape): number | undefined {
  const ttl = onlyIntent(tx)?.ttl;
  const ms = ttl instanceof Date ? ttl.getTime() : Number.NaN;
  return Number.isFinite(ms) ? ms : undefined;
}

function ttlFits(tx: Shape, now: number): boolean {
  const ttl = intentTtlMs(tx);
  return ttl !== undefined && ttl >= now + TTL_MIN_AHEAD_MS && ttl <= now + TTL_MAX_AHEAD_MS;
}

/** Which kind the call is, or why it is not one of ours. */
function kindOf(call: { address?: unknown; entryPoint?: unknown }, contracts: RelayContracts): SponsorKind | RelayRefusal {
  const name = circuitName(call.entryPoint);
  if (call.address === contracts.registry) {
    if ((RELAYABLE_CIRCUITS as readonly unknown[]).includes(name)) return 'call';
    return name === PURCHASE_CIRCUIT ? 'purchase' : 'wrong-circuit';
  }
  const token = contracts.token ?? null;
  if (token === null || call.address !== token.address) return 'wrong-contract';
  return name === MINT_CIRCUIT ? 'mint' : 'wrong-circuit';
}

/** The payer's reasons as the relayer words them (anything that moves value the wrong way is `moves-value`). */
const REFUSAL_OF: Record<RelayProblem, RelayRefusal> = {
  'unshielded-offer': 'moves-value', 'dust-actions': 'moves-value', 'zswap-offer': 'moves-value', 'no-call': 'not-one-call',
  'bad-offer': 'bad-offer', 'mint-too-large': 'bad-offer', unbalanced: 'unbalanced', 'wrong-stage': 'wrong-stage',
  'fallible-transcript': 'fallible-transcript',
};

const sizeCap = (kind: SponsorKind) => (kind === 'purchase' ? MAX_PURCHASE_TX_BYTES : MAX_CALL_TX_BYTES);

/**
 * null if the transaction may be forwarded to the payer, else the reason. `contracts`: our registry address (hex), or
 * the registry and the test token; `now`: Unix ms. The shape rules come before the size and the ttl.
 */
export function checkRelayable(tx: Shape, contracts: string | RelayContracts, now: number, received: Received = {}): RelayRefusal | null {
  const ours: RelayContracts = typeof contracts === 'string' ? { registry: contracts } : contracts;
  if (tx.rewards !== undefined) return 'not-one-call';
  const call = onlyCall(tx);
  const sponsored: SponsoredContracts = { registry: ours.registry, token: ours.token ?? null };
  const screened = screenSponsored(tx, received.stage ?? 'Unbound', sponsored);
  const movesValue = typeof screened === 'string' && REFUSAL_OF[screened] === 'moves-value';
  if (!call) return movesValue ? 'moves-value' : 'not-one-call';
  const kind = kindOf(call, ours);
  if (kind !== 'call' && kind !== 'purchase' && kind !== 'mint') return kind;
  // Value moved the wrong way is refused before anything else about the call (an offer on registerMailbox is `moves-value`).
  if (movesValue) return 'moves-value';
  if (call.fallibleTranscript !== undefined) return 'fallible-transcript';
  if (typeof screened === 'string') return REFUSAL_OF[screened];
  if (screened.kind !== kind) return 'bad-offer'; // a purchase or mint without its offer
  if (received.bytes !== undefined && received.bytes > sizeCap(kind)) return 'too-large';
  return ttlFits(tx, now) ? null : 'bad-ttl';
}
