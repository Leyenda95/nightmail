// A single listener for the Tauri `nightmail` event (payload `AppEvent`).
import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { api } from './api.ts';
import type { AppEvent } from './bindings/AppEvent.ts';
import type { BusyKind } from './bindings/BusyKind.ts';
import type { OrchError } from './bindings/OrchError.ts';
import type { Progress } from './bindings/Progress.ts';
import type { RecoveryReport } from './bindings/RecoveryReport.ts';
import type { ResumeReport } from './bindings/ResumeReport.ts';
import type { TorView } from './bindings/TorView.ts';
import type { WalletView } from './bindings/WalletView.ts';
import { afterSync } from './newMail.ts';
import { leaveSignedOut } from './signedOut.ts';
import { IDLE_PASS, nextPass, withoutResume, type PassStep, type ResumePass } from './pending.ts';

export interface CoreState {
  /** Latest progress stage per operation. */
  progress: Record<number, Progress>;
  /** Rises with each `synced` and `addressesChanged`, and with a `resumed` that finished something: used to refresh the
   *  inbox, the archive, the addresses and the plan. */
  syncTick: number;
  /** Rises with each `pendingChanged` (a half-done slot starts or stops running): re-reads "En proceso". */
  pendingTick: number;
  /** Rises with each `pairing` (a new device of the profile asked and this one answered, or how it goes changed):
   *  the pairing dialog reads the devices again. */
  pairingTick: number;
  /** The wallet sync the core starts by itself when the session opens, while it runs (`null`: none running). */
  walletSync: WalletSync | null;
  /** The balance that sync read when it finished well (`null`: none yet in this session): the wallet card shows it by
   *  itself, without a button. */
  walletRead: WalletView | null;
  resume: ResumeReport | null;
  resumeError: OrchError | null;
  /** Whether a `resume` pass is running (requested or in the background): the notice and the rows say the same. */
  resumePass: ResumePass;
  /** A pending recovery retried on unlock and completed. */
  recovered: RecoveryReport | null;
  recoverFailed: OrchError | null;
  /** Exit was postponed until what keeps the app busy finishes: a wallet operation, or what had not gone out yet,
   *  going now after «Enviar ahora y cerrar» (`sending`). */
  exitDeferred: BusyKind | null;
  /** The question "close anyway?" for the last postponed exit (`ExitDialog`), until it is answered: what keeps the
   *  app busy, or `sending` when something has not gone out yet. */
  exitAsk: BusyKind | null;
  /** New messages that arrived in the session, without backlog (`newMail.ts`): the new-mail notice comes from here. */
  mailArrived: number;
  /** Where Tor is, for the open profile: read on mounting (`api.torStatus`, also after switching profile) and then
   *  from each `tor` event (`null`: not known yet). Shown by `TorNotice` and the status panel (`tor.ts`). */
  tor: TorView | null;
  /** A server asked for proof of work and this computer has been solving it for over 2 s: the notice says the server
   *  is very busy and the computer is working (`pow` events; the core tells the end too). */
  powSolving: boolean;
}

export interface CoreEvents extends CoreState {
  /** Retries everything pending now (`resume_now`). The result arrives as an event; meanwhile `resumePass`
   *  is running. Throws if the request does not reach the core. */
  retryResume: () => Promise<void>;
  /** Hides the question "close anyway?" ("Seguir esperando", the X in the corner or Esc). For a wallet operation the app
   *  still closes when it ends; with something not gone out yet the app stays open. */
  dismissExitAsk: () => void;
  /** «Enviar ahora y cerrar» was pressed: the question goes and the strip says it closes on its own when done. */
  sendingBeforeExit: () => void;
  /** «Enviar ahora y cerrar» did not reach the core: the question goes and so does the strip, the app stays open. */
  sendingBeforeExitFailed: () => void;
}

/** The background wallet sync: its percentage once the core knows it. */
export interface WalletSync {
  readonly percent: number | null;
}

export const INITIAL: CoreState = {
  progress: {},
  syncTick: 0,
  pendingTick: 0,
  pairingTick: 0,
  walletSync: null,
  walletRead: null,
  resume: null,
  resumeError: null,
  resumePass: IDLE_PASS,
  recovered: null,
  recoverFailed: null,
  exitDeferred: null,
  exitAsk: null,
  mailArrived: 0,
  tor: null,
  powSolving: false,
};

const step = (state: CoreState, s: PassStep): CoreState => ({ ...state, resumePass: nextPass(state.resumePass, s) });

