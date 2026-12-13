// What the person sees about Tor: the notice over the mail, the panel rows and what Tor adds to the summary dot.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { TorState } from '../src/bindings/TorState.ts';
import type { TorView } from '../src/bindings/TorView.ts';
import { prefs } from '../src/prefs.ts';
import { serviceLine, type StatusLineView } from '../src/sidebar.ts';
import {
  backOnTor,
  goesWithoutTor,
  nextNotReadySince,
  offersTorRetry,
  offersWithoutTor,
  showsTorConfirm,
  slowWaitLeft,
  slowWaitRanOut,
  TOR_SLOW_MS,
  TOR_UI_IDLE,
  torAnnounce,
  torConfirmTexts,
  torLine,
  torNotice,
  torNoticeTexts,
  torPhase,
  torRows,
  torUiFor,
} from '../src/tor.ts';

const CONNECTING: TorState = { state: 'connecting', percent: 45, problem: null };
const FAILED: TorState = { state: 'failed', error: 'x', retryInSecs: 30 };
const UNAVAILABLE: TorState = { state: 'unavailable', error: 'local bridge: denied' };
const view = (status: TorState, over: Partial<TorView> = {}): TorView => ({ status, localDirect: false, withoutTor: false, noInternet: false, ...over });
const OK: StatusLineView = { tone: 'ok', text: '' };

test('torNotice: nothing once Tor is ready or before anything is known', () => {
  assert.equal(torNotice(null, true), null);
  assert.equal(torNotice(view({ state: 'ready' }), true), null);
});

test('torNotice: connecting first, and the way out only once it takes long or fails', () => {
  assert.deepEqual(torNotice(view(CONNECTING), false), { kind: 'connecting', percent: 45 });
  assert.deepEqual(torNotice(view(CONNECTING), true), { kind: 'stuck', reason: 'slow', local: false });
  assert.deepEqual(torNotice(view(FAILED), false), { kind: 'stuck', reason: 'failed', local: false });
  assert.deepEqual(torNotice(view({ state: 'stopped' }), false), { kind: 'stuck', reason: 'stopped', local: false });
  assert.equal(offersWithoutTor(torNotice(view(CONNECTING), true)), true);
  assert.equal(offersWithoutTor(torNotice(view(FAILED), false)), true);
  // Stopped: the app is closing, no button even for a frame (Tor that could not start is `unavailable`, below).
  assert.equal(offersWithoutTor(torNotice(view({ state: 'stopped' }), false)), false);
  assert.equal(offersWithoutTor(torNotice(view(CONNECTING), false)), false);
  assert.equal(offersWithoutTor(null), false);
});

test('torNotice: a profile without Tor by its choice says so while Tor is not ready, whatever Tor does', () => {
  for (const status of [CONNECTING, FAILED]) {
    assert.deepEqual(torNotice(view(status, { withoutTor: true }), true), { kind: 'withoutTor', untilReopen: false });
  }
});

test('torNotice: the local test network connects the same, but stuck it only says its servers do not need Tor, with no button', () => {
  assert.deepEqual(torNotice(view(CONNECTING, { localDirect: true }), false), { kind: 'connecting', percent: 45 });
  const stuck = torNotice(view(FAILED, { localDirect: true }), false);
  assert.deepEqual(stuck, { kind: 'stuck', reason: 'failed', local: true });
  assert.equal(offersWithoutTor(stuck), false);
  const texts = torNoticeTexts(stuck!);
  assert.equal(texts.title, 'No se puede conectar a Tor.');
  assert.match(texts.text ?? '', /no necesitan Tor/);
  assert.doesNotMatch(texts.text ?? '', /ningún servidor/);
});

test('nextNotReadySince: counted from the first time Tor is seen not ready, kept while unknown, forgotten once ready', () => {
  assert.equal(nextNotReadySince(null, 'unknown', 5), null);
  assert.equal(nextNotReadySince(null, 'notReady', 5), 5);
  assert.equal(nextNotReadySince(5, 'notReady', 9), 5);
  // A profile switch mounts the screens with nothing known: the wait goes on.
  assert.equal(nextNotReadySince(5, 'unknown', 9), 5);
  assert.equal(nextNotReadySince(5, 'ready', 9), null);
  assert.equal(torPhase(null), 'unknown');
  assert.equal(torPhase(view({ state: 'ready' })), 'ready');
  assert.equal(torPhase(view(FAILED)), 'notReady');
});

