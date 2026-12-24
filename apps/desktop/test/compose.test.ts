// Writing and sending mail, and "Enviados": the checks before sending, the texts of each error and state in both
// languages, "Re:", the shortcuts and where the app goes after sending. `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import type { AddressView } from '../src/bindings/AddressView.ts';
import type { SenderProblemView } from '../src/bindings/SenderProblemView.ts';
import type { SealFlags } from '../src/seal.ts';
import {
  afterSend,
  queuedNoticeAfter,
  bodyOk,
  canRetry,
  isOut,
  checkDraft,
  composeKey,
  EMPTY_DRAFT,
  firstFocus,
  firstProblem,
  hasContent,
  limitText,
  MAIL_FIXED,
  MAIL_LIMIT,
  MAX_RECIPIENTS,
  mailSize,
  recipientAddresses,
  recipientRefusal,
  recipientsProblem,
  recipientsText,
  replyAllTargets,
  splitRecipients,
  toFieldList,
  withoutOurs,
  pickFrom,
  senderAddresses,
  problemText,
  recipientAddress,
  recipientProblem,
  replyBlockedText,
  replySubject,
  replyTarget,
  sendErrorField,
  sendingText,
  senderOf,
  sentActionText,
  sentFailureText,
  sentSubject,
  showsDomain,
  statusIcon,
  statusNote,
  statusText,
  subjectOk,
  toFieldText,
  utf8Length,
  type ComposeKey,
} from '../src/compose.ts';
import { describeError } from '../src/errors.ts';
import { DICTIONARIES } from '../src/i18n/index.ts';
import { prefs } from '../src/prefs.ts';

const DOMAIN = 'nightmail.local';

test('the recipient is checked like the core does: form first, then the domain, then the name', () => {
  assert.equal(recipientProblem('ana@nightmail.local', DOMAIN), null);
  assert.equal(recipientProblem('  Ana.Perez_1-x@NightMail.Local  ', DOMAIN), null);
  assert.equal(recipientProblem('', DOMAIN), 'empty');
  assert.equal(recipientProblem('   ', DOMAIN), 'empty');
  for (const bad of ['ana', 'ana@', '@nightmail.local', 'a@b@nightmail.local', 'ana pérez@nightmail.local', 'añá@nightmail.local', 'ana+x@nightmail.local']) {
    assert.equal(recipientProblem(bad, DOMAIN), 'recipientInvalid', bad);
  }
  assert.equal(recipientProblem(`${'a'.repeat(64)}@nightmail.local`, DOMAIN), null);
  assert.equal(recipientProblem(`${'a'.repeat(65)}@nightmail.local`, DOMAIN), 'recipientInvalid');
  // Another domain is said as such, also when the name would not be valid either (the core checks the domain first).
  assert.equal(recipientProblem('ana@gmail.com', DOMAIN), 'recipientForeignDomain');
  assert.equal(recipientProblem('ana+x@gmail.com', DOMAIN), 'recipientForeignDomain');
  // Without a known domain, only the form.
  assert.equal(recipientProblem('ana@gmail.com', null), null);
});

test('subject and body: hidden characters and the limits of the core', () => {
  assert.ok(subjectOk('Hola, ¿qué tal? 👋'));
  assert.ok(subjectOk('a'.repeat(1024)));
  assert.ok(!subjectOk('a'.repeat(1025)));
  assert.ok(!subjectOk('ñ'.repeat(513)), 'counted in UTF-8 bytes');
  for (const c of ['\n', '\t', '\u007f', '\u0085', '​', '‮', '⁦', ' ', '﻿']) assert.ok(!subjectOk(`a${c}b`), JSON.stringify(c));
  // ZWNJ and ZWJ are allowed (scripts and emoji need them).
  assert.ok(subjectOk('a‌b‍b'));
  assert.ok(bodyOk('Línea 1\r\nLínea 2\n\tsangría'));
  assert.ok(bodyOk('﻿empieza con BOM'));
  assert.ok(!bodyOk('a﻿b'));
  for (const c of ['\u0000', '\u0007', '\u007f', '\u009f', '؜', '‎', '⁠']) assert.ok(!bodyOk(`a${c}b`), JSON.stringify(c));
});

