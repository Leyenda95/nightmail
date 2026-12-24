// JSON-RPC methods of the sidecar. Parameter and result types come from
// apps/desktop/src-tauri/src/protocol.rs (single source, exported with ts-rs).
//
// `initialize` must run before any other method: it fixes the protocol version,
// the network and the endpoints, which only the core decides. On preprod it also
// brings the Blockfrost project key, which the sidecar adds to the indexer and
// node URLs (net.ts) and redacts from all its output (@nightmail/midnight/redact). It also brings the bridge to the
// app's Tor and whether this profile goes without Tor (egress.ts); `network.route` changes the latter.
import { registerSecret } from '@nightmail/midnight/redact';
import pkg from '../package.json' with { type: 'json' };
import { AppError, codes } from './codes.ts';
import { contractHandlers } from './contract.ts';
import { PING_INDEXER_TIMEOUT_MS, PING_PROVER_TIMEOUT_MS } from './deadlines.ts';
import { headHandlers } from './head.ts';
import { setRoute, setWithoutTor } from './egress.ts';
import { net, validateEndpoints, withProjectKey } from './net.ts';
import { proveHandlers } from './prove.ts';
import { PROJECT_KEY } from './secrets.ts';
import { stampHandlers } from './stamp.ts';
import { walletHandlers } from './walletHandlers.ts';
import type { Handler } from './rpc.ts';
import type { InitializeParams } from './protocol/InitializeParams.ts';
import type { InitializeResult } from './protocol/InitializeResult.ts';
import type { NetworkRouteParams } from './protocol/NetworkRouteParams.ts';
import type { SidecarCircuits } from './protocol/SidecarCircuits.ts';
import type { SidecarTor } from './protocol/SidecarTor.ts';
import type { PingResult } from './protocol/PingResult.ts';

export const PROTOCOL_VERSION = '3.5';
export const SIDECAR_VERSION: string = pkg.version;

const major = (v: string) => v.split('.')[0];

export type SidecarState = {
  initialized: InitializeParams | null;
  /** Closes the embedded wallet if open (persisting its state). Set by createHandlers. */
  closeWallet?: () => Promise<void>;
};

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

const bad = () => new AppError(codes.INVALID_PARAMS, 'Invalid params');

/** A SOCKS5 user name or password: 1 to 255 bytes (RFC 1929), printable ASCII. */
const socksField = (v: unknown) => typeof v === 'string' && /^[\x21-\x7e]{1,255}$/.test(v);

/** The bridge to the app's Tor: a port on 127.0.0.1, this run's password and a user name for each circuit. */
function parseTor(tor: unknown): SidecarTor | undefined {
  if (tor === undefined) return undefined;
  if (!isObject(tor) || !isObject(tor.circuits)) throw bad();
  const { port, password, circuits } = tor;
  if (typeof port !== 'number' || !Number.isInteger(port) || port < 1 || port > 65535 || !socksField(password)) throw bad();
  const users = [circuits.wallet, circuits.indexer, circuits.node, circuits.health];
  if (!users.every(socksField)) throw bad();
  return { port, password: password as string, circuits: circuits as SidecarCircuits };
}

function parseInitialize(params: unknown): InitializeParams {
  if (!isObject(params) || !isObject(params.endpoints)) throw bad();
  const e = params.endpoints;
  const strings = [params.protocolVersion, e.proofServer, e.indexer, e.indexerWs, e.node];
  if (!strings.every((s) => typeof s === 'string')) throw bad();
  if (params.network !== 'undeployed' && params.network !== 'preprod') throw bad();
  if (typeof params.debug !== 'boolean') throw bad();
  const key = params.blockfrostKey;
  if (key !== undefined && (typeof key !== 'string' || !PROJECT_KEY.test(key))) throw bad();
  if (params.withoutTor !== undefined && typeof params.withoutTor !== 'boolean') throw bad();
  return { ...(params as unknown as InitializeParams), tor: parseTor(params.tor) };
}

function parseRoute(params: unknown): NetworkRouteParams {
  if (!isObject(params) || typeof params.withoutTor !== 'boolean') throw bad();
  return { withoutTor: params.withoutTor };
}

async function reachable(check: () => Promise<boolean>): Promise<boolean> {
  try {
    return await check();
  } catch {
    return false;
  }
}

export function createHandlers(state: SidecarState): Record<string, Handler> {
  const initialized = () => {
    if (!state.initialized) throw new AppError(codes.NOT_INITIALIZED, 'Not initialized');
    return state.initialized;
  };
  const endpoints = () => initialized().endpoints;
  /** Debug log (stderr, only with `debug`). Never receives secrets. */
  const log = (message: string) => {
    if (state.initialized?.debug) console.error(`[sidecar] ${message}`);
  };

  const wallet = walletHandlers(initialized);
  state.closeWallet = wallet.close;

  const handlers: Record<string, Handler> = {
    initialize: async (params): Promise<InitializeResult> => {
      const { blockfrostKey, tor, withoutTor, ...init } = parseInitialize(params);
      // Before anything else: from here on no output of the process may carry the key or the bridge's password.
      if (blockfrostKey !== undefined) registerSecret(blockfrostKey);
      if (tor !== undefined) registerSecret(tor.password);
      if (major(init.protocolVersion) !== major(PROTOCOL_VERSION)) {
        throw new AppError(codes.PROTOCOL_MISMATCH, 'Protocol version mismatch');
      }
      const endpoints = validateEndpoints(init.endpoints);
      // The key is only kept inside the authenticated URLs, the bridge only in egress.ts (never next to the params).
      state.initialized = { ...init, endpoints: blockfrostKey === undefined ? endpoints : withProjectKey(endpoints, blockfrostKey) };
      setRoute(tor ?? null, withoutTor ?? false);
      return { protocolVersion: PROTOCOL_VERSION, sidecarVersion: SIDECAR_VERSION, methods: Object.keys(handlers) };
    },

    // The core tells whether this profile goes without Tor (the user's choice, only while Tor is not ready).
    'network.route': async (params): Promise<null> => {
      initialized();
      setWithoutTor(parseRoute(params).withoutTor);
      return null;
    },

    ping: async (_params, { signal }): Promise<PingResult> => {
      const ep = endpoints();
      const timeout = (ms: number) => AbortSignal.any([signal, AbortSignal.timeout(ms)]);
      const [proofServer, indexer] = await Promise.all([
        reachable(async () =>
          (await net.fetch('prover', `${ep.proofServer}/version`, { signal: timeout(PING_PROVER_TIMEOUT_MS) })).ok),
        reachable(async () => {
          const res = await net.fetch('indexer', ep.indexer, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ query: '{ block { height } }' }),
            signal: timeout(PING_INDEXER_TIMEOUT_MS),
          }, 'health');
          if (!res.ok) return false;
          // GraphQL answers 200 even on errors, so require a block in the response.
          const body = (await res.json()) as { data?: { block?: unknown } };
          return body?.data?.block != null;
        }),
      ]);
      return { pong: true, sidecarVersion: SIDECAR_VERSION, node: process.version, proofServer, indexer };
    },

    ...contractHandlers(() => endpoints().indexer, { log }),
    ...proveHandlers(initialized, { log }),
    ...stampHandlers(initialized, { log }),
    ...headHandlers(initialized),
    ...wallet.handlers,
  };
  return handlers;
}
