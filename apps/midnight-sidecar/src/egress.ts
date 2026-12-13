// How the sidecar's connections leave this machine: through the app's Tor, by the core's SOCKS5 bridge.
//
// - Every connection to an address that is not this machine goes to the bridge (127.0.0.1, port and password from
//   `initialize`), which hands it to Tor: the name travels to Tor as a name (SOCKS5 "domain", resolved by the exit or
//   the onion service), never through this machine's DNS. The SOCKS user name is the isolation key the core chose
//   for each kind of traffic (`SidecarCircuits`): the wallet, the indexer reads, the node and the health check never
//   share a circuit, and no two profiles do either. The reads of the registry through the indexer do not all share
//   one either (`indexerCircuits` below): each proof of an address and each stamp checkpoint reads on a
//   circuit of its own, and the other reads on circuits that are replaced often.
// - The local proof server and the local test network (literal 127.0.0.0/8 or ::1 only, never `localhost`) are
//   reached directly: that traffic never leaves this machine.
// - Straight out only while the profile's user chose to connect without Tor this time (`withoutTor`, set by the core
//   in `initialize` and changed by `network.route`). When the core says Tor is back, every connection that went out
//   directly is closed, so nothing stays on one (the wallet's subscription reconnects, through Tor).
// - Otherwise nothing leaves: without the bridge (Tor not set) a connection fails at once, and while Tor is not
//   ready the bridge refuses it. Never a silent fallback to a direct connection.
// - Fetch and WebSocket (Node's undici) go through `Agent`s whose `connect` is ours: one per kind of traffic, the
//   wallet's is the global dispatcher (the wallet SDK uses the global fetch and WebSocket). Any other socket a library
//   might open on its own (`http.globalAgent`, the `ws` package, plain `net.connect`) meets the gate below:
//   `net.Socket.prototype.connect` refuses every destination off this machine that is not one of our own direct
//   connections, and says so in the log. This machine's DNS likewise answers only for the user's choice to go
//   without Tor (`dns.lookup`, `dns.resolve*` and the rest). test/egress.test.ts and test-devnet/tor.devnet.ts audit it.
//
// Must load before any dependency that might keep a dispatcher or a WebSocket from loading time (index.ts imports
// it right after stdio.ts).
import { randomBytes } from 'node:crypto';
import dns from 'node:dns';
import { syncBuiltinESMExports } from 'node:module';
import tcp, { type Socket } from 'node:net';
import tls from 'node:tls';
import { Agent, setGlobalDispatcher, type Dispatcher } from 'undici';
import { CONNECT_TIMEOUT_MS } from './deadlines.ts';
import type { SidecarCircuits } from './protocol/SidecarCircuits.ts';
import type { SidecarTor } from './protocol/SidecarTor.ts';

/** The kinds of traffic with a circuit of their own. */
export type Circuit = keyof SidecarCircuits;

/** Longest wait for a connection to be ready (through Tor: the bridge, the circuit, the far end and TLS). */
export { CONNECT_TIMEOUT_MS };

/** Is `host` this machine? Only a literal 127.0.0.0/8 or ::1 (as `URL` writes them), never a name. */
export function isLoopbackHost(host: string): boolean {
  const bare = host.startsWith('[') && host.endsWith(']') ? host.slice(1, -1) : host;
  if (tcp.isIPv4(bare)) return bare.split('.')[0] === '127';
  if (!tcp.isIPv6(bare)) return false;
  try {
    return new URL(`http://[${bare}]/`).hostname === '[::1]';
  } catch {
    return false;
  }
}

// --- the route ----------------------------------------------------------------------------------------------------

const route: { tor: SidecarTor | null; withoutTor: boolean } = { tor: null, withoutTor: false };

/** Connections that went straight out by the user's choice, closed when Tor is back. */
const direct = new Set<Socket>();

/** Sets how connections off this machine go out (from `initialize`). */
export function setRoute(tor: SidecarTor | null, withoutTor: boolean): void {
  route.tor = tor;
  setWithoutTor(withoutTor);
}

