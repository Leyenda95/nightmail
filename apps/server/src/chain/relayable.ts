// Which client transactions the payer agrees to pay for. Three kinds, and nothing else:
//   call      a call to a contract that moves no value (registerMailbox, createAlias), proved but not sealed
//   purchase  buyBono on our registry, sealed by the user: the user's shielded coins pay the plan
//   mint      the test token's `mint`, test networks only: new coins to the user, a bounded amount
// The payer only ever adds DUST to them (tokenKindsToBalance ['dust']) and never signs them.
//
// Why so strict: when signing, the wallet adds its signature to every unshielded input that lacks one, regardless of
// whose it is (wallet-sdk-unshielded-wallet 2.x, `v2/TransactionOps.addSignaturesToOffer`). An unshielded offer
// spending the operator's NIGHT UTXOs (which are public) would walk away with that NIGHT. Client DUST actions have no
// place in a client tx. Shielded (Zswap) offers are allowed only in the two exact shapes the purchase and the mint
// have (measured in the 4.0 rehearsal): all in the guaranteed part, nothing fallible,
// already balanced by the user. A fallible part would let a failing transaction charge us a fee.
// Which contract and circuit may be called is the public relayer's decision (relayer/validate.ts), except for the two
// kinds that carry an offer: the payer checks those itself, since the offer is only acceptable for that call.
// No SDK needed: it inspects the shape (fields) of a ledger-v9 transaction, plus `imbalances`, so test doubles work too.

/** Why a transaction is not paid for. */
export type RelayProblem =
  | 'unshielded-offer' | 'dust-actions' | 'zswap-offer' | 'no-call'
  /** A Zswap offer outside the exact purchase or mint shape (inputs, outputs, receiver, deltas). */
  | 'bad-offer'
  /** A mint of more than MAX_MINT_AMOUNT units. */
  | 'mint-too-large'
  /** Some token other than DUST is not balanced: the node would reject it (no fee), but we don't even try. */
  | 'unbalanced'
  /** Sealed when it must not be (a plain call) or not sealed when it must be (a purchase). */
  | 'wrong-stage'
  /** A call with a fallible part: a failure there would land in a block and charge us the fee. */
  | 'fallible-transcript';

/** 'Unbound': proved, not sealed (`pre-binding`). 'Finalized': proved and sealed by the user (`binding`). */
export type TxStage = 'Unbound' | 'Finalized';
export type SponsorKind = 'call' | 'purchase' | 'mint';
/** A paid-for transaction: its kind (which caps apply) and its stage (how the wallet adopts it). */
export type Screened = { kind: SponsorKind; stage: TxStage };

/** Our contracts. `token` is null off test networks: no mint is paid there. `color`: the token's raw type (hex). */
export type SponsoredContracts = { registry: string | null; token: { address: string; color: string } | null };

/**
 * Inputs (the user's token coins) a purchase may spend. A purchase with one input is 21.5 KB; each more adds ~5 KB
 * (proof of the input), so six fit MAX_PURCHASE_TX_BYTES (relayer/validate.ts) with room to spare.
 */
export const MAX_PURCHASE_INPUTS = 6;
/** Test-token units one mint may create. The app mints exactly this much per press (FAUCET_AMOUNT): ten plans at 100. */
export const MAX_MINT_AMOUNT = 1000n;
export const PURCHASE_CIRCUIT = 'buyBono';
export const MINT_CIRCUIT = 'mint';

type Call = { address?: unknown; entryPoint?: unknown; fallibleTranscript?: unknown };
type Coin = { contractAddress?: unknown };
export type OfferShape = { inputs?: readonly Coin[]; outputs?: readonly Coin[]; transients?: readonly unknown[]; deltas?: Map<unknown, bigint> };
type IntentShape = { actions?: readonly unknown[]; guaranteedUnshieldedOffer?: unknown; fallibleUnshieldedOffer?: unknown; dustActions?: unknown };
export type TxShape = {
  intents?: Map<number, IntentShape>; guaranteedOffer?: OfferShape; fallibleOffer?: Map<number, unknown>; rewards?: unknown;
  imbalances?: (segment: number) => Map<unknown, bigint>;
};

