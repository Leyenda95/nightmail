// Operator server configuration.
//
// Secrets (BLOCKFROST_PROJECT_ID) are read from the untracked `~/nightmail/.env`
// without going through `process.env`, so child processes never inherit them.
// `secrets` lists them so redact.ts can mask them in the output.
import { existsSync, readFileSync } from 'node:fs';
import { parseEnv } from 'node:util';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { parseChoice, parseInteger } from './env.ts';
import { loadPowLevels, type PowLevels } from './pow.ts';
import { DEFAULT_STAMP_MODE, STAMP_MODES, type StampMode } from './stamp/stamps.ts';
import { loadSmtpTls, type SmtpTls } from './smtp/ingress.ts';
import { DEFAULT_ROUND_S, MAX_ROUND_S, MIN_ROUND_S } from './mailbox/rounds.ts';

export const NETWORKS = ['undeployed', 'preprod'] as const;
export type NetworkName = (typeof NETWORKS)[number];

export type ServerConfig = {
  network: NetworkName;
  indexer: string;
  indexerWS: string;
  relayURL: string;
  proofServer: string;
  /** Operator data directory (wallet seed, lock and state). Not tracked by git. */
  dataDir: string;
  /** Secret values that must never appear in the output. */
  secrets: string[];
};

export const REPO_ROOT = fileURLToPath(new URL('../../../', import.meta.url));

function readEnvFile(file: string): Record<string, string | undefined> {
  return existsSync(file) ? parseEnv(readFileSync(file, 'utf8')) : {};
}

export function parseNetwork(value: string | undefined): NetworkName {
  const network = value ?? 'preprod';
  if (!(NETWORKS as readonly string[]).includes(network)) {
    throw new Error(`Unsupported network: ${network} (expected ${NETWORKS.join(' or ')})`);
  }
  return network as NetworkName;
}

/** `value` if it is a URL with one of `protocols`, else `fallback` when unset. Anything else throws. */
function urlFrom(name: string, value: string | undefined, fallback: string, protocols: string[]): string {
  if (value === undefined) return fallback;
  let url: URL | undefined;
  try {
    url = new URL(value);
  } catch {
    url = undefined;
  }
  if (!url || !protocols.includes(url.protocol)) throw new Error(`${name} must be a ${protocols.join(' or ')} URL`);
  return value.replace(/\/+$/, '');
}

/**
 * Network configuration. The local devnet and the proof server are reached on 127.0.0.1 unless these
 * variables say otherwise (the Docker backend in infra/backend points them at the devnet containers):
 * NIGHTMAIL_DEVNET_NODE_URL (ws), NIGHTMAIL_DEVNET_INDEXER_URL (http, its WebSocket is `<url>/ws`)
 * and NIGHTMAIL_PROOF_SERVER_URL (http).
 */
export function loadConfig(
  network: NetworkName = parseNetwork(process.env['NIGHTMAIL_NETWORK']),
  env: Record<string, string | undefined> = readEnvFile(path.join(REPO_ROOT, '.env')),
  vars: Record<string, string | undefined> = process.env,
): ServerConfig {
  // In case it was exported in the shell: keep it away from child processes.
  delete process.env['BLOCKFROST_PROJECT_ID'];

  const proofServer = urlFrom('NIGHTMAIL_PROOF_SERVER_URL', vars['NIGHTMAIL_PROOF_SERVER_URL'], 'http://127.0.0.1:6300', ['http:', 'https:']);
  const dataDir = path.join(REPO_ROOT, '.data', 'operator', network);

  if (network === 'undeployed') {
    const indexer = urlFrom('NIGHTMAIL_DEVNET_INDEXER_URL', vars['NIGHTMAIL_DEVNET_INDEXER_URL'], 'http://127.0.0.1:8088/api/v4/graphql', ['http:']);
    return {
      network,
      indexer,
      indexerWS: `${indexer.replace(/^http/, 'ws')}/ws`,
      relayURL: urlFrom('NIGHTMAIL_DEVNET_NODE_URL', vars['NIGHTMAIL_DEVNET_NODE_URL'], 'ws://127.0.0.1:9944', ['ws:']),
      proofServer,
      dataDir,
      secrets: [],
    };
  }
  // On preprod the indexer and the RPC endpoint are served by Blockfrost. The
  // project_id goes in the URL because the SDK clients only accept URLs.
  const projectId = env['BLOCKFROST_PROJECT_ID'];
  if (!projectId) throw new Error('BLOCKFROST_PROJECT_ID is required in ~/nightmail/.env');
  const auth = `project_id=${encodeURIComponent(projectId)}`;
  return {
    network,
    indexer: `https://midnight-preprod.blockfrost.io/api/v0?${auth}`,
    indexerWS: `wss://midnight-preprod.blockfrost.io/api/v0/ws?${auth}`,
    relayURL: `wss://rpc.midnight-preprod.blockfrost.io?${auth}`,
    proofServer,
    dataDir,
    secrets: [projectId],
  };
}