/**
 * The user's choice for this profile, as the core tells it: `true` while Tor is not ready and the user chose to
 * connect without it, `false` once Tor is ready. Back to Tor, whatever went out directly is closed.
 */
export function setWithoutTor(withoutTor: boolean): void {
  const changed = route.withoutTor !== withoutTor;
  route.withoutTor = withoutTor;
  if (changed) console.error(`[sidecar] network: ${withoutTor ? 'without Tor (the user chose it until Tor is ready)' : 'through Tor'}`);
  if (!withoutTor) {
    for (const socket of direct) socket.destroy();
    direct.clear();
  }
}

/** How a connection to `host` goes out now: 'local', 'tor', 'direct' (the user's choice) or 'none'. */
export function routeFor(host: string): 'local' | 'tor' | 'direct' | 'none' {
  if (isLoopbackHost(host)) return 'local';
  if (route.withoutTor) return 'direct';
  return route.tor === null ? 'none' : 'tor';
}

// --- the gate -----------------------------------------------------------------------------------------------------

const OURS_DIRECT = Symbol('nightmail.directByChoice');
type Marked = Socket & { [OURS_DIRECT]?: true };

/** Where a `Socket.connect` call goes: a local path (pipe/Unix socket) or a host (`localhost` when none is given). */
function destination(args: unknown[]): { path: true } | { host: string } {
  const first = Array.isArray(args[0]) ? args[0][0] : args[0];
  if (typeof first === 'object' && first !== null) {
    const { host, path } = first as { host?: unknown; path?: unknown };
    if (typeof path === 'string') return { path: true };
    return { host: typeof host === 'string' ? host : 'localhost' };
  }
  if (typeof first === 'string' && !/^\d+$/.test(first)) return { path: true };
  return { host: typeof args[1] === 'string' ? args[1] : 'localhost' };
}

let refused = 0;

/** Connections the gate refused since the process started (tests). */
export const refusedConnections = () => refused;

const realConnect = tcp.Socket.prototype.connect;
tcp.Socket.prototype.connect = function connect(this: Marked, ...args: unknown[]) {
  const to = destination(args);
  if ('path' in to || isLoopbackHost(to.host) || this[OURS_DIRECT]) return (realConnect as (...a: unknown[]) => Socket).apply(this, args);
  refused += 1;
  console.error('[sidecar] refused a direct connection off this machine (it would not have gone through Tor)');
  process.nextTick(() => this.destroy(new Error('Direct connection refused')));
  return this;
} as typeof realConnect;

// The same for this machine's DNS: a name looked up here would tell the local resolver (and whoever watches it) what
// the sidecar talks to, even with no connection after. `lookup` is allowed for address literals (no query is made) and
// while the user's choice to go without Tor stands (the direct connections need it); every other lookup, `resolve*`,
// `reverse` and `lookupService` only in that case. Callback and promise forms, the module's and any `Resolver`'s.
const RESOLVERS = [
  'resolve', 'resolve4', 'resolve6', 'resolveAny', 'resolveCaa', 'resolveCname', 'resolveMx', 'resolveNaptr', 'resolveNs',
  'resolvePtr', 'resolveSoa', 'resolveSrv', 'resolveTlsa', 'resolveTxt', 'reverse', 'lookupService',
];
let refusedLookups = 0;

/** DNS lookups the gate refused since the process started (tests). */
export const refusedDnsLookups = () => refusedLookups;

function refusal(): Error {
  refusedLookups += 1;
  console.error('[sidecar] refused a DNS lookup on this machine (names are resolved by Tor)');
  return Object.assign(new Error('DNS lookup refused'), { code: 'EREFUSED' });
}

const isAddress = (host: unknown) => typeof host === 'string' && tcp.isIP(host.replace(/^\[|\]$/g, '')) !== 0;
const lookupAllowed = (host: unknown) => route.withoutTor || isAddress(host);
const resolveAllowed = () => route.withoutTor;

type Methods = Record<string, unknown>;

