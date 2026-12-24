// Pure rules of writing a mail (`screens/Compose.tsx`) and of the "Enviados" folder (`screens/Sent.tsx`): the checks
// the core will make, done here first so the form can point at the field without going to the network, the texts of
// each state and the shortcuts. No React, so they can be tested with `node --test`.
//
// The checks repeat those of the core (`src-tauri/src/mail/directory.rs`, `parse_address`, and `mail/e2e.rs`,
// `is_subject`, `is_body` and the length of the whole mail). The core checks again when sending: these only save a
// round trip and say which field to fix.
import type { AddressView } from './bindings/AddressView.ts';
import type { Progress } from './bindings/Progress.ts';
import type { SendError } from './bindings/SendError.ts';
import type { SentFailureView } from './bindings/SentFailureView.ts';
import type { SentStatusView } from './bindings/SentStatusView.ts';
import type { IconName } from '@nightmail/icons';
import { describeError } from './errors.ts';
import { formatDateTime } from './format.ts';
import { t } from './i18n/index.ts';
import { senderOf, senderSeal, type SealFlags } from './seal.ts';

/** Largest whole mail, signature included (`MAX_MAIL_LENGTH`): the same 25 MiB the server accepts. */
export const MAIL_LIMIT = 25 * 1024 * 1024;
/** What the mail takes besides its variable fields (`FIXED_LENGTH` in `mail/e2e.rs`, version `0x05`). */
export const MAIL_FIXED = 13 + 1 + 16 + 8 + (32 + 1) + 1 + 2 + 16 + 2 + 4 + 64;
/** Most recipients of one mail (`MAX_RECIPIENTS`). */
export const MAX_RECIPIENTS = 10;
/** The recipient list is padded to one of these tiers times 96 bytes (`RECIPIENT_TIERS`, `RECIPIENT_PADDING_UNIT`). */
const RECIPIENT_TIERS = [1, 4, MAX_RECIPIENTS] as const;
const RECIPIENT_PADDING_UNIT = 96;
/** Longest subject, in UTF-8 bytes (`MAX_SUBJECT_LENGTH`). */
export const SUBJECT_LIMIT = 1024;
/** Longest local part of an address (`MAX_LOCAL_LENGTH`). */
const LOCAL_LIMIT = 64;

/** The mail being written. `fromKey`: the `addrKey` (hex) of the address it goes from. */
export interface Draft {
  fromKey: string;
  to: string;
  subject: string;
  body: string;
  /** The received message a reply answers (its id), or `null`. The core names it in the mail only if the reply still
   *  goes from the address that received it and to the one who wrote it. */
  replyTo: number | null;
}

export const EMPTY_DRAFT: Draft = { fromKey: '', to: '', subject: '', body: '', replyTo: null };

/** The fields of the form, in the order they are seen (the first one with a problem receives focus). */
export const FIELDS = ['from', 'to', 'subject', 'body'] as const;
export type ComposeField = (typeof FIELDS)[number];

/** A problem of a field: a code of the core (its text is that of `errors.ts`) or the empty recipient. */
export type Problem = SendError['code'] | 'empty';
/** A problem of "Para" and, when it is one of its addresses, which (as written, for the message). */
export interface RecipientsProblem {
  problem: Problem;
  address: string | null;
}
export type Problems = Partial<Record<ComposeField, Problem>>;

/** `id` of "Nuevo mensaje" in the sidebar: focus returns there when a new message is discarded. */
export const NEW_MESSAGE_ID = 'nm-nuevo-mensaje';

/** Bytes the text takes in UTF-8 (what the core counts), without building it. A lone surrogate counts as the
 *  replacement character it becomes on the way (3 bytes). */
export function utf8Length(text: string): number {
  let bytes = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    if (c < 0x80) bytes += 1;
    else if (c < 0x800) bytes += 2;
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < text.length && (text.charCodeAt(i + 1) & 0xfc00) === 0xdc00) {
      bytes += 4;
      i++;
    } else bytes += 3;
  }
  return bytes;
}

