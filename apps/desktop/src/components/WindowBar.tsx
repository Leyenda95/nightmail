// The window's bar on Windows, where the system draws none: a strip at the top of every screen with its three buttons at
// the end. Its free space, and that of the headers under it, moves the window (double click maximizes it).
//
// The strip lets presses through, except on its buttons (styles/window.css). They are out of the Tab order and a press
// never takes the focus from the app, as with the system's own.
import { useEffect, useState, type MouseEvent, type ReactNode } from 'react';
import { listen } from '@tauri-apps/api/event';
import { api } from '../api.ts';
import { t } from '../i18n/index.ts';
import { useLocale } from '../i18n/locale.ts';
import { oneAtATime, readBar, runBar, watchHeader, type BarButton } from '../windowBar.ts';
import { Icon } from './Icon.tsx';

/** Whether the window is maximized: read again each time its size changes, whoever changed it (the bar, the keyboard,
 *  dragging it to an edge of the screen). */
function useMaximized(): boolean {
  const [maximized, setMaximized] = useState(false);
  useEffect(() => {
    let gone = false;
    const read = oneAtATime(async () => {
      const now = await api.windowMaximized();
      if (!gone) setMaximized(now);
    });
    // Listening first: a change between the first reading and the listener would be missed.
    const listening = listen('tauri://resize', read);
    listening.then(read, read);
    return () => {
      gone = true;
      listening.then((stop) => stop(), () => undefined);
    };
  }, []);
  return maximized;
}

const keepFocus = (e: MouseEvent) => e.preventDefault();

function BarControl({ button, label, children }: { button: BarButton; label: string; children: ReactNode }) {
  return (
    <button
      type="button"
      tabIndex={-1}
      className={`nm-ventana__boton nm-ventana__boton--${button}`}
      data-boton={button}
      title={label}
      aria-label={label}
      onMouseDown={keepFocus}
      onClick={() => runBar(button, api)}
    >
      {children}
    </button>
  );
}

export function WindowBar() {
  // It hangs from the root, outside what is painted again on changing the language.
  useLocale();
  const maximized = useMaximized();
  const s = t().window;

  useEffect(() => watchHeader(document, readBar, (action) => runBar(action, api)), []);

  return (
    <div className="nm-ventana">
      <BarControl button="minimize" label={s.minimize}>
        <Icon name="minus" />
      </BarControl>
      <BarControl button="maximize" label={maximized ? s.restore : s.maximize}>
        {maximized ? (
          <Icon name="squares" />
        ) : (
          // A plain square, with the stroke of the icon set (which has none).
          <svg width={16} height={16} viewBox="0 0 16 16" aria-hidden="true">
            <rect x="3.25" y="3.25" width="9.5" height="9.5" rx="2" fill="none" stroke="currentColor" strokeWidth="1.5" />
          </svg>
        )}
      </BarControl>
      <BarControl button="close" label={s.close}>
        <Icon name="cross" />
      </BarControl>
    </div>
  );
}
