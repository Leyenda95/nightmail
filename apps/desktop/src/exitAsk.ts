// The question when the window is closed while the wallet is busy, or with something not gone out yet (`exitDeferred`,
// `screens/ExitDialog.tsx`). For the wallet the core waits and closes on its own when it finishes, and the question
// lets the user close now anyway: a sync is harmless to cut off (the wallet state is saved and the next sync goes on
// from there), a payment stays unfinished until the next unlock resumes it, so its wording is stronger and its button
// is the danger one. With something not gone out yet (`sending`) nothing closes until the user chooses: send it now
// and close, or close (without sending: it goes at the next opening). The X in the corner, like Esc, only hides the
// question and the app goes on as it was.
import type { BusyKind } from './bindings/BusyKind.ts';
import { t } from './i18n/index.ts';

export interface ExitAskTexts {
  title: string;
  body: readonly string[];
  /** The harmless button: keep waiting (the app still closes on its own when the operation finishes). Not with
   *  something not gone out yet: there the X in the corner (`keepOpen`) does it. */
  stay?: string;
  /** The name of the X in the corner, only with something not gone out yet: the question goes, the app stays open. */
  keepOpen?: string;
  /** Close now. */
  close: string;
  /** Whether "close" is the danger button (a payment) or the normal one (a sync, something not gone out yet). */
  danger: boolean;
  /** «Enviar ahora y cerrar», only with something not gone out yet. It weighs the same as «Cerrar sin enviar». */
  sendNow?: string;
}

export function exitAskTexts(busy: BusyKind): ExitAskTexts {
  const words = t().screensMail.common.exitAsk;
  if (busy === 'sending') {
    return {
      title: words.title,
      body: words.sending,
      keepOpen: words.keepOpen,
      close: words.closeUnsent,
      danger: false,
      sendNow: words.sendNow,
    };
  }
  const payment = busy === 'payment';
  return {
    title: words.title,
    body: payment ? words.payment : words.sync,
    stay: words.stay,
    close: payment ? words.closeAnyway : words.close,
    danger: payment,
  };
}