/** Characters that change how a text looks without being seen (`is_deceptive` in `mail/e2e.rs`): C1 controls, the
 *  bidirectional marks, embeddings, overrides and isolates, and the invisible spaces and operators. ZWNJ and ZWJ
 *  (U+200C, U+200D) are allowed. */
function isDeceptive(c: number): boolean {
  return (
    (c >= 0x80 && c <= 0x9f) ||
    c === 0x61c ||
    c === 0x200b ||
    c === 0x200e ||
    c === 0x200f ||
    (c >= 0x202a && c <= 0x202e) ||
    (c >= 0x2060 && c <= 0x206f) ||
    c === 0xfeff
  );
}

/** The subject is a single line, within its limit and with no hidden characters (`is_subject`). */
export function subjectOk(subject: string): boolean {
  if (utf8Length(subject) > SUBJECT_LIMIT) return false;
  for (let i = 0; i < subject.length; i++) {
    const c = subject.charCodeAt(i);
    if (c < 0x20 || c === 0x7f || c === 0x2028 || c === 0x2029 || isDeceptive(c)) return false;
  }
  return true;
}

/** The body has no hidden characters: tab and line breaks are the only controls, and a byte order mark only as the
 *  very first character (`is_body`). */
export function bodyOk(body: string): boolean {
  const start = body.charCodeAt(0) === 0xfeff ? 1 : 0;
  for (let i = start; i < body.length; i++) {
    const c = body.charCodeAt(i);
    if ((c < 0x20 && c !== 0x09 && c !== 0x0a && c !== 0x0d) || c === 0x7f || isDeceptive(c)) return false;
  }
  return true;
}

/** Is `text` an address of `domain`, as the core reads it (`parse_address`)? Surrounding spaces are ignored and capitals
 *  do not matter. Without a known domain (`null`), only the form is checked. */
export function recipientProblem(text: string, domain: string | null): Problem | null {
  const trimmed = text.trim();
  if (trimmed === '') return 'empty';
  for (let i = 0; i < trimmed.length; i++) {
    const c = trimmed.charCodeAt(i);
    if (c <= 0x20 || c >= 0x7f) return 'recipientInvalid';
  }
  const lower = trimmed.toLowerCase();
  const at = lower.indexOf('@');
  const local = lower.slice(0, at);
  const host = lower.slice(at + 1);
  if (at <= 0 || host === '' || host.includes('@')) return 'recipientInvalid';
  if (domain !== null && host !== domain.toLowerCase()) return 'recipientForeignDomain';
  if (local.length > LOCAL_LIMIT || !/^[a-z0-9._-]+$/.test(local)) return 'recipientInvalid';
  return null;
}

/** The address "Para" stands for. The field carries `@domain` fixed at its end (as when creating an address), so only
 *  the name is typed and the domain is added to it. A text that already has an "@" (a whole address, pasted or from a
 *  reply) goes as it is, and so does any text while the domain is not known. Surrounding spaces do not count. */
export function recipientAddress(to: string, domain: string | null): string {
  const text = to.trim();
  if (text === '' || domain === null || text.includes('@')) return text;
  return `${text}@${domain}`;
}

/** The addresses written in "Para", in order: separated by commas, semicolons or spaces (an address has none). */
export function splitRecipients(to: string): string[] {
  return to.split(/[\s,;]+/).filter((part) => part !== '');
}

/** The addresses "Para" stands for (`recipientAddress` for each), in the order written. */
export function recipientAddresses(to: string, domain: string | null): string[] {
  return splitRecipients(to).map((part) => recipientAddress(part, domain));
}

/** Does "Para" show its fixed `@domain`? With a known domain, while what is typed is one name with no "@" of its own
 *  (with several, each name without "@" still gets the domain, as the help says). */
export const showsDomain = (to: string, domain: string | null): domain is string =>
  domain !== null && !to.includes('@') && !/[,;]/.test(to) && splitRecipients(to).length <= 1;

/** What is wrong with "Para" (nothing if it can be sent): no address, more than the most, one address that is not
 *  one (the first, in order) or the same one twice (the second time). */
