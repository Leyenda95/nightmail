// Front screen, seed phrase and password texts: English says the same as Spanish and the password rules speak the
// language of that moment.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { describeError } from '../src/errors.ts';
import { DICTIONARIES } from '../src/i18n/index.ts';
import { retryNowButton } from '../src/notices.ts';
import { prefs, type Locale } from '../src/prefs.ts';
import { changeErrorPlace, changeProblem, mismatchText, notChangedText, weakText } from '../src/screens/password.ts';

const en = DICTIONARIES.en.onboarding;
const es = DICTIONARIES.es.onboarding;

/** Runs `fn` with the language set and returns it as it was. */
function inLocale(locale: Locale, fn: () => void) {
  const before = prefs.get().locale;
  prefs.setLocale(locale);
  try {
    fn();
  } finally {
    prefs.setLocale(before);
  }
}

test('en onboarding: the fixed glossary', () => {
  assert.equal(en.welcome.showPhrase.title, 'Your recovery phrase');
  assert.equal(en.welcome.restore.phrase, 'Recovery phrase');
  // No note under the phrase about seeing it again in Settings.
  assert.equal('note' in en.welcome.showPhrase, false);
  assert.equal('note' in es.welcome.showPhrase, false);
  assert.equal(DICTIONARIES.en.settings.seed.title, en.welcome.restore.phrase);
  assert.equal(DICTIONARIES.es.settings.seed.title, es.welcome.restore.phrase);
  assert.equal(en.startup.retry, 'Retry');
  assert.equal(en.recovery.retry, 'Retry the restore');
  assert.equal(en.startup.badConfigTitle, 'Configuration incomplete');
  assert.match(en.welcome.restore.recoveringText, /^We're searching Midnight for /);
  assert.equal(en.password.text, 'After that, unlock NightMail with the new password.');
  assert.equal(en.recovery.doneTitle, 'Restore complete');
  assert.match(en.recovery.later, /“Addresses”/);
  assert.match(en.welcome.restore.recoveringText, /vouchers/);
  assert.equal(en.resume.retrying, 'Retrying…');
  assert.equal(en.resume.meanwhile, 'Meanwhile, you can keep using the app.');
});

test('profiles: the same words in both languages, "perfil" and never "cuenta"', () => {
  assert.equal(es.accounts.title, 'Elige un perfil');
  assert.equal(en.accounts.title, 'Choose a profile');
  assert.equal(es.accounts.text, 'Estos son los perfiles guardados en este dispositivo. Cada uno se abre con su propia contraseña.');
  assert.equal(en.accounts.text, 'These are the profiles saved on this device. Each one opens with its own password.');
  assert.equal(es.accounts.name(2), 'Perfil 2');
  assert.equal(en.accounts.name(2), 'Profile 2');
  assert.equal(es.accounts.created('18 nov 2026'), 'Creado el 18 nov 2026');
  assert.equal(en.accounts.created('Nov 18, 2026'), 'Created on Nov 18, 2026');
  assert.equal(es.accounts.recentlyUsed, 'Usado recientemente');
  assert.equal(en.accounts.recentlyUsed, 'Recently used');
  assert.equal(es.accounts.newProfile, 'Nuevo perfil');
  assert.equal(en.accounts.newProfile, 'New profile');
  assert.equal(es.accounts.soon, 'Pronto');
  assert.equal(en.accounts.soon, 'Soon');
  assert.equal(es.accounts.backToAccounts, 'Volver a mis perfiles');
  assert.equal(en.accounts.backToAccounts, 'Back to my profiles');
  assert.equal(es.accounts.failed, 'No se ha podido cambiar de perfil. Vuelve a intentarlo.');
  assert.equal(es.startup.chooseOther, 'Elegir otro perfil');
  assert.equal(en.startup.chooseOther, 'Choose another profile');
  assert.equal(es.startup.profileInUseText, 'Este perfil ya está abierto en otra ventana de NightMail. Usa esa ventana o elige otro perfil.');
  assert.match(en.startup.profileInUseText, /^This profile is already open in another NightMail window\./);
  assert.match(es.seedReveal.hint, /controla tu perfil\.$/);
  assert.match(en.seedReveal.hint, /controls your profile\.$/);
  assert.equal(DICTIONARIES.es.screensMail.sidebar.logOut, 'Cerrar sesión');
  assert.equal(DICTIONARIES.en.screensMail.sidebar.logOut, 'Log out');
  // No visible onboarding text says "cuenta" or "account" any more (the "Sin cuenta" slogan lives in `slogans`).
  const strings = (o: unknown): string[] =>
    typeof o === 'string' ? [o] : typeof o === 'object' && o !== null ? Object.values(o).flatMap(strings) : [];
  for (const text of strings(es)) assert.doesNotMatch(text, /cuenta/i, text);
  for (const text of strings(en)) assert.doesNotMatch(text, /account/i, text);
});

test('the pending notice button: "Retry now" and "Reintentar ahora"', () => {
  inLocale('en', () => assert.equal(retryNowButton(), 'Retry now'));
  inLocale('es', () => assert.equal(retryNowButton(), 'Reintentar ahora'));
});

test('en onboarding: unnamed mailbox and alias (the kind comes from mail.slotKind)', () => {
  const enKind = DICTIONARIES.en.mail.slotKind;
  const esKind = DICTIONARIES.es.mail.slotKind;
  assert.equal(en.recovery.missingName(enKind('mailbox')), 'Missing mailbox name');
  assert.equal(en.recovery.missingName(enKind('alias')), 'Missing alias name');
  assert.equal(en.recovery.nameLabel(enKind('mailbox')), 'Mailbox name');
  assert.equal(en.recovery.nameLabel(enKind('alias')), 'Alias name');
  assert.match(en.recovery.missingNameText(enKind('alias')), /^We couldn't read the alias's name\./);
  // The Spanish as ever.
  assert.equal(es.recovery.missingName(esKind('mailbox')), 'Falta el nombre de un buzón');
  assert.equal(es.recovery.nameLabel(esKind('alias')), 'Nombre del alias');
  assert.equal(
    es.recovery.missingNameText(esKind('mailbox')),
    'No hemos podido leer el nombre del buzón. Escríbelo tal como lo elegiste y comprobaremos que coincide.',
  );
});

test('en onboarding: what it says is still safe matches the Spanish', () => {
  // Phrase saved and encrypted on the device; no plan or addresses until it finishes. Nothing more.
  assert.match(en.recovery.safe, /already saved and encrypted on this device/);
  assert.match(en.recovery.safe, /can't use the plan or the addresses/);
});

test('the password rules in English', () => {
  inLocale('en', () => {
    assert.equal(mismatchText(), "The passwords don't match.");
    assert.equal(weakText('other'), 'Password is not strong enough. Add another word or two. Uncommon words are better.');
    const ok = { current: 'old', next: 'a new long one', repeat: 'a new long one' };
    assert.deepEqual(changeProblem({ ...ok, current: '' }, null), { field: 'current', message: 'Enter your current password.' });
    assert.deepEqual(changeProblem({ ...ok, next: '', repeat: '' }, null), { field: 'next', message: 'Enter the new password.' });
    assert.deepEqual(changeProblem({ ...ok, repeat: '' }, null), { field: 'repeat', message: 'Repeat the new password.' });
    assert.deepEqual(changeProblem({ ...ok, repeat: 'ne' }, null), { field: 'repeat', message: "The passwords don't match." });
    assert.deepEqual(changeProblem(ok, 'date'), { field: 'next', message: 'Dates are easy to guess. Add another word or two. Uncommon words are better.' });
    assert.deepEqual(changeProblem({ current: 'xxxxxxxxxyz', next: 'xxxxxxxxxyz', repeat: 'xxxxxxxxxyz' }, null), {
      field: 'next',
      message: 'The new password is the same as the current one.',
    });
    const placed = changeErrorPlace('storage', describeError({ code: 'storage' }));
    assert.equal(placed.field, null);
    assert.ok(placed.message.startsWith(`${notChangedText()} `));
    assert.equal(notChangedText(), "The password hasn't been changed.");
  });
});

test('the front page language selector: each name in its own language, the same in both dictionaries', () => {
  assert.deepEqual(DICTIONARIES.en.settings.languageNames, { en: 'English', es: 'Español' });
  assert.deepEqual(DICTIONARIES.es.settings.languageNames, DICTIONARIES.en.settings.languageNames);
  assert.equal(DICTIONARIES.en.settings.language.legend, 'Language');
  assert.equal(DICTIONARIES.es.settings.language.legend, 'Idioma');
});

test('the welcome, creating and restoring: every text in both languages', () => {
  assert.deepEqual(es.welcome.menu, {
    title: 'Empieza tu viaje sin registros.',
    text: 'Accede a la experiencia más privada de internet.',
    create: 'Crear un nuevo perfil',
    restore: 'Ya tengo un perfil',
  });
  assert.deepEqual(en.welcome.menu, {
    title: 'Start your journey without signing up.',
    text: 'Access the most private experience on the internet.',
    create: 'Create a new profile',
    restore: 'I already have a profile',
  });
  assert.deepEqual(es.welcome.method, {
    createTitle: 'Protege tu perfil',
    restoreTitle: 'Elige tu método de acceso',
    methods: { phrase: { title: 'Mnemónica', text: 'Frase semilla (24 palabras)' }, passkey: { title: 'Passkey', text: 'Usa un gestor de contraseñas' } },
    passkeyOff: {
      bluetoothOff: 'Activa el Bluetooth de este equipo para usarla.',
      noBluetooth: 'Este equipo no tiene un Bluetooth compatible.',
    },
  });
  assert.deepEqual(en.welcome.method, {
    createTitle: 'Secure your profile',
    restoreTitle: 'Choose your access method',
    methods: { phrase: { title: 'Mnemonic', text: 'Recovery phrase (24 words)' }, passkey: { title: 'Passkey', text: 'Use a password manager' } },
    passkeyOff: {
      bluetoothOff: 'Enable Bluetooth on this computer to use it.',
      noBluetooth: 'This computer has no compatible Bluetooth.',
    },
  });
  assert.deepEqual([es.welcome.device.createTitle, es.welcome.device.restoreTitle], ['¿Dónde la guardas?', '¿Dónde está tu passkey?']);
  assert.deepEqual([en.welcome.device.createTitle, en.welcome.device.restoreTitle], ['Where will you keep it?', 'Where is your passkey?']);
  assert.deepEqual(es.welcome.device.devices, {
    phone: { title: 'iPhone, iPad o dispositivo Android', text: 'Escanea un código QR' },
    key: { title: 'Llave de seguridad', text: 'Conéctala a este equipo' },
  });
  assert.deepEqual(en.welcome.device.devices, {
    phone: { title: 'iPhone, iPad, or Android device', text: 'Scan a QR code' },
    key: { title: 'Security key', text: 'Connect it to this computer' },
  });
  assert.deepEqual(es.welcome.create, {
    title: 'Elige una contraseña',
    text: 'Si la olvidas, solo podrás volver a entrar con la frase semilla del siguiente paso.',
    password: 'Crea una contraseña',
    submit: 'Continuar',
  });
  assert.deepEqual(en.welcome.create, {
    title: 'Choose a password',
    text: 'If you forget it, you can only get back in with the recovery phrase from the next step.',
    password: 'Create password',
    submit: 'Continue',
  });
  assert.equal(es.welcome.confirmPassword, 'Confirma la contraseña');
  assert.equal(en.welcome.confirmPassword, 'Confirm password');
  assert.deepEqual(es.welcome.showPhrase, {
    title: 'Tu frase semilla',
    text: 'No enseñes nunca tu frase semilla. Cualquiera que la tenga puede hacerse con tu perfil.',
    copy: 'Copiar',
    saved: 'He guardado mi frase semilla',
    submit: 'Crear perfil',
    busy: 'Creando tu perfil…',
    lost: 'Esa frase semilla ya no sirve. Vuelve a elegir la contraseña para crear otra.',
  });
  assert.deepEqual(en.welcome.showPhrase, {
    title: 'Your recovery phrase',
    text: 'Never disclose your secret phrase. Anyone can take over your profile with it.',
    copy: 'Copy',
    saved: "I've saved my recovery phrase",
    submit: 'Create profile',
    busy: 'Creating your profile…',
    lost: "That recovery phrase can't be used any more. Choose the password again to create another one.",
  });
  assert.equal(es.welcome.restore.title, 'Restaura tu perfil');
  assert.equal(en.welcome.restore.title, 'Restore your profile');
  assert.equal(es.welcome.restore.text, 'Pega o escribe tus 24 palabras en orden, separadas por espacios.');
  assert.equal(en.welcome.restore.text, 'Paste or type your 24 words in order, separated by spaces.');
});

test('creating: the name and the checked password first, then the words, saved only by "Crear perfil"', () => {
  const welcome = readFileSync(new URL('../src/screens/Welcome.tsx', import.meta.url), 'utf8');
  const create = welcome.slice(welcome.indexOf('function Create('), welcome.indexOf('function Restore('));
  // The core accepts the password before there are any words, and the words are made without saving anything.
  const pair = welcome.slice(welcome.indexOf('function PasswordPair('), welcome.indexOf('function ProfileNameField('));
  assert.match(pair, /if \(!\(await accepts\(p, name\)\)\) \{[^}]*return;\s*\}\s*setOne\(''\);\s*setTwo\(''\);\s*await onSubmit\(p\);/);
  assert.match(create, /onSubmit=\{goOn\}/);
  assert.match(create, /run\(\(\) => api\.draftSeed\(\)\)/);
  // Only the button of the words saves, with the draft id and never with the words themselves.
  assert.equal(create.match(/api\.createSeed\(/g)?.length, 1);
  assert.match(create, /await api\.createSeed\(id, password, name\);/);
  assert.match(create, /onCreate=\{\(\) => void create\(draft\.id\)\}/);
  // Back from the words, or saving that can no longer work: draft and password go together. Leaving also drops the draft.
  assert.match(create, /function backToPassword\(\) \{\s*dropDraft\(\);\s*setPassword\(''\);\s*setDraft\(null\);/);
  assert.match(create, /if \(!canSaveAgain\(errorCode\(e\)\)\) backToPassword\(\);/);
  assert.match(create, /mounted\.current = false;\s*dropDraft\(\);/);
  // Once saved, the password goes before anything else.
  assert.match(create, /draftId\.current = null;\s*setPassword\(''\);\s*await saveProfileName\(name\);/);
  // "Crear perfil" stays off until the box is checked.
  const show = welcome.slice(welcome.indexOf('function ShowPhrase('), welcome.indexOf('interface PairProps'));
  assert.match(show, /const \[saved, setSaved\] = useState\(false\);/);
  assert.match(show, /const ready = saved && !busy;/);
  assert.match(show, /onSubmitWith\(\(\) => ready && onCreate\(\)\)/);
  assert.match(show, /disabled=\{!ready\}/);
  // The copy button just says "Copiar", here and in Settings.
  assert.equal(es.seedReveal.copy, es.welcome.showPhrase.copy);
  assert.equal(en.seedReveal.copy, en.welcome.showPhrase.copy);
});

test('every screen before entering has the language selector, the same as the front page', () => {
  const app = readFileSync(new URL('../src/App.tsx', import.meta.url), 'utf8');
  const welcome = readFileSync(new URL('../src/screens/Welcome.tsx', import.meta.url), 'utf8');
  // A piece of code: from `function name` to the first closing brace at the start of a line.
  const fn = (src: string, name: string) => src.match(new RegExp(`function ${name}\\b[\\s\\S]*?\\n\\}`))?.[0] ?? '';
  // Startup (loading, incomplete configuration, error): the `Startup` frame always paints it, unconditionally.
  assert.match(fn(app, 'Startup'), /^ {8}<Languages \/>$/m);
  for (const kind of ['loading', 'badConfig', 'error']) {
    const block = app.match(new RegExp(`case '${kind}':[\\s\\S]*?</Startup>`))?.[0] ?? '';
    // Loading carries the startup drawing (`opening`) instead of the symbol.
    assert.match(block, kind === 'loading' ? /return \(\s*<Startup opening>/ : /return \(\s*<Startup>/, kind);
  }
  // Front screen (unlock, menu, create, view the phrase, restore and its steps): all inside `Portada`, which paints it.
  assert.match(fn(welcome, 'Portada'), /<Languages \/>/);
  for (const step of ['Unlock', 'ShowPhrase', 'Create', 'Restore', 'Recovering', 'WithPasskey', 'PasskeyIntro', 'Menu', 'MethodStep', 'DeviceStep', 'AccountsScreen']) {
    const returns = fn(welcome, step).match(/return \(\s*<\w+/g) ?? [];
    assert.ok(returns.length > 0, step);
    for (const r of returns) assert.match(r, /<(Portada|ShowPhrase)$/, step);
  }
  // A single selector for all: that of components/Languages.tsx, which stores in `prefs` like Settings.
  for (const src of [app, welcome]) {
    assert.match(src, /import \{ Languages \} from '[./]+\/components\/Languages\.tsx';/);
    assert.doesNotMatch(src, /function Languages\b/);
  }
});

test('the loading and incomplete configuration screens change language with the selector', () => {
  const seen = (locale: Locale) => {
    let out: string[] = [];
    inLocale(locale, () => {
      const s = DICTIONARIES[prefs.get().locale].onboarding.startup;
      out = [s.opening, s.badConfigTitle, s.badConfigText];
    });
    return out;
  };
  const enTexts = seen('en');
  const esTexts = seen('es');
  enTexts.forEach((text, i) => {
    assert.ok(text !== '' && esTexts[i] !== '');
    assert.notEqual(text, esTexts[i]);
  });
});

test('the startup error screen: when the language changes, the title, the error and "Reintentar" change with it', () => {
  // `App` translates when painting: what is seen is `startup` and `describeError` read with the language of that moment.
  const seen = (locale: Locale) => {
    let out: string[] = [];
    inLocale(locale, () => {
      const s = DICTIONARIES[prefs.get().locale].onboarding.startup;
      out = [s.failedTitle, describeError({ code: 'storage' }), s.retry];
    });
    return out;
  };
  const [enTitle, enError, enRetry] = seen('en');
  const [esTitle, esError, esRetry] = seen('es');
  assert.equal(enTitle, "Couldn't open NightMail");
  assert.equal(esTitle, 'No se ha podido abrir NightMail');
  assert.equal(enRetry, 'Retry');
  assert.equal(esRetry, 'Reintentar');
  assert.ok(enError !== '' && esError !== '');
  assert.notEqual(enError, esError);
});
