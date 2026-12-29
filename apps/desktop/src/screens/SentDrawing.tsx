// The "sent" drawing (`Enviado`, "De una ventana a otra"): when a message goes out, a small night card in the bottom
// corner of the main panel shows it once, for its 5 s (`SENT_DRAWING_MS`), and goes by itself. It does not block
// anything: it is not a dialog, it takes no focus and the screen reader does not see it (the "Mensaje enviado." notice
// says it). A click on it closes it before, and leaves focus where it was. Only with the drawings setting on
// (`showSentDrawing`, Main.tsx). With the window hidden (`data-oculta`) its time stops, like its drawing
// and its fade (app.css): it goes on when the window is in view again.
import { useEffect, useState } from 'react';
import { Enviado } from '../components/dibujos/Enviado.tsx';
import { sentCountdown } from '../dibujos.ts';
import { HIDDEN_ATTR } from '../stillness.ts';

/** `at`: when it was shown (`performance.now()`). The countdown lives in state, so a second mount of the effect (React's
 *  development double effect) goes on with it instead of starting it again. */
export function SentDrawing({ at, onDone }: { at: number; onDone: () => void }) {
  const [countdown] = useState(() => sentCountdown(at));
  useEffect(() => {
    const root = document.documentElement;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const sync = () => {
      clearTimeout(timer);
      const now = performance.now();
      if (root.hasAttribute(HIDDEN_ATTR)) {
        countdown.pause(now);
        return;
      }
      countdown.resume(now);
      timer = setTimeout(onDone, countdown.left(now));
    };
    const watch = new MutationObserver(sync);
    watch.observe(root, { attributes: true, attributeFilter: [HIDDEN_ATTR] });
    sync();
    return () => {
      clearTimeout(timer);
      watch.disconnect();
      countdown.pause(performance.now());
    };
  }, [countdown, onDone]);
  return (
    <div className="nm-enviado" aria-hidden="true" onMouseDown={(e) => e.preventDefault()} onClick={onDone}>
      <Enviado />
    </div>
  );
}
