// Tests against the real process: from its sources (node src/index.ts), as in development, and from the single file that
// the portable kit and the demo run (tools/dev/sidecar-bundle.mjs).
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
// @ts-expect-error plain JavaScript, without types
import { bundleSidecar } from '../../../tools/dev/sidecar-bundle.mjs';

const root = fileURLToPath(new URL('..', import.meta.url));
// Inside the repository: the bundle finds the packages it leaves outside in the node_modules above it.
mkdirSync(path.join(root, 'target'), { recursive: true });
const bundle = mkdtempSync(path.join(root, 'target', 'bundle-test-'));
let outside: string[] = [];
before(async () => {
  outside = await bundleSidecar(bundle, { launcher: true });
});
after(() => rmSync(bundle, { recursive: true, force: true }));
const FORMS = [['sources', root], ['bundle', bundle]] as const;

const init = JSON.parse(readFileSync(new URL('../../../packages/test-vectors/rpc/initialize.json', import.meta.url), 'utf8'));
// Closed ports: independent of the devnet.
init.endpoints.proofServer = 'http://127.0.0.1:9';
init.endpoints.indexer = 'http://127.0.0.1:9/graphql';
init.endpoints.indexerWs = 'ws://127.0.0.1:9/graphql/ws';
/** The address of the wallet of the seed 07…07. */
const SHIELDED_ADDRESS = 'mn_shield-addr_undeployed1x7qlgsc3pz0t2ha45ds6y4z5wng67s8vrz09p9jskfld443dzqrqgzhcxv4eandfepnl5acltw9jevuan9essw75fz3jyjq60hgvyvc3cr9uk';

test('bundle: the license of every library travels with it, with its full text', () => {
  const licenses = readFileSync(path.join(bundle, 'THIRD-PARTY-LICENSES.txt'), 'utf8');
  for (const name of outside) {
    const { name: own, version } = JSON.parse(readFileSync(path.join(root, '..', '..', 'node_modules', name, 'package.json'), 'utf8'));
    assert.ok(licenses.includes(`\n${own} ${version} (`), name);
  }
  assert.match(licenses, /^@midnightntwrk\/wallet-sdk \S+ \(Apache-2\.0\) /m, 'one inside the file');
  for (const text of ['Apache License\n', 'GNU GENERAL PUBLIC LICENSE\n']) assert.ok(licenses.includes(text), text);
});

