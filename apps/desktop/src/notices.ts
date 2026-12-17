// Text of the global notice "no se ha podido terminar lo pendiente", with no DOM. The notice carries its own button:
// each error tells "what happened" (`errorParts().what`) and, if the notice's button does not fix it, what to do.
import { errorParts } from './errors.ts';
import { t } from './i18n/index.ts';
import { resumeNotice } from './pending.ts';
import type { KeyAlarmView } from './bindings/KeyAlarmView.ts';
import type { LostAddressView } from './bindings/LostAddressView.ts';
import type { OrchError } from './bindings/OrchError.ts';
import type { ResumeReport } from './bindings/ResumeReport.ts';
import type { ServerHealth } from './bindings/ServerHealth.ts';
import type { SlotId } from './bindings/SlotId.ts';
import type { SlotFailure } from './bindings/SlotFailure.ts';

/** Notice headline. */
export const resumeTitle = (): string => t().status.notices.title;
/** Headline while a pass is running. */
export const resumeBusy = (): string => t().status.notices.busy;
/** The notice's button: the same source as the texts that name it (`serverDownText`, `serverBackText`). */
export const retryNowButton = (): string => t().status.notices.retryNow;

/** The NightMail server does not answer: "Reintentar ahora" would fail the same until it returns. Said once, as the
 *  general cause, and the slot lines do not repeat it. */
export const serverDownText = (): string => t().status.notices.serverDown;
/** It failed because the server did not answer, but the last check says it answers now. */
export const serverBackText = (): string => t().status.notices.serverBack;

/** A line of the list: `label` (in monospace if it is a slot) and what happens to it. */
export interface ResumeLine {
  key: string;
  label: string;
  mono: boolean;
  text: string;
}

export interface ResumeSummary {
  /** What happened in general (the pass's failure, the server down), or `null` if there are only lines. */
  cause: string | null;
  lines: ResumeLine[];
  /** There is a `staleState`: "Volver a sincronizar" is offered. */
  stale: boolean;
}

/** How each error is told in the notice. `serverDown`: the NightMail server does not answer (it goes as the general cause);
 *  `serverUp`: the last check says it answers. */
interface Telling {
  serverDown: boolean;
  serverUp: boolean;
}

/** What the notice says for an error, or `null` if the general cause already says it (the server down). A slot stopped
 *  after several attempts is not fixed by "Reintentar ahora": it also carries what to do. */
function tell(e: OrchError, how: Telling): string | null {
  if (e.code === 'serverUnreachable') {
    if (how.serverDown) return null;
    if (how.serverUp) return serverBackText();
  }
  const { what, action } = errorParts(e);
  return e.code === 'attemptsExhausted' && action ? `${what} ${action}` : what;
}

/** The slots that did not finish, one line per kind and cause: "2 alias sin terminar: cause". Different causes get
 *  different lines. */
function failedLines(failed: readonly SlotFailure[], how: Telling): ResumeLine[] {
  const groups = new Map<string, { id: string; kind: SlotId['kind']; count: number; text: string | null }>();
  for (const f of failed) {
    const text = tell(f.error, how);
    const id = `${f.slot.kind}|${text ?? ''}`;
    const g = groups.get(id);
    if (g) g.count += 1;
    else groups.set(id, { id, kind: f.slot.kind, count: 1, text });
  }
  return [...groups.values()].map((g) => {
    const words = t().status.notices;
    const text = g.text === null ? words.unfinished : words.unfinishedWith(g.text);
    return { key: g.id, label: words.failedLabel(g.kind, g.count), mono: false, text };
  });
}

/** What the notice shows, or `null` if there is nothing to show (an empty report clears it). `pending`: the slots
 *  that are still half-done (`resumeNotice`), or `null` if unknown. `server`: the last NightMail server check, or
 *  `null` if unknown (then the failure itself says it). */
export function resumeSummary(
  resume: ResumeReport | null,
  resumeError: OrchError | null,
  pending: readonly SlotId[] | null = null,
  server: ServerHealth | null = null,
): ResumeSummary | null {
  const { show, stale, bonos, failed } = resumeNotice(resume, resumeError, pending);
  if (!show) return null;
  // The server being down is the cause only of what failed because it did not answer (`serverUnreachable`), and only while
  // the part it depends on does not answer: slots go through the relayer and bonos through the Issuer. A stopped slot or
  // one with the name taken is not promised that "Reintentar ahora" will finish it.
  const unreachable = (e: OrchError | null) => e?.code === 'serverUnreachable';
  const telling = (up: boolean | undefined, failedHere: boolean): Telling => ({
    serverDown: failedHere && up !== true,
    serverUp: up === true,
  });
  const slots = telling(server?.relayer, unreachable(resumeError) || failed.some((f) => unreachable(f.error)));
  const bonosT = telling(server?.issuer, unreachable(bonos));
  const lines = failedLines(failed, slots);
  if (bonos) {
    const text = tell(bonos, bonosT);
    const words = t().status.notices;
    lines.push({ key: 'bonos', label: words.bonosLabel, mono: false, text: text === null ? words.unchecked : words.uncheckedWith(text) });
  }
  const serverDown = slots.serverDown || bonosT.serverDown;
  const causes = [resumeError && tell(resumeError, slots), serverDown ? serverDownText() : null].filter(Boolean);
  return { cause: causes.length > 0 ? causes.join(' ') : null, lines, stale };
}

