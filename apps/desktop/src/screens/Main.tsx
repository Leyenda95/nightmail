// Main view after unlocking: sidebar + main panel with one view at a time (inbox, archive, sent, the message being
// written, addresses, plan and wallet, settings) and, above, the notice strip. Navigation is that of `nav.ts`.
//
// All views stay mounted even when not visible (`hidden`): a proof or a payment takes minutes and its progress,
// its "busy" and its error must not be lost by looking at the inbox meanwhile (and the inbox keeps its row).
// Each view is a branch with its own props.
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { api } from '../api.ts';
import { NO_PENDING_VIEW, nextPendingView, type PendingView } from '../addresses.ts';
import { useTaskbarBadge } from '../badge.ts';
import type { AddressView } from '../bindings/AddressView.ts';
import type { MessageView } from '../bindings/MessageView.ts';
import type { PendingSlot } from '../bindings/PendingSlot.ts';
import type { RecoveryReport } from '../bindings/RecoveryReport.ts';
import type { SentView } from '../bindings/SentView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { InfoTip } from '../components/InfoTip.tsx';
import { Sidebar } from '../components/Sidebar.tsx';
import { afterSend, queuedNoticeAfter, EMPTY_DRAFT, hasContent, NEW_MESSAGE_ID, pickFrom, toFieldList, withoutOurs, type Draft, type ReplySeed } from '../compose.ts';
import { showSentDrawing } from '../dibujos.ts';
import { useDebouncedFlag } from '../debouncedFlag.ts';
import { errorParts } from '../errors.ts';
import { mailDomain } from '../format.ts';
import { t } from '../i18n/index.ts';
import { conversations, emptyState, focusOrphaned, headingFor, inAddress, isCapped, unreadCounts, type Unread } from '../inbox.ts';
import { isArrival, nextArrivals, NO_ARRIVALS } from '../motion.ts';
import { useMailNotice } from '../newMail.ts';
import { droppedKeys, escapeCloses, focusSelector, hasMenu, isList, isMail, mailView, navigate, noticeFocusSelectors, openHere, pageTitleId, panes, quietSwap, SENT_TITLE_ID, START, type List, type SwapState, type Nav, type NavAction, type View } from '../nav.ts';
import { classes } from '../pieces.ts';
import { prefs, useEffectiveLayout, usePrefs, type Layout } from '../prefs.ts';
import { listWidthStyle } from '../resize.ts';
import { SEND_WAIT_MINUTES } from '../sendWait.ts';
import { useServerLine } from '../serviceStatus.ts';
import { mailDownShown } from '../sidebar.ts';
import type { CoreEvents } from '../useCoreEvents.ts';
import { AddressesSection } from './AddressesSection.tsx';
import { ArchiveView } from './Archive.tsx';
import { Compose, DiscardDialog, type ComposeState } from './Compose.tsx';
import { ExitNotice } from './common.tsx';
import { DetourNotice } from './DetourNotice.tsx';
import { ExitDialog } from './ExitDialog.tsx';
import { Inbox, InboxEmpty } from './Inbox.tsx';
import { CopyNotice } from './CopyNotice.tsx';
import { KeyAlarmNotice } from './KeyAlarmNotice.tsx';
import { PairingDialog } from './PairingDialog.tsx';
import { ServerCopyOffer } from './ServerCopyOffer.tsx';
import { PlanExpiredNotice } from './PlanExpiredNotice.tsx';
import { LostAddressNotice } from './LostAddressNotice.tsx';
import { MailDownNotice, MailDownStatus } from './MailDownNotice.tsx';
import { NewMailNotice, NewMailStatus } from './NewMailNotice.tsx';
import { PendingSection } from './PendingSection.tsx';
import { PlanSection } from './PlanSection.tsx';
import { QueueFailedNotice } from './QueueFailedNotice.tsx';
import { Reader } from './Reader.tsx';
import { RecoveryDialog, RecoveryRetry } from './Recovery.tsx';
import { ResumeNotices } from './ResumeNotices.tsx';
import { TorNotice, TorStatus } from './TorNotice.tsx';
import type { TorNoticeState } from '../useTorNotice.ts';
import { SentFolder } from './Sent.tsx';
import { SentDrawing } from './SentDrawing.tsx';
import { Settings } from './Settings.tsx';
import { useNoticesHeight } from '../useNoticesHeight.ts';
import { useAction } from './useAction.ts';
import { useMessageList, useMessages, type Messages } from './useMessages.ts';
import { useRestore } from './useRestore.ts';
import { useSpin } from './useSpin.ts';
import { WalletSection } from './WalletSection.tsx';

