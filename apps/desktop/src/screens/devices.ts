// What the «Tus equipos» and «Copia del historial» cards say (DevicesCard.tsx), from what the core answers
// (`get_copies`, `get_devices`, `copy_size`, `get_server_copy`).
import type { CopiesView } from '../bindings/CopiesView.ts';
import type { CopyEnd } from '../bindings/CopyEnd.ts';
import type { CopyRun } from '../bindings/CopyRun.ts';
import type { CopySize } from '../bindings/CopySize.ts';
import type { PairingView } from '../bindings/PairingView.ts';
import { describeError } from '../errors.ts';
import { formatPercent, formatSize } from '../format.ts';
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

/** How a job ended: its tone and its sentences. One the user stopped says nothing. A pairing's goes in its own card. */
export function copyEndLines(end: CopyEnd | null): { tone: 'exito' | 'atencion' | 'error'; lines: string[] } | null {
  if (end === null || end.task === 'pairSend') return null;
  const s = t().settings.copies;
  if (end.error !== null) {
    return end.error.code === 'copyStopped' || end.task === 'pairFetch' ? null : { tone: 'error', lines: [describeError(end.error)] };
  }
  if (end.task === 'export') return { tone: 'exito', lines: [s.exported] };
  if (end.task === 'upload') return { tone: 'exito', lines: [s.uploaded] };
  const lines = [s.joined(end.added)];
  return end.noAddress > 0 ? { tone: 'atencion', lines: [...lines, s.noAddress(end.noAddress)] } : { tone: 'exito', lines };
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

/** What the pairing needs now. `sent`: this device's history is already on the server. */
export function pairingLine(pairing: PairingView, sent: boolean): string {
  const s = t().settings.devices.pair;
  const isNew = pairing.role === 'new';
  switch (pairing.phase) {
    case 'waiting':
      return isNew ? s.waitingNew : s.waitingOld;
    case 'compare':
      return s.compare;
    case 'copying':
      return isNew ? s.copyingNew : sent ? s.waitingArrival : s.copyingOld;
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