test('torUiFor: a new notice starts without the warning open and without an old error', () => {
  const stuck = torNotice(view(FAILED), false);
  const connecting = torNotice(view(CONNECTING), false);
  const shown = torUiFor(TOR_UI_IDLE, stuck);
  assert.deepEqual(shown, { kind: 'stuck', asking: false, failure: null });
  const asking = { ...shown, asking: true, failure: new Error('x') };
  assert.equal(torUiFor(asking, stuck), asking, 'same notice: kept');
  assert.equal(showsTorConfirm(asking, stuck), true);
  // Tor gets ready with the warning open, and is lost later: nothing reopens by itself, the old error is gone.
  const ready = torUiFor(asking, null);
  assert.deepEqual(ready, { kind: null, asking: false, failure: null });
  const again = torUiFor(torUiFor(ready, connecting), torNotice(view(FAILED), false));
  assert.deepEqual(again, { kind: 'stuck', asking: false, failure: null });
  assert.equal(showsTorConfirm(again, stuck), false);
  // Back to connecting with the warning open: it closes.
  assert.equal(torUiFor(asking, connecting).asking, false);
  assert.equal(showsTorConfirm(asking, connecting), false);
  assert.equal(showsTorConfirm(asking, torNotice(view(FAILED, { localDirect: true }), false)), false);
});

test('slowWaitLeft: what is left of the TOR_SLOW_MS wait, never below zero', () => {
  assert.equal(slowWaitLeft(1000, 1000), TOR_SLOW_MS);
  assert.equal(slowWaitLeft(1000, 1000 + TOR_SLOW_MS - 1), 1);
  assert.equal(slowWaitLeft(1000, 1000 + TOR_SLOW_MS + 5), 0);
});

test('slowWaitRanOut: a screen mounting after the wait ran out is stuck from its first frame', () => {
  assert.equal(slowWaitRanOut(null, 99_999), false);
  assert.equal(slowWaitRanOut(1000, 1000 + TOR_SLOW_MS - 1), false);
  assert.equal(slowWaitRanOut(1000, 1000 + TOR_SLOW_MS), true);
});

test('torLine past the wait: red, worded as slow, consistent with the row that still says connecting', () => {
  assert.deepEqual(torLine(view(CONNECTING), true), { tone: 'caido', text: 'tarda demasiado' });
  assert.equal(torRows(view(CONNECTING))[0]?.line.text, 'conectando (45 %)');
});

test('torLine: the panel title and what the summary hears', () => {
  assert.deepEqual(torLine(view({ state: 'ready' })), { tone: 'ok', text: 'conectado' });
  assert.deepEqual(torLine(view(CONNECTING)), { tone: 'espera', text: 'conectando (45 %)' });
  assert.deepEqual(torLine(view(FAILED)), { tone: 'caido', text: 'no conecta' });
  assert.deepEqual(torLine(view({ state: 'stopped' })), { tone: 'caido', text: 'detenido' });
  assert.deepEqual(torLine(view(FAILED, { withoutTor: true })), { tone: 'aviso', text: 'sin Tor esta vez' });
  // The local network's traffic never goes through Tor: neither red nor green, it does not depend on Tor.
  assert.deepEqual(torLine(view(FAILED, { localDirect: true })), { tone: 'sin', text: 'red local, sin Tor' });
  assert.equal(torLine(null).tone, 'espera');
});

test('torLine: ready but nothing gets through for a while says «sin internet», in red, and offers nothing', () => {
  const offline = view({ state: 'ready' }, { noInternet: true });
  assert.deepEqual(torLine(offline), { tone: 'caido', text: 'sin internet' });
  assert.equal(torRows(offline)[0]?.line.text, 'sin internet');
  assert.equal(serviceLine(OK, OK, torLine(offline)).text, 'no disponible');
  // Only what is shown: no notice, so neither «Conectar sin Tor esta vez» nor «Reintentar ahora».
  assert.equal(torNotice(offline, true), null);
  assert.equal(offersWithoutTor(torNotice(offline, true)), false);
  assert.equal(offersTorRetry(torNotice(offline, true)), false);
  // The local network does not depend on Tor.
  assert.equal(torLine(view({ state: 'ready' }, { noInternet: true, localDirect: true })).tone, 'sin');
  // Back to «conectado» as soon as a connection goes through.
  assert.deepEqual(torLine(view({ state: 'ready' })), { tone: 'ok', text: 'conectado' });
});

test('torRows: the Tor connection as it is, and how this profile goes out', () => {
  const words = (v: TorView | null) => torRows(v).map((r) => [r.label, r.line.text]);
  assert.deepEqual(words(view({ state: 'ready' })), [
    ['Conexión a Tor', 'conectado'],
    ['Este perfil', 'por Tor'],
  ]);
  assert.deepEqual(words(view(CONNECTING)), [
    ['Conexión a Tor', 'conectando (45 %)'],
    ['Este perfil', 'en espera'],
  ]);
  assert.deepEqual(words(view(FAILED, { withoutTor: true })), [
    ['Conexión a Tor', 'no conecta'],
    ['Este perfil', 'sin Tor esta vez'],
  ]);
  // Devnet: Tor is shown as it is, and the profile's traffic as local.
  assert.deepEqual(words(view({ state: 'ready' }, { localDirect: true })), [
    ['Conexión a Tor', 'conectado'],
    ['Este perfil', 'red local, sin Tor'],
  ]);
  assert.equal(torRows(null)[1].line.tone, 'espera');
});