export function recipientsProblem(to: string, domain: string | null): RecipientsProblem | null {
  const list = recipientAddresses(to, domain);
  if (list.length === 0) return { problem: 'empty', address: null };
  if (list.length > MAX_RECIPIENTS) return { problem: 'tooManyRecipients', address: null };
  const seen = new Set<string>();
  for (const address of list) {
    const problem = recipientProblem(address, domain);
    if (problem !== null) return { problem, address };
    const key = address.toLowerCase();
    if (seen.has(key)) return { problem: 'recipientRepeated', address };
    seen.add(key);
  }
  return null;
}

/** What "Para" holds when it opens with addresses already (a reply): each one only its name if it is of `domain` (the
 *  field puts the domain), otherwise as it is, separated by commas. */
export function toFieldList(addresses: readonly string[], domain: string | null): string {
  return addresses.map((address) => toFieldText(address, domain)).join(', ');
}

/** What "Para" holds when it opens with an address already (a reply): only the name if the address is of `domain`
 *  (the field puts the domain), otherwise the address as it is. */
export function toFieldText(address: string, domain: string | null): string {
  if (domain === null) return address;
  const suffix = `@${domain.toLowerCase()}`;
  const lower = address.toLowerCase();
  return lower.endsWith(suffix) && lower.length > suffix.length ? address.slice(0, -suffix.length) : address;
}

/** The zero bytes the core puts after a list with addresses of these lengths (`recipient_padding`). */
function recipientPadding(lengths: readonly number[]): number {
  const entries = lengths.reduce((n, length) => n + 33 + length, 0);
  const tier = RECIPIENT_TIERS.find((t) => t >= lengths.length) ?? MAX_RECIPIENTS;
  return Math.max(0, tier * RECIPIENT_PADDING_UNIT - entries);
}

/** The size of the whole mail as the core counts it (`mail_length`): the fixed part, the sender, each recipient and
 *  the list's padding, the subject and the body. `recipients`: the addresses it goes to. */
export function mailSize(draft: Pick<Draft, 'subject' | 'body'>, from: string, recipients: readonly string[]): number {
  const lengths = recipients.map((r) => utf8Length(r.trim().toLowerCase()));
  const list = lengths.reduce((n, length) => n + 33 + length, 0) + recipientPadding(lengths);
  return MAIL_FIXED + utf8Length(from) + list + utf8Length(draft.subject) + utf8Length(draft.body);
}

/** "25 MB": the limit, as the size counter says it. */
export const limitText = (): string => `${MAIL_LIMIT / (1024 * 1024)} MB`;

/** What is wrong in each field (nothing if it can be sent), with "Para" read as the address it stands for
 *  (`recipientAddress`). `from`: the address chosen, or `null` if it is not one of ours that can send. */
export function checkDraft(draft: Draft, domain: string | null, from: string | null): Problems {
  const problems: Problems = {};
  if (from === null) problems.from = 'senderUnavailable';
  const to = recipientsProblem(draft.to, domain);
  if (to !== null) problems.to = to.problem;
  if (!subjectOk(draft.subject)) problems.subject = 'subjectInvalid';
  if (mailSize(draft, from ?? '', recipientAddresses(draft.to, domain)) > MAIL_LIMIT) problems.body = 'messageTooLarge';
  else if (!bodyOk(draft.body)) problems.body = 'bodyInvalid';
  return problems;
}

/** The first field with a problem, in the order they are seen. */
export const firstProblem = (problems: Problems): ComposeField | null => FIELDS.find((f) => problems[f] !== undefined) ?? null;

/** The text of a field's problem, in the current language; `address`: the one of "Para" it is about, if any. */
export function problemText(problem: Problem, address: string | null = null): string {
  const text = problem === 'empty' ? t().screensMail.compose.toEmpty : describeError({ code: problem });
  return address === null ? text : t().screensMail.compose.aboutAddress(text, address);
}

/** A `send_mail` refusal about one recipient (`RecipientError`): which of those sent (`position`) and its code. */
export function recipientRefusal(e: unknown): { position: number; code: SendError['code'] } | null {
  if (typeof e !== 'object' || e === null) return null;
  const { position, error } = e as { position?: unknown; error?: { code?: unknown } };
  if (typeof position !== 'number' || typeof error?.code !== 'string') return null;
  return { position, code: error.code as SendError['code'] };
}

