import { test } from 'node:test';
import assert from 'node:assert/strict';
import { loadRelayerConfig, startRelayer, type RelayerConfig } from '../src/relayer/start.ts';
import { capturingLogger } from './smtp-helpers.ts';
import { POW_OFF } from '../src/pow.ts';

const REGISTRY = 'ab'.repeat(32);
const goodTx = () => ({
  tx: {
    intents: new Map([[1, { actions: [{ address: REGISTRY, entryPoint: 'createAlias', fallibleTranscript: undefined }], ttl: new Date(Date.now() + 30 * 60_000) }]]),
    identifiers: () => ['id-1'],
  },
  stage: 'Unbound' as const,
});
const LIMITS = { globalPerHour: 300, attemptsPerHour: 600, rejectedPerHour: 100, mintsPerHour: 20 };
const CONFIG: RelayerConfig = { port: 0, ...LIMITS, maxInFlight: 8 };

test('loadRelayerConfig: defaults (300 accepted, 600 attempts, 100 rejections and 20 mints per hour from everyone, 8 in flight)', () => {
  assert.deepEqual(loadRelayerConfig({}), { ...CONFIG, port: 8789 });
});

test('loadRelayerConfig: everything can be changed through the environment', () => {
  const env = {
    NIGHTMAIL_RELAYER_PORT: '9001', NIGHTMAIL_RELAYER_GLOBAL_PER_HOUR: '50', NIGHTMAIL_RELAYER_ATTEMPTS_PER_HOUR: '7',
    NIGHTMAIL_RELAYER_REJECTED_PER_HOUR: '9', NIGHTMAIL_RELAYER_MAX_IN_FLIGHT: '2', NIGHTMAIL_RELAYER_MINTS_PER_HOUR: '4',
  };
  assert.deepEqual(loadRelayerConfig(env), {
    port: 9001, globalPerHour: 50, attemptsPerHour: 7, rejectedPerHour: 9, mintsPerHour: 4, maxInFlight: 2,
  });
});

test('loadRelayerConfig: the per-IP settings and the trusted proxy flag are no longer read', () => {
  const old = {
    NIGHTMAIL_RELAYER_TRUSTED_PROXY: 'x', NIGHTMAIL_RELAYER_PER_IP_PER_HOUR: '1', NIGHTMAIL_RELAYER_ATTEMPTS_PER_IP_PER_HOUR: '1',
    NIGHTMAIL_RELAYER_FAULTS_PER_IP_PER_HOUR: '1', NIGHTMAIL_RELAYER_MINTS_PER_IP_PER_HOUR: '1',
  };
  assert.deepEqual(loadRelayerConfig(old), { ...CONFIG, port: 8789 });
});

test('loadRelayerConfig: invalid values throw with the variable name', () => {
  for (const name of ['PORT', 'GLOBAL_PER_HOUR', 'ATTEMPTS_PER_HOUR', 'REJECTED_PER_HOUR', 'MINTS_PER_HOUR', 'MAX_IN_FLIGHT']) {
    for (const value of ['0', '-1', '1.5', 'x', '']) assert.throws(() => loadRelayerConfig({ [`NIGHTMAIL_RELAYER_${name}`]: value }), new RegExp(name), `${name}=${value}`);
  }
  assert.throws(() => loadRelayerConfig({ NIGHTMAIL_RELAYER_PORT: '65536' }), /PORT/);
});

async function post(port: number, path: string, body: object) {
  const res = await fetch(`http://127.0.0.1:${port}${path}`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  return { status: res.status, body: (await res.json()) as any };
}

test('startRelayer: serves the API, forwards to the payer and closes', async () => {
  const logs: string[] = [];
  const sent: string[] = [];
  const payer = { relay: async (hex: string) => { sent.push(hex); return { status: 200, body: { status: 'SucceedEntirely', txHash: 'f1' } }; } };
  const relayer = await startRelayer({
    dataDir: '/nonexistent', payer, registry: REGISTRY, log: capturingLogger(logs), config: CONFIG,
    parse: goodTx,
  });
  const submitted = await post(relayer.port, '/v1/relay', { tx: 'aa01' });
  assert.equal(submitted.status, 202);
  for (let i = 0; i < 50 && sent.length === 0; i++) await new Promise((r) => setTimeout(r, 10));
  await new Promise((r) => setTimeout(r, 20));
  const status = await post(relayer.port, '/v1/relay/status', { ticket: submitted.body.ticket });
  assert.deepEqual(status.body, { state: 'done', outcome: 'included', txHash: 'f1' });
  assert.ok(logs.some((l) => /relayer: listening on port \d+/.test(l)));
  assert.ok(!logs.some((l) => /PROXY|per-IP/.test(l)), 'no warning about proxies or client addresses');
  await relayer.close();
  await assert.rejects(post(relayer.port, '/v1/relay', { tx: 'aa01' }));
});

test('startRelayer: the configured limits reach the service (attempts per hour)', async () => {
  const relayer = await startRelayer({
    dataDir: '/nonexistent', payer: { relay: () => new Promise(() => {}) }, registry: REGISTRY, log: capturingLogger([]),
    config: { ...CONFIG, attemptsPerHour: 1 }, parse: () => { throw new Error('not a tx'); }, powLevels: POW_OFF,
  });
  try {
    assert.equal((await post(relayer.port, '/v1/relay', { tx: 'aa01' })).status, 422);
    assert.equal((await post(relayer.port, '/v1/relay', { tx: 'aa02' })).status, 429);
  } finally {
    await relayer.close();
  }
});

test('startRelayer: the operator\'s proof-of-work levels reach the service', async () => {
  const relayer = await startRelayer({
    dataDir: '/nonexistent', payer: { relay: () => new Promise(() => {}) }, registry: REGISTRY, log: capturingLogger([]),
    config: CONFIG, parse: () => { throw new Error('not a tx'); }, powLevels: { minLevel: 1, maxLevel: 4 },
  });
  try {
    const answer = await post(relayer.port, '/v1/relay', { tx: 'aa01' });
    assert.equal(answer.status, 428);
    assert.equal(answer.body.pow.effort, 64, 'the real table: level 1 is effort 64');
  } finally {
    await relayer.close();
  }
});

test('startRelayer: with a transaction malformed for the production parse → 422 invalid-tx', async () => {
  const relayer = await startRelayer({
    dataDir: '/nonexistent', payer: { relay: async () => ({ status: 200, body: {} }) }, registry: REGISTRY,
    log: capturingLogger([]), config: CONFIG,
  });
  const answer = await post(relayer.port, '/v1/relay', { tx: 'aa01' });
  assert.deepEqual([answer.status, answer.body], [422, { error: 'invalid-tx' }]);
  await relayer.close();
});