for (const [form, cwd] of FORMS) {
  test(`${form}: initialize + ping and clean exit on EOF`, async () => {
    const child = spawn(process.execPath, ['src/index.ts'], { cwd, stdio: ['pipe', 'pipe', 'pipe'] });
    let out = '';
    let err = '';
    child.stdout.setEncoding('utf8').on('data', (c: string) => (out += c));
    child.stderr.setEncoding('utf8').on('data', (c: string) => (err += c));
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: init }) + '\n');
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'ping' }) + '\n');
    child.stdin.end();
    const code = await new Promise((resolve) => child.on('exit', resolve));
    assert.equal(code, 0);
    // The ping asked the indexer and the proof server once each; the summary is written once, at shutdown.
    assert.match(err, /\[sidecar\] requests in the last 0 min: indexer 1, node 0, prover 1 \(wallet not counted\)\n/);
    assert.equal(err.match(/requests in the last/g)?.length, 1);
    const lines = out.trim().split('\n').map((l) => JSON.parse(l));
    assert.equal(lines.length, 2, `stdout must only have responses: ${out}`);
    const ping = lines.find((l) => l.id === 2);
    assert.equal(ping.result.pong, true);
    assert.equal(ping.result.proofServer, false);
  });

  test(`${form}: contract.findBonos and contract.proveCall are served by the real process (with the SDK loaded)`, async () => {
    const child = spawn(process.execPath, ['src/index.ts'], { cwd, stdio: ['pipe', 'pipe', 'pipe'] });
    let out = '';
    child.stdout.setEncoding('utf8').on('data', (c: string) => (out += c));
    const send = (id: number, method: string, params: unknown) => child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    const contractAddress = 'ad'.repeat(32);
    send(1, 'initialize', init);
    send(2, 'contract.findBonos', { contractAddress, leaves: ['ee'.repeat(32)] });
    send(3, 'contract.proveCall', { contractAddress, circuit: 'createAlias', args: { encPk: 'e1'.repeat(32), authPk: 'a7'.repeat(32) },
      witnesses: { s: '51'.repeat(32), k: 0, plan: 'free', validUntil: 4294967295, j: 0 } });
    send(4, 'contract.proveCall', { contractAddress, circuit: 'buyBono', args: {} });
    child.stdin.end();
    assert.equal(await new Promise((resolve) => child.on('exit', resolve)), 0);
    const lines = out.trim().split('\n').map((l) => JSON.parse(l));
    const answer = (id: number) => lines.find((l) => l.id === id);
    assert.ok(answer(1).result.methods.includes('contract.proveCall'));
    // The indexer is a closed port: both methods reach it and give a public error, with no extra noise.
    assert.deepEqual(answer(2).error, { code: -32006, message: 'Indexer unavailable' });
    assert.deepEqual(answer(3).error, { code: -32006, message: 'Indexer unavailable' });
    assert.deepEqual(answer(4).error, { code: -32602, message: 'Invalid params' });
    assert.deepEqual(lines.filter((l) => l.id === undefined), [{ jsonrpc: '2.0', method: 'progress', params: { requestId: 3, stage: 'reading-state', percent: null } }]);
  });

  test(`${form}: contract.hashes and wallet.open answer as they must`, async () => {
    const hashes = JSON.parse(readFileSync(new URL('../../../packages/test-vectors/rpc/contract-hashes.json', import.meta.url), 'utf8'));
    const stateDir = mkdtempSync(path.join(tmpdir(), 'nightmail-process-'));
    const child = spawn(process.execPath, ['src/index.ts'], { cwd, stdio: ['pipe', 'pipe', 'ignore'] });
    try {
      const answers = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
      const call = async (id: number, method: string, params: unknown) => {
        child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
        return JSON.parse((await answers.next()).value as string);
      };
      await call(1, 'initialize', init);
      assert.deepEqual((await call(2, 'contract.hashes', hashes.params)).result, hashes.result);
      const opened = await call(3, 'wallet.open', { seed: '07'.repeat(32), stateKey: '08'.repeat(32), stateDir });
      assert.equal(opened.result?.shieldedAddress, SHIELDED_ADDRESS, JSON.stringify(opened));
    } finally {
      child.kill('SIGKILL'); // a clean close waits for the indexer's connection, and nothing listens there
      await new Promise((resolve) => (child.exitCode ?? child.signalCode) === null ? child.on('exit', resolve) : resolve(null));
      rmSync(stateDir, { recursive: true, force: true });
    }
  });
}

test('the bundle carries no copy of a package it leaves outside', () => {
  const inside = new Set([...readFileSync(path.join(bundle, 'index.mjs'), 'utf8')
    .matchAll(/^\/\/ (?:.*\/)?node_modules\/((?:@[^/]+\/)?[^/]+)\//gm)].map((m) => m[1]!));
  assert.ok(inside.has('effect') && inside.has('undici'), 'the bundle names the packages it carries');
  assert.ok(outside.includes('@midnightntwrk/ledger-v9'));
  assert.deepEqual(outside.filter((name) => inside.has(name)), []);
});

test('hardened stdout: console.log from a dependency goes to stderr', () => {
  const script = `
    const { protocolOut } = await import('./src/stdio.ts');
    console.log('noise from a dependency');
    process.stdout.write('más ruido\\n');
    protocolOut.write('PROTOCOLO\\n');
  `;
  const r = spawnSync(process.execPath, ['--input-type=module', '-e', script], { cwd: root, encoding: 'utf8' });
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, 'PROTOCOLO\n');
  assert.match(r.stderr, /noise from a dependency/);
  assert.match(r.stderr, /más ruido/);
});
