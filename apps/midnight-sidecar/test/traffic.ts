// What the sidecar sends over the network, recorded and checked against what it may send: the wallet
// is shielded only, so no NIGHT or DUST address or key and no per-transaction query may ever leave the process. The
// node gets exactly one kind of request, `chain.head` (src/head.ts): an HTTP POST of a constant JSON-RPC body
// (`state_getStorage` of the fixed `Timestamp.Now` key), which names nothing of this device. Nothing else reaches the
// node: no WebSocket, no other method, no other parameter, header or path. Used by test/traffic.test.ts (fake node,
// indexer and proof server, in process) and by test-devnet/traffic.devnet.ts (the real sidecar process on the devnet,
// through test-devnet/traffic-recorder.ts).
//
// The recorder wraps the global `fetch` and `WebSocket` (net.ts and the wallet SDK both end there) and sees every
// TCP socket the process opens (`net.client.socket`), so a client that bypasses both globals still shows up (its
// destination is checked, its content is not read). URLs, request headers and bodies are scanned for the secrets,
// bodies also when they come inside a `Request` object. DNS lookups are not recorded.
import dc from 'node:diagnostics_channel';
import type { Socket } from 'node:net';
import * as ledger from '@midnightntwrk/ledger-v9';
import {
  createKeystore, DustAddress, MidnightBech32m, ShieldedAddress, ShieldedCoinPublicKey, ShieldedEncryptionPublicKey,
  ShieldedEncryptionSecretKey, WalletSeeds,
} from '@midnightntwrk/wallet-sdk';

/** A value that must not leave the process: its forms as they could travel (hex of its bytes, or Bech32m text). */
export type Secret = {
  label: string;
  /** `everywhere`: not even to the local proof server. `indexer`: may only reach the local proof server. */
  scope: 'everywhere' | 'indexer';
  hex: string[];
  text: string[];
};

/** A secret found in a payload. */
export type Found = Pick<Secret, 'label' | 'scope'>;

export type Hit =
  | { kind: 'http'; url: string; method: string; headers: Record<string, string>; body?: string; bytes: number; found: Found[] }
  | { kind: 'ws-open'; url: string }
  | { kind: 'ws-send'; url: string; body?: string; bytes: number; found: Found[] }
  | { kind: 'tcp'; to: string };

/** Text bodies up to this size are kept whole (GraphQL requests are a few hundred bytes); larger ones only scanned. */
const KEEP_TEXT_BYTES = 64 * 1024;

const lower = (h: string) => h.toLowerCase();
const hexOf = (b: Uint8Array) => Buffer.from(b).toString('hex');

/**
 * The wallet seed itself and every key and address it gives, for NIGHT, DUST and the shielded wallet. The NIGHT and
 * DUST ones are derived here only to look for them: the sidecar never derives them. The shielded ones may reach the
 * local proof server (it proves the wallet's own spends and outputs) but never the indexer. The DUST secret key has
 * no serialized form in the ledger API, so the DUST seed it is derived from stands for it.
 */
