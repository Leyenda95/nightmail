// Startup of the public relayer, launched by operator-services.ts (alongside the Issuer) from bin/mail-server.ts.
// Without an injected `payer`, it talks to the local payer over its socket (`payerSocketPath(dataDir)`).
import { readClientTx } from '../chain/clientTx.ts';
import { parseInteger } from '../env.ts';
import { listenOn } from '../issuer/http.ts';
import type { Logger } from '../log.ts';
import { payerClient, payerSocketPath } from '../payer/client.ts';
import { createRelayerServer, type RelayerApiDeps } from './relayer-api.ts';
import { DEFAULT_RELAYER_LIMITS, type ParsedTx, Relayer, type RelayerDeps, type RelayerLimits } from './relayer.ts';
import { loadPowLevels, type PowLevels, PowService } from '../pow.ts';

/** The RelayerLimits defaults (DEFAULT_RELAYER_LIMITS) are provisional. */
export type RelayerConfig = RelayerLimits & {
  port: number;
  maxInFlight: number;
};

export function loadRelayerConfig(env: Record<string, string | undefined>): RelayerConfig {
  const integer = (name: string, fallback: number, min = 1, max?: number) =>
    parseInteger(`NIGHTMAIL_RELAYER_${name}`, env[`NIGHTMAIL_RELAYER_${name}`], fallback, min, max);
  const d = DEFAULT_RELAYER_LIMITS;
  return {
    port: integer('PORT', 8789, 1, 65_535),
    globalPerHour: integer('GLOBAL_PER_HOUR', d.globalPerHour),
    attemptsPerHour: integer('ATTEMPTS_PER_HOUR', d.attemptsPerHour),
    rejectedPerHour: integer('REJECTED_PER_HOUR', d.rejectedPerHour),
    mintsPerHour: integer('MINTS_PER_HOUR', d.mintsPerHour),
    maxInFlight: integer('MAX_IN_FLIGHT', 8),
  };
}

/** Unsealed or sealed, as the payer reads client transactions too (payer/ports.ts). */
const parseTransaction = (bytes: Uint8Array): ParsedTx => readClientTx(bytes);

export type StartRelayerOptions = {
  /** Operator data dir; the payer socket is derived from it when `payer` is not given. */
  dataDir: string;
  payer?: RelayerDeps['payer'];
  /** Registry address (32-byte hex). */
  registry: string;
  /** Test token (address and color, hex) whose `mint` is relayed: test networks only, null or absent elsewhere. */
  token?: { address: string; color: string } | null;
  log: Logger;
  config?: RelayerConfig;
  host?: string;
  /** Told of each included forward (registry/settling.ts). */
  onIncluded?: () => void;
  /** Tests only: alternative deserialization, and the service's clock. */
  parse?: RelayerDeps['parse'];
  relayerOptions?: Partial<Pick<RelayerDeps, 'now' | 'pow'>>;
  /** The operator's proof-of-work levels (NIGHTMAIL_POW_*; default 0 and 4). */
  powLevels?: PowLevels;
  apiOptions?: Partial<Pick<RelayerApiDeps, 'limits' | 'now'>>;
};

export type RunningRelayer = { port: number; relayer: Relayer; close(): Promise<void> };

export async function startRelayer(options: StartRelayerOptions): Promise<RunningRelayer> {
  const { log, registry } = options;
  const config = options.config ?? loadRelayerConfig({});
  const host = options.host ?? '127.0.0.1';
  const { port: _port, maxInFlight, ...limits } = config;
  const relayer = new Relayer({
    payer: options.payer ?? payerClient(payerSocketPath(options.dataDir)),
    registry, token: options.token ?? null, parse: options.parse ?? parseTransaction, log, limits, maxInFlight,
    pow: new PowService('relayer', options.powLevels ?? loadPowLevels({}), log), ...options.relayerOptions,
    ...(options.onIncluded && { onIncluded: options.onIncluded }),
  });
  const server = createRelayerServer({ relayer, log, ...options.apiOptions });
  const port = await listenOn(server, config.port, host);
  log.info(`relayer: listening on port ${port}`);
  return {
    port,
    relayer,
    close: async () => {
      await new Promise<void>((resolve) => {
        server.close(() => resolve());
        server.closeAllConnections();
      });
      await relayer.close();
    },
  };
}
