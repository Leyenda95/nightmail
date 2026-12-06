// `wallet.*` methods: validate parameters and drive the open wallet (one per process, shielded only). The logic
// lives in wallet.ts (wallet), walletCall.ts (calls sealed for the sponsor) and buyBono.ts.
import { randomBytes } from 'node:crypto';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { fromHex, toHex } from '@nightmail/midnight';
import { buyBono, handleRelease } from './buyBono.ts';
import { contractAddress, invalid, isObject, publicErrors } from './contract.ts';
import type { Handler, HandlerContext } from './rpc.ts';
import type { InitializeParams } from './protocol/InitializeParams.ts';
import type { WalletFaucetResult } from './protocol/WalletFaucetResult.ts';
import type { WalletOpenResult } from './protocol/WalletOpenResult.ts';
import { AppError, codes } from './codes.ts';
import { balanceOf, currentState, type OpenWallet, openWallet, waitForSync, walletUnavailable, withTimeout } from './wallet.ts';
import { amountOf, buildAndProve, type Compiled, compiledAt, sealAlone } from './walletCall.ts';

export { amountOf };

/**
 * Cap on one wallet open. A real open takes well under a minute; this only catches an SDK start that never ends (an
 * indexer or node that accepts the connection and never answers), which every later open would otherwise join forever.
 * Above the core's `WALLET_OPEN` deadline (3 min), so a retry from the core still joins the open in progress, and
 * below the core's last retry (4 calls x 3 min), so that retry gets this answer.
 */
export const OPEN_TIMEOUT_MS = 10 * 60_000;


function openParams(params: unknown) {
  if (!isObject(params) || typeof params.stateDir !== 'string' || !path.isAbsolute(params.stateDir)) throw invalid();
  return { seed: fromHex(params.seed, 32, 'seed'), stateKey: fromHex(params.stateKey, 32, 'stateKey'), stateDir: params.stateDir };
}

/** Compiled TestToken: only the faucet uses it (test networks). Loaded on first use. */
let testToken: Promise<Compiled> | undefined;
function loadTestToken(): Promise<Compiled> {
  testToken ??= (async () => {
    const entry = import.meta.resolve('@nightmail/contracts/managed/token/contract/index.js');
    return compiledAt('token', fileURLToPath(new URL('../', entry)), await import(entry));
  })();
  return testToken;
}

/** The request context with a signal that is also aborted when the wallet closes. */
const withWallet = (wallet: OpenWallet, context: HandlerContext): HandlerContext =>
  ({ ...context, signal: AbortSignal.any([context.signal, wallet.signal]) });

/**
 * `wallet.faucet`: TestToken for the wallet's own shielded key (`mint(amount, random nonce)`), test networks only.
 * Returns the sealed mint: the core sends it to the relayer, whose payer adds the DUST fee. Not idempotent (each call
 * is a new mint), and it books no coins, so nothing is recorded.
 */
async function faucet(wallet: OpenWallet, init: InitializeParams, params: unknown, context: HandlerContext): Promise<WalletFaucetResult> {
  if (!isObject(params)) throw invalid();
  const address = contractAddress({ contractAddress: params.tokenAddress });
  const amount = amountOf(params.amount);
  const contract = await loadTestToken();
  const call = await buildAndProve(wallet, init, withWallet(wallet, context), {
    address, contract, circuit: 'mint', args: [amount, new Uint8Array(randomBytes(32))],
  });
  return { tx: toHex(sealAlone(call.proven)) };
}

export type WalletHandlers = { handlers: Record<string, Handler>; close: () => Promise<void> };

const opened = (w: OpenWallet): WalletOpenResult => ({
  shieldedAddress: w.shieldedAddress, restored: w.restored, stateDiscarded: w.files.discarded,
});

