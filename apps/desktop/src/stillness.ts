// Stillness: two marks on <html> say whether the window is being looked at.
// - `data-oculta`: hidden (minimised, on another desktop). Every endless animation stops (app.css, styles/dibujos.css)
//   and so does the slogans' clock: nobody can see them. Visible behind another window, they go on.
// - `data-quieto`: hidden OR unfocused. It stops no animation; it is for what depends on the user being
//   here: the periodic checks, the new mail notice, and the notices that go away by themselves.
//
// It starts in motion and only stops on an event (`blur` or `visibilitychange`): if one never arrived, the window
// stays as it was before (moving), never stopped without reason.

/** Is nobody at the window? Hidden (minimised, on another desktop) or unfocused (another window in front). */
export function shouldBeStill(visibility: DocumentVisibilityState, focused: boolean): boolean {
  return visibility === 'hidden' || !focused;
}

/** The minimum of `window` that is needed (to test without a browser). */
export interface StillnessWindow {
  addEventListener(type: 'focus' | 'blur', listener: () => void): void;
  removeEventListener(type: 'focus' | 'blur', listener: () => void): void;
}

/** The minimum of `document`. */
export interface StillnessDocument {
  readonly visibilityState: DocumentVisibilityState;
  /** Still `true` if focus moved into the reader's iframe (that `blur` does not count). */
  hasFocus(): boolean;
  readonly documentElement: { toggleAttribute(name: string, force: boolean): boolean };
  addEventListener(type: 'visibilitychange', listener: () => void): void;
  removeEventListener(type: 'visibilitychange', listener: () => void): void;
}

export const STILL_ATTR = 'data-quieto';
/** Only hidden (focus does not count): what pauses the endless animations. */
export const HIDDEN_ATTR = 'data-oculta';

/** Watches focus and visibility and sets `<html data-quieto>` and `<html data-oculta>`. Returns how to stop watching. */
export function watchStillness(
  win: StillnessWindow = window,
  doc: StillnessDocument = document,
  pollMs = 1000,
): () => void {
  let focused = true;
  let pending: ReturnType<typeof setTimeout> | undefined;
  let poll: ReturnType<typeof setInterval> | undefined;
  const apply = () => {
    doc.documentElement.toggleAttribute(STILL_ATTR, shouldBeStill(doc.visibilityState, focused));
    doc.documentElement.toggleAttribute(HIDDEN_ATTR, doc.visibilityState === 'hidden');
  };
  const stopPoll = () => {
    clearInterval(poll);
    poll = undefined;
  };
  const onFocus = () => {
    clearTimeout(pending);
    stopPoll();
    focused = true;
    apply();
  };
  // The `blur` also arrives when focus enters the message iframe: right after, it is checked whether the document
  // still has focus (then it did not leave the window). If the iframe has it, when the window loses it this document
  // gets no `blur` (the isolated iframe's does): it is polled every `pollMs` while focus stays in the iframe, and
  // polling stops with the returning `focus` or on detecting that it left.
  const onBlur = () => {
    clearTimeout(pending);
    stopPoll();
    pending = setTimeout(() => {
      focused = doc.hasFocus();
      apply();
      if (focused) {
        poll = setInterval(() => {
          if (doc.hasFocus()) return;
          stopPoll();
          focused = false;
          apply();
        }, pollMs);
      }
    }, 0);
  };
  win.addEventListener('focus', onFocus);
  win.addEventListener('blur', onBlur);
  doc.addEventListener('visibilitychange', apply);
  apply();
  return () => {
    clearTimeout(pending);
    stopPoll();
    win.removeEventListener('focus', onFocus);
    win.removeEventListener('blur', onBlur);
    doc.removeEventListener('visibilitychange', apply);
    doc.documentElement.toggleAttribute(STILL_ATTR, false);
    doc.documentElement.toggleAttribute(HIDDEN_ATTR, false);
  };
}