/** What "Enviar" says while sending: that the recipient is being looked up again (an address created a moment ago,
 *  not yet in the registry) when the core says so for this send, otherwise that it is sending. */
export function sendingText(progress: Progress | undefined): string {
  const words = t().screensMail.compose;
  return progress?.stage === 'checkingRecipient' ? words.checkingRecipient : words.sending;
}

/** The field an error of `send_mail` belongs to (it is shown under it), or `null`: it goes above the buttons. */
export function sendErrorField(code: string | null): ComposeField | null {
  switch (code) {
    case 'senderUnavailable':
    case 'senderOutdated':
      return 'from';
    case 'recipientInvalid':
    case 'recipientForeignDomain':
    case 'recipientNotFound':
    case 'recipientUnusable':
    case 'tooManyRecipients':
    case 'recipientRepeated':
      return 'to';
    case 'subjectInvalid':
      return 'subject';
    case 'bodyInvalid':
    case 'messageTooLarge':
      return 'body';
    default:
      return null;
  }
}

/** Our addresses that can send: those with a known name (a restored one without it has no address to write) that
 *  still work (one created with the encryption before this one cannot be answered: `outdated`). */
export function senderAddresses(addresses: readonly AddressView[]): AddressView[] {
  return addresses.filter((a) => a.display !== '' && !a.outdated);
}

/** The address a new message goes from: `preferred` (the inbox in view, or the one that received the message being
 *  answered) if it can send, otherwise the first one. Empty if there is none. */
export function pickFrom(addresses: readonly AddressView[], preferred: string | null): string {
  const usable = senderAddresses(addresses);
  if (preferred !== null && usable.some((a) => a.addrKey === preferred)) return preferred;
  return usable[0]?.addrKey ?? '';
}

/** Has anything been written since the form opened (`seed`)? Then discarding asks first. Spaces do not count. */
export function hasContent(draft: Draft, seed: Draft): boolean {
  return draft.to.trim() !== seed.to.trim() || draft.subject.trim() !== seed.subject.trim() || draft.body.trim() !== seed.body.trim();
}

/** The field that receives focus on opening: the first one still empty (a reply already carries "Para" and "Asunto"). */
export function firstFocus(draft: Pick<Draft, 'to' | 'subject'>): ComposeField {
  if (draft.to.trim() === '') return 'to';
  if (draft.subject.trim() === '') return 'subject';
  return 'body';
}

/** What is needed from a key press (a `KeyboardEvent` satisfies it). */
export interface ComposeKey {
  key: string;
  defaultPrevented: boolean;
  isComposing: boolean;
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}

/** Ctrl+Enter (Cmd+Enter on a Mac) sends from any field; Esc with no modifiers discards (it asks first if anything was
 *  written). Not while an input method is composing a character, nor if someone else already handled the key. */
export function composeKey(e: ComposeKey): 'send' | 'cancel' | null {
  if (e.defaultPrevented || e.isComposing) return null;
  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey) && !e.altKey) return 'send';
  if (e.key === 'Escape' && !(e.altKey || e.ctrlKey || e.metaKey || e.shiftKey)) return 'cancel';
  return null;
}

export { senderOf };

/** Why "Responder" does not work: another service (`external`), an address that cannot be read (`unknown`), or mail
 *  that is not authentic (`forged`): it says it comes from NightMail without being end-to-end mail, or it is
 *  end-to-end mail with proof that it is not what it says (`notAuthentic` seal). */
export type ReplyBlocked = 'external' | 'unknown' | 'forged';

/** Can a received message be answered? Only if its sender is a NightMail address (the one the reply goes to, in
 *  lowercase), it came end to end (`e2e`, NightMail only sends end-to-end mail) and it is not proven false. A sender
 *  still being checked, or only missing from the registry (`unverified`), can be answered. Otherwise, why not. */
export type ReplyTarget = { ok: true; to: string } | { ok: false; reason: ReplyBlocked };