/**
 * Where the payer and the mail server meet, apart from the operator folder:
 * - `sharedDir` (NIGHTMAIL_PAYER_SHARED_DIR): the payer's socket and a copy of contracts.json the payer writes there.
 *   The mail server needs nothing else of the operator folder, so in preprod it never mounts the keys' volume.
 * - `issuerDir` (NIGHTMAIL_ISSUER_DIR): the issuer's database, its snapshot and its receipt key, which only the mail
 *   server uses.
 * Both default to the operator folder (`dataDir`), as before: one folder, as on the developer's machine and in the
 * local demo. A given path must be absolute.
 */
export type OperatorPaths = { sharedDir: string; issuerDir: string };

export function loadOperatorPaths(config: Pick<ServerConfig, 'dataDir'>, env: Record<string, string | undefined> = process.env): OperatorPaths {
  const dir = (name: string) => {
    const value = env[name];
    if (value === undefined || value === '') return config.dataDir;
    if (!path.isAbsolute(value)) throw new Error(`${name} must be an absolute path`);
    return path.normalize(value);
  };
  return { sharedDir: dir('NIGHTMAIL_PAYER_SHARED_DIR'), issuerDir: dir('NIGHTMAIL_ISSUER_DIR') };
}

/** Genesis seed of the local devnet (node dev preset): public, and already holds NIGHT and DUST. */
export const DEVNET_GENESIS_SEED = '0'.repeat(63) + '1';

/**
 * Seed source for a new operator wallet: the genesis seed on the devnet (deploy and test without a
 * faucet), a random one on any other network.
 */
export function walletSeedSource(network: NetworkName, random: () => Uint8Array): () => Uint8Array {
  return network === 'undeployed' ? () => Buffer.from(DEVNET_GENESIS_SEED, 'hex') : random;
}

/** For logs: never print a URL with the project_id in it. */
export function redactUrl(url: string): string {
  return url.replace(/project_id=[^&]+/g, 'project_id=***');
}

// --- Mail server (SMTP ingress, Mailbox API and RegistrySync): src/bin/mail-server.ts ---

