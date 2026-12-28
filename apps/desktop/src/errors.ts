// Maps the core's error codes to a three-part message: what happened, what is still safe (only when money is at
// stake: no comforting filler) and what you can do. Raw exception text is never shown, only what this table decides.
//
// "What is still safe" is not a template: each code claims only what the core guarantees on every path by which
// that code arrives (`src-tauri/src/**`), and when nothing true can reassure, it is `null`. Before adding or
// changing one of those sentences, check where the error is produced.
//
// The words live in `i18n/<language>/errors.ts` (the reason for each "safe" sentence sits next to it in
// `es/errors.ts`). What stays here is the logic: which code says what and which sentence goes with which path.
// Texts are read at call time, never when the module loads (the language changes while the app is open).
import type { CommandError } from './bindings/CommandError.ts';
import type { CopyError } from './bindings/CopyError.ts';
import type { CoreError } from './bindings/CoreError.ts';
import type { LinkError } from './bindings/LinkError.ts';
import type { OrchError } from './bindings/OrchError.ts';
import type { SendError } from './bindings/SendError.ts';
import { DICTIONARIES, t } from './i18n/index.ts';
import type { PasskeyDevice } from './bindings/PasskeyDevice.ts';
import type { PasskeyError } from './bindings/PasskeyError.ts';
import { errorCode } from './pending.ts';

type AnyError = CopyError | CoreError | OrchError | CommandError | LinkError | SendError;
type Code = AnyError['code'];
type ByCode<C extends Code> = Extract<AnyError, { code: C }>;
type Parametric =
  | 'tooManyAttempts'
  | 'copyTooLarge'
  | 'weakPassword'
  | 'passkey'
  | 'nameRejected'
  | 'callRejected'
  | 'rateLimited'
  | 'insufficientFunds'
  | 'wallet'
  | 'midnightError';

/** An error in three parts. Screens place them separately; `joinParts` joins them for callers that want one text. */
export interface ErrorParts {
  /** What happened. If the state is uncertain, it says so. */
  readonly what: string;
  /** What is still safe, or `null` if there is nothing true to say for this error. */
  readonly safe: string | null;
  /** What you can do, or `null` if it does not depend on you. */
  readonly action: string | null;
}

/** An error as stored in the dictionary: missing parts are omitted (a dictionary holds no `null`). */
export interface ErrorText {
  readonly what: string;
  readonly safe?: string;
  readonly action?: string;
}

const parts = (what: string, safe: string | null, action: string | null): ErrorParts => ({ what, safe, action });

/** The three parts of a dictionary error, with `null` for the missing ones. */
const full = (text: ErrorText): ErrorParts => parts(text.what, text.safe ?? null, text.action ?? null);

/** One message per code without data, in the current language; the type forces the dictionary to cover them all. */
function simple(): Record<Exclude<Code, Parametric>, ErrorText> {
  return t().errors.simple;
}

/** Reasons the wallet gives BEFORE building a payment. `not-open` can also come when saving, after sending. */
const WALLET_BEFORE_PAYING: readonly unknown[] = ['already-open', 'in-use', 'not-synced'];

/** The text for `key`, or `fallback` if the core sends a reason this version does not know (never shown raw). */
function pick(table: Record<string, string>, key: unknown, fallback: string): string {
  return typeof key === 'string' && Object.hasOwn(table, key) ? table[key] : fallback;
}

/** A wait in words: seconds if short, minutes otherwise (the relayer may ask for an hour). */
function waitText(secs: unknown): string {
  const wait = t().errors.wait;
  if (typeof secs !== 'number' || !Number.isFinite(secs) || secs <= 0) return wait.moment;
  return secs < 90 ? wait.seconds(Math.ceil(secs)) : wait.minutes(Math.ceil(secs / 60));
}

/** Funds are missing. With a balance this version does not know, which step lacked them is unknown, so nothing is claimed to be safe. */
function insufficientFunds(asset: unknown): ErrorParts {
  const funds = t().errors.insufficientFunds;
  const known: Record<ByCode<'insufficientFunds'>['asset'], ErrorText> = { token: funds.token };
  return full(typeof asset === 'string' && Object.hasOwn(known, asset) ? known[asset as keyof typeof known] : funds.unknown);
}

