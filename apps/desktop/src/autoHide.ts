// Event notices hide themselves after a few seconds. The timer stops while the pointer is over the notice or the focus is
// inside it (the person may be reading it or about to press a button) and starts again, in full, when both are gone.
// When the time is up the notice fades out (app.css, `.nm-aviso--sale`) and only then is it removed.
import { useEffect, useRef, useState, type AnimationEvent } from 'react';
import { onceOrAfter } from './motion.ts';

/** How long an event notice stays before it hides itself. */
export const NOTICE_HIDE_MS = 5000;
/** How long its fade-out lasts (app.css, `.nm-aviso--sale`, the same time as the sent card's). */
export const NOTICE_LEAVE_MS = 180;
/** The fade-out's animation: its end is when the notice is removed. */
export const NOTICE_LEAVE_ANIMATION = 'nm-fundido-sale';
/** If the fade never ends (the notice is not painted: its view is hidden), it is removed anyway this long after. */
const LEAVE_MARGIN_MS = 150;

export interface AutoHide {
  /** Pointer over the notice (or gone) / focus inside it (or gone). */
  setPointer: (inside: boolean) => void;
  setFocus: (inside: boolean) => void;
  /** Stops for good (unmount, or the notice was replaced). */
  stop: () => void;
}

/** Starts the countdown. `onHide` runs once, `ms` after the last moment the notice was neither hovered nor focused. */
export function startAutoHide(onHide: () => void, ms: number = NOTICE_HIDE_MS): AutoHide {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let pointer = false;
  let focus = false;
  let done = false;
  const clear = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };
  const arm = () => {
    clear();
    if (done || pointer || focus) return;
    timer = setTimeout(() => {
      timer = null;
      done = true;
      onHide();
    }, ms);
  };
  arm();
  return {
    setPointer: (inside) => {
      pointer = inside;
      arm();
    },
    setFocus: (inside) => {
      focus = inside;
      arm();
    },
    stop: () => {
      done = true;
      clear();
    },
  };
}

export interface Leave {
  /** The fade-out's animation ended. */
  ended: () => void;
  /** Stops for good (unmount): `onGone` does not run. */
  stop: () => void;
}

/** The fade-out: `onGone` runs once, when the animation ends (`ended`) or, if it never does, after `ms` (it can never
 *  get stuck half gone). */
export function startLeave(onGone: () => void, ms: number = NOTICE_LEAVE_MS + LEAVE_MARGIN_MS): Leave {
  const once = onceOrAfter(onGone, ms);
  return { ended: once.now, stop: once.stop };
}

/** For a component: with `onHide`, the countdown runs while mounted (a new `restartKey` restarts it; a new function
 *  identity does not, the latest one is called). When the time is up, `leaving` turns true (the notice fades out) and
 *  `onHide` runs when the fade ends. Returns `leaving` and the handlers to put on the notice's element. */
export function useAutoHide(onHide: (() => void) | undefined, restartKey?: unknown) {
  const controller = useRef<AutoHide | null>(null);
  const leave = useRef<Leave | null>(null);
  const latest = useRef(onHide);
  useEffect(() => {
    latest.current = onHide;
  });
  // Which countdown is leaving (its `restartKey`): a restarted one is not.
  const [left, setLeft] = useState<{ key: unknown } | null>(null);
  const enabled = onHide !== undefined;
  // Turned off and on again (`onHide` gone and back): a new countdown, not leaving. Adjusted while rendering, so no
  // frame shows it already faded.
  const [wasEnabled, setWasEnabled] = useState(enabled);
  if (wasEnabled !== enabled) {
    setWasEnabled(enabled);
    setLeft(null);
  }
  useEffect(() => {
    if (!enabled) return undefined;
    const c = startAutoHide(() => {
      setLeft({ key: restartKey });
      leave.current = startLeave(() => latest.current?.());
    });
    controller.current = c;
    return () => {
      c.stop();
      leave.current?.stop();
      controller.current = null;
      leave.current = null;
    };
  }, [enabled, restartKey]);
  const leaving = enabled && wasEnabled && left !== null && Object.is(left.key, restartKey);
  const handlers = {
    onPointerEnter: () => controller.current?.setPointer(true),
    onPointerLeave: () => controller.current?.setPointer(false),
    onFocus: () => controller.current?.setFocus(true),
    onBlur: (e: React.FocusEvent<HTMLElement>) => {
      if (!e.currentTarget.contains(e.relatedTarget)) controller.current?.setFocus(false);
    },
    onAnimationEnd: (e: AnimationEvent<HTMLElement>) => {
      if (e.target === e.currentTarget && e.animationName === NOTICE_LEAVE_ANIMATION) leave.current?.ended();
    },
  };
  return { leaving, handlers };
}
