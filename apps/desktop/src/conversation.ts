// The conversation of the open message, without React: its order and what a whole-conversation action
// reaches. Painted by `screens/Conversation.tsx`.
import type { MessageView } from './bindings/MessageView.ts';
import type { SentView } from './bindings/SentView.ts';
import type { ThreadView } from './bindings/ThreadView.ts';
import { mailDate } from './format.ts';
import { neighbor } from './nav.ts';

/** One message of the conversation, received or sent, with the moment it is placed by. */
export type ThreadItem =
  | { kind: 'received'; at: number; message: MessageView }
  | { kind: 'sent'; at: number; message: SentView };

/** Received and sent in one line, oldest first, by the date each is shown with (`mailDate` for received mail, the date we wrote for ours). */
export function threadItems(thread: ThreadView): ThreadItem[] {
  const items: ThreadItem[] = [
    ...thread.received.map((message) => ({ kind: 'received' as const, at: mailDate(message), message })),
    ...thread.sent.map((message) => ({ kind: 'sent' as const, at: message.sentAt, message })),
  ];
  return items.sort((a, b) => a.at - b.at || a.message.id - b.message.id);
}

/** The received messages a whole-conversation action reaches: those of the same list as the open one (inbox or
 *  archive), never one already deleted. Without the conversation, only the open one. */
export function conversationTargets(thread: ThreadView | null, id: number, archived: boolean): number[] {
  if (thread === null) return [id];
  const ids = thread.received.filter((m) => !m.deleted && m.archived === archived).map((m) => m.id);
  return ids.includes(id) ? ids : [id, ...ids];
}

/** The conversation without `item` (what is left when it was deleted and the conversation cannot be read again). */
export function withoutItem(thread: ThreadView, item: ThreadItem): ThreadView {
  if (item.kind === 'sent') return { ...thread, sent: thread.sent.filter((m) => m.id !== item.message.id) };
  return { ...thread, received: thread.received.filter((m) => m.id !== item.message.id) };
}

/** The message that opens once the open one, `id`, is deleted: the newest received one left in the same list (inbox or
 *  archive), which is the one its row shows. `null` if none is left there. */
export function nextOpen(thread: ThreadView | null, id: number, archived: boolean): number | null {
  if (thread === null) return null;
  const left = thread.received.filter((m) => m.id !== id && !m.deleted && m.archived === archived);
  return left.reduce<MessageView | null>((newest, m) => (newest === null || m.receivedAt > newest.receivedAt || (m.receivedAt === newest.receivedAt && m.id > newest.id) ? m : newest), null)?.id ?? null;
}

/** The key of an item in the conversation: the ids of received and sent mail are counted apart. */
export const itemKey = (item: ThreadItem): string => `${item.kind}:${item.message.id}`;

/** The item that takes the focus once `item` is deleted: the next one or, if it was the last, the previous one. */
export function itemAfter(items: readonly ThreadItem[], item: ThreadItem): string | null {
  return neighbor(items.map(itemKey), itemKey(item));
}

/** Whether `item` is a received message still unread (in the reader, `read` holds the ones opened there since the
 *  conversation was loaded). */
export function isUnread(item: ThreadItem, read: ReadonlySet<number>): boolean {
  return item.kind === 'received' && !item.message.isRead && !read.has(item.message.id);
}