// One message per code with data; the type forces all of them to be covered.
const PARAMETRIC: { [C in Parametric]: (e: ByCode<C>) => ErrorParts } = {
  tooManyAttempts: (e) => {
    const text = t().errors.tooManyAttempts;
    return parts(text.what, null, text.action(waitText(e.waitSecs)));
  },
  copyTooLarge: () => full(t().errors.copyTooLarge),
  weakPassword: (e) => {
    const text = t().errors.weakPassword;
    const problems: Record<ByCode<'weakPassword'>['reason'], string> = text.problem;
    return parts(pick(problems, e.reason, problems.other), null, text.action);
  },
  passkey: (e) => {
    const table: Record<PasskeyError, ErrorText> = t().errors.passkey;
    const reason: unknown = e.reason;
    return full(typeof reason === 'string' && Object.hasOwn(table, reason) ? table[reason as keyof typeof table] : table.failed);
  },
  nameRejected: (e) => {
    const { errors } = t();
    const problems: Record<ByCode<'nameRejected'>['reason'], string> = errors.nameRejected.problem;
    return parts(errors.nameRejected.what(pick(problems, e.reason, errors.nameRejected.unknown)), null, errors.otherName);
  },
  callRejected: (e) => {
    const { errors } = t();
    const problems: Record<ByCode<'callRejected'>['reason'], string> = errors.callRejected.problem;
    // A contract rejection repeats the same, so retrying is not suggested.
    return parts(errors.callRejected.what(pick(problems, e.reason, problems.other)), null, null);
  },
  rateLimited: (e) => {
    const text = t().errors.rateLimited;
    return parts(text.what, null, text.action(waitText(e.retryAfterS)));
  },
  insufficientFunds: (e) => insufficientFunds(e.asset),
  wallet: (e) => {
    const { errors } = t();
    const problems: Record<ByCode<'wallet'>['reason'], string> = errors.wallet.problem;
    return parts(
      errors.wallet.what(pick(problems, e.reason, errors.wallet.unknown)),
      WALLET_BEFORE_PAYING.includes(e.reason) ? errors.wallet.notPaid : null,
      e.reason === 'in-use' ? errors.wallet.inUseAction : errors.retrySoon,
    );
  },
  // The JSON-RPC code, only if it arrives well formed.
  midnightError: (e) => {
    const { errors } = t();
    const rpcCode: unknown = e.rpcCode;
    const what = Number.isInteger(rpcCode) ? errors.midnightError.withCode(rpcCode as number) : errors.midnightError.what;
    return parts(what, null, errors.retry);
  },
};

/** Every code this table knows (those of the three layers, those of links and those of sending mail). The keys do not
 *  depend on the language: they are taken from the Spanish dictionary, the source of the shape (no `t()` at module load). */
export const ERROR_CODES = [...Object.keys(DICTIONARIES.es.errors.simple), ...Object.keys(PARAMETRIC)] as readonly Code[];

/** The three parts of any core error, in the current language; anything unknown gives the generic message. */
export function errorParts(e: unknown): ErrorParts {
  const code = errorCode(e);
  if (code === null) return full(t().errors.generic);
  if (Object.hasOwn(PARAMETRIC, code)) return (PARAMETRIC[code as Parametric] as (e: AnyError) => ErrorParts)(e as AnyError);
  const table = simple();
  return full(Object.hasOwn(table, code) ? table[code as keyof typeof table] : t().errors.generic);
}

/** The parts present, in order: what happened, what is safe, what you can do. */
export function joinParts({ what, safe, action }: ErrorParts): string {
  return [what, safe, action].filter(Boolean).join(' ');
}

/** Message in the current language for any core error, with its three parts in a single text. */
export function describeError(e: unknown): string {
  return joinParts(errorParts(e));
}

/** The same when a passkey was asked for: what a security key answered is not said as if it were the phone. */
export function describePasskeyError(e: unknown, device: PasskeyDevice): string {
  if (device === 'phone' || errorCode(e) !== 'passkey') return describeError(e);
  const { passkey, securityKey } = t().errors;
  const { reason } = e as { reason?: unknown };
  if (typeof reason === 'string' && Object.hasOwn(securityKey, reason)) return joinParts(full(securityKey[reason as keyof typeof securityKey]));
  return typeof reason === 'string' && Object.hasOwn(passkey, reason) ? describeError(e) : joinParts(full(securityKey.failed));
}

/** Own text for `relayerRefused` after a payment-wallet operation (an `Explain` of `useAction`): the code's own
 *  text speaks of an unfinished address, the only other operation that goes through the same service. Any other code
 *  gives `null` (the usual text). */
export function refusedPaymentText(operation: 'purchase' | 'tokens'): (code: string | null) => string | null {
  return (code) => (code === 'relayerRefused' ? joinParts(full(t().errors.relayerRefusedPayment[operation])) : null);
}

/** Is it the "incomplete configuration" error (from either layer)? */
export function isBadConfig(e: unknown): boolean {
  return errorCode(e) === 'badConfig';
}

/** Is it a disk or permissions failure when taking the profile? The core does not mount again, so retrying is useless. */
export function isBootFailure(e: unknown): boolean {
  const code = errorCode(e);
  return code === 'insecureFiles' || code === 'storage';
}

/** Does this profile have another live instance of the app? Then this one does not start the core (`src-tauri/src/instance.rs`). */
export function isProfileInUse(e: unknown): boolean {
  return errorCode(e) === 'profileInUse';
}

/** Is the open profile's saved network damaged? Then it never opens, but the other profiles do (`accounts::read_network`). */
export function isProfileUnreadable(e: unknown): boolean {
  return errorCode(e) === 'profileUnreadable';
}
