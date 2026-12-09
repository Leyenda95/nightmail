// Which Tor notice shows (`tor.ts`), with the `TOR_SLOW_MS` wait counted on the real clock. Here only the clock and
// the React hook: the rules are pure, in `tor.ts`.
import { useEffect, useState } from 'react';
import type { TorView } from './bindings/TorView.ts';
import { nextNotReadySince, slowWaitLeft, torNotice, torPhase, type TorNotice } from './tor.ts';

/** Since when Tor has not been ready (`performance.now`, monotonic), for the whole window: it outlives the remount of
 *  the screens when another profile opens (Tor belongs to the app), so the wait is not counted again from zero. */
let notReadySince: number | null = null;

/** The notice, and whether Tor has gone `TOR_SLOW_MS` without being ready (`slow`, also for the panel's summary). */
export function useTorNotice(view: TorView | null): { notice: TorNotice | null; slow: boolean } {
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
  const slow = phase === 'notReady' && slowNow;
  return { notice: torNotice(view, slow), slow };
}
