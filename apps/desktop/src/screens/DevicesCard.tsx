// «Tus equipos» and «Copia del historial», the section «Equipos y copias» of Settings: the profile's devices and passing the
// history to a new one, and the copies of it, in a file or on the server. The work runs in the core, one job at a
// time, whether this page is open or not: here it is started, and its state read again every little while.
//
// Opening the copies card asks the server whether there is a copy there (the pack's own id, on a Tor circuit of its
// own): the user sees it without pressing anything. While this page is open the core also reads the profile's channel
// often (`get_devices`, `ProfileSync::watch`), so that a new device asking for the history gets its code at once. The
// pairing on the device that has the mail is a dialog of its own (PairingDialog.tsx). What each line says: `devices.ts`.
import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { deleteFieldError } from '../accounts.ts';
import { api } from '../api.ts';
import type { CopiesView } from '../bindings/CopiesView.ts';
import type { CopySize } from '../bindings/CopySize.ts';
import type { DevicesView } from '../bindings/DevicesView.ts';
import type { CopyEnd } from '../bindings/CopyEnd.ts';
import type { DeviceView } from '../bindings/DeviceView.ts';
import type { PairingView } from '../bindings/PairingView.ts';
import type { ServerCopyView } from '../bindings/ServerCopyView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { Campo } from '../components/Campo.tsx';
import { Dialogo } from '../components/Dialogo.tsx';
import { Progreso } from '../components/Progreso.tsx';
import { formatDateTime, formatSize } from '../format.ts';
import { t } from '../i18n/index.ts';
import { classes } from '../pieces.ts';
import { ErrorAviso } from './common.tsx';
import { onSubmitWith } from './forms.ts';
import { wrongPasswordShake } from './password.ts';
import { copyChoice, copyEndLines, copyReminder, copyRunLine, lastCopyLine, offersPairing, pairingGoes, pairingLine, spacedCode } from './devices.ts';
import { ActionRow, Group, GroupHead } from './SettingsRows.tsx';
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
export type Act = (fn: () => Promise<unknown>) => void;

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
  const { devices } = t().settings;
  if (state === null) {
    return (
      <Group>
        <GroupHead title={devices.title} text={devices.text} more={devices.more}>
          <ErrorAviso message={loadFailed ? devices.loadFailed : null} />
        </GroupHead>
      </Group>
    );
  }
  return (
    <>
      <Group>
        <GroupHead title={devices.title} text={devices.text} more={devices.more}>
          <ErrorAviso message={loadFailed ? devices.loadFailed : null} />
        </GroupHead>
        <OtherDevices name={state.devices.name} others={state.devices.others} onChanged={read} />
        <Pairing state={state} onChanged={read} />
      </Group>
      <Copies state={state} onChanged={read} />
    </>
  );
}

function OtherDevices({ name, others, onChanged }: { name: string; others: readonly DeviceView[]; onChanged: () => Promise<void> }) {
  // The device to sign out, or `all` for every other one.
  const [asking, setAsking] = useState<DeviceView | 'all' | null>(null);
  const close = useCallback(() => setAsking(null), []);
  const s = t().settings.devices;
  return (
    <div className="nm-ajustes__trozo">
      <ul className="nm-filas">
        <li>
          <div className="nm-filas__principal">
            <div className="nm-filas__dir">{name || s.unnamed}</div>
            <div className="nm-filas__sub">{s.thisDevice}</div>
          </div>
          {others.length > 0 && (
            <button type="button" className="button button-small button-outline-weak nm-btn" onClick={() => setAsking('all')}>
              {s.signOutOthers}
            </button>
          )}
        </li>
        {others.map((device) => {
          const shown = device.name || s.unnamed;
          return (
            <li key={device.id}>
              <div className="nm-filas__principal">
                <div className="nm-filas__dir">{shown}</div>
                <div className="nm-filas__sub">{s.seen(formatDateTime(device.lastSeen))}</div>
              </div>
              <button type="button" className="button button-small button-outline-weak nm-btn" aria-label={s.signOutLabel(shown)} onClick={() => setAsking(device)}>
                {s.signOut}
              </button>
            </li>
          );
        })}
      </ul>
      {others.length === 0 && <p className="nm-pista">{s.none}</p>}
      {asking !== null && (
        <SignOutDialog
          which={asking}
          onClose={close}
          onDone={() => {
            close();
            void onChanged();
          }}
        />
      )}
    </div>
  );
}