test('the size counts UTF-8 bytes of the whole mail', () => {
  assert.equal(utf8Length('abc'), 3);
  assert.equal(utf8Length('ñ'), 2);
  assert.equal(utf8Length('€'), 3);
  assert.equal(utf8Length('👋'), 4);
  assert.equal(utf8Length('\ud800'), 3);
  // As the core counts it (`FIXED_LENGTH`, `constants.fixedLength` of the e2e vectors: 160).
  assert.equal(MAIL_FIXED, 160);
  // One recipient: its entry (33 + 19) padded to 96 bytes.
  assert.equal(mailSize({ subject: 'Hola', body: 'ñ' }, 'yo@nightmail.local', [' Ana@NightMail.Local ']), 160 + 18 + 96 + 4 + 2);
  // Two or three are as long as four: the list is padded to 4 × 96.
  const two = mailSize({ subject: '', body: '' }, 'yo@nightmail.local', ['a@nightmail.local', 'b@nightmail.local']);
  const four = mailSize({ subject: '', body: '' }, 'yo@nightmail.local', ['a', 'b', 'c', 'd'].map((n) => `${n}@nightmail.local`));
  assert.equal(two, 160 + 18 + 4 * 96);
  assert.equal(two, four);
  // A list already past its tier gets no padding.
  const long = `${'x'.repeat(64)}@nightmail.local`;
  assert.equal(mailSize({ subject: '', body: '' }, 'yo@nightmail.local', [long]), 160 + 18 + 33 + long.length);
  assert.equal(limitText(), '25 MB');
  const from = 'yo@nightmail.local';
  const fits = MAIL_LIMIT - mailSize({ subject: '', body: '' }, from, ['ana@nightmail.local']);
  const draft = { fromKey: 'k', to: 'ana@nightmail.local', subject: '', body: 'a'.repeat(fits) };
  assert.deepEqual(checkDraft(draft, DOMAIN, from), {});
  assert.deepEqual(checkDraft({ ...draft, body: `${draft.body}a` }, DOMAIN, from), { body: 'messageTooLarge' });
});

test('"Para" with the domain fixed at its end: the name alone gets the domain, a whole address goes as it is', () => {
  assert.equal(recipientAddress('ana', DOMAIN), 'ana@nightmail.local');
  assert.equal(recipientAddress('  ana  ', DOMAIN), 'ana@nightmail.local');
  // A whole address (pasted, or a reply) is not given the domain twice, nor one of another service.
  assert.equal(recipientAddress('Ana@NightMail.Local', DOMAIN), 'Ana@NightMail.Local');
  assert.equal(recipientAddress('ana@gmail.com', DOMAIN), 'ana@gmail.com');
  assert.equal(recipientAddress('ana@', DOMAIN), 'ana@');
  assert.equal(recipientAddress('', DOMAIN), '');
  assert.equal(recipientAddress('   ', DOMAIN), '');
  // Without a known domain, the text as it is (only its form is checked).
  assert.equal(recipientAddress('ana', null), 'ana');
  // The suffix shows while no "@" is typed, and only with a known domain.
  assert.equal(showsDomain('', DOMAIN), true);
  assert.equal(showsDomain('ana', DOMAIN), true);
  assert.equal(showsDomain('ana@', DOMAIN), false);
  assert.equal(showsDomain('ana', null), false);
  // A reply opens with only the name when the sender is of the domain.
  assert.equal(toFieldText('ana@nightmail.local', DOMAIN), 'ana');
  assert.equal(toFieldText('Ana@NightMail.Local', DOMAIN), 'Ana');
  assert.equal(toFieldText('ana@gmail.com', DOMAIN), 'ana@gmail.com');
  assert.equal(toFieldText('@nightmail.local', DOMAIN), '@nightmail.local');
  assert.equal(toFieldText('ana@nightmail.local', null), 'ana@nightmail.local');
});

test('checkDraft reads "Para" as the address it stands for: the name alone is enough, a foreign address is refused', () => {
  const from = 'yo@nightmail.local';
  const draft = { fromKey: 'k', to: 'ana', subject: 'Hola', body: 'Texto' };
  assert.deepEqual(checkDraft(draft, DOMAIN, from), {});
  assert.deepEqual(checkDraft({ ...draft, to: 'ana@nightmail.local' }, DOMAIN, from), {});
  assert.deepEqual(checkDraft({ ...draft, to: 'ana@gmail.com' }, DOMAIN, from), { to: 'recipientForeignDomain' });
  assert.deepEqual(checkDraft({ ...draft, to: 'an!a' }, DOMAIN, from), { to: 'recipientInvalid' });
  // A space separates two addresses, as a comma does.
  assert.deepEqual(checkDraft({ ...draft, to: 'an a' }, DOMAIN, from), {});
  assert.deepEqual(checkDraft({ ...draft, to: ' ' }, DOMAIN, from), { to: 'empty' });
  // The size counts the whole address, domain included, as the core does.
  const fits = MAIL_LIMIT - mailSize({ subject: '', body: '' }, from, ['ana@nightmail.local']);
  const full = { fromKey: 'k', to: 'ana', subject: '', body: 'a'.repeat(fits) };
  assert.deepEqual(checkDraft(full, DOMAIN, from), {});
  assert.deepEqual(checkDraft({ ...full, body: `${full.body}a` }, DOMAIN, from), { body: 'messageTooLarge' });
});

