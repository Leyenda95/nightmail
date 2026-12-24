// What the «Tus equipos» and «Copia del historial» cards say (DevicesCard.tsx), from what the core answers
// (`get_copies`, `get_devices`, `copy_size`, `get_server_copy`).
import type { CopiesView } from '../bindings/CopiesView.ts';
import type { CopyEnd } from '../bindings/CopyEnd.ts';
import type { CopyRun } from '../bindings/CopyRun.ts';
import type { CopySize } from '../bindings/CopySize.ts';
import type { DevicesView } from '../bindings/DevicesView.ts';
import type { PairingView } from '../bindings/PairingView.ts';
import { describeError } from '../errors.ts';
import { formatDateTime, formatPercent, formatSize } from '../format.ts';
import { t } from '../i18n/index.ts';

const DAY_SECS = 24 * 3600;

/** "Última copia: hace 3 días." `now` in Unix seconds; a copy dated later than now (the clock was moved) is of today. */
export function lastCopyLine(last: CopiesView['lastCopy'], now: number): string {
  const s = t().settings.copies;
  if (last === null) return s.never;
  const days = Math.max(0, Math.floor((now - last.at) / DAY_SECS));
  return days === 0 ? s.today : s.daysAgo(days);
}

/** What the reminder says, or `null` without one. */
export function copyReminder(copies: CopiesView | null): string | null {
  if (!copies?.remind) return null;
  const s = t().settings.copies;
  return copies.lastCopy === null ? s.remindNever : s.remindOld;
}

const sends = (run: CopyRun): boolean => run.task === 'upload' || run.task === 'pairSend';

/** The job under way: with no chunks yet it is being written; with all of them down, joined with what is here. */
export function copyRunLine(run: CopyRun): string {
  const s = t().settings.copies;
  if (run.total === 0) return s.running[run.task];
  if (!sends(run) && run.done >= run.total) return s.joining;
  const percent = formatPercent(Math.floor((run.done / run.total) * 100));
  return sends(run) ? s.uploading(percent) : s.downloading(percent);
}

/** How a job ended: its tone and its sentences. One the user stopped says nothing. A pairing's, on either device, goes
 *  only in its own card: the history that came from another device is no copy restored here. */
export function copyEndLines(end: CopyEnd | null): { tone: 'exito' | 'atencion' | 'error'; lines: string[] } | null {
  if (end === null || end.task === 'pairSend' || end.task === 'pairFetch') return null;
  const s = t().settings.copies;
  if (end.error !== null) {
    return end.error.code === 'copyStopped' ? null : { tone: 'error', lines: [describeError(end.error)] };
  }
  if (end.task === 'export') return { tone: 'exito', lines: [s.exported] };
  if (end.task === 'upload') return { tone: 'exito', lines: [s.uploaded] };
  // When the copy was made, as sealed in it: an old one given for a new one is seen here.
  const made = end.madeAt === null ? [] : [s.joinedMade(formatDateTime(end.madeAt))];
  const lines = [s.joined(end.added)];
  return end.noAddress > 0
    ? { tone: 'atencion', lines: [...lines, s.noAddress(end.noAddress), ...made] }
    : { tone: 'exito', lines: [...lines, ...made] };
}

export interface CopyChoice {
  /** Whether the copy can carry the attachments, and whether it can be made at all. */
  readonly whole: boolean;
  readonly short: boolean;
  /** Why not. */
  readonly note: string | null;
}

/** What fits: everything in a file (`max` `null`), up to its maximum on the server. */
export function copyChoice(size: CopySize, max: number | null): CopyChoice {
  if (max === null || size.whole <= max) return { whole: true, short: true, note: null };
  const s = t().settings.copies;
  const short = size.withoutAttachments <= max;
  return { whole: false, short, note: (short ? s.tooLarge : s.tooLargeBoth)(formatSize(max)) };
}

/** Whether a pairing is still going: until then its card offers to cancel, and after, to close. */
export const pairingGoes = (pairing: PairingView | null): boolean =>
  pairing !== null && ['waiting', 'compare', 'copying'].includes(pairing.phase);

/** Whether «Este es el equipo nuevo» is offered: only on a device with another one of the profile listed and no
 *  history of its own yet (`ownHistory`, the core decides). Anywhere else it is not there at all. */
export const offersPairing = (devices: Pick<DevicesView, 'others' | 'ownHistory'>): boolean => devices.others.length > 0 && !devices.ownHistory;

/** What the pairing needs now. After «Coinciden» here, each device says whether the other one confirmed too, and the
 *  one that has the mail whether the history is on the server yet: the core says both (`peerConfirmed`, `uploaded`). */
export function pairingLine(pairing: PairingView): string {
  const s = t().settings.devices.pair;
  const isNew = pairing.role === 'new';
  switch (pairing.phase) {
    case 'waiting':
      return s.waitingNew;
    case 'compare':
      return s.compare;
    case 'copying':
      if (isNew) return !pairing.peerConfirmed ? s.waitingConfirm : pairing.uploaded ? s.fetching : s.waitingUpload;
      if (!pairing.uploaded) return s.uploading;
      return pairing.peerConfirmed ? s.uploadedArrival : s.uploadedWaiting;
    case 'done':
      return isNew ? s.doneNew : s.doneOld;
    case 'cancelled':
      return s.cancelled;
    case 'failed':
      return s.failed;
  }
}

/** "482913" as it is read aloud and compared: "482 913". */
export const spacedCode = (code: string): string => `${code.slice(0, 3)} ${code.slice(3)}`;
