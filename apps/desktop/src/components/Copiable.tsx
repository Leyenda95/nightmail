// Text that can be copied with one click (wallet address, the empty inbox's address). Copying uses
// `navigator.clipboard` and, if WebKitGTK does not allow it, selecting the text and `execCommand`; no Tauri plugin.
// `CopyButton`: the same copy for text already on screen in another shape (the 24 words of the recovery phrase). On
// Windows the recovery phrase is copied by the core instead (`secretCopy`), so it stays out of the clipboard history.
import { useEffect, useRef, useState, type RefObject } from 'react';
import { api } from '../api.ts';
import { isWindows } from '../dibujos.ts';
import { classes, copyStatus, copyText, SECRET_CLEAR_SECONDS, secretCopy, secretWipe } from '../pieces.ts';
import { Icon } from './Icon.tsx';

interface Props {
  text: string;
  /** Accessible text of the button, e.g. "Copiar la dirección". */
  label: string;
}

const FEEDBACK_MS = 2000;
const SECRET_MS = SECRET_CLEAR_SECONDS * 1000;

/** Plan B of the wipe: `execCommand('copy')` that puts an empty text instead of the selection. */
function copyEmpty(): boolean {
  const put = (e: ClipboardEvent) => {
    e.clipboardData?.setData('text/plain', '');
    e.preventDefault();
  };
  document.addEventListener('copy', put);
  try {
    return document.execCommand('copy');
  } finally {
    document.removeEventListener('copy', put);
  }
}

// The clipboard wipe of a copied secret lives at module level, not in the component: if the screen or dialog closes
// before the 30 seconds, the phrase still goes away at 30 seconds (a timer inside the component would die with it and
// leave the phrase in the clipboard). One for the whole app: copying the phrase again starts the count again, and any
// other copy in the app cancels it. On Windows the core copies and wipes it (`secretCopy`, `clipboard_wipe.rs`): out of
// the clipboard history, at 30 seconds exactly or when the app closes, with no click and no permission prompt, and only
// if the clipboard still holds the phrase. Elsewhere the UI does (`uiWipe`): the clipboard is never read, and
// `navigator.clipboard` is only written during a click or key press (without one, WebView2 asks for permission to see
// the clipboard). If there is none at 30 seconds, it wipes inside the next one, with no time limit on purpose.
const uiWipe = secretWipe({
  writeText: (text) => navigator.clipboard.writeText(text),
  copyEmpty,
  setTimer: (fn, ms) => window.setTimeout(fn, ms),
  clearTimer: (id) => window.clearTimeout(id),
  hasGesture: () => navigator.userActivation?.isActive ?? false,
  onNextGesture: (fn) => {
    // Captured before the page handles it, so a copy button pressed then copies after the wipe. Keys with Ctrl, Alt or
    // the Windows key are skipped: Ctrl+C would copy while the wipe is still writing and could be erased by it.
    const onPointer = () => done();
    const onKey = (e: KeyboardEvent) => {
      if (!e.ctrlKey && !e.metaKey && !e.altKey) done();
    };
    const stop = () => {
      window.removeEventListener('pointerdown', onPointer, true);
      window.removeEventListener('keydown', onKey, true);
    };
    const done = () => {
      stop();
      fn();
    };
    window.addEventListener('pointerdown', onPointer, true);
    window.addEventListener('keydown', onKey, true);
    return stop;
  },
  onCopy: (fn) => {
    document.addEventListener('copy', fn);
    return () => document.removeEventListener('copy', fn);
  },
});

const phrase = secretCopy({
  bySystem: isWindows(navigator.userAgent),
  copy: (text) => api.copySecret(text),
  cancel: () => api.cancelClipboardWipe(),
  fallback: uiWipe,
});

/** Selects what is inside `node` and copies it with `execCommand` (plan B of `copyText`). */
function selectAndCopy(node: HTMLElement | null): boolean {
  if (!node) return false;
  const range = document.createRange();
  range.selectNodeContents(node);
  const selection = window.getSelection();
  selection?.removeAllRanges();
  selection?.addRange(range);
  return document.execCommand('copy');
}

/** The copy's feedback: the icon (the check springs in, app.css `nm-copiar__hecho`) and the status line (it fades in,
 *  `nm-copiar__dice`). `copies` counts the presses: each one mounts them anew, so a second copy plays it again. */
