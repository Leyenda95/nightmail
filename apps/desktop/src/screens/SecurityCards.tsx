// Two Settings cards that talk to the core and belong to the whole app, not to a profile:
//
// - «Puentes de Tor»: bridge lines pasted from bridges.torproject.org or Tor Browser, so that a
//   network that blocks Tor does not leave "connect without Tor" as the only way out. The core checks every line and
//   saves all or nothing (`set_tor_bridges`); it says which transports lack their program next to the app (those lines
//   are kept but not used) and whether the list applies now or the next time NightMail opens.
// - «Capturas de pantalla»: the window is kept out of screenshots, screen recordings and Windows Recall,
//   on by default; this turns it off (for a screen reader that reads the screen, or remote help).
import { useEffect, useId, useState } from 'react';
import { api } from '../api.ts';
import type { BridgesView } from '../bindings/BridgesView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { t } from '../i18n/index.ts';
import { ErrorAviso } from './common.tsx';
import { describeError } from '../errors.ts';

/** «Puentes de Tor». */
export function BridgesCard() {
  const [view, setView] = useState<BridgesView | null>(null);
  const [text, setText] = useState('');
  const [saved, setSaved] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const fieldId = useId();
  const helpId = useId();
  useEffect(() => {
    let cancelled = false;
    api.getTorBridges().then(
      (v) => {
        if (cancelled) return;
        setView(v);
        setText(v.lines.join('\n'));
      },
      () => undefined,
    );
    return () => {
      cancelled = true;
    };
  }, []);
  const s = t().settings.bridges;

  async function save() {
    setBusy(true);
    setSaved(false);
    setFailure(null);
    try {
      const next = await api.setTorBridges(text);
      setView(next);
      if (next.rejected.length === 0) {
        setText(next.lines.join('\n'));
        setSaved(true);
      }
    } catch (e) {
      setFailure(describeError(e));
    } finally {
      setBusy(false);
    }
  }

  const rejected = view?.rejected ?? [];
  const missing = view?.missingTransports ?? [];
  return (
    <section className="nm-tarjeta">
      <h2 className="nm-tarjeta__titulo">{s.title}</h2>
      <p className="nm-suave" id={helpId}>
        {s.text}
      </p>
      <div className="nm-campo">
      <label className="nm-campo__label" htmlFor={fieldId}>
        {s.label}
      </label>
      <textarea
        id={fieldId}
        className="field w-full text-monospace"
        rows={4}
        spellCheck={false}
        autoComplete="off"
        autoCapitalize="off"
        aria-describedby={helpId}
        value={text}
        onChange={(e) => {
          setText(e.target.value);
          setSaved(false);
        }}
      />
      </div>
      {rejected.length > 0 && (
        <Aviso tone="error">
          <p>{s.rejected(rejected.join(', '))}</p>
        </Aviso>
      )}
      {missing.length > 0 && rejected.length === 0 && (
        <Aviso tone="atencion">
          <p>{s.missing(missing.join(', '))}</p>
        </Aviso>
      )}
      {saved && view !== null && (
        <Aviso tone="exito" autoHide={() => setSaved(false)}>
          <p>{view.lines.length === 0 ? s.cleared : view.nextStart ? s.savedNextStart : view.active ? s.savedNow : s.savedUnused}</p>
        </Aviso>
      )}
      <ErrorAviso message={failure} />
      <div>
        <button type="button" className="button button-medium button-outline-weak nm-btn" disabled={busy} onClick={() => void save()}>
          {busy ? s.saving : s.save}
        </button>
      </div>
    </section>
  );
}

/** «Capturas de pantalla». */
export function CaptureCard() {
  const [on, setOn] = useState<boolean | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const id = useId();
  useEffect(() => {
    let cancelled = false;
    api.getCaptureProtection().then(
      (value) => !cancelled && setOn(value),
      () => undefined,
    );
    return () => {
      cancelled = true;
    };
  }, []);
  if (on === null) return null;
  const s = t().settings.capture;
  async function toggle(next: boolean) {
    setFailure(null);
    try {
      setOn(await api.setCaptureProtection(next));
    } catch (e) {
      setFailure(describeError(e));
    }
  }
  return (
    <section className="nm-tarjeta">
      <h2 className="nm-tarjeta__titulo">{s.title}</h2>
      <p className="nm-suave">{s.text}</p>
      <div className="nm-fila">
        <input id={id} type="checkbox" checked={on} onChange={(e) => void toggle(e.target.checked)} />
        <label htmlFor={id}>{s.label}</label>
      </div>
      {!on && (
        <Aviso tone="atencion">
          <p>{s.offWarning}</p>
        </Aviso>
      )}
      <ErrorAviso message={failure} />
    </section>
  );
}
