// Test NIGHT faucet of the issuer (local devnet): once per address, global hourly cap, background send through the
// payer, a failed send can be asked again.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { FAUCET_NIGHT_UNITS, NightFaucet, type NightPayer } from '../src/issuer/night-faucet.ts';
import { capturingLogger } from './smtp-helpers.ts';

const HOUR = 3_600_000;
const address = (c: string) => `mn_addr_undeployed1${c.repeat(58)}`;
const A = address('q');
const B = address('p');

type Reply = { status: number; body: unknown };
const SENT: Reply = { status: 200, body: { status: 'sent', txHash: 'ab'.repeat(32) } };
const READY: Reply = { status: 200, body: { ready: true } };

function faucet(o: { limit?: number; health?: () => Promise<Reply>; sends?: (() => Promise<Reply>)[] } = {}) {
  const logs: string[] = [];
  const calls: [string, bigint][] = [];
  const sends = [...(o.sends ?? [])];
  let clock = 1_000_000;
  const payer: NightPayer = {
    health: o.health ?? (async () => READY),
    sendNight: async (to, amount) => {
      calls.push([to, amount]);
      return (sends.shift() ?? (async () => SENT))();
    },
  };
  const f = new NightFaucet({
    payer, log: capturingLogger(logs), limit: { limit: o.limit ?? 20, windowMs: HOUR }, now: () => clock, healthTimeoutMs: 50,
  });
  return { f, calls, logs, advance: (ms: number) => { clock += ms; } };
}

test('sends 5000 NIGHT once per address: a second request while sending says sending, once sent already-sent', async () => {
  let release!: (r: Reply) => void;
  const s = faucet({ sends: [() => new Promise<Reply>((resolve) => { release = resolve; })] });
  assert.deepEqual(await s.f.request(A), { status: 'sending' });
  assert.deepEqual(await s.f.request(A), { status: 'sending' }, 'still on its way: not sent twice');
  assert.deepEqual(s.calls, [[A, FAUCET_NIGHT_UNITS]]);
  assert.equal(FAUCET_NIGHT_UNITS, 5_000_000_000n);
  release(SENT);
  await s.f.idle();
  assert.deepEqual(await s.f.request(A), { status: 'already-sent' });
  assert.deepEqual(await s.f.request(B), { status: 'sending' }, 'another address can ask');
  await s.f.idle();
  assert.equal(s.calls.length, 2);
  assert.doesNotMatch(s.logs.join('\n'), /mn_addr/, 'addresses are never logged');
});

test('two requests for the same address at the same time send once', async () => {
  const s = faucet();
  const answers = await Promise.all([s.f.request(A), s.f.request(A)]);
  assert.deepEqual(answers, [{ status: 'sending' }, { status: 'sending' }]);
  await s.f.idle();
  assert.equal(s.calls.length, 1);
});

test('a failed send is forgotten (logged with its fixed code only) and returns its slot: the address can ask again', async () => {
  const s = faucet({ limit: 1, sends: [async () => ({ status: 503, body: { error: 'dust-unavailable', detail: 'secret' } })] });
  assert.deepEqual(await s.f.request(A), { status: 'sending' });
  await s.f.idle();
  assert.match(s.logs.join('\n'), /did not send the test NIGHT \(dust-unavailable\)/);
  assert.doesNotMatch(s.logs.join('\n'), /secret/);
  assert.deepEqual(await s.f.request(A), { status: 'sending' }, 'asked again, within the same hour and a cap of 1');
  await s.f.idle();
  assert.deepEqual(await s.f.request(A), { status: 'already-sent' });
});

test('a payer that cannot be reached during the send is also forgotten', async () => {
  const s = faucet({ sends: [async () => { throw Object.assign(new Error('connect ENOENT /secret/payer.sock'), { code: 'ENOENT' }); }] });
  await s.f.request(A);
  await s.f.idle();
  assert.match(s.logs.join('\n'), /Error\/ENOENT/);
  assert.doesNotMatch(s.logs.join('\n'), /secret/);
  assert.deepEqual(await s.f.request(A), { status: 'sending' });
});

test('a send with unknown result (night-unknown, or the connection broke mid-request) keeps the address and its slot', async () => {
  const unknown: (() => Promise<Reply>)[] = [
    async () => ({ status: 504, body: { error: 'night-unknown' } }),
    async () => { throw Object.assign(new Error('socket hang up'), { code: 'ECONNRESET' }); },
    async () => { throw new Error('payer: no answer in time'); },
  ];
  for (const [i, send] of unknown.entries()) {
    const s = faucet({ limit: 1, sends: [send] });
    assert.deepEqual(await s.f.request(A), { status: 'sending' });
    await s.f.idle();
    assert.match(s.logs.join('\n'), /may or may not have been sent/, `case ${i}`);
    assert.deepEqual(await s.f.request(A), { status: 'already-sent' }, `case ${i}: never a second transfer`);
    assert.equal((await s.f.request(B)).status, 'rate-limited', `case ${i}: the slot stays spent`);
    assert.equal(s.calls.length, 1);
  }
});

test('global hourly cap: the next address gets rate-limited with the wait, and can ask once the hour is over', async () => {
  const s = faucet({ limit: 2 });
  await s.f.request(A);
  await s.f.request(B);
  const C = address('z');
  const limited = await s.f.request(C);
  assert.equal(limited.status, 'rate-limited');
  assert.equal((limited as { retryAfterS: number }).retryAfterS, 3600);
  s.advance(HOUR);
  assert.deepEqual(await s.f.request(C), { status: 'sending' });
  await s.f.idle();
  assert.equal(s.calls.length, 3);
});

test('a payer not ready, failing or silent: unavailable, nothing sent, no quota spent, the address can ask later', async () => {
  const answers: (() => Promise<Reply>)[] = [
    async () => ({ status: 200, body: { ready: false } }),
    async () => ({ status: 503, body: { error: 'not-ready' } }),
    async () => { throw new Error('ECONNREFUSED'); },
    () => new Promise<Reply>(() => {}), // never answers: the 50 ms health deadline
  ];
  let next = 0;
  const s = faucet({ limit: 1, health: () => (answers[next++] ?? (async () => READY))() });
  for (let i = 0; i < answers.length; i++) assert.deepEqual(await s.f.request(A), { status: 'unavailable' }, `case ${i}`);
  assert.deepEqual(s.calls, []);
  assert.deepEqual(await s.f.request(A), { status: 'sending' }, 'once ready, within the same hour and a cap of 1');
  await s.f.idle();
  assert.equal(s.calls.length, 1);
});

test('only unshielded local devnet addresses are accepted, nothing is sent for the others', async () => {
  const s = faucet();
  const bad = [
    '', 'hola', A.toUpperCase(), `mn_addr_preprod1${'q'.repeat(58)}`, `mn_shield-addr_undeployed1${'q'.repeat(58)}`,
    `mn_addr_undeployed1${'b'.repeat(58)}`, `mn_addr_undeployed1${'q'.repeat(5)}`, `${A} `,
  ];
  for (const to of bad) assert.deepEqual(await s.f.request(to), { status: 'bad-address' }, to);
  assert.deepEqual(s.calls, []);
});
