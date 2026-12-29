// The last group of the section «Privacidad» of Settings. It talks to the core and belongs to the whole app, not to a profile:
//
// - «Puentes de Tor»: bridge lines pasted from bridges.torproject.org or Tor Browser, so that a
//   network that blocks Tor does not leave "connect without Tor" as the only way out. The core checks every line and
//   saves all or nothing (`set_tor_bridges`); it says which transports lack their program next to the app (those lines
//   are kept but not used) and whether the list applies now or the next time NightMail opens.
import { useEffect, useId, useState } from 'react';
import { api } from '../api.ts';
import type { BridgesView } from '../bindings/BridgesView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { t } from '../i18n/index.ts';
import { ErrorAviso } from './common.tsx';
import { describeError } from '../errors.ts';
import { Group, GroupHead } from './SettingsRows.tsx';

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
    <Group>
      <GroupHead title={s.title} helpId={helpId} text={s.text} more={s.more} />
      <div className="nm-ajustes__trozo">
        <div className="nm-campo">
          <label className="nm-campo__label" htmlFor={fieldId}>
            {s.label}
          </label>
          <textarea
            id={fieldId}
            className="field w-full text-monospace"
            rows={3}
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
          <button type="button" className="button button-medium button-outline-weak nm-btn" aria-label={busy ? undefined : s.saveLabel} aria-busy={busy || undefined} disabled={busy} onClick={() => void save()}>
            {busy ? s.saving : s.save}
          </button>
        </div>
      </div>
    </Group>
  );
}