test('serviceLine: Tor turns the summary red when nothing can go out, yellow without Tor, and nothing else', () => {
  assert.equal(serviceLine(OK, OK, torLine(view(FAILED))).text, 'no disponible');
  assert.equal(serviceLine(OK, OK, torLine(view(FAILED, { withoutTor: true }))).text, 'con incidencias');
  assert.equal(serviceLine(OK, OK, torLine(view(CONNECTING))).text, 'operativo');
  // Connecting for TOR_SLOW_MS: the notice says nothing goes out, the summary agrees (not on the local network).
  assert.equal(serviceLine(OK, OK, torLine(view(CONNECTING), true)).text, 'no disponible');
  assert.equal(serviceLine(OK, OK, torLine(view(CONNECTING, { localDirect: true }), true)).text, 'operativo');
  assert.equal(serviceLine(OK, OK, torLine(view(CONNECTING, { withoutTor: true }), true)).text, 'con incidencias');
  assert.equal(serviceLine(OK, OK, torLine(view(FAILED, { localDirect: true }))).text, 'operativo');
  assert.equal(serviceLine(OK, OK, torLine(null)).text, 'operativo');
  assert.equal(serviceLine(OK, OK).text, 'operativo');
});

test('Tor could not start: told apart from stopped, stuck at once (it is final) and it offers the way out', () => {
  // No 30 s wait: nothing will change by itself until the app opens again.
  const stuck = torNotice(view(UNAVAILABLE), false);
  assert.deepEqual(stuck, { kind: 'stuck', reason: 'unavailable', local: false });
  assert.equal(offersWithoutTor(stuck), true);
  assert.equal(showsTorConfirm({ kind: 'stuck', asking: true, failure: null }, stuck), true);
  // Stopped is the app closing: no button.
  assert.equal(offersWithoutTor(torNotice(view({ state: 'stopped' }), false)), false);
  // The local network needs nothing, and once chosen the profile shows it goes without Tor.
  assert.equal(offersWithoutTor(torNotice(view(UNAVAILABLE, { localDirect: true }), false)), false);
  const without = torNotice(view(UNAVAILABLE, { withoutTor: true }), false);
  assert.deepEqual(without, { kind: 'withoutTor', untilReopen: true });
  // It does not promise going back to Tor once Tor connects: that is the next time NightMail opens.
  assert.match(torNoticeTexts(without!).text ?? '', /La próxima vez que se abra NightMail/);
  assert.doesNotMatch(torNoticeTexts(without!).text ?? '', /Cuando Tor conecte/);
  // The summary goes red, and yellow once the user chose to go without Tor.
  assert.deepEqual(torLine(view(UNAVAILABLE)), { tone: 'caido', text: 'no puede iniciarse' });
  assert.equal(serviceLine(OK, OK, torLine(view(UNAVAILABLE))).text, 'no disponible');
  assert.equal(serviceLine(OK, OK, torLine(view(UNAVAILABLE, { withoutTor: true }))).text, 'con incidencias');
  assert.deepEqual(torRows(view(UNAVAILABLE)).map((r) => r.line.text), ['no puede iniciarse', 'sin conexión']);
  assert.equal(torRows(view(UNAVAILABLE))[1].line.tone, 'caido');
  const texts = torNoticeTexts(stuck!);
  assert.equal(texts.title, 'No se puede iniciar Tor.');
  assert.match(texts.text ?? '', /^Cierra y vuelve a abrir NightMail para intentarlo de nuevo\./);
  assert.match(texts.text ?? '', /ningún servidor/);
  assert.notEqual(texts.title, torNoticeTexts({ kind: 'stuck', reason: 'stopped', local: false }).title);
});

test('notice and confirmation texts: the warning says what going without Tor means, for this profile only', () => {
  assert.equal(torNoticeTexts({ kind: 'connecting', percent: 7 }).title, 'Conectando a Tor… (7 %)');
  const failed = torNoticeTexts({ kind: 'stuck', reason: 'failed', local: false });
  assert.equal(failed.title, 'No se puede conectar a Tor.');
  assert.match(failed.text ?? '', /ningún servidor/);
  assert.equal(torNoticeTexts({ kind: 'stuck', reason: 'slow', local: false }).title, 'Tor está tardando en conectar.');
  assert.match(torNoticeTexts({ kind: 'withoutTor', untilReopen: false }).text ?? '', /volverá a usarlo/);
  const confirm = torConfirmTexts({ kind: 'stuck', reason: 'failed', local: false });
  assert.equal(confirm.title, '¿Conectar sin Tor esta vez?');
  assert.match(confirm.body.join(' '), /desde dónde te conectas/);
  assert.match(confirm.body.join(' '), /Solo afecta a este perfil/);
  assert.match(confirm.body.join(' '), /hasta que Tor conecte/);
});

