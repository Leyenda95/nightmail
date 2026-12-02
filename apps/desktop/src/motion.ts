// Small motion rules shared by several screens (app.css, "MOTION"): which rows enter one after another the first time
// a list is shown, and which inbox rows arrived while the person was in the session. Only what to animate is decided
// here: how it moves is in app.css.
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type CSSProperties } from 'react';

export interface Once {
  /** It ended now (the animation's end). */
  now: () => void;
  /** Stops for good (unmount): `onDone` does not run. */
  stop: () => void;
}

/** `onDone` runs once: on `now()` (an animation's end) or, if that never comes (the animation was cancelled or never
 *  painted), after `ms`. So a class that waits for an animation's end can never get stuck. */
export function onceOrAfter(onDone: () => void, ms: number): Once {
  let done = false;
  const finish = () => {
    if (done) return;
    done = true;
    clearTimeout(timer);
    onDone();
  };
  const timer = setTimeout(finish, ms);
  return {
    now: finish,
    stop: () => {
      done = true;
      clearTimeout(timer);
    },
  };
}

/** How many rows enter one after another: the rest appear with the last one (a long list does not take seconds). */
export const STAGGER_ROWS = 10;
/** The rows' animation of the first appearance (app.css, `.nm-escalona`): its end on the last row ends the effect. */
export const STAGGER_ANIMATION = 'nm-menu-entra';

/** The lists that enter one row after another the first time they are shown in the session. */
export type StaggerList = 'bandeja' | 'direcciones';

// Module level on purpose: the views stay mounted and switch with `hidden`, and a CSS animation plays again each time
// its element is shown. The first appearance is once per run of the app, not once per mount.
const staggered = new Set<StaggerList>();

/** Does `list` still have its first appearance to play? The first call says yes and takes it: the rest say no. */
export function claimStagger(list: StaggerList): boolean {
  if (staggered.has(list)) return false;
  staggered.add(list);
  return true;
}

/** Only for the tests: as if the app had just started. */
export function resetStagger(): void {
  staggered.clear();
}

/** The style of row `index` while the list enters: its place in the queue (`--nm-i`). Rows past the first ones enter
 *  with the last of them. */
export function staggerStyle(on: boolean, index: number): CSSProperties | undefined {
  if (!on) return undefined;
  return { '--nm-i': Math.min(index, STAGGER_ROWS - 1) } as CSSProperties;
}

/** The last row that waits its turn (the end of its animation is the end of the whole entrance). */
export const lastStaggered = (rows: number): number => Math.min(rows, STAGGER_ROWS) - 1;

/** An animation that ended inside a list (`currentTarget`, the `<ul>`): is it the entry of its last staggered row? */
export function staggerEnds(e: { animationName: string; target: EventTarget; currentTarget: Element }, rows: number): boolean {
  if (e.animationName !== STAGGER_ANIMATION) return false;
  return Array.prototype.indexOf.call(e.currentTarget.children, e.target) === lastStaggered(rows);
}

/** The longest the whole first appearance can take once it starts: the last row's delay, its entry (200 ms) and a
 *  margin. Past it the class goes anyway (rows that moved or went away during it would never end it). */
export const STAGGER_FALLBACK_MS = (STAGGER_ROWS - 1) * 40 + 200 + 300;

/**
 * The first appearance of `list`: `on` from the first render with rows (`ready`) until the last row's animation ends.
 * If the list is hidden then, the animation waits and plays the first time it is shown. It is decided before painting
 * (layout effect), so the rows are never seen still and then hidden again. `started`: a row's animation started (the
 * list is in view): from then on it ends by itself after `STAGGER_FALLBACK_MS` if the last row's end never comes.
 */
export function useStagger(list: StaggerList, ready: boolean): { on: boolean; end: () => void; started: () => void } {
  const [on, setOn] = useState(false);
  const fallback = useRef<Once | null>(null);
  useLayoutEffect(() => {
    // oxlint-disable-next-line react/set-state-in-effect -- the module-level claim (once per run of the app) must happen outside render; it is set before painting.
    if (ready && claimStagger(list)) setOn(true);
  }, [list, ready]);
  const end = useCallback(() => setOn(false), []);
  const started = useCallback(() => {
    fallback.current ??= onceOrAfter(end, STAGGER_FALLBACK_MS);
  }, [end]);
  // Ended (by its last row or by the fallback) or unmounted: nothing left pending.
  useEffect(() => {
    if (on) return undefined;
    fallback.current?.stop();
    fallback.current = null;
    return undefined;
  }, [on]);
  useEffect(() => () => fallback.current?.stop(), []);
  return { on, end, started };
}