export type MailServerConfig = {
  /** NightMailRegistry contract address (hex), from `contracts.json` in the shared folder (loadOperatorPaths). */
  registryAddress: string;
  /** Mail domain, lowercase. */
  mailDomain: string;
  /**
   * Address the SMTP server, the API, the issuer and the relayer listen on. The MVP only listens locally:
   * 127.0.0.1, or 0.0.0.0 inside the Docker backend's container, whose ports are published on 127.0.0.1 only.
   */
  listenHost: string;
  smtpPort: number;
  apiPort: number;
  /** Base URL clients use to reach the API; its authority is the `host` they sign. */
  apiBaseUrl: string;
  /**
   * tor's `hostname` file of the API's onion service (NIGHTMAIL_API_ONION_HOSTNAME_FILE): requests signed for that
   * address are accepted too. Read by the server while it runs (onion-host.ts), never required. Absent when not set.
   */
  onionHostnameFile?: string;
  /** Mail server database, one per contract (see registry/store.ts). */
  databaseFile: string;
  debug: boolean;
  /** Proof-of-work levels of the three services (NIGHTMAIL_POW_MIN_LEVEL, NIGHTMAIL_POW_MAX_LEVEL; pow.ts). */
  powLevels: PowLevels;
  /** Send stamps on deliveries (stamp/stamps.ts). */
  stamp: StampConfig;
  /** Private boxes (NIGHTMAIL_BOXES). On by default; `off`: their routes do not exist. */
  boxes: boolean;
  /**
   * Rounds and the sink of cover traffic (NIGHTMAIL_ROUNDS, mailbox/rounds.ts and api/sink.ts).
   * On by default; `off`: what is received is published at once and the sink does not exist. With `boxes` too, the
   * news of the boxes (boxes/news.ts), and `/v1/time` tells the length of the round: without them the apps read
   * each box once every 5 minutes.
   */
  rounds: boolean;
  /**
   * The parcels of long mail (NIGHTMAIL_PARCELS, boxes/parcels.ts). On by default with `boxes`, and
   * only with them: without their routes the long mail of a conversation waits in the app and never goes.
   */
  parcels: boolean;
  /** Megabytes of pieces held at most (NIGHTMAIL_PARCELS_MB, 64 to 1048576; default 8192). Only used with `parcels`. */
  parcelsMb: number;
  /** Length of a round in seconds (NIGHTMAIL_ROUND_S, 10 to 3600; default 30). Only used with `rounds`. */
  roundS: number;
  /** Drawers for mail nobody downloaded in a week, and 60 days at most for all mail (NIGHTMAIL_DRAWER=on; mailbox/drawer.ts). Off by default. */
  drawer: boolean;
  /** STARTTLS for SMTP (NIGHTMAIL_SMTP_TLS_CERT_FILE, NIGHTMAIL_SMTP_TLS_KEY_FILE); absent: not offered. */
  smtpTls?: SmtpTls;
};

export type StampConfig = {
  /** NIGHTMAIL_STAMP: off | optional (default) | required. */
  mode: StampMode;
  /** NIGHTMAIL_STAMP_VERIFIER: the stamp-verifier binary (apps/server/stamp-verifier). */
  verifierBinary: string;
  /**
   * NIGHTMAIL_STAMP_GROUP_CLOSE_MIN: minutes a group of 16 bonos may stay open before the operator fills it with
   * filler leaves, so a new bono can stamp (stamp/groups.ts). Default 60; 0: never.
   */
  groupCloseMs: number;
  /** SendStamp's fixed deployment, shared with the app (not configurable: a different one would split users). */
  deployFile: string;
};

/** Where `apps/server/stamp-verifier/build.sh` leaves the verifier; the Docker image sets NIGHTMAIL_STAMP_VERIFIER. */
export const DEFAULT_STAMP_VERIFIER = path.join(REPO_ROOT, 'apps', 'server', 'stamp-verifier', 'target', 'release', 'stamp-verifier');
export const STAMP_DEPLOY_FILE = path.join(REPO_ROOT, 'packages', 'midnight', 'stamp', 'deploy.json');

/** NIGHTMAIL_STAMP, NIGHTMAIL_STAMP_VERIFIER (an absolute path) and NIGHTMAIL_STAMP_GROUP_CLOSE_MIN. Throws on a malformed value. */
export function loadStampConfig(env: Record<string, string | undefined> = process.env): StampConfig {
  const mode = parseChoice('NIGHTMAIL_STAMP', env['NIGHTMAIL_STAMP'], STAMP_MODES, DEFAULT_STAMP_MODE);
  const verifierBinary = env['NIGHTMAIL_STAMP_VERIFIER'] ?? DEFAULT_STAMP_VERIFIER;
  if (!path.isAbsolute(verifierBinary)) throw new Error('NIGHTMAIL_STAMP_VERIFIER: expected an absolute path');
  const groupCloseMin = parseInteger('NIGHTMAIL_STAMP_GROUP_CLOSE_MIN', env['NIGHTMAIL_STAMP_GROUP_CLOSE_MIN'], 60, 0, 30 * 24 * 60);
  return { mode, verifierBinary, groupCloseMs: groupCloseMin * 60_000, deployFile: STAMP_DEPLOY_FILE };
}

export const DEFAULT_MAIL_DOMAIN = 'nightmail.local';
export const DEFAULT_SMTP_PORT = 2525;
export const DEFAULT_API_PORT = 8787;

