// No NIGHT or DUST address, no seed or secret key, no viewing key and no per-transaction query leaves
// the sidecar, and the node receives only `chain.head`, a constant request that names nothing of this device (the
// core calls it before re-proving a slot and to time an address's inclusion). The real handlers and the real wallet
// SDK run here (open, sync, chain.head, faucet, buyBono, close) against a fake chain served in process behind the
// global fetch and WebSocket: a node that answers `chain.head`, an indexer that answers GraphQL over HTTP and
// graphql-transport-ws, with a timeline of real ledger events (a coin for the wallet among them), and a proof server
// that answers with recorded proofs. Everything sent is recorded (test/traffic.ts) and checked against the allowed
// list; any real TCP socket fails the test, since every service is faked. The same check runs on the devnet against
// the real process in test-devnet/traffic.devnet.ts.
//
// To re-record the proof server's /check answers for buyBono and mint (with the local proof server on 6300):
//   NIGHTMAIL_RECORD_PROOFS=1 node --test test/traffic.test.ts
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { ContractOperation, type ContractState, createConstructorContext } from '@midnight-ntwrk/compact-runtime';
import * as ledger from '@midnightntwrk/ledger-v9';
import { ProtocolVersion, WalletSeeds } from '@midnightntwrk/wallet-sdk';
import { REGISTRY_DIR } from '@nightmail/midnight';
import { createHandlers } from '../src/handlers.ts';
import { contractStateOf, deploy, hex } from '../../../packages/midnight/test/helpers.ts';
import { ctx, json, LEDGER_PARAMETERS, ZSWAP_STATE } from './helpers.ts';
import {
  allowedDocument, type Expected, type Found, type Hit, NODE_HEAD_BODY, nodeHttp, recordTraffic, type Recorder, summary,
  trafficProblems, walletSecrets,
} from './traffic.ts';

const init = json('rpc/initialize.json');
const { indexer: INDEXER, indexerWs: INDEXER_WS, proofServer: PROOF_SERVER, node: NODE } = init.endpoints;
const NETWORK: string = init.network;
const PRICE = 100n;
const TIP = 40;
const RECORDING = process.env.NIGHTMAIL_RECORD_PROOFS === '1';

// --- The chain --------------------------------------------------------------------------------------------------

/** A deployed contract's state (hex) with the verifier keys of the circuits the wallet calls. */
function deployed(state: ContractState, dir: string, circuits: string[]): string {
  for (const circuit of circuits) {
    const op = new ContractOperation();
    op.verifierKey = readFileSync(path.join(dir, 'keys', `${circuit}.verifier`));
    state.setOperation(circuit, op);
  }
  return hex(state.serialize());
}

async function tokenState(): Promise<string> {
  const entry = import.meta.resolve('@nightmail/contracts/managed/token/contract/index.js');
  const { Contract } = await import(entry);
  const initial = await new Contract({}).initialState(createConstructorContext({}, 'd0'.repeat(32)));
  return deployed(initial.currentContractState, path.dirname(path.dirname(new URL(entry).pathname)), ['mint']);
}

/**
 * Real zswap events, as the indexer serves them: each output is applied to a blank ledger (balancing and proofs off,
 * as in the ledger's own tests) and the event it emits is kept.
 */
