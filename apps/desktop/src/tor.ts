// Pure rules of what the person sees about Tor (`crate::tor` in the core): the notice over the mail (`TorNotice`), the
// Tor part of the status panel and what Tor adds to its summary dot (`serviceLine`), and the notice's own state
// changes. No React, so they can be tested with `node --test`.
//
// Tor is always on and nothing goes out without it. While it connects, the notice says so with its percentage. If it
// fails, takes longer than `TOR_SLOW_MS`, or could not start at all, the notice offers "Conectar sin Tor esta vez"
// (after a warning): only the open profile, and only until Tor connects, then that profile goes back to Tor by itself
// (the core forgets the choice). If Tor could not start, that is the next time NightMail opens. When Tor's last attempt
// failed, the notice also offers "Reintentar ahora", which starts the next attempt without waiting. The local test
// network shows the same "Conectando a Tor…", but if Tor does not connect it only says that its servers, on this
// computer, do not need Tor: no button (its traffic never goes through Tor anyway).
import type { TorView } from './bindings/TorView.ts';
import { formatPercent } from './format.ts';
import { t } from './i18n/index.ts';
import type { StatusLineView } from './sidebar.ts';

/** How long Tor may be connecting before the notice offers to go without it. A cold start takes a few seconds. */
export const TOR_SLOW_MS = 30_000;

/** Why Tor is not there: it is taking long, its last attempt failed (it tries again by itself), it could not start at
 *  all (it will not try again while the app runs) or it is stopped (the app is closing). */
export type StuckReason = 'slow' | 'failed' | 'unavailable' | 'stopped';

/** The notice over the mail: connecting (with its percentage), unable to connect (`local`: on the local test network,
 *  which keeps working without Tor), or this profile is without Tor by its choice (`untilReopen`: Tor could not start,
 *  so it only tries again the next time NightMail opens). */
export type TorNotice =
  | { kind: 'connecting'; percent: number }
  | { kind: 'stuck'; reason: StuckReason; local: boolean }
  | { kind: 'withoutTor'; untilReopen: boolean };

/** Which notice shows (`null`: none): nothing while Tor is ready or nothing is known yet. `slow`: Tor has not been
 *  ready for `TOR_SLOW_MS` (`slowWaitLeft`). Only connecting waits for it: a failure or a Tor that could not start is
 *  stuck at once. */
export function torNotice(view: TorView | null, slow: boolean): TorNotice | null {
  if (view === null || view.status.state === 'ready') return null;
  if (view.withoutTor) return { kind: 'withoutTor', untilReopen: view.status.state === 'unavailable' };
  const state = view.status.state;
  if (state === 'connecting' && !slow) return { kind: 'connecting', percent: view.status.percent };
  return { kind: 'stuck', reason: state === 'connecting' ? 'slow' : state, local: view.localDirect };
}

/** Whether the notice offers "Conectar sin Tor esta vez": only when stuck (also when Tor could not start, where it is
 *  the only way out), never on the local network (nothing there needs it) and never while Tor is stopped (the app is
 *  closing). */
export function offersWithoutTor(notice: TorNotice | null): boolean {
  return notice?.kind === 'stuck' && !notice.local && notice.reason !== 'stopped';
}

/** Whether the notice offers "Reintentar ahora": only when Tor's last attempt failed (it waits before the next one,
 *  and this starts it now), never on the local network. Not when Tor could not start: nothing would try again. */
export function offersTorRetry(notice: TorNotice | null): boolean {
  return notice?.kind === 'stuck' && !notice.local && notice.reason === 'failed';
}

/** Where Tor is, for the wait: not known yet (nothing heard), ready, or not ready. */
export type TorPhase = 'unknown' | 'ready' | 'notReady';

export function torPhase(view: TorView | null): TorPhase {
  return view === null ? 'unknown' : view.status.state === 'ready' ? 'ready' : 'notReady';
}

/** Since when Tor has not been ready, after seeing `phase` at `now`: forgotten only once Tor is ready, never because
 *  the state is not known yet (a profile switch mounts the screens again with nothing known). */
export function nextNotReadySince(prev: number | null, phase: TorPhase, now: number): number | null {
  if (phase === 'unknown') return prev;
  if (phase === 'ready') return null;
  return prev ?? now;
}

/** How long is left, at `now`, of the `TOR_SLOW_MS` wait started at `since` (0: it ran out). */
export function slowWaitLeft(since: number, now: number): number {
  return Math.max(0, since + TOR_SLOW_MS - now);
}

/** Whether the wait started at `since` (`null`: not counting) has already run out at `now`. Lets a screen that mounts
 *  late show the stuck notice from its first frame, not "Conectando…" for one frame first. */
export function slowWaitRanOut(since: number | null, now: number): boolean {
  return since !== null && slowWaitLeft(since, now) === 0;
}

/** The notice's own state: which notice it belongs to, whether the warning is open and the last error of the choice. */
export interface TorUi {
  kind: TorNotice['kind'] | null;
  asking: boolean;
  failure: unknown;
}

export const TOR_UI_IDLE: TorUi = { kind: null, asking: false, failure: null };

/** A new notice starts clean: an open warning or an old error belong to the notice they were seen in, never to a later
 *  one (Tor lost again, connecting again). */
export function torUiFor(prev: TorUi, notice: TorNotice | null): TorUi {
  const kind = notice?.kind ?? null;
  return kind === prev.kind ? prev : { kind, asking: false, failure: null };
}