export function walletSecrets(seed: Uint8Array, network: string): Secret[] {
  const seeds = WalletSeeds.fromMasterSeed(seed);
  const night = createKeystore({ kind: 'schnorr', secret: seeds.unshielded } as never, network);
  const dust = ledger.DustSecretKey.fromSeed(seeds.dust);
  const dustAddress = new DustAddress(dust.publicKey);
  const keys = ledger.ZswapSecretKeys.fromSeed(seeds.shielded);
  const address = new ShieldedAddress(
    new ShieldedCoinPublicKey(Buffer.from(keys.coinPublicKey, 'hex')),
    new ShieldedEncryptionPublicKey(Buffer.from(keys.encryptionPublicKey, 'hex')),
  );
  const esk = keys.encryptionSecretKey;
  const secrets: Secret[] = [
    { label: 'master seed', scope: 'everywhere', hex: [hexOf(seed)], text: [] },
    { label: 'DUST seed (stands for the DUST secret key)', scope: 'everywhere', hex: [hexOf(seeds.dust)], text: [] },
    { label: 'shielded seed', scope: 'everywhere', hex: [hexOf(seeds.shielded)], text: [] },
    {
      label: 'shielded coin secret key', scope: 'indexer',
      hex: [hexOf(keys.coinSecretKey.yesIKnowTheSecurityImplicationsOfThis_serialize())], text: [],
    },
    {
      label: 'NIGHT address', scope: 'everywhere',
      hex: [String(night.getAddress()), (night.getPublicKey() as unknown as { value: string }).value],
      text: [night.getBech32Address().asString()],
    },
    { label: 'NIGHT signing key', scope: 'everywhere', hex: [hexOf(night.getSecretKey())], text: [] },
    {
      label: 'DUST address', scope: 'everywhere',
      hex: [dustAddress.hexString, hexOf(dustAddress.serialize())],
      text: [MidnightBech32m.encode(network, dustAddress).asString()],
    },
    { label: 'shielded coin public key', scope: 'indexer', hex: [keys.coinPublicKey], text: [] },
    { label: 'shielded encryption public key', scope: 'indexer', hex: [keys.encryptionPublicKey], text: [] },
    { label: 'shielded address', scope: 'indexer', hex: [], text: [MidnightBech32m.encode(network, address).asString()] },
    {
      label: 'viewing key', scope: 'indexer',
      hex: [hexOf(esk.yesIKnowTheSecurityImplicationsOfThis_serialize())],
      text: [ShieldedEncryptionSecretKey.codec.encode(network, new ShieldedEncryptionSecretKey(esk)).asString()],
    },
  ];
  for (const s of Object.values(seeds)) if (s instanceof Uint8Array) s.fill(0);
  // A serialized key carries a tag before its 32 bytes: the bare 32 bytes are looked for too.
  const forms = (hex: string[]) => [...new Set(hex.map(lower).flatMap((h) => (h.length > 64 ? [h, h.slice(-64)] : [h])))];
  for (const s of secrets) {
    s.hex = forms(s.hex);
    if (s.hex.some((h) => h.length < 64)) throw new Error(`walletSecrets: short form of the ${s.label}`);
  }
  return secrets;
}

/** The secrets found in a payload: as raw bytes, as hex text (either case) or as Bech32m text. */
export function secretsIn(payload: Uint8Array, secrets: Secret[]): Found[] {
  const buf = Buffer.from(payload.buffer, payload.byteOffset, payload.byteLength);
  const has = (needle: Buffer) => needle.length > 0 && buf.indexOf(needle) >= 0;
  return secrets
    .filter((s) =>
      s.hex.some((h) => has(Buffer.from(h, 'hex')) || has(Buffer.from(h)) || has(Buffer.from(h.toUpperCase())))
      || s.text.some((t) => has(Buffer.from(t))))
    .map(({ label, scope }) => ({ label, scope }));
}

/** Bytes of a fetch/WebSocket body (string, bytes or ArrayBuffer); undefined for anything else (streams, forms...). */
function bytesOf(body: unknown): Uint8Array | undefined {
  if (typeof body === 'string') return Buffer.from(body);
  if (ArrayBuffer.isView(body)) return new Uint8Array(body.buffer, body.byteOffset, body.byteLength);
  if (body instanceof ArrayBuffer) return new Uint8Array(body);
  return undefined;
}

function payloadOf(body: unknown, secrets: Secret[]): { body?: string; bytes: number; found: Found[] } {
  if (body === undefined || body === null) return { bytes: 0, found: [] };
  const bytes = bytesOf(body);
  if (!bytes) return { body: `<unreadable body: ${Object.prototype.toString.call(body)}>`, bytes: -1, found: [] };
  const found = secretsIn(bytes, secrets);
  return typeof body === 'string' && bytes.byteLength <= KEEP_TEXT_BYTES
    ? { body, bytes: bytes.byteLength, found }
    : { bytes: bytes.byteLength, found };
}

const urlOf = (input: unknown) => (input instanceof Request ? input.url : String(input));

/** The request headers, lower-case names: those of a `Request`, overridden by those of `init` (as `fetch` does). */
function headersOf(request: Request | undefined, init: RequestInit | undefined): Record<string, string> {
  const headers = new Headers(request?.headers);
  new Headers(init?.headers).forEach((value, name) => headers.set(name, value));
  return Object.fromEntries(headers);
}

/** A fetch, recorded: method, URL, headers and body (the body read from a `Request` copy when `init` has none). */
async function httpHit(input: unknown, init: RequestInit | undefined, secrets: Secret[]): Promise<Hit> {
  const request = input instanceof Request ? input : undefined;
  const url = urlOf(input);
  const method = init?.method ?? request?.method ?? 'GET';
  const headers = headersOf(request, init);
  let body: unknown = init?.body;
  if ((body === undefined || body === null) && request?.body) {
    const bytes = Buffer.from(await request.clone().arrayBuffer());
    // Kept as text when it is text (a JSON-RPC or GraphQL body), so the checks can read it.
    try {
      body = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
    } catch {
      body = bytes;
    }
  }
  const payload = payloadOf(body, secrets);
  // The URL and the headers may carry a secret too (a query parameter, an authorization header).
  const around = secretsIn(Buffer.from(`${url}\n${JSON.stringify(headers)}`), secrets);
  const found = [...payload.found, ...around.filter((f) => !payload.found.some((p) => p.label === f.label))];
  return { kind: 'http', url, method, headers, ...payload, found };
}

