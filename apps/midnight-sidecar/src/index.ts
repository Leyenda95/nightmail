// midnight-sidecar: the only component of the app that uses the Midnight SDK
// (which exists only in TypeScript). Speaks JSON-RPC over stdio with the Rust core.
//
// The stdout guard must load before any dependency, and the way out (egress.ts: through Tor, nothing direct) right
// after it, before any dependency that might open a connection.
import { protocolOut } from './stdio.ts';
import './egress.ts';
import { createHandlers, type SidecarState } from './handlers.ts';
import { requestSummary } from './net.ts';
import { serve } from './rpc.ts';
import { installSocketErrorLog } from './socketLog.ts';

installSocketErrorLog();

const state: SidecarState = { initialized: null };

/** Requests made to the indexer, node and prover: one summary line every hour and one at shutdown. */
const SUMMARY_EVERY_MS = 60 * 60_000;
const logRequests = () => console.error(`[sidecar] ${requestSummary()}`);
setInterval(logRequests, SUMMARY_EVERY_MS).unref();

serve(createHandlers(state), {
  output: protocolOut,
  isDebug: () => state.initialized?.debug === true,
  // Saves and closes the wallet (if open) and exits once stdout has finished writing the last reply.
  onClose: () => {
    logRequests();
    const closing = state.closeWallet?.() ?? Promise.resolve();
    closing
      .catch(() => console.error('[sidecar] wallet: could not close cleanly'))
      .finally(() => protocolOut.write('', () => process.exit(0)));
  },
});

console.error('[sidecar] ready');
