// Password rules, the same on creating them (front screen) and on changing them (Settings): strong enough for the core
// (`weakPassword`, `keys::check_new_password`, asked by `passwordCheck.ts`) and typed twice the same. The file with the
// 24 words can be copied and guessed offline, and the password is all that protects it then. Unlocking accepts any
// password already set. Kept apart from the components so it can be tested with `node --test` (oxlint:
// `only-export-components`).
// Texts come from the language of that moment: `t()` inside each function, never at module load.
import type { PasswordWeakness } from '../bindings/PasswordWeakness.ts';
import { describeError } from '../errors.ts';
import { t } from '../i18n/index.ts';

/** The notice under a new password the core refuses for `reason`, the same text as its error. */
export const weakText = (reason: PasswordWeakness): string => describeError({ code: 'weakPassword', reason });

/** Every notice `weakText` can give, to keep room for the longest. */
export const weakTexts = (): string[] =>
  (Object.keys(t().errors.weakPassword.problem) as PasswordWeakness[]).map((reason) => weakText(reason));

/** "Las contraseñas no coinciden." */
export const mismatchText = (): string => t().onboarding.password.mismatch;

/** The repetition already typed does not match (warned about while typing). */
export function pairMismatch(one: string, two: string): boolean {
  return two !== '' && one !== two;
}

/** The password and its repetition are ready to send (the core says apart whether it is strong enough). */
export function pairReady(one: string, two: string): boolean {
  return one !== '' && one === two;
}

export interface ChangeFields {
  current: string;
  next: string;
  repeat: string;
}

export type ChangeField = keyof ChangeFields;

/** What is missing before calling the core, in the field where it is fixed; `null` if it can be sent. `weak`: why the
 *  core refuses the new one, `null` if it does not. */
export function changeProblem({ current, next, repeat }: ChangeFields, weak: PasswordWeakness | null): { field: ChangeField; message: string } | null {
  const p = t().onboarding.password;
  if (current === '') return { field: 'current', message: p.typeCurrent };
  if (next === '') return { field: 'next', message: p.typeNext };
  if (weak) return { field: 'next', message: weakText(weak) };
  if (!pairReady(next, repeat)) return { field: 'repeat', message: repeat === '' ? p.repeatNext : p.mismatch };
  if (next === current) return { field: 'next', message: p.same };
  return null;
}

/** Any core error leaves the file as it was (`keys::change_password`): the password has not changed. */
export const notChangedText = (): string => t().onboarding.password.notChanged;

/** The core refuses the new password itself: its error goes in the password field. */
export const refusesPassword = (code: string | null): boolean => code === 'emptyPassword' || code === 'weakPassword';

/** Where a core error goes: the wrong current password, in its field; the empty new one, in its own; anything else,
 *  in a notice that starts by saying it has not changed. `message` is the already translated text (`describeError`). */
export function changeErrorPlace(
  code: string | null,
  message: string,
): { field: Exclude<ChangeField, 'repeat'>; message: string } | { field: null; message: string } {
  if (code === 'wrongPassword') return { field: 'current', message };
  if (refusesPassword(code)) return { field: 'next', message };
  return { field: null, message: `${notChangedText()} ${message}` };
}

/** The field shakes once for each wrong password (`Campo`, `shake`): the failure count while the core says the password
 *  is wrong (`wrongPassword`), nothing otherwise (an empty field or another error does not shake). */
export function wrongPasswordShake(code: string | null, failures: number): number | undefined {
  return code === 'wrongPassword' ? failures : undefined;
}
