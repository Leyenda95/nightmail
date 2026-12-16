// «Tus equipos» and «Copia del historial» cards in Settings: the profile's devices and passing the
// history to a new one, and the copies of it, in a file or on the server. The work runs in the core, one job at a
// time, whether this page is open or not: here it is started, and its state read again every little while.
//
// The file works always; the server and the pairing, only with «Casilleros privados» on. The server is asked only when
// the user presses something: opening Settings tells it nothing. What each line says: `devices.ts`.
import { useCallback, useEffect, useRef, useState } from 'react';
import { api } from '../api.ts';
import type { CopiesView } from '../bindings/CopiesView.ts';
import type { CopySize } from '../bindings/CopySize.ts';
import type { DevicesView } from '../bindings/DevicesView.ts';
import type { DeviceView } from '../bindings/DeviceView.ts';
import type { ServerCopyView } from '../bindings/ServerCopyView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { Campo } from '../components/Campo.tsx';
import { Dialogo } from '../components/Dialogo.tsx';
import { Progreso } from '../components/Progreso.tsx';
import { formatDateTime, formatSize } from '../format.ts';
import { t } from '../i18n/index.ts';
import { classes } from '../pieces.ts';
import { ErrorAviso } from './common.tsx';
import { copyChoice, copyEndLines, copyReminder, copyRunLine, lastCopyLine, pairingGoes, pairingLine, spacedCode } from './devices.ts';
import { onSubmitWith } from './forms.ts';
import { useAction } from './useAction.ts';

const BUTTON = 'button button-medium button-outline-weak nm-btn';
/** How often the state is read: while something goes on, and otherwise (another device may say something). */
const BUSY_POLL_MS = 1000;
const IDLE_POLL_MS = 5000;

interface State {
  copies: CopiesView;
  devices: DevicesView;
  /** When it was read (Unix seconds). */
  at: number;
}

const readState = async (): Promise<State> => {
  const [copies, devices] = await Promise.all([api.getCopies(), api.getDevices()]);
  return { copies, devices, at: Date.now() / 1000 };
};

type Run = ReturnType<typeof useAction>['run'];

/** Starts something in the core and reads the state again. */
type Act = (fn: () => Promise<unknown>) => void;

export function DevicesCards() {
  const [state, setState] = useState<State | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const live = useRef(true);
  const read = useCallback(
    () =>
      readState().then(
        (next) => {
          if (!live.current) return;
          setState(next);
          setLoadFailed(false);
        },
        () => {
          if (live.current) setLoadFailed(true);
        },
      ),
    [],
  );
  const busy = state !== null && (state.copies.running !== null || pairingGoes(state.devices.pairing));
  useEffect(() => {
    live.current = true;
    void read();
    const timer = window.setInterval(() => void read(), busy ? BUSY_POLL_MS : IDLE_POLL_MS);
    return () => {
      live.current = false;
      window.clearInterval(timer);
    };
  }, [busy, read]);
  const { devices, copies } = t().settings;
  if (state === null) {
    return (
      <section className="nm-tarjeta">
        <h2 className="nm-tarjeta__titulo">{devices.title}</h2>
        <p className="nm-suave">{devices.text}</p>
        <ErrorAviso message={loadFailed ? devices.loadFailed : null} />
      </section>
    );
  }
  return (
    <>
      <section className="nm-tarjeta">
        <h2 className="nm-tarjeta__titulo">{devices.title}</h2>
        <p className="nm-suave">{devices.text}</p>
        <ErrorAviso message={loadFailed ? devices.loadFailed : null} />
        <DeviceName name={state.devices.name} onSaved={read} />
        {state.devices.enabled ? (
          <>
            <OtherDevices others={state.devices.others} onChanged={read} />
            <Pairing state={state} onChanged={read} />
          </>
        ) : (
          <p className="nm-pista">{devices.needsBoxes}</p>
        )}
      </section>
      <section className="nm-tarjeta">
        <h2 className="nm-tarjeta__titulo">{copies.title}</h2>
        <p className="nm-suave">{copies.text}</p>
        <Copies state={state} onChanged={read} />
      </section>
    </>
  );
}