test('checkDraft: each field with its problem, and focus goes to the first one in view', () => {
  const ok = { fromKey: 'k', to: 'ana@nightmail.local', subject: 'Hola', body: 'Texto' };
  assert.deepEqual(checkDraft(ok, DOMAIN, 'yo@nightmail.local'), {});
  const bad = checkDraft({ ...EMPTY_DRAFT, subject: 'a‮b', body: 'x​y' }, DOMAIN, null);
  assert.deepEqual(bad, { from: 'senderUnavailable', to: 'empty', subject: 'subjectInvalid', body: 'bodyInvalid' });
  assert.equal(firstProblem(bad), 'from');
  assert.equal(firstProblem({ body: 'bodyInvalid', to: 'empty' }), 'to');
  assert.equal(firstProblem({}), null);
});

test('send_mail errors go under their field; the rest above the buttons', () => {
  assert.equal(sendErrorField('senderUnavailable'), 'from');
  for (const code of ['recipientInvalid', 'recipientForeignDomain', 'recipientNotFound', 'recipientUnusable', 'tooManyRecipients', 'recipientRepeated']) {
    assert.equal(sendErrorField(code), 'to', code);
  }
  assert.equal(sendErrorField('subjectInvalid'), 'subject');
  assert.equal(sendErrorField('bodyInvalid'), 'body');
  assert.equal(sendErrorField('messageTooLarge'), 'body');
  for (const code of ['registryUnavailable', 'registryStale', 'registryChanged', 'registryClock', 'serverTimeUnavailable', 'locked', null]) assert.equal(sendErrorField(code), null, String(code));
});

/** The codes of `SendError`, read from the binding the core generates. */
const SEND_CODES = [...readFileSync(new URL('../src/bindings/SendError.ts', import.meta.url), 'utf8').matchAll(/"code": "(\w+)"/g)].map((m) => m[1]);
const FAILURES = [...readFileSync(new URL('../src/bindings/SentFailureView.ts', import.meta.url), 'utf8').split('export type')[1].matchAll(/"(\w+)"/g)].map((m) => m[1]);
const STATUSES = [...readFileSync(new URL('../src/bindings/SentStatusView.ts', import.meta.url), 'utf8').split('export type')[1].matchAll(/"(\w+)"/g)].map((m) => m[1]);
/** No ";", "//" nor dashes (app texts use a full stop or a comma), and no comforting sentence about what was not sent. */
const FORBIDDEN = /;|\/\/|—|–|no se ha enviado nada|nothing (was|has been) sent/i;

function inBoth(fn: () => void) {
  try {
    for (const locale of ['es', 'en'] as const) {
      prefs.setLocale(locale);
      fn();
    }
  } finally {
    prefs.setLocale('es');
  }
}

test('every send error has its own text in Spanish and English, never the generic one', () => {
  assert.equal(SEND_CODES.length, 16, 'the binding was read');
  inBoth(() => {
    const generic = describeError({ code: 'codigoNuevo' });
    for (const code of SEND_CODES) {
      const text = describeError({ code });
      assert.notEqual(text, generic, code);
      assert.doesNotMatch(text, FORBIDDEN, code);
    }
  });
  assert.equal(describeError({ code: 'recipientNotFound' }), 'No se ha encontrado esa dirección en NightMail. Comprueba que está bien escrita.');
  assert.equal(describeError({ code: 'recipientForeignDomain' }), 'Por ahora solo se puede enviar a direcciones de NightMail. Comprueba lo que va después de la arroba (@).');
  assert.equal(problemText('empty'), 'Escribe la dirección de destino.');
  assert.equal(problemText('recipientInvalid'), 'Esa dirección no es válida. Comprueba que está bien escrita.');
});

test('every delivery failure and state has its text in both languages', () => {
  assert.equal(FAILURES.length, 12, 'the binding was read');
  inBoth(() => {
    const texts = FAILURES.map((f) => sentFailureText(f as never));
    assert.equal(new Set(texts).size, texts.length, 'one different text per reason');
    for (const text of texts) assert.doesNotMatch(text, FORBIDDEN);
    const states = STATUSES.map((status) => statusText(status as never));
    assert.equal(new Set(states).size, states.length, 'one different word per state');
    for (const status of STATUSES) assert.doesNotMatch(`${statusText(status as never)} ${statusNote(status as never) ?? ''}`, FORBIDDEN, status);
  });
  // A reason this version does not know reads as the generic one, never raw.
  assert.equal(sentFailureText('motivo-nuevo' as never), sentFailureText('failed'));
  assert.equal(sentFailureText(null), sentFailureText('failed'));
  assert.equal(sentFailureText('dailyLimit'), 'Límite diario de envíos alcanzado.');
  // «Could not check the address» and «could not keep it now» are told apart, and neither doubts the server.
  assert.equal(sentFailureText('chainUnavailable'), 'No se ha podido comprobar ahora la dirección de destino.');
  assert.equal(sentFailureText('cannotStore'), 'No se ha podido entregar ahora. NightMail lo ha reintentado varias veces sin éxito.');
  // The two ways the recipient's key can be missing say different things, and neither is the old generic one.
  assert.match(sentFailureText('keyUnavailable'), /existe, pero el servidor de NightMail no ha entregado/);
  assert.match(sentFailureText('keyMismatch'), /no corresponde a la dirección de destino/);
  assert.notEqual(sentFailureText('keyUnavailable'), sentFailureText('recipientKey'));
});

