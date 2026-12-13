// The sidecar's only network gateway: every request goes out through the app's Tor (egress.ts decides how each
// connection leaves), with a circuit per kind of traffic, except those to this machine (the local proof server, the
// local test network).
//
// No other module may use the global `fetch` or `WebSocket` directly (the wallet SDK does: its traffic takes the
// wallet's circuit through the global dispatcher, see egress.ts).
import { AppError, codes } from './codes.ts';
import { type Circuit, dispatchers, type OwnCircuit } from './egress.ts';
import type { Endpoints } from './protocol/Endpoints.ts';

// IPs only, not 'localhost' (it depends on the hosts file or DNS). `URL` normalises
// 127.1 or 0x7f.0.0.1 to 127.0.0.1 and brackets IPv6.
const LOOPBACK = new Set(['127.0.0.1', '[::1]']);

let fetchImpl: typeof fetch = (...args) => fetch(...args);

/** Tests only. */
export function setFetchForTests(impl: typeof fetch): void {
  fetchImpl = impl;
}

function checkUrl(name: string, value: string, protocols: string[]): URL {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw new AppError(codes.INVALID_CONFIG, `Invalid endpoint: ${name}`);
  }
  if (!protocols.includes(url.protocol)) throw new AppError(codes.INVALID_CONFIG, `Invalid endpoint protocol: ${name}`);
  return url;
}

/**
 * Does the environment route Node's `fetch` through a proxy? With NODE_USE_ENV_PROXY=1 (or --use-env-proxy)
 * Node honours HTTP_PROXY/HTTPS_PROXY, which would send witnesses bound for the local proof server to the proxy.
 * The core's supervisor strips those variables; this covers a hand-launched sidecar. The option can come from
 * the command line (process.execArgv) or from NODE_OPTIONS, which is absent from execArgv and which Node
 * accepts quoted, with `_` for `-` and with `=value`.
 */
function envProxyEnabled(): boolean {
  const flag = process.env.NODE_USE_ENV_PROXY;
  const options = (process.env.NODE_OPTIONS ?? '').split(/\s+/);
  return (flag !== undefined && flag !== '' && flag !== '0') || [...process.execArgv, ...options].some(isEnvProxyOption);
}

const isEnvProxyOption = (arg: string) => arg.replace(/^["']|["']$/g, '').split('=')[0].replaceAll('_', '-') === '--use-env-proxy';

/** Does the URL carry credentials, a query or a fragment, or (unless `path` allows it) a path beyond `/`? */
const beyondOrigin = (url: URL, path = false) =>
  [url.username, url.password, url.search, url.hash].some((part) => part !== '') || (!path && url.pathname !== '/');

/**
 * Validates the endpoints sent by the core in `initialize` and returns them normalised. The proof server
 * is reduced to its origin (`URL.origin`), the only part that reaches the prover client.
 */
export function validateEndpoints(endpoints: Endpoints): Endpoints {
  if (envProxyEnabled()) throw new AppError(codes.INVALID_CONFIG, 'Proxy environment not allowed');
  const prover = checkUrl('proofServer', endpoints.proofServer, ['http:', 'https:']);
  const remote = [
    checkUrl('indexer', endpoints.indexer, ['http:', 'https:']),
    checkUrl('indexerWs', endpoints.indexerWs, ['ws:', 'wss:']),
    checkUrl('node', endpoints.node, ['ws:', 'wss:', 'http:', 'https:']),
  ];
  // The Blockfrost key travels only in its own field (`blockfrostKey`), never inside these URLs: they are base
  // addresses, so credentials, a query or a fragment are rejected.
  for (const [name, url] of [['indexer', remote[0]], ['indexerWs', remote[1]], ['node', remote[2]]] as const) {
    if (beyondOrigin(url, true)) {
      throw new AppError(codes.INVALID_CONFIG, `Invalid endpoint: ${name}`);
    }
  }
  // The proof server receives the witnesses (the bono secret), so it must be local.
  // A remote one stays disallowed until the app verifies a TEE attestation, which
  // will come with its own configuration.
  if (!LOOPBACK.has(prover.hostname)) {
    throw new AppError(codes.INVALID_CONFIG, 'Remote proof server not allowed');
  }
  // A local service has no credentials, path or query: reject them rather than pass them to the prover.
  if (beyondOrigin(prover)) throw new AppError(codes.INVALID_CONFIG, 'Invalid endpoint: proofServer');
  return { ...endpoints, proofServer: prover.origin };
}

const isBlockfrost = (host: string) => host === 'blockfrost.io' || host.endsWith('.blockfrost.io');

/**
 * The indexer and node URLs authenticated with the Blockfrost project key (`?project_id=`, as the SDK clients only
 * accept URLs). The key only goes to Blockfrost and only over TLS; the proof server never gets it. The result must
 * never be logged as is: secrets.ts redacts it from everything the process writes.
 */
export function withProjectKey(endpoints: Endpoints, key: string): Endpoints {
  const authenticated = (name: string, value: string, protocols: string[]) => {
    const url = new URL(value);
    if (!protocols.includes(url.protocol) || !isBlockfrost(url.hostname)) {
      throw new AppError(codes.INVALID_CONFIG, `Blockfrost key not allowed for endpoint: ${name}`);
    }
    url.searchParams.set('project_id', key);
    return url.toString();
  };
  return {
    ...endpoints,
    indexer: authenticated('indexer', endpoints.indexer, ['https:']),
    indexerWs: authenticated('indexerWs', endpoints.indexerWs, ['wss:']),
    node: authenticated('node', endpoints.node, ['wss:', 'https:']),
  };
}

/**
 * Who a request goes to: the indexer and the node are Blockfrost on preprod (the requests its quota counts), the
 * prover is the local proof server. Counted per class only: never the URL, which carries the Blockfrost key.
 */
export type Upstream = 'indexer' | 'node' | 'prover';

const requests: Record<Upstream, number> = { indexer: 0, node: 0, prover: 0 };
let countingSince = Date.now();

/**
 * One log line with the requests made through `net.fetch` since the last summary, and starts counting again. The
 * wallet's SDK makes its own requests (the global fetch and WebSocket), so its traffic is not in it.
 */
export function requestSummary(now = Date.now()): string {
  const minutes = Math.max(0, Math.round((now - countingSince) / 60_000));
  const line = `requests in the last ${minutes} min: indexer ${requests.indexer}, node ${requests.node}, prover ${requests.prover} (wallet not counted)`;
  requests.indexer = 0;
  requests.node = 0;
  requests.prover = 0;
  countingSince = now;
  return line;
}

export const net = {
  /**
   * A request to `upstream`, on the circuit of its kind of traffic (`circuit`, by default the upstream's own) or on
   * a circuit of its own (`indexerCircuits`). The proof server is only ever reached on this machine: its
   * dispatcher refuses anything else.
   */
  fetch(upstream: Upstream, url: string, init?: RequestInit, circuit?: Circuit | OwnCircuit): Promise<Response> {
    requests[upstream] += 1;
    const dispatcher = upstream === 'prover' ? dispatchers.local
      : typeof circuit === 'object' ? circuit.dispatcher : dispatchers[circuit ?? upstream];
    // `dispatcher` is undici's option of Node's fetch (not in the DOM `RequestInit` type).
    return fetchImpl(url, { ...init, dispatcher } as RequestInit);
  },
};
