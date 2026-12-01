// The front screen's night (`Noche.tsx`) makes its entrance once per opening of the front screen (`Welcome`): the
// lights appear one by one and yours arrives last (app.css, "MOTION"). Every step mounts its own night (`Portada`): a
// night mounted while the entrance is still under way goes on from where the previous one was (no light jumps to full),
// and one mounted later is simply there. Not right after switching profile (`useSwitchedIn`): a switch shows no
// transition.
import { createContext, useContext, useEffect, useState } from 'react';

/** One object per opening of the front screen; `null`: no entrance (outside the front screen, or after a switch). */
export const NightOpening = createContext<object | null>(null);

/** How long the whole entrance lasts: yours starts at 100 ms and takes 550 ms (`--nm-mov-escena`, app.css). */
export const ENTRANCE_MS = 650;
/** The entrance's last animation (yours arriving, app.css): when it ends, the entrance is over. */
export const ENTRANCE_LAST = 'nm-noche-llega';
/** The custom property that tells app.css how far into the entrance a night starts. */
export const ENTRANCE_OFFSET_VAR = '--nm-noche-hace';

/** How far into the entrance a night mounted at `now` is: `0` for the first one of the opening (`started` unknown), the
 *  time elapsed while it is still under way, `null` once it is over (the night is just there). */
export function entranceOffset(started: number | undefined, now: number): number | null {
  if (started === undefined) return 0;
  const elapsed = now - started;
  return elapsed < ENTRANCE_MS ? Math.max(0, elapsed) : null;
}

/** When each opening's entrance started (marked in an effect, so a double render in development reads the same answer
 *  twice). */
const started = new WeakMap<object, number>();

/** A picture of the night panel is shown: the first one of the opening (the night or a step's drawing, Welcome.tsx)
 *  uses up its entrance, marked when it mounted. So a night shown later in the same opening (after the unlock drawing,
 *  the profile list) is simply there, without entering late. Returns when it mounted. */
export function useOpeningShown(): number {
  const opening = useContext(NightOpening);
  const [mounted] = useState(() => performance.now());
  useEffect(() => {
    if (opening !== null && !started.has(opening)) started.set(opening, mounted);
  }, [opening, mounted]);
  return mounted;
}

/** For this night: how far into the entrance it starts (`entranceOffset`), or `null` for none. */
export function useNightEntrance(): number | null {
  const opening = useContext(NightOpening);
  const mounted = useOpeningShown();
  const [offset] = useState(() => (opening === null ? null : entranceOffset(started.get(opening), mounted)));
  return offset;
}