export type Recorder = { hits: Hit[]; setSecrets: (s: Secret[]) => void; stop: () => void };

/**
 * Starts recording the process's outgoing traffic. Wraps the current global `fetch` and `WebSocket` (which may be
 * fakes installed before) and listens for TCP sockets. `stop` puts the globals back.
 */
export function recordTraffic(initialSecrets: Secret[] = []): Recorder {
  const hits: Hit[] = [];
  let secrets = initialSecrets;
  const g = globalThis as { fetch: typeof fetch; WebSocket?: typeof WebSocket };
  const realFetch = g.fetch;
  const RealWebSocket = g.WebSocket;
  g.fetch = async (input, init) => {
    hits.push(await httpHit(input, init, secrets));
    return realFetch(input, init);
  };
  if (RealWebSocket) {
    g.WebSocket = class RecordedWebSocket extends RealWebSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols);
        hits.push({ kind: 'ws-open', url: String(url) });
      }
      override send(data: Parameters<WebSocket['send']>[0]): void {
        hits.push({ kind: 'ws-send', url: this.url, ...payloadOf(data, secrets) });
        super.send(data);
      }
    } as typeof WebSocket;
  }
  const onSocket = (message: unknown) => {
    const socket = (message as { socket: Socket }).socket;
    const hit: { kind: 'tcp'; to: string } = { kind: 'tcp', to: 'unknown' };
    hits.push(hit);
    // The target is known once the address is resolved; a refused connection still counts.
    socket.once('connectionAttempt', (ip: string, port: number) => { hit.to = `${ip}:${port}`; });
    socket.once('connect', () => { hit.to = `${socket.remoteAddress}:${socket.remotePort}`; });
  };
  dc.subscribe('net.client.socket', onSocket);
  return {
    hits,
    setSecrets: (s) => { secrets = s; },
    stop: () => {
      g.fetch = realFetch;
      if (RealWebSocket) g.WebSocket = RealWebSocket;
      dc.unsubscribe('net.client.socket', onSocket);
    },
  };
}

// --- What may be sent -----------------------------------------------------------------------------------------------

const normal = (doc: string) => doc.replace(/\s+/g, ' ').trim();

/**
 * Every GraphQL document the sidecar may send to the indexer, and nothing else. Whitespace does not count.
 * - The sidecar's own reads (packages/midnight/src/indexer.ts `LATEST`, `STATE_AT`, `CALL_STATES_AT`; `ping` in
 *   handlers.ts): the latest height, and a contract's state at a block (public data, by contract address).
 * - The shielded wallet (wallet-sdk-indexer-client): `BlockHash` (the latest block, and block 0 for the chain version
 *   probe), and the global stream of shielded events `zswapLedgerEvents` (`ZswapEvents` and `ZswapEventTip`), which
 *   carries no key or address: the wallet finds its own coins locally.
 * Not here, on purpose: `transactions` (TransactionHistoryDetail, TransactionStatus: one query per transaction of the
 * wallet), `connect`/`shieldedTransactions` (they hand the indexer the viewing key), and every unshielded (NIGHT) or
 * DUST query or subscription.
 */
export const ALLOWED_DOCUMENTS: ReadonlyMap<string, string> = new Map([
  ['latest height', '{ block { height } }'],
  ['contract state', `query ($address: HexEncoded!, $offset: BlockOffset) { block(offset: $offset) { height hash timestamp }
    contract(address: $address, offset: $offset) { state } }`],
  ['contract call states', `query ($address: HexEncoded!, $offset: BlockOffset) {
    block(offset: $offset) { height hash timestamp ledgerParameters contractZswapState(address: $address) }
    contract(address: $address, offset: $offset) { state } }`],
  ['BlockHash', `query BlockHash($offset: BlockOffset) { block(offset: $offset) { height hash protocolVersion
    ledgerParameters timestamp zswapEndIndex dustCommitmentEndIndex dustGenerationEndIndex dustCommitmentMerkleTreeRoot
    dustGenerationMerkleTreeRoot } }`],
  ['ZswapEvents', 'subscription ZswapEvents($id: Int) { zswapLedgerEvents(id: $id) { id raw protocolVersion maxId } }'],
  ['ZswapEventTip', 'subscription ZswapEventTip($id: Int) { zswapLedgerEvents(id: $id) { id maxId } }'],
].map(([name, doc]) => [normal(doc), name]));

