// The send stamp verifier process (src/stamp/verifier.ts): a fake verifier with the same protocol for the wrapper,
// and the real Rust binary on the committed test stamps when it is built (apps/server/stamp-verifier/build.sh).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { DEFAULT_MAIL_DOMAIN, DEFAULT_STAMP_VERIFIER, STAMP_DEPLOY_FILE } from '../src/config.ts';
import { serverIdOf } from '../src/stamp/stamps.ts';
import { STAMP_ADDRESS, STAMP_STATE_SHA256 } from '../src/stamp/deployment.ts';
import { ProcessStampVerifier, type ProcessVerifierOptions, VerifierBusy, VerifierUnavailable } from '../src/stamp/verifier.ts';
import { capturingLogger } from './smtp-helpers.ts';

const FAKE = fileURLToPath(new URL('./stamp/fake-verifier.ts', import.meta.url));
const FIXTURES = fileURLToPath(new URL('../stamp-verifier/tests/fixtures/', import.meta.url));
const delay = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

function fake(mode: string, logs: string[] = [], options: Partial<ProcessVerifierOptions> = {}): ProcessStampVerifier {
  return new ProcessStampVerifier({
    binary: process.execPath, args: [FAKE, mode], log: capturingLogger(logs), requestTimeoutMs: 1000, startTimeoutMs: 5000,
    restartDelayMs: 50, maxRestartDelayMs: 200, ...options,
  });
}

async function until(condition: () => boolean, ms = 5000): Promise<void> {
  const deadline = Date.now() + ms;
  while (!condition()) {
    if (Date.now() > deadline) throw new Error('timed out');
    await delay(20);
  }
}

test('verifier: started, answers inspect and verify in order, and stops with close (no restart)', async () => {
  const logs: string[] = [];
  const verifier = fake('normal', logs);
  assert.equal(verifier.available(), false);
  await assert.rejects(verifier.verify('AAAA'), VerifierUnavailable, 'nothing is sent before it runs');
  await verifier.start();
  assert.equal(verifier.available(), true);
  const [a, b, c] = await Promise.all([verifier.inspect('AAAA'), verifier.verify('AAAA'), verifier.verify('bad')]);
  assert.deepEqual(a, { ok: true, ctx: 'c'.repeat(64), root: 'a'.repeat(64), day: 20798, nul: 'd'.repeat(64), period: 2, eph: 'e'.repeat(64), server: '5'.repeat(64) });
  assert.deepEqual(b, a);
  assert.deepEqual(c, { ok: false, reason: 'proof' });
  await verifier.close();
  assert.equal(verifier.available(), false);
  await assert.rejects(verifier.verify('AAAA'), VerifierUnavailable);
  await delay(300);
  assert.equal(verifier.available(), false, 'not started again after close');
  assert.ok(logs.some((l) => l.startsWith('info stamp verifier: ready, checked itself')));
});

test('verifier: a request without an answer in time kills it, fails what was pending and starts it again', async (t) => {
  const logs: string[] = [];
  const verifier = fake('slow-verify', logs, { requestTimeoutMs: 200 });
  t.after(() => verifier.close());
  await verifier.start();
  const started = Date.now();
  await assert.rejects(verifier.verify('AAAA'), VerifierUnavailable);
  assert.ok(Date.now() - started < 2000);
  assert.ok(logs.includes('warn stamp verifier: a request timed out, restarting it'));
  await until(() => verifier.available());
  assert.equal((await verifier.inspect('AAAA')).ok, true, 'the new process answers');
});

test('verifier: a process that dies is started again; the pause grows while it fails before being ready', async (t) => {
  const logs: string[] = [];
  const verifier = fake('die', logs);
  t.after(() => verifier.close());
  await verifier.start();
  await assert.rejects(verifier.inspect('AAAA'), VerifierUnavailable);
  assert.equal(verifier.available(), false);
  await until(() => verifier.available());
  await assert.rejects(verifier.inspect('AAAA'), VerifierUnavailable);
  await until(() => verifier.available());
  const pauses = () => logs.filter((l) => l.includes('starting it again in')).map((l) => Number(/in ([0-9.]+) s/.exec(l)![1]));
  assert.deepEqual(pauses().slice(0, 2), [0.05, 0.05], 'back to the first pause once it was ready');

  logs.length = 0;
  const never = fake('never-ready', logs, { startTimeoutMs: 100 });
  t.after(() => never.close());
  await assert.rejects(never.start());
  await until(() => pauses().length >= 3);
  assert.deepEqual(pauses().slice(0, 3), [0.05, 0.1, 0.2]);
});

test('verifier: an answer that is not one restarts it', async (t) => {
  const logs: string[] = [];
  const verifier = fake('garbage', logs);
  t.after(() => verifier.close());
  await verifier.start();
  await assert.rejects(verifier.inspect('AAAA'), VerifierUnavailable);
  assert.ok(logs.includes('warn stamp verifier: unexpected answer, restarting it'));
});

