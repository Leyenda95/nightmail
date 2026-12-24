// New mail while the inbox is not being looked at: an in-app notice and a short sound. No system notifications.
// The pure rules come first; at the end, the only part that depends on React.
//
// What counts as new is decided by the core, per address (`SyncView.fresh`, `mail/sync.rs`): what arrives at an
// address that was already up to date in this session. Backlog (on unlock, from a restored or newly created
// address) does not notify, even if another address fails. Archiving, deleting or reading never raise it; but new mail
// that stops being unread while the notice shows it (read here or on another device of the profile, archived, deleted)
// leaves it (`followRead`), as the sidebar counter and the taskbar badge do.
import { useCallback, useEffect, useState, useSyncExternalStore } from 'react';
import type { SyncView } from './bindings/SyncView.ts';
import { NOTICE_HIDE_MS } from './autoHide.ts';
import { chime } from './chime.ts';
import { STILL_ATTR } from './stillness.ts';

/** `arrived`: the new messages that arrived in the session (it only grows). After a round, it adds its own. */
export const afterSync = (arrived: number, report: SyncView): number => arrived + report.fresh;

/** The notice. `seen`: what of `arrived` is already counted. `count`: the messages it states (0, not shown). `chimes`: how many
 *  times it was due to sound (rises with each notified arrival). `held`: the pointer or focus is on it and it does not hide itself. */
export interface MailNotice {
  seen: number;
  count: number;
  chimes: number;
  held: boolean;
  /** It was raised with the Inbox as the open view (the window was still): coming back to the window does not dismiss it. */
  inboxRaised: boolean;
}

/** The notice when the main view mounts: what arrived earlier is not announced. */
export const noticeStart = (arrived: number): MailNotice => ({ seen: arrived, count: 0, chimes: 0, held: false, inboxRaised: false });

const hidden = (notice: MailNotice, seen: number): MailNotice => ({ ...notice, seen, count: 0, held: false, inboxRaised: false });

/** With `arrived` up to date: in the inbox there is no notice (and what arrived is already visible) but a new arrival still sounds. Elsewhere,
 *  what arrives is added to any notice there was and it sounds. Returns the same object if nothing changes. */
export function nextNotice(notice: MailNotice, arrived: number, inInbox: boolean, inboxView: boolean = inInbox): MailNotice {
  const fresh = arrived - notice.seen;
  if (inInbox) {
    if (fresh > 0) return { ...hidden(notice, arrived), chimes: notice.chimes + 1 };
    // The window got its focus back with a notice that was raised over the Inbox: it stays and counts from here.
    if (notice.inboxRaised) return notice;
    return notice.count === 0 && fresh === 0 ? notice : hidden(notice, arrived);
  }
  if (fresh === 0) return notice.inboxRaised && !inboxView ? { ...notice, inboxRaised: false } : notice;
  if (fresh < 0) return { ...notice, seen: arrived };
  return { ...notice, seen: arrived, count: notice.count + fresh, chimes: notice.chimes + 1, inboxRaised: notice.count > 0 ? notice.inboxRaised && inboxView : inboxView };
}

/** What the notice knows of the inbox reads. `mark`: the highest id read while no notice was showing (the mail it
 *  announces is above it; `null` until the first read). `unread`: how many of the messages above it were unread in the
 *  last read. `seen`: that read. */
export interface NoticeRead {
  mark: number | null;
  unread: number;
  seen: unknown;
}

export const NO_READ: NoticeRead = { mark: null, unread: 0, seen: null };

/** A row of the inbox read, as far as the notice cares. */
export type NoticeRow = { id: number; isRead: boolean };

/** The notice after a new inbox read. Only a fall of the unread mail above the mark takes it down, by as many as fell:
 *  the read that follows an arrival may come later than the count (`nextNotice`), and that rise must not touch it.
 *  So mail read on another device of the profile (its mark arrives with a sync round), or archived or deleted, stops
 *  being announced; with none left the notice goes, as on dismissing it. Returns the same objects if nothing changes. */
export function followRead(read: NoticeRead, notice: MailNotice, inbox: readonly NoticeRow[] | null): { read: NoticeRead; notice: MailNotice } {
  if (inbox === null) return { read, notice };
  if (notice.count === 0) {
    // No notice: the mark climbs to the top of the read. Also when it went without a new read (dismissed, the inbox
    // came into view), so the mail it had announced and is still unread does not count for the next one.
    if (inbox === read.seen && read.unread === 0) return { read, notice };
    return { read: { mark: inbox.reduce((t, m) => Math.max(t, m.id), read.mark ?? 0), unread: 0, seen: inbox }, notice };
  }
  if (inbox === read.seen) return { read, notice };
  const mark = read.mark ?? 0;
  const unread = inbox.reduce((n, m) => (m.id > mark && !m.isRead ? n + 1 : n), 0);
  const fell = read.unread - unread;
  const next = { mark, unread, seen: inbox };
  if (fell <= 0) return { read: next, notice };
  const count = Math.max(notice.count - fell, 0);
  return { read: next, notice: count === 0 ? hidden(notice, notice.seen) : { ...notice, count } };
}

