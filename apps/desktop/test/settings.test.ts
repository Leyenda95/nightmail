// Options of the Settings page: no preference is missing and all are understood. And live language switching:
// what is stored (options, failures, wait reasons) comes out in the language of each moment.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DICTIONARIES } from '../src/i18n/index.ts';
import { BADGE_COUNTS, DEFAULT_PREFS, LAYOUTS, LOCALES, SIZES, THEMES, prefs, type Locale } from '../src/prefs.ts';
import {
  badgeCountChoices,
  canUploadAll,
  languageChoices,
  layoutChoices,
  offersTaskbarBadge,
  privacyChoices,
  sizeChoices,
  themeChoices,
  uploadEnd,
  uploadLine,
} from '../src/screens/settings.ts';
import { failureText, failureWhat, type Failure } from '../src/screens/useAction.ts';
import { midnightLine, serverLine, waitReason } from '../src/sidebar.ts';

/** Runs `fn` with the given language and returns to the tests' Spanish. */
function inLocale<T>(locale: Locale, fn: () => T): T {
  try {
    prefs.setLocale(locale);
    return fn();
  } finally {
    prefs.setLocale('es');
  }
}

test('every theme, layout and language in prefs.ts has its option, without repeats and in the same order', () => {
  assert.deepEqual(themeChoices().map((c) => c.value), [...THEMES]);
  assert.deepEqual(layoutChoices().map((c) => c.value), [...LAYOUTS]);
  assert.deepEqual(languageChoices().map((c) => c.value), [...LOCALES]);
});

test('the privacy modes: «Privado» first (the default), then «Máxima privacidad», with title and text and no drawing', () => {
  assert.deepEqual(privacyChoices().map((c) => c.value), ['private', 'maximum']);
  assert.equal(privacyChoices()[0].title, 'Privado (recomendado)');
  for (const locale of LOCALES) {
    inLocale(locale, () => {
      const s = DICTIONARIES[locale].settings.privacy;
      for (const text of [s.legend, s.text, s.note, s.failed, s.loadFailed]) assert.ok(text.trim(), locale);
      for (const c of privacyChoices()) {
        assert.ok(c.title.trim() && c.text?.trim(), `${locale} ${c.value}`);
        assert.equal(c.art, undefined, `${locale} ${c.value}`);
        assert.equal(c.boxes, 0, `${locale} ${c.value}`);
      }
    });
  }
});

test('the «Subir todo ahora» line of the privacy card: what waits, the address going up, how the run ended', () => {
  const idle = {
    sent: 0,
    changes: 0,
    addresses: 0,
    running: false,
    done: 0,
    total: 0,
    preparing: false,
    left: 0,
    serverWait: false,
  };
  assert.equal(uploadLine(idle, null), 'Todo está en el servidor.');
  assert.equal(canUploadAll(idle), false, 'nothing waits: nothing to press');
  assert.equal(canUploadAll(null), false, 'not read yet');
  const waiting = { ...idle, sent: 20, changes: 35, addresses: 8 };
  assert.equal(uploadLine(waiting, null), 'Faltan por subir 20 mensajes enviados y 35 avisos de leído o borrado, de 8 direcciones.');
  assert.equal(canUploadAll(waiting), true);
  const one = { ...idle, sent: 1, changes: 1, addresses: 1 };
  assert.equal(uploadLine(one, null), 'Faltan por subir 1 mensaje enviado y 1 aviso de leído o borrado, de 1 dirección.');
  assert.equal(uploadLine({ ...idle, changes: 3, addresses: 2 }, null), 'Faltan por subir 3 avisos de leído o borrado, de 2 direcciones.');
  assert.equal(uploadLine({ ...idle, sent: 2, addresses: 1 }, null), 'Faltan por subir 2 mensajes enviados, de 1 dirección.');
  assert.equal(uploadLine({ ...idle, sent: 1, addresses: 1 }, null), 'Falta por subir 1 mensaje enviado, de 1 dirección.');
  const running = { ...waiting, running: true, done: 2, total: 8 };
  assert.equal(uploadLine(running, null), 'Subiendo. Dirección 3 de 8.');
  assert.equal(canUploadAll(running), false, 'disabled while it runs');
  assert.equal(uploadLine({ ...running, done: 8 }, null), 'Subiendo. Dirección 8 de 8.', 'never past the last');
  const preparing = { ...running, done: 0, preparing: true };
  assert.equal(uploadLine(preparing, null), 'Preparando la subida…', 'before the first moment');
  assert.equal(canUploadAll(preparing), false);
  assert.equal(uploadEnd(idle), 'done');
  const done = 'Copia completa. Lo que estaba pendiente ya está en el servidor. Las 24 palabras no traen el historial: para eso, usa una copia o Pasar el historial.';
  assert.equal(uploadLine(idle, uploadEnd(idle)), done);
  // The end is judged by the run's own turns, not by what waits now (something new may have come since).
  assert.equal(uploadEnd({ ...waiting, done: 8, total: 8 }), 'done', 'every turn took everything');
  const left = { ...waiting, done: 8, total: 8, left: 2 };
  assert.equal(uploadEnd(left), 'partial');
  assert.equal(
    uploadLine(left, 'partial'),
    'No se ha podido subir todo. Quedan pendientes 2 direcciones. Comprueba la conexión y vuelve a intentarlo.',
  );
  const asked = { ...left, serverWait: true };
  assert.equal(uploadEnd(asked), 'wait', 'the server asked to wait');
  const wait = 'El servidor está ocupado. NightMail subirá el resto más tarde.';
  assert.equal(uploadLine(asked, 'wait'), wait);
  const since = 'Faltan por subir 20 mensajes enviados y 35 avisos de leído o borrado, de 8 direcciones.';
  assert.equal(uploadLine(waiting, 'done'), since, 'something new since the run ended');
  inLocale('en', () => {
    assert.equal(uploadLine(idle, null), 'Everything is on the server.');
    assert.equal(uploadLine(one, null), '1 sent message and 1 read or delete notice from 1 address still to upload.');
    assert.equal(uploadLine(running, null), 'Uploading. Address 3 of 8.');
    assert.equal(uploadLine(preparing, null), 'Getting ready to upload…');
    const partial = "Couldn't upload everything. 1 address is still pending. Check the connection and try again.";
    assert.equal(uploadLine({ ...left, left: 1 }, 'partial'), partial);
    const later = 'The server is busy. NightMail will upload the rest later.';
    assert.equal(uploadLine(asked, 'wait'), later);
  });
  for (const locale of LOCALES) {
    const s = DICTIONARIES[locale].settings.privacy.upload;
    const texts = [s.text, s.button, s.nothing, s.preparing, s.done, s.wait, s.failed, s.loadFailed];
    for (const text of texts) assert.ok(text.trim(), locale);
  }
  assert.equal(DICTIONARIES.es.settings.privacy.upload.button, 'Subir todo ahora');
});