test('verifier: past maxPending requests waiting, busy at once', async (t) => {
  const verifier = fake('slow-verify', [], { maxPending: 2, requestTimeoutMs: 500 });
  t.after(() => verifier.close());
  await verifier.start();
  const waiting = [verifier.verify('AAAA'), verifier.verify('AAAA')];
  await assert.rejects(verifier.verify('AAAA'), VerifierBusy);
  for (const w of waiting) await assert.rejects(w, VerifierUnavailable);
});

test('verifier: not ready in time, or a binary that does not exist: start rejects, and it keeps trying', async () => {
  const slow = fake('never-ready', [], { startTimeoutMs: 200 });
  await assert.rejects(slow.start(), /not ready in time/);
  assert.equal(slow.available(), false);
  await slow.close();
  const logs: string[] = [];
  const missing = new ProcessStampVerifier({ binary: '/nonexistent/stamp-verifier', args: [], log: capturingLogger(logs), restartDelayMs: 50 });
  await assert.rejects(missing.start(), VerifierUnavailable);
  assert.ok(logs.some((l) => l.startsWith('warn stamp verifier: cannot run /nonexistent/stamp-verifier (ENOENT)')));
  await missing.close();
});

test('verifier: one built for another SendStamp deployment, or from before it said which, is never used', async () => {
  for (const mode of ['other', 'old']) {
    const logs: string[] = [];
    const verifier = fake(mode, logs, { startTimeoutMs: 300 });
    await assert.rejects(verifier.start(), VerifierUnavailable, mode);
    assert.equal(verifier.available(), false, mode);
    await assert.rejects(verifier.verify('AAAA'), VerifierUnavailable, mode);
    if (mode === 'other') assert.ok(logs.some((l) => l.startsWith('warn STAMP VERIFIER NOT USED')), 'the operator is told loudly');
    await verifier.close();
  }
});

test('verifier: the pinned deployment is the one of deploy.json, in the server and in the Rust verifier', () => {
  const file = JSON.parse(readFileSync(STAMP_DEPLOY_FILE, 'utf8')) as { address: string; ledgerState: string };
  assert.equal(file.address, STAMP_ADDRESS);
  assert.equal(createHash('sha256').update(Buffer.from(file.ledgerState, 'hex')).digest('hex'), STAMP_STATE_SHA256);
  const rust = readFileSync(fileURLToPath(new URL('../stamp-verifier/src/lib.rs', import.meta.url)), 'utf8');
  assert.ok(rust.includes(`PINNED_ADDRESS: &str = "${STAMP_ADDRESS}"`));
  assert.ok(rust.includes(`PINNED_STATE_SHA256: &str = "${STAMP_STATE_SHA256}"`));
  // The stamp the verifier checks itself with is the committed test stamp.
  assert.deepEqual(readFileSync(fileURLToPath(new URL('../stamp-verifier/src/selftest.bin', import.meta.url))), readFileSync(`${FIXTURES}valid-0.bin`));
});

const b64url = (bytes: Uint8Array) => Buffer.from(bytes).toString('base64url');

test('verifier: the real Rust verifier on the committed test stamps', { skip: !existsSync(DEFAULT_STAMP_VERIFIER) && 'stamp-verifier not built (apps/server/stamp-verifier/build.sh)' }, async () => {
  const verifier = new ProcessStampVerifier({ binary: DEFAULT_STAMP_VERIFIER, args: [STAMP_DEPLOY_FILE], log: capturingLogger([]) });
  await verifier.start();
  try {
    const fixtures = JSON.parse(readFileSync(`${FIXTURES}fixtures.json`, 'utf8'));
    const valid = readFileSync(`${FIXTURES}valid-0.bin`);
    assert.deepEqual(await verifier.verify(b64url(valid)), { ok: true, ...fixtures.stamps['valid-0.bin'] });
    const forged = Buffer.from(valid);
    forged[2000]! ^= 1;
    assert.deepEqual(await verifier.verify(b64url(forged)), { ok: false, reason: 'proof' });
    assert.equal((await verifier.inspect(b64url(forged))).ok, true, 'inspect does not look at the proof');
    assert.deepEqual(await verifier.verify(b64url(readFileSync(`${FIXTURES}wrong-ttl.bin`))), { ok: false, reason: 'ttl' });
    assert.deepEqual(await verifier.verify(b64url(readFileSync(`${FIXTURES}other-address.bin`))), { ok: false, reason: 'shape' });
    assert.deepEqual(await verifier.verify('!!!!'), { ok: false, reason: 'encoding' });
    // The server the test stamps are for is the default mail domain's.
    assert.equal(fixtures.stamps['valid-0.bin'].server, serverIdOf(DEFAULT_MAIL_DOMAIN));
  } finally {
    await verifier.close();
  }
});