function portFrom(value: string | undefined, fallback: number, name: string): number {
  if (value === undefined) return fallback;
  const port = /^[1-9][0-9]{0,4}$/.test(value) ? Number(value) : 0;
  if (port < 1 || port > 65535) throw new Error(`${name} must be a port number (1-65535)`);
  return port;
}

const given = (tls: SmtpTls | undefined) => (tls ? { smtpTls: tls } : {});

/** Docker creates this file in every container. */
export const inDockerContainer = (): boolean => existsSync('/.dockerenv');

/**
 * Only these two: local-only, or every interface of a container whose ports are published on 127.0.0.1.
 * 0.0.0.0 is refused outside a container, where it would expose the server to the network.
 */
function listenHostFrom(value: string | undefined, inContainer: () => boolean): string {
  if (value === undefined) return '127.0.0.1';
  if (value !== '127.0.0.1' && value !== '0.0.0.0') throw new Error('NIGHTMAIL_LISTEN_HOST must be 127.0.0.1 or 0.0.0.0');
  if (value === '0.0.0.0' && !inContainer()) {
    throw new Error('NIGHTMAIL_LISTEN_HOST=0.0.0.0 is only allowed inside a Docker container (no /.dockerenv here)');
  }
  return value;
}

/** Address of the registry deployed on that network, from `contracts.json` (written by `deploy-contracts`). */
export function readRegistryAddress(config: Pick<ServerConfig, 'network' | 'dataDir'>): string {
  const file = path.join(config.dataDir, 'contracts.json');
  if (!existsSync(file)) throw new Error(`No deployed contracts for ${config.network}: run \`npm run deploy-contracts -w apps/server\``);
  const contracts = JSON.parse(readFileSync(file, 'utf8')) as { network?: unknown; registry?: { address?: unknown } };
  const address = contracts.registry?.address;
  if (contracts.network !== config.network || typeof address !== 'string' || !/^[0-9a-f]{64}$/.test(address)) {
    throw new Error(`contracts.json does not describe a registry deployed on ${config.network}`);
  }
  return address;
}

/**
 * Networks where the test token exists and its `mint` is sponsored. A network missing from this list (a
 * future mainnet) never gets a mint paid for, whatever its contracts.json says.
 */
export const TEST_NETWORKS: readonly NetworkName[] = ['undeployed', 'preprod'];

/**
 * The test token deployed on that network (address and color, hex, from `contracts.json`), or null when there is none
 * or the network is not a test network. A present but malformed entry throws.
 */
export function readTokenContract(config: Pick<ServerConfig, 'network' | 'dataDir'>): { address: string; color: string } | null {
  if (!TEST_NETWORKS.includes(config.network)) return null;
  const file = path.join(config.dataDir, 'contracts.json');
  if (!existsSync(file)) return null;
  const contracts = JSON.parse(readFileSync(file, 'utf8')) as { network?: unknown; token?: { address?: unknown; color?: unknown } };
  if (contracts.network !== config.network || contracts.token === undefined) return null;
  const { address, color } = contracts.token;
  if (typeof address !== 'string' || !/^[0-9a-f]{64}$/.test(address) || typeof color !== 'string' || !/^[0-9a-f]{64}$/.test(color)) {
    throw new Error(`contracts.json has a malformed test token entry for ${config.network}`);
  }
  return { address, color };
}

/** A v3 onion address as tor writes it: 56 lowercase base32 letters and `.onion`. */
const ONION_HOSTNAME = /^[a-z2-7]{56}\.onion$/;

/**
 * The onion address in a `hostname` file written by tor (infra/preprod/tor copies the onion service's own file for the
 * server). Surrounding whitespace is dropped. Throws if the file cannot be read or does not hold exactly one v3 onion
 * address (the caller, onion-host.ts, logs it and tries again later).
 */
export function readOnionHostname(file: string): string {
  let text: string;
  try {
    text = readFileSync(file, 'utf8');
  } catch (error) {
    throw new Error(`NIGHTMAIL_API_ONION_HOSTNAME_FILE: cannot read ${file} (${(error as NodeJS.ErrnoException).code ?? 'error'})`);
  }
  const name = text.trim();
  if (!ONION_HOSTNAME.test(name)) throw new Error(`NIGHTMAIL_API_ONION_HOSTNAME_FILE: ${file} does not hold a v3 onion address`);
  return name;
}