test('the warning when Tor cannot start: until NightMail closes, never "until Tor connects"', () => {
  const confirm = torConfirmTexts(torNotice(view(UNAVAILABLE), false));
  assert.equal(confirm.title, '¿Conectar sin Tor esta vez?');
  // What it costs for good comes first.
  assert.match(confirm.body[0], /^Sin Tor, el servidor de NightMail verá que todas las direcciones/);
  assert.match(confirm.body[0], /Esto no se puede deshacer/);
  assert.match(confirm.body.join(' '), /hasta que se cierre NightMail/);
  assert.match(confirm.body.join(' '), /La próxima vez que se abra, volverá a intentar conectar con Tor/);
  assert.doesNotMatch(confirm.body.join(' '), /Tor conecte/);
  assert.equal(confirm.yes, torConfirmTexts(torNotice(view(FAILED), false)).yes);
});

test('"Reintentar ahora" only when the last attempt failed: not while connecting, not when Tor cannot start', () => {
  assert.equal(offersTorRetry(torNotice(view(FAILED), false)), true);
  assert.equal(offersTorRetry(torNotice(view(CONNECTING), true)), false);
  assert.equal(offersTorRetry(torNotice(view(UNAVAILABLE), false)), false);
  assert.equal(offersTorRetry(torNotice(view({ state: 'stopped' }), false)), false);
  assert.equal(offersTorRetry(torNotice(view(FAILED, { localDirect: true }), false)), false);
  assert.equal(offersTorRetry(torNotice(view(FAILED, { withoutTor: true }), false)), false);
  assert.equal(offersTorRetry(null), false);
});

test('en: the same states in English', () => {
  prefs.setLocale('en');
  try {
    assert.equal(torNoticeTexts({ kind: 'connecting', percent: 7 }).title, 'Connecting to Tor… (7%)');
    assert.equal(torNoticeTexts({ kind: 'stuck', reason: 'failed', local: false }).title, 'Cannot connect to Tor.');
    assert.equal(torConfirmTexts(null).yes, 'Connect without Tor');
    assert.match(torConfirmTexts(torNotice(view(UNAVAILABLE), false)).body[0], /^Without Tor, the NightMail server/);
    assert.match(torConfirmTexts(torNotice(view(UNAVAILABLE), false)).body.join(' '), /until NightMail is closed/);
    assert.match(torConfirmTexts(null).body.join(' '), /only until Tor connects/);
    assert.match(torConfirmTexts(null).body.join(' '), /Tor bridges/);
    assert.equal(torNoticeTexts({ kind: 'stuck', reason: 'unavailable', local: false }).title, 'Tor cannot start.');
    assert.equal(torLine(view(UNAVAILABLE)).text, 'cannot start');
    assert.deepEqual(torLine(view({ state: 'ready' }, { noInternet: true })), { tone: 'caido', text: 'no internet' });
    assert.match(torNoticeTexts({ kind: 'withoutTor', untilReopen: true }).text ?? '', /next time NightMail is opened/);
    assert.equal(torRows(view(UNAVAILABLE))[1].line.text, 'not connected');
    assert.equal(torLine(view(FAILED, { localDirect: true })).text, 'local network, no Tor');
    assert.deepEqual(
      torRows(view({ state: 'ready' })).map((r) => r.label),
      ['Tor connection', 'This profile'],
    );
  } finally {
    prefs.setLocale('es');
  }
});

test('backOnTor: said once the profile that went without Tor finds Tor ready', () => {
  const ready = view({ state: 'ready' });
  assert.equal(goesWithoutTor(view(FAILED, { withoutTor: true })), true);
  assert.equal(goesWithoutTor(ready), false);
  assert.equal(backOnTor(true, ready), true);
  assert.equal(backOnTor(false, ready), false);
  assert.equal(backOnTor(true, view(CONNECTING)), false);
});

test('torAnnounce: the reader hears the notice without its changing percentage', () => {
  assert.equal(torAnnounce(null), '');
  assert.equal(torAnnounce({ kind: 'connecting', percent: 12 }), 'Conectando a Tor…');
  assert.match(torAnnounce({ kind: 'stuck', reason: 'failed', local: false }), /^No se puede conectar a Tor\. NightMail/);
});
