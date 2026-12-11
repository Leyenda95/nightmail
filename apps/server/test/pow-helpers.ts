// Proof of work in route tests: services with cheap efforts (level n asks effort n; solving here is interpreted, about
// 0.1 s per attempt) and the header for a challenge.
import { solvePow, toHex } from '@nightmail/core-ts';
import type { Logger } from '../src/log.ts';
import { type PowChallenge, type PowLevels, type PowServiceName, PowService } from '../src/pow.ts';

export const CHEAP_EFFORTS = [0, 1, 2, 3, 4, 5, 6];

export function cheapPow(name: PowServiceName, levels: PowLevels, log: Pick<Logger, 'info' | 'warn'>): PowService {
  return new PowService(name, levels, log, { efforts: CHEAP_EFFORTS });
}

/** The NightMail-PoW header that pays this challenge (at its effort, or at `effort`). */
export function powHeader(challenge: PowChallenge, effort = challenge.effort): string {
  const { nonce, solution } = solvePow(Buffer.from(challenge.seed, 'hex'), effort);
  return `v1.${challenge.seed}.${effort}.${toHex(nonce)}.${toHex(solution)}`;
}