/** This device's name, as the others show it. */
function DeviceName({ name, onSaved }: { name: string; onSaved: () => Promise<void> }) {
  /** What the user typed; `null` while untouched. */
  const [typed, setTyped] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const { busy, code, run, setError } = useAction();
  const s = t().settings.devices;
  async function save() {
    if (busy || typed === null) return;
    setSaved(false);
    const done = await run(async () => {
      await api.setDeviceName(typed);
      await onSaved();
      return true;
    });
    if (!done) return;
    setTyped(null);
    setSaved(true);
  }
  return (
    <form className="nm-pila" onSubmit={onSubmitWith(() => void save())}>
      <Campo
        label={s.name}
        help={s.nameHelp}
        value={typed ?? name}
        onChange={(value) => {
          setTyped(value);
          setSaved(false);
          setError(null);
        }}
        error={code === null ? null : s.nameFailed}
      />
      <div className="nm-fila">
        <button type="submit" className={BUTTON} disabled={typed === null} aria-busy={busy || undefined}>
          {s.save}
        </button>
      </div>
      {saved && (
        <Aviso tone="exito" autoHide={() => setSaved(false)}>
          <p>{s.saved}</p>
        </Aviso>
      )}
    </form>
  );
}

function OtherDevices({ others, onChanged }: { others: readonly DeviceView[]; onChanged: () => Promise<void> }) {
  const [forgetting, setForgetting] = useState<DeviceView | null>(null);
  const { error, run } = useAction();
  const close = useCallback(() => setForgetting(null), []);
  const s = t().settings.devices;
  if (others.length === 0) return <p className="nm-pista">{s.none}</p>;
  function forget(device: DeviceView) {
    close();
    void run(async () => {
      await api.forgetDevice(device.id);
      await onChanged();
    });
  }
  return (
    <>
      <ul className="nm-filas">
        {others.map((device) => {
          const name = device.name || s.unnamed;
          return (
            <li key={device.id}>
              <span />
              <div className="nm-filas__principal">
                <div className="nm-filas__dir">{name}</div>
                <div className="nm-filas__sub">{s.seen(formatDateTime(device.lastSeen))}</div>
              </div>
              <button type="button" className="button button-small button-outline-weak nm-btn" aria-label={s.forgetLabel(name)} onClick={() => setForgetting(device)}>
                {s.forget}
              </button>
            </li>
          );
        })}
      </ul>
      <ErrorAviso message={error} />
      {forgetting && (
        <Confirm title={s.forgetTitle} yes={s.forget} no={s.cancel} onNo={close} onYes={() => forget(forgetting)}>
          <p>{forgetting.name || s.unnamed}</p>
          <p>{s.forgetText}</p>
          <p>{s.forgetWarning}</p>
        </Confirm>
      )}
    </>
  );
}

/** A destructive question: focus on the harmless button, which comes first. */
function Confirm({ title, yes, no, onYes, onNo, children }: { title: string; yes: string; no: string; onYes: () => void; onNo: () => void; children: React.ReactNode }) {
  const footer = (
    <>
      <button type="button" className="button button-medium button-solid-weak nm-btn" onClick={onNo}>
        {no}
      </button>
      <button type="button" className="button button-medium button-solid-danger nm-btn" onClick={onYes}>
        {yes}
      </button>
    </>
  );
  return (
    <Dialogo title={title} size="s" footer={footer} onClose={onNo} described>
      {children}
    </Dialogo>
  );
}

