// Tor notice in the strip over every view: "Conectando a Tor… (45 %)" while Tor connects; if it fails or takes
// longer than `TOR_SLOW_MS`, that the profile connects to no server meanwhile, with "Conectar sin Tor esta vez" (on the
// local test network only that its servers do not need Tor, with no button); and,
// once chosen, that this profile goes without Tor until Tor connects. When Tor connects again, a short notice says the
// profile uses it again. Which notice shows is decided by `tor.ts` (`useTorNotice`).
//
// The button never connects on its own: it asks first, with the warning (`TorConfirm`). The choice is the core's
// (`connect_without_tor`): only the open profile, memory only, and forgotten by itself once Tor is ready.
//
// Screen reader: as with the mail notices, the sentence is spoken by `TorStatus`, a `role="status"` region that is
// always mounted, once per change of notice (never the changing percentage). The visible notice has no role.
import { useEffect, useRef, useState } from 'react';
import { api } from '../api.ts';
import type { TorView } from '../bindings/TorView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { Dialogo } from '../components/Dialogo.tsx';
import { Icon } from '../components/Icon.tsx';
import { describeError } from '../errors.ts';
import { t } from '../i18n/index.ts';
import { focusOrphaned } from '../inbox.ts';
import {
  backOnTor,
  goesWithoutTor,
  offersWithoutTor,
  showsTorConfirm,
  TOR_UI_IDLE,
  torAnnounce,
  torConfirmTexts,
  torNoticeTexts,
  torUiFor,
  type TorNotice as Notice,
  type TorUi,
} from '../tor.ts';

const STATUS_ID = 'tor-estado';

/** The region that announces the notice: always mounted, with the sentence only while there is one. */
export function TorStatus({ notice }: { notice: Notice | null }) {
  return (
    <p id={STATUS_ID} className="sr-only" role="status">
      {torAnnounce(notice)}
    </p>
  );
}

/** The warning before going without Tor. Going without Tor is the risky choice: danger button on the right, focus on
 *  "Cancelar" (it comes first), Esc cancels. */
function TorConfirm({ onYes, onNo }: { onYes: () => void; onNo: () => void }) {
  const text = torConfirmTexts();
  const footer = (
    <>
      <button type="button" className="button button-medium button-solid-weak nm-btn" onClick={onNo}>
        {text.no}
      </button>
      <button type="button" className="button button-medium button-solid-danger nm-btn" onClick={onYes}>
        {text.yes}
      </button>
    </>
  );
  return (
    <Dialogo title={text.title} size="s" footer={footer} onClose={onNo} described>
      {text.body.map((p) => (
        <p key={p}>{p}</p>
      ))}
    </Dialogo>
  );
}

export function TorNotice({ view, notice }: { view: TorView | null; notice: Notice | null }) {
  // The warning and the last error belong to the notice they were seen in (`torUiFor`): a new notice starts clean.
  // Stored during render, on change only (React's pattern for what depends on the previous render).
  const [ui, setUi] = useState<TorUi>(TOR_UI_IDLE);
  const current = torUiFor(ui, notice);
  if (current !== ui) setUi(current);
  // The profile went back to Tor by itself: said once, briefly.
  const without = goesWithoutTor(view);
  const [wasWithout, setWasWithout] = useState(without);
  const [back, setBack] = useState(false);
  if (without !== wasWithout) {
    setWasWithout(without);
    setBack(backOnTor(wasWithout, view));
  }
  // Tor lost again before it hid: it is not said later, when Tor comes back without the profile having gone without it.
  if (back && notice !== null) setBack(false);
  // If the button goes away with focus on it (the choice was taken), focus stays in the notice, not on <body>.
  const box = useRef<HTMLDivElement>(null);
  const focused = useRef(false);
  const offer = offersWithoutTor(notice);
  useEffect(() => {
    if (focused.current && !offer && focusOrphaned(document.activeElement, document.body)) box.current?.focus();
    if (!offer) focused.current = false;
  }, [offer]);

  async function choose() {
    setUi((u) => ({ ...u, asking: false, failure: null }));
    try {
      // `false`: Tor got ready meanwhile, and the notice goes away by itself.
      await api.connectWithoutTor();
    } catch (e) {
      setUi((u) => ({ ...u, failure: e }));
    }
  }

  if (notice === null) {
    if (!back) return null;
    return (
      <Aviso tone="exito" strip autoHide={() => setBack(false)} dismiss={{ label: t().status.tor.dismiss, onDismiss: () => setBack(false) }}>
        <p>{t().status.tor.backOnTor}</p>
      </Aviso>
    );
  }
  const { title, text } = torNoticeTexts(notice);
  const button = offer ? (
    <button
      type="button"
      className="button button-small button-outline-weak nm-btn"
      aria-describedby={STATUS_ID}
      onFocus={() => {
        focused.current = true;
      }}
      onBlur={(e) => {
        if (e.relatedTarget !== null) focused.current = false;
      }}
      onClick={() => setUi((u) => ({ ...u, asking: true }))}
    >
      <Icon name="exclamation-triangle-filled" className="nm-ic" />
      {t().status.tor.button}
    </button>
  ) : undefined;
  return (
    <div ref={box} tabIndex={-1} className="nm-tor-aviso">
      <Aviso tone={notice.kind === 'connecting' ? 'info' : 'atencion'} strip role={null} actions={button}>
        <p aria-hidden="true">{title}</p>
        {text !== null && <p aria-hidden="true">{text}</p>}
        {current.failure !== null && offer && <p role="alert">{describeError(current.failure)}</p>}
      </Aviso>
      {showsTorConfirm(current, notice) && (
        <TorConfirm onYes={() => void choose()} onNo={() => setUi((u) => ({ ...u, asking: false }))} />
      )}
    </div>
  );
}