/** Is the person looking at the Inbox? Only if it is the open view AND the window is visible and focused. With the window
 *  minimised, hidden or behind another ("still", `stillness.ts`) the Inbox is not being watched: the notice and sound fire. */
export const watchingInbox = (inInbox: boolean, still: boolean): boolean => inInbox && !still;

/** Dismisses the notice (button or timeout). Whatever arrives afterwards opens a new one. */
export function dismissNotice(notice: MailNotice): MailNotice {
  return notice.count === 0 ? notice : hidden(notice, notice.seen);
}

export function holdNotice(notice: MailNotice, held: boolean): MailNotice {
  return notice.count === 0 || notice.held === held ? notice : { ...notice, held };
}

/** The inbox badge jumps once for each arrival of new mail (app.css, "MOTION"): a key that changes with each arrival, so
 *  the badge mounts anew and plays it, or `null` while nothing has arrived since the main view mounted (`atStart`): what
 *  was there on unlocking does not jump. */
export const badgeBump = (arrived: number, atStart: number): number | null => (arrived > atStart ? arrived : null);

/** Does the badge jump now? Only for an arrival whose jump has not played yet (`played`: the `bump` whose animation
 *  already ended). So a badge that goes and comes back (everything read and one marked unread again, a reload that
 *  dips to 0) does not jump again without new mail. */
export const badgeJumps = (bump: number | null, played: number | null): boolean => bump !== null && bump !== played;
/** The badge's own animation (app.css): its end is the end of the jump and the ring. */
export const BADGE_JUMP = 'nm-num-salta';

/** How long the notice takes to hide itself, from the last arrival (if the pointer or focus is not on it). */
export const AUTO_HIDE_MS = NOTICE_HIDE_MS;

// --- React

/** Is the window still (`<html data-quieto>`, from `stillness.ts`)? It follows the attribute, without repeating the watching. */
const readStill = () => document.documentElement.hasAttribute(STILL_ATTR);
const subscribeStill = (onChange: () => void) => {
  const observer = new MutationObserver(onChange);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: [STILL_ATTR] });
  return () => observer.disconnect();
};
const useWindowStill = (): boolean => useSyncExternalStore(subscribeStill, readStill);

/** The new-mail notice, up to date with `arrived`, the view and the inbox read (`inbox`: `followRead`). It sounds on each notified arrival (if the sound is
 *  on in Settings) and hides itself after `AUTO_HIDE_MS` of the window being in front. `bump`: the inbox badge's key (`badgeBump`). */
export function useMailNotice(arrived: number, inInboxView: boolean, inbox: readonly NoticeRow[] | null) {
  const still = useWindowStill();
  const inInbox = watchingInbox(inInboxView, still);
  const [notice, setNotice] = useState(() => noticeStart(arrived));
  const [read, setRead] = useState(NO_READ);
  const [atStart] = useState(arrived);
  // State that follows its data: adjusted while rendering (no effect that renders twice).
  const followed = followRead(read, nextNotice(notice, arrived, inInbox, inInboxView), inbox);
  const next = followed.notice;
  if (next !== notice) setNotice(next);
  if (followed.read !== read) setRead(followed.read);
  const { count, chimes, held } = next;
  const shown = count > 0;
  useEffect(() => {
    if (chimes > 0) void chime.play();
  }, [chimes]);
  useEffect(() => {
    // Nobody sees it with the window still: its time does not run; in front again it counts from there.
    if (!shown || held || still) return;
    const timer = setTimeout(() => setNotice(dismissNotice), AUTO_HIDE_MS);
    return () => clearTimeout(timer);
  }, [shown, held, chimes, still]);
  // The first click or key of the session readies the sound (some engines do not play without a prior gesture).
  useEffect(() => {
    const prime = () => {
      document.removeEventListener('pointerdown', prime);
      document.removeEventListener('keydown', prime);
      void chime.prime();
    };
    document.addEventListener('pointerdown', prime);
    document.addEventListener('keydown', prime);
    return () => {
      document.removeEventListener('pointerdown', prime);
      document.removeEventListener('keydown', prime);
    };
  }, []);
  const dismiss = useCallback(() => setNotice(dismissNotice), [setNotice]);
  const hold = useCallback((on: boolean) => setNotice((n) => holdNotice(n, on)), [setNotice]);
  return { count, dismiss, hold, bump: badgeBump(arrived, atStart) };
}
