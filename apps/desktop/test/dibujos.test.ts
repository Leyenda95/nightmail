// The animated drawings: which one goes on each screen, the setting that turns them off inside the mailbox (its default by
// system), how long the "sent" one stays, and the rules of their CSS (only transform and opacity, they pause, 24 sparks).
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';
import {
  DRAWINGS,
  emptyDrawing,
  FRONT_DRAWINGS,
  frontDrawing,
  isWindows,
  SENT_DRAWING_MS,
  sentCountdown,
  showSentDrawing,
} from '../src/dibujos.ts';
import { DICTIONARIES } from '../src/i18n/index.ts';
import { createPrefs, defaultDrawings, DEFAULT_PREFS, DRAWING_MODES, parseDrawings, prefs, STORAGE_KEYS, type Locale, type PrefsStorage } from '../src/prefs.ts';
import { drawingChoices } from '../src/screens/settings.ts';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');
const WINDOWS = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36 Edg/130.0';
const LINUX = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15';

// --- Which drawing goes where

test("the front screen: each step has its own drawing, and the others keep the brand's night", () => {
  assert.equal(frontDrawing('menu'), 'elegir', 'create or restore: "Dos caminos"');
  assert.equal(frontDrawing('frase'), 'frase', 'the 24 words: "Veinticuatro chispas"');
  assert.equal(frontDrawing('restaurar'), 'restaurar', 'restore from the phrase: "La luz vuelve"');
  assert.equal(frontDrawing('clave'), 'nombre', 'name and password, one step: "Una luz con nombre"');
  assert.equal(frontDrawing('desbloquear'), 'clave', 'unlock: "A cubierto entre la hierba"');
  assert.equal(frontDrawing('progreso'), 'recuperando', '"Recuperando tus direcciones": "Tus luces vuelven a encenderse"');
  // While a step waits for its content its drawing is already the one it becomes (it does not change under the box).
  assert.equal(frontDrawing('menu-espera'), 'elegir');
  assert.equal(frontDrawing('metodo'), 'elegir', 'choosing the method keeps the drawing of the menu');
  assert.equal(frontDrawing('metodo-espera'), 'elegir');
  assert.equal(frontDrawing('dispositivo'), 'elegir', 'and so does choosing where the passkey is kept');
  assert.equal(frontDrawing('aviso-passkey'), 'restaurar', 'before restoring with a passkey');
  assert.equal(frontDrawing('codigo'), frontDrawing('clave'), 'the code for the phone keeps the drawing of the password');
  for (const step of [undefined, 'cuentas', 'perfil-nuevo', 'informe', 'reintento', 'toString', 'constructor']) {
    assert.equal(frontDrawing(step), null, String(step));
  }
  for (const id of Object.values(FRONT_DRAWINGS)) assert.ok((DRAWINGS as readonly string[]).includes(id), id);
});

test('Welcome.tsx: each step passes the step name that gives its drawing', () => {
  const welcome = read('../src/screens/Welcome.tsx');
  const between = (from: string, to: string) => welcome.slice(welcome.indexOf(from), welcome.indexOf(to));
  const steps = (code: string) => [...code.matchAll(/<Portada paso="([^"]+)">/g)].map((m) => m[1]);
  assert.deepEqual(steps(between('function Unlock(', 'function ShowPhrase(')), ['desbloquear']);
  assert.deepEqual(steps(between('function ShowPhrase(', 'interface PairProps')), ['frase']);
  // Create: the name and the password (the words are `ShowPhrase`).
  assert.deepEqual(steps(between('function Create(', 'type RecoveryState')), ['clave']);
  assert.deepEqual(steps(between('function Recovering(', 'function Restore(')), ['informe', 'reintento', 'progreso']);
  assert.deepEqual(steps(between('function Restore(', 'interface WithPasskeyProps')), ['restaurar']);
  assert.deepEqual(steps(between('function WithPasskey(', 'interface MenuProps')), ['codigo', 'clave', 'aviso-passkey']);
  assert.deepEqual(steps(between('function Menu(', 'function MethodStep(')), ['menu-espera', 'menu']);
  assert.deepEqual(steps(between('function MethodStep(', 'function NetworkStep(')), ['metodo', 'dispositivo']);
  // The network step of creating or restoring on a first run: the same step as "Nuevo perfil", with the brand's night.
  assert.deepEqual(steps(between('function NetworkStep(', 'type Mode = ')), ['perfil-nuevo']);
  assert.equal(frontDrawing('perfil-nuevo'), null);
  // The frame puts the step's drawing in the night panel, or the brand's night.
  const frame = between('function Portada(', 'function Back(');
  assert.match(frame, /const drawing = frontDrawing\(paso\);/);
  assert.match(frame, /\{drawing === null \? <Noche \/> : <StepDrawing id=\{drawing\} quiet=\{quiet\} \/>\}/);
  // A drawing uses up the opening's night entrance, as a night does: a night shown later in the same opening (the
  // profile list after the unlock drawing) does not enter late.
  assert.match(between('function StepDrawing(', 'function Portada('), /useOpeningShown\(\);\s*return <Escena id=\{id\} quiet=\{quiet\} glide \/>;/);
  const opening = read('../src/nightOpening.ts');
  assert.match(opening, /export function useNightEntrance\(\)[\s\S]*?const mounted = useOpeningShown\(\);/);
});

