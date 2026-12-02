// Behaviour of an explanation that appears on hover or with keyboard focus: the "i" (InfoTip.tsx) and a tag with an
// explanation (Tag.tsx, e.g. an address's creation date). Escape hides it without moving focus, also if the mouse opened
// it (rules in `infoTip`, pieces.ts).
import { useEffect, useId, useReducer } from 'react';
import { classes, INFO_TIP_IDLE, infoTip } from '../pieces.ts';

/** The pieces of an explanation: the wrapper's class and mouse handlers, the focus handlers and description of the
 *  element that opens it, and the id of the text (`role="tooltip"`, class `nm-info__texto`). */
export function useTip() {
  const id = useId();
  const [state, send] = useReducer(infoTip, INFO_TIP_IDLE);

  // Only while visible: Escape hides it wherever focus is (opened with the mouse, focus may be elsewhere).
  // Not captured: the Midnight panel listens in capture and, if open, that Escape is its own and does not reach here.
  useEffect(() => {
    if (!state.shown) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      e.preventDefault();
      send('escape');
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [state.shown]);

  return {
    id,
    wrapper: {
      className: classes('nm-info', state.shown && 'nm-info--abierta'),
      onMouseEnter: () => send('enter'),
      onMouseLeave: () => send('leave'),
    },
    target: {
      'aria-describedby': id,
      onFocus: () => send('focus'),
      onBlur: () => send('blur'),
    },
  };
}