/** Whether the warning shows: asked for, and only while the notice still offers the choice. */
export function showsTorConfirm(ui: TorUi, notice: TorNotice | null): boolean {
  return ui.asking && offersWithoutTor(notice);
}

/** The notice's texts: the headline and, for some, a sentence under it. */
export function torNoticeTexts(notice: TorNotice): { title: string; text: string | null } {
  const w = t().status.tor;
  switch (notice.kind) {
    case 'connecting':
      return { title: w.connecting(formatPercent(notice.percent)), text: null };
    case 'stuck': {
      const words = STUCK_TEXTS[notice.reason];
      const title = w[words.title];
      if (notice.local) return { title, text: w.localText };
      return { title, text: w[words.text] };
    }
    case 'withoutTor':
      return { title: w.withoutTorTitle, text: notice.untilReopen ? w.withoutTorUntilReopenText : w.withoutTorText };
  }
}

/** The notice's texts for each reason (a complete table: a new reason does not compile until it gets its texts). */
const STUCK_TEXTS = {
  slow: { title: 'slowTitle', text: 'slowText' },
  failed: { title: 'failedTitle', text: 'failedText' },
  unavailable: { title: 'unavailableTitle', text: 'unavailableText' },
  stopped: { title: 'stoppedTitle', text: 'stoppedText' },
} as const satisfies Record<StuckReason, { title: string; text: string }>;

/** The warning before going without Tor. If Tor could not start, it will not connect while NightMail stays open: the
 *  choice lasts until NightMail closes. */
export function torConfirmTexts(notice: TorNotice | null) {
  const c = t().status.tor.confirm;
  const untilReopen = notice?.kind === 'stuck' && notice.reason === 'unavailable';
  return { title: c.title, body: untilReopen ? c.bodyUntilReopen : c.body, yes: c.yes, no: c.no };
}

/** Tor's own state, as a word with its colour. */
function connectionLine(view: TorView | null): StatusLineView {
  const w = t().status.tor.words;
  switch (view?.status.state) {
    case 'ready':
      // Ready, but every connection through Tor has failed for want of network for a while (`crate::tor::reach`):
      // only what is shown, nothing else changes (no notice, no button).
      return view.noInternet ? { tone: 'caido', text: w.noInternet } : { tone: 'ok', text: w.connected };
    case 'connecting':
      return { tone: 'espera', text: w.connecting(formatPercent(view.status.percent)) };
    case 'failed':
      return { tone: 'caido', text: w.failed };
    case 'unavailable':
      return { tone: 'caido', text: w.unavailable };
    case 'stopped':
      return { tone: 'caido', text: w.stopped };
    default:
      return { tone: 'espera', text: t().mail.status.checkingDots };
  }
}

/** The Tor part's title in the panel, and what the summary dot hears: the local network does not depend on Tor
 *  (grey, never red), a profile without Tor by its choice is yellow, otherwise Tor's own state (red «sin internet»
 *  when it is ready but nothing gets through it). `slow`: Tor has been connecting for `TOR_SLOW_MS` (the notice
 *  already says nothing goes out): red, as when it failed. */
export function torLine(view: TorView | null, slow = false): StatusLineView {
  const w = t().status.tor.words;
  if (view?.localDirect) return { tone: 'sin', text: w.local };
  if (view?.withoutTor && view.status.state !== 'ready') return { tone: 'aviso', text: w.withoutTor };
  if (slow && view?.status.state === 'connecting') return { tone: 'caido', text: w.slow };
  return connectionLine(view);
}

/** How the open profile goes out now: through Tor, without it by its choice, on this computer (local network), not at
 *  all until Tor is ready, or not at all while Tor cannot start (nothing to wait for). */
function profileLine(view: TorView | null): StatusLineView {
  const w = t().status.tor.words;
  if (view === null) return { tone: 'espera', text: t().mail.status.checkingDots };
  if (view.localDirect) return { tone: 'sin', text: w.local };
  if (view.status.state === 'ready') return { tone: 'ok', text: w.throughTor };
  if (view.withoutTor) return { tone: 'aviso', text: w.withoutTor };
  if (view.status.state === 'unavailable') return { tone: 'caido', text: w.disconnected };
  return { tone: 'espera', text: w.held };
}

/** The rows of the panel's Tor part: the connection as it is, and this profile. */
export function torRows(view: TorView | null): readonly { key: string; label: string; line: StatusLineView }[] {
  const r = t().status.tor.rows;
  return [
    { key: 'connection', label: r.connection, line: connectionLine(view) },
    { key: 'profile', label: r.profile, line: profileLine(view) },
  ];
}

/** Whether the profile goes without Tor by its choice now (Tor not ready). */
export const goesWithoutTor = (view: TorView | null): boolean => view !== null && view.withoutTor && view.status.state !== 'ready';

/** The profile went back to Tor by itself: it went without Tor (`wasWithout`) and Tor is ready now. The notice says so
 *  once, briefly. */
export function backOnTor(wasWithout: boolean, view: TorView | null): boolean {
  return wasWithout && view?.status.state === 'ready';
}

/** What the screen reader hears of the notice, once per change of notice (never the percentage). */
export function torAnnounce(notice: TorNotice | null): string {
  if (notice === null) return '';
  if (notice.kind === 'connecting') return t().status.tor.connectingAnnounce;
  const { title, text } = torNoticeTexts(notice);
  return text === null ? title : `${title} ${text}`;
}