test('the taskbar number: its two options (on first, the default), with title and text and no drawing', () => {
  assert.deepEqual(badgeCountChoices().map((c) => c.value), [...BADGE_COUNTS]);
  assert.equal(badgeCountChoices()[0].value, DEFAULT_PREFS.badgeCount);
  assert.equal(DICTIONARIES.es.settings.badgeCount.legend, 'Mostrar el número de correos sin leer en el icono de la barra de tareas');
  for (const locale of LOCALES) {
    inLocale(locale, () => {
      for (const c of badgeCountChoices()) {
        assert.ok(c.title.trim() && c.text?.trim(), `${locale} ${c.value}`);
        assert.equal(c.art, undefined, `${locale} ${c.value}`);
        assert.equal(c.boxes, 0, `${locale} ${c.value}`);
      }
    });
  }
});

test('the taskbar number setting is offered only on Windows', () => {
  assert.equal(offersTaskbarBadge('Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36 Edg/130.0'), true);
  assert.equal(offersTaskbarBadge('Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15'), false);
  assert.equal(offersTaskbarBadge('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15'), false);
  assert.equal(offersTaskbarBadge(''), false);
});

test('every option has a title, text and drawing (languages, only title and drawing)', () => {
  for (const locale of LOCALES) {
    inLocale(locale, () => {
      for (const c of [...themeChoices(), ...layoutChoices(), ...sizeChoices('100')]) {
        assert.ok(c.title.trim() && c.text?.trim() && c.art.trim(), `${locale} ${c.value}`);
      }
      for (const c of languageChoices()) assert.ok(c.title.trim() && c.art.trim() && c.glyph, `${locale} ${c.value}`);
    });
  }
});

test('the three-panel option draws 3 boxes and the others 2', () => {
  for (const c of [...themeChoices(), ...layoutChoices()]) assert.equal(c.boxes, c.value === 'tres' ? 3 : 2, c.value);
});

test('every size in prefs.ts has its option, in order, with its "Aa" growing each time and no boxes', () => {
  const sizes = sizeChoices('150');
  assert.deepEqual(sizes.map((c) => c.value), [...SIZES]);
  assert.deepEqual(sizes.map((c) => c.title), ['Automático (150 %)', '100 %', '125 %', '150 %']);
  assert.deepEqual(sizes.map((c) => c.scale), [1.5, 1, 1.25, 1.5]);
  assert.deepEqual(sizes.map((c) => c.text), [
    'Se ajusta a la pantalla.',
    'Tamaño normal.',
    'Un 25 % más grande.',
    'Un 50 % más grande.',
  ]);
  for (const c of sizes) {
    assert.equal(c.boxes, 0, c.value);
    assert.equal(c.glyph, 'Aa', c.value);
  }
});

