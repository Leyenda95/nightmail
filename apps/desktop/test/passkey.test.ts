// Creating and restoring with a passkey on the phone or on a security key: the order of the calls to the core, what each stage shows, and the
// texts.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { describeError, describePasskeyError } from '../src/errors.ts';
import { DICTIONARIES } from '../src/i18n/index.ts';
import { createPasskeyRequest, OPENING, withStage, type PasskeyView } from '../src/passkey.ts';
import type { PasskeyStage } from '../src/bindings/PasskeyStage.ts';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');
const qr = (path = 'M0 0h1v1h-1z'): PasskeyStage => ({ stage: 'qr', image: { size: 53, path }, seconds: 300 });
const settled = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve();
};

/** A core whose answers are given by hand. `log`: the calls, in order. */
function setup() {
  const log: string[] = [];
  const views: PasskeyView[] = [];
  const asks: { give: (draft: number) => Promise<void>; fail: (error: object) => Promise<void> }[] = [];
  let saving: object | null = null;
  let tell: (stage: PasskeyStage) => void = () => undefined;
  const request = createPasskeyRequest({
    ask: () => {
      log.push('ask');
      return new Promise((resolve, reject) => {
        asks.push({ give: (draft) => (resolve(draft), settled()), fail: (error) => (reject(error), settled()) });
      });
    },
    save: (draft) => {
      log.push(`save ${draft}`);
      return saving === null ? Promise.resolve() : Promise.reject(saving);
    },
    cancel: () => (log.push('cancel'), Promise.resolve()),
    discard: (draft) => (log.push(`discard ${draft}`), Promise.resolve()),
    listen: (on) => {
      log.push('listen');
      tell = on;
      return Promise.resolve(() => void log.push('unlisten'));
    },
    show: (view) => views.push(view),
    done: () => log.push('done'),
    back: (error) => log.push(`back ${JSON.stringify(error)}`),
  });
  return {
    request,
    log,
    asks,
    phases: () => views.map((v) => v.phase),
    last: () => views[views.length - 1],
    tell: (stage: PasskeyStage) => tell(stage),
    failSaving: (error: object | null) => (saving = error),
  };
}

test('the stages: the code stays while waiting, and a second code says so', () => {
  const first = withStage(OPENING, qr('a'));
  assert.deepEqual(first, { phase: 'scan', image: { size: 53, path: 'a' }, again: false, notice: null });
  const waiting = withStage(first, { stage: 'waiting', notice: 'phoneNotHeard' });
  assert.deepEqual(waiting, { ...first, notice: 'phoneNotHeard' });
  assert.deepEqual(withStage(waiting, { stage: 'connecting' }), { phase: 'connecting' });
  const confirm = withStage({ phase: 'connecting' }, { stage: 'confirm', seconds: 180 });
  assert.deepEqual(confirm, { phase: 'confirm' });
  assert.deepEqual(withStage(confirm, { stage: 'waiting', notice: 'otherCode' }), confirm, 'without a code there is nothing to wait for');
  assert.deepEqual(withStage(confirm, qr('b')), { phase: 'scan', image: { size: 53, path: 'b' }, again: true, notice: null });
});

test('the stages of a security key: each step with the name Windows gives the passkey, and trying again starts over', async () => {
  const step = (n: number): PasskeyStage => ({ stage: 'key', step: n, steps: 2, label: 'NightMail 7F3A', seconds: 120 });
  assert.deepEqual(withStage(OPENING, step(1)), { phase: 'key', step: 1, steps: 2, label: 'NightMail 7F3A' });
  const c = setup();
  void c.request.start();
  await settled();
  c.tell(step(1));
  c.tell(step(2));
  await c.asks[0].fail({ code: 'passkey', reason: 'busy' });
  assert.deepEqual(c.phases(), ['opening', 'key', 'key', 'failed']);
  void c.request.start();
  await settled();
  assert.deepEqual(c.last(), OPENING);
  await c.asks[1].give(7);
  assert.deepEqual(c.log.slice(-2), ['save 7', 'done']);
});

