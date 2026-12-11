// Simulated load: real servers on 127.0.0.1 flooded by a client that never solves, next to one that does. The
// gate must turn on by itself, the flood must stop costing quota once it is on, an honest client that solves must keep
// getting in while there is room, and refusals of paid requests (not of the flood) must raise the level.
import { test, type TestContext } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import { createIssuerServer } from '../src/issuer/issuer-api.ts';
import { Issuer } from '../src/issuer/issuer.ts';
import { createReceiptSigner } from '../src/issuer/receipt.ts';
import { IssuerStore } from '../src/issuer/store.ts';
import { POW_RAISE_EVERY_MS } from '../src/pow.ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';
import { cheapPow, powHeader } from './pow-helpers.ts';
import { capturingLogger } from './smtp-helpers.ts';

const CAPTCHA = 'captcha';
const HOUR = 3_600_000;

type Answer = { status: number; body: any };

function post(port: number, path: string, body: object, headers: Record<string, string> = {}): Promise<Answer> {
  const payload = JSON.stringify(body);
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port, method: 'POST', path, agent: false, headers: { 'Content-Type': 'application/json', ...headers } }, (res) => {
      const chunks: Buffer[] = [];
      res.on('data', (c: Buffer) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode!, body: JSON.parse(Buffer.concat(chunks).toString('utf8')) }));
    });
    req.on('error', reject);
    req.end(payload);
  });
}

async function issuerUnderLoad(t: TestContext, freePerHour: number) {
  const logs: string[] = [];
  const log = capturingLogger(logs);
  const signer = createReceiptSigner(Buffer.alloc(32, 9), 'c0'.repeat(32));
  const issuer = new Issuer({
    store: new IssuerStore(openDatabase(MEMORY)), payer: { issue: async () => ({ status: 'issued' }) }, signer, log,
    sleep: async () => {},
  });
  const clock = { ms: 1_800_000_000_000 };
  const server = createIssuerServer({
    issuer, signer, log, now: () => clock.ms,
    checks: { captcha: (token) => token === CAPTCHA, card: () => false },
    limits: { free: { limit: freePerHour, windowMs: HOUR }, global: { limit: 1000, windowMs: HOUR } },
    pow: cheapPow('issuer', { minLevel: 0, maxLevel: 4 }, log),
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(async () => {
    await new Promise<void>((resolve) => { server.close(() => resolve()); server.closeAllConnections(); });
    await issuer.close();
  });
  const port = (server.address() as AddressInfo).port;
  let n = 0;
  const id = () => (++n).toString(16).padStart(64, '0');
  /** The flood: a fresh id each time, never solves. */
  const flood = () => post(port, '/v1/bono/free', { id: id(), captchaToken: CAPTCHA });
  /** An honest app: sends, and on 428 solves and repeats (as the app does, at most twice). */
  const honest = async () => {
    const body = { id: id(), captchaToken: CAPTCHA };
    let answer = await post(port, '/v1/bono/free', body);
    for (let i = 0; i < 2 && answer.status === 428; i++) answer = await post(port, '/v1/bono/free', body, { 'NightMail-PoW': powHeader(answer.body.pow) });
    return answer;
  };
  return { port, logs, clock, flood, honest };
}

test('load: a flood without work turns the gate on and then stops spending the free quota; honest apps still get in', async (t) => {
  const s = await issuerUnderLoad(t, 10);
  const flooded = await Promise.all(Array.from({ length: 30 }, () => s.flood()));
  const admitted = flooded.filter((a) => a.status === 200).length;
  assert.equal(admitted, 5, 'only until half the cap: from there on every flood request gets 428');
  assert.equal(flooded.filter((a) => a.status === 428).length, 25);
  assert.ok(s.logs.includes('warn limits: proof of work raised, bono-free (level 1, effort 1)'));

  // The other half of the hour is left for apps that do the work.
  const honest = [];
  for (let i = 0; i < 5; i++) honest.push(await s.honest());
  assert.deepEqual(honest.map((a) => a.status), [200, 200, 200, 200, 200]);
  assert.equal((await s.honest()).status, 429, 'the cap is full: a paid request refused');
  assert.equal((await s.flood()).status, 428, 'the flood still does no harm');
});

test('load: only refusals of paid requests raise the level, at most every 5 min, up to the maximum', async (t) => {
  const s = await issuerUnderLoad(t, 2);
  assert.equal((await s.flood()).status, 200);
  for (let i = 0; i < 20; i++) assert.equal((await s.flood()).status, 428); // the flood alone never raises it
  assert.equal((await s.honest()).status, 200);
  assert.equal((await s.honest()).status, 429, 'full, refused after paying, too early to raise');
  for (let level = 2; level <= 4; level++) {
    s.clock.ms += POW_RAISE_EVERY_MS;
    assert.equal((await s.honest()).status, 429);
    const challenge = (await s.flood()).body.pow;
    assert.equal(challenge.effort, level, `level ${level}`);
  }
  s.clock.ms += POW_RAISE_EVERY_MS;
  await s.honest();
  assert.equal((await s.flood()).body.pow.effort, 4, 'never above the maximum');
  assert.equal(s.logs.filter((l) => l.startsWith('warn limits: proof of work raised, bono-free')).length, 4);
});