const hasFallibleOffer = (tx: TxShape) => (tx.fallibleOffer?.size ?? 0) > 0;
const hasZswapOffer = (tx: TxShape) => tx.guaranteedOffer !== undefined || hasFallibleOffer(tx);
const hasCall = (i: IntentShape) => (i.actions?.length ?? 0) > 0;

/** What moves value inside an intent, or null. */
function intentProblem(i: IntentShape): RelayProblem | null {
  if (i.guaranteedUnshieldedOffer !== undefined || i.fallibleUnshieldedOffer !== undefined) return 'unshielded-offer';
  return i.dustActions === undefined ? null : 'dust-actions';
}

/** Circuit name; from bytes, only strict UTF-8 with any BOM kept, so malformed names never match an allowed one. */
export function circuitName(entryPoint: unknown): unknown {
  if (!(entryPoint instanceof Uint8Array)) return entryPoint;
  try {
    return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(entryPoint);
  } catch {
    return undefined;
  }
}

/** The transaction's only call (one intent with one action that has an entry point), or undefined. */
export function onlyCall(tx: Pick<TxShape, 'intents'>): Call | undefined {
  const intents = [...(tx.intents?.values() ?? [])];
  const actions = intents.length === 1 ? intents[0]!.actions ?? [] : [];
  const action = actions.length === 1 ? actions[0] as Call : undefined;
  return typeof action === 'object' && action !== null && 'entryPoint' in action ? action : undefined;
}

/** The kind an offer-carrying call would be, from its contract and circuit; undefined if it is none of ours. */
export function offerKindOf(call: Call | undefined, contracts: SponsoredContracts): 'purchase' | 'mint' | undefined {
  if (!call) return undefined;
  const name = circuitName(call.entryPoint);
  if (contracts.registry !== null && call.address === contracts.registry && name === PURCHASE_CIRCUIT) return 'purchase';
  if (contracts.token !== null && call.address === contracts.token.address && name === MINT_CIRCUIT) return 'mint';
  return undefined;
}

const toContract = (coin: Coin, address: string) => coin.contractAddress === address;
const toUser = (coin: Coin) => coin.contractAddress === undefined;

/**
 * The purchase's guaranteed offer: exactly one output to the registry (the price), at most one more output to the
 * user (the change), 1 to MAX_PURCHASE_INPUTS inputs of the user, no transients, and no value left over (every delta
 * zero: what the user puts in is what goes out).
 */
export function purchaseOfferProblem(offer: OfferShape, registry: string): RelayProblem | null {
  const inputs = offer.inputs ?? [];
  const outputs = offer.outputs ?? [];
  const paid = outputs.filter((o) => toContract(o, registry)).length;
  const change = outputs.filter(toUser).length;
  if ((offer.transients ?? []).length !== 0 || paid !== 1 || change > 1 || paid + change !== outputs.length) return 'bad-offer';
  if (inputs.length < 1 || inputs.length > MAX_PURCHASE_INPUTS || !inputs.every(toUser)) return 'bad-offer';
  return [...(offer.deltas ?? new Map()).values()].every((v) => v === 0n) ? null : 'bad-offer';
}

/**
 * The mint's guaranteed offer: exactly one output, to the user, no inputs or transients. Its delta (inputs minus
 * outputs, public) is the minted amount, negative, in the token's color only, and at most MAX_MINT_AMOUNT.
 */
export function mintOfferProblem(offer: OfferShape, color: string): RelayProblem | null {
  const outputs = offer.outputs ?? [];
  if ((offer.inputs ?? []).length !== 0 || (offer.transients ?? []).length !== 0 || outputs.length !== 1 || !toUser(outputs[0]!)) {
    return 'bad-offer';
  }
  const deltas = [...(offer.deltas ?? new Map())].filter(([, v]) => v !== 0n);
  if (deltas.length !== 1 || deltas[0]![0] !== color || deltas[0]![1] >= 0n) return 'bad-offer';
  return -deltas[0]![1] > MAX_MINT_AMOUNT ? 'mint-too-large' : null;
}

/**
 * Whether every token but DUST balances in the guaranteed segment (0) and in every intent's segment. DUST is what we
 * add. A transaction that cannot be asked (`imbalances` missing or throwing) is not balanced.
 */
