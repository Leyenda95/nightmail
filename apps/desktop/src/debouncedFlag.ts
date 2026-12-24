// A flag that is not shown for a blink: it only turns on if the state lasts `showAfter` ms, and once on it stays on at
// least `minVisible` ms. Used by the strip notices that depend on a core state with no timer of its own (they could
// show for under a second, unreadable). Pure controller (testable with mock timers) and the React hook over it.
import { useEffect, useRef, useState } from 'react';

export interface DebounceOptions {
  /** The state must last this long before it shows. */
  showAfter: number;
  /** Once shown, it stays at least this long, even if the state ends earlier. */
  minVisible: number;
}

/** The default for the notices of the strip. */
export const NOTICE_DEBOUNCE: DebounceOptions = { showAfter: 400, minVisible: 2000 };

export interface DebouncedFlag {
  /** The state changed (repeating the same value does nothing). */
  update(on: boolean): void;
  /** Cancels the pending timer; the next `update` starts from what is shown. */
  stop(): void;
}

export function createDebouncedFlag(
  set: (shown: boolean) => void,
  { showAfter, minVisible }: DebounceOptions,
  now: () => number = () => Date.now(),
): DebouncedFlag {
  let want = false;
  let shown = false;
  let shownAt = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const clear = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };
  const show = () => {
    timer = null;
    shown = true;
    shownAt = now();
    set(true);
  };
  const hide = () => {
    timer = null;
    shown = false;
    set(false);
  };
  return {
    update(on) {
      if (on === want) return;
      want = on;
      clear();
      if (on) {
        // Back on while still visible: it simply stays.
        if (!shown) timer = setTimeout(show, showAfter);
      } else if (shown) {
        const left = minVisible - (now() - shownAt);
        if (left <= 0) hide();
        else timer = setTimeout(hide, left);
      }
    },
    stop() {
      clear();
      // What it wanted is forgotten with the timer: the next `update` arms it again (a remount, StrictMode's included,
      // repeats the same value and must not be ignored).
      want = shown;
    },
  };
}

/** `on` as a flag that ignores blinks (see `DebounceOptions`). */
export function useDebouncedFlag(on: boolean, options: DebounceOptions = NOTICE_DEBOUNCE): boolean {
  const [shown, setShown] = useState(false);
  const ctl = useRef<DebouncedFlag | null>(null);
  if (ctl.current === null) ctl.current = createDebouncedFlag(setShown, options);
  useEffect(() => {
    const c = ctl.current;
    c?.update(on);
  }, [on]);
  useEffect(() => () => ctl.current?.stop(), []);
  return shown;
}