/** Management page: title, in the window's top row, intro if it has one, and content, with its own scroll. */
function Page({ of, view, title, intro, children }: { of: View; view: View; title: string; intro?: string; children?: ReactNode }) {
  return (
    <section className="nm-pagina" hidden={view !== of}>
      <header className="nm-pagina__cab">
        <h1 id={pageTitleId(of)} tabIndex={-1} className="nm-pagina__titulo">
          {title}
        </h1>
      </header>
      {intro && <p className="nm-pagina__intro">{intro}</p>}
      <div className="nm-pila nm-pila--l nm-pagina__cuerpo">{children}</div>
    </section>
  );
}

interface InboxViewProps {
  nav: Nav;
  layout: Layout;
  hidden: boolean;
  inbox: Messages;
  /** The refresh icon turns, and "Sincronizar ahora" (the same as the sidebar's, `Main`). */
  spinning: boolean;
  onSync: () => void;
  /** `null` until AddressesSection loads them. */
  addresses: AddressView[] | null;
  unread: Unread;
  /** The archive as read (`null` until the first read): tells "all archived" from "nothing ever arrived". */
  archived: MessageView[] | null;
  /** The restore has not finished: instead of "first use", "Falta terminar la restauración". */
  restoring: boolean;
  /** Just restored and the mailboxes not fetched yet: instead of the empty inbox, «Restaurando…». */
  fetching: boolean;
  /** Changes when the plan must be re-read (first use shows only the step still missing). */
  planKey: number;
  onNav: (action: NavAction) => void;
  onFlags: () => void;
  onLoaded: (ids: number[]) => void;
  onGone: (id: number) => void;
  /** A sent message was deleted from its conversation: "Enviados" is re-read. */
  onSentDeleted: (id: number) => void;
  domain: string | null;
  onReply: (seed: ReplySeed) => void;
  /** The core's count of new mail in the session (`mailArrived`): only that mail drops into the list (`useArrivals`). */
  arrived: number;
}

/** The conversations of the chosen address (all without a filter), one row each, and reports with `onLoaded` how the
 *  list ends up. */
function useShown(messages: MessageView[] | null, addrKey: string | null, onLoaded: (ids: number[]) => void) {
  const shown = useMemo(() => (messages === null ? null : conversations(inAddress(messages, addrKey))), [messages, addrKey]);
  useEffect(() => {
    if (shown) onLoaded(shown.map((m) => m.id));
  }, [shown, onLoaded]);
  return shown;
}

/** Which inbox rows arrived in the session (`isArrival`): the mark is taken the first time the inbox is shown with its
 *  list read (then, what is there is not new to the eye) and follows each read, so only mail the core counted as new
 *  (`arrived`, the badge's and the notice's count) drops in (`nextArrivals`). Each arrival plays once (`played`). */
function useArrivals(inbox: MessageView[] | null, archived: MessageView[] | null, arrived: number, hidden: boolean) {
  const [state, setState] = useState(NO_ARRIVALS);
  // State that follows its data: adjusted while rendering (no effect that renders twice).
  const next = nextArrivals(state, inbox, archived, arrived, !hidden);
  if (next !== state) setState(next);
  const { mark } = next;
  const [played] = useState(() => new Set<number>());
  const arrives = useCallback((id: number) => isArrival(id, mark, played), [mark, played]);
  const onArrived = useCallback((id: number) => void played.add(id), [played]);
  return { arrives, onArrived };
}

/** Inbox: the list and the reader according to the layout (`panes`). With two panels the list is hidden, still mounted. With no
 *  messages (and none open), an empty state at full width in their place. */