function zswapEvents(outputs: { color: string; value: bigint; coinPublicKey: string; encryptionPublicKey: string }[]) {
  let state = ledger.LedgerState.blank(NETWORK);
  const strictness = new ledger.WellFormedStrictness();
  strictness.enforceBalancing = false;
  strictness.verifyNativeProofs = false;
  strictness.verifyContractProofs = false;
  const events: { id: number; raw: string }[] = [];
  for (const o of outputs) {
    const output = ledger.ZswapOutput.new(ledger.createShieldedCoinInfo(o.color, o.value), 0, o.coinPublicKey, o.encryptionPublicKey);
    const tx = ledger.Transaction.fromParts(NETWORK, ledger.ZswapOffer.fromOutput(output, o.color, o.value)).eraseProofs();
    const now = new Date();
    const seconds = BigInt(Math.floor(now.getTime() / 1000));
    const block = { secondsSinceEpoch: seconds, secondsSinceEpochErr: 30, parentBlockHash: '00'.repeat(32), lastBlockTime: seconds - 6n };
    const [next, result] = state.apply(tx.wellFormed(state, strictness, now), new ledger.TransactionContext(state, block));
    assert.equal(result.type, 'success', result.error);
    state = next;
    for (const event of result.events) events.push({ id: events.length + 1, raw: hex(event.serialize()) });
  }
  return events.map((e) => ({ ...e, protocolVersion: Number(ProtocolVersion.V9NativeForkVersion), maxId: events.length }));
}

type Chain = {
  contracts: Map<string, string>;
  events: ReturnType<typeof zswapEvents>;
  /** Circuit whose /check answer the proof server gives. */
  checking?: string;
  /** The node's latest block time (Unix ms). */
  headAt: number;
};

const blockAt = (height: number, chain: Chain) => ({
  height, hash: height.toString(16).padStart(64, '0'), timestamp: Date.now(), ledgerParameters: LEDGER_PARAMETERS,
});

function indexerAnswer(chain: Chain, body: { query: string; variables?: any }) {
  const v = body.variables ?? {};
  switch (allowedDocument(body.query)) {
    case 'latest height':
      return { data: { block: { height: TIP } } };
    case 'contract call states': {
      const state = chain.contracts.get(v.address);
      return {
        data: {
          block: { ...blockAt(v.offset.height, chain), contractZswapState: ZSWAP_STATE },
          contract: state === undefined ? null : { state },
        },
      };
    }
    case 'BlockHash': {
      const height = v.offset?.height ?? TIP;
      return {
        data: {
          block: {
            ...blockAt(height, chain), protocolVersion: Number(ProtocolVersion.V9NativeForkVersion),
            zswapEndIndex: height === 0 ? 0 : chain.events.length, dustCommitmentEndIndex: 0, dustGenerationEndIndex: 0,
            dustCommitmentMerkleTreeRoot: null, dustGenerationMerkleTreeRoot: null,
          },
        },
      };
    }
    default:
      return { errors: [{ message: 'not served by the fake indexer' }] };
  }
}

// Recorded proof server answers (fixtures/proof-server.json): /check per circuit; /prove with any recorded proof,
// since the client never verifies proofs (the node does).
const FIXTURE = new URL('./fixtures/proof-server.json', import.meta.url);
const recorded: Record<string, Record<string, string>> = JSON.parse(readFileSync(FIXTURE, 'utf8'));
const realFetch = globalThis.fetch;

async function proverAnswer(chain: Chain, route: string, init: RequestInit): Promise<Response> {
  if (route === '/version') return new Response('9.0.2');
  if (route === '/prove') return new Response(Buffer.from(recorded.createAlias['/prove'], 'hex'));
  assert.equal(route, '/check');
  const circuit = chain.checking;
  assert.ok(circuit, 'a /check outside of a contract call');
  if (RECORDING) {
    const res = await realFetch(`http://127.0.0.1:6300${route}`, { method: 'POST', body: init.body, headers: init.headers });
    assert.ok(res.ok, `proof server: HTTP ${res.status}`);
    (recorded[circuit] ??= {})[route] = hex(new Uint8Array(await res.arrayBuffer()));
    writeFileSync(FIXTURE, JSON.stringify(recorded, null, 1) + '\n');
  }
  const answer = recorded[circuit]?.[route];
  assert.ok(answer, `no recorded ${route} answer for ${circuit} (see the header to record it)`);
  return new Response(Buffer.from(answer, 'hex'));
}