test('it listens before asking, saves the draft it is given and ends without cancelling', async () => {
  const c = setup();
  void c.request.start();
  await settled();
  c.tell(qr());
  c.tell({ stage: 'confirm', seconds: 180 });
  await c.asks[0].give(7);
  assert.deepEqual(c.log, ['listen', 'ask', 'unlisten', 'save 7', 'done']);
  assert.deepEqual(c.phases(), ['opening', 'scan', 'confirm', 'saving']);
  c.request.stop();
  assert.equal(c.log.at(-1), 'done', 'saved: nothing to cancel nor to drop');
});

test('leaving cancels, and what arrives later only drops its draft', async () => {
  const c = setup();
  void c.request.start();
  await settled();
  c.tell(qr());
  c.request.stop();
  c.tell({ stage: 'confirm', seconds: 180 });
  await c.asks[0].give(7);
  assert.deepEqual(c.log, ['listen', 'ask', 'cancel', 'unlisten', 'discard 7']);
  assert.deepEqual(c.phases(), ['opening', 'scan']);
  // A failure that arrives late says nothing either.
  const d = setup();
  void d.request.start();
  await settled();
  d.request.stop();
  await d.asks[0].fail({ code: 'passkey', reason: 'cancelled' });
  assert.deepEqual(d.phases(), ['opening']);
});

test('a new request waits for the last cancellation', async () => {
  let cancelled: () => void = () => undefined;
  const log: string[] = [];
  const make = (name: string) =>
    createPasskeyRequest({
      ask: () => (log.push(`ask ${name}`), new Promise<number>(() => undefined)),
      save: () => Promise.resolve(),
      cancel: () => (log.push(`cancel ${name}`), new Promise<void>((resolve) => (cancelled = resolve))),
      discard: () => Promise.resolve(),
      listen: () => Promise.resolve(() => undefined),
      show: () => undefined,
      done: () => undefined,
      back: () => undefined,
    });
  const a = make('a');
  void a.start();
  await settled();
  a.stop();
  void make('b').start();
  await settled();
  assert.deepEqual(log, ['ask a', 'cancel a']);
  cancelled();
  await settled();
  assert.deepEqual(log, ['ask a', 'cancel a', 'ask b']);
});

test('a failure stays on the screen and trying again asks for another code', async () => {
  const c = setup();
  void c.request.start();
  await settled();
  c.tell(qr());
  const error = { code: 'passkey', reason: 'expired' };
  await c.asks[0].fail(error);
  assert.deepEqual(c.last(), { phase: 'failed', error });
  void c.request.start();
  await settled();
  assert.deepEqual(c.last(), OPENING);
  c.tell(qr());
  assert.equal((c.last() as { again: boolean }).again, false, 'the first code of a new request');
  await c.asks[1].give(8);
  assert.ok(c.log.includes('save 8') && !c.log.some((l) => l.startsWith('back')));
});

test('if saving fails, trying again only saves, unless the draft or the password no longer serve', async () => {
  const c = setup();
  c.failSaving({ code: 'storage' });
  void c.request.start();
  await settled();
  await c.asks[0].give(7);
  assert.equal(c.last().phase, 'failed');
  c.failSaving(null);
  await c.request.start();
  assert.equal(c.asks.length, 1, 'the phone is not asked twice');
  assert.deepEqual(c.log.slice(-2), ['save 7', 'done']);

  const lost = setup();
  lost.failSaving({ code: 'notFound' });
  void lost.request.start();
  await settled();
  await lost.asks[0].give(7);
  assert.equal(lost.last().phase, 'failed');
  void lost.request.start();
  await settled();
  assert.equal(lost.asks.length, 2, 'the draft is gone: the phone again');

  const weak = setup();
  weak.failSaving({ code: 'weakPassword', reason: 'word' });
  void weak.request.start();
  await settled();
  await weak.asks[0].give(7);
  assert.deepEqual(weak.log.slice(-2), ['discard 7', 'back {"code":"weakPassword","reason":"word"}']);

  // Left with the draft waiting to be saved again: it goes.
  const left = setup();
  left.failSaving({ code: 'storage' });
  void left.request.start();
  await settled();
  await left.asks[0].give(7);
  left.request.stop();
  assert.deepEqual(left.log.slice(-2), ['discard 7', 'cancel']);
});

