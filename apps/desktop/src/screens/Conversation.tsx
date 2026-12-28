// The conversation of the open message: every message of it, received and sent, oldest first, each folded
// to one line (who, when, first words). A folded one opens in place to show its text; the open message itself is
// marked and shown in full below. Mail in a conversation is always end-to-end mail between NightMail addresses (text
// only, `store::threads`), so the text is painted by the app (React escapes it), never as HTML.
import { useId, useState } from 'react';
import { api } from '../api.ts';
import type { ThreadView } from '../bindings/ThreadView.ts';
import { Icon } from '../components/Icon.tsx';
import { statusIcon, statusText } from '../compose.ts';
import { isUnread, itemKey, threadItems, type ThreadItem } from '../conversation.ts';
import { formatReceived, formatShortDate, senderAddress } from '../format.ts';
import { t } from '../i18n/index.ts';
import { classes } from '../pieces.ts';

/** The text of a folded message, read when it is opened: `null` while it is read. */
type Texts = Record<string, string | null>;

async function loadText(item: ThreadItem): Promise<string> {
  if (item.kind === 'sent') return (await api.getSent(item.message.id)).body;
  const detail = await api.getMessage(item.message.id);
  return detail.text ?? '';
}

function Item({ item, current, unread, text, onToggle, onDelete }: { item: ThreadItem; current: boolean; unread: boolean; text: string | null | undefined; onToggle: () => void; onDelete: () => void }) {
  const words = t().screensMail.reader;
  const bodyId = useId();
  const who = item.kind === 'sent' ? words.conversationYou : senderAddress(item.message.from);
  const deleteLabel = item.kind === 'sent' ? words.conversationDeleteOwn : words.conversationDelete(who);
  const open = text !== undefined;
  const preview = item.kind === 'received' ? item.message.preview : null;
  const head = (
    <>
      <span className="nm-hilo__quien">
        {item.kind === 'sent' && <Icon name={statusIcon(item.message.status)} className="nm-ic" />}
        {item.kind === 'sent' && <span className="sr-only">{`${statusText(item.message.status)}. `}</span>}
        {who}
        {unread && <span className="sr-only">{`. ${words.conversationUnread}`}</span>}
      </span>
      <time className="nm-hilo__cuando" dateTime={new Date(item.at * 1000).toISOString()} title={formatReceived(item.at)}>
        {formatShortDate(item.at)}
      </time>
      {current ? <span className="nm-hilo__resumen">{words.conversationOpen}</span> : !open && preview && <span className="nm-hilo__resumen">{preview}</span>}
    </>
  );
  return (
    <li className={classes('nm-hilo__item', current && 'nm-hilo__item--actual', unread && 'nm-hilo__item--nuevo')}>
      <div className="nm-hilo__fila">
        {current ? (
          <div className="nm-hilo__cab" aria-current="true">
            {head}
          </div>
        ) : (
          <button
            type="button"
            className="nm-hilo__cab"
            aria-expanded={open}
            aria-controls={open ? bodyId : undefined}
            aria-label={open ? words.conversationHide(who) : words.conversationShow(who)}
            onClick={onToggle}
          >
            {head}
          </button>
        )}
        <button
          type="button"
          className="button button-small button-ghost-weak button-for-icon nm-btn nm-hilo__borrar"
          data-nm-borrar={itemKey(item)}
          title={deleteLabel}
          aria-label={deleteLabel}
          onClick={onDelete}
        >
          <Icon name="trash" className="nm-ic" />
        </button>
      </div>
      {open && (
        <div id={bodyId} className="nm-hilo__texto">
          {text === null ? words.conversationLoading : text.trim() === '' ? words.conversationEmpty : text}
        </div>
      )}
    </li>
  );
}

/** The conversation, only when it has more than the open message. Only what is read is marked read: opening the
 *  conversation marks the open message (`Reader`), and opening a folded unread one marks that one (`onRead`). Each
 *  message has its own "Borrar" (`onDelete`: the reader asks first). */
export function Conversation({ thread, currentId, onRead, onDelete }: { thread: ThreadView; currentId: number; onRead: (id: number) => void; onDelete: (item: ThreadItem) => void }) {
  const items = threadItems(thread);
  const [texts, setTexts] = useState<Texts>({});
  // Received messages read in this reader: the thread was loaded before, so their `isRead` is old.
  const [read, setRead] = useState<ReadonlySet<number>>(new Set());
  if (items.length < 2) return null;

  async function toggle(item: ThreadItem) {
    const key = itemKey(item);
    if (texts[key] !== undefined) {
      setTexts(({ [key]: _, ...rest }) => rest);
      return;
    }
    if (isUnread(item, read)) {
      const messageId = item.message.id;
      setRead((all) => new Set(all).add(messageId));
      onRead(messageId);
    }
    setTexts((all) => ({ ...all, [key]: null }));
    let text: string;
    try {
      text = await loadText(item);
    } catch {
      text = t().screensMail.reader.unreadable;
    }
    // Still open (it may have been folded again meanwhile): then its text.
    setTexts((all) => (key in all ? { ...all, [key]: text } : all));
  }

  return (
    <section className="nm-hilo" aria-label={t().screensMail.reader.conversation(items.length)}>
      <h2 className="nm-hilo__titulo">{t().screensMail.reader.conversation(items.length)}</h2>
      <ol className="nm-hilo__lista">
        {items.map((item) => (
          <Item
            key={itemKey(item)}
            item={item}
            current={item.kind === 'received' && item.message.id === currentId}
            unread={item.message.id !== currentId && isUnread(item, read)}
            text={texts[itemKey(item)]}
            onToggle={() => void toggle(item)}
            onDelete={() => onDelete(item)}
          />
        ))}
      </ol>
    </section>
  );
}
