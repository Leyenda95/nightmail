// Whether the core accepts a new password, asked while it is typed (`check_new_password`). The rule lives only in the
// core, so the notice under the field and the final save can never disagree. Pure controller (testable with mock
// timers) and the React hook over it.
import { useEffect, useState } from 'react';
import { api } from './api.ts';
import type { PasswordWeakness } from './bindings/PasswordWeakness.ts';
import { errorCode } from './pending.ts';
import { refusesPassword } from './screens/password.ts';

/** While typing the core is asked at most once every this many ms, always about the last text. */
export const CHECK_EVERY_MS = 250;

export interface PasswordCheck {
  /** The password or the profile name changed. Without a password, the notice goes at once. */
  type(password: string, name?: string): void;
  /** Asks now, before sending `password`. `false`: refused, or the field changed (or was sent again) meanwhile. */
  accepts(password: string, name?: string): Promise<boolean>;
  /** Cancels the pending question and forgets the text. */
  stop(): void;
}

/** Why the core refuses the password, from its error. `null`: any other failure says nothing about the password, and
 *  saving it checks it again. */
function weakness(e: unknown): PasswordWeakness | null {
  if (!refusesPassword(errorCode(e))) return null;
  return (e as { reason?: PasswordWeakness }).reason ?? 'other';
}

/** `name`: the profile's, while it is not saved yet (the core counts it as an easy guess). */
export function createPasswordCheck(
  ask: (password: string, name?: string) => Promise<void>,
  setWeak: (weak: PasswordWeakness | null) => void,
): PasswordCheck {
  let last: [password: string, name?: string] = [''];
  // Each change or question takes a new turn: an answer from an earlier one is ignored.
  let turn = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const clear = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };
  async function accepts(password: string, name?: string): Promise<boolean> {
    clear();
    const mine = ++turn;
    let weak: PasswordWeakness | null = null;
    try {
      await ask(password, name);
    } catch (e) {
      weak = weakness(e);
    }
    if (mine !== turn) return false;
    setWeak(weak);
    return weak === null;
  }
  return {
    type(password, name) {
      last = [password, name];
      turn++;
      if (password === '') {
        clear();
        setWeak(null);
        return;
      }
      // Not restarted by each key: the notice also comes to whoever types without pausing.
      timer ??= setTimeout(() => void accepts(...last), CHECK_EVERY_MS);
    },
    accepts,
    stop() {
      clear();
      last = [''];
      turn++;
    },
  };
}

/** `weak`: why the core refuses what is typed now, `null` if it does not. Between a key and its answer it stays as it was,
 *  so the notice only changes (and is only announced) when the reason does. */
export function usePasswordCheck(
  password: string,
  name?: string,
): { weak: PasswordWeakness | null; accepts: PasswordCheck['accepts'] } {
  const [weak, setWeak] = useState<PasswordWeakness | null>(null);
  const [check] = useState(() => createPasswordCheck(api.checkNewPassword, setWeak));
  useEffect(() => check.type(password, name), [check, password, name]);
  useEffect(() => () => check.stop(), [check]);
  return { weak: password === '' ? null : weak, accepts: check.accepts };
}
