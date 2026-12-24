// Which Tor notice shows (`tor.ts`), with the `TOR_SLOW_MS` wait counted on the real clock. Here only the clock and
// the React hook: the rules are pure, in `tor.ts`. Connecting is behind the scenes: no notice says so, the first time
// or after a blink; only a Tor that takes too long, fails or cannot start does.
//
// The hook is called by `ProfileApp`, which stays mounted while the profile is locked or on the unlock screen, so the
// clock follows Tor the whole time and `Main` only receives the result. (In `Main`, which unmounts when locking, Tor
// could get ready and be lost again while it was away, and the old start would offer the button at once.)
import { useEffect, useState } from 'react';
import type { TorView } from './bindings/TorView.ts';
import { nextNotReadySince, slowWaitLeft, slowWaitRanOut, torNotice, torPhase, type TorNotice } from './tor.ts';

/** What the hook gives to the screens. */
export interface TorNoticeState {
  notice: TorNotice | null;
  /** Tor has gone `TOR_SLOW_MS` without being ready (also for the panel's summary). */
  slow: boolean;
}

/** Since when Tor has not been ready (`performance.now`, monotonic), for the whole window: it outlives the remount of
 *  the screens when another profile opens (Tor belongs to the app), so the wait is not counted again from zero. */
let notReadySince: number | null = null;

export function useTorNotice(view: TorView | null): TorNoticeState {
  const phase = torPhase(view);
  // Whether the wait ran out in this stretch without Tor: set by its timer, cleared when the stretch ends.
  const [slowNow, setSlow] = useState(false);
  useEffect(() => {
    const now = performance.now();
    notReadySince = nextNotReadySince(notReadySince, phase, now);
    if (phase !== 'notReady' || notReadySince === null) return undefined;
    const timer = window.setTimeout(() => setSlow(true), slowWaitLeft(notReadySince, now));
    return () => {
      window.clearTimeout(timer);
      setSlow(false);
    };
  }, [phase]);
  // A screen that mounts after the wait ran out (profile switch) is stuck from its first frame, without waiting for
  // the timer.
  const slow = phase === 'notReady' && (slowNow || slowWaitRanOut(notReadySince, performance.now()));
  return { notice: torNotice(view, slow), slow };
}