/**
 * One wallet per process. Opening can take a while (on preprod tens of seconds: fork search, chain probe, state read) and
 * the core may give up waiting and ask again, or close the session meanwhile:
 * - a `wallet.open` while another is still opening waits for that same open and answers with its result;
 * - `wallet.close` (and stdin EOF) while it is opening waits for the open to finish and then closes it, so a wallet
 *   never stays open after a close;
 * - a `wallet.open` while it is closing waits for the close and then opens again (the folder lock is free by then);
 * - but a `wallet.open` that sees another close asked while it waits does not open (`not-open`): the last word was a
 *   close, and no wallet may stay open after it was answered.
 * `already-open` is only answered when the wallet is already open. An open that takes longer than `openTimeoutMs`
 * fails with `UPSTREAM_UNAVAILABLE`; if it ever finishes, that wallet is closed at once.
 */
export function walletHandlers(
  initialized: () => InitializeParams, openFn = openWallet, openTimeoutMs = OPEN_TIMEOUT_MS,
): WalletHandlers {
  let wallet: OpenWallet | null = null;
  let opening: Promise<OpenWallet> | null = null;
  let closing: Promise<void> | null = null;
  /** Closes asked so far: an open that waited across a new one gives up. */
  let closeRequests = 0;
  const open = () => {
    if (!wallet) throw walletUnavailable('not-open');
    return wallet;
  };
  const close = (): Promise<void> => {
    closeRequests++;
    closing ??= (async () => {
      try {
        await opening?.catch(() => {}); // a failed open left nothing to close
        const w = wallet;
        wallet = null;
        await w?.close();
      } finally {
        closing = null;
      }
    })();
    return closing;
  };
  const startOpen = (init: InitializeParams, p: ReturnType<typeof openParams>): Promise<OpenWallet> => {
    const capped = (): Promise<OpenWallet> => {
      const attempt = Promise.resolve().then(() => openFn(init, p));
      return withTimeout(attempt, openTimeoutMs, () => new AppError(codes.UPSTREAM_UNAVAILABLE, 'Wallet open timed out'))
        .catch((e: unknown) => {
          // Given up on: if it finishes after all, nobody owns that wallet, so it is closed (keys wiped, lock freed).
          attempt.then((late) => late.close()).catch(() => {});
          throw e;
        });
    };
    const started: Promise<OpenWallet> = capped()
      .then((w) => { wallet = w; return w; })
      .finally(() => {
        p.stateKey.fill(0); // WalletFiles keeps its own copy; openWallet wipes the seed
        if (opening === started) opening = null;
      });
    opening = started;
    return started;
  };
  const run = <T>(fn: () => Promise<T>) => publicErrors(fn);

  const handlers: Record<string, Handler> = {
    'wallet.open': (params) => run(async (): Promise<WalletOpenResult> => {
      const init = initialized();
      const p = openParams(params);
      const asked = closeRequests;
      const wipe = () => { p.seed.fill(0); p.stateKey.fill(0); };
      const closedMeanwhile = () => closeRequests !== asked;
      while (closing) await closing.catch(() => {});
      if (closedMeanwhile()) {
        wipe();
        throw walletUnavailable('not-open');
      }
      if (wallet || opening) {
        wipe();
        if (wallet) throw walletUnavailable('already-open');
        // The same open, asked again (the core stopped waiting for the first answer).
        const w = await opening!;
        if (closedMeanwhile()) throw walletUnavailable('not-open'); // the close asked meanwhile closes it
        return opened(w);
      }
      return opened(await startOpen(init, p));
    }),
    'wallet.close': () => run(async () => {
      initialized();
      await close();
      return {};
    }),
    'wallet.sync': (_params, context) => run(async () => {
      initialized();
      const wallet = open();
      return balanceOf(await waitForSync(wallet.wallet, withWallet(wallet, context)));
    }),
    'wallet.balance': () => run(async () => {
      initialized();
      return balanceOf(await currentState(open().wallet));
    }),
    'wallet.faucet': (params, context) => run(async () => { const init = initialized(); return faucet(open(), init, params, context); }),
    'wallet.buyBono': (params, context) => run(async () => { const init = initialized(); return buyBono(open(), init, params, context); }),
    'wallet.releasePurchase': (params) => run(async () => { initialized(); return handleRelease(open(), params); }),
  };
  return { handlers, close };
}