/** The node's `Timestamp.Now`: Unix ms as a SCALE u64 (little endian) in hex. */
function nodeTimestamp(ms: number): string {
  const b = Buffer.alloc(8);
  b.writeBigUInt64LE(BigInt(ms));
  return `0x${b.toString('hex')}`;
}

/** The fake chain's fetch: the node, the indexer and the proof server; anything else fails as a refused connection would. */
const fakeFetch = (chain: Chain): typeof fetch => async (input, init = {}) => {
  const url = input instanceof Request ? input.url : String(input);
  if (url === nodeHttp(NODE)) return Response.json({ jsonrpc: '2.0', id: 1, result: nodeTimestamp(chain.headAt) });
  if (url === INDEXER) return Response.json(indexerAnswer(chain, JSON.parse(String(init.body))));
  if (url.startsWith(`${PROOF_SERVER}/`)) return proverAnswer(chain, url.slice(PROOF_SERVER.length), init);
  throw new TypeError('fetch failed');
};

/**
 * The fake chain's WebSocket: the server side of graphql-transport-ws for the indexer's zswapLedgerEvents (from the
 * requested id, inclusive; the stream stays open, as the indexer's does). Any other URL fails to connect.
 */
const fakeWebSocket = (chain: Chain) => class FakeIndexerSocket {
  static CONNECTING = 0;
  static OPEN = 1;
  static CLOSING = 2;
  static CLOSED = 3;
  readonly url: string;
  readyState = 0;
  protocol = 'graphql-transport-ws';
  binaryType = 'blob';
  onopen: ((e: unknown) => void) | null = null;
  onmessage: ((e: { data: string }) => void) | null = null;
  onclose: ((e: { code: number; reason: string; wasClean: boolean }) => void) | null = null;
  onerror: ((e: unknown) => void) | null = null;

  constructor(url: string | URL) {
    this.url = String(url);
    setTimeout(() => {
      if (this.url !== INDEXER_WS) {
        this.onerror?.(new Event('error'));
        this.close(1006, 'refused');
        return;
      }
      this.readyState = 1;
      this.onopen?.(new Event('open'));
    });
  }

  private reply(message: object) {
    setTimeout(() => { if (this.readyState === 1) this.onmessage?.({ data: JSON.stringify(message) }); });
  }

  send(data: string) {
    const m = JSON.parse(data);
    if (m.type === 'connection_init') this.reply({ type: 'connection_ack' });
    else if (m.type === 'ping') this.reply({ type: 'pong' });
    else if (m.type === 'subscribe') {
      const name = allowedDocument(m.payload.query);
      if (name !== 'ZswapEvents' && name !== 'ZswapEventTip') {
        this.reply({ type: 'error', id: m.id, payload: [{ message: 'not served by the fake indexer' }] });
        return;
      }
      const from = m.payload.variables?.id ?? 0;
      for (const e of chain.events.filter((e) => e.id >= from)) {
        const event = name === 'ZswapEvents' ? e : { id: e.id, maxId: e.maxId };
        this.reply({ type: 'next', id: m.id, payload: { data: { zswapLedgerEvents: event } } });
      }
    }
  }

  close(code = 1000, reason = '') {
    if (this.readyState === 3) return;
    this.readyState = 3;
    setTimeout(() => this.onclose?.({ code, reason, wasClean: true }));
  }
};

// --- The test ---------------------------------------------------------------------------------------------------

const globals = globalThis as { fetch: typeof fetch; WebSocket?: unknown };
const RealWebSocket = globals.WebSocket;
const expected: Expected = {
  endpoints: { indexer: INDEXER, indexerWs: INDEXER_WS, proofServer: PROOF_SERVER, node: NODE },
  contracts: [],
  tcp: RECORDING ? ['127.0.0.1:6300'] : [],
};

let chain: Chain;
let recorder: Recorder;
let handlers: ReturnType<typeof createHandlers> | undefined;
let stateDir: string;
const seed = randomBytes(32);
const R = 'a1'.repeat(32);
const T = 'b2'.repeat(32);

