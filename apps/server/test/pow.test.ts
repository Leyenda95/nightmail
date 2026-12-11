import { test } from 'node:test';
import assert from 'node:assert/strict';
import { solvePow, toHex } from '@nightmail/core-ts';
import { GlobalCap } from '../src/limits.ts';
import {
  DEFAULT_POW_MAX_LEVEL, MAX_POW_LEVEL, POW_CALM_MS, POW_EFFORTS, POW_OFF_NOTICE, POW_RAISED_ALARM, POW_RAISE_EVERY_MS,
  POW_TTL_S, PowService, powRequiredBody, type PowChallenge, type PowLevels,
} from '../src/pow.ts';

const HOUR = 3_600_000;
const T0 = 1_800_000_000_000; // a fixed clock in ms

/** Cheap efforts: solving here is interpreted (~0.1 s per attempt). Level n asks n (level 0 nothing). */
const CHEAP = [0, 1, 2, 3, 4, 5, 6];

function recorder() {
  const lines: string[] = [];
  return { lines, log: { info: (m: string) => lines.push(`INFO ${m}`), warn: (m: string) => lines.push(`WARN ${m}`) } };
}

function service(levels: PowLevels = { minLevel: 0, maxLevel: 4 }, maxUsed?: number) {
  const r = recorder();
  return { ...r, pow: new PowService('issuer', levels, r.log, { efforts: CHEAP, ...(maxUsed ? { maxUsed } : {}) }) };
}

/** Solves a challenge at `effort` (default: the challenge's) and returns the header. */
function solve(challenge: PowChallenge, effort = challenge.effort): string {
  const { nonce, solution } = solvePow(Buffer.from(challenge.seed, 'hex'), effort);
  return `v1.${challenge.seed}.${effort}.${toHex(nonce)}.${toHex(solution)}`;
}

/** A gate's challenge even when the gate asks nothing (operator minimum 1 for these tests). */
function challengeOf(pow: PowService, now = T0): PowChallenge {
  return { v: 1, seed: pow.newSeed(now), effort: 2, ttlS: POW_TTL_S };
}

test('the level table: 4 times per level up to 65 536, default maximum 4', () => {
  assert.deepEqual([...POW_EFFORTS], [0, 64, 256, 1024, 4096, 16384, 65536]);
  assert.equal(MAX_POW_LEVEL, 6);
  assert.equal(DEFAULT_POW_MAX_LEVEL, 4);
});

test('GlobalCap.fill: used over limit in the current window, 0 when it has closed', () => {
  const cap = new GlobalCap('test-cap', { limit: 4, windowMs: HOUR }, recorder().log);
  assert.equal(cap.fill(T0), 0);
  cap.hit(T0);
  cap.hit(T0 + 1);
  assert.equal(cap.fill(T0 + 2), 0.5);
  cap.hit(T0 + 3, 2);
  assert.equal(cap.fill(T0 + 4), 1);
  assert.equal(cap.fill(T0 + HOUR), 0, 'the window ended');
});

test('a solved challenge pays its effort once; refund gives the seed back', () => {
  const { pow } = service();
  const header = solve(challengeOf(pow));
  const proof = pow.check(header, T0 + 1000);
  assert.ok(proof);
  assert.equal(proof.effort, 2);
  assert.equal(pow.spend(proof, T0 + 1000), 'ok');
  assert.equal(pow.check(header, T0 + 2000), null, 'used');
  assert.equal(pow.spend({ ...proof, spent: false }, T0 + 2000), 'used', 'cannot be spent twice');
  pow.refund(proof);
  assert.equal(proof.spent, false);
  assert.ok(pow.check(header, T0 + 3000), 'given back');
  pow.refund(null); // nothing to give back
});

test('two requests with the same header at once: only the first spend wins', () => {
  const { pow } = service();
  const header = solve(challengeOf(pow));
  const a = pow.check(header, T0)!;
  const b = pow.check(header, T0)!;
  assert.equal(pow.spend(a, T0), 'ok');
  assert.equal(pow.spend(b, T0), 'used');
});