/** A field's shake on a wrong password (app.css, `.nm-campo--sacude`; `Campo`, `shake`). */
export const SHAKE_ANIMATION = 'nm-sacude';

/** The open message's entrance (app.css, `.nm-lector--entra`): the same as a view's. */
export const READER_ENTRY = 'nm-vista-entra';

/**
 * An element that enters once when it mounts (the reader): `entering` until its own `animation` ends. Then the class
 * goes, so hiding and showing its view again does not play the entrance a second time (on top of the view's own).
 */
export function useEntrance(animation: string) {
  const [entering, setEntering] = useState(true);
  const onAnimationEnd = useCallback(
    (e: { animationName: string; target: EventTarget; currentTarget: EventTarget }) => {
      if (e.target === e.currentTarget && e.animationName === animation) setEntering(false);
    },
    [animation],
  );
  return { entering, onAnimationEnd };
}

/** The highest message id among the lists read (inbox and archive). `null` if no list is read yet. */
export function arrivalMark(...lists: (readonly { id: number }[] | null)[]): number | null {
  const read = lists.filter((l) => l !== null);
  if (read.length === 0) return null;
  return read.reduce((top, l) => l.reduce((t, m) => Math.max(t, m.id), top), 0);
}

/** Where the arrivals stand: `mark`, the highest id that is not news (`null` until the inbox is first shown);
 *  `counted`, the core's count of new mail (`mailArrived`) already matched by a read; `seen`, the inbox read last looked at. */
export interface ArrivalState {
  mark: number | null;
  counted: number;
  seen: unknown;
}

export const NO_ARRIVALS: ArrivalState = { mark: null, counted: 0, seen: null };

/**
 * The mark follows each new read of the inbox. Only mail the core counted as new (`arrived`, the same count as the
 * badge, the notice and the sound) is an arrival: a read that comes without that count growing (the first sync after
 * unlocking, a restore, a flag change) moves the mark up to everything it holds, so nothing in it drops in. A read
 * after the count grew keeps the mark, so its new mail enters; if it does not hold the new mail yet, it waits for the
 * one that does. Returns the same object if nothing changes.
 */
export function nextArrivals(
  s: ArrivalState,
  inbox: readonly { id: number }[] | null,
  archive: readonly { id: number }[] | null,
  arrived: number,
  shown: boolean,
): ArrivalState {
  if (inbox === null) return s;
  if (s.mark === null) return shown ? { mark: arrivalMark(inbox, archive), counted: arrived, seen: inbox } : s;
  if (inbox === s.seen) return s;
  const top = arrivalMark(inbox, archive) ?? 0;
  if (arrived === s.counted) return { mark: Math.max(s.mark, top), counted: arrived, seen: inbox };
  if (top > s.mark) return { mark: s.mark, counted: arrived, seen: inbox };
  return { ...s, seen: inbox };
}

/** Does the row of `id` enter as an arrival? Only after the mark, and once (`played`: the ids already shown arriving). */
export function isArrival(id: number, mark: number | null, played: ReadonlySet<number>): boolean {
  return mark !== null && id > mark && !played.has(id);
}

/** The arrival's animations (app.css): the row drops in and, if unread, its dot flashes. The last one to end ends it. */
export const ARRIVAL_ANIMATION = 'nm-fila-baja';
export const ARRIVAL_DOT_ANIMATION = 'nm-destello';

/** Is `animation` the last one of an arrival (`unread`: the dot flashes too, and it lasts longer than the drop)?
 *  `unread` is the row's state when it mounted: if it is opened meanwhile the flash is cut and never ends, which is
 *  why `ARRIVAL_FALLBACK_MS` also ends it. */
export const arrivalEnds = (animation: string, unread: boolean): boolean =>
  animation === (unread ? ARRIVAL_DOT_ANIMATION : ARRIVAL_ANIMATION);

/** The longest an arrival can take: the drop (260 ms) or the dot's flash (700 ms), with a margin. */
export const ARRIVAL_FALLBACK_MS = 1300;