/** Passing the history to a new device: which of the two this is, the code to compare, and how it goes. */
function Pairing({ state, onChanged }: { state: State; onChanged: () => Promise<void> }) {
  const { error, run } = useAction();
  const s = t().settings.devices.pair;
  const { pairing } = state.devices;
  const { running, last } = state.copies;
  const act: Act = (fn) => {
    void run(async () => {
      await fn();
      await onChanged();
    });
  };
  const sent = running === null && last?.task === 'pairSend' && last.error === null;
  const going = pairingGoes(pairing);
  const line = pairing && pairingLine(pairing, sent);
  const own = running !== null && (running.task === 'pairSend' || running.task === 'pairFetch') ? copyRunLine(running) : null;
  return (
    <div className="nm-pila">
      <h3 className="nm-campo__label">{s.title}</h3>
      {pairing === null && (
        <>
          <p className="nm-suave">{s.text}</p>
          <div className="nm-fila">
            <button type="button" className={BUTTON} onClick={() => act(() => api.startPairing('new'))}>
              {s.isNew}
            </button>
            <button type="button" className={BUTTON} onClick={() => act(() => api.startPairing('old'))}>
              {s.isOld}
            </button>
          </div>
        </>
      )}
      {pairing !== null && line !== null && (
        <>
          {going && pairing.phase !== 'compare' && <Progreso stage={own ?? line} note={own === null ? undefined : line} />}
          {pairing.phase === 'compare' && (
            <div className="nm-pila" role="status">
              <p>{line}</p>
              <p className="nm-codigo text-monospace" aria-label={s.codeLabel}>
                {spacedCode(pairing.code ?? '')}
              </p>
              <p className="nm-pista">{s.differentNote}</p>
            </div>
          )}
          {!going && (
            <Aviso tone={pairing.phase === 'done' ? 'exito' : 'atencion'}>
              <p>{line}</p>
              {pairing.phase === 'done' && last?.task === 'pairFetch' && last.noAddress > 0 && (
                <p>{t().settings.copies.noAddress(last.noAddress)}</p>
              )}
            </Aviso>
          )}
          <div className="nm-fila">
            {pairing.phase === 'compare' && (
              <button type="button" className={BUTTON} onClick={() => act(api.confirmPairing)}>
                {s.same}
              </button>
            )}
            <button type="button" className={BUTTON} onClick={() => act(api.cancelPairing)}>
              {pairing.phase === 'compare' ? s.different : going ? s.cancel : s.close}
            </button>
          </div>
        </>
      )}
      <ErrorAviso message={error} />
    </div>
  );
}

type Target = 'file' | 'server';

function Copies({ state, onChanged }: { state: State; onChanged: () => Promise<void> }) {
  const [making, setMaking] = useState<Target | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [server, setServer] = useState<ServerCopyView | null>(null);
  const { busy, error, run } = useAction();
  const closeMaking = useCallback(() => setMaking(null), []);
  const closeDeleting = useCallback(() => setDeleting(null), []);
  const s = t().settings.copies;
  const { running, last, lastCopy, unfinished } = state.copies;
  const act: Act = (fn) => {
    void run(async () => {
      await fn();
      await onChanged();
    });
  };
  // What the server had is not known any more once something changes it.
  const changesServer = running !== null && running.task !== 'export' && running.task !== 'import';
  if (changesServer && server !== null) setServer(null);
  const reminder = copyReminder(state.copies);
  const end = running === null ? copyEndLines(last) : null;
  const blocked = busy || running !== null;
  const pairs = running?.task === 'pairSend' || running?.task === 'pairFetch';
  return (
    <>
      <p className="nm-pista">{lastCopyLine(lastCopy, state.at)}</p>
      {reminder !== null && running === null && (
        <Aviso tone="atencion">
          <p>{reminder}</p>
        </Aviso>
      )}
      {running !== null && !pairs && (
        <div className="nm-pila">
          <Progreso stage={copyRunLine(running)} />
          <div>
            <button type="button" className={BUTTON} onClick={() => act(api.cancelCopy)}>
              {s.stop}
            </button>
          </div>
        </div>
      )}
      {end !== null && (
        <Aviso tone={end.tone}>
          {end.lines.map((line) => (
            <p key={line}>{line}</p>
          ))}
        </Aviso>
      )}
      <ErrorAviso message={error} />
      <div className="nm-pila">
        <h3 className="nm-campo__label">{s.fileTitle}</h3>
        <p className="nm-suave">{s.fileText}</p>
        <div className="nm-fila">
          <button type="button" className={BUTTON} disabled={blocked} onClick={() => setMaking('file')}>
            {s.export}
          </button>
          <button type="button" className={BUTTON} disabled={blocked} onClick={() => act(api.importCopy)}>
            {s.import}
          </button>
        </div>
      </div>
      {state.devices.enabled && (
        <div className="nm-pila">
          <h3 className="nm-campo__label">{s.serverTitle}</h3>
          <p className="nm-suave">{s.serverText}</p>
          {unfinished && running === null && (
            <>
              <p>{s.unfinished}</p>
              <div className="nm-fila">
                {/* What it carries was chosen when it was made: the core goes on with that same copy. */}
                <button type="button" className={BUTTON} disabled={blocked} onClick={() => act(() => api.uploadCopy(true))}>
                  {s.goOn}
                </button>
                <button type="button" className={BUTTON} disabled={blocked} onClick={() => act(api.forgetCopyUpload)}>
                  {s.discard}
                </button>
              </div>
            </>
          )}
          {server !== null && (
            <p role="status">{server.copy === null ? s.noneThere : s.there(formatSize(server.copy.bytes), formatDateTime(server.copy.expires))}</p>
          )}
          <div className="nm-fila">
            {!unfinished && (
              <button type="button" className={BUTTON} disabled={blocked} onClick={() => setMaking('server')}>
                {s.upload}
              </button>
            )}
            {server?.copy ? (
              <>
                <button type="button" className={BUTTON} disabled={blocked} onClick={() => act(api.downloadCopy)}>
                  {s.download}
                </button>
                <button type="button" className={BUTTON} disabled={blocked} onClick={() => setDeleting(server.copy?.upload ?? null)}>
                  {s.delete}
                </button>
              </>
            ) : (
              <button type="button" className={BUTTON} disabled={blocked} aria-busy={busy || undefined} onClick={() => act(async () => setServer(await api.getServerCopy()))}>
                {busy ? s.checking : s.check}
              </button>
            )}
          </div>
        </div>
      )}
      {making !== null && <NewCopy target={making} run={run} onClose={closeMaking} onStarted={onChanged} />}
      {deleting !== null && (
        <Confirm
          title={s.deleteTitle}
          yes={s.delete}
          no={s.cancel}
          onNo={closeDeleting}
          onYes={() => {
            closeDeleting();
            act(async () => {
              await api.deleteServerCopy(deleting);
              setServer(null);
            });
          }}
        >
          <p>{s.deleteText}</p>
        </Confirm>
      )}
    </>
  );
}

