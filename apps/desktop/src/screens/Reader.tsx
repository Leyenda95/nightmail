// Reader of one message: a full-height column with the bar, the header and the mail. HTML is only painted inside an
// `iframe sandbox=""` after DOMPurify and with its own CSP (contract of `mail::parser`), on always-light paper; text is
// painted by the app (React escapes it) and follows the theme.
import { useCallback, useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react';
import { listen } from '@tauri-apps/api/event';
import { api } from '../api.ts';
import type { AppEvent } from '../bindings/AppEvent.ts';
import type { InlineImageView } from '../bindings/InlineImageView.ts';
import type { MessageDetail } from '../bindings/MessageDetail.ts';
import type { ThreadView } from '../bindings/ThreadView.ts';
import { Avatar } from '../components/Avatar.tsx';
import { Aviso } from '../components/Aviso.tsx';
import { Icon } from '../components/Icon.tsx';
import { InfoTip } from '../components/InfoTip.tsx';
import { replyAllTargets, replyBlockedText, replySubject, replyTarget, type ReplySeed, type ReplyTarget } from '../compose.ts';
import { formatReceived, mailDate, senderAddress, signedFarFromArrival } from '../format.ts';
import { t } from '../i18n/index.ts';
import { useLocale } from '../i18n/locale.ts';
import { citedImages, decodableImages, decodeInBrowser, remoteImagesNote } from '../images.ts';
import { extractTextLinks, type LinkList } from '../links.ts';
import { READER_ENTRY, useEntrance } from '../motion.ts';
import { classes } from '../pieces.ts';
import { bodyKind, canToggle, focusTarget, usableText, type BodyKind } from '../reader.ts';
import { notAuthenticReason, senderSeal } from '../seal.ts';
import { cleanToSrcDoc, sanitizeHtml } from '../sanitize.ts';
import { Attachments } from './Attachments.tsx';
import { conversationTargets, itemAfter, nextOpen, threadItems, withoutItem, type ThreadItem } from '../conversation.ts';
import { Conversation } from './Conversation.tsx';
import { ErrorAviso } from './common.tsx';
import { DeleteDialog } from './DeleteDialog.tsx';
import { MessageLinks } from './MessageLinks.tsx';
import { useAction } from './useAction.ts';

interface Props {
  id: number;
  /** The flags changed: re-read the inbox. */
  onChanged: () => void;
  /** With two panels it closes with "<- Bandeja de entrada" (back to the list) instead of the cross. */
  backToList: boolean;
  onClose: () => void;
  /** After archiving it, taking it out of the archive or deleting it (focus goes to the row that takes its place, not its own). */
  onGone: (id: number) => void;
  /** The open message `id` was deleted and `next`, of its conversation, opens in its place. */
  onReplaced: (id: number, next: number) => void;
  /** One of ours was deleted from the conversation: "Enviados" is re-read. */
  onSentDeleted: (id: number) => void;
  /** Opened from the archive: "Sacar del archivo" instead of "Archivar", and "<- Archivo". */
  archived: boolean;
  /** The mail domain: only a sender of it can be answered (`null` if unknown). */
  domain: string | null;
  /** "Responder": opens the form with the sender and "Re: subject". */
  onReply: (seed: ReplySeed) => void;
}

type Marks = { archived?: boolean; deleted?: boolean };

/** What "Borrar" is asking about: the conversation (or the message alone), by the ids counted in the dialog, or one
 *  message of the conversation. */
type Deleting = { kind: 'all'; ids: number[] } | { kind: 'one'; item: ThreadItem };

/** Is anything left to show after sanitising? (visible text or some image) */
function hasVisibleContent(clean: string): boolean {
  if (clean.trim() === '') return false;
  const doc = new DOMParser().parseFromString(clean, 'text/html');
  return (doc.body.textContent ?? '').trim() !== '' || doc.body.querySelector('img') !== null;
}

interface HtmlView {
  srcDoc: string | null;
  links: LinkList;
  /** Remote images the HTML carried (not loaded: only noted). */
  remoteImages: number;
}

/**
 * Clean HTML in `srcdoc` (or `null` if nothing visible remains), its links and how many remote images it carried. `images`
 * are ONLY the inline images already known to decode (`useDecodableImages`), never the core's as they come.
 */
function useHtmlView(html: string | null, images: readonly InlineImageView[]): HtmlView {
  // The sanitiser and the `srcdoc` write texts ("imagen no disponible"...): with another language they must be rebuilt.
  const locale = useLocale();
  return useMemo(() => {
    if (html == null) return NO_HTML;
    const { html: clean, remoteImages, ...links } = sanitizeHtml(html, images);
    return hasVisibleContent(clean) ? { srcDoc: cleanToSrcDoc(clean), links, remoteImages } : NO_HTML;
  // oxlint-disable-next-line react-hooks/exhaustive-deps -- the language is not read inside, but it changes the text produced.
  }, [html, images, locale]);
}

const NO_LINKS: LinkList = { links: [], omitted: 0 };
const NO_HTML: HtmlView = { srcDoc: null, links: NO_LINKS, remoteImages: 0 };
const NO_IMAGES: readonly InlineImageView[] = [];
/** While the message loads (or its images are checked) there is nothing to sanitise or show. */
const NOT_LOADED: Pick<MessageDetail, 'html' | 'text' | 'unreadable'> = { html: null, text: null, unreadable: false };

/**
 * The message's inline images that can be decoded, or `null` while checking. They are checked in the app, before
 * painting: one that does not decode is treated as not delivered ("imagen no disponible"). With no HTML nothing is
 * checked, and only the ones the HTML cites (the rest are not painted); the size limits live in `images.ts`.
 */
function useDecodableImages(html: string | null, inline: readonly InlineImageView[] | null): readonly InlineImageView[] | null {
  const wanted = useMemo(() => (inline === null ? null : html == null ? NO_IMAGES : citedImages(html, inline)), [html, inline]);
  const [checked, setChecked] = useState<{ from: readonly InlineImageView[]; ok: InlineImageView[] } | null>(null);
  useEffect(() => {
    if (wanted === null || wanted.length === 0) return;
    let cancelled = false;
    void decodableImages(wanted, decodeInBrowser).then((ok) => {
      if (!cancelled) setChecked({ from: wanted, ok });
    });
    return () => {
      cancelled = true;
    };
  }, [wanted]);
  if (wanted === null || wanted.length === 0) return wanted;
  return checked?.from === wanted ? checked.ok : null;
}

/** What is seen of the message: the body that applies (`null` while loading), whether it can be toggled and the links of THAT body. */
interface View {
  kind: BodyKind | null;
  toggle: boolean;
  srcDoc: string | null;
  text: string | null;
  links: LinkList;
  /** Blocked remote images of the HTML in view (0 if the text is shown). */
  remoteImages: number;
  /** Inline images actually shown (those that decode, only with the HTML in view): they label "Adjuntos". */
  shownImages: readonly InlineImageView[];
}

function useView(detail: MessageDetail | null, asText: boolean): View {
  const images = useDecodableImages(detail?.html ?? null, detail?.inlineImages ?? null);
  const ready = detail !== null && images !== null;
  const { html, text: rawText, unreadable } = ready ? detail : NOT_LOADED;
  const { srcDoc, links, remoteImages } = useHtmlView(html, images ?? NO_IMAGES);
  const text = usableText(rawText);
  const textLinks = useMemo(() => extractTextLinks(text ?? ''), [text]);
  const state = { unreadable, hasHtml: srcDoc !== null, hasText: text !== null, asText };
  const kind = ready ? bodyKind(state) : null;
  const papel = kind === 'papel';
  const shownImages = papel && images !== null ? images : NO_IMAGES;
  return { kind, toggle: canToggle(state), srcDoc, text, links: papel ? links : textLinks, remoteImages: papel ? remoteImages : 0, shownImages };
}

/** Loads message `id`, marks it read and knows how to archive it, take it out of the archive or delete it. */
function useMessage({ id, archived, onChanged, onGone, onReplaced, onSentDeleted }: Pick<Props, 'id' | 'archived' | 'onChanged' | 'onGone' | 'onReplaced' | 'onSentDeleted'>) {
  const [detail, setDetail] = useState<MessageDetail | null>(null);
  // Its conversation (`null` until read, or if it cannot be read: then the message alone).
  const [thread, setThread] = useState<ThreadView | null>(null);
  // Its conversation was read, or could not be: until then nobody knows how many messages an action reaches.
  const [threadRead, setThreadRead] = useState(false);
  // The load failed: the message is not shown, but it can still be archived or deleted (flags do not need the body;
  // otherwise a message that fails to load would stay in the list forever).
  const [failed, setFailed] = useState(false);
  const { error, run } = useAction();
  const marking = useRef(false);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      const d = await run(() => api.getMessage(id));
      if (cancelled) return;
      if (!d) {
        setFailed(true);
        return;
      }
      setDetail(d);
      const conversation = await api.getThread(id).catch(() => null);
      if (cancelled) return;
      setThread(conversation);
      setThreadRead(true);
      // Only the message that is open is read; the folded ones of its conversation, when they are opened (`Conversation`).
      if (!d.summary.isRead) {
        await run(() => api.setFlagsMany([id], { isRead: true }));
        onChanged();
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [id, run, onChanged]);

  // "Archivar", "Sacar del archivo" and "Borrar" act on the whole conversation in this list.
  const targets = useMemo(() => conversationTargets(thread, id, archived), [thread, id, archived]);

  async function mark(flags: Marks, ids: readonly number[] = targets) {
    // "Archivar" and "Borrar" are not disabled meanwhile (a disabled button loses focus and never recovers it):
    // a second press while the first still runs does nothing.
    if (marking.current) return;
    marking.current = true;
    const ok = await run(async () => {
      await api.setFlagsMany([...ids], flags);
      return true;
    });
    marking.current = false;
    if (ok) {
      onChanged();
      onGone(id);
    }
  }

  /** Deletes one message of the conversation, received or sent. The reader goes on with what is left: the same message,
   *  or the newest one of this list if the open one was deleted. `true` if it was deleted and the reader stays. */
  async function removeOne(item: ThreadItem): Promise<boolean> {
    if (marking.current) return false;
    marking.current = true;
    const messageId = item.message.id;
    const ok = await run(async () => {
      await (item.kind === 'sent' ? api.deleteSent(messageId) : api.setFlagsMany([messageId], { deleted: true }));
      return true;
    });
    if (!ok) {
      marking.current = false;
      return false;
    }
    if (item.kind === 'sent') onSentDeleted(messageId);
    else onChanged();
    const left = await api.getThread(id).catch(() => thread && withoutItem(thread, item));
    marking.current = false;
    if (item.kind === 'received' && messageId === id) {
      const next = nextOpen(left, id, archived);
      if (next === null) onGone(id);
      else onReplaced(id, next);
      return false;
    }
    setThread(left);
    return true;
  }

  /** A folded received message of the conversation was opened: it is read now. */
  const readFolded = useCallback(
    async (messageId: number) => {
      if (await run(() => api.setFlagsMany([messageId], { isRead: true }).then(() => true))) onChanged();
    },
    [run, onChanged],
  );

  return { detail, thread, loaded: threadRead || failed, targets, error, mark, removeOne, readFolded };
}

/**
 * Reader focus. On opening it goes to the reader (Main mounts it with `key={id}`: each message starts from scratch);
 * when the mail arrives it moves to its body, where Page Down and the arrows scroll. Only if it is still in the reader: if
 * meanwhile the user went elsewhere (another row, the menu, a bar button), it is not taken away.
 */
function useReaderFocus(kind: BodyKind | null) {
  const lector = useRef<HTMLElement>(null);
  const body = useRef<HTMLElement | null>(null);
  const setBody = useCallback((element: HTMLElement | null) => {
    body.current = element;
  }, []);

  useEffect(() => {
    lector.current?.focus();
  }, []);
  useEffect(() => {
    if (focusTarget(kind) === 'cuerpo' && document.activeElement === lector.current) body.current?.focus();
  }, [kind]);

  return { lector, setBody };
}

const BUTTON = 'button button-small button-outline-weak nm-btn';
/** "Archivar" and "Borrar": only their icon, with the name for the screen reader and as the tooltip. */
const ROUND = `${BUTTON} button-for-icon`;
const QUIET = 'button button-small button-ghost-weak nm-btn';

/** "Responder" (or, with `all`, "Responder a todos": the sender and the rest of the list). Only a NightMail sender can
 *  be answered: otherwise the button is still there, marked as unavailable (`aria-disabled`, so it can still be
 *  reached with Tab) and it says why (tooltip and description). */
function ReplyButton({ detail, live, domain, all = false, onReply }: { detail: MessageDetail; live: MessageDetail['summary'] | null; domain: string | null; all?: boolean; onReply: (seed: ReplySeed) => void }) {
  const noteId = useId();
  // The same verdict the seal shows (`live`, from one `useLiveSeal`): a sender still being checked may end up proven false
  // while the message is open. If the message is gone, there is nothing to answer.
  const target: ReplyTarget = live ? replyTarget(live, domain) : { ok: false, reason: 'unknown' };
  const words = t().screensMail.reader;
  const blocked = target.ok === false ? replyBlockedText(target.reason) : null;
  const label = all ? words.replyAll : words.reply;
  return (
    <>
      <button
        type="button"
        className={BUTTON}
        // Focus returns here if the reply is discarded (`useCompose` in Main.tsx).
        data-nm-responder=""
        aria-disabled={blocked ? true : undefined}
        aria-describedby={blocked ? noteId : undefined}
        title={blocked ?? label}
        onClick={() => {
          if (!target.ok) return;
          const { addrKey, id, subject } = detail.summary;
          const to = all ? replyAllTargets(target.to, detail.to, domain) : [target.to];
          onReply({ addrKey, to, subject: replySubject(subject), replyTo: id });
        }}
      >
        <Icon name={all ? 'reply-all' : 'reply'} className="nm-ic" />
        <span className="nm-lector__rotulo">{label}</span>
      </button>
      {blocked && (
        <span id={noteId} className="sr-only">
          {blocked}
        </span>
      )}
    </>
  );
}

interface BarProps {
  /** "Responder", once the message has loaded. */
  reply: ReactNode;
  /** Loading has finished, its conversation included (well or with an error): it can be archived (or taken out of the archive) and deleted. */
  loaded: boolean;
  /** From the archive: "Sacar del archivo" and "<- Archivo". */
  archived: boolean;
  /** "Archivar" and "Borrar" reach more than the open message: "Borrar" says so. */
  several: boolean;
  /** "Responder a todos" is there too. */
  replyAll: boolean;
  toggle: boolean;
  asText: boolean;
  onMark: (flags: Marks) => void;
  /** "Borrar": opens the confirmation (`DeleteDialog`). */
  onDelete: () => void;
  onToggle: () => void;
  backToList: boolean;
  onClose: () => void;
}

/** Leaves the message: "Cerrar" or, with two panels, "<- Bandeja de entrada" or "<- Archivo". It is seen first in the bar
 *  (CSS `order`), away from the button that closes the window, but comes last in the document: so it remains the last Tab
 *  stop before the paper and, from inside the iframe, Shift+Tab and Enter return to the list (Esc does not leave the
 *  paper: `nav.ts`, `escapeCloses`). */
function Leave({ loaded, archived, backToList, onClose }: { loaded: boolean; archived: boolean; backToList: boolean; onClose: () => void }) {
  const words = t().screensMail.reader;
  return (
    <>
      {loaded && <span className="nm-lector__sep" aria-hidden="true" />}
      {backToList ? (
        <button type="button" className={`${QUIET} nm-lector__volver`} title={archived ? words.backToArchive : words.backToInbox} onClick={onClose}>
          <Icon name="arrow-left" className="nm-ic" />
          <span className="nm-lector__rotulo">
            <span className="sr-only">{words.backPrefix(archived)}</span>
            {archived ? t().mail.inbox.archiveTitle : t().mail.inbox.title}
          </span>
        </button>
      ) : (
        <button type="button" className={`${QUIET} button-for-icon nm-lector__volver`} title={words.close} onClick={onClose}>
          <Icon name="cross" className="nm-ic" />
          <span className="sr-only">{words.close}</span>
        </button>
      )}
    </>
  );
}

/** Reader bar. "Cerrar" (or "<- Bandeja de entrada") is always there and in the same place, and is the last Tab stop before
 *  the mail; the rest appears when loading finishes. "Borrar" asks first (no trash). In a narrow reader the buttons with
 *  words keep only their icon too (app.css, `nm-lector__rotulo`). */
function Bar({ reply, loaded, archived, several, replyAll, toggle, asText, onMark, onDelete, onToggle, backToList, onClose }: BarProps) {
  const words = t().screensMail.reader;
  const archive = archived ? words.unarchive : words.archive;
  const remove = several ? words.deleteConversation : words.delete;
  const view = asText ? words.viewAsHtml : words.viewAsText;
  return (
    <div className={classes('nm-lector__barra', replyAll && 'nm-lector__barra--larga')}>
      {reply}
      {loaded && (
        <>
          <button type="button" className={ROUND} title={archive} onClick={() => onMark({ archived: !archived })}>
            <Icon name={archived ? 'inbox' : 'archive-box'} className="nm-ic" />
            <span className="sr-only">{archive}</span>
          </button>
          <button type="button" className={ROUND} title={remove} onClick={onDelete}>
            <Icon name="trash" className="nm-ic" />
            <span className="sr-only">{remove}</span>
          </button>
        </>
      )}
      {toggle && (
        <button type="button" className={`${QUIET} nm-lector__formato`} title={view} onClick={onToggle}>
          <Icon name={asText ? 'code' : 'text-align-left'} className="nm-ic" />
          <span className="nm-lector__rotulo">{view}</span>
        </button>
      )}
      <Leave loaded={loaded} archived={archived} backToList={backToList} onClose={onClose} />
    </div>
  );
}

/** The command's error for a message that does not exist (`CoreError` `notFound`). */
function isNotFound(error: unknown): boolean {
  return typeof error === 'object' && error !== null && (error as { code?: unknown }).code === 'notFound';
}

/**
 * The message's summary for the seal: while its sender is still being checked, read again after each sync round (the
 * `synced` event: only a round can settle it), so the open message shows the verdict (within some 10 minutes).
 * Stops at the verdict. `null` once the message no longer exists (`notFound`: it gave way to a verified copy, or its
 * address was given up): then no seal is shown, and the list, refreshed by the same round, no longer has it. Any other
 * failure to read it is passing: the last seal known stays, and the next round reads it again.
 */
function useLiveSeal(summary: MessageDetail['summary'] | null): MessageDetail['summary'] | null {
  type Summary = MessageDetail['summary'];
  const [fresh, setFresh] = useState<{ id: Summary['id']; summary: Summary | null } | null>(null);
  const id = summary?.id;
  const current = fresh !== null && fresh.id === id ? fresh.summary : summary;
  // Only end-to-end mail is ever being checked: our domain does not matter here.
  const checking = current !== null && senderSeal(current, null) === 'checking';
  useEffect(() => {
    if (!checking || id === undefined) return;
    let stopped = false;
    const unlisten = listen<AppEvent>('nightmail', (event) => {
      if (event.payload.kind !== 'synced') return;
      api.getMessage(id).then(
        (detail) => {
          if (!stopped) setFresh({ id, summary: detail.summary });
        },
        (error: unknown) => {
          if (!stopped && isNotFound(error)) setFresh({ id, summary: null });
        },
      );
    });
    return () => {
      stopped = true;
      void unlisten.then((stop) => stop());
    };
  }, [checking, id]);
  return current;
}

/** The sender seal: a quiet line if the sender was checked or is still being checked (an address created a moment
 *  ago), a sober notice if it arrived sealed but its sender is not in the registry, a serious one if it is proven not
 *  authentic (sealed, but sent to someone else or with a signature that does not match) or says it comes from
 *  NightMail without being end-to-end mail (forged), nothing for other SMTP mail. */
function SealNote({ live, domain }: { live: MessageDetail['summary'] | null; domain: string | null }) {
  const words = t().screensMail.reader;
  if (live === null) return null;
  const seal = senderSeal(live, domain);
  if (seal === 'forged') {
    return (
      <div className="nm-lector__aviso">
        <Aviso tone="atencion">
          <p>
            <strong>{words.sealForged}</strong>
          </p>
          <p>{words.sealForgedDetail}</p>
        </Aviso>
      </div>
    );
  }
  // The quiet lines (verified, checking, arrived unencrypted) have their own line under the addresses (`SenderMark`).
  if (seal === 'verified' || seal === 'checking' || seal === 'none' || seal === 'unchecked') return null;
  if (seal === 'notAuthentic') {
    return (
      <div className="nm-lector__aviso">
        <Aviso tone="atencion">
          <p>
            <strong>{words.sealNotAuthentic}</strong>
          </p>
          <p>{notAuthenticReason(live.senderProblem)}</p>
        </Aviso>
      </div>
    );
  }
  if (seal === 'unverified') {
    return (
      <div className="nm-lector__aviso">
        <Aviso tone="info">
          <p>
            <strong>{words.sealUnverifiedTitle}</strong>
          </p>
          <p>{words.sealUnverified}</p>
        </Aviso>
      </div>
    );
  }
  return null;
}

/** The mark of who sent it, a line under the addresses in the app's own header. Never inside the sender's paper, which
 *  has the app's strip above it: a mail that draws a line like this one draws it plainly inside its own part. End to end
 *  with the sender checked, still checking, or from outside NightMail (SMTP mail, not end to end: a mark that always says it arrived unencrypted, and an «i» that explains it). Nothing
 *  for the serious cases, which have their notice under the header (`SealNote`). */
function SenderMark({ live, domain }: { live: MessageDetail['summary'] | null; domain: string | null }) {
  const words = t().screensMail.reader;
  if (live === null) return null;
  const seal = senderSeal(live, domain);
  if (seal === 'none') {
    return (
      <span className="nm-lector__sello nm-lector__sello--claro">
        <span>{words.sealPlainShort}</span>
        <InfoTip label={words.sealPlainInfo} text={words.sealPlain} />
      </span>
    );
  }
  const mark =
    seal === 'verified'
      ? { icon: 'checkmark-circle' as const, text: words.sealVerified }
      : seal === 'checking'
        ? { icon: 'espera' as const, text: words.sealChecking }
        : seal === 'unchecked'
          ? { icon: 'exclamation-circle' as const, text: words.sealUnchecked }
          : null;
  if (mark === null) return null;
  return (
    <span className={classes('nm-lector__sello', seal === 'verified' && 'nm-lector__sello--bien', seal === 'unchecked' && 'nm-lector__sello--claro')}>
      <Icon name={mark.icon} className="nm-ic" />
      <span>{mark.text}</span>
    </span>
  );
}

/** Subject and message details. Addresses go in monospace (rule of `format.ts`: the address is always shown). */
function Header({ detail, live, domain }: { detail: MessageDetail; live: MessageDetail['summary'] | null; domain: string | null }) {
  const { from, subject, receivedAt, signedAt } = detail.summary;
  // The date the sender signed (end-to-end mail only): the server's time when it was sent, not something the server
  // that delivers it can change.
  const far = signedFarFromArrival(signedAt, receivedAt);
  const words = t().screensMail.reader;
  return (
    <header className="nm-lector__cab">
      <h1 className="nm-lector__asunto">{subject ?? words.noSubject}</h1>
      <div className="nm-lector__gente">
        <Avatar address={senderAddress(from)} large />
        <dl className="nm-meta">
          <div className="nm-meta__uno">
            <dt>{words.from}</dt>
            <dd>
              <span className="text-monospace">{senderAddress(from)}</span>
            </dd>
          </div>
          {detail.to.length > 0 && (
            <div className="nm-meta__dos">
              <dt>{words.to}</dt>
              <dd>
                <span className="text-monospace">{detail.to.join(', ')}</span>
              </dd>
            </div>
          )}
          <div className="nm-meta__uno nm-meta__fecha">
            <dt className="sr-only">{words.date}</dt>
            <dd>{formatReceived(mailDate(detail.summary))}</dd>
          </div>
        </dl>
      </div>
      <SenderMark live={live} domain={domain} />
      {far && signedAt !== null && (
        <div className="nm-lector__aviso">
          <Aviso tone="atencion">
            <p>{words.writtenLongBefore(formatReceived(signedAt), formatReceived(receivedAt))}</p>
          </Aviso>
        </div>
      )}
      <SealNote live={live} domain={domain} />
    </header>
  );
}

/** In `tauri dev` the app's CSP is not applied: only the sanitiser and the `srcdoc` CSP protect. */
function DevNotice() {
  if (!import.meta.env.DEV) return null;
  return (
    <p className="nm-lector__nota">
      <Icon name="info-circle" className="nm-ic" />
      <span>{t().screensMail.reader.devMode}</span>
    </p>
  );
}

/** "N imágenes remotas bloqueadas...": there is no button to load them: the mail never requests anything from the network. */
function RemoteImagesNote({ count }: { count: number }) {
  const note = remoteImagesNote(count);
  if (note === null) return null;
  return (
    <p className="nm-lector__nota">
      <Icon name="info-circle" className="nm-ic" />
      <span>{note}</span>
    </p>
  );
}

/** Notices about the mail: the load, archive or delete error, and "mensaje incompleto". Nothing if there are none. */
function Notices({ error, truncated }: { error: string | null; truncated: boolean }) {
  if (!error && !truncated) return null;
  return (
    <div className="nm-lector__aviso nm-pila nm-pila--s">
      <ErrorAviso message={error} />
      {truncated && (
        <Aviso tone="atencion">
          <p>{t().screensMail.reader.truncated}</p>
        </Aviso>
      )}
    </div>
  );
}

interface BodyProps extends Pick<View, 'kind' | 'srcDoc' | 'text'> {
  /** The scrollable body (the iframe or the text) is pointed here to receive focus. */
  bodyRef: (element: HTMLElement | null) => void;
}

/**
 * The mail. HTML goes in its iframe: `sandbox=""` (no scripts, no same origin, no forms, no new windows and
 * no navigating the window) and only via `srcDoc`, which comes from the sanitiser and carries its CSP in front (`srcdoc.ts`). Do not add
 * `allow-*` or `src`: a test prevents it. Text goes as is (React escapes it).
 */
function Body({ kind, srcDoc, text, bodyRef }: BodyProps) {
  if (kind === 'papel' && srcDoc !== null) {
    return (
      <div className="nm-papel">
        {/* The app's own frame around the sender's paper: a strip the mail cannot paint over, so whatever the mail
            draws at its top (a fake seal, a fake notice of the app) is plainly inside the sender's part. */}
        <p className="nm-papel__cab" aria-hidden="true">
          {t().screensMail.reader.paperLabel}
        </p>
        <iframe ref={bodyRef} sandbox="" srcDoc={srcDoc} title={t().screensMail.reader.contentTitle} tabIndex={0} />
      </div>
    );
  }
  if (kind === 'texto') {
    return (
      <pre ref={bodyRef} className="nm-texto" tabIndex={0}>
        {text}
      </pre>
    );
  }
  if (kind === 'ilegible') {
    return (
      <div className="nm-lector__hueco">
        <div className="nm-pila nm-pila--s">
          <p>
            <strong>{t().screensMail.reader.unreadable}</strong>
          </p>
        </div>
      </div>
    );
  }
  return (
    <div className="nm-lector__hueco">
      <p>{t().screensMail.reader.noContent}</p>
    </div>
  );
}

export function Reader({ id, onChanged, backToList, onClose, onGone, onReplaced, onSentDeleted, archived, domain, onReply }: Props) {
  const { detail, thread, loaded, targets, error, mark, removeOne, readFolded } = useMessage({ id, archived, onChanged, onGone, onReplaced, onSentDeleted });
  const [asText, setAsText] = useState(false);
  const view = useView(detail, asText);
  const live = useLiveSeal(detail?.summary ?? null);
  const { lector, setBody } = useReaderFocus(view.kind);
  const [deleting, setDeleting] = useState<Deleting | null>(null);
  const entrance = useEntrance(READER_ENTRY);
  // The row of a message deleted from the conversation leaves with the focus: it goes to the row that takes its place or,
  // with no conversation left to show, to the reader. Only if nothing else took it meanwhile.
  const focusAfter = useRef<{ row: string | null } | null>(null);
  useEffect(() => {
    const after = focusAfter.current;
    if (after === null) return;
    focusAfter.current = null;
    if (document.activeElement !== document.body) return;
    const row = after.row === null ? null : lector.current?.querySelector<HTMLElement>(`[data-nm-borrar="${after.row}"]`);
    (row ?? lector.current)?.focus();
  }, [thread, lector]);
  // It closes before deleting: focus returns to "Borrar" and, if it succeeds, Main sends it to the neighbouring row.
  const deleteNow = async () => {
    setDeleting(null);
    if (deleting === null) return;
    if (deleting.kind === 'all') {
      await mark({ deleted: true }, deleting.ids);
      return;
    }
    focusAfter.current = { row: thread && itemAfter(threadItems(thread), deleting.item) };
    if (!(await removeOne(deleting.item))) focusAfter.current = null;
  };
  const sentWords = t().screensMail.sent;

  return (
    <article
      ref={lector}
      className={classes('nm-lector', entrance.entering && 'nm-lector--entra')}
      aria-label={t().screensMail.reader.openMessage}
      tabIndex={-1}
      onAnimationEnd={entrance.onAnimationEnd}
    >
      <Bar
        reply={
          detail && (
            <>
              <ReplyButton detail={detail} live={live} domain={domain} onReply={onReply} />
              {detail.to.length > 1 && <ReplyButton detail={detail} live={live} domain={domain} all onReply={onReply} />}
            </>
          )
        }
        loaded={loaded}
        archived={archived}
        several={targets.length > 1}
        replyAll={(detail?.to.length ?? 0) > 1}
        toggle={view.toggle}
        asText={asText}
        onMark={mark}
        onDelete={() => setDeleting({ kind: 'all', ids: targets })}
        onToggle={() => setAsText((v) => !v)}
        backToList={backToList}
        onClose={onClose}
      />
      {thread && <Conversation thread={thread} currentId={id} onRead={readFolded} onDelete={(item) => setDeleting({ kind: 'one', item })} />}
      {detail && <Header detail={detail} live={live} domain={domain} />}
      {detail && view.kind !== 'ilegible' && <DevNotice />}
      <RemoteImagesNote count={view.remoteImages} />
      <Notices error={error} truncated={detail?.truncated ?? false} />
      {/* `kind` is `null` while the images are checked: neither the body nor "sin contenido" yet. */}
      {detail && view.kind !== null && (
        <>
          <Body kind={view.kind} srcDoc={view.srcDoc} text={view.text} bodyRef={setBody} />
          {/* At the foot, folded: the links of the body in view and the attachments. */}
          <MessageLinks key={view.kind} list={view.links} />
          <Attachments attachments={detail.attachments} shownImages={view.shownImages} />
        </>
      )}
      {/* Confirm "Borrar": at the end, so it does not come between the bar and its notices. */}
      {deleting && (
        <DeleteDialog
          count={deleting.kind === 'all' ? deleting.ids.length : 1}
          words={deleting.kind === 'one' && deleting.item.kind === 'sent' ? { title: sentWords.deleteTitle, text: sentWords.deleteText, button: sentWords.delete } : undefined}
          onYes={() => void deleteNow()}
          onNo={() => setDeleting(null)}
        />
      )}
    </article>
  );
}