function InboxView({ nav, layout, hidden, inbox, spinning, onSync, addresses, unread, archived, restoring, fetching, planKey, onNav, onFlags, onLoaded, onGone, onSentDeleted, domain, onReply, arrived }: InboxViewProps) {
  // Only the message opened from the inbox (the archive's is shown by `ArchiveView`).
  const openId = openHere(nav, 'bandeja');
  const show = panes({ openId }, layout);
  const { listWidth } = usePrefs();
  const onOpen = useCallback((id: number) => onNav({ type: 'open', id }), [onNav]);
  const onClose = useCallback(() => onNav({ type: 'close' }), [onNav]);
  const onReplaced = useCallback((id: number, next: number) => onNav({ type: 'replaced', id, next }), [onNav]);
  // Several archived or deleted at once from the selection: re-read and, if the open one was among them, close it (`nav.ts`).
  const onBulkDone = useCallback(
    (removed: number[], ids: number[]) => {
      onFlags();
      onNav({ type: 'removed', removed, ids, list: 'bandeja' });
    },
    [onFlags, onNav],
  );
  const shown = useShown(inbox.messages, nav.addrKey, onLoaded);
  const { arrives, onArrived } = useArrivals(inbox.messages, archived, arrived, hidden);
  const empty = shown && openId === null ? emptyState(shown.length, addresses, nav.addrKey, { restoring, fetching, read: inbox.messages?.length, archived }) : null;
  // Swapping the empty state for the list (or back) while in view is not a change of view: no entrance (`quietSwap`).
  const [swap, setSwap] = useState<SwapState>(() => ({ hidden, empty: empty !== null, quiet: false }));
  const nextSwap = quietSwap(swap, hidden, empty !== null);
  if (nextSwap !== swap) setSwap(nextSwap);
  const quiet = nextSwap.quiet && 'nm-vista--quieta';
  if (empty) {
    return (
      <div className={classes('nm-paneles nm-paneles--uno', quiet)} hidden={hidden}>
        <InboxEmpty state={empty} error={inbox.error} syncing={inbox.syncing} spinning={spinning} onSync={onSync} onPlan={() => onNav({ type: 'go', view: 'plan' })} onNew={() => onNav({ type: 'new' })} planKey={planKey} />
      </div>
    );
  }
  // Two panels: a single column with the wide list (rows in columns) or the reader in its place.
  return (
    <div className={classes('nm-paneles', layout === 'dos' && 'nm-paneles--dos', quiet)} style={listWidthStyle(layout === 'tres', listWidth)} hidden={hidden}>
      <Inbox
        messages={shown}
        heading={headingFor(nav.addrKey, addresses, unread)}
        // With the filter on, saying which address each one reached is redundant.
        addresses={nav.addrKey === null ? addresses : null}
        openId={openId}
        error={inbox.error}
        hidden={!show.list}
        syncing={inbox.syncing}
        spinning={spinning}
        onSync={onSync}
        onOpen={onOpen}
        resizable={layout === 'tres'}
        scope={`${hidden}|${nav.addrKey ?? ''}`}
        capped={isCapped(inbox.messages?.length)}
        onBulkDone={onBulkDone}
        domain={domain}
        arrives={arrives}
        onArrived={onArrived}
        stagger="bandeja"
      />
      {show.reader === 'hueco' && (
        <div className="nm-lector">
          <p className="nm-lector__hueco">{t().screensMail.screens.pickMessage}</p>
        </div>
      )}
      {/* key: when the message changes, the reader mounts again (so it does not show the previous one while the new one
          loads, nor Archive/Delete on an id different from the one in view). The reader brings its own panel (`nm-lector`). */}
      {show.reader === 'mensaje' && openId !== null && (
        <Reader key={openId} id={openId} archived={false} domain={domain} onReply={onReply} backToList={layout === 'dos'} onChanged={onFlags} onClose={onClose} onGone={onGone} onReplaced={onReplaced} onSentDeleted={onSentDeleted} />
      )}
    </div>
  );
}

/** Esc closes the open message, with focus anywhere in the app except inside the paper (`escapeCloses`). */
function useEscapeToClose(nav: Nav, onNav: (action: NavAction) => void) {
  const { view, openId, openIn } = nav;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!escapeCloses(e, { view, openId, openIn }, document.querySelector('dialog[open]') !== null)) return;
      e.preventDefault();
      onNav({ type: 'close' });
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [view, openId, openIn, onNav]);
}

/** Navigation: the state of `nav.ts` with the Settings layout, and the focus each gesture asks for. */
function useNav(layout: Layout) {
  const [nav, setNav] = useState<Nav>(START);
  const onNav = useCallback((action: NavAction) => setNav((n) => navigate(n, action, layout)), [layout]);
  useEffect(() => {
    const selector = focusSelector(nav.focus);
    if (selector) document.querySelector<HTMLElement>(selector)?.focus();
  }, [nav.focus]);
  // The pages come without the mail menu: what was pressed in it ("+", the quota) leaves holding the focus, and so does
  // the button of a notice that opens a section of Settings. Unless the gesture already sent it somewhere, it goes to
  // the title of the page. In the menu of Settings it stays on the section pressed, as in the mail's.
  const { view, section } = nav;
  useEffect(() => {
    const active = document.activeElement;
    if (!isMail(view) && (focusOrphaned(active, document.body) || active?.closest('[hidden]'))) document.getElementById(pageTitleId(view))?.focus();
  }, [view, section]);
  useEscapeToClose(nav, onNav);
  return [nav, onNav] as const;
}

