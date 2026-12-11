// The conversation of the open message, without React: its order and what a whole-conversation action
// reaches. Painted by `screens/Conversation.tsx`.
import type { MessageView } from './bindings/MessageView.ts';
import type { SentView } from './bindings/SentView.ts';
import type { ThreadView } from './bindings/ThreadView.ts';

/** One message of the conversation, received or sent, with the moment it is placed by. */
export type ThreadItem =
  | { kind: 'received'; at: number; message: MessageView }
  | { kind: 'sent'; at: number; message: SentView };

/** Received and sent in one line, oldest first (arrival for received mail, the date we wrote for ours). */
export function threadItems(thread: ThreadView): ThreadItem[] {
  const items: ThreadItem[] = [
    ...thread.received.map((message) => ({ kind: 'received' as const, at: message.receivedAt, message })),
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

/** Whether `item` is a received message still unread (in the reader, `read` holds the ones opened there since the
 *  conversation was loaded). */
export function isUnread(item: ThreadItem, read: ReadonlySet<number>): boolean {
  return item.kind === 'received' && !item.message.isRead && !read.has(item.message.id);
}