test('a recipient whose key the server has not handed out can be retried; a key that does not match cannot', () => {
  const now = new Date(2026, 10, 24, 12, 0, 0);
  const failed = { status: 'failed' as const, retryAt: null };
  assert.equal(sentActionText({ ...failed, failure: 'keyUnavailable' }, now), 'Puedes volver a intentarlo con el botón Reintentar.');
  assert.equal(sentActionText({ ...failed, failure: 'keyMismatch' }, now), null);
  // One the server could not keep now, after its own tries, can be retried by hand.
  assert.equal(sentActionText({ ...failed, failure: 'cannotStore' }, now), 'Puedes volver a intentarlo con el botón Reintentar.');
});

test('states of the list: icon and word for each, and the subject when there is none', () => {
  assert.equal(statusIcon('queued'), 'espera');
  assert.equal(statusIcon('sent'), 'checkmark');
  assert.equal(statusIcon('failed'), 'exclamation-circle');
  assert.equal(statusText('queued'), 'En cola');
  assert.equal(statusText('sent'), 'Enviado');
  assert.equal(statusText('failed'), 'No enviado');
  assert.equal(sentSubject(''), '(sin asunto)');
  assert.equal(sentSubject('  '), '(sin asunto)');
  assert.equal(sentSubject('Hola'), 'Hola');
});

test('retrying: not while sent nor before the time the server asked for, which is said in words', () => {
  const now = new Date(2026, 10, 24, 12, 0);
  const secs = Math.floor(now.getTime() / 1000);
  const failed = { status: 'failed' as const, failure: 'network' as const, retryAt: null };
  assert.ok(canRetry(failed, secs));
  assert.ok(canRetry({ ...failed, status: 'queued' }, secs));
  assert.ok(!canRetry({ ...failed, status: 'sent' }, secs));
  assert.ok(!canRetry({ ...failed, retryAt: secs + 60 }, secs));
  assert.ok(canRetry({ ...failed, retryAt: secs - 1 }, secs));
  assert.equal(sentActionText(failed, now), 'Puedes volver a intentarlo con el botón Reintentar.');
  const later = Math.floor(new Date(2026, 10, 24, 12, 5).getTime() / 1000);
  assert.equal(sentActionText({ ...failed, failure: 'rateLimited', retryAt: later }, now), 'Podrás reintentarlo a partir de las 12:05.');
  const tomorrow = Math.floor(new Date(2026, 10, 25, 0, 10).getTime() / 1000);
  assert.match(sentActionText({ ...failed, retryAt: tomorrow }, now) ?? '', /^Podrás reintentarlo a partir del 25\/11\/2026, 00:10\.$/);
  // Retrying to an address that does not exist, or with a mail too large, gives the same: it is not suggested.
  assert.equal(sentActionText({ ...failed, failure: 'noRecipient' }, now), null);
  assert.equal(sentActionText({ ...failed, failure: 'tooLarge' }, now), null);
  assert.match(sentActionText({ status: 'queued', failure: null, retryAt: null }, now) ?? '', /todavía no ha salido/);
  assert.equal(sentActionText({ status: 'sent', failure: null, retryAt: null }, now), null);
});

test('once out: what each state means, and nothing to retry', () => {
  const now = new Date(2026, 10, 24, 12, 0);
  for (const status of ['boxed', 'received', 'undelivered', 'unconfirmed'] as const) {
    const view = { status, failure: null, retryAt: null };
    assert.ok(isOut(status) && !canRetry(view, now.getTime() / 1000), status);
    assert.equal(sentActionText(view, now), null);
    assert.equal(afterSend({ status }), 'list');
    assert.ok(statusNote(status), status);
  }
  assert.ok(isOut('sent') && !isOut('queued') && !isOut('failed'));
  // Nothing more is known of a mail that went to a public mailbox.
  assert.equal(statusNote('sent'), null);
  assert.equal(statusText('boxed'), 'Entregado en el casillero');
  assert.equal(statusText('received'), 'Recibido');
  assert.equal(statusText('undelivered'), 'No se ha entregado');
  assert.match(statusNote('received') ?? '', /no indica si lo ha leído/);
});

test('after sending: back to the list if it went out, to "Enviados" if not', () => {
  assert.equal(afterSend({ status: 'sent', waitingTurn: false }), 'list');
  assert.equal(afterSend({ status: 'failed', waitingTurn: false }), 'sent');
  assert.equal(afterSend({ status: 'queued', waitingTurn: false }), 'sent');
});