/** Signing another device out (or all of them): one sentence that promises no more than it does, and this profile's
 *  password, as deleting the profile asks it. The core checks it as unlocking does and then asks once
 *  more with the system's own dialog. The action goes on the left; the password leaves React
 *  state as soon as it is sent. */
function SignOutDialog({ which, onClose, onDone }: { which: DeviceView | 'all'; onClose: () => void; onDone: () => void }) {
  const [password, setPassword] = useState('');
  const [empty, setEmpty] = useState(false);
  const { busy, error, code, failures, run } = useAction();
  const formId = useId();
  const s = t().settings.devices;
  const all = which === 'all';
  async function submit() {
    if (busy) return;
    if (password === '') {
      setEmpty(true);
      return;
    }
    setEmpty(false);
    const typed = password;
    setPassword('');
    const done = await run(async () => {
      if (all) await api.forgetOtherDevices(typed);
      else await api.forgetDevice(which.id, typed);
      return true;
    });
    if (done) onDone();
  }
  const fieldError = deleteFieldError(empty, code, error);
  return (
    <Dialogo
      title={all ? s.signOutOthersTitle : s.signOutTitle(which.name || s.unnamed)}
      size="s"
      onClose={onClose}
      locked={busy}
      footer={
        <>
          <button type="submit" form={formId} className="button button-medium button-solid-danger nm-btn" aria-busy={busy || undefined}>
            {busy ? s.signOutBusy : all ? s.signOutOthersYes : s.signOut}
          </button>
          <button type="button" className="button button-medium button-solid-weak nm-btn" disabled={busy} onClick={onClose}>
            {s.cancel}
          </button>
        </>
      }
    >
      <form id={formId} className="nm-pila nm-pila--l" onSubmit={onSubmitWith(() => void submit())}>
        <p>{all ? s.signOutOthersText : s.signOutText}</p>
        <Campo
          label={t().onboarding.deleteProfile.password}
          type="password"
          value={password}
          onChange={(v) => {
            setPassword(v);
            setEmpty(false);
          }}
          error={fieldError}
          shake={wrongPasswordShake(code, failures)}
          autoFocus
        />
      </form>
      <ErrorAviso message={fieldError ? null : error} />
    </Dialogo>
  );
}

/** A destructive question: focus on the harmless button, which comes first unless `yesFirst` (signing out: the action on the
 *  left). */
function Confirm({ title, yes, no, onYes, onNo, yesFirst = false, children }: { title: string; yes: string; no: string; onYes: () => void; onNo: () => void; yesFirst?: boolean; children?: React.ReactNode }) {
  const noButton = (
    <button type="button" className="button button-medium button-solid-weak nm-btn" autoFocus={yesFirst} onClick={onNo}>
      {no}
    </button>
  );
  const yesButton = (
    <button type="button" className="button button-medium button-solid-danger nm-btn" onClick={onYes}>
      {yes}
    </button>
  );
  const footer = yesFirst ? (
    <>
      {yesButton}
      {noButton}
    </>
  ) : (
    <>
      {noButton}
      {yesButton}
    </>
  );
  return (
    <Dialogo title={title} size="s" footer={footer} onClose={onNo} described={children !== undefined}>
      {children}
    </Dialogo>
  );
}