/** The notice about mail that failed while it waited for its turn (`ids`, as the core lists it), one for all of it, or
 *  `null` if there is none to tell: the message open in "Enviados" (`openId`) already says it there. `openable`: the
 *  message its button opens, or `null` with several (then the button shows the list). */
export function queueFailedNotice(
  ids: readonly number[],
  openId: number | null,
): { title: string; ids: number[]; openable: number | null } | null {
  const left = ids.filter((id) => id !== openId);
  if (left.length === 0) return null;
  return { title: t().screensMail.queueFailed.title(left.length), ids: left, openable: left.length === 1 ? left[0]! : null };
}

/** One group of the lost-addresses notice: the addresses it is about and what happens to them. */
export interface LostGroup {
  key: 'retrying' | 'spent';
  addresses: string[];
  next: string;
}

/** The notice about addresses that were shown as created and that Midnight never confirmed, or `null` if there are
 *  none. One headline and one cause for all of them, then a group for those the core creates again on its own and one
 *  for those whose slot was spent by someone else (they cannot be created with it), each with its addresses and what
 *  happens next. It stays until the user closes it; `ids` are what closing it forgets (only what it showed). */
export function lostNotice(
  lost: readonly LostAddressView[],
): { title: string; cause: string; groups: LostGroup[]; ids: number[] } | null {
  if (lost.length === 0) return null;
  const words = t().status.notices.lost;
  const group = (key: LostGroup['key'], list: readonly LostAddressView[]): LostGroup[] =>
    list.length === 0
      ? []
      : [{
          key,
          addresses: list.map((a) => a.display),
          next: key === 'retrying' ? words.retrying(list.length) : words.spent(list.length),
        }];
  return {
    title: words.title(lost.length),
    cause: words.cause(lost.length),
    groups: [...group('retrying', lost.filter((a) => a.retrying)), ...group('spent', lost.filter((a) => !a.retrying))],
    ids: lost.map((a) => a.id),
  };
}

/** One group of the key-alarm notice: the addresses it names (with whether each is ours) and how many more it does
 *  not know by name. */
export interface KeyAlarmGroup {
  key: 'changed' | 'missing' | 'serverSeal' | 'serverAuth';
  heading: string;
  addresses: { display: string; own: boolean }[];
  /** "N other addresses of the registry", or `null` if every one is named. */
  others: string | null;
}

/** The notice about addresses whose keys do not add up, or `null` if there is none: the
 *  registry showed other keys for an address than this device had seen, or dropped one, or the mail server sealed
 *  mail for one of our mailboxes with a key that is not its own. Each cause is explained once, then its addresses:
 *  ours and our correspondents' by name, the rest of the registry as a count. It stays until the user closes it;
 *  `ids` are what closing it forgets (only what it showed). */
export function keyAlarmNotice(alarms: readonly KeyAlarmView[]): {
  title: string;
  /** What happened with the registry and what the app did about it; `null` without registry alarms. */
  registry: { cause: string; safe: string } | null;
  /** What happened with the mail server; `null` without such alarms. */
  serverSeal: string | null;
  /** The mail server keeps refusing one of our mailboxes; `null` without such alarms. */
  serverAuth: string | null;
  groups: KeyAlarmGroup[];
  next: string;
  ids: number[];
} | null {
  if (alarms.length === 0) return null;
  const words = t().status.notices.keyAlarm;
  const group = (key: KeyAlarmGroup['key'], heading: string): KeyAlarmGroup[] => {
    const list = alarms.filter((a) => a.kind === key);
    if (list.length === 0) return [];
    const named = list.filter((a) => a.address !== null);
    const unnamed = list.length - named.length;
    return [{
      key,
      heading,
      addresses: named.map((a) => ({ display: a.address ?? '', own: a.own })),
      others: unnamed > 0 ? words.others(unnamed) : null,
    }];
  };
  const groups = [
    ...group('changed', words.changed),
    ...group('missing', words.missing),
    ...group('serverSeal', words.serverSealOf),
    ...group('serverAuth', words.serverAuthOf),
  ];
  const fromRegistry = alarms.some((a) => a.kind === 'changed' || a.kind === 'missing');
  return {
    title: words.title,
    registry: fromRegistry ? { cause: words.registry, safe: words.registrySafe } : null,
    serverSeal: alarms.some((a) => a.kind === 'serverSeal') ? words.serverSeal : null,
    serverAuth: alarms.some((a) => a.kind === 'serverAuth') ? words.serverAuth : null,
    groups,
    next: words.next,
    ids: alarms.map((a) => a.id),
  };
}