export function replyTarget(message: SealFlags, domain: string | null): ReplyTarget {
  const seal = senderSeal(message, domain);
  if (seal === 'forged' || seal === 'notAuthentic') return { ok: false, reason: 'forged' };
  const address = senderOf(message.from);
  if (address === null || domain === null) return { ok: false, reason: 'unknown' };
  const problem = recipientProblem(address, domain);
  if (problem === null) return { ok: true, to: address.toLowerCase() };
  return { ok: false, reason: problem === 'recipientForeignDomain' ? 'external' : 'unknown' };
}

/** What "Responder" hands over: the address that received the message (the reply goes from it, if it can still send),
 *  the sender's address (and, for "Responder a todos", the rest of the list after it), the subject with "Re:" and the
 *  message answered (its id). */
export interface ReplySeed {
  addrKey: string;
  to: string[];
  subject: string;
  replyTo: number;
}

/** Who "Responder a todos" writes to: the sender first, then the others of the message's list (`to`, as the reader
 *  shows it, `<address>`) in their order, none twice and only NightMail addresses (the core sends nowhere else). Our
 *  own addresses are taken out where the reply is written (`withoutOurs`): the reader does not know them. */
export function replyAllTargets(sender: string, to: readonly string[], domain: string | null): string[] {
  const list = [sender.toLowerCase()];
  for (const entry of to) {
    const address = (senderOf(entry) ?? entry).toLowerCase();
    if (list.includes(address) || recipientProblem(address, domain) !== null) continue;
    list.push(address);
  }
  return list;
}

/** A reply's addresses without any of ours (`ours`: their texts) after the first (the one who wrote): the one that
 *  received it, and any other of ours on the list, which the others would otherwise learn is ours too. At most
 *  `MAX_RECIPIENTS`. */
export function withoutOurs(to: readonly string[], ours: readonly string[]): string[] {
  const own = new Set(ours.map((a) => a.toLowerCase()));
  return to.filter((address, i) => i === 0 || !own.has(address.toLowerCase())).slice(0, MAX_RECIPIENTS);
}

/** Why "Responder" does not work, in the current language. */
export function replyBlockedText(reason: ReplyBlocked): string {
  const words = t().screensMail.reader;
  const texts = { external: words.replyExternal, unknown: words.replyUnknown, forged: words.replyForged };
  return texts[reason];
}

/** The subject of a reply: "Re: " in front, never twice ("Re: Re: ..."), with any capitals or spaces before the colon. */
export function replySubject(subject: string | null): string {
  const text = (subject ?? '').trim();
  if (/^re\s*:/i.test(text)) return text;
  return text === '' ? 'Re:' : `Re: ${text}`;
}

// --- "Enviados" ---------------------------------------------------------------------------------------------------

/** The icon of each delivery state (design/icons): in progress, done, not delivered. */
const STATUS_ICON: Record<SentStatusView, IconName> = {
  queued: 'espera',
  sent: 'checkmark',
  failed: 'exclamation-circle',
  boxed: 'archive-box',
  received: 'checkmark-circle',
  undelivered: 'exclamation-circle',
  unconfirmed: 'info-circle',
};

export const statusIcon = (status: SentStatusView): IconName => STATUS_ICON[status];

/** The server took it: whatever is known since, there is nothing to retry. */
export const isOut = (status: SentStatusView): boolean => status !== 'queued' && status !== 'failed';

/** What a state says and what it does not, where its word may be taken for more; `null` if the word is enough. */
export function statusNote(status: SentStatusView): string | null {
  const notes: Partial<Record<SentStatusView, string>> = t().screensMail.sent.statusNote;
  return notes[status] ?? null;
}

/** The state in words ("En cola", "Enviado", "No enviado"). */
export function statusText(status: SentStatusView): string {
  return t().screensMail.sent.status[status];
}

/** Why a delivery failed, in plain words. A reason this version does not know reads as the generic one. */
export function sentFailureText(failure: SentFailureView | null): string {
  const texts = t().screensMail.sent.failure;
  return failure !== null && Object.hasOwn(texts, failure) ? texts[failure] : texts.failed;
}