function gate(target: Methods, names: string[], allowed: (first: unknown) => boolean, promises: boolean): void {
  for (const name of names) {
    const real = target[name];
    if (typeof real !== 'function') continue;
    target[name] = function gated(this: unknown, ...args: unknown[]) {
      if (allowed(args[0])) return real.apply(this, args);
      const error = refusal();
      if (promises) return Promise.reject(error);
      const callback = args.at(-1);
      if (typeof callback === 'function') process.nextTick(() => callback(error));
      return undefined;
    };
  }
}

gate(dns as unknown as Methods, ['lookup'], lookupAllowed, false);
gate(dns as unknown as Methods, RESOLVERS, resolveAllowed, false);
gate(dns.Resolver.prototype as unknown as Methods, RESOLVERS, resolveAllowed, false);
gate(dns.promises as unknown as Methods, ['lookup'], lookupAllowed, true);
gate(dns.promises as unknown as Methods, RESOLVERS, resolveAllowed, true);
gate(dns.promises.Resolver.prototype as unknown as Methods, RESOLVERS, resolveAllowed, true);
syncBuiltinESMExports();

// --- opening a connection -----------------------------------------------------------------------------------------

/** Fails with `error()` when the deadline passes, after destroying `socket`. */
function untilReady<T>(socket: Socket, deadline: AbortSignal, ready: string, value: () => T): Promise<T> {
  return new Promise((resolve, reject) => {
    const done = () => {
      socket.off(ready, onReady).off('error', onError).off('close', onClose);
      deadline.removeEventListener('abort', onAbort);
    };
    const onReady = () => {
      done();
      resolve(value());
    };
    const onError = (e: Error) => {
      done();
      socket.destroy();
      reject(e);
    };
    const onClose = () => onError(new Error('Connection closed'));
    const onAbort = () => onError(new Error('Connection timed out'));
    if (deadline.aborted) return onAbort();
    socket.once(ready, onReady).once('error', onError).once('close', onClose);
    deadline.addEventListener('abort', onAbort, { once: true });
  });
}

/** A plain TCP connection: to this machine, or straight out by the user's choice (then marked and remembered). */
function plain(host: string, port: number, byChoice: boolean, deadline: AbortSignal): Promise<Socket> {
  const socket: Marked = new tcp.Socket();
  if (byChoice) {
    socket[OURS_DIRECT] = true;
    direct.add(socket);
    socket.once('close', () => direct.delete(socket));
  }
  socket.connect({ host, port });
  return untilReady(socket, deadline, 'connect', () => socket);
}

/** SOCKS5 replies, by code (RFC 1928 §6); 1 is what the bridge answers while Tor is not ready. */
const SOCKS_REPLIES: Record<number, string> = {
  1: 'Tor is not ready', 2: 'not allowed', 3: 'network unreachable', 4: 'host unreachable', 5: 'connection refused',
  6: 'Tor timed out', 7: 'command not supported', 8: 'address type not supported',
};

/**
 * A connection to `host:port` through the bridge, as `user` (the isolation key): username/password authentication
 * (RFC 1929) and CONNECT with the name (RFC 1928, type 3), so the name is resolved by Tor, never here.
 */
