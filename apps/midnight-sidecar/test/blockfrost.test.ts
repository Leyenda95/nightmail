// Preprod through Blockfrost: the project key arrives in `initialize` (`blockfrostKey`), the sidecar builds the
// authenticated URLs, and nothing that leaves the process (stdout replies, stderr logs, including what dependencies
// print) may carry the key. The key below is fake.
import { test, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { Readable } from 'node:stream';
import { fileURLToPath } from 'node:url';
import { createHandlers, type SidecarState } from '../src/handlers.ts';
import { setFetchForTests } from '../src/net.ts';
import { AppError, codes } from '../src/codes.ts';
import { redact, registerSecret } from '@nightmail/midnight/redact';
import { serve } from '../src/rpc.ts';
import { configuration } from '../src/wallet.ts';

const root = fileURLToPath(new URL('..', import.meta.url));
const KEY = 'preprodFAKEfakeFAKEfake0123456789abcd';
const local = () => JSON.parse(readFileSync(new URL('../../../packages/test-vectors/rpc/initialize.json', import.meta.url), 'utf8'));
// What the core sends for preprod (network table, base URLs only) plus the key.
const preprod = (extra: Record<string, unknown> = { blockfrostKey: KEY }) => ({
  ...local(),
  network: 'preprod',
  endpoints: {
    proofServer: 'http://127.0.0.1:6300',
    indexer: 'https://midnight-preprod.blockfrost.io/api/v0',
    indexerWs: 'wss://midnight-preprod.blockfrost.io/api/v0/ws',
    node: 'wss://rpc.midnight-preprod.blockfrost.io',
  },
  ...extra,
});
const ctx = () => ({ signal: new AbortController().signal, requestId: 1, notify: () => {} });

async function code(p: Promise<unknown>): Promise<number> {
  try {
    await p;
  } catch (e) {
    assert.ok(e instanceof AppError, `AppError expected: ${e}`);
    return e.code;
  }
  assert.fail('an error was expected');
}

afterEach(() => setFetchForTests((...args) => fetch(...args)));

test('preprod: the sidecar adds the key to the indexer and node URLs, never to the proof server', async () => {
  const state: SidecarState = { initialized: null };
  await createHandlers(state).initialize(preprod(), ctx());
  const ep = state.initialized!.endpoints;
  assert.equal(ep.indexer, `https://midnight-preprod.blockfrost.io/api/v0?project_id=${KEY}`);
  assert.equal(ep.indexerWs, `wss://midnight-preprod.blockfrost.io/api/v0/ws?project_id=${KEY}`);
  assert.equal(new URL(ep.node).searchParams.get('project_id'), KEY);
  assert.equal(new URL(ep.node).host, 'rpc.midnight-preprod.blockfrost.io');
  assert.equal(ep.proofServer, 'http://127.0.0.1:6300', 'the local proof server gets no key');
  assert.ok(!('blockfrostKey' in state.initialized!), 'the key is not kept next to the params');
});

test('the wallet SDK receives the authenticated URLs', async () => {
  const state: SidecarState = { initialized: null };
  await createHandlers(state).initialize(preprod(), ctx());
  const config = configuration(state.initialized!);
  assert.ok(config.indexerClientConnection.indexerHttpUrl.endsWith(`?project_id=${KEY}`));
  assert.ok(config.indexerClientConnection.indexerWsUrl.endsWith(`?project_id=${KEY}`));
  assert.ok(!('relayURL' in config) && !('provingServerUrl' in config), 'the shielded wallet talks to the indexer only');
});

test('the local network stays exactly as today: no key, same endpoints', async () => {
  const state: SidecarState = { initialized: null };
  await createHandlers(state).initialize(local(), ctx());
  assert.deepEqual(state.initialized!.endpoints, local().endpoints);
});

test('preprod without a key still initializes (the app shows it offline), URLs untouched', async () => {
  const state: SidecarState = { initialized: null };
  const { blockfrostKey: _, ...withoutKey } = preprod();
  await createHandlers(state).initialize(withoutKey, ctx());
  assert.deepEqual(state.initialized!.endpoints, preprod().endpoints);
});

test('the key only goes to Blockfrost, over TLS', async () => {
  const withEndpoint = (name: string, url: string) => ({ ...preprod(), endpoints: { ...preprod().endpoints, [name]: url } });
  const rejected = [
    { ...local(), blockfrostKey: KEY }, // local endpoints
    withEndpoint('indexer', 'http://midnight-preprod.blockfrost.io/api/v0'),
    withEndpoint('indexerWs', 'ws://midnight-preprod.blockfrost.io/api/v0/ws'),
    withEndpoint('node', 'http://rpc.midnight-preprod.blockfrost.io'),
    withEndpoint('indexer', 'https://midnight-preprod.blockfrost.io.evil.com/api/v0'),
    withEndpoint('indexer', 'https://evilblockfrost.io/api/v0'),
    withEndpoint('node', 'wss://blockfrost.io@evil.com'),
  ];
  for (const params of rejected) {
    assert.equal(await code(createHandlers({ initialized: null }).initialize(params, ctx())), codes.INVALID_CONFIG, JSON.stringify(params.endpoints));
  }
});

test('the key travels only in its own field: base URLs with a query, credentials or fragment are rejected', async () => {
  const withEndpoint = (name: string, url: string) => ({ ...preprod(), endpoints: { ...preprod().endpoints, [name]: url } });
  for (const params of [
    withEndpoint('indexer', `https://midnight-preprod.blockfrost.io/api/v0?project_id=${KEY}`),
    withEndpoint('indexerWs', 'wss://midnight-preprod.blockfrost.io/api/v0/ws#x'),
    withEndpoint('node', `wss://${KEY}@rpc.midnight-preprod.blockfrost.io`),
    { ...local(), endpoints: { ...local().endpoints, indexer: 'http://127.0.0.1:8088/api/v4/graphql?x=1' } },
  ]) {
    assert.equal(await code(createHandlers({ initialized: null }).initialize(params, ctx())), codes.INVALID_CONFIG, JSON.stringify(params.endpoints));
  }
});

test('a malformed key is rejected without echoing it', async () => {
  for (const blockfrostKey of ['', 'short', 'preprod key with spaces 0123456789', `${KEY}&x=1`, 'é'.repeat(20), 42, null]) {
    const h = createHandlers({ initialized: null });
    try {
      await h.initialize(preprod({ blockfrostKey }), ctx());
      assert.fail(`accepted ${JSON.stringify(blockfrostKey)}`);
    } catch (e) {
      assert.ok(e instanceof AppError);
      assert.equal(e.code, codes.INVALID_PARAMS);
      assert.equal(e.message, 'Invalid params');
    }
  }
});

test('the proof server stays local on preprod too', async () => {
  const params = { ...preprod(), endpoints: { ...preprod().endpoints, proofServer: 'https://prover.blockfrost.io' } };
  assert.equal(await code(createHandlers({ initialized: null }).initialize(params, ctx())), codes.INVALID_CONFIG);
});

test('requests to the indexer and the node carry the key; those to the proof server do not', async () => {
  const urls: string[] = [];
  setFetchForTests(async (url) => {
    urls.push(String(url));
    throw new TypeError('fetch failed');
  });
  const h = createHandlers({ initialized: null });
  await h.initialize(preprod(), ctx());
  await h.ping(null, ctx());
  await assert.rejects(h['chain.head'](null, ctx()));
  const blockfrost = urls.filter((u) => new URL(u).hostname.endsWith('.blockfrost.io'));
  assert.equal(blockfrost.length, 2, urls.join(' '));
  for (const u of blockfrost) assert.equal(new URL(u).searchParams.get('project_id'), KEY, u);
  for (const u of urls.filter((u) => u.startsWith('http://127.0.0.1'))) assert.ok(!u.includes(KEY), u);
});

test('redact: the key and any project_id value disappear, other text stays', () => {
  registerSecret(KEY);
  const samples = [
    `TypeError: fetch failed (https://midnight-preprod.blockfrost.io/api/v0?project_id=${KEY})`,
    `Error: connect ECONNREFUSED wss://rpc.midnight-preprod.blockfrost.io/?project_id=${KEY}&x=1`,
    `{"url":"https://x.blockfrost.io/api/v0?project_id=${KEY}"}`,
    `request headers: { project_id: '${KEY}' }`,
    `encoded: https%3A%2F%2Fx.blockfrost.io%3Fproject_id%3D${KEY}`,
    `PROJECT_ID=${KEY}`,
    `bare ${KEY} in a message`,
  ];
  for (const s of samples) {
    const out = redact(s);
    assert.ok(!out.includes(KEY), out);
    assert.ok(!out.includes(KEY.slice(0, 20)), out);
  }
  assert.equal(redact('https://x.blockfrost.io/api/v0?project_id=other0000000000000&y=2'), 'https://x.blockfrost.io/api/v0?project_id=***&y=2');
  assert.equal(redact('nothing secret here'), 'nothing secret here');
  for (const shown of [KEY.toUpperCase(), KEY.toLowerCase()]) assert.equal(redact(`x ${shown} y`), 'x *** y', 'any case');
  assert.equal(redact(redact(samples[0])), redact(samples[0]), 'idempotent');
});

test('rpc: replies never carry the key (results, error data, notifications)', async () => {
  registerSecret(KEY);
  const lines: string[] = [];
  const done = new Promise<void>((resolve) => {
    serve({
      result: async () => ({ url: `https://x.blockfrost.io/api/v0?project_id=${KEY}` }),
      fail: async () => { throw new AppError(codes.UPSTREAM_UNAVAILABLE, 'Indexer unavailable', { detail: KEY }); },
      note: async (_p, c) => { c.notify('progress', { stage: KEY }); return null; },
    }, {
      input: Readable.from(['result', 'fail', 'note'].map((method, i) => JSON.stringify({ jsonrpc: '2.0', id: i, method }) + '\n')),
      output: { write: (chunk: string) => (lines.push(chunk), true) },
      onClose: resolve,
      closeGraceMs: 1000,
    });
  });
  await done;
  assert.equal(lines.length, 4);
  for (const line of lines) assert.ok(!line.includes(KEY), line);
  for (const line of lines) JSON.parse(line); // still valid JSON
});

// A real process: stdio.ts redacts every write to stderr, whoever writes it (console, a dependency writing directly,
// stdout diverted by the guard, Buffers). The library-style errors carry the full URL, also in `cause`.
test('process: nothing written to stderr or stdout carries the key, whatever prints it', () => {
  const script = `
    const { protocolOut } = await import('./src/stdio.ts');
    const { registerSecret } = await import('@nightmail/midnight/redact');
    const { serve } = await import('./src/rpc.ts');
    const { PassThrough } = await import('node:stream');
    const key = ${JSON.stringify(KEY)};
    registerSecret(key);
    const url = 'https://midnight-preprod.blockfrost.io/api/v0?project_id=' + key;
    const libError = () => new TypeError('fetch failed', { cause: new Error('getaddrinfo ENOTFOUND ' + url) });
    console.error('[sdk] request failed:', libError());
    console.warn({ indexerHttpUrl: url, relayURL: new URL('wss://rpc.midnight-preprod.blockfrost.io/?project_id=' + key) });
    console.log('diverted to stderr ' + url);
    process.stderr.write(Buffer.from('raw buffer ' + url + '\\n'));
    process.stderr.write('callback form ' + url + '\\n', () => {});
    // Input stays open (EOF would cancel the request): the process exits once the reply is written.
    const input = new PassThrough();
    serve({ boom: async () => { throw libError(); } }, {
      input,
      output: { write: (chunk) => protocolOut.write(chunk, () => process.exit(0)) },
      isDebug: () => true,
    });
    input.write(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'boom' }) + '\\n');
  `;
  const r = spawnSync(process.execPath, ['--input-type=module', '-e', script], { cwd: root, encoding: 'utf8' });
  assert.equal(r.status, 0, r.stderr.replaceAll(KEY, '<KEY LEAKED>'));
  assert.ok(!r.stdout.includes(KEY) && !r.stderr.includes(KEY), 'the key leaked');
  assert.match(r.stderr, /project_id=\*\*\*/, 'the lines are still logged, redacted');
  assert.match(r.stderr, /boom failed/);
  assert.match(r.stderr, /raw buffer/);
  assert.deepEqual(JSON.parse(r.stdout.trim()).error, { code: codes.APP_INTERNAL, message: 'Internal error' });
});

// The whole sidecar (src/index.ts) on preprod with debug on and a key, every request failing with an error that
// carries the URL: neither its replies nor its logs carry the key.
test('process: the real sidecar on preprod never prints the key', async () => {
  const script = `
    const { setFetchForTests } = await import('./src/net.ts');
    setFetchForTests(async (url) => { throw new TypeError('fetch failed', { cause: new Error('connect ECONNREFUSED ' + url) }); });
    await import('./src/index.ts');
  `;
  const child = spawn(process.execPath, ['--input-type=module', '-e', script], { cwd: root, stdio: ['pipe', 'pipe', 'pipe'] });
  let out = '';
  let err = '';
  child.stdout.setEncoding('utf8').on('data', (c: string) => (out += c));
  child.stderr.setEncoding('utf8').on('data', (c: string) => (err += c));
  const send = (id: number, method: string, params: unknown) => child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
  send(1, 'initialize', { ...preprod(), debug: true });
  send(2, 'ping', null);
  send(3, 'chain.head', null);
  send(4, 'contract.findBonos', { contractAddress: 'ad'.repeat(32), leaves: ['ee'.repeat(32)] });
  send(5, 'contract.snapshot', { contractAddress: 'ad'.repeat(32) });
  child.stdin.end();
  assert.equal(await new Promise((resolve) => child.on('exit', resolve)), 0, err.replaceAll(KEY, '<KEY LEAKED>'));
  assert.ok(!out.includes(KEY) && !err.includes(KEY), 'the key leaked');
  const lines = out.trim().split('\n').map((l) => JSON.parse(l));
  assert.ok(lines.find((l) => l.id === 1).result, 'initialized');
  assert.equal(lines.find((l) => l.id === 2).result.indexer, false);
});
