// Payer process limits. The defaults are provisional: a NightMailRegistry transaction costs ~0.4 DUST
// (measured on devnet), so 100 DUST/h is about 250 client transactions per hour and 50 DUST/h about
// 125 bonos per hour. Sponsored purchases (buyBono, 0.53-0.81 DUST measured, up to ~1.05 estimated) and test-token
// mints (0.33 DUST) have caps of their own: 50 DUST/h is 50 to 95 purchases
// per hour, 10 DUST/h about 30 mints (mints are free for the user, hence the lower cap).
//
// Environment variables (optional, whole DUST):
//   NIGHTMAIL_PAYER_RELAY_DUST_PER_HOUR      hard cap on what `relay` pays per hour for plain calls (mailbox, alias)
//   NIGHTMAIL_PAYER_PURCHASE_DUST_PER_HOUR   hard cap on what `relay` pays per hour for purchases (buyBono)
//   NIGHTMAIL_PAYER_MINT_DUST_PER_HOUR       hard cap on what `relay` pays per hour for test-token mints
//   NIGHTMAIL_PAYER_ISSUE_DUST_PER_HOUR      hard cap on what `issue` pays per hour
//   NIGHTMAIL_PAYER_DUST_PER_DAY             hard cap on what the payer pays in the last 24 hours, every kind together
//                                            (default 1000), kept on disk across restarts (spend-log.ts)
//   NIGHTMAIL_PAYER_CALL_MAX_FEE             most one plain call may cost (DUST, up to 3 decimals; default 2)
//   NIGHTMAIL_PAYER_PURCHASE_MAX_FEE         most one purchase may cost (default 1.5)
//   NIGHTMAIL_PAYER_MINT_MAX_FEE             most one test-token mint may cost (default 0.6)
//                                            (defaults: DEFAULT_MAX_FEE in payer.ts, with the measurements; "0" pays none of that kind)
//   NIGHTMAIL_PAYER_MAX_QUEUE             running plus waiting operations (1-10000)
//   NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER    1 or unset: answer guaranteed-only relays once in a block, before
//                                         finality (payer.ts), ~13 s sooner. 0: only once final. The app
//                                         checks every such address again once final and undoes it if it
//                                         never landed (desktop orchestrator/confirm.rs).
//                                         test-devnet/inblock.devnet.ts checks the node in use.
//                                         The mail server reads it too: only with it on does it treat
//                                         unknown recipients as "try later" for a while after an
//                                         inclusion (registry/settling.ts). Set it the same for both.
import type { PayerLimits } from './payer.ts';

/** Base units per DUST (15 decimals). */
export const DUST_UNIT = 10n ** 15n;

export const DEFAULT_PAYER_LIMITS: PayerLimits = {
  relayDustPerHour: 100n * DUST_UNIT,
  issueDustPerHour: 50n * DUST_UNIT,
  purchaseDustPerHour: 50n * DUST_UNIT,
  mintDustPerHour: 10n * DUST_UNIT,
  // The hourly caps add up to 210 DUST an hour, about 5000 a day if someone kept them all full.
  // A day of preprod testing spends far less; past this, every kind waits until the day's spending drops.
  dustPerDay: 1000n * DUST_UNIT,
  maxQueue: 32,
  earlyRelayAnswer: true,
};

/** A 0/1 switch; anything else is a config error. */
function flag(env: Record<string, string | undefined>, name: string): boolean | undefined {
  const value = env[name];
  if (value === undefined) return undefined;
  if (value !== '0' && value !== '1') throw new Error(`${name} must be 0 or 1`);
  return value === '1';
}

/** Unsigned integer of up to 12 digits; anything else is a config error, never a silent default. */
function unsigned(env: Record<string, string | undefined>, name: string): bigint | undefined {
  const value = env[name];
  if (value === undefined) return undefined;
  if (!/^(?:0|[1-9][0-9]{0,11})$/.test(value)) throw new Error(`${name} must be an unsigned integer`);
  return BigInt(value);
}

/** DUST amount with up to 3 decimals ("1", "0.5"), in base units; anything else is a config error. */
function dustAmount(env: Record<string, string | undefined>, name: string): bigint | undefined {
  const value = env[name];
  if (value === undefined) return undefined;
  const m = /^(0|[1-9][0-9]{0,8})(?:\.([0-9]{1,3}))?$/.exec(value);
  if (!m) throw new Error(`${name} must be a DUST amount with at most 3 decimals`);
  return BigInt(m[1]) * DUST_UNIT + BigInt((m[2] ?? '').padEnd(3, '0')) * (DUST_UNIT / 1000n);
}

/** NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER alone, for the mail server (which does not use the other payer limits). */
export function loadEarlyRelayAnswer(env: Record<string, string | undefined> = process.env): boolean {
  return flag(env, 'NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER') ?? DEFAULT_PAYER_LIMITS.earlyRelayAnswer!;
}

export function loadPayerLimits(env: Record<string, string | undefined> = process.env): PayerLimits {
  const dust = (name: string, fallback: bigint) => {
    const whole = unsigned(env, name);
    return whole === undefined ? fallback : whole * DUST_UNIT;
  };
  const maxQueue = unsigned(env, 'NIGHTMAIL_PAYER_MAX_QUEUE') ?? BigInt(DEFAULT_PAYER_LIMITS.maxQueue);
  if (maxQueue < 1n || maxQueue > 10_000n) throw new Error('NIGHTMAIL_PAYER_MAX_QUEUE must be between 1 and 10000');
  return {
    relayDustPerHour: dust('NIGHTMAIL_PAYER_RELAY_DUST_PER_HOUR', DEFAULT_PAYER_LIMITS.relayDustPerHour),
    issueDustPerHour: dust('NIGHTMAIL_PAYER_ISSUE_DUST_PER_HOUR', DEFAULT_PAYER_LIMITS.issueDustPerHour),
    purchaseDustPerHour: dust('NIGHTMAIL_PAYER_PURCHASE_DUST_PER_HOUR', DEFAULT_PAYER_LIMITS.purchaseDustPerHour!),
    mintDustPerHour: dust('NIGHTMAIL_PAYER_MINT_DUST_PER_HOUR', DEFAULT_PAYER_LIMITS.mintDustPerHour!),
    dustPerDay: dust('NIGHTMAIL_PAYER_DUST_PER_DAY', DEFAULT_PAYER_LIMITS.dustPerDay!),
    // Only those set; the rest keep payer.ts's DEFAULT_MAX_FEE. '0' switches that kind off (every fee is over it).
    maxFeePerTx: Object.fromEntries(
      (['call', 'purchase', 'mint'] as const)
        .map((kind) => [kind, dustAmount(env, `NIGHTMAIL_PAYER_${kind.toUpperCase()}_MAX_FEE`)] as const)
        .filter(([, fee]) => fee !== undefined),
    ),
    maxQueue: Number(maxQueue),
    earlyRelayAnswer: loadEarlyRelayAnswer(env),
  };
}