/** Focus, once the view in front has been painted, on the first of `targets` that accepts it (a hidden one does not). */
function focusSoon(targets: readonly (() => HTMLElement | null)[]) {
  requestAnimationFrame(() => {
    for (const find of targets) {
      const element = find();
      element?.focus();
      if (element && document.activeElement === element) return;
    }
  });
}

/** The notice after «Enviar»: over `view`, about the mail `id` of the address `addrKey`. */
interface SendNotice {
  view: View;
  waits: boolean;
  id: number;
  addrKey: string;
}

/**
 * The message being written (`Compose`) and what follows sending it: "Nuevo mensaje" and "Responder" open it (if
 * another one with something written is open, they ask before discarding it), discarding returns to where it was
 * opened from, and sending returns to the list with a discreet "Mensaje enviado." or, if it did not go out, opens it in
 * "Enviados" (it says why and offers to retry).
 */
function useCompose(nav: Nav, onNav: (action: NavAction) => void, addresses: AddressView[] | null, syncTick: number) {
  const [compose, setCompose] = useState<ComposeState | null>(null);
  // Another message waiting for the one being written to be discarded (`DiscardDialog`).
  const [waiting, setWaiting] = useState<ComposeState | null>(null);
  const nextKey = useRef(0);
  const [sentOpen, setSentOpen] = useState<number | null>(null);
  // Rises when something was sent: "Enviados" is re-read.
  const [sentTick, setSentTick] = useState(0);
  // "Mensaje enviado." (or that it waits for its turn, `waits`), over the list the app returned to. It leaves as soon as another view is shown.
  // While it waits, it follows its mail (`id`): once that has gone out it says "sent" a moment (`queuedNoticeAfter`).
  const [notice, setNotice] = useState<SendNotice | null>(null);
  if (notice !== null && nav.view !== notice.view) setNotice(null);
  const waitingFor = notice?.waits ? notice : null;
  useEffect(() => {
    if (waitingFor === null) return;
    const { id, addrKey } = waitingFor;
    let live = true;
    // The newest ones of its address: it is among them (only a sync can have moved it, and it re-reads at once).
    api
      .listSent({ addrKey, limit: 20, offset: 0 })
      .then((list) => {
        if (!live) return;
        const next = queuedNoticeAfter(list.find((m) => m.id === id));
        if (next === 'keep') return;
        setNotice((n) => (n?.waits && n.id === id ? (next === 'sent' ? { ...n, waits: false } : null) : n));
      })
      .catch(() => {});
    return () => {
      live = false;
    };
    // Read again at each sync (every delivery ends with one) and whenever the notice starts following another mail.
  }, [syncTick, waitingFor?.id, waitingFor?.addrKey]);
  // The "sent" drawing (`SentDrawing`): when it was shown, and its key. Unlike the notice, it does not follow the view: it
  // goes by itself after its 5 s, or on a click.
  const [sentDrawing, setSentDrawing] = useState<{ key: number; at: number } | null>(null);
  const closeSentDrawing = useCallback(() => setSentDrawing(null), []);

  const fresh = (draft: Draft, reply: boolean): ComposeState => ({
    draft,
    seed: draft,
    reply,
    returnTo: nav.view === 'redactar' ? (compose?.returnTo ?? 'bandeja') : nav.view,
    key: ++nextKey.current,
  });
  const show = (next: ComposeState) => {
    setCompose(next);
    setNotice(null);
    onNav({ type: 'go', view: 'redactar' });
  };
  const written = compose !== null && hasContent(compose.draft, compose.seed);

  /** "Nuevo mensaje": back to the message being written, if it has anything; otherwise a new one from the inbox in view. */
  const onNew = () => {
    if (written) onNav({ type: 'go', view: 'redactar' });
    else show(fresh({ ...EMPTY_DRAFT, fromKey: pickFrom(addresses ?? [], nav.addrKey) }, false));
  };
  const onMail = () => onNav({ type: 'go', view: mailView(nav.view, written) });
  const onReply = (seed: ReplySeed) => {
    // "Para" puts the domain after each name: the reply opens with only the names of its addresses in it.
    const ours = (addresses ?? []).map((a) => a.display).filter((d) => d !== '');
    const to = toFieldList(withoutOurs(seed.to, ours), mailDomain(addresses ?? []));
    const fromKey = pickFrom(addresses ?? [], seed.addrKey);
    const next = fresh({ fromKey, to, subject: seed.subject, body: '', replyTo: seed.replyTo }, true);
    if (written) setWaiting(next);
    else show(next);
  };
  const onChange = useCallback((draft: Draft) => setCompose((c) => c && { ...c, draft }), []);

  /** Closes the form and shows `view` (the inbox keeps the address filter it had). */
  const leave = (view: View) => {
    setCompose(null);
    onNav(view === 'bandeja' && nav.addrKey !== null ? { type: 'filter', addrKey: nav.addrKey } : { type: 'go', view });
  };
  /** Deleted outside "Enviados": its list is re-read and, if it was open there, it closes. */
  const onSentDeleted = useCallback((id: number) => {
    setSentTick((n) => n + 1);
    setSentOpen((open) => (open === id ? null : open));
  }, []);
  const onDiscard = () => {
    if (!compose) return;
    leave(compose.returnTo);
    // Focus returns to what opened it: "Responder" in the reader in view, or "Nuevo mensaje".
    const reply = () => (compose.reply ? document.querySelector<HTMLElement>('.nm-paneles:not([hidden]) [data-nm-responder]') : null);
    focusSoon([reply, () => document.getElementById(NEW_MESSAGE_ID)]);
  };
  const onSent = (view: SentView) => {
    setSentTick((n) => n + 1);
    const outcome = afterSend(view);
    // It went out: the "sent" drawing, if the drawings are on (a new key starts it again).
    if (showSentDrawing(prefs.get().drawings, outcome)) {
      setSentDrawing((d) => ({ key: (d?.key ?? 0) + 1, at: performance.now() }));
    }
    if (outcome === 'sent') {
      setCompose(null);
      setSentOpen(view.id);
      onNav({ type: 'go', view: 'enviados' });
      return;
    }
    const list: List = compose && isList(compose.returnTo) ? compose.returnTo : 'bandeja';
    leave(list);
    setNotice({ view: list, waits: outcome === 'turn', id: view.id, addrKey: view.addrKey });
    focusSoon(noticeFocusSelectors(list).map((selector) => () => document.querySelector<HTMLElement>(selector)));
  };

  const dialog = waiting && (
    <DiscardDialog
      replace
      onYes={() => {
        setWaiting(null);
        show(waiting);
      }}
      onNo={() => setWaiting(null)}
    />
  );
  return { compose, onNew, onMail, onReply, onChange, onDiscard, onSent, dialog, sentOpen, setSentOpen, onSentDeleted, sentTick, notice, dismissNotice: () => setNotice(null), sentDrawing, closeSentDrawing };
}