/** Passing the history to a new device, from the new one: one button, then the code to compare and how it goes. The
 *  device that has the mail answers by itself and shows its side in a dialog (PairingDialog.tsx). */
function Pairing({ state, onChanged }: { state: State; onChanged: () => Promise<void> }) {
  const { error, run } = useAction();
  const s = t().settings.devices.pair;
  const { running } = state.copies;
  // The other side of a pairing: its dialog says it.
  const pairing = state.devices.pairing?.role === 'new' ? state.devices.pairing : null;
  const act: Act = (fn) => {
    void run(async () => {
      await fn();
      await onChanged();
    });
  };
  const line = pairing && pairingLine(pairing);
  const own = running !== null && running.task === 'pairFetch' ? copyRunLine(running) : null;
  // Not on a device that evidently is not the new one: nothing in its place.
  if (pairing === null && !offersPairing(state.devices)) return null;
  return (
    <ActionRow
      name={s.title}
      level={3}
      text={pairing === null ? s.text : undefined}
      more={s.more}
      control={
        pairing === null && (
          <button type="button" className={BUTTON} disabled={state.devices.pairing !== null && pairingGoes(state.devices.pairing)} onClick={() => act(() => api.startPairing('new'))}>
            {s.isNew}
          </button>
        )
      }
    >
      {pairing !== null && line !== null && <PairingState pairing={pairing} line={line} own={own} last={state.copies.last} onAct={act} inCard />}
      <ErrorAviso message={error} />
    </ActionRow>
  );
}

/** How a pairing goes, on either device: the code and its two buttons, the progress, or how it ended. In the dialog
 *  (`inCard` false) the end has its «Cerrar» button. In the new device's card it is a notice, as the other results in
 *  Settings: a plain success goes by itself, and one with something to read or do stays with its «X». Either way,
 *  closing it closes the pairing, and the card offers to start one again. */
