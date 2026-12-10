// Network deadlines of the sidecar on the paths that go through Tor, in one place.
//
// PROVISIONAL: sized from the measures we have (through Tor, the indexer ping answered at
// 7.6 s and chain.head at 8.7 s with a cold circuit); the final values come from a real preprod-over-Tor measurement.
// The core's deadlines for these calls live in apps/desktop/src-tauri/src/deadlines.rs and must stay above these
// (a test there reads this file), so the sidecar's own answer says what is down.
//
// The sidecar only reaches clearnet servers through Tor (Blockfrost), never an onion service, so no proof of work of
// an onion service falls inside these. Servers on this machine (the local test network, the proof server) are reached
// directly: a longer deadline only matters when one of them hangs.

/** Longest wait for a connection to be ready (through Tor: the bridge's hold while Tor connects, the circuit, the far
 *  end and TLS). The same as the bridge's hold (BRIDGE_WAIT, 60 s). */
export const CONNECT_TIMEOUT_MS = 60_000;

/** A GraphQL request to the indexer (contract reads), connection included: the connect deadline and the answer,
 *  which may carry the whole contract state. Was 30 s, shorter than the connection alone through Tor. */
export const INDEXER_TIMEOUT_MS = 90_000;

/** `chain.head` (one small JSON-RPC call to the node). Was 5 s; through Tor a cold circuit took 8.7 s. */
export const HEAD_TIMEOUT_MS = 15_000;

/** `ping`'s check of the indexer. Was 3 s; through Tor a cold circuit took 7.6 s. */
export const PING_INDEXER_TIMEOUT_MS = 15_000;

/** `ping`'s check of the proof server: on this machine, always direct. */
export const PING_PROVER_TIMEOUT_MS = 3_000;
