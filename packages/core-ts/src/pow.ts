// NightMail's proof of work (version 1): Equi-X, the proof of work of Tor, with NightMail's own challenge string and
// an effort rule. The spec is in packages/test-vectors/pow/README.md.
//
//   challenge = "NightMail pow v1" (16 bytes) ‖ seed (32) ‖ nonce (16) ‖ effort (u32, big endian)   → 68 bytes
//   solution  = 16 bytes of Equi-X for that challenge
//   valid if Equi-X accepts it and u32BE(SHA-256(challenge ‖ solution)[0..4]) × effort ≤ 2^32 − 1
//
// The seed comes from the server and is opaque here. Equi-X runs from packages/core-ts/wasm/equix.wasm (built by
// packages/pow-wasm/build.sh). Checking a solution takes some tens of microseconds; solving here is the interpreted
// one (about 0.1 s per attempt) and is meant for tests: the app solves natively.
import { createHash, randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { concatBytes, readUint32BE, uintBE } from './bytes.ts';

export const POW_VERSION = 1;
/** The 16 bytes at the start of every challenge: a solution for NightMail is useless anywhere else (Tor included). */
export const POW_DOMAIN = new TextEncoder().encode('NightMail pow v1');
export const POW_SEED_LENGTH = 32;
export const POW_NONCE_LENGTH = 16;
export const POW_SOLUTION_LENGTH = 16;
export const POW_CHALLENGE_LENGTH = POW_DOMAIN.length + POW_SEED_LENGTH + POW_NONCE_LENGTH + 4;
/** Largest effort the format can carry (a u32). Servers ask far less: the app refuses more than it is willing to do. */
export const MAX_POW_EFFORT = 0xffff_ffff;

/** Solutions one Equi-X challenge can have at most (packages/pow-wasm). */
const MAX_SOLUTIONS = 8;

interface EquixExports {
  memory: WebAssembly.Memory;
  challenge_ptr(): number;
  solutions_ptr(): number;
  verify(len: number): number;
  solve(len: number): number;
}

let equix: EquixExports | undefined;

/** The Equi-X module, loaded on first use (synchronously: it is 50 KB and has no imports). */
function module(): EquixExports {
  if (!equix) {
    const bytes = readFileSync(new URL('../wasm/equix.wasm', import.meta.url));
    equix = new WebAssembly.Instance(new WebAssembly.Module(bytes), {}).exports as unknown as EquixExports;
  }
  return equix;
}

function writeChallenge(m: EquixExports, challenge: Uint8Array): void {
  new Uint8Array(m.memory.buffer, m.challenge_ptr(), challenge.length).set(challenge);
}

/** Plain Equi-X: is `solution` (16 bytes) a solution of `challenge` (any bytes up to 256)? */
export function equixVerify(challenge: Uint8Array, solution: Uint8Array): boolean {
  if (challenge.length > 256 || solution.length !== POW_SOLUTION_LENGTH) return false;
  const m = module();
  writeChallenge(m, challenge);
  new Uint8Array(m.memory.buffer, m.solutions_ptr(), POW_SOLUTION_LENGTH).set(solution);
  return m.verify(challenge.length) === 1;
}

/** Plain Equi-X: every solution of `challenge` (0 to 8), or null if HashX rejects the challenge (rare: change it). */
export function equixSolve(challenge: Uint8Array): Uint8Array[] | null {
  if (challenge.length > 256) return null;
  const m = module();
  writeChallenge(m, challenge);
  const n = m.solve(challenge.length);
  if (n > MAX_SOLUTIONS) return null;
  const out = new Uint8Array(m.memory.buffer, m.solutions_ptr(), n * POW_SOLUTION_LENGTH).slice();
  return Array.from({ length: n }, (_, i) => out.subarray(i * POW_SOLUTION_LENGTH, (i + 1) * POW_SOLUTION_LENGTH));
}

function isEffort(effort: number): boolean {
  return Number.isInteger(effort) && effort >= 1 && effort <= MAX_POW_EFFORT;
}

/** The 68-byte challenge for a seed, a nonce and an effort. */
export function powChallenge(seed: Uint8Array, nonce: Uint8Array, effort: number): Uint8Array {
  if (seed.length !== POW_SEED_LENGTH) throw new RangeError(`the seed has ${POW_SEED_LENGTH} bytes`);
  if (nonce.length !== POW_NONCE_LENGTH) throw new RangeError(`the nonce has ${POW_NONCE_LENGTH} bytes`);
  if (!isEffort(effort)) throw new RangeError(`the effort is an integer from 1 to ${MAX_POW_EFFORT}`);
  return concatBytes(POW_DOMAIN, seed, nonce, uintBE(effort, 4));
}

/** The effort rule alone: u32BE(SHA-256(challenge ‖ solution)[0..4]) × effort ≤ 2^32 − 1. */
export function meetsEffort(challenge: Uint8Array, solution: Uint8Array, effort: number): boolean {
  const value = readUint32BE(createHash('sha256').update(challenge).update(solution).digest().subarray(0, 4));
  return value <= Math.floor(MAX_POW_EFFORT / effort);
}

export interface PowSolution {
  nonce: Uint8Array;
  solution: Uint8Array;
}

/** Is this a valid solution for the seed at this effort? Never throws: wrong lengths or effort are just invalid. */
export function verifyPow(seed: Uint8Array, effort: number, { nonce, solution }: PowSolution): boolean {
  if (seed.length !== POW_SEED_LENGTH || nonce.length !== POW_NONCE_LENGTH) return false;
  if (solution.length !== POW_SOLUTION_LENGTH || !isEffort(effort)) return false;
  const challenge = powChallenge(seed, nonce, effort);
  // The cheap check first: most garbage fails it without running Equi-X.
  return meetsEffort(challenge, solution, effort) && equixVerify(challenge, solution);
}

/** Adds 1 to the nonce, read as a little-endian number (wraps around). */
function nextNonce(nonce: Uint8Array): void {
  for (let i = 0; i < nonce.length; i++) {
    nonce[i] = (nonce[i]! + 1) & 0xff;
    if (nonce[i] !== 0) return;
  }
}

/**
 * Finds a solution for the seed at this effort, trying nonces from `startNonce` (random if not given) upwards.
 * For tests and tools: interpreted, about 0.1 s per attempt, and an attempt gives about 2 solutions, so the expected
 * time is about effort / 2 attempts. Throws after `maxAttempts`.
 */
export function solvePow(
  seed: Uint8Array, effort: number, { startNonce, maxAttempts = 100_000 }: { startNonce?: Uint8Array; maxAttempts?: number } = {},
): PowSolution & { attempts: number } {
  const nonce = Uint8Array.from(startNonce ?? randomBytes(POW_NONCE_LENGTH));
  for (let attempts = 1; attempts <= maxAttempts; attempts++) {
    const challenge = powChallenge(seed, nonce, effort);
    for (const solution of equixSolve(challenge) ?? []) {
      if (meetsEffort(challenge, solution, effort)) return { nonce: nonce.slice(), solution, attempts };
    }
    nextNonce(nonce);
  }
  throw new Error(`no solution in ${maxAttempts} attempts`);
}