export function reduce(state: CoreState, ev: AppEvent): CoreState {
  switch (ev.kind) {
    case 'progress':
      return { ...state, progress: { ...state.progress, [ev.event.op]: ev.event.progress } };
    case 'synced':
      return { ...state, syncTick: state.syncTick + 1, mailArrived: afterSync(state.mailArrived, ev.report) };
    case 'resumeStarted':
      return step(state, 'started');
    case 'resumed':
      return {
        ...step(state, 'finished'),
        resume: ev.report,
        resumeError: null,
        // An address finished or a plan found: the lists and the quota are read again, as with `addressesChanged`.
        syncTick: state.syncTick + (ev.report.addresses > 0 || ev.report.bonosIncluded > 0 ? 1 : 0),
      };
    case 'resumeFailed':
      return { ...step(state, 'finished'), resumeError: ev.error };
    case 'recovered':
      return { ...state, recovered: ev.report, recoverFailed: null };
    case 'recoverFailed':
      return { ...state, recoverFailed: ev.error };
    case 'exitDeferred':
      // Something not gone out yet is only a question: nothing closes until the user chooses (`sendingBeforeExit`).
      // Closed again while it is already going: nothing to ask.
      if (ev.busy === 'sending') return state.exitDeferred === 'sending' ? state : { ...state, exitAsk: ev.busy };
      return { ...state, exitDeferred: ev.busy, exitAsk: ev.busy };
    case 'pendingChanged':
      return { ...state, pendingTick: state.pendingTick + 1 };
    case 'pairing':
      return { ...state, pairingTick: state.pairingTick + 1 };
    case 'walletBackgroundSync':
      return { ...state, walletSync: { percent: ev.percent } };
    case 'walletBackgroundSyncEnded':
      return { ...state, walletSync: null };
    case 'walletBackgroundSynced':
      return { ...state, walletRead: ev.wallet };
    case 'keyAlarm':
    case 'addressesChanged':
      // They re-read the inbox and the plan, as with a sync round.
      return { ...state, syncTick: state.syncTick + 1 };
    case 'tor':
      return { ...state, tor: ev.tor };
    case 'pow':
      return { ...state, powSolving: ev.solving };
    case 'locked':
      // Handled by `useCoreEvents`'s `onLocked`: nothing to keep here.
      return state;
    case 'signedOut':
      // Handled by `leaveSignedOut` (`signedOut.ts`): the whole UI starts again without this profile.
      return state;
    case 'passkey':
      // Only for the screen with the code (`PasskeyCode.tsx`), which listens by itself.
      return state;
  }
}

/** What locking forgets (`clearSession`): the `resume` notice and the background wallet sync (and the balance it read). */
export function withoutSession(state: CoreState): CoreState {
  return { ...withoutResume(state), walletSync: null, walletRead: null };
}

/** The Tor state read on mounting (`api.torStatus`): it only fills in what no `tor` event has said yet, since an event
 *  that arrived first is newer than the answer. */
export function withTorRead(state: CoreState, tor: TorView): CoreState {
  return state.tor === null ? { ...state, tor } : state;
}

/** The events, and `clearSession` to forget on locking what belonged to that session: the `resume` notice and the
 *  background wallet sync (its task stops with the session, so its end never arrives). */
/** `onLocked`: the core locked the profile by itself (the computer slept, or its clock went back: `locked` events),
 *  and the app goes to the lock screen as after «Bloquear». */
/** «Enviar ahora y cerrar» pressed: no question, and the strip that says the app closes on its own. */
export const sendingBeforeExit = (state: CoreState): CoreState => ({ ...state, exitAsk: null, exitDeferred: 'sending' });

/** «Enviar ahora y cerrar» did not reach the core: nothing will close the app, so the strip goes too. A wallet
 *  operation that put the exit off meanwhile keeps its own strip. */
export const sendingBeforeExitFailed = (state: CoreState): CoreState => ({
  ...state,
  exitAsk: null,
  exitDeferred: state.exitDeferred === 'sending' ? null : state.exitDeferred,
});

export function useCoreEvents(onLocked: () => void = () => undefined): CoreEvents & { clearSession: () => void } {
  const [state, setState] = useState<CoreState>(INITIAL);
  const lockedNow = useRef(onLocked);
  useEffect(() => {
    lockedNow.current = onLocked;
  }, [onLocked]);
  const clearSession = useCallback(() => setState(withoutSession), []);
  const dismissExitAsk = useCallback(() => setState((s) => ({ ...s, exitAsk: null })), []);
  const sendingNow = useCallback(() => setState(sendingBeforeExit), []);
  const sendingNowFailed = useCallback(() => setState(sendingBeforeExitFailed), []);
  const retryResume = useCallback(async () => {
    setState((s) => step(s, 'asked'));
    try {
      await api.resumeNow();
    } catch (e) {
      // With no session there will be no pass: it does not stay at "Reintentando...". The error remains for whoever shows it.
      setState((s) => step(s, 'askFailed'));
      throw e;
    }
  }, []);
  useEffect(() => {
    const unlisten = listen<AppEvent>('nightmail', (e) => {
      if (e.payload.kind === 'locked') lockedNow.current();
      if (e.payload.kind === 'signedOut') void leaveSignedOut();
      setState((s) => reduce(s, e.payload));
    });
    // Tor is only told on change: this mount (startup, or another profile opened) reads where it is now, once the
    // listener is in place so no change falls in between.
    void unlisten
      .then(() => api.torStatus())
      .then(
        (tor) => setState((s) => withTorRead(s, tor)),
        () => undefined,
      );
    return () => {
      void unlisten.then((f) => f());
    };
  }, []);
  return { ...state, retryResume, dismissExitAsk, sendingBeforeExit: sendingNow, sendingBeforeExitFailed: sendingNowFailed, clearSession };
}
