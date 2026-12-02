// A balance that changes counts its way to the new value (the wallet's NIGHT and DUST, the token balance before
// paying): a short run with a braking curve, each frame written with the same format as the final value. Amounts are
// base units in decimal strings that may not fit in a `number`, so the steps are `BigInt`. The first value is shown as
// it is: only a change seen afterwards counts. With the window in the background (`data-quieto`) or the view hidden,
// it jumps straight to the end.
import { useLayoutEffect, useRef, useState } from 'react';
import { STILL_ATTR } from './stillness.ts';

/** How long the count lasts. */
export const COUNT_MS = 600;

/** Braking curve (cubic ease-out): fast at first, slow on arrival. `p` from 0 to 1. */
export const easeOut = (p: number): number => 1 - (1 - Math.min(1, Math.max(0, p))) ** 3;

const DIGITS = /^\d+$/;
/** Steps of the fraction: a millionth is finer than any frame. */
const SCALE = 1_000_000;

/** Can it count from `from` to `to`? Both whole amounts in base units, and different. */
export const canCount = (from: string, to: string): boolean => from !== to && DIGITS.test(from) && DIGITS.test(to);

/** The amount `progress` (0 to 1, already eased) of the way from `from` to `to`, in base units. Exact at both ends. */
export function countBetween(from: string, to: string, progress: number): string {
  if (progress <= 0) return from;
  if (progress >= 1) return to;
  const a = BigInt(from);
  const b = BigInt(to);
  return (a + ((b - a) * BigInt(Math.round(progress * SCALE))) / BigInt(SCALE)).toString();
}

const stillNow = () => document.documentElement.hasAttribute(STILL_ATTR);

/**
 * `value` written with `format`, counting from the previous value when it changes (`moving` while it counts). The first
 * value is shown at once. `still`: the view is hidden, so it jumps to the end.
 */
export function useCountTo(value: string, format: (units: string) => string, still = false): { text: string; moving: boolean } {
  // What is on screen, in base units (the last frame painted).
  const [shown, setShown] = useState(value);
  const shownRef = useRef(value);
  // Before painting: a value that jumps is never painted with the old one first.
  useLayoutEffect(() => {
    const from = shownRef.current;
    if (!canCount(from, value) || still || stillNow()) {
      shownRef.current = value;
      // oxlint-disable-next-line react/set-state-in-effect -- jumping to the end of a count that cannot run (it follows the window's stillness, an external state).
      setShown(value);
      return undefined;
    }
    let frame = 0;
    const start = performance.now();
    const step = (now: number) => {
      const p = (now - start) / COUNT_MS;
      const done = p >= 1 || stillNow();
      const next = done ? value : countBetween(from, value, easeOut(p));
      shownRef.current = next;
      setShown(next);
      if (!done) frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
    return () => {
      cancelAnimationFrame(frame);
      // Interrupted (a new value, unmount): the next count starts where this one was left.
    };
  }, [value, still]);
  // A value that is not an amount (or the first one) is shown as is.
  const moving = shown !== value;
  return { text: format(moving ? shown : value), moving };
}
