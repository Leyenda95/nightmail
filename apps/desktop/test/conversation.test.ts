// Conversations: one row per conversation in the lists, the order of the reader's conversation and what a
// whole-conversation action reaches. `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { MessageView } from '../src/bindings/MessageView.ts';
import type { SentView } from '../src/bindings/SentView.ts';
import { conversationTargets, isUnread, threadItems } from '../src/conversation.ts';
import { conversations, membersOf } from '../src/inbox.ts';

const msg = (id: number, threadId: number, isRead = true, extra: Partial<MessageView> = {}): MessageView => ({
  id,
  addrKey: 'aa',
  receivedAt: id * 10,
  from: null,
  subject: null,
  sentAt: null,
  preview: null,
  isRead,
  starred: false,
  archived: false,
  deleted: false,
  e2e: true,
  senderVerified: true,
  senderChecking: false,
  senderProblem: null,
  threadId,
  ...extra,
} as MessageView);

const sent = (id: number, sentAt: number): SentView => ({ id, sentAt } as SentView);

test('one row per conversation, in the place of its newest, unread if any of it is, with its members', () => {
  // Newest first, as the core returns them.
  const rows = conversations([msg(9, 1), msg(8, 2, false), msg(7, 1, false), msg(6, 3), msg(5, 1)]);
  assert.deepEqual(rows.map((r) => [r.id, r.count, r.members, r.isRead]), [
    [9, 3, [9, 7, 5], false],
    [8, 1, [8], false],
    [6, 1, [6], true],
  ]);
});

test('an action on rows reaches every message of their conversations in the list, and no other', () => {
  const rows = conversations([msg(9, 1), msg(8, 2), msg(7, 1), msg(6, 3)]);
  assert.deepEqual(membersOf(rows, [9, 6]), [9, 7, 6]);
  assert.deepEqual(membersOf(rows, [7]), [], 'only a row id counts');
});

test('the reader puts received and sent mail in one line, oldest first', () => {
  const items = threadItems({ received: [msg(1, 1), msg(3, 1)], sent: [sent(1, 20), sent(2, 40)] });
  assert.deepEqual(items.map((i) => `${i.kind}:${i.message.id}`), ['received:1', 'sent:1', 'received:3', 'sent:2']);
});

test('archive or delete from the reader: the conversation in the same list, never deleted ones or the other list', () => {
  const thread = {
    received: [msg(1, 1), msg(2, 1, true, { archived: true }), msg(3, 1, true, { deleted: true }), msg(4, 1)],
    sent: [],
  };
  assert.deepEqual(conversationTargets(thread, 4, false), [1, 4]);
  assert.deepEqual(conversationTargets(thread, 2, true), [2]);
  assert.deepEqual(conversationTargets(null, 4, false), [4], 'without the conversation, the open one');
});

test('in the reader only an unread received message counts as unread, until it is opened there', () => {
  const items = threadItems({ received: [msg(3, 1, false), msg(2, 1, true)], sent: [sent(3, 25)] });
  const unread = (read: Set<number>) => items.map((item) => [item.kind, item.message.id, isUnread(item, read)]);
  assert.deepEqual(unread(new Set()), [
    ['received', 2, false],
    ['sent', 3, false],
    ['received', 3, true],
  ]);
  assert.deepEqual(unread(new Set([3])).map((row) => row[2]), [false, false, false], 'opened here: read');
});