/**
 * Mail server configuration. Optional environment variables: NIGHTMAIL_MAIL_DOMAIN,
 * NIGHTMAIL_SMTP_PORT, NIGHTMAIL_API_PORT, NIGHTMAIL_API_URL (public API URL when it is not
 * `http://127.0.0.1:<port>`), NIGHTMAIL_API_ONION_HOSTNAME_FILE (tor's `hostname` file of the API's onion service:
 * requests signed for that address are accepted too), NIGHTMAIL_LISTEN_HOST
 * (127.0.0.1 or 0.0.0.0, the latter only inside a container), NIGHTMAIL_DEBUG=1 and the proof-of-work levels
 * NIGHTMAIL_POW_MIN_LEVEL and NIGHTMAIL_POW_MAX_LEVEL (pow.ts loadPowLevels), and the send stamps NIGHTMAIL_STAMP and
 * NIGHTMAIL_STAMP_VERIFIER (loadStampConfig).
 */
export function loadMailServerConfig(
  config: Pick<ServerConfig, 'network' | 'dataDir'>,
  env: Record<string, string | undefined> = process.env,
  inContainer: () => boolean = inDockerContainer,
): MailServerConfig {
  // contracts.json: the copy the payer keeps in the shared folder (the operator folder itself when there is none).
  const registryAddress = readRegistryAddress({ network: config.network, dataDir: loadOperatorPaths(config, env).sharedDir });
  const mailDomain = (env['NIGHTMAIL_MAIL_DOMAIN'] ?? DEFAULT_MAIL_DOMAIN).toLowerCase();
  if (!/^[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?$/.test(mailDomain)) throw new Error('NIGHTMAIL_MAIL_DOMAIN is not a domain name');
  const apiPort = portFrom(env['NIGHTMAIL_API_PORT'], DEFAULT_API_PORT, 'NIGHTMAIL_API_PORT');
  const onionHostnameFile = env['NIGHTMAIL_API_ONION_HOSTNAME_FILE'];
  const boxes = parseChoice('NIGHTMAIL_BOXES', env['NIGHTMAIL_BOXES'], ['off', 'on'] as const, 'on');
  return {
    registryAddress,
    mailDomain,
    listenHost: listenHostFrom(env['NIGHTMAIL_LISTEN_HOST'], inContainer),
    smtpPort: portFrom(env['NIGHTMAIL_SMTP_PORT'], DEFAULT_SMTP_PORT, 'NIGHTMAIL_SMTP_PORT'),
    apiPort,
    apiBaseUrl: env['NIGHTMAIL_API_URL'] ?? `http://127.0.0.1:${apiPort}`,
    ...(onionHostnameFile ? { onionHostnameFile } : {}),
    // Next to the operator data but in its own folder: the mail server never touches the wallet.
    databaseFile: path.join(path.dirname(path.dirname(config.dataDir)), 'server', config.network, `${registryAddress}.sqlite`),
    debug: env['NIGHTMAIL_DEBUG'] === '1',
    powLevels: loadPowLevels(env),
    stamp: loadStampConfig(env),
    boxes: boxes === 'on',
    parcels: parseChoice('NIGHTMAIL_PARCELS', env['NIGHTMAIL_PARCELS'], ['off', 'on'] as const, boxes) === 'on',
    parcelsMb: parseInteger('NIGHTMAIL_PARCELS_MB', env['NIGHTMAIL_PARCELS_MB'], 8192, 64, 1_048_576),
    rounds: parseChoice('NIGHTMAIL_ROUNDS', env['NIGHTMAIL_ROUNDS'], ['off', 'on'] as const, 'on') === 'on',
    roundS: parseInteger('NIGHTMAIL_ROUND_S', env['NIGHTMAIL_ROUND_S'], DEFAULT_ROUND_S, MIN_ROUND_S, MAX_ROUND_S),
    drawer: parseChoice('NIGHTMAIL_DRAWER', env['NIGHTMAIL_DRAWER'], ['off', 'on'] as const, 'off') === 'on',
    ...given(loadSmtpTls(env)),
  };
}
