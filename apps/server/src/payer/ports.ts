// Wires the payer (payer.ts) to the operator wallet and the real chain. No logic of its own: decisions
// live in payer.ts (unit-tested) and chain/midnight.ts; this glue is exercised on devnet
// (test-devnet/payer.devnet.ts).
import { ctx as ctxOf, expiryCandidates, leaf as leafOf, NO_EXPIRY, Plan, registryPeriod } from '@nightmail/midnight';
import { NotAClientTxError, withClientTx } from '../chain/clientTx.ts';
import { guaranteedOnly, screenSponsored, type TxStage } from '../chain/relayable.ts';
import { readRegistryAddress, readTokenContract, type ServerConfig } from '../config.ts';
import { openChain, type Chain } from '../chain/midnight.ts';
import { bonoLeafFinder, registryWitnesses, type RegistryPrivateState } from '../chain/registry.ts';
import type { OperatorWallet } from '../wallet/operatorWallet.ts';
import { loadOrCreateSecret } from '../wallet/storage.ts';
import { InvalidTransactionError, type PayerLog, type PayerPorts, type RegistryPort } from './payer.ts';

/** The data dir doesn't match the chain (operator key, contract); restarting won't fix it. */
export class PayerConfigError extends Error {}

const sameBytes = (a: Uint8Array, b: Uint8Array) => Buffer.from(a).equals(Buffer.from(b));

/**
 * The ledger's error for a transaction whose declared gas exceeds the block limits ("exceeded block limit in
 * transaction fee computation", ledger-v9 1.0.2), anywhere in the cause chain.
 */
export function overBlockLimit(e: unknown): boolean {
  for (let cause = e, depth = 0; cause !== undefined && cause !== null && depth < 8; depth++) {
    const message = cause instanceof Error ? cause.message : typeof cause === 'string' ? cause : '';
    if (/exceeded block limit|exceeding the block limit/.test(message)) return true;
    cause = cause instanceof Error ? cause.cause : undefined;
  }
  return false;
}

/**
 * A client transaction as the wallet adopts it: 'Unbound' (proved) or 'Finalized' (proved and sealed by the user),
 * wallet-sdk-facade 5.0.1. InvalidTransactionError if it is neither.
 */
function withTx<T>(bytes: Uint8Array, use: Parameters<typeof withClientTx<T>>[1]): T {
  try {
    return withClientTx(bytes, use);
  } catch (e) {
    if (e instanceof NotAClientTxError) throw new InvalidTransactionError(e.message);
    throw e;
  }
}

/**
 * The registry deployed on this network (contracts.json), with the operator key (`operator-sk`) used to
 * prove issueBono. null if nothing is deployed yet: the payer then only relays.
 */
export async function openRegistry(
  config: Pick<ServerConfig, 'network' | 'dataDir'>, chain: Pick<Chain, 'contract' | 'indexedTime'>, log: PayerLog,
): Promise<RegistryPort | null> {
  let address: string;
  try {
    address = readRegistryAddress(config);
  } catch (e) {
    log.info(`issue is disabled: ${e instanceof Error ? e.message : 'no deployed registry'}`);
    return null;
  }
  // Never created here: the deployment creates the operator key and commits it to the contract.
  const opSk = new Uint8Array(loadOrCreateSecret(config.dataDir, 'operator-sk', () => {
    throw new PayerConfigError(`operator-sk is missing in ${config.dataDir} (the deployment creates it)`);
  }).value);
  const registry = await chain.contract('registry', registryWitnesses());
  if (!(await registry.exists(address))) throw new PayerConfigError(`contracts.json is stale: no registry at ${address} on ${config.network}`);
  if (!sameBytes(registry.module.pureCircuits.operatorKey(opSk), (await registry.ledgerState(address)).operatorPk)) {
    throw new PayerConfigError('operator-sk is not the operator key of the deployed registry');
  }
  // issueBono and advancePeriod only read operatorSecret; the other witnesses are never called.
  const privateState: RegistryPrivateState = {
    bono: { s: new Uint8Array(32), k: 0n, plan: Plan.free, validUntil: NO_EXPIRY }, j: 0n, opSk,
  };
  return {
    address,
    prepare: (circuit, args) => registry.prepare(address, circuit, privateState, args),
    hasBonos: async (bonos) => {
      const state = await registry.state(address);
      const has = bonoLeafFinder(state.data);
      // A leaf carries the last period it is good for, set from the registry's period when it was inserted.
      const expiries = expiryCandidates(registryPeriod(state));
      const ctx = ctxOf(address);
      return bonos.map(({ id, plan }) => expiries.some((validUntil) => has(leafOf(ctx, id, plan, validUntil))));
    },
    period: async () => registryPeriod(await registry.state(address)),
    indexedTime: () => chain.indexedTime(),
  };
}

/** Payer ports over an already synced wallet. `close` stops following the wallet state. */
export async function openPayerPorts(config: ServerConfig, wallet: OperatorWallet, log: PayerLog): Promise<PayerPorts & { close(): void }> {
  const chain = await openChain(config, wallet);
  let last = await wallet.facade.waitForSyncedState();
  const following = wallet.facade.state().subscribe({ next: (state) => { last = state; }, error: () => {} });
  const registry = await openRegistry(config, chain, log);
  // Mints of the test token are paid for only on test networks (readTokenContract is null elsewhere).
  const token = readTokenContract(config);
  log.info(token ? `mint: test token ${token.address} is sponsored` : 'mint: no test token is sponsored on this network');
  return {
    status: () => ({ synced: last.isSynced, dustCoins: last.dust.availableCoins.length, dustBalance: last.dust.balance(new Date()) }),
    screen: (bytes) => withTx(bytes, (tx, stage) => screenSponsored(tx as never, stage, { registry: registry?.address ?? null, token })),
    guaranteedOnly: (bytes) => withTx(bytes, (tx) => guaranteedOnly(tx as never)),
    estimateFee: async (tx, stage: TxStage = 'Unbound') => {
      let handle;
      try {
        handle = wallet.facade.adoptTransaction(tx, stage);
      } catch {
        throw new InvalidTransactionError(`not a ${stage === 'Unbound' ? 'proved' : 'sealed'} transaction of the current protocol version`);
      }
      try {
        return await wallet.facade.estimateTransactionFee(handle);
      } catch (e) {
        // Declared gas above the block limit (a client choice, see DEFAULT_MAX_FEE in payer.ts): the transaction is
        // invalid, not the wallet unable to pay.
        if (overBlockLimit(e)) throw new InvalidTransactionError('declared gas exceeds the block limit', { cause: e });
        throw e;
      }
    },
    send: (tx, beforeSubmit, onInBlock) => chain.send(tx, beforeSubmit, onInBlock),
    registry,
    close: () => following.unsubscribe(),
  };
}