before(async () => {
  const color = randomBytes(32);
  const registry = await (deploy as (opts: object) => Promise<any>)({ color: new Uint8Array(color), price: PRICE, address: R });
  const keys = ledger.ZswapSecretKeys.fromSeed(WalletSeeds.fromMasterSeed(seed).shielded);
  const stranger = ledger.ZswapSecretKeys.fromSeed(randomBytes(32));
  const mine = { coinPublicKey: keys.coinPublicKey, encryptionPublicKey: keys.encryptionPublicKey };
  const theirs = { coinPublicKey: stranger.coinPublicKey, encryptionPublicKey: stranger.encryptionPublicKey };
  chain = {
    contracts: new Map([[R, deployed(contractStateOf(registry), REGISTRY_DIR, ['buyBono'])], [T, await tokenState()]]),
    events: zswapEvents([
      { color: color.toString('hex'), value: 700n, ...theirs },
      { color: color.toString('hex'), value: 3n * PRICE, ...mine },
      { color: ledger.sampleRawTokenType(), value: 5n, ...theirs },
    ]),
    headAt: 1_765_000_000_000,
  };
  expected.contracts = [R, T];
  stateDir = mkdtempSync(path.join(tmpdir(), 'nightmail-traffic-'));
  globals.fetch = fakeFetch(chain);
  globals.WebSocket = fakeWebSocket(chain);
  recorder = recordTraffic(walletSecrets(seed, NETWORK));
});

after(async () => {
  await handlers?.['wallet.close']({}, ctx()).catch(() => {}); // a failed step must not leave the wallet running
  recorder?.stop();
  globals.fetch = realFetch;
  globals.WebSocket = RealWebSocket;
  rmSync(stateDir, { recursive: true, force: true });
});

const docsSent = (hits: Hit[]) => new Set(hits.flatMap((h) => {
  if (h.kind !== 'http' && h.kind !== 'ws-send') return [];
  const j = JSON.parse(h.body ?? 'null');
  const q = j?.query ?? j?.payload?.query;
  return q ? [allowedDocument(q) ?? 'other'] : [];
}));

test('open, sync, chain.head, faucet, buyBono and close send nothing but the allowed traffic', { timeout: 120_000 }, async () => {
  const h = createHandlers({ initialized: null });
  handlers = h;
  await h.initialize(init, ctx());
  const ping = await h.ping({}, ctx()) as any;
  assert.deepEqual([ping.proofServer, ping.indexer], [true, true]);

  const opened = await h['wallet.open']({ seed: seed.toString('hex'), stateKey: randomBytes(32).toString('hex'), stateDir }, ctx()) as any;
  assert.match(opened.shieldedAddress, /^mn_shield-addr_undeployed1/);
  const balance = await h['wallet.sync']({}, ctx()) as any;
  assert.equal(balance.synced, true);
  assert.equal(balance.tokens.length, 1, 'the wallet found its own coin, and only it, in the global stream');
  assert.equal(balance.tokens[0].amount, (3n * PRICE).toString());

  // As the core does before re-proving a slot and to time an address's inclusion.
  assert.deepEqual(await h['chain.head']({}, ctx()), { timestamp: chain.headAt });

  chain.checking = 'mint';
  const minted = await h['wallet.faucet']({ tokenAddress: T, amount: '500' }, ctx()) as any;
  assert.match(minted.tx, /^[0-9a-f]+$/);

  chain.checking = 'buyBono';
  const bought = await h['wallet.buyBono']({ contractAddress: R, id: randomBytes(32).toString('hex'), amount: PRICE.toString() }, ctx()) as any;
  assert.equal(bought.outcome, 'sealed', JSON.stringify(bought));
  await h['wallet.close']({}, ctx());
  recorder.stop();

  const hits = recorder.hits;
  console.log(`traffic of open, sync, chain.head, faucet, buyBono and close:\n${summary(hits)}`);
  assert.deepEqual(trafficProblems(hits, expected), []);
  // It did talk to the chain the way the wallet does (a check that sees nothing proves nothing).
  for (const doc of ['ZswapEvents', 'BlockHash', 'contract call states', 'latest height']) {
    assert.ok(docsSent(hits).has(doc), `${doc} was sent`);
  }
  assert.ok(hits.some((x) => x.kind === 'http' && x.url === `${PROOF_SERVER}/prove`), 'proved through the proof server');
  assert.equal(hits.filter((x) => x.kind === 'http' && x.url === nodeHttp(NODE)).length, 1, 'chain.head reached the node, once');
});