export function PairingState({ pairing, line, own, last, onAct, inCard = false }: { pairing: PairingView; line: string; own: string | null; last: CopyEnd | null; onAct: Act; inCard?: boolean }) {
  const s = t().settings.devices.pair;
  const going = pairingGoes(pairing);
  const done = pairing.phase === 'done';
  const leftOut = done && last?.task === 'pairFetch' && last.noAddress > 0 ? last.noAddress : 0;
  const close = () => onAct(api.cancelPairing);
  const ends = inCard && !going;
  // The dialog appears by itself, over whatever the user is doing: the focus goes to the harmless button, never to
  // «Coinciden», both on opening (`Dialogo`, `data-foco-inicial`) and when the code arrives with it already open.
  const harmless = useRef<HTMLButtonElement>(null);
  const comparing = pairing.phase === 'compare';
  useEffect(() => {
    if (comparing && !inCard) harmless.current?.focus();
  }, [comparing, inCard]);
  return (
    <>
      {going && pairing.phase !== 'compare' && <Progreso stage={own ?? line} note={pairing.phase === 'copying' ? (own === null ? s.keepOpen : line) : undefined} />}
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
        <Aviso
          tone={done && leftOut === 0 ? 'exito' : 'atencion'}
          autoHide={ends && done && leftOut === 0 ? close : undefined}
          dismiss={ends && !(done && leftOut === 0) ? { label: s.dismiss, onDismiss: close } : undefined}
        >
          <p>{line}</p>
          {leftOut > 0 && <p>{t().settings.copies.noAddress(leftOut)}</p>}
        </Aviso>
      )}
      {!ends && (
        <div className="nm-fila">
          {pairing.phase === 'compare' && (
            <button type="button" className={BUTTON} onClick={() => onAct(api.confirmPairing)}>
              {s.same}
            </button>
          )}
          <button ref={harmless} type="button" className={BUTTON} data-foco-inicial={inCard ? undefined : ''} onClick={close}>
            {pairing.phase === 'compare' ? s.different : going ? s.cancel : s.close}
          </button>
        </div>
      )}
    </>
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
  const [serverFailed, setServerFailed] = useState(false);
  // What the server has: asked on opening and again each time a job that changes it ends (and not during a pairing,
  // whose copy only the other device can open).
  const changesServer = running !== null && running.task !== 'export' && running.task !== 'import';
  const pairs = running?.task === 'pairSend' || running?.task === 'pairFetch' || pairingGoes(state.devices.pairing);
  const ask = !changesServer && !pairs;
  useEffect(() => {
    if (!ask) {
      setServer(null);
      return;
    }
    let live = true;
    api.getServerCopy().then(
      (there) => {
        if (!live) return;
        setServer(there);
        setServerFailed(false);
      },
      () => live && setServerFailed(true),
    );
    return () => {
      live = false;
    };
  }, [ask]);
  const reminder = copyReminder(state.copies);
  const end = running === null ? copyEndLines(last) : null;
  const blocked = busy || running !== null;
  return (
    <Group>
      <GroupHead title={s.title} text={s.text} more={s.more}>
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
      </GroupHead>
      <ActionRow
        name={s.fileTitle}
        level={3}
        text={s.fileText}
        control={
          <>
            <button type="button" className={BUTTON} disabled={blocked} onClick={() => setMaking('file')}>
              {s.export}
            </button>
            <button type="button" className={BUTTON} disabled={blocked} onClick={() => act(api.importCopy)}>
              {s.import}
            </button>
          </>
        }
      />
      <ActionRow
        name={s.serverTitle}
        level={3}
        text={s.serverText}
        more={s.serverMore}
        state={
          <>
            {ask && <ServerCopyLine server={server} failed={serverFailed} />}
            {unfinished && running === null && <p className="nm-pista">{s.unfinished}</p>}
          </>
        }
        control={
          <>
            {unfinished ? (
              running === null && (
                <>
                  {/* What it carries was chosen when it was made: the core goes on with that same copy. */}
                  <button type="button" className={BUTTON} disabled={blocked} onClick={() => act(() => api.uploadCopy(true))}>
                    {s.goOn}
                  </button>
                  <button type="button" className={BUTTON} disabled={blocked} onClick={() => act(api.forgetCopyUpload)}>
                    {s.discard}
                  </button>
                </>
              )
            ) : (
              <button type="button" className={BUTTON} disabled={blocked} onClick={() => setMaking('server')}>
                {s.upload}
              </button>
            )}
            {server?.copy && (
              <>
                <button type="button" className={BUTTON} disabled={blocked} onClick={() => act(api.downloadCopy)}>
                  {s.download}
                </button>
                <button type="button" className={BUTTON} disabled={blocked} onClick={() => setDeleting(server.copy?.upload ?? null)}>
                  {s.delete}
                </button>
              </>
            )}
          </>
        }
      />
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
              setServer((was) => was && { ...was, copy: null });
            });
          }}
        >
          <p>{s.deleteText}</p>
        </Confirm>
      )}
    </Group>
  );
}

/** Whether there is a copy on the server: grey without one, green with one and since when. */
function ServerCopyLine({ server, failed }: { server: ServerCopyView | null; failed: boolean }) {
  const s = t().settings.copies;
  if (server === null) return <p className="nm-pista" role="status">{failed ? s.serverFailed : s.asking}</p>;
  if (server.copy === null) {
    return (
      <p className="nm-pista nm-fila" role="status">
        <span className="nm-punto" aria-hidden="true" />
        {s.serverNone}
      </p>
    );
  }
  return (
    <div role="status">
      <p className="nm-campo__ok">
        <span className="nm-punto nm-punto--ok" aria-hidden="true" />
        {s.serverSince(formatDateTime(server.copy.since))}
      </p>
      <p className="nm-pista">{s.serverUntil(formatSize(server.copy.bytes), formatDateTime(server.copy.expires))}</p>
    </div>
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