test('the notice of a mail waiting for its turn follows that mail: it stays while queued, says "sent" once it is out', () => {
  assert.equal(queuedNoticeAfter({ status: 'queued' }), 'keep', 'still waiting (with several recipients, some still are)');
  for (const status of ['sent', 'boxed', 'received', 'unconfirmed', 'undelivered'] as const) {
    assert.equal(queuedNoticeAfter({ status }), 'sent', `${status}: it went out`);
  }
  assert.equal(queuedNoticeAfter({ status: 'failed' }), 'gone', '"Enviados" says why');
  assert.equal(queuedNoticeAfter(undefined), 'gone', 'no longer there');
  // Main.tsx re-reads it at each sync, and once out the notice says "sent" with its own time to hide.
  const main = readFileSync(new URL('../src/screens/Main.tsx', import.meta.url), 'utf8');
  assert.match(main, /queuedNoticeAfter\(list\.find\(\(m\) => m\.id === id\)\)/);
  assert.match(main, /\[syncTick, waitingFor\?\.id, waitingFor\?\.addrKey\]/);
  assert.match(main, /autoHide=\{composer\.notice\.waits \? undefined : composer\.dismissNotice\}/);
});

test('waiting for its turn: never "sent" before the server has it, and nothing to retry', () => {
  const now = new Date(2026, 10, 24, 12, 0);
  const view = { status: 'queued', failure: null, retryAt: null, waitingTurn: true, to: [{ dueAt: 1 }, { dueAt: 1 }] } as const;
  assert.equal(afterSend(view), 'turn', 'back to the list, but not as a sent one');
  assert.equal(statusText(view.status), 'En cola');
  assert.equal(sentActionText(view, now), DICTIONARIES.es.screensMail.sent.turnNote);
  assert.ok(!canRetry(view, now.getTime() / 1000));
  assert.doesNotMatch(DICTIONARIES.es.screensMail.compose.waitsTurn, /enviado\b/i);
  // The server does not take it now: one sentence, and nothing to press either.
  const held = { ...view, waitingServer: true };
  for (const lang of ['es', 'en'] as const) assert.match(DICTIONARIES[lang].screensMail.sent.serverNote, /^[^.]+\.[^.]+\.$/);
  assert.equal(sentActionText(held, now), DICTIONARIES.es.screensMail.sent.serverNote);
  assert.ok(!canRetry(held, now.getTime() / 1000));
  // One of its recipients failed: the rest still go, and it can be retried once they have.
  const failed = { ...view, status: 'failed', failure: 'mailboxFull' } as const;
  assert.ok(canRetry(failed, now.getTime() / 1000));
});

test('"Re:" goes in front once, whatever its capitals or spaces', () => {
  assert.equal(replySubject('Hola'), 'Re: Hola');
  assert.equal(replySubject('  Hola  '), 'Re: Hola');
  assert.equal(replySubject('Re: Hola'), 'Re: Hola');
  assert.equal(replySubject('RE: Hola'), 'RE: Hola');
  assert.equal(replySubject('re : Hola'), 're : Hola');
  assert.equal(replySubject('Re:Hola'), 'Re:Hola');
  assert.equal(replySubject('Respuesta'), 'Re: Respuesta');
  assert.equal(replySubject(null), 'Re:');
  assert.equal(replySubject(''), 'Re:');
});

/** A received message as "Responder" sees it: end-to-end and verified, or SMTP mail (`e2e: false`). */
const received = (from: string | null, e2e: boolean, flags: Partial<SealFlags> = {}): SealFlags => ({
  e2e,
  senderVerified: e2e,
  senderChecking: false,
  senderProblem: null,
  from,
  ...flags,
});

test('"Responder" only to a NightMail sender, and why not otherwise', () => {
  assert.equal(senderOf('Ana <Ana@NightMail.local>'), 'Ana@NightMail.local');
  assert.equal(senderOf(' ana@nightmail.local '), 'ana@nightmail.local');
  assert.equal(senderOf(null), null);
  assert.equal(senderOf('  '), null);
  assert.deepEqual(replyTarget(received('Ana <Ana@NightMail.local>', true), DOMAIN), { ok: true, to: 'ana@nightmail.local' });
  assert.deepEqual(replyTarget(received('bob@gmail.com', false), DOMAIN), { ok: false, reason: 'external' });
  assert.deepEqual(replyTarget(received('"Bob" <bob@gmail.com>', false), DOMAIN), { ok: false, reason: 'external' });
  assert.deepEqual(replyTarget(received(null, false), DOMAIN), { ok: false, reason: 'unknown' });
  assert.deepEqual(replyTarget(received('Alguien sin dirección', false), DOMAIN), { ok: false, reason: 'unknown' });
  assert.deepEqual(replyTarget(received('ana@nightmail.local', true), null), { ok: false, reason: 'unknown' });
  assert.equal(replyBlockedText('external'), 'Solo se puede responder a direcciones de NightMail.');
  assert.match(replyBlockedText('unknown'), /no se conoce la dirección/);
});

