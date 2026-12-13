// A contract call the embedded wallet seals for our sponsor (the TestToken faucet and `buyBono`): read the latest
// block's state, build the call (unprovenCall, the same one as contract.proveCall) and prove it on the local proof
// server; for a purchase, also pay its token with the wallet's shielded coins and prove that spend. The result is
// bound (sealed): the sponsor can only add its DUST fee to it, never change it. It does not send anything: the core
// sends it to the relayer, as with registerMailbox and createAlias.
import { CompiledContract } from '@midnight-ntwrk/compact-js';
import { NodeZkConfigProvider } from '@midnight-ntwrk/midnight-js-node-zk-config-provider';
import { type Binding, type PreBinding, type PreProof, type Proof, type SignatureEnabled, Transaction } from '@midnightntwrk/ledger-v9';
import { WalletTransaction } from '@midnightntwrk/wallet-sdk';
import { type CallStates, uint } from '@nightmail/midnight';
import { indexerGql, invalid, latestStates, MAX_INDEXER_RESPONSE_BYTES } from './contract.ts';
import { callTtl, NO_WALLET_KEY, requireFresh, stage, unprovenCall } from './prove.ts';
import { proveTransaction } from './prover.ts';
import type { HandlerContext } from './rpc.ts';
import type { InitializeParams } from './protocol/InitializeParams.ts';
import { currentState, insufficientFunds, isInsufficientFunds, type OpenWallet, syncedState } from './wallet.ts';

/** Amount in base units (Uint<64> in decimal, > 0). */
export function amountOf(value: unknown): bigint {
  if (typeof value !== 'string' || !/^[1-9]\d{0,19}$/.test(value)) throw invalid();
  return uint(BigInt(value), 64, 'amount');
}

/** A compiled contract (folder with `contract/`, `keys/` and `zkir/`) ready to call. */
export type Compiled = { compiled: unknown; zk: NodeZkConfigProvider<string> };

export function compiledAt(name: string, dir: string, module: { Contract: new (witnesses: never) => unknown }, witnesses = {}): Compiled {
  return {
    compiled: CompiledContract.make<never>(name, module.Contract as never).pipe(
      CompiledContract.withWitnesses(witnesses as never),
      CompiledContract.withCompiledFileAssets(dir),
    ),
    zk: new NodeZkConfigProvider<string>(dir),
  };
}

export type WalletCall = {
  address: string;
  contract: Compiled;
  circuit: string;
  /** The circuit arguments, or how to derive them from the state read. */
  args: unknown[] | ((states: CallStates) => unknown[]);
  privateState?: unknown;
  /**
   * Build with the wallet's keys? Only needed when the circuit creates a coin for the caller (the faucet:
   * `ownPublicKey()`). Otherwise (buyBono: the only output is the contract's) they are zeroed, as in contract.proveCall.
   */
  walletKeys?: boolean;
  /** Checks on the state read before building (e.g. the circuit's verifier key). */
  check?: (states: CallStates) => void;
};

/** The proven call (unbound), the state it was built against and until when it can enter a block. */
export type Proven = { proven: Uint8Array; states: CallStates; ttl: Date };

/** The transaction stages, by the markers `Transaction.deserialize` takes. */
export const readUnbound = (bytes: Uint8Array) => Transaction.deserialize<SignatureEnabled, Proof, PreBinding>('signature', 'proof', 'pre-binding', bytes);
export const readUnproven = (bytes: Uint8Array) => Transaction.deserialize<SignatureEnabled, PreProof, PreBinding>('signature', 'pre-proof', 'pre-binding', bytes);
export const readSealed = (bytes: Uint8Array) => Transaction.deserialize<SignatureEnabled, Proof, Binding>('signature', 'proof', 'binding', bytes);

const proverLink = (init: InitializeParams, context: HandlerContext) =>
  ({ origin: init.endpoints.proofServer, signal: context.signal, log: () => {} });

async function keysOf(wallet: OpenWallet, useWallet: boolean) {
  const s = await syncedState(wallet); // also requires the wallet to be synced
  if (!useWallet) return { coinPublicKey: NO_WALLET_KEY, encryptionPublicKey: NO_WALLET_KEY };
  return { coinPublicKey: s.coinPublicKey.toHexString(), encryptionPublicKey: s.encryptionPublicKey.toHexString() };
}

/** Reads the state, builds the call and proves it. Nothing is spent. */
export async function buildAndProve(wallet: OpenWallet, init: InitializeParams, context: HandlerContext, call: WalletCall): Promise<Proven> {
  const keys = await keysOf(wallet, call.walletKeys ?? true);
  stage(context, 'reading-state');
  const states = await latestStates(indexerGql(init.endpoints.indexer, context.signal, MAX_INDEXER_RESPONSE_BYTES, 'pay'), call.address);
  requireFresh(states.blockTimestamp);
  call.check?.(states);
  stage(context, 'building');
  const ttl = callTtl(states.blockTimestamp);
  const args = typeof call.args === 'function' ? call.args(states) : call.args;
  const unproven = await unprovenCall(init.network, {
    contract: call.contract, address: call.address, circuit: call.circuit, args, privateState: call.privateState, ...keys,
  }, states, ttl);
  stage(context, 'proving');
  const proven = await proveTransaction(unproven, call.contract.zk, proverLink(init, context));
  return { proven, states, ttl };
}

/** Seals a proven call that needs no payment (the faucet's mint): bound as it is. */
export const sealAlone = (proven: Uint8Array): Uint8Array => readUnbound(proven).bind().serialize();

/** A purchase paid by the wallet: the sealed transaction and the wallet's part (unproven), to give its coins back. */
export type Paid = { sealed: Uint8Array; balancing: Uint8Array };

/**
 * Pays the call's shortfall with the wallet's shielded coins (inputs and change; never DUST), proves that spend and
 * seals both parts together. Balancing books the coins until the TTL: if proving or sealing fails they are given
 * back here. Not enough token is INSUFFICIENT_FUNDS (nothing was booked).
 */
export async function payAndSeal(wallet: OpenWallet, init: InitializeParams, context: HandlerContext, call: Proven, zk: Compiled['zk']): Promise<Paid> {
  stage(context, 'paying');
  const version = (await syncedState(wallet)).protocolVersion;
  let balancing;
  try {
    balancing = await wallet.wallet.balanceTransaction(WalletTransaction.adopt('Unbound', readUnbound(call.proven), version), call.ttl);
  } catch (e) {
    throw isInsufficientFunds(e) ? insufficientFunds() : e;
  }
  if (balancing === undefined) throw new Error('The wallet found nothing to pay'); // buyBono always takes a coin
  try {
    const unprovenSpend = balancing.serialize();
    const spend = await proveTransaction(readUnproven(unprovenSpend), zk, proverLink(init, context));
    const sealed = readUnbound(call.proven).bind().merge(readUnbound(spend).bind()).serialize();
    return { sealed, balancing: unprovenSpend };
  } catch (e) {
    await wallet.wallet.revertTransaction(balancing).catch(() => {});
    throw e;
  }
}

/** Gives back to the wallet the coins a sealed purchase booked (its `balancing`, as `payAndSeal` returned it). */
export async function giveBack(wallet: OpenWallet, balancing: Uint8Array): Promise<void> {
  const version = (await currentState(wallet.wallet)).protocolVersion;
  await wallet.wallet.revertTransaction(WalletTransaction.adopt('Unproven', readUnproven(balancing), version));
}