test('rejected: expired, from another key or service, tampered, wrong effort, malformed', () => {
  const { pow } = service();
  const challenge = challengeOf(pow);
  const header = solve(challenge);
  assert.equal(pow.check(header, T0 + POW_TTL_S * 1000), null, 'expired at exactly ttl');
  assert.ok(pow.check(header, T0 + POW_TTL_S * 1000 - 1000), 'valid one second before');

  const other = service().pow; // same service name, another random key
  assert.equal(other.check(header, T0), null);
  const relayer = new PowService('relayer', { minLevel: 0, maxLevel: 4 }, recorder().log, { efforts: CHEAP });
  assert.equal(relayer.check(header, T0), null);

  const [, seed, effort, nonce, solution] = header.split('.') as [string, string, string, string, string];
  const flip = (hex: string, at: number) => hex.slice(0, at) + (hex[at] === '0' ? '1' : '0') + hex.slice(at + 1);
  assert.equal(pow.check(`v1.${flip(seed, 0)}.${effort}.${nonce}.${solution}`, T0), null, 'salt changed: MAC fails');
  assert.equal(pow.check(`v1.${flip(seed, 16)}.${effort}.${nonce}.${solution}`, T0), null, 'expiry changed: MAC fails');
  assert.equal(pow.check(`v1.${flip(seed, 31)}.${effort}.${nonce}.${solution}`, T0), null, 'reserved bytes not zero');
  assert.equal(pow.check(`v1.${seed}.${effort}.${flip(nonce, 0)}.${solution}`, T0), null, 'nonce changed');
  assert.equal(pow.check(`v1.${seed}.${effort}.${nonce}.${flip(solution, 0)}`, T0), null, 'solution changed');
  // Claiming more effort than the solution meets: some effort up from 2 fails (each doubles the odds of failing).
  const claimed = [4, 8, 16, 32, 64, 128, 256, 512, 1024].map((e) => pow.check(`v1.${seed}.${e}.${nonce}.${solution}`, T0));
  assert.ok(claimed.some((p) => p === null), 'a higher effort than paid is caught');

  for (const bad of [
    undefined, ['x'], '', `v2.${seed}.${effort}.${nonce}.${solution}`, `v1.${seed}.0.${nonce}.${solution}`,
    `v1.${seed}.02.${nonce}.${solution}`, `v1.${seed}.99999999999.${nonce}.${solution}`,
    `v1.${seed}.4294967296.${nonce}.${solution}`, `v1.${seed.toUpperCase()}.${effort}.${nonce}.${solution}`,
    `v1.${seed}.${effort}.${nonce}.${solution}.`, ` ${header}`,
  ]) assert.equal(pow.check(bad, T0), null, String(bad));
});

test('the memory of used seeds: bounded with an alarm, and forgotten after their expiry', () => {
  const { pow, lines } = service(undefined, 2);
  const proofs = [0, 1, 2].map(() => pow.check(solve(challengeOf(pow)), T0)!);
  assert.equal(pow.spend(proofs[0]!, T0), 'ok');
  assert.equal(pow.spend(proofs[1]!, T0), 'ok');
  assert.equal(pow.spend(proofs[2]!, T0), 'full');
  assert.equal(lines.filter((l) => l.includes('limits: global cap reached, pow-issuer-seeds')).length, 1);
  assert.equal(pow.spend(proofs[2]!, T0 + 1), 'full');
  assert.equal(lines.length, 1, 'the alarm once per period');
  // One period later the seeds move to the previous generation; two periods later they are gone.
  const later = T0 + POW_TTL_S * 1000;
  assert.equal(pow.spend(proofs[2]!, later), 'full', 'still full: the previous generation counts');
  assert.equal(pow.spend(proofs[2]!, later + POW_TTL_S * 1000), 'ok');
  assert.equal(pow.usedCount, 1);
});

test('a used seed is remembered for as long as it is valid', () => {
  const { pow } = service();
  // Spent near the end of a period, the seed must still be refused until its own expiry.
  pow.spend({ seed: 'aa', effort: 1, spent: false }, T0); // opens the first period at T0
  const issued = T0 + POW_TTL_S * 1000 - 5000;
  const header = solve(challengeOf(pow, issued));
  const proof = pow.check(header, issued + 1000)!;
  assert.equal(pow.spend(proof, issued + 1000), 'ok');
  assert.equal(pow.check(header, issued + POW_TTL_S * 1000 - 1000), null, 'rotated once, still remembered');
});