/** The name of an allowed document, or undefined. */
export const allowedDocument = (doc: string) => ALLOWED_DOCUMENTS.get(normal(doc));

/** Proof server routes: prove, check a circuit, version (ping). */
const PROVER_PATHS = new Set(['/prove', '/check', '/version']);
/** The only WebSocket messages the client side of graphql-transport-ws sends. */
const WS_TYPES = new Set(['connection_init', 'subscribe', 'complete', 'ping', 'pong']);
/** Words that only a per-transaction, NIGHT or DUST query (or a viewing-key session) would carry. */
const FORBIDDEN_WORDS = /\b(transactions|TransactionHistoryDetail|TransactionStatus|shieldedTransactions|connect|disconnect|viewingKey|sessionId)\b|unshielded|dust(?!(Commitment|Generation)(EndIndex|MerkleTreeRoot)\b)/i;

export type Expected = {
  endpoints: { indexer: string; indexerWs: string; proofServer: string; node: string };
  /** Contract addresses the sidecar may read the state of. */
  contracts: string[];
  /** `host:port` a TCP socket may go to (none when every service is faked in process). */
  tcp: string[];
};

const hostPort = (url: string) => {
  const u = new URL(url);
  const port = u.port || ({ 'http:': '80', 'https:': '443', 'ws:': '80', 'wss:': '443' } as Record<string, string>)[u.protocol];
  return `${u.hostname.replace(/^\[|\]$/g, '')}:${port}`;
};

/** A GraphQL request: an allowed document with variables that carry only public, expected values. */
function checkGraphql(where: string, payload: unknown, expected: Expected): string[] {
  if (typeof payload !== 'object' || payload === null) return [`${where}: not a GraphQL request`];
  const { query, variables = {}, ...rest } = payload as { query?: unknown; variables?: Record<string, unknown> };
  const problems: string[] = [];
  if (typeof query !== 'string') return [`${where}: no query`];
  const extra = Object.keys(rest).filter((k) => k !== 'operationName' && k !== 'extensions');
  if (extra.length > 0) problems.push(`${where}: unexpected fields ${extra.join(', ')}`);
  if (FORBIDDEN_WORDS.test(query)) problems.push(`${where}: per-transaction, NIGHT or DUST query: ${normal(query)}`);
  const name = allowedDocument(query);
  if (!name) problems.push(`${where}: GraphQL document not allowed: ${normal(query)}`);
  for (const [key, value] of Object.entries(variables ?? {})) {
    const ok = key === 'address' ? expected.contracts.includes(String(value))
      : key === 'id' ? value === null || Number.isSafeInteger(value)
      : key === 'offset' ? value === null || (typeof value === 'object' && value !== null
        && Object.keys(value).length === 1 && Number.isSafeInteger((value as { height?: unknown }).height))
      : false;
    if (!ok) problems.push(`${where}: variable not allowed: ${key}=${JSON.stringify(value)}`);
  }
  return problems;
}

/**
 * The only body the node may receive: `chain.head` (src/head.ts), `state_getStorage` of `pallet_timestamp::Now`
 * (twox128("Timestamp") ++ twox128("Now")). Written out here rather than imported, so a change in the sidecar's request
 * shows up as a failure.
 */
export const NODE_HEAD_BODY =
  '{"jsonrpc":"2.0","id":1,"method":"state_getStorage","params":["0xf0c365c3cf59d671eb72da0e7a4113c49f1f0515f462cdcf84e0f1d6045dfcbb"]}';

/** The node's HTTP URL (ws → http, wss → https: the same port serves both), as `chain.head` calls it. */
export function nodeHttp(node: string): string {
  const url = new URL(node);
  url.protocol = ({ 'ws:': 'http:', 'wss:': 'https:' } as Record<string, string>)[url.protocol] ?? url.protocol;
  return url.toString();
}

/** Is it the `chain.head` request, exactly: POST to the node's URL, the constant body, only a JSON content type? */
function isNodeHead(hit: Extract<Hit, { kind: 'http' }>, node: string): boolean {
  const headers = Object.entries(hit.headers);
  return hit.method === 'POST' && hit.url === nodeHttp(node) && hit.body === NODE_HEAD_BODY
    && headers.length === 1 && headers[0][0] === 'content-type' && headers[0][1] === 'application/json';
}