test('"Responder" refuses mail that says it comes from NightMail without being end-to-end mail', () => {
  for (const from of ['Ana <ana@nightmail.local>', 'ANA@NIGHTMAIL.LOCAL', 'Banco <x@mail.nightmail.local>']) {
    assert.deepEqual(replyTarget(received(from, false), DOMAIN), { ok: false, reason: 'forged' }, from);
  }
  // The display name does not count, only the address.
  assert.deepEqual(replyTarget(received('ana@nightmail.local <ana@gmail.com>', false), DOMAIN), { ok: false, reason: 'external' });
  assert.equal(replyBlockedText('forged'), 'No se puede responder porque este correo no es auténtico.');
});

test('"Responder" refuses end-to-end mail proven not authentic, and not one whose sender is only missing', () => {
  const ana = 'Ana <ana@nightmail.local>';
  const unverified = (senderProblem: SenderProblemView | null) => received(ana, true, { senderVerified: false, senderProblem });
  for (const problem of ['wrongRecipient', 'keyMismatch', 'badSignature', 'undecodable', null] as const) {
    assert.deepEqual(replyTarget(unverified(problem), DOMAIN), { ok: false, reason: 'forged' }, String(problem));
  }
  // Not in the registry (perhaps a new address on a slow network), or still being checked: it can be answered.
  const ok = { ok: true, to: 'ana@nightmail.local' };
  assert.deepEqual(replyTarget(unverified('senderNotFound'), DOMAIN), ok);
  assert.deepEqual(replyTarget(received(ana, true, { senderVerified: false, senderChecking: true }), DOMAIN), ok);
});

const addr = (addrKey: string, display: string, outdated = false): AddressView => ({
  addrKey,
  display,
  slot: { kind: 'mailbox', n: 0, j: 0 } as AddressView['slot'],
  name: null,
  createdAt: 0,
  outdated,
});

test('"De": the inbox in view or the one that received the message, if it can send, otherwise the first one', () => {
  const list = [addr('a', 'ana@nightmail.local'), addr('b', ''), addr('c', 'x7@nightmail.local')];
  assert.equal(pickFrom(list, 'c'), 'c');
  assert.equal(pickFrom(list, null), 'a');
  // A restored address without its name has no address to write: it cannot send.
  assert.equal(pickFrom(list, 'b'), 'a');
  assert.equal(pickFrom(list, 'gone'), 'a');
  assert.equal(pickFrom([], 'a'), '');
  assert.equal(pickFrom([addr('b', '')], null), '');
});

test('"De": an address created with the encryption before cannot send, and its refusal goes under "De"', () => {
  const list = [addr('old', 'vieja@nightmail.local', true), addr('new', 'nueva@nightmail.local')];
  assert.deepEqual(senderAddresses(list).map((a) => a.addrKey), ['new']);
  assert.equal(pickFrom(list, 'old'), 'new');
  assert.equal(pickFrom([addr('old', 'vieja@nightmail.local', true)], 'old'), '');
  assert.equal(sendErrorField('senderOutdated'), 'from');
  inBoth(() => {
    const text = describeError({ code: 'senderOutdated' });
    assert.notEqual(text, describeError({ code: 'codigoNuevo' }));
    assert.notEqual(text, describeError({ code: 'senderUnavailable' }));
    assert.doesNotMatch(text, FORBIDDEN);
  });
  for (const words of [DICTIONARIES.es.screensPlan.addresses, DICTIONARIES.en.screensPlan.addresses]) {
    assert.doesNotMatch(`${words.outdated} ${words.outdatedNote}`, FORBIDDEN);
  }
  // It says what happened, that nothing is lost and what to do.
  assert.match(DICTIONARIES.es.screensPlan.addresses.outdatedNote, /cifrado anterior.*se pueden seguir leyendo.*crea una dirección nueva/s);
  assert.match(DICTIONARIES.en.screensPlan.addresses.outdatedNote, /previous encryption.*can still be read.*create a new address/s);
  assert.match(describeError({ code: 'senderOutdated' }), /cifrado anterior.*crea una nueva/s);
});

test('discarding asks only if something was written since opening; focus goes to the first empty field', () => {
  const seed = { fromKey: 'a', to: 'ana@nightmail.local', subject: 'Re: Hola', body: '' };
  assert.ok(!hasContent(seed, seed));
  assert.ok(!hasContent({ ...seed, fromKey: 'b', body: '   \n' }, seed));
  assert.ok(hasContent({ ...seed, body: 'Gracias' }, seed));
  assert.ok(hasContent({ ...seed, to: 'otra@nightmail.local' }, seed));
  assert.ok(hasContent({ ...EMPTY_DRAFT, subject: 'x' }, EMPTY_DRAFT));
  assert.equal(firstFocus(EMPTY_DRAFT), 'to');
  assert.equal(firstFocus({ to: 'ana@nightmail.local', subject: '' }), 'subject');
  assert.equal(firstFocus(seed), 'body');
});