test('the empty inbox: with no address, the one that leaves yours, otherwise the calm night', () => {
  assert.equal(emptyDrawing('primer-uso'), 'primera');
  assert.equal(emptyDrawing('vacia'), 'vacia');
  assert.equal(emptyDrawing('recortada'), 'vacia');
  assert.equal(emptyDrawing('restauracion-pendiente'), 'vacia');
  const inbox = read('../src/screens/Inbox.tsx');
  assert.match(inbox, /<Escena id=\{emptyDrawing\(state\.kind\)\} still=\{drawings === 'off'\} \/>/);
  assert.doesNotMatch(inbox, /ilustracion-bandeja-vacia\.svg|<img/);
});

test('startup: the loading screen shows the lantern lighting up instead of the symbol', () => {
  const app = read('../src/App.tsx');
  assert.match(app, /\{opening \? \(\s*<div className="nm-arranque">\s*<Arranque glide \/>/);
  assert.match(app, /case 'loading':\s*return \(\s*<Startup opening>/);
});

// --- The setting

test('the drawings default: on in Windows, off elsewhere', () => {
  assert.equal(isWindows(WINDOWS), true);
  assert.equal(isWindows(LINUX), false);
  assert.equal(defaultDrawings(WINDOWS), 'on');
  assert.equal(defaultDrawings(LINUX), 'off');
  assert.equal(defaultDrawings(''), 'off');
  assert.deepEqual([...DRAWING_MODES], ['on', 'off']);
  assert.equal(STORAGE_KEYS.drawings, 'nm.dibujos');
  // Anything not stored on purpose is the system's default.
  assert.equal(parseDrawings('off', 'on'), 'off');
  assert.equal(parseDrawings('on', 'off'), 'on');
  assert.equal(parseDrawings(null, 'off'), 'off');
  assert.equal(parseDrawings('maybe', 'on'), 'on');
  assert.equal(parseDrawings(undefined), DEFAULT_PREFS.drawings);
});

function memoryStorage(initial: Record<string, string> = {}): PrefsStorage & { data: Map<string, string> } {
  const data = new Map(Object.entries(initial));
  return { data, getItem: (k) => data.get(k) ?? null, setItem: (k, v) => void data.set(k, v) };
}

test('store: with nothing stored, the system decides; a choice is stored and wins on any system', () => {
  const root = () => null;
  assert.equal(createPrefs({ storage: () => memoryStorage(), root, userAgent: () => WINDOWS }).get().drawings, 'on');
  assert.equal(createPrefs({ storage: () => memoryStorage(), root, userAgent: () => LINUX }).get().drawings, 'off');
  // Turned on in Linux: stored, notified, and still on next time.
  const storage = memoryStorage();
  const linux = createPrefs({ storage: () => storage, root, userAgent: () => LINUX });
  let told = 0;
  linux.subscribe(() => told++);
  linux.setDrawings('on');
  assert.equal(linux.get().drawings, 'on');
  assert.equal(storage.data.get('nm.dibujos'), 'on');
  assert.equal(told, 1);
  assert.equal(createPrefs({ storage: () => storage, root, userAgent: () => LINUX }).get().drawings, 'on');
  // Turned off in Windows: the same.
  const off = memoryStorage({ 'nm.dibujos': 'off' });
  assert.equal(createPrefs({ storage: () => off, root, userAgent: () => WINDOWS }).get().drawings, 'off');
  // A strange value is not stored and changes nothing.
  linux.setDrawings('loud' as never);
  assert.equal(linux.get().drawings, 'on');
  assert.equal(told, 1);
});

/** Runs `fn` with the given language and returns to the tests' Spanish. */
function inLocale<T>(locale: Locale, fn: () => T): T {
  try {
    prefs.setLocale(locale);
    return fn();
  } finally {
    prefs.setLocale('es');
  }
}

test('Settings: the drawings card, always offered, with its two options and its note, in both languages', () => {
  assert.deepEqual(drawingChoices().map((c) => c.value), [...DRAWING_MODES]);
  const es = DICTIONARIES.es.settings.drawings;
  assert.equal(es.legend, 'Dibujos animados dentro del correo');
  assert.deepEqual(drawingChoices().map((c) => c.title), ['Activados', 'Desactivados']);
  assert.equal(DICTIONARIES.en.settings.drawings.legend, 'Animated drawings inside the mailbox');
  assert.deepEqual(inLocale('en', drawingChoices).map((c) => c.title), ['On', 'Off']);
  for (const locale of ['es', 'en'] as const) {
    assert.ok(DICTIONARIES[locale].settings.drawings.note.trim(), locale);
    inLocale(locale, () => {
      for (const c of drawingChoices()) {
        assert.ok(c.title.trim() && c.text?.trim(), `${locale} ${c.value}`);
        assert.equal(c.art, undefined);
        assert.equal(c.boxes, 0);
      }
    });
  }
  const settings = read('../src/screens/Settings.tsx');
  // Not behind the Windows check of the taskbar number: in Linux it can be turned on.
  assert.match(settings, /\)\}\s*<Group\s+legend=\{s\.drawings\.legend\}\s+name="dibujos"\s+choices=\{drawingChoices\(\)\}\s+value=\{drawings\}\s+onChange=\{prefs\.setDrawings\}\s+note=\{s\.drawings\.note\}/);
});

// --- The "sent" drawing

test('the "sent" drawing: only when the message went out and the drawings are on', () => {
  assert.equal(showSentDrawing('on', 'list'), true);
  assert.equal(showSentDrawing('off', 'list'), false, 'off: nothing appears on sending');
  assert.equal(showSentDrawing('on', 'sent'), false, 'it did not go out (it opens in Enviados)');
  assert.equal(showSentDrawing('off', 'sent'), false);
  assert.equal(showSentDrawing('on', 'turn'), true, 'queued waiting its turn: the drawing shows too');
  assert.equal(showSentDrawing('off', 'turn'), false);
});

test('the "sent" drawing lasts its 5 s of the window in front: its time stops while the window is still', () => {
  // The point arrives at 2.9 s (dibujos.css); the card stays its 5 s as before.
  assert.equal(SENT_DRAWING_MS, 5000);
  assert.equal(sentCountdown(1000).left(1000), SENT_DRAWING_MS, 'by default, the drawing\'s own time');
  const c = sentCountdown(1000, 5000);
  assert.equal(c.left(1000), 5000);
  assert.equal(c.left(3500), 2500);
  c.pause(3500);
  assert.equal(c.left(20000), 2500, 'unfocused or hidden: nothing is spent');
  c.pause(21000);
  assert.equal(c.left(21000), 2500, 'pausing twice spends nothing more');
  c.resume(30000);
  assert.equal(c.left(30000), 2500, 'in front again: it goes on from there');
  c.resume(31000);
  assert.equal(c.left(31000), 1500, 'resuming twice does not restart it');
  assert.equal(c.left(40000), 0, 'never below 0');
  assert.equal(sentCountdown(1000, 5000).left(500), 5000, 'a clock that goes back does not give it more');
  // React's double effect in development: the cleanup pauses and the second mount resumes the same countdown.
  const card = read('../src/screens/SentDrawing.tsx');
  assert.match(card, /const \[countdown\] = useState\(\(\) => sentCountdown\(at\)\);/);
  assert.match(card, /if \(root\.hasAttribute\(STILL_ATTR\)\) \{\s*countdown\.pause\(now\);\s*return;\s*\}\s*countdown\.resume\(now\);\s*timer = setTimeout\(onDone, countdown\.left\(now\)\);/);
  assert.match(card, /attributeFilter: \[STILL_ATTR\]/);
  // The card fades out in its last 180 ms (app.css, shorter than its 200 ms rise), and its rise and fade stop with the window still too. The curve
  // must be a brand token that exists (`--nm-curva-entra` did not: the whole animation was dropped and the card
  // neither rose nor faded; stillness.test.ts checks every motion token used is defined).
  const css = read('../src/styles/app.css');
  assert.ok(css.includes(`nm-enviado-sale 180ms var(--nm-curva-va) ${SENT_DRAWING_MS - 180}ms forwards`));
  assert.ok(css.includes(':root[data-quieto] .nm-enviado { animation-play-state: paused; }'));
  // Decorative and out of the way: hidden from the screen reader, no focus (a click does not move it), no dialog.
  assert.match(card, /<div className="nm-enviado" aria-hidden="true" onMouseDown=\{\(e\) => e\.preventDefault\(\)\} onClick=\{onDone\}>/);
  assert.doesNotMatch(card, /tabIndex|role=|autoFocus|\.focus\(/);
  const main = read('../src/screens/Main.tsx');
  assert.match(main, /if \(showSentDrawing\(prefs\.get\(\)\.drawings, outcome\)\) \{/);
  assert.match(main, /<SentDrawing key=\{composer\.sentDrawing\.key\} at=\{composer\.sentDrawing\.at\} onDone=\{composer\.closeSentDrawing\} \/>/);
});

// --- The components and their CSS

const DIR = new URL('../src/components/dibujos/', import.meta.url);
const components = readdirSync(DIR).filter((f) => f.endsWith('.tsx'));
const code = components.map((f) => readFileSync(new URL(f, DIR), 'utf8')).join('\n');
const css = read('../src/styles/dibujos.css');
const cssNoComments = css.replace(/\/\*[\s\S]*?\*\//g, '');

test('one component per drawing, all reachable by id', () => {
  const escena = readFileSync(new URL('Escena.tsx', DIR), 'utf8');
  for (const id of DRAWINGS) {
    const name = id[0].toUpperCase() + id.slice(1);
    assert.ok(components.includes(`${name}.tsx`), name);
    assert.match(escena, new RegExp(`\\b${id}: ${name},`), id);
    assert.match(readFileSync(new URL(`${name}.tsx`, DIR), 'utf8'), new RegExp(`<Lienzo id="${id}"`), id);
    assert.ok(cssNoComments.includes(`.dn-${id} `), `the css of ${id}`);
  }
});

test('decorative: hidden from the screen reader, out of the tab order, a gradient of their own', () => {
  const piezas = readFileSync(new URL('piezas.tsx', DIR), 'utf8');
  assert.match(piezas, /aria-hidden="true"\s+focusable="false"/);
  assert.match(piezas, /const halo = `dn-halo-\$\{useId\(\)\.replace\(\/\[\^\\w-\]\/g, ''\)\}`;/);
  assert.doesNotMatch(code, /tabIndex|<title|<a /);
});

test('every class the drawings write exists in dibujos.css', () => {
  const written = new Set(code.match(/\bdn-[a-z0-9-]+(?<!-)/g) ?? []);
  // `dn-halo-` is the gradient id, `dn-pal-`, `dn-pt-`... are completed with their number.
  const missing = [...written].filter((c) => c !== 'dn-halo' && !cssNoComments.includes(`.${c}`));
  assert.deepEqual(missing, []);
  for (let i = 0; i < 24; i++) assert.ok(cssNoComments.includes(`.dn-frase .dn-pal-${i}{animation-name:dn-frase-p${i}}`), `spark ${i}`);
});

test('dibujos.css: one keyframe block per spark of the 24 words, and the far points beat', () => {
  assert.equal((css.match(/@keyframes dn-frase-p\d+\{/g) ?? []).length, 24);
  assert.match(css, /\.dn \.dn-late \{ animation-name: dn-late; animation-timing-function: ease-in-out; animation-iteration-count: infinite; \}/);
});

test('dibujos.css: only transform and opacity move, nothing is filtered or blurred', () => {
  const blocks = [...cssNoComments.matchAll(/@keyframes ([\w-]+)\{((?:[^{}]*\{[^{}]*\})*)\}/g)];
  assert.ok(blocks.length > 60, 'the keyframes were read');
  for (const [, name, body] of blocks) {
    for (const [, decls] of body.matchAll(/\{([^{}]*)\}/g)) {
      for (const decl of decls.split(';').filter((d) => d.trim())) {
        const property = decl.split(':')[0].trim();
        assert.ok(['opacity', 'transform', 'animation-timing-function'].includes(property), `${name}: ${property}`);
      }
    }
  }
  assert.doesNotMatch(cssNoComments, /filter|blur|will-change/);
  // Every keyframe name in the drawings' namespace, so none can clash with the app's.
  assert.deepEqual(blocks.map(([, name]) => name).filter((name) => !name.startsWith('dn-')), []);
  // The fluid curves are resolved: no timing variable is left.
  assert.doesNotMatch(cssNoComments, /var\(--[plsoi]\d+\)/);
});

test('dibujos.css: they pause with the window in the background, a still version, and no entrance after a switch', () => {
  assert.match(css, /:root\[data-quieto\] \.dn \* \{ animation-play-state: paused; \}/);
  assert.match(css, /\.dn--fijo, \.dn--fijo \* \{ animation: none !important; \}/);
  // After a switch the entrance really goes: the rule that removes it wins over every other rule that animates
  // `.dn-entra` (more specific, or as specific and later).
  const rules = [...cssNoComments.replace(/@keyframes [\w-]+\{(?:[^{}]*\{[^{}]*\})*\}/g, '').matchAll(/([^{}]+)\{([^{}]*)\}/g)];
  const specificity = (selector: string) => (selector.match(/[.[]|:(?!:)/g) ?? []).length;
  const entra = rules.flatMap(([, list, body], order) =>
    /animation/.test(body) ? list.split(',').map((s) => s.trim()).filter((s) => /\.dn-entra$/.test(s)).map((selector) => ({ selector, order, weight: specificity(selector) })) : [],
  );
  const quiet = entra.find((r) => r.selector === '.dn.dn--sin-entrada .dn-entra');
  assert.ok(quiet, 'the rule with no entrance');
  assert.ok(entra.length > 1, 'the entrance rules were read');
  for (const other of entra.filter((r) => r !== quiet)) {
    assert.ok(quiet.weight > other.weight || (quiet.weight === other.weight && quiet.order > other.order), other.selector);
  }
  assert.match(css, /\.dn\.dn--sin-entrada \.dn-entra \{ animation: none; \}/);
  const piezas = readFileSync(new URL('piezas.tsx', DIR), 'utf8');
  assert.match(piezas, /still && 'dn--fijo', quiet && 'dn--sin-entrada'/);
  // Always night: the drawings' colours are the brand's night ones, the same in both themes.
  assert.doesNotMatch(cssNoComments, /data-theme|prefers-color-scheme/);
  // A narrow front screen hides the drawing in the night panel (display: none, nothing paints).
  assert.match(read('../src/styles/app.css'), /\.nm-portada__lemas, \.nm-portada__noche > svg \{ display: none; \}/);
  assert.match(read('../src/main.tsx'), /import '\.\/styles\/app\.css'\n.*\nimport '\.\/styles\/dibujos\.css'/);
});

test("the calm night is the brand's illustration: the same grass and the same points as the SVG", () => {
  const marca = read('../../../design/brand/ilustracion-bandeja-vacia.svg');
  const [grass] = [...marca.matchAll(/\sd="([^"]+)"/g)].map((m) => m[1]);
  assert.ok(readFileSync(new URL('piezas.tsx', DIR), 'utf8').includes(`d="${grass}"`));
  const vacia = readFileSync(new URL('Vacia.tsx', DIR), 'utf8');
  const lights = [...marca.matchAll(/<circle cx="([\d.]+)" cy="([\d.]+)" r="([\d.]+)" fill="url\(#halo\)"\/><circle cx="[\d.]+" cy="[\d.]+" r="([\d.]+)" fill="#ffcf5c" fill-opacity="([\d.]+)"/g)];
  assert.equal(lights.length, 5);
  for (const [, cx, cy, rh, r, o] of lights) assert.ok(vacia.includes(`[${cx}, ${cy}, ${rh}, ${r}, ${Number(o)},`), `light ${cx},${cy}`);
  // Yours in the same place: lantern centre 144.25, 91.75 at the 1.5 scale (radius 15.75).
  assert.match(vacia, /<Tuya x=\{144\.25\} y=\{91\.75\} \/>/);
});