export function Main({ events, tor, onLocked }: { events: CoreEvents; tor: TorNoticeState; onLocked: () => void }) {
  // The chosen layout, unless this window (at this font size) cannot fit three panels.
  const layout = useEffectiveLayout();
  const [nav, onNav] = useNav(layout);
  const [flagsTick, setFlagsTick] = useState(0);
  const [planTick, setPlanTick] = useState(0);
  // Rises when the profile is renamed in Settings: the sidebar shows its name.
  const [renamedTick, setRenamedTick] = useState(0);
  // Only rises when the plan is paid: the wallet is re-read after a payment, not on creating or naming an address (each
  // read syncs the wallet with the bono lock taken).
  const [walletTick, setWalletTick] = useState(0);
  // The sidebar's addresses: AddressesSection (always mounted) loads them and reports with `onLoaded`, also after creating.
  // `null` until the first load: the inbox does not show "first use" before knowing whether there are any.
  const [addresses, setAddresses] = useState<AddressView[] | null>(null);
  const composer = useCompose(nav, onNav, addresses, events.syncTick);
  // The inbox messages: the list and the sidebar's unread counts (light and counter) come from the same read.
  const inbox = useMessages(events.syncTick + flagsTick);
  // One turn for every refresh icon of the inbox (sidebar, list, empty inbox, archive): whichever is pressed, they all
  // start in the same frame and stop together at the end of a whole turn after the sync (`useSpin`).
  const syncSpin = useSpin(inbox.syncing);
  const { kick: kickSpin } = syncSpin;
  const { syncNow } = inbox;
  const onSync = useCallback(() => {
    kickSpin();
    syncNow();
  }, [kickSpin, syncNow]);
  const unread = useMemo(() => unreadCounts(inbox.messages ?? []), [inbox.messages]);
  useTaskbarBadge(unread.total);
  // The archive: re-read with the same trigger as the inbox (archiving in one changes the other).
  const archive = useMessageList(events.syncTick + flagsTick, true);
  // Just restored: «Restaurando…» in the empty inbox until every mailbox has been fetched once.
  const restore = useRestore(events.syncTick);
  const { busy: locking, error, run } = useAction();
  const [late, setLate] = useState<RecoveryReport | null>(null);
  const [lateDone, setLateDone] = useState(false);
  // Plan and Wallet share the payment wallet (and the bono lock): while one works, the other waits.
  const [planBusy, setPlanBusy] = useState(false);
  const [walletBusy, setWalletBusy] = useState(false);
  // The half-done addresses (how many and which, for the menu label and the `resume` notice): read by
  // PendingSection, always mounted.
  const [pending, setPending] = useState<PendingView>(NO_PENDING_VIEW);
  // The list as shown: after archiving or deleting, focus goes to the row that takes its place.
  const shownIds = useRef<number[]>([]);
  // The server line, one for the sidebar and for the mail notice (they turn red and return together). It is
  // counted here with any view open: on returning to the inbox, the notice already knows whether it applies.
  const serverNow = useServerLine();

  const closeLate = useCallback(() => setLateDone(true), []);
  const onFlags = useCallback(() => setFlagsTick((t) => t + 1), []);
  const onRenamed = useCallback(() => setRenamedTick((t) => t + 1), []);
  const onPlanChanged = useCallback(() => setPlanTick((t) => t + 1), []);
  // With the same count, the same state: each list reload does not repaint the whole screen.
  const onPendingList = useCallback(
    (list: readonly PendingSlot[] | null) => setPending((prev) => nextPendingView(prev, list)),
    [],
  );
  const onPaid = useCallback(() => {
    setPlanTick((t) => t + 1);
    setWalletTick((t) => t + 1);
  }, []);
  const onLoaded = useCallback((ids: number[]) => {
    shownIds.current = ids;
  }, []);
  // The address of the open message, from the last read of the inbox or archive that carries it. If it stops being
  // there (its address was abandoned and the new read no longer carries it), the previous one is kept: it is the one needed.
  // When the message closes (by any route) it is cleared: it is only read in "dropped", which looks at the open message.
  const openAddr = useRef<string | null>(null);
  useEffect(() => {
    if (nav.openId === null) {
      openAddr.current = null;
      return;
    }
    const found = inbox.messages?.find((m) => m.id === nav.openId) ?? archive.messages?.find((m) => m.id === nav.openId);
    if (found) openAddr.current = found.addrKey;
  }, [nav.openId, inbox.messages, archive.messages]);
  // `onNav` changes with the layout: it is read from a ref so `onAddresses` does not change (AddressesSection would re-read
  // the list and clear its error on resizing the window or changing Settings).
  const onNavNow = useRef(onNav);
  useEffect(() => {
    onNavNow.current = onNav;
  }, [onNav]);
  // Rises each time an address enters or leaves (never falls): the sidebar re-reads the quota.
  const [addressesTick, setAddressesTick] = useState(0);
  // An address that is no longer there (abandoned): its filter is removed and its open message is closed (`dropped`).
  const known = useRef<AddressView[]>([]);
  const onAddresses = useCallback((list: AddressView[]) => {
    const gone = droppedKeys(known.current, list);
    for (const addrKey of gone) onNavNow.current({ type: 'dropped', addrKey, openAddr: openAddr.current });
    const added = droppedKeys(list, known.current);
    if (gone.length > 0 || added.length > 0) setAddressesTick((t) => t + 1);
    known.current = list;
    setAddresses(list);
  }, []);
  const onGone = useCallback((id: number) => onNav({ type: 'gone', id, ids: shownIds.current }), [onNav]);

  // "Bloquear" has no `disabled` (the button would lose focus): the guard is here, in a ref and not in `locking`,
  // which in a stale closure (two presses before repainting) would still be false.
  // "Bloquear" locks and then shows the account list. The core never refuses it: what is
  // still running (a payment, a send) finishes behind the lock screen, without notices.
  const lockingNow = useRef(false);
  async function lock() {
    if (lockingNow.current) return;
    lockingNow.current = true;
    try {
      const ok = await run(async () => {
        await api.lock();
        return true;
      });
      if (ok) onLocked();
    } finally {
      lockingNow.current = false;
    }
  }

  const view = nav.view;
  // New mail while looking at something else: notice and sound (`newMail.ts`).
  const newMail = useMailNotice(events.mailArrived, view === 'bandeja', inbox.messages);
  const goToInbox = useCallback(() => onNav({ type: 'go', view: 'bandeja' }), [onNav]);
  // The mail of the queue that could not go: its message in "Enviados", or the list if they are several.
  const { setSentOpen } = composer;
  const onQueueFailed = useCallback(
    (id: number | null) => {
      setSentOpen(id);
      onNav({ type: 'go', view: 'enviados' });
      // The message open there or, with none, the title of the list.
      focusSoon([
        () => document.querySelector<HTMLElement>('.nm-paneles:not([hidden]) article.nm-lector'),
        () => document.getElementById(SENT_TITLE_ID),
      ]);
    },
    [onNav, setSentOpen],
  );
  const recovered = late ?? events.recovered;
  // «Muy ocupado»: the core turns it on after 2 s of work and off when done; short ones are not shown.
  const powShown = useDebouncedFlag(events.powSolving);
  const mailDown = mailDownShown(isList(view), serverNow);
  const { notice: torNotice, slow: torSlow } = tor;
  const domain = mailDomain(addresses ?? []);
  const words = t().screensMail.compose;
  const { main, notices } = useNoticesHeight();
  return (
    <div className="nm-raiz nm-raiz--cristal">
      <div className={classes('nm-app', !hasMenu(view) && 'nm-app--sin-menu')}>
        <Sidebar
          nav={nav}
          addresses={addresses ?? []}
          unread={unread}
          // Sum of counters that only grow: it changes if any of them changes.
          planKey={planTick + events.syncTick + addressesTick}
          profileKey={renamedTick}
          onNav={onNav}
          onMail={composer.onMail}
          onCompose={composer.onNew}
          onLock={() => void lock()}
          locking={locking}
          syncing={inbox.syncing}
          spinning={syncSpin.spinning}
          onSync={onSync}
          bump={newMail.bump}
          pending={pending.count}
          serverNow={serverNow}
          tor={events.tor}
          torSlow={torSlow}
        />
        <main className="nm-main" ref={main}>
          {/* What the mail notice announces: outside the strip (which, empty, is not visible) and always mounted. */}
          <MailDownStatus shown={mailDown} />
          <NewMailStatus count={newMail.count} />
          <TorStatus notice={torNotice} />
          {/* Strip of global notices, edge to edge under the top row of the view in front. Empty, it is not visible. */}
          <div className="nm-main__avisos" ref={notices}>
            {/* Tor first: while it is not connected, nothing reaches or leaves this profile. */}
            <TorNotice view={events.tor} notice={torNotice} />
            {powShown && (
              <Aviso tone="info" strip>
                <p>{t().status.pow.solving}</p>
              </Aviso>
            )}
            {error && (
              <Aviso tone="error" strip>
                <p>{error}</p>
              </Aviso>
            )}
            {/* After sending: discreet, over the list it returned to, until another view is shown. */}
            {composer.notice !== null && (
              <Aviso
                // Waiting, it stays until its mail goes out; then "sent" starts its own time (a new notice).
                key={composer.notice.waits ? 'espera' : 'enviado'}
                tone={composer.notice.waits ? 'info' : 'exito'}
                strip
                autoHide={composer.notice.waits ? undefined : composer.dismissNotice}
                dismiss={{ label: words.dismiss, onDismiss: composer.dismissNotice }}
              >
                {composer.notice.waits ? (
                  <p>
                    {words.waitsTurn} <InfoTip label={words.waitsTurnInfo} text={words.waitsTurnWhen(SEND_WAIT_MINUTES)} inline />
                  </p>
                ) : (
                  <p>{words.sent}</p>
                )}
              </Aviso>
            )}
            {/* Once over the list and the reader (inbox and archive), also with the empty inbox. */}
            {isList(view) && mailDown && <MailDownNotice list={view} />}
            {newMail.count > 0 && <NewMailNotice count={newMail.count} onGo={goToInbox} onDismiss={newMail.dismiss} onHold={newMail.hold} />}
            {events.exitDeferred && <ExitNotice busy={events.exitDeferred} />}
            {events.exitAsk && <ExitDialog busy={events.exitAsk} onStay={events.dismissExitAsk} onSendNow={events.sendingBeforeExit} onSendFailed={events.sendingBeforeExitFailed} />}
            <DetourNotice reloadKey={events.syncTick} />
            <QueueFailedNotice
              reloadKey={composer.sentTick + events.syncTick}
              openId={view === 'enviados' ? composer.sentOpen : null}
              onOpen={onQueueFailed}
            />
            <ResumeNotices events={events} pending={pending.slots} />
            <KeyAlarmNotice reloadKey={events.syncTick} />
            <PlanExpiredNotice reloadKey={planTick + events.syncTick} hidden={view === 'plan'} onPlan={() => onNav({ type: 'go', view: 'plan' })} />
            <LostAddressNotice reloadKey={events.syncTick} />
            <CopyNotice reloadKey={events.syncTick} hidden={view === 'ajustes' && nav.section === 'equipos'} onOpen={() => onNav({ type: 'go', view: 'ajustes', section: 'equipos' })} />
            <ServerCopyOffer restore={restore} onOpen={() => onNav({ type: 'go', view: 'ajustes', section: 'equipos' })} />
            {events.recoverFailed && !late && <RecoveryRetry strip message={errorParts(events.recoverFailed).what} onReport={setLate} />}
          </div>
          <InboxView
            nav={nav}
            layout={layout}
            hidden={view !== 'bandeja'}
            inbox={inbox}
            spinning={syncSpin.spinning}
            onSync={onSync}
            addresses={addresses}
            unread={unread}
            archived={archive.messages}
            arrived={events.mailArrived}
            restoring={events.recoverFailed !== null && !late}
            fetching={restore === 'restoring'}
            planKey={planTick + events.syncTick}
            onNav={onNav}
            onFlags={onFlags}
            onLoaded={onLoaded}
            onGone={onGone}
            onSentDeleted={composer.onSentDeleted}
            domain={domain}
            onReply={composer.onReply}
          />
          <ArchiveView
            nav={nav}
            layout={layout}
            hidden={view !== 'archivo'}
            archive={archive}
            syncError={inbox.syncError}
            syncing={inbox.syncing}
            spinning={syncSpin.spinning}
            onSync={onSync}
            addresses={addresses}
            onNav={onNav}
            onFlags={onFlags}
            onSentDeleted={composer.onSentDeleted}
            domain={domain}
            onReply={composer.onReply}
          />
          <SentFolder
            layout={layout}
            hidden={view !== 'enviados'}
            reloadKey={composer.sentTick + events.syncTick}
            openId={composer.sentOpen}
            onOpen={composer.setSentOpen}
          />
          {composer.compose && (
            <Compose
              key={composer.compose.key}
              events={events}
              state={composer.compose}
              addresses={addresses}
              domain={domain}
              hidden={view !== 'redactar'}
              onChange={composer.onChange}
              onSent={composer.onSent}
              onDiscard={composer.onDiscard}
              onAddresses={() => onNav({ type: 'go', view: 'direcciones' })}
            />
          )}
          <Page of="direcciones" view={view} title={t().screensMail.screens.addresses} intro={t().screensMail.screens.addressesIntro}>
            <AddressesSection
              events={events}
              onLoaded={onAddresses}
              reloadKey={planTick + events.syncTick}
              onNav={onNav}
              onChanged={onPlanChanged}
              pending={
                <PendingSection
                  events={events}
                  reloadKey={planTick + events.syncTick}
                  onChanged={onPlanChanged}
                  onList={onPendingList}
                />
              }
            />
          </Page>
          <Page of="plan" view={view} title={t().screensMail.screens.plan} intro={t().screensMail.screens.planIntro}>
            <div className="nm-cols">
              <div className="nm-col">
                <PlanSection events={events} onChanged={onPaid} reloadKey={planTick + events.syncTick} otherBusy={walletBusy} onBusy={setPlanBusy} />
              </div>
              <div className="nm-col">
                <WalletSection events={events} reloadKey={walletTick} hidden={view !== 'plan'} otherBusy={planBusy} onBusy={setWalletBusy} />
              </div>
            </div>
          </Page>
          <Page of="ajustes" view={view} title={t().settings.sections[nav.section]}>
            <Settings section={nav.section} onRenamed={onRenamed} />
          </Page>
          {/* After sending, over whatever is in view, without taking focus or blocking anything. */}
          {composer.sentDrawing && (
            <SentDrawing key={composer.sentDrawing.key} at={composer.sentDrawing.at} onDone={composer.closeSentDrawing} />
          )}
        </main>
      </div>
      {/* Dialogs: the late result of a restore. */}
      {recovered && !lateDone && <RecoveryDialog report={recovered} onDone={closeLate} />}
      {/* A new device of the profile asked for the history: the code to compare, wherever the user is. */}
      <PairingDialog tick={events.pairingTick} />
      {composer.dialog}
    </div>
  );
}