test('the errors: one short sentence, and what to do only if it is more than trying again', () => {
  assert.equal(describeError({ code: 'passkey', reason: 'expired' }), 'Se ha acabado el tiempo.');
  assert.equal(
    describeError({ code: 'passkey', reason: 'bluetoothOff' }),
    'El Bluetooth de este equipo está desactivado. Actívalo y vuelve a intentarlo.',
  );
  assert.equal(describeError({ code: 'passkey', reason: 'toString' }), DICTIONARIES.es.errors.passkey.failed.what);
  for (const locale of ['es', 'en'] as const) {
    for (const [reason, { what, action }] of Object.entries(DICTIONARIES[locale].errors.passkey)) {
      assert.ok(`${what} ${action ?? ''}`.length <= 105, `${locale} ${reason}`);
    }
  }
});

test('the errors of a security key: never said as if the phone had answered', () => {
  const key = (reason: string) => describePasskeyError({ code: 'passkey', reason }, 'key');
  assert.equal(key('busy'), 'Hay otra petición abierta. Cierra también la ventana de Windows.');
  assert.equal(key('expired'), 'Se ha acabado el tiempo. Cierra también la ventana de Windows.');
  assert.equal(key('notAKey'), 'Eso no era una llave de seguridad.');
  assert.equal(key('unsuitableKey'), 'Esta llave no sirve para NightMail.');
  assert.equal(key('keyFull'), 'La llave no tiene hueco libre.');
  for (const reason of ['refused', 'expired', 'noPasskey', 'otherKind', 'cancelled', 'failed', 'busy', 'notAKey', 'unsuitableKey', 'keyFull', 'toString', 'new']) {
    assert.doesNotMatch(key(reason), /dispositivo|iPhone/, reason);
  }
  assert.equal(key('new'), key('failed'));
  // With the phone, or when it was not the passkey that failed, the usual text.
  assert.equal(describePasskeyError({ code: 'passkey', reason: 'expired' }, 'phone'), 'Se ha acabado el tiempo.');
  assert.equal(describePasskeyError({ code: 'storage' }, 'key'), describeError({ code: 'storage' }));
  for (const locale of ['es', 'en'] as const) {
    const { passkey, securityKey } = DICTIONARIES[locale].errors;
    for (const reason of Object.keys(securityKey)) assert.ok(Object.hasOwn(passkey, reason), `${locale} ${reason}`);
  }
});

test('the texts of the passkey steps, in both languages', () => {
  const [es, en] = [DICTIONARIES.es.onboarding.welcome.passkey, DICTIONARIES.en.onboarding.welcome.passkey];
  assert.equal(es.introTitle, 'Autenticación requerida');
  assert.equal(en.introTitle, 'Authentication required');
  assert.equal(es.introText.phone, 'Escanea el código con tu dispositivo y confirma con tu huella, tu cara o tu PIN.');
  assert.equal(es.text, 'Activa el Bluetooth del dispositivo y escanea el código con la cámara.');
  assert.equal(en.text, "Turn on the device's Bluetooth and scan the code with its camera.");
  assert.equal(es.introText.key, 'Ten a mano tu llave y su PIN.');
  assert.equal(en.introText.key, 'Have your key and its PIN at hand.');
  assert.deepEqual([es.key.title, es.key.step(1, 2), es.key.closeWindow], [
    'Sigue en la ventana de Windows',
    'Paso 1 de 2',
    'Cierra también la ventana de Windows.',
  ]);
  assert.deepEqual([en.key.title, en.key.step(1, 2), en.key.closeWindow], [
    'Continue in the Windows window',
    'Step 1 of 2',
    'Close the Windows window too.',
  ]);
  assert.equal(es.passwordText, 'Si la olvidas, solo podrás volver a entrar con tu passkey.');
  assert.equal(en.passwordText, 'If you forget it, you can only get back in with your passkey.');
  assert.equal(es.restoreSubmit, 'Crear perfil');
  assert.equal(en.restoreSubmit, 'Create profile');
  // Every notice of the core has its text, each one different.
  const notices = [...read('../src/bindings/PasskeyNotice.ts').split('export type')[1].matchAll(/"(\w+)"/g)].map((m) => m[1]);
  for (const s of [es, en]) assert.deepEqual(Object.keys(s.notices).sort(), [...notices].sort());
  assert.equal(new Set([...Object.values(es.notices), ...Object.values(es.status)]).size, 8);
});