test('"Automático" says the size in use, and its "Aa" is at that scale', () => {
  const [auto] = sizeChoices('100');
  assert.equal(auto.title, 'Automático (100 %)');
  assert.equal(auto.scale, 1);
  assert.equal(sizeChoices('150')[0].title, 'Automático (150 %)');
  assert.equal(inLocale('en', () => sizeChoices('125'))[0].title, 'Automatic (125%)');
});

test('en: sizes with the English percent sign, without a space', () => {
  const sizes = inLocale('en', () => sizeChoices('150'));
  assert.deepEqual(sizes.map((c) => c.title), ['Automatic (150%)', '100%', '125%', '150%']);
  assert.deepEqual(sizes.map((c) => c.text), ['Matches your screen.', 'Normal size.', '25% larger.', '50% larger.']);
});

test('en: Settings texts', () => {
  const s = DICTIONARIES.en.settings;
  assert.equal(s.language.legend, 'Language');
  assert.equal(s.layout.legend, 'Layout');
  assert.equal(s.theme.legend, 'Theme');
  assert.equal(s.size.legend, 'Interface size');
  assert.equal(s.password.title, 'Password');
  assert.equal(s.password.change, 'Change password');
  assert.equal(s.version, 'NightMail version');
  assert.match(s.password.text, /recovery phrase/);
  assert.deepEqual(inLocale('en', layoutChoices).map((c) => c.title), ['Three panels', 'Two panels']);
  assert.deepEqual(inLocale('en', themeChoices).map((c) => c.title), ['System', 'Light', 'Dark']);
});

test('language names are always written in their own language, whatever the interface language', () => {
  assert.deepEqual(DICTIONARIES.en.settings.languageNames, DICTIONARIES.es.settings.languageNames);
  for (const locale of LOCALES) {
    const choices = inLocale(locale, languageChoices);
    assert.deepEqual(choices.map((c) => c.title), ['English', 'Español'], locale);
    assert.deepEqual(choices.map((c) => c.lang), ['en', 'es'], locale);
    assert.deepEqual(choices.map((c) => c.glyph), ['En', 'Es'], locale);
  }
});

test('live: the options come out in the language current when they are requested', () => {
  assert.equal(layoutChoices()[0].title, 'Tres paneles');
  assert.equal(inLocale('en', layoutChoices)[0].title, 'Three panels');
  assert.equal(layoutChoices()[0].title, 'Tres paneles');
});

test('live: a stored failure is translated when read, not when stored', () => {
  const failure: Failure = { error: { code: 'wrongPassword' } };
  assert.equal(failureText(failure), 'Contraseña incorrecta. Vuelve a intentarlo.');
  assert.equal(inLocale('en', () => failureText(failure)), 'Wrong password. Try again.');
  assert.equal(inLocale('en', () => failureWhat(failure)), 'Wrong password.');
  assert.equal(failureWhat(failure), 'Contraseña incorrecta.');
  assert.equal(failureText(null), null);
  assert.equal(failureWhat(null), null);
});

test("live: a failure's own text (`explain`) is also requested again in the new language", () => {
  const explain = (code: string | null) =>
    code === 'stillPending' ? (prefs.get().locale === 'en' ? 'Still pending.' : 'Sigue pendiente.') : null;
  const failure: Failure = { error: { code: 'stillPending' }, explain };
  assert.equal(failureText(failure), 'Sigue pendiente.');
  assert.equal(inLocale('en', () => failureText(failure)), 'Still pending.');
  // With no text of its own for that code, the usual one.
  assert.equal(failureText({ error: { code: 'wrongPassword' }, explain }), 'Contraseña incorrecta. Vuelve a intentarlo.');
});

test("live: changing the language does not change the bar's wait reason (the grey→red timer does not restart)", () => {
  const ready = { state: 'ready', sidecarVersion: '0.1.0' } as const;
  const noData = { health: null, failed: false };
  const lines = () => [
    midnightLine(null, noData),
    midnightLine(ready, noData),
    serverLine(noData),
    serverLine({ ...noData, failed: true }),
  ];
  const es = lines();
  const en = inLocale('en', lines);
  assert.deepEqual(en.map(waitReason), es.map(waitReason));
  assert.deepEqual(es.map(waitReason), ['silent', 'checking', 'checking', 'notChecked']);
  assert.notDeepEqual(en.map((l) => l.text), es.map((l) => l.text));
});

test('"Relleno de escrituras": both languages say what it costs, measured, and what stays visible without it', () => {
  for (const locale of LOCALES) {
    const s = DICTIONARIES[locale].settings.coverWrites;
    // The figure `what_the_cover_costs_in_data` measures (mail::cover), in megabytes a day.
    assert.match(s.on.text, /13 MB/);
    assert.match(s.on.text, locale === 'es' ? /medido/ : /measured/);
    // Off is the default, and its text does not promise what only the cover gives.
    assert.match(s.off.text, locale === 'es' ? /puede ver cuándo/ : /can see when/);
    assert.match(s.legend, /experimental/);
  }
});