/** Every way the recorded traffic breaks the rules; empty if it is all allowed. */
export function trafficProblems(hits: Hit[], expected: Expected): string[] {
  const { indexer, indexerWs, proofServer, node } = expected.endpoints;
  const nodeAt = hostPort(node);
  const problems: string[] = [];
  // A real fetch opens at most one TCP socket per request (it may reuse one): no more sockets to the node than
  // allowed `chain.head` requests.
  let nodeSockets = hits.filter((h) => h.kind === 'http' && isNodeHead(h, node)).length;
  const carried = (where: string, found: Found[], prover = false) => {
    // The local proof server proves the wallet's own spends and outputs: shielded keys reach it, NIGHT/DUST never.
    for (const f of found) if (!prover || f.scope === 'everywhere') problems.push(`${where}: carries the ${f.label}`);
  };
  for (const hit of hits) {
    if (hit.kind === 'tcp') {
      if (hit.to === nodeAt) {
        if (nodeSockets > 0) nodeSockets -= 1;
        else problems.push(`TCP connection to the node beyond its chain.head requests (${hit.to})`);
      }
      else if (!expected.tcp.includes(hit.to)) problems.push(`TCP connection not allowed: ${hit.to}`);
      continue;
    }
    if (hit.kind === 'ws-open') {
      if (hostPort(hit.url) === nodeAt) problems.push(`WebSocket to the node: ${hit.url}`);
      else if (hit.url !== indexerWs) problems.push(`WebSocket not allowed: ${hit.url}`);
      continue;
    }
    if (hit.kind === 'ws-send') {
      if (hit.url !== indexerWs) problems.push(`WebSocket message not to the indexer: ${hit.url}`);
      carried('WebSocket message', hit.found);
      let message: { type?: unknown; payload?: unknown };
      try {
        message = JSON.parse(hit.body ?? '');
      } catch {
        problems.push(`WebSocket message that is not graphql-transport-ws JSON (${hit.bytes} bytes)`);
        continue;
      }
      if (!WS_TYPES.has(String(message.type))) problems.push(`WebSocket message type not allowed: ${String(message.type)}`);
      if (message.type === 'connection_init' && message.payload !== undefined && Object.keys(message.payload ?? {}).length > 0) {
        problems.push(`WebSocket connection_init with a payload: ${JSON.stringify(message.payload)}`);
      }
      if (message.type === 'subscribe') problems.push(...checkGraphql('subscription', message.payload, expected));
      continue;
    }
    // http
    const url = new URL(hit.url);
    if (hostPort(hit.url) === nodeAt) {
      if (!isNodeHead(hit, node)) {
        problems.push(`HTTP request to the node other than chain.head: ${hit.method} ${hit.url} ${hit.body ?? `(${hit.bytes} bytes)`}`);
      }
      carried('node request', hit.found);
    } else if (hit.url === indexer) {
      carried('indexer request', hit.found);
      if (hit.method !== 'POST' || hit.body === undefined) {
        problems.push(`indexer request that is not a GraphQL POST: ${hit.method} (${hit.bytes} bytes)`);
        continue;
      }
      let payload: unknown;
      try {
        payload = JSON.parse(hit.body);
      } catch {
        problems.push('indexer request that is not JSON');
        continue;
      }
      problems.push(...checkGraphql('indexer request', payload, expected));
    } else if (url.origin === proofServer && PROVER_PATHS.has(url.pathname) && url.search === '') {
      carried(`proof server request ${url.pathname}`, hit.found, true);
    } else {
      problems.push(`request not allowed: ${hit.method} ${hit.url}`);
    }
  }
  return problems;
}

/** A short summary of the traffic, by destination and GraphQL document, for the test log. */
export function summary(hits: Hit[]): string {
  const rows = new Map<string, number>();
  for (const hit of hits) {
    let key: string;
    if (hit.kind === 'tcp') key = `tcp ${hit.to}`;
    else if (hit.kind === 'ws-open') key = `ws-open ${hit.url}`;
    else {
      let doc = '';
      try {
        const j = JSON.parse(hit.body ?? 'null');
        const q = j?.query ?? j?.payload?.query;
        doc = q ? ` ${allowedDocument(q) ?? normal(q).slice(0, 60)}` : j?.type ? ` ${j.type}` : '';
      } catch {
        doc = ` (${hit.bytes} bytes)`;
      }
      key = `${hit.kind} ${hit.kind === 'http' ? new URL(hit.url).pathname : ''}${doc}`;
    }
    rows.set(key, (rows.get(key) ?? 0) + 1);
  }
  return [...rows].map(([k, n]) => `${String(n).padStart(5)}x ${k}`).join('\n');
}