/** The reasons that may clear by themselves (the server, the network, the registry, a full mailbox, a pause asked
 *  for, the day's limit): only with them is retrying suggested. Retrying to an address that does not exist or with a
 *  mail too large repeats the same. */
const RETRY_HELPS: readonly SentFailureView[] = [
  'mailboxFull',
  'rateLimited',
  'network',
  'chainUnavailable',
  'failed',
  'dailyLimit',
  // The recipient may not have opened NightMail since creating the address: its key arrives when it does.
  'keyUnavailable',
  // The server could not keep it now: it was tried again by itself a few times, and may be by hand later.
  'cannotStore',
];

/** Is retrying worth it now? Not if it is already out, nor while the server asked to wait (`retryAt`), nor while it
 *  waits for its turn (it goes by itself). */
export function canRetry(view: { status: SentStatusView; retryAt: number | null; waitingTurn?: boolean }, nowSecs: number): boolean {
  return !isOut(view.status) && !(view.status === 'queued' && view.waitingTurn === true) && !(view.retryAt !== null && view.retryAt > nowSecs);
}

/** What can be done with a message that did not go out: wait until `retryAt` (the time if it is today, the date
 *  otherwise), retry, or nothing. */
export function sentActionText(
  view: {
    status: SentStatusView;
    failure: SentFailureView | null;
    retryAt: number | null;
    waitingTurn?: boolean;
    waitingServer?: boolean;
    to?: readonly { dueAt: number | null }[];
  },
  now: Date,
): string | null {
  const words = t().screensMail.sent;
  if (isOut(view.status)) return null;
  const nowSecs = Math.floor(now.getTime() / 1000);
  // Everything waits for its turn, and goes without anybody retrying.
  if (view.status === 'queued' && view.waitingTurn) return view.waitingServer ? words.serverNote : words.turnNote;
  if (view.retryAt !== null && view.retryAt > nowSecs) {
    const at = new Date(view.retryAt * 1000);
    const sameDay = at.getFullYear() === now.getFullYear() && at.getMonth() === now.getMonth() && at.getDate() === now.getDate();
    const time = `${String(at.getHours()).padStart(2, '0')}:${String(at.getMinutes()).padStart(2, '0')}`;
    return sameDay ? words.retryAtTime(time) : words.retryAtDate(formatDateTime(view.retryAt));
  }
  // A mail to several goes to each of the others a little after the first: that is not a delivery stuck.
  if (view.status === 'queued') return view.to?.some((r) => r.dueAt !== null) ? words.spreadNote : words.queuedNote;
  return view.failure !== null && RETRY_HELPS.includes(view.failure) ? words.retryLater : null;
}

/** The recipients of a sent message in one line: their addresses, separated by commas. */
export function recipientsText(to: readonly { address: string }[]): string {
  return to.map((r) => r.address).join(', ');
}

/** The subject in the list and the reader: "(sin asunto)" if there is none. */
export function sentSubject(subject: string): string {
  return subject.trim() === '' ? t().screensMail.sent.noSubject : subject;
}

/** What follows `send_mail`'s answer: if it went out (`list`) or waits for its turn to (`turn`: it goes by itself, and
 *  nothing says "sent" yet), back to the list it came from; otherwise to "Enviados" (`sent`), with the message open
 *  (its state says why and offers to retry). */
export type AfterSend = 'list' | 'turn' | 'sent';

export function afterSend(view: { status: SentStatusView; waitingTurn?: boolean }): AfterSend {
  if (isOut(view.status)) return 'list';
  return view.status === 'queued' && view.waitingTurn ? 'turn' : 'sent';
}

/** What the notice of a mail waiting for its turn does each time that mail is read again (after a sync, which follows
 *  every delivery): `keep` while it is still queued (with several recipients, until every one has gone), `sent` once
 *  all have gone out (it says "sent" a moment), `gone` if it failed or is no longer there ("Enviados" says why). */
export type QueuedNotice = 'keep' | 'sent' | 'gone';

export function queuedNoticeAfter(view: { status: SentStatusView } | undefined): QueuedNotice {
  if (view === undefined || view.status === 'failed') return 'gone';
  return isOut(view.status) ? 'sent' : 'keep';
}