const key = (k: Partial<ComposeKey>): ComposeKey => ({ key: '', defaultPrevented: false, isComposing: false, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false, ...k });

test('shortcuts: Ctrl+Enter or Cmd+Enter send, Esc discards', () => {
  assert.equal(composeKey(key({ key: 'Enter', ctrlKey: true })), 'send');
  assert.equal(composeKey(key({ key: 'Enter', metaKey: true })), 'send');
  assert.equal(composeKey(key({ key: 'Enter', ctrlKey: true, shiftKey: true })), 'send');
  assert.equal(composeKey(key({ key: 'Enter' })), null, 'a plain Enter is a new line');
  assert.equal(composeKey(key({ key: 'Enter', ctrlKey: true, altKey: true })), null);
  assert.equal(composeKey(key({ key: 'Enter', ctrlKey: true, isComposing: true })), null);
  assert.equal(composeKey(key({ key: 'Escape' })), 'cancel');
  assert.equal(composeKey(key({ key: 'Escape', shiftKey: true })), null);
  assert.equal(composeKey(key({ key: 'Escape', defaultPrevented: true })), null);
  assert.equal(composeKey(key({ key: 'a', ctrlKey: true })), null);
});

test('the texts of writing and "Enviados" say the same in English and carry their data', () => {
  const en = DICTIONARIES.en.screensMail;
  const es = DICTIONARIES.es.screensMail;
  assert.equal(es.compose.toHelp(DOMAIN), 'Escribe solo el nombre: se le pone @nightmail.local. Para varias (hasta 10), sepáralas con comas.');
  assert.equal(en.compose.toHelp(DOMAIN), 'Type just the name: @nightmail.local is added to it. For several (up to 10), separate them with commas.');
  assert.equal(es.compose.aboutAddress('Esa dirección está dos veces.', 'ana'), 'ana: Esa dirección está dos veces.');
  assert.equal(es.compose.size('1.2 KB', '25 MB'), 'Tamaño: 1.2 KB de 25 MB');
  assert.equal(en.compose.size('1.2 KB', '25 MB'), 'Size: 1.2 KB of 25 MB');
  assert.equal(es.sent.count(1), '1 mensaje');
  assert.equal(es.sent.count(3), '3 mensajes');
  assert.equal(en.sent.count(1), '1 message');
  assert.equal(en.sent.count(3), '3 messages');
  assert.equal(en.sent.retryAtTime('12:05'), 'You can retry from 12:05.');
  for (const words of [en.compose, es.compose, en.sent, es.sent]) {
    for (const value of Object.values(words)) {
      if (typeof value === 'string') assert.doesNotMatch(value, FORBIDDEN, value);
    }
  }
});

test('while sending, the button says when a recipient created a moment ago is being looked up again', () => {
  assert.equal(sendingText(undefined), 'Enviando…');
  assert.equal(sendingText({ stage: 'checkingRecipient' }), 'Comprobando destinatario…');
  // Another operation's stage never shows here.
  assert.equal(sendingText({ stage: 'proving' }), 'Enviando…');
  assert.equal(DICTIONARIES.en.screensMail.compose.checkingRecipient, 'Checking recipient…');
});

// ---------- Several recipients ----------

test('"Para" takes several addresses, each a name or a whole address, separated by commas, semicolons or spaces', () => {
  assert.deepEqual(splitRecipients(' ana, bob@nightmail.local;carol  dan ,, '), ['ana', 'bob@nightmail.local', 'carol', 'dan']);
  assert.deepEqual(splitRecipients('  '), []);
  assert.deepEqual(recipientAddresses('ana, Bob@NightMail.Local', DOMAIN), ['ana@nightmail.local', 'Bob@NightMail.Local']);
  // The fixed suffix only with one name: with several it would read as the last one's alone.
  assert.equal(showsDomain('ana', DOMAIN), true);
  assert.equal(showsDomain('ana,', DOMAIN), false);
  assert.equal(showsDomain('ana bob', DOMAIN), false);
  // A reply to several opens with their names.
  assert.equal(toFieldList(['ana@nightmail.local', 'bob@gmail.com'], DOMAIN), 'ana, bob@gmail.com');
});