function CopyIcon({ state, copies }: { state: 'idle' | 'ok' | 'fail'; copies: number }) {
  return state === 'ok' ? <Icon key={copies} name="checkmark" className="nm-ic nm-copiar__hecho" /> : <Icon name="squares" className="nm-ic" />;
}

function CopyStatus({ state, copies, secret = false }: { state: 'idle' | 'ok' | 'fail'; copies: number; secret?: boolean }) {
  return (
    <span role="status" className={state === 'fail' ? 'nm-pista' : 'nm-copiar__estado'}>
      <span key={copies} className={classes(state !== 'idle' && 'nm-copiar__dice')}>
        {copyStatus(state, secret)}
      </span>
    </span>
  );
}

/** Copies `text` and keeps, for two seconds, whether it worked. `fallback`: the element whose text plan B selects.
 *  `secret`: after copying, the clipboard is wiped in `SECRET_CLEAR_SECONDS`, and the notice saying so stays until then. */
function useCopy(text: string, fallback: RefObject<HTMLElement | null>, secret = false) {
  const timer = useRef<number | undefined>(undefined);
  const [state, setState] = useState<'idle' | 'ok' | 'fail'>('idle');
  const [copies, setCopies] = useState(0);

  useEffect(() => () => window.clearTimeout(timer.current), []);

  async function copy() {
    const copyHere = () =>
      copyText(text, {
        writeText: navigator.clipboard?.writeText.bind(navigator.clipboard),
        selectAndCopy: () => selectAndCopy(fallback.current),
      });
    const ok = secret ? await phrase.copy(text, copyHere) : await copyHere();
    // Any other copy already replaced the phrase in the clipboard: the pending wipe must not erase it.
    if (ok && !secret) phrase.cancel();
    setState(ok ? 'ok' : 'fail');
    setCopies((n) => n + 1);
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setState('idle'), ok && secret ? SECRET_MS : FEEDBACK_MS);
  }

  return { state, copies, copy };
}

export function Copiable({ text, label }: Props) {
  const codeRef = useRef<HTMLElement>(null);
  const { state, copies, copy } = useCopy(text, codeRef);

  return (
    <div className="nm-copiar">
      {/* The button sits at the end of the text, inside the box and at the font size; only the text is copied. */}
      <div className="nm-copiable nm-copiar__caja">
        <code ref={codeRef} className="nm-copiar__texto">
          {text}
        </code>
        <button type="button" className="nm-copiar__boton" title={label} aria-label={label} onClick={copy}>
          <CopyIcon state={state} copies={copies} />
        </button>
      </div>
      <CopyStatus state={state} copies={copies} />
    </div>
  );
}

/** Only the copy icon, with no box and no visible status line: for a text already in view in a list row (an address
 *  of "Direcciones" or of the sidebar). The check springs in as in `Copiable`; whether it worked is said to the screen
 *  reader only. `className`: the button's look where it sits. Plan B selects a hidden copy of `text` next to it. */
export function CopyIconButton({ text, label, className }: Props & { className: string }) {
  const hiddenRef = useRef<HTMLSpanElement>(null);
  const { state, copies, copy } = useCopy(text, hiddenRef);

  return (
    <>
      <button type="button" className={className} title={label} aria-label={label} onClick={copy}>
        <CopyIcon state={state} copies={copies} />
      </button>
      <span ref={hiddenRef} className="nm-copiar__oculto" aria-hidden="true">
        {text}
      </span>
      <span role="status" className="sr-only">
        {copyStatus(state)}
      </span>
    </>
  );
}

/** A button with the copy icon and a visible text, for text shown in another shape (a list of words). It copies
 *  `text` as it is. Plan B selects a hidden copy of `text` next to the button, inside the same dialog (outside an open
 *  dialog nothing can be selected). `secret` (the recovery phrase): wiped from the clipboard 30 seconds after copying. */
export function CopyButton({ text, label, secret = false }: Props & { secret?: boolean }) {
  const hiddenRef = useRef<HTMLSpanElement>(null);
  const { state, copies, copy } = useCopy(text, hiddenRef, secret);

  return (
    <div className="nm-copiar">
      <div>
        <button type="button" className="button button-small button-outline-weak nm-btn" onClick={copy}>
          <CopyIcon state={state} copies={copies} />
          {label}
        </button>
        <span ref={hiddenRef} className="nm-copiar__oculto" aria-hidden="true">
          {text}
        </span>
      </div>
      <CopyStatus state={state} copies={copies} secret={secret} />
    </div>
  );
}
