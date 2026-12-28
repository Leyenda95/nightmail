// Asking for a passkey, to create it or to use it (`passkey.ts`): with a phone, the QR code it scans; with a security
// key, what to do in the window of Windows. It starts on mounting and ends on unmounting, whatever the way out.
import { useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { api } from '../api.ts';
import type { AppEvent } from '../bindings/AppEvent.ts';
import type { QrImage } from '../bindings/QrImage.ts';
import { Icon } from '../components/Icon.tsx';
import { Progreso } from '../components/Progreso.tsx';
import { describePasskeyError } from '../errors.ts';
import { t } from '../i18n/index.ts';
import { createPasskeyRequest, OPENING, type PasskeyDeps, type PasskeyView } from '../passkey.ts';
import type { PasskeyDevice } from '../bindings/PasskeyDevice.ts';
import type { PasskeyStage } from '../bindings/PasskeyStage.ts';
import { classes } from '../pieces.ts';
import { ErrorAviso } from './common.tsx';

const RETRY = 'button button-large button-solid-norm nm-btn';
const CANCEL = 'button button-large button-outline-weak nm-btn';

const stages = (on: (stage: PasskeyStage) => void) =>
  listen<AppEvent>('nightmail', (e) => {
    if (e.payload.kind === 'passkey') on(e.payload.stage);
  });

/** Dark on white in both themes: not every phone reads the opposite. The margin comes in the image. */
function Qr({ image: { size, path } }: { image: QrImage }) {
  return (
    <svg viewBox={`0 0 ${size} ${size}`} role="img" aria-label={t().onboarding.welcome.passkey.qrAlt} shapeRendering="crispEdges">
      <path d={path} fill="#000" />
    </svg>
  );
}

type GoingOn = Exclude<PasskeyView, { phase: 'failed' }>;

/** What is going on, in one sentence. */
function statusText(view: GoingOn, device: PasskeyDevice, saving: string): string {
  const { status, notices, key } = t().onboarding.welcome.passkey;
  if (view.phase === 'saving') return saving;
  if (view.phase === 'key') return key.waiting;
  if (view.phase !== 'scan') return device === 'key' ? key.opening : status[view.phase];
  if (view.notice !== null) return notices[view.notice];
  return view.again ? status.again : status.scan;
}

function PhoneBody({ view, saving }: { view: GoingOn; saving: string }) {
  const scanning = view.phase === 'opening' || view.phase === 'scan';
  return (
    <>
      <p className={classes(!scanning && 'nm-qr__hecho')}>{t().onboarding.welcome.passkey.text}</p>
      <div className={classes('nm-qr', view.phase === 'scan' && 'nm-qr--codigo')}>
        {view.phase === 'scan' && <Qr image={view.image} />}
        {!scanning && <Icon name="checkmark-circle" size={48} />}
      </div>
      <div className="nm-qr__estado">
        <Progreso stage={statusText(view, 'phone', saving)} />
      </div>
    </>
  );
}

function KeyBody({ view, saving }: { view: GoingOn; saving: string }) {
  const s = t().onboarding.welcome.passkey.key;
  const step = view.phase === 'key' && view.steps > 1 ? s.step(view.step, view.steps) : undefined;
  return <Progreso stage={statusText(view, 'key', saving)} note={step} />;
}

interface Props extends Pick<PasskeyDeps, 'ask' | 'save' | 'done' | 'back'> {
  device: PasskeyDevice;
  /** What is said while the profile is saved. */
  saving: string;
  /** Cancelled by the user. `asked`: with the request still going on. */
  onCancel: (asked: boolean) => void;
}

/** The calls are the ones of the first render: what they carry (the name, the password) cannot change on this screen. */
export function PasskeyCode({ device, saving, onCancel, ...calls }: Props) {
  const [view, setView] = useState(OPENING);
  const [request] = useState(() =>
    createPasskeyRequest({ ...calls, cancel: api.passkeyCancel, discard: api.discardSeedDraft, listen: stages, show: setView }),
  );
  const title = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    title.current?.focus();
    void request.start();
    return () => request.stop();
  }, [request]);
  const s = t().onboarding.welcome.passkey;
  const failed = view.phase === 'failed';
  const Body = device === 'key' ? KeyBody : PhoneBody;
  return (
    <>
      <h1 ref={title} tabIndex={-1} className="nm-portada__titulo nm-portada__titulo--s">
        {failed ? s.failedTitle : device === 'key' ? s.key.title : s.title}
      </h1>
      {view.phase === 'failed' ? (
        <ErrorAviso message={describePasskeyError(view.error, device)} />
      ) : (
        <Body view={view} saving={saving} />
      )}
      <div className="nm-fila">
        {failed && (
          <button
            type="button"
            className={RETRY}
            onClick={() => {
              // This button goes with the error.
              title.current?.focus();
              void request.start();
            }}
          >
            {s.retry}
          </button>
        )}
        <button type="button" className={CANCEL} disabled={view.phase === 'saving'} onClick={() => onCancel(!failed)}>
          {s.cancel}
        </button>
      </div>
    </>
  );
}