test('the list in "Para" is checked as the core does, and says which address', () => {
  assert.deepEqual(recipientsProblem(' , ', DOMAIN), { problem: 'empty', address: null });
  assert.equal(recipientsProblem('ana, bob', DOMAIN), null);
  const eleven = Array.from({ length: MAX_RECIPIENTS + 1 }, (_, i) => `p${i}`).join(', ');
  assert.deepEqual(recipientsProblem(eleven, DOMAIN), { problem: 'tooManyRecipients', address: null });
  assert.equal(recipientsProblem(eleven.split(', ').slice(0, MAX_RECIPIENTS).join(','), DOMAIN), null);
  assert.deepEqual(recipientsProblem('ana, bob@gmail.com, c d', DOMAIN), { problem: 'recipientForeignDomain', address: 'bob@gmail.com' });
  // The same one twice, written two ways: the second is the one pointed at.
  assert.deepEqual(recipientsProblem('ana, bob, Ana@NightMail.local', DOMAIN), { problem: 'recipientRepeated', address: 'Ana@NightMail.local' });
  const draft = { fromKey: 'k', to: 'ana, ana', subject: 'Hola', body: 'x', replyTo: null };
  assert.deepEqual(checkDraft(draft, DOMAIN, 'yo@nightmail.local'), { to: 'recipientRepeated' });
  assert.equal(problemText('recipientRepeated', 'ana@nightmail.local'), 'ana@nightmail.local: Esa dirección está dos veces. Déjala solo una vez.');
  assert.equal(problemText('tooManyRecipients'), 'Un correo puede ir a 10 direcciones como mucho. Quita alguna dirección o envía otro correo.');
});

test('a refusal about one recipient says which one and why; any other error is not one', () => {
  assert.deepEqual(recipientRefusal({ position: 2, error: { code: 'recipientNotFound' } }), { position: 2, code: 'recipientNotFound' });
  assert.equal(recipientRefusal({ code: 'recipientNotFound' }), null);
  assert.equal(recipientRefusal({ position: '2', error: { code: 'x' } }), null);
  assert.equal(recipientRefusal(null), null);
});

test('"Responder a todos": the sender first, then the rest of the list, none twice, never ours, only NightMail', () => {
  const to = ['<yo@nightmail.local>', '<Bob@NightMail.local>', '<ana@nightmail.local>', '<x@gmail.com>', '<otra.mia@nightmail.local>'];
  const all = replyAllTargets('ana@nightmail.local', to, DOMAIN);
  assert.deepEqual(all, ['ana@nightmail.local', 'yo@nightmail.local', 'bob@nightmail.local', 'otra.mia@nightmail.local']);
  // Every address of ours goes, the one that received it and any other on the list (it would link them).
  assert.deepEqual(withoutOurs(all, ['Yo@nightmail.local', 'otra.mia@nightmail.local']), ['ana@nightmail.local', 'bob@nightmail.local']);
  // The one who wrote stays even if it is ours (writing to oneself).
  assert.deepEqual(withoutOurs(['yo@nightmail.local'], ['yo@nightmail.local']), ['yo@nightmail.local']);
  const many = Array.from({ length: 14 }, (_, i) => `p${i}@nightmail.local`);
  assert.equal(withoutOurs(many, []).length, MAX_RECIPIENTS);
});

test('"Enviados" with several: their addresses in one line, and waiting for their moment is not a stuck delivery', () => {
  assert.equal(recipientsText([{ address: 'ana@nightmail.local' }, { address: 'bob@nightmail.local' }]), 'ana@nightmail.local, bob@nightmail.local');
  const now = new Date(2026, 11, 11, 12, 0);
  const queued = { status: 'queued' as const, failure: null, retryAt: null };
  assert.equal(sentActionText({ ...queued, to: [{ dueAt: null }, { dueAt: 1_900_000_000 }] }, now), DICTIONARIES.es.screensMail.sent.spreadNote);
  assert.equal(sentActionText({ ...queued, to: [{ dueAt: null }] }, now), DICTIONARIES.es.screensMail.sent.queuedNote);
});

test('the notice while mail waits its turn: privacy first, and an "i" with the usual wait from sendWait.ts', async () => {
  const { SEND_WAIT_MINUTES } = await import('../src/sendWait.ts');
  const es = DICTIONARIES.es.screensMail.compose;
  const en = DICTIONARIES.en.screensMail.compose;
  assert.equal(es.waitsTurn, 'Para proteger tu privacidad, el correo se enviará en breve.');
  assert.equal(en.waitsTurn, 'To protect your privacy, your email will be sent shortly.');
  assert.match(es.waitsTurnWhen(SEND_WAIT_MINUTES), new RegExp(`menos de ${SEND_WAIT_MINUTES} minutos`));
  assert.match(en.waitsTurnWhen(SEND_WAIT_MINUTES), new RegExp(`under ${SEND_WAIT_MINUTES} minutes`));
  assert.match(es.waitsTurnWhen(1), /menos de 1 minuto\./);
  assert.match(en.waitsTurnWhen(1), /under 1 minute\./);
  for (const text of [es.waitsTurn, en.waitsTurn, es.waitsTurnInfo, en.waitsTurnInfo, es.waitsTurnWhen(2), en.waitsTurnWhen(2)]) {
    assert.doesNotMatch(text, /servidor|server|;|—/i, text);
  }
});
