// What the payer spent in the last 24 hours, by the hour (`<dataDir>/payer-spend.json`, 0600, atomic writes), so the
// daily DUST cap (accounting.ts DailyCap) survives a restart: without it, restarting the payer would give a fresh day.
// Only the hour of each spend and the DUST of that hour are kept, never a transaction or its exact time.
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { writePrivateFile } from '../wallet/storage.ts';
import type { DailySpends } from './accounting.ts';

const FILE = 'payer-spend.json';
const HOUR_MS = 3_600_000;
const AMOUNT = /^(?:0|[1-9][0-9]{0,30})$/;

/**
 * The file exists but cannot be read. It is not ignored, since that would forget the day's spending: the operator
 * looks at it and may delete it (the daily cap then starts from zero).
 */
export class SpendLogUnreadableError extends Error {}

function parse(text: string): Map<number, bigint> {
  const raw = JSON.parse(text) as { version?: unknown; hours?: unknown } | null;
  const hours = raw?.hours;
  if (raw?.version !== 1 || hours === null || typeof hours !== 'object' || Array.isArray(hours)) throw new Error('unknown format');
  const spends = new Map<number, bigint>();
  for (const [hour, amount] of Object.entries(hours)) {
    const start = Number(hour);
    if (!/^[0-9]{1,16}$/.test(hour) || !Number.isSafeInteger(start) || start % HOUR_MS !== 0) throw new Error('invalid hour');
    if (typeof amount !== 'string' || !AMOUNT.test(amount)) throw new Error('invalid amount');
    spends.set(start, BigInt(amount));
  }
  return spends;
}

/** The saved spends in `dir` (none if there is no file). Throws SpendLogUnreadableError if the file is unreadable. */
export function readSpendLog(dir: string): Map<number, bigint> {
  const file = path.join(dir, FILE);
  if (!existsSync(file)) return new Map();
  try {
    return parse(readFileSync(file, 'utf8'));
  } catch {
    throw new SpendLogUnreadableError(`${file} is not a valid spend log`);
  }
}

/** Writes the spends to `dir` (atomically, 0600). */
export function writeSpendLog(dir: string, spends: DailySpends): void {
  const hours = Object.fromEntries([...spends].map(([hour, amount]) => [String(hour), amount.toString()]));
  writePrivateFile(dir, FILE, JSON.stringify({ version: 1, hours }));
}
