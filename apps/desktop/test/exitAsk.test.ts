// The question when the window is closed while the wallet is busy (`exitAsk.ts`).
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

test('exitAskTexts: no «;», «//» or «—» in either language, and English has its own words', () => {
  try {
    for (const locale of ['es', 'en'] as const) {
      prefs.setLocale(locale);
      for (const busy of ['walletSync', 'payment'] as const) {
        const { title, body, stay, close } = exitAskTexts(busy);
        for (const text of [title, ...body, stay, close]) assert.doesNotMatch(text, /;|\/\/|—/, text);
      }
    }
    assert.equal(exitAskTexts('walletSync').close, 'Close');
    assert.equal(exitAskTexts('payment').close, 'Close anyway');
    assert.equal(exitAskTexts('payment').stay, 'Keep waiting');
    assert.match(exitAskTexts('walletSync').body[0], /^The wallet is syncing\./);
  } finally {
    prefs.setLocale('es');
  }
});