function throughTor(tor: SidecarTor, user: string, host: string, port: number, deadline: AbortSignal): Promise<Socket> {
  const name = Buffer.from(host, 'utf8');
  const userBytes = Buffer.from(user, 'utf8');
  const password = Buffer.from(tor.password, 'utf8');
  if (name.length > 255 || userBytes.length > 255 || password.length > 255) return Promise.reject(new Error('Name too long'));
  const socket = new tcp.Socket();
  return new Promise((resolve, reject) => {
    let step: 'method' | 'auth' | 'reply' | 'address' = 'method';
    let rest = 0;
    const done = () => {
      socket.off('readable', onReadable).off('error', fail).off('close', onClose);
      deadline.removeEventListener('abort', onAbort);
    };
    const fail = (e: Error) => {
      done();
      socket.destroy();
      reject(e);
    };
    const onClose = () => fail(new Error('The Tor bridge closed the connection'));
    const onAbort = () => fail(new Error('Connection through Tor timed out'));
    const onReadable = () => {
      for (;;) {
        if (step === 'method') {
          const answer = socket.read(2) as Buffer | null;
          if (answer === null) return;
          if (answer[0] !== 5 || answer[1] !== 2) return fail(new Error('The Tor bridge refused the connection'));
          socket.write(Buffer.concat([Buffer.from([1, userBytes.length]), userBytes, Buffer.from([password.length]), password]));
          step = 'auth';
        } else if (step === 'auth') {
          const answer = socket.read(2) as Buffer | null;
          if (answer === null) return;
          if (answer[0] !== 1 || answer[1] !== 0) return fail(new Error('The Tor bridge refused the password'));
          socket.write(Buffer.concat([Buffer.from([5, 1, 0, 3, name.length]), name, Buffer.from([port >> 8, port & 0xff])]));
          step = 'reply';
        } else if (step === 'reply') {
          const head = socket.read(5) as Buffer | null;
          if (head === null) return;
          if (head[0] !== 5) return fail(new Error('The Tor bridge answered badly'));
          if (head[1] !== 0) return fail(new Error(`Through Tor: ${SOCKS_REPLIES[head[1]] ?? `SOCKS error ${head[1]}`}`));
          // The bound address after the 4-byte header: IPv4 (4), a name (1 + length) or IPv6 (16), then the port (2).
          // One byte of it is already read.
          const byType: Record<number, number> = { 1: 4 + 2 - 1, 3: head[4] + 2, 4: 16 + 2 - 1 };
          if (!(head[3] in byType)) return fail(new Error('The Tor bridge answered badly'));
          rest = byType[head[3]];
          step = 'address';
        } else {
          if (rest > 0 && socket.read(rest) === null) return;
          done();
          return resolve(socket);
        }
      }
    };
    if (deadline.aborted) return onAbort();
    socket.on('readable', onReadable).once('error', fail).once('close', onClose);
    deadline.addEventListener('abort', onAbort, { once: true });
    socket.connect({ host: '127.0.0.1', port: tor.port }, () => socket.write(Buffer.from([5, 1, 2])));
  });
}

let extraRoot: string | null = null;

/** Tests only: also trusts this root (PEM), on top of Node's own list. */
export function trustRootForTests(root: string | null): void {
  extraRoot = root;
}

/** TLS over an open connection, checking the certificate against `host` (Node's own list of roots). */
function secure(socket: Socket, host: string, servername: string | undefined, deadline: AbortSignal): Promise<Socket> {
  const bare = host.replace(/^\[|\]$/g, '');
  const name = tcp.isIP(bare) ? undefined : (servername || bare);
  const ca = extraRoot === null ? undefined : [...tls.rootCertificates, extraRoot];
  const secured = tls.connect({ socket, host: bare, servername: name, ca, ALPNProtocols: ['http/1.1'] });
  return untilReady(secured, deadline, 'secureConnect', () => secured);
}

type ConnectOptions = { hostname: string; port?: string | number; protocol?: string; servername?: string | null };
type Connected = (error: Error | null, socket: Socket | null) => void;

/**
 * Opens a connection for `circuit` ('local': only to this machine) by the route in force now. With `own`, on a
 * circuit apart from the kind's: the isolation key is the kind's followed by it.
 */
export async function open(circuit: Circuit | 'local', options: ConnectOptions, own?: string): Promise<Socket> {
  const host = options.hostname.replace(/^\[|\]$/g, '');
  const https = options.protocol === 'https:' || options.protocol === 'wss:';
  const port = Number(options.port) || (https ? 443 : 80);
  const deadline = AbortSignal.timeout(CONNECT_TIMEOUT_MS);
  const how = routeFor(host);
  let socket: Socket;
  if (how === 'local') socket = await plain(host, port, false, deadline);
  else if (circuit === 'local') throw new Error('Not an address on this machine');
  else if (how === 'direct') socket = await plain(host, port, true, deadline);
  else if (how === 'tor' && route.tor !== null) socket = await throughTor(route.tor, isolationKey(route.tor.circuits[circuit], own), host, port, deadline);
  else throw new Error('No way out: Tor is not set');
  socket.setNoDelay(true);
  socket.setKeepAlive(true, 60_000);
  return https ? secure(socket, host, options.servername ?? undefined, deadline) : socket;
}

