// The question when the window is closed while the wallet is busy (`exitDeferred`, `screens/ExitDialog.tsx`). The
// core waits for the operation and closes on its own when it finishes. The question lets the user close now anyway:
// a sync is harmless to cut off (the wallet state is saved and the next sync goes on from there), a payment stays
// unfinished until the next unlock resumes it, so its wording is stronger and its button is the danger one.
import type { BusyKind } from './bindings/BusyKind.ts';
import { t } from './i18n/index.ts';

export interface ExitAskTexts {
  title: string;
  body: readonly string[];
  /** The harmless button: keep waiting (the app still closes on its own when the operation finishes). */
  stay: string;
  /** Close now. */
  close: string;
  /** Whether "close" is the danger button (a payment) or the normal one (a sync). */
  danger: boolean;
}

export function exitAskTexts(busy: BusyKind): ExitAskTexts {
  const words = t().screensMail.common.exitAsk;
  const payment = busy === 'payment';
  return {
    title: words.title,
    body: payment ? words.payment : words.sync,
    stay: words.stay,
    close: payment ? words.closeAnyway : words.close,
    danger: payment,
  };
}