test('what scans the code can be a tablet too: no text of either language calls it a phone', () => {
  for (const locale of ['es', 'en'] as const) {
    const { errors, onboarding } = DICTIONARIES[locale];
    const { method, device, passkey } = onboarding.welcome;
    const texts: string[] = [];
    const walk = (value: unknown) => {
      if (typeof value === 'string') texts.push(value);
      else if (typeof value === 'object' && value !== null) Object.values(value).forEach(walk);
    };
    walk([method, device, passkey, errors.passkey, errors.securityKey]);
    assert.ok(texts.length > 60, locale);
    assert.deepEqual(texts.filter((text) => /móvil|teléfono|\bphone/i.test(text)), []);
  }
});

test('no text takes for granted that the 24 words are written down', () => {
  for (const locale of ['es', 'en'] as const) {
    const { onboarding, settings } = DICTIONARIES[locale];
    for (const text of [onboarding.deleteProfile.words, onboarding.deleteProfile.cardText, settings.password.more, settings.copies.text]) {
      assert.match(text, /passkey/, text);
      assert.doesNotMatch(text, /apuntad|written down/, text);
    }
    assert.doesNotMatch(settings.devices.text + settings.devices.more, /24/);
  }
});

test('the code: black on white in both themes, named for the screen reader, and its state announced', () => {
  const screen = read('../src/screens/PasskeyCode.tsx');
  assert.match(screen, /role="img" aria-label=\{t\(\)\.onboarding\.welcome\.passkey\.qrAlt\}/);
  assert.match(screen, /<path d=\{path\} fill="#000" \/>/);
  assert.match(screen, /<Progreso stage=\{statusText\(view, 'phone', saving\)\} \/>/);
  assert.match(screen, /return \(\) => request\.stop\(\);/);
  assert.match(read('../src/components/Progreso.tsx'), /role="status"/);
  assert.match(read('../src/styles/app.css'), /\.nm-qr--codigo \{ background: #fff; \}/);
  // The retry button goes to the left of the other.
  assert.ok(screen.indexOf('{s.retry}') < screen.indexOf('{s.cancel}'));
});

test('a passkey that cannot be used now is shown off with its reason, and the answer is asked again on coming back', () => {
  const welcome = read('../src/screens/Welcome.tsx');
  assert.match(welcome, /aria-disabled=\{off !== null \|\| undefined\} onClick=\{\(\) => off === null && onPick\(\)\}/);
  assert.match(welcome, /\{off \?\? words\.text\}/);
  assert.match(read('../src/passkey.ts'), /window\.addEventListener\('focus', check\);/);
});

test('each option has its icon before its text, with the colour of the row', () => {
  const welcome = read('../src/screens/Welcome.tsx');
  const row = welcome.split('function OptionRow')[1].split('\n}\n')[0];
  assert.match(row, /<Icon name=\{icon\} size=\{20\} className="nm-cuenta__icono" \/>\s*<span className="nm-cuenta__txt">/);
  assert.match(welcome, /\{ phrase: 'word-list', passkey: 'fingerprint' \}/);
  assert.match(welcome, /\{ phone: 'qr', key: 'security-key' \}/);
  // `Icon` is hidden from the screen reader, so the name of the button is only its text.
  assert.match(read('../src/components/Icon.tsx'), /aria-hidden="true"/);
  assert.doesNotMatch(read('../src/styles/app.css'), /\.nm-cuenta__icono[^{]*\{[^}]*color/);
});

test('cancelling with a security key says that the window of Windows may stay, only while it was being asked', () => {
  assert.match(read('../src/screens/PasskeyCode.tsx'), /onClick=\{\(\) => onCancel\(!failed\)\}/);
  const welcome = read('../src/screens/Welcome.tsx');
  assert.match(welcome, /setWindowLeft\(asked && device === 'key'\);/);
  assert.match(welcome, /setWindowLeft\(false\);\s*setPassword\(chosen\);/);
});