/** The SOCKS user name of a kind's circuit, or of one apart from it (`own`). */
export const isolationKey = (kind: string, own?: string): string => (own === undefined ? kind : `${kind}.${own}`);

function connector(circuit: Circuit | 'local', own?: string) {
  return (options: ConnectOptions, callback: Connected) => {
    open(circuit, options, own).then((socket) => callback(null, socket), (e: Error) => callback(e, null));
  };
}

const agent = (circuit: Circuit | 'local', own?: string) => new Agent({ connect: connector(circuit, own) as never });

/** One dispatcher per kind of traffic, and one that only reaches this machine (the proof server). */
export const dispatchers: Record<Circuit | 'local', Dispatcher> = {
  wallet: agent('wallet'),
  indexer: agent('indexer'),
  node: agent('node'),
  health: agent('health'),
  local: agent('local'),
};

// The wallet SDK (and anything else) uses the global fetch and WebSocket: they go through the wallet's circuit.
setGlobalDispatcher(dispatchers.wallet);

// --- the indexer's circuits ---------------------------------------------------------------------------

/** A circuit of its own: the dispatcher of its requests, and `close` once they are done. */
export type OwnCircuit = { dispatcher: Dispatcher; own: string; close: () => void };

/** A shared indexer circuit is replaced when this old... */
export const INDEXER_CIRCUIT_MAX_AGE_MS = 10 * 60_000;
/** ...or when unused for this long: what is read later is not tied to what was read before the pause. */
export const INDEXER_CIRCUIT_MAX_IDLE_MS = 2 * 60_000;

/** What the registry is read for, each on circuits of its own. */
export type IndexerUse = 'registry' | 'bonos' | 'pay';

function ownCircuit(label: string): OwnCircuit {
  const own = `${label}-${randomBytes(12).toString('hex')}`;
  const made = agent('indexer', own);
  // Closed once its requests in flight are done: nothing is cut.
  return { dispatcher: made, own, close: () => void made.close().catch(() => {}) };
}

const shared = new Map<IndexerUse, { circuit: OwnCircuit; born: number; used: number }>();

/**
 * The Tor circuits of the reads of the registry. They all read the whole state, so the indexer never sees which leaf
 * or address matters, but on one circuit it would see that they come from the same profile, and when: a read, and
 * seconds later an address on chain, again and again, ties that profile's addresses together.
 * - `once`: a circuit for one operation (each `contract.proveCall`, each `stamp.checkpoint`), closed after it.
 * - `shared`: the circuit of the other reads of one use, replaced when it is INDEXER_CIRCUIT_MAX_AGE_MS old or was
 *   idle for INDEXER_CIRCUIT_MAX_IDLE_MS, and whenever a proof of an address starts or ends (`retire`): the reads
 *   that lead to one address and those that lead to the next do not share one unless they are moments apart.
 */
export const indexerCircuits = {
  once: (label: string): OwnCircuit => ownCircuit(label),
  shared(use: IndexerUse, now = Date.now()): OwnCircuit {
    const held = shared.get(use);
    if (held && now - held.born <= INDEXER_CIRCUIT_MAX_AGE_MS && now - held.used <= INDEXER_CIRCUIT_MAX_IDLE_MS) {
      held.used = now;
      return held.circuit;
    }
    held?.circuit.close();
    const circuit = ownCircuit(use);
    shared.set(use, { circuit, born: now, used: now });
    return circuit;
  },
  retire(): void {
    for (const held of shared.values()) held.circuit.close();
    shared.clear();
  },
};
