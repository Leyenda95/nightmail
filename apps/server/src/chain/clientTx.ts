// Reads a client transaction as the relayer and the payer receive it: proved and either unsealed ('Unbound', what the
// app sends for registerMailbox and createAlias) or sealed by the user ('Finalized', the purchase and possibly the mint).
// The serialized header names the binding (`embedded-fr` unsealed, `pedersen-schnorr` sealed), so at most one of the
// two reads succeeds (checked on the rehearsal's real sealed purchase, test/relayable-sponsored.test.ts).
import { Transaction } from '@midnightntwrk/ledger-v9';
import type { TxStage } from './relayable.ts';

/** The bytes are not a proved transaction of the current protocol version, sealed or not. */
export class NotAClientTxError extends Error {}

export function readClientTx(bytes: Uint8Array): { tx: Transaction<any, any, any>; stage: TxStage } {
  try {
    return { tx: Transaction.deserialize('signature', 'proof', 'pre-binding', bytes), stage: 'Unbound' };
  } catch {
    // not unsealed: try sealed
  }
  try {
    return { tx: Transaction.deserialize('signature', 'proof', 'binding', bytes), stage: 'Finalized' };
  } catch {
    throw new NotAClientTxError('not a proved transaction of the current protocol version');
  }
}

/**
 * The fields the rules read (chain/relayable.ts), each read once: every read of a field of the WASM object is a copy.
 * `imbalances` still calls into the transaction, so use the view only while the transaction is alive.
 */
export function txView(tx: Transaction<any, any, any>) {
  return {
    intents: tx.intents, guaranteedOffer: tx.guaranteedOffer, fallibleOffer: tx.fallibleOffer, rewards: tx.rewards,
    imbalances: (segment: number) => tx.imbalances(segment),
  };
}

/**
 * Reads the bytes (readClientTx), passes the view and the stage to `use`, and frees the transaction afterwards.
 * `use` must stay synchronous: a promise it returned would still touch the view after the free (use-after-free).
 */
export function withClientTx<T>(bytes: Uint8Array, use: (view: ReturnType<typeof txView>, stage: TxStage) => T): T {
  const { tx, stage } = readClientTx(bytes);
  try {
    return use(txView(tx), stage);
  } finally {
    (tx as { free?: () => void }).free?.(); // wasm-bindgen object; not in the typings
  }
}
