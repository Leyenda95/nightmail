// One-line log for the wallet SDK's sync errors.
//
// Each of the three wallets (shielded, unshielded, dust) prints a failed sync pass itself, with Effect's
// `Console.error(error)`, and then retries it on its own backoff. That dumped a 13-line stack whose message is
// "[object ErrorEvent]": the indexer client keeps only `String(event)` of the WebSocket error. Effect's default
// console calls the global `console.error` each time, so the payer reformats those calls here. Only the printing
// changes: the SDK's retry and its `isConnected` flag (the connection watch) stay as they are.

const MAX_DETAIL = 200;

/** Which wallet failed, from the SDK package in the stack (its error does not say). */
function walletOf(stack: string): string | undefined {
  const m = /wallet-sdk-(shielded|unshielded-wallet|dust-wallet)\/dist\//.exec(stack);
  return m?.[1]?.replace(/-wallet$/, '');
}

/** First line of `text`, URLs cut to scheme and host (no path, no query, so no key), at most MAX_DETAIL characters. */
function brief(value: unknown): string {
  const line = (String(value).split('\n')[0] ?? '').replace(/\b([a-z][a-z0-9+.-]*:\/\/[^/?#\s'"]+)[^\s'"]*/gi, (_, base: string) => `${base}/…`);
  return line.length > MAX_DETAIL ? `${line.slice(0, MAX_DETAIL)}…` : line;
}

/**
 * The line to print for `console.error(...args)` when it is the SDK reporting a failed sync pass (a single `Error`
 * tagged `Wallet.Sync`), else undefined.
 */
export function describeWalletSyncError(args: unknown[]): string | undefined {
  const [err] = args;
  if (args.length !== 1 || !(err instanceof Error) || (err as { _tag?: unknown })._tag !== 'Wallet.Sync') return undefined;
  const wallet = walletOf(err.stack ?? '');
  const what = `wallet sync${wallet ? ` (${wallet})` : ''}`;
  const message = String(err.message);
  if (message === '[object ErrorEvent]') return `${what} lost connection: WebSocket error (the SDK keeps no detail), retrying`;
  if (message === '[object CloseEvent]') return `${what} lost connection: WebSocket closed, retrying`;
  const { cause } = err;
  const because = cause instanceof Error ? `, cause ${cause.name}: ${brief((cause as Error).message)}` : '';
  return `${what} interrupted: ${brief(message)}${because}, retrying`;
}

/** Sends the SDK's sync errors to `write` as one line; every other `target.error` call goes through unchanged. */
export function installWalletSyncLog(write: (line: string) => void, target: { error: (...args: unknown[]) => void } = console): void {
  const original = target.error.bind(target);
  target.error = (...args: unknown[]) => {
    try {
      const line = describeWalletSyncError(args);
      if (line !== undefined) { write(line); return; }
    } catch {
      // Never let the log formatting throw: inside the SDK it would become a defect and stop the sync loop.
    }
    original(...args);
  };
}
