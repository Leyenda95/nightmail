import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { fromHex, toHex } from '../src/bytes.ts';
import {
  MAX_POW_EFFORT, POW_CHALLENGE_LENGTH, POW_DOMAIN, POW_VERSION, equixSolve, equixVerify, meetsEffort, powChallenge,
  solvePow, verifyPow,
} from '../src/pow.ts';

const VECTORS = JSON.parse(readFileSync(new URL('../../test-vectors/pow/pow-v1.json', import.meta.url), 'utf8')) as {
  version: number;
  domain: string;
  valid: { name: string; seed: string; effort: number; nonce: string; challenge: string; solution: string }[];
  invalid: { name: string; seed: string; effort: number; nonce: string; solution: string }[];
  equix: { challenge: string; solutions: string[] }[];
};

// The committed module is the reproducible build of packages/pow-wasm (bash packages/pow-wasm/build.sh --check).
// After a deliberate rebuild, update this hash.
const EQUIX_WASM_SHA256 = 'ec9c4a2632ddf6bdda0af642690ad58d06ff56d6c1fa522df919a45bd82ffab6';

test('equix.wasm is the pinned build', () => {
  const bytes = readFileSync(new URL('../wasm/equix.wasm', import.meta.url));
  assert.equal(createHash('sha256').update(bytes).digest('hex'), EQUIX_WASM_SHA256);
});

test('the format constants match the vectors', () => {
  assert.equal(POW_VERSION, VECTORS.version);
  assert.equal(toHex(POW_DOMAIN), VECTORS.domain);
  assert.equal(new TextDecoder().decode(POW_DOMAIN), 'NightMail pow v1');
  assert.equal(POW_CHALLENGE_LENGTH, 68);
});

test('plain Equi-X matches the upstream results (C tor)', () => {
  for (const v of VECTORS.equix) {
    const solutions = equixSolve(fromHex(v.challenge));
    assert.deepEqual(solutions?.map(toHex), v.solutions, `challenge «${v.challenge}»`);
    for (const s of v.solutions) assert.ok(equixVerify(fromHex(v.challenge), fromHex(s)));
  }
});

test('valid vectors: challenge bytes and solution accepted', () => {
  for (const v of VECTORS.valid) {
    const seed = fromHex(v.seed);
    const nonce = fromHex(v.nonce);
    assert.equal(toHex(powChallenge(seed, nonce, v.effort)), v.challenge, v.name);
    assert.ok(verifyPow(seed, v.effort, { nonce, solution: fromHex(v.solution) }), v.name);
  }
});

test('invalid vectors are rejected', () => {
  for (const v of VECTORS.invalid) {
    assert.equal(verifyPow(fromHex(v.seed), v.effort, { nonce: fromHex(v.nonce), solution: fromHex(v.solution) }), false, v.name);
  }
});

test('the effort rule: ceiling of (2^32 − 1) / effort on the first four bytes of the hash', () => {
  const v = VECTORS.valid[2]!;
  const challenge = fromHex(v.challenge);
  const solution = fromHex(v.solution);
  const value = createHash('sha256').update(challenge).update(solution).digest().readUInt32BE(0);
  const ceiling = Math.floor(MAX_POW_EFFORT / v.effort);
  assert.ok(value <= ceiling);
  assert.equal(meetsEffort(challenge, solution, v.effort), true);
  assert.equal(meetsEffort(challenge, solution, 1), true);
  // The largest effort this hash still meets, and one more.
  const top = value === 0 ? MAX_POW_EFFORT : Math.floor(MAX_POW_EFFORT / value);
  assert.equal(meetsEffort(challenge, solution, top), true);
  if (top < MAX_POW_EFFORT) assert.equal(meetsEffort(challenge, solution, top + 1), false);
});

test('solve and verify round trip, deterministic from the start nonce', () => {
  const seed = new Uint8Array(32).fill(7);
  const startNonce = new Uint8Array(16).fill(0xff);
  const a = solvePow(seed, 4, { startNonce });
  const b = solvePow(seed, 4, { startNonce });
  assert.deepEqual(a, b);
  assert.ok(verifyPow(seed, 4, a));
  // The nonce counts up from the start as a little-endian number, wrapping around from all 0xff.
  if (a.attempts > 1) assert.equal(a.nonce[0], (a.attempts - 2) & 0xff);
  assert.throws(() => solvePow(seed, MAX_POW_EFFORT, { maxAttempts: 1 }), /no solution in 1 attempts/);
});

test('bad inputs: verify says no, building a challenge throws', () => {
  const seed = new Uint8Array(32);
  const nonce = new Uint8Array(16);
  const solution = new Uint8Array(16);
  assert.equal(verifyPow(seed.subarray(1), 1, { nonce, solution }), false);
  assert.equal(verifyPow(seed, 1, { nonce: nonce.subarray(1), solution }), false);
  assert.equal(verifyPow(seed, 1.5, { nonce, solution }), false);
  assert.equal(verifyPow(seed, MAX_POW_EFFORT + 1, { nonce, solution }), false);
  assert.equal(equixVerify(new Uint8Array(257), solution), false);
  assert.equal(equixSolve(new Uint8Array(257)), null);
  assert.throws(() => powChallenge(seed, nonce, 0), RangeError);
  assert.throws(() => powChallenge(seed.subarray(1), nonce, 1), RangeError);
});