/** What a new copy carries, with the size of each choice, before it is made. On the server, what does not fit cannot
 *  be chosen, and it says what to do instead. */
function NewCopy({ target, run, onClose, onStarted }: { target: Target; run: Run; onClose: () => void; onStarted: () => Promise<void> }) {
  const [size, setSize] = useState<CopySize | null>(null);
  const [server, setServer] = useState<ServerCopyView | null>(null);
  const [attachments, setAttachments] = useState<boolean | null>(null);
  const { error, run: load } = useAction();
  useEffect(() => {
    let cancelled = false;
    void load(async () => {
      const [measured, there] = await Promise.all([api.copySize(), target === 'server' ? api.getServerCopy() : null]);
      if (cancelled) return;
      setServer(there);
      setSize(measured);
    });
    return () => {
      cancelled = true;
    };
  }, [load, target]);
  const s = t().settings.copies;
  const choice = size && copyChoice(size, target === 'server' ? (server?.maxBytes ?? null) : null);
  const whole = attachments ?? choice?.whole ?? true;
  const ready = choice !== null && (whole ? choice.whole : choice.short);
  function start() {
    if (!ready) return;
    onClose();
    void run(async () => {
      if (target === 'file') await api.exportCopy(whole);
      else await api.uploadCopy(whole);
      await onStarted();
    });
  }
  const footer = (
    <>
      <button type="button" className="button button-medium button-solid-weak nm-btn" onClick={onClose}>
        {s.cancel}
      </button>
      <button type="button" className="button button-medium button-solid-norm nm-btn" disabled={!ready} onClick={start}>
        {target === 'file' ? s.export : s.upload}
      </button>
    </>
  );
  return (
    <Dialogo title={target === 'file' ? s.makeFile : s.makeServer} footer={footer} onClose={onClose}>
      <ErrorAviso message={error} />
      {size === null && error === null && <Progreso stage={s.measuring} />}
      {size !== null && choice !== null && (
        <>
          <fieldset className="nm-ajuste">
            <legend className="nm-campo__label">{s.choose}</legend>
            <div className="nm-elecciones">
              {([true, false] as const).map((withThem) => (
                <label key={String(withThem)} className={classes('nm-eleccion', whole === withThem && 'nm-eleccion--activa')}>
                  <input
                    type="radio"
                    name="adjuntos"
                    checked={whole === withThem}
                    disabled={withThem ? !choice.whole : !choice.short}
                    onChange={() => setAttachments(withThem)}
                  />
                  <span className="nm-eleccion__cuerpo">
                    <span className="nm-eleccion__titulo">{withThem ? s.whole(formatSize(size.whole)) : s.short(formatSize(size.withoutAttachments))}</span>
                  </span>
                </label>
              ))}
            </div>
          </fieldset>
          <p className="nm-pista">{s.shortNote}</p>
          {choice.note !== null && (
            <Aviso tone="atencion">
              <p>{choice.note}</p>
            </Aviso>
          )}
          {server?.copy && <p>{s.replaces}</p>}
        </>
      )}
    </Dialogo>
  );
}