test('gate: off with no load, on at half a watched cap, logged once', () => {
  const { pow, lines } = service();
  const cap = new GlobalCap('issuer-free-signups', { limit: 10, windowMs: HOUR }, recorder().log);
  const gate = pow.gate('bono-free', [cap]);
  assert.equal(gate.effort(T0), 0);
  assert.equal(gate.requires(null, T0), false);
  for (let i = 0; i < 4; i++) cap.hit(T0);
  assert.equal(gate.level(T0), 0, '40 %');
  cap.hit(T0);
  assert.equal(gate.level(T0), 1, '50 %');
  assert.equal(gate.effort(T0), 1);
  assert.equal(gate.requires(null, T0), true);
  assert.equal(gate.requires({ seed: 'x', effort: 1, spent: false }, T0), false);
  assert.deepEqual(lines, [`WARN ${POW_RAISED_ALARM}, bono-free (level 1, effort 1)`]);
});

test('gate: raised only by refusals of paid requests, at most every 5 min, up to the maximum', () => {
  const { pow, lines } = service({ minLevel: 0, maxLevel: 3 });
  const cap = new GlobalCap('issuer-signups', { limit: 2, windowMs: HOUR }, recorder().log);
  const gate = pow.gate('bono-free', [cap]);
  cap.hit(T0);
  assert.equal(gate.level(T0), 1);
  gate.paidRefused(T0 + 1000);
  assert.equal(gate.level(T0 + 1000), 1, 'less than 5 min after turning on');
  gate.paidRefused(T0 + POW_RAISE_EVERY_MS);
  assert.equal(gate.level(T0 + POW_RAISE_EVERY_MS), 2);
  gate.paidRefused(T0 + 2 * POW_RAISE_EVERY_MS - 1);
  assert.equal(gate.level(T0 + 2 * POW_RAISE_EVERY_MS), 2);
  gate.paidRefused(T0 + 2 * POW_RAISE_EVERY_MS);
  gate.paidRefused(T0 + 3 * POW_RAISE_EVERY_MS);
  assert.equal(gate.level(T0 + 3 * POW_RAISE_EVERY_MS), 3, 'the maximum');
  assert.equal(lines.filter((l) => l.startsWith('WARN')).length, 3);
  // A request that paid less than the current effort is asked again.
  assert.equal(gate.requires({ seed: 'x', effort: 2, spent: false }, T0 + 3 * POW_RAISE_EVERY_MS), true);
  assert.equal(gate.requires({ seed: 'x', effort: 3, spent: false }, T0 + 3 * POW_RAISE_EVERY_MS), false);
});

test('gate: one level down per calm hour, then off', () => {
  const { pow, lines } = service();
  const cap = new GlobalCap('relayer-mints', { limit: 2, windowMs: HOUR }, recorder().log);
  const gate = pow.gate('relay-mint', [cap]);
  cap.hit(T0);
  assert.equal(gate.level(T0), 1);
  gate.paidRefused(T0 + POW_RAISE_EVERY_MS);
  assert.equal(gate.level(T0 + POW_RAISE_EVERY_MS), 2);
  // The cap's window ends at T0 + 1 h; calm is counted from the raise (the last pressure).
  const calmFrom = T0 + POW_RAISE_EVERY_MS;
  assert.equal(gate.level(calmFrom + POW_CALM_MS - 1), 2);
  assert.equal(gate.level(calmFrom + POW_CALM_MS), 1);
  assert.equal(gate.level(calmFrom + 2 * POW_CALM_MS), 0);
  assert.deepEqual(lines.slice(-2), [
    'INFO limits: proof of work lowered, relay-mint (level 1, effort 1)', `INFO ${POW_OFF_NOTICE}, relay-mint`,
  ]);
  // New load turns it on again.
  cap.hit(calmFrom + 3 * POW_CALM_MS);
  assert.equal(gate.level(calmFrom + 3 * POW_CALM_MS), 1);
  // Several calm hours seen at once go down several levels.
  gate.paidRefused(calmFrom + 4 * POW_CALM_MS - 1);
  assert.equal(gate.level(calmFrom + 4 * POW_CALM_MS - 1), 2);
  assert.equal(gate.level(calmFrom + 6 * POW_CALM_MS), 0);
});

