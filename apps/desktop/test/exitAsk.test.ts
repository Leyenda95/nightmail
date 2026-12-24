// The question when the window is closed while the wallet is busy or mail is going out (`exitAsk.ts`).
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { exitAskTexts } from '../src/exitAsk.ts';
import { prefs } from '../src/prefs.ts';

test('exitAskTexts: a sync says it goes on next time, with a plain "Cerrar"', () => {
  assert.deepEqual(exitAskTexts('walletSync'), {
    title: '¿Cerrar NightMail?',
    body: [
      'La cartera se está sincronizando. Si cierras ahora, seguirá donde se quedó la próxima vez que abras NightMail.',
      'Si prefieres esperar, la app se cerrará sola al terminar.',
    ],
    stay: 'Seguir esperando',
    close: 'Cerrar',
    danger: false,
  });
});

test('exitAskTexts: a payment warns more and its button is the danger one', () => {
  assert.deepEqual(exitAskTexts('payment'), {
    title: '¿Cerrar NightMail?',
    body: [
      'Hay un pago o un plan en curso. Si cierras ahora, quedará sin terminar. Al volver a abrir NightMail se comprobará si llegó a completarse, y si no, tendrás que repetirlo.',
      'Es más seguro esperar. La app se cerrará sola al terminar.',
    ],
    stay: 'Seguir esperando',
    close: 'Cerrar de todos modos',
    danger: true,
  });
});

test('exitAskTexts: mail not sent yet offers to send it now and close, or to close, and an X that keeps the app open', () => {
  assert.deepEqual(exitAskTexts('sending'), {
    title: '¿Cerrar NightMail?',
    body: ['Hay correos o avisos a tus otros equipos sin salir: si los envías ahora, salen todos juntos, sin esperar su turno.'],
    keepOpen: 'Seguir con la app abierta',
    close: 'Cerrar sin enviar',
    danger: false,
    sendNow: 'Enviar ahora y cerrar',
  });
  assert.equal(exitAskTexts('payment').sendNow, undefined);
  assert.equal(exitAskTexts('walletSync').sendNow, undefined);
  // The wallet keeps its "Seguir esperando" button and has no X.
  assert.equal(exitAskTexts('payment').keepOpen, undefined);
  assert.equal(exitAskTexts('walletSync').stay, 'Seguir esperando');
});

test('exitAskTexts: no «;», «//» or «—» in either language, and English has its own words', () => {
  try {
    for (const locale of ['es', 'en'] as const) {
      prefs.setLocale(locale);
      for (const busy of ['walletSync', 'payment', 'sending'] as const) {
        const { title, body, stay, close, sendNow, keepOpen } = exitAskTexts(busy);
        for (const text of [title, ...body, stay ?? '', close, sendNow ?? '', keepOpen ?? '']) {
          assert.doesNotMatch(text, /;|\/\/|—/, text);
          assert.doesNotMatch(text, /servidor|server/i, text);
        }
      }
    }
    assert.equal(exitAskTexts('walletSync').close, 'Close');
    assert.equal(exitAskTexts('payment').close, 'Close anyway');
    assert.equal(exitAskTexts('payment').stay, 'Keep waiting');
    assert.match(exitAskTexts('walletSync').body[0], /^The wallet is syncing\./);
    assert.equal(exitAskTexts('sending').sendNow, 'Send now and close');
    assert.equal(exitAskTexts('sending').close, 'Close without sending');
    assert.equal(exitAskTexts('sending').keepOpen, 'Keep the app open');
    assert.equal(exitAskTexts('sending').stay, undefined);
  } finally {
    prefs.setLocale('es');
  }
});

// Sending now gives up the wait for a turn, so it is not the main button and the question says so.
test('«Enviar ahora y cerrar» weighs the same as «Cerrar sin enviar», and the body says they all go together', async () => {
  const { readFileSync } = await import('node:fs');
  const dialog = readFileSync(new URL('../src/screens/ExitDialog.tsx', import.meta.url), 'utf8');
  const centre = dialog.slice(dialog.indexOf('nm-dialogo__pie-centro'), dialog.indexOf(') : ('));
  assert.equal(centre.split('button-outline-weak').length, 3, 'both buttons');
  assert.doesNotMatch(centre, /button-solid/);
  assert.ok(centre.indexOf('{text.sendNow}') < centre.indexOf('{text.close}'), 'the same order');
  try {
    prefs.setLocale('es');
    assert.equal(exitAskTexts('sending').body.length, 1);
    assert.match(exitAskTexts('sending').body[0] ?? '', /salen todos juntos, sin esperar su turno\.$/);
    prefs.setLocale('en');
    assert.deepEqual(exitAskTexts('sending').body, [
      'Some mail or notices to your other devices have not gone out yet: if you send them now, they all go together, without waiting for their turn.',
    ]);
  } finally {
    prefs.setLocale('es');
  }
});