export function balanced(tx: TxShape): boolean {
  if (typeof tx.imbalances !== 'function') return false;
  const segments = new Set([0, ...(tx.intents?.keys() ?? [])]);
  try {
    for (const segment of segments) {
      for (const [type, value] of tx.imbalances(segment)) {
        const tag = (type as { tag?: unknown } | null)?.tag;
        if (tag !== 'dust' && value !== 0n) return false;
      }
    }
    return true;
  } catch {
    return false;
  }
}

/** For a transaction with a guaranteed offer: whether it is our purchase or mint, in the right shape and balanced. */
function offerProblem(tx: TxShape, kind: 'purchase' | 'mint', contracts: SponsoredContracts): RelayProblem | null {
  const offer = tx.guaranteedOffer!;
  const shape = kind === 'purchase' ? purchaseOfferProblem(offer, contracts.registry!) : mintOfferProblem(offer, contracts.token!.color);
  if (shape) return shape;
  return balanced(tx) ? null : 'unbalanced';
}

/**
 * Whether the payer pays for it, and as what. `tx` is a client ledger-v9 `Transaction` before we add anything,
 * read at `stage`. A plain call must come unsealed; a purchase must come sealed, so
 * we can only add to it; a mint may come either way. Anything that moves value outside those shapes is refused.
 */
export function screenSponsored(tx: TxShape, stage: TxStage, contracts: SponsoredContracts): Screened | RelayProblem {
  if (tx.rewards !== undefined) return 'no-call';
  const intents = [...(tx.intents?.values() ?? [])];
  const moved = intents.map(intentProblem).find((p) => p !== null);
  if (moved) return moved;
  // Everything we pay for runs in the guaranteed part (the relayer checks it too: the payer does not rely on it).
  const actions = intents.flatMap((i) => i.actions ?? []);
  if (actions.some((a) => typeof a === 'object' && a !== null && (a as Call).fallibleTranscript !== undefined)) return 'fallible-transcript';
  if (!hasZswapOffer(tx)) {
    if (!intents.some(hasCall)) return 'no-call';
    return stage === 'Unbound' ? { kind: 'call', stage } : 'wrong-stage';
  }
  const kind = offerKindOf(onlyCall(tx), contracts);
  if (!kind || hasFallibleOffer(tx) || tx.guaranteedOffer === undefined) return 'zswap-offer';
  if (kind === 'purchase' && stage !== 'Finalized') return 'wrong-stage';
  return offerProblem(tx, kind, contracts) ?? { kind, stage };
}

/**
 * Whether every call runs entirely in the guaranteed part (no fallible transcript) AND there is no shielded offer. The
 * payer's early answer (payer.ts) rests on such a transaction (a plain call, without offers) having applied once it is
 * in a block: the node should check the guaranteed part again when building the block, with that block's time, and
 * there is no fallible part that could fail inside one (test-devnet/inblock.devnet.ts checks it against a node). A block
 * can still be dropped before finality, which the app covers by checking the address again once final. Anything else
 * (a fallible part, an action that is not a recognizable call, a purchase or a mint) is answered only when final.
 */
export function guaranteedOnly(tx: { intents?: Map<number, { actions?: readonly unknown[] }>; guaranteedOffer?: unknown; fallibleOffer?: Map<number, unknown> }): boolean {
  if (hasZswapOffer(tx as TxShape)) return false;
  const actions = [...(tx.intents?.values() ?? [])].flatMap((i) => i.actions ?? []);
  return actions.length > 0 && actions.every((a) => typeof a === 'object' && a !== null && 'fallibleTranscript' in a
    && (a as { fallibleTranscript?: unknown }).fallibleTranscript === undefined);
}

/**
 * null if a plain call (no offers) can be paid for, otherwise the reason. Kept for the plain-call path: equivalent to
 * `screenSponsored` with no purchase or mint possible.
 */
export function relayProblem(tx: TxShape): RelayProblem | null {
  const screened = screenSponsored(tx, 'Unbound', { registry: null, token: null });
  return typeof screened === 'string' ? screened : null;
}