test('gate: the operator minimum asks work with no load, the maximum 0 never asks', () => {
  const min = service({ minLevel: 2, maxLevel: 4 });
  const gate = min.pow.gate('deliver', []);
  assert.equal(gate.level(T0), 2);
  assert.deepEqual(min.lines, [`WARN ${POW_RAISED_ALARM}, deliver (level 2, effort 2)`]);
  assert.equal(gate.level(T0 + 10 * POW_CALM_MS), 2, 'never below the minimum');
  gate.paidRefused(T0 + 10 * POW_CALM_MS);
  assert.equal(gate.level(T0 + 10 * POW_CALM_MS), 3, 'raises from the minimum');

  const off = service({ minLevel: 0, maxLevel: 0 });
  const cap = new GlobalCap('deliver-attempts', { limit: 1, windowMs: HOUR }, recorder().log);
  const never = off.pow.gate('deliver', [cap]);
  cap.hit(T0);
  never.paidRefused(T0);
  assert.equal(never.effort(T0), 0);
  assert.equal(never.requires(null, T0), false);
  assert.deepEqual(off.lines, []);
});

test('challenge and 428 body: current effort, fresh seed each time, ttl', () => {
  const { pow } = service({ minLevel: 3, maxLevel: 4 });
  const gate = pow.gate('relay', []);
  const a = gate.challenge(T0);
  const b = gate.challenge(T0);
  assert.equal(a.effort, 3);
  assert.equal(a.ttlS, POW_TTL_S);
  assert.match(a.seed, /^[0-9a-f]{64}$/);
  assert.notEqual(a.seed, b.seed);
  assert.deepEqual(powRequiredBody(a), { error: 'pow_required', pow: a });
  assert.ok(pow.check(solve(a), T0), 'the gate\'s challenge is the service\'s');
});

test('bad settings are refused', () => {
  const log = recorder().log;
  assert.throws(() => new PowService('mail', { minLevel: -1, maxLevel: 4 }, log), RangeError);
  assert.throws(() => new PowService('mail', { minLevel: 0, maxLevel: 7 }, log), RangeError);
  assert.throws(() => new PowService('mail', { minLevel: 3, maxLevel: 2 }, log), RangeError);
  assert.throws(() => new PowService('mail', { minLevel: 0, maxLevel: 4 }, log, { maxUsed: 0 }), RangeError);
  assert.throws(() => new PowService('mail', { minLevel: 0, maxLevel: 4 }, log, { efforts: [1, 2, 3, 4, 5, 6, 7] }), RangeError);
  assert.throws(() => new PowService('mail', { minLevel: 0, maxLevel: 4 }, log).gate('Bono', []), RangeError);
});

test('admit: nothing asked, enough work spent once (two gates of one request), too little, reused, memory full', () => {
  const { pow } = service({ minLevel: 2, maxLevel: 4 }, 2);
  const relay = pow.gate('relay', []);
  const proof = pow.check(solve(challengeOf(pow)), T0)!; // effort 2
  assert.equal(relay.admit(null, T0), 'required');
  assert.equal(relay.admit({ ...proof, effort: 1 }, T0), 'required');
  assert.equal(relay.admit(proof, T0), 'ok');
  assert.equal(proof.spent, true);
  assert.equal(relay.admit(proof, T0), 'ok', 'the same request at a second gate: already spent, not refused');
  assert.equal(relay.admit({ ...proof, spent: false }, T0), 'required', 'another request with the same header');
  const other = pow.check(solve(challengeOf(pow)), T0)!;
  assert.equal(relay.admit(other, T0), 'ok');
  const third = pow.check(solve(challengeOf(pow)), T0)!;
  assert.equal(relay.admit(third, T0), 'busy', 'memory of 2 full');
  const off = service().pow.gate('relay', []);
  assert.equal(off.admit(null, T0), 'ok');
});