// --- The check itself -------------------------------------------------------------------------------------------

const gql = (query: string, variables: object = {}) => JSON.stringify({ query, variables });
const JSON_TYPE = { 'content-type': 'application/json' };
const post = (url: string, body: string, found: Found[] = [], headers: Record<string, string> = JSON_TYPE): Hit =>
  ({ kind: 'http', url, method: 'POST', headers, body, bytes: body.length, found });
const subscribe = (query: string, variables: object = {}): Hit => {
  const body = JSON.stringify({ id: '1', type: 'subscribe', payload: { query, variables } });
  return { kind: 'ws-send', url: INDEXER_WS, body, bytes: body.length, found: [] };
};
const check = (...hits: Hit[]) => trafficProblems(hits, { ...expected, contracts: [R] });

test('the check accepts the allowed documents with public variables', () => {
  assert.deepEqual(check(
    post(INDEXER, gql('{ block { height } }')),
    post(INDEXER, gql(readFileSync(new URL('../../../packages/midnight/src/indexer.ts', import.meta.url), 'utf8')
      .match(/const CALL_STATES_AT = `([^`]*)`/)![1], { address: R, offset: { height: 3 } })),
    subscribe('subscription ZswapEvents($id: Int) { zswapLedgerEvents(id: $id) { id raw protocolVersion maxId } }', { id: null }),
    { kind: 'ws-open', url: INDEXER_WS },
    post(`${PROOF_SERVER}/prove`, 'x', [{ label: 'shielded coin public key', scope: 'indexer' }]),
  ), []);
});

test('the check fails on a per-transaction query, a NIGHT or DUST query, or a viewing-key session', () => {
  const perTx = 'query TransactionHistoryDetail($transactionHash: HexEncoded!) { transactions(offset: {hash: $transactionHash}) { hash } }';
  assert.notDeepEqual(check(post(INDEXER, gql(perTx, { transactionHash: 'ab'.repeat(32) }))), []);
  assert.notDeepEqual(check(subscribe('subscription { unshieldedTransactions(address: "mn_addr_x") { type } }')), []);
  assert.notDeepEqual(check(subscribe('subscription { dustLedgerEvents(id: 0) { id } }')), []);
  assert.notDeepEqual(check(post(INDEXER, gql('mutation { connect(viewingKey: "k") }'))), []);
  assert.notDeepEqual(check(post(INDEXER, gql('{ block { height transactions { hash } } }'))), []);
  assert.notDeepEqual(check(post(INDEXER, gql('{ block { height } }', { address: 'cc'.repeat(32) }))), [], 'an unknown address');
});

test('the check accepts chain.head to the node and nothing else', () => {
  const head = post(nodeHttp(NODE), NODE_HEAD_BODY);
  assert.deepEqual(check(head), []);
  assert.deepEqual(check(head, { kind: 'tcp', to: '127.0.0.1:9944' }), [], 'one socket for one request');
  assert.notDeepEqual(check(head, { kind: 'tcp', to: '127.0.0.1:9944' }, { kind: 'tcp', to: '127.0.0.1:9944' }), []);
  assert.notDeepEqual(check({ kind: 'tcp', to: '127.0.0.1:9944' }), [], 'a socket without chain.head');
  assert.notDeepEqual(check({ kind: 'ws-open', url: NODE }), []);
  assert.notDeepEqual(check(post('http://127.0.0.1:9944/', '{}')), []);
  const other = (method: string, params: unknown[]) => JSON.stringify({ jsonrpc: '2.0', id: 1, method, params });
  assert.notDeepEqual(check(post(nodeHttp(NODE), other('author_submitExtrinsic', ['0x00']))), [], 'another method');
  assert.notDeepEqual(check(post(nodeHttp(NODE), other('state_getStorage', [`0x${'ab'.repeat(32)}`]))), [], 'another key');
  assert.notDeepEqual(check(post(nodeHttp(NODE), NODE_HEAD_BODY.replace(']}', ',"0x00"]}'))), [], 'an extra parameter');
  assert.notDeepEqual(check(post(`${nodeHttp(NODE)}x`, NODE_HEAD_BODY)), [], 'another path');
  assert.notDeepEqual(check({ ...head, method: 'PUT' } as Hit), [], 'another method verb');
  assert.notDeepEqual(check(post(nodeHttp(NODE), NODE_HEAD_BODY, [], { ...JSON_TYPE, 'x-wallet': 'a' })), [], 'another header');
});

test('the recorder scans headers, URLs and the body of a Request object', async () => {
  const secrets = walletSecrets(seed, NETWORK);
  const text = (label: string) => secrets.find((s) => s.label === label)!;
  for (const label of ['master seed', 'shielded coin secret key', 'DUST seed (stands for the DUST secret key)']) {
    assert.ok(text(label).hex[0].length >= 64, label);
  }
  const night = text('NIGHT address').text[0];
  const rec = recordTraffic(secrets);
  try {
    await fetch(new Request(INDEXER, { method: 'POST', body: JSON.stringify({ query: '{ block { height } }', night }) })).catch(() => {});
    await fetch(`${PROOF_SERVER}/prove`, { method: 'POST', headers: { 'x-key': text('master seed').hex[0] } }).catch(() => {});
    await fetch(`${INDEXER}?k=${text('NIGHT signing key').hex[0]}`).catch(() => {});
  } finally {
    rec.stop();
  }
  const labels = rec.hits.map((x) => (x.kind === 'http' ? x.found.map((f) => f.label) : []));
  assert.deepEqual(labels, [['NIGHT address'], ['master seed'], ['NIGHT signing key']]);
  assert.match((rec.hits[0] as { body?: string }).body ?? '', /block \{ height \}/, 'the Request body is read as text');
  assert.notDeepEqual(trafficProblems(rec.hits, expected), []);
});

test('the check fails on another host and on a secret in a payload', () => {
  assert.notDeepEqual(check(post('https://example.com/', '{}')), []);
  assert.notDeepEqual(check(post(nodeHttp(NODE), NODE_HEAD_BODY, [{ label: 'master seed', scope: 'everywhere' }])), []);
  assert.notDeepEqual(check(post(`${PROOF_SERVER}/prove`, 'x', [{ label: 'NIGHT address', scope: 'everywhere' }])), []);
  assert.notDeepEqual(check(post(INDEXER, gql('{ block { height } }'), [{ label: 'viewing key', scope: 'indexer' }])), []);
  const secrets = walletSecrets(seed, NETWORK);
  const night = secrets.find((s) => s.label === 'NIGHT address')!;
  const message = JSON.stringify({ type: 'connection_init', payload: { address: night.text[0] } });
  const rec = recordTraffic(secrets);
  try {
    void new (globals.WebSocket as typeof WebSocket)(INDEXER_WS).send(message);
  } finally {
    rec.stop();
  }
  assert.ok(rec.hits.some((x) => x.kind === 'ws-send' && x.found.some((f) => f.label === 'NIGHT address')), 'found in a message');
  assert.notDeepEqual(trafficProblems(rec.hits, expected), []);
});
