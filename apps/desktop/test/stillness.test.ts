// Stillness: unfocused or hidden, `<html data-quieto>` and app.css for the endless animations.
// Only hidden, `<html data-oculta>`: the only thing that stops the three wait indicators.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';
import { setTimeout as tick } from 'node:timers/promises';
import { HIDDEN_ATTR, shouldBeStill, STILL_ATTR, watchStillness, type StillnessDocument, type StillnessWindow } from '../src/stillness.ts';

test('shouldBeStill: hidden or unfocused, still, visible and focused, running', () => {
  assert.equal(shouldBeStill('visible', true), false);
  assert.equal(shouldBeStill('visible', false), true);
  assert.equal(shouldBeStill('hidden', true), true);
  assert.equal(shouldBeStill('hidden', false), true);
});

function fakes() {
  const listeners = new Map<string, () => void>();
  const attrs = new Set<string>();
  const state = { visibility: 'visible' as DocumentVisibilityState, docFocus: false };
  const on = (type: string, fn: () => void) => void listeners.set(type, fn);
  const off = (type: string) => void listeners.delete(type);
  const win: StillnessWindow = { addEventListener: on, removeEventListener: off };
  const doc: StillnessDocument = {
    get visibilityState() {
      return state.visibility;
    },
    hasFocus: () => state.docFocus,
    documentElement: {
      toggleAttribute(name: string, force: boolean) {
        if (force) attrs.add(name);
        else attrs.delete(name);
        return force;
      },
    },
    addEventListener: on,
    removeEventListener: off,
  };
  const fire = (type: string) => listeners.get(type)?.();
  return { win, doc, attrs, state, fire, listeners };
}

test('watchStillness: starts running, stops on losing focus or hiding and resumes on regaining it', async () => {
  const f = fakes();
  const stop = watchStillness(f.win, f.doc);
  assert.equal(f.attrs.has(STILL_ATTR), false, 'with no event it does not stop');

  f.fire('blur');
  await tick(5);
  assert.equal(f.attrs.has(STILL_ATTR), true);
  f.fire('focus');
  assert.equal(f.attrs.has(STILL_ATTR), false);

  f.state.visibility = 'hidden';
  f.fire('visibilitychange');
  assert.equal(f.attrs.has(STILL_ATTR), true);
  f.state.visibility = 'visible';
  f.fire('visibilitychange');
  assert.equal(f.attrs.has(STILL_ATTR), false);

  stop();
  assert.equal(f.listeners.size, 0);
  assert.equal(f.attrs.has(STILL_ATTR), false);
});

test('watchStillness: data-oculta only with the window hidden, never on losing focus', async () => {
  const f = fakes();
  const stop = watchStillness(f.win, f.doc);
  assert.equal(f.attrs.has(HIDDEN_ATTR), false);
  f.fire('blur');
  await tick(5);
  assert.equal(f.attrs.has(STILL_ATTR), true, 'unfocused: still');
  assert.equal(f.attrs.has(HIDDEN_ATTR), false, 'unfocused but visible: not hidden');
  f.state.visibility = 'hidden';
  f.fire('visibilitychange');
  assert.equal(f.attrs.has(HIDDEN_ATTR), true);
  f.state.visibility = 'visible';
  f.fire('visibilitychange');
  assert.equal(f.attrs.has(HIDDEN_ATTR), false);
  assert.equal(f.attrs.has(STILL_ATTR), true, 'still unfocused');
  f.state.visibility = 'hidden';
  f.fire('visibilitychange');
  stop();
  assert.equal(f.attrs.has(HIDDEN_ATTR), false, 'removed when watching stops');
});

test('watchStillness: focus entering the reader iframe does not stop it', async () => {
  const f = fakes();
  f.state.docFocus = true; // the document still has focus: its iframe holds it
  const stop = watchStillness(f.win, f.doc);
  f.fire('blur');
  await tick(5);
  assert.equal(f.attrs.has(STILL_ATTR), false);
  stop();
});

test('watchStillness: with focus in the iframe, it stops when the window loses it (no blur of its own)', async () => {
  const f = fakes();
  f.state.docFocus = true;
  const stop = watchStillness(f.win, f.doc, 5);
  f.fire('blur');
  await tick(10);
  assert.equal(f.attrs.has(STILL_ATTR), false);
  f.state.docFocus = false; // another window in front: the blur reaches the iframe, not this document
  await tick(30);
  assert.equal(f.attrs.has(STILL_ATTR), true);
  f.fire('focus');
  assert.equal(f.attrs.has(STILL_ATTR), false);
  stop();
});

test('app.css: endless pulsing is smooth (no steps) and stops with data-quieto', () => {
  const css = readFileSync(new URL('../src/styles/app.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  // Every animation fluid: no stepped timing anywhere, neither in app.css nor in the drawings.
  const dibujos = readFileSync(new URL('../src/styles/dibujos.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  for (const sheet of [css, dibujos]) assert.doesNotMatch(sheet, /steps\(|step-start|step-end|--nm-latido-paso|--nm-trabaja-paso/);
  // The beats are on: no `data-movimiento` gate any more.
  assert.doesNotMatch(css, /data-movimiento/);
  for (const cls of ['nm-luz--late', 'nm-noche__luz', 'nm-noche__tuya']) {
    const rule = new RegExp(`^\\.${cls} \\{ animation: [^;]* ease-in-out infinite; \\}`, 'm');
    assert.match(css, rule, `${cls} beats with a continuous curve`);
  }
  // What repeats endlessly: the three decorative beats (paused by data-quieto) and the three wait indicators.
  const loops = [...css.matchAll(/^([^{}\n]+)\{[^}]*\binfinite\b/gm)].map((m) => m[1].trim());
  assert.deepEqual(loops.sort(), ['.nm-espera__gira', '.nm-fila__gira', '.nm-luz--late', '.nm-luz--trabaja', '.nm-noche__luz', '.nm-noche__tuya']);
  const still = /:root\[data-quieto\] \.nm-luz:not\(\.nm-luz--trabaja\),\s*:root\[data-quieto\] \.nm-noche__luz,\s*:root\[data-quieto\] \.nm-noche__tuya \{ animation-play-state: paused; \}/;
  assert.match(css, still);
  // The working light (pending dot): continuous curve, not steps; always moves (keep-motion).
  assert.match(css, /^\.nm-luz--trabaja \{ animation: nm-latido-fluido 1\.4s ease-in-out infinite; will-change: opacity; \}/m);
  // The wait icon's smooth spin: continuous (no steps).
  assert.match(css, /^\.nm-espera__gira \{ animation: nm-gira 1s linear infinite; \}/m);
  // The three wait indicators only stop with the window hidden (data-oculta).
  const hidden = /:root\[data-oculta\] \.nm-luz--trabaja,\s*:root\[data-oculta\] \.nm-fila__gira,\s*:root\[data-oculta\] \.nm-espera__gira \{ animation-play-state: paused; \}/;
  assert.match(css, hidden);
});

test('app.css: data-quieto (unfocused) does not pause the wait indicators and data-oculta pauses nothing else', () => {
  const css = readFileSync(new URL('../src/styles/app.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  const selectors = [...css.matchAll(/([^{}]+)\{[^{}]*\}/g)].flatMap((m) => m[1].split(',').map((s) => s.trim()));
  const withAttr = (attr: string) => selectors.filter((s) => s.startsWith(`:root[${attr}]`));
  const quieto = withAttr('data-quieto');
  assert.ok(quieto.length > 0);
  for (const cls of ['nm-espera__gira', 'nm-fila__gira']) {
    assert.ok(!quieto.some((s) => s.includes(`.${cls}`)), `${cls} is not paused by data-quieto`);
  }
  // A bare `.nm-luz` would also catch the working light: each light rule with data-quieto must exclude it.
  for (const s of quieto.filter((x) => /\.nm-luz(?![-\w])/.test(x))) {
    assert.ok(s.includes(':not(.nm-luz--trabaja)'), `${s} excludes the working light`);
  }
  assert.ok(!quieto.some((s) => s.replace(':not(.nm-luz--trabaja)', '').includes('.nm-luz--trabaja')));
  assert.deepEqual(withAttr('data-oculta').sort(), [
    ':root[data-oculta] .nm-espera__gira',
    ':root[data-oculta] .nm-fila__gira',
    ':root[data-oculta] .nm-luz--trabaja',
  ]);
});

test('reduced motion is not honoured anywhere: no @media in app.css and the base kill-switch is dropped', () => {
  // Windows without "Efectos de animación" turns into `prefers-reduced-motion` in WebView2; the motion stays.
  const css = readFileSync(new URL('../src/styles/app.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  assert.doesNotMatch(css, /prefers-reduced-motion/);
  // The base stylesheet's `_media.scss` block (every animation and transition at ~0 except `.keep-motion`) is removed
  // from base.scss's output at build time, next to its @font-face rules.
  const vite = readFileSync(new URL('../vite.config.ts', import.meta.url), 'utf8');
  assert.match(vite, /root\.walkAtRules\('media', \(rule\) => \{\s*if \(rule\.params\.includes\('prefers-reduced-motion'\)\) rule\.remove\(\)/);
  assert.match(vite, /postcss: \{ plugins: \[trimBase\] \}/);
});

test('the wait indicators carry keep-motion (harmless now, kept consistent) and no decorative one', () => {
  const read = (f: string) => readFileSync(new URL(`../src/${f}`, import.meta.url), 'utf8');
  const icon = read('components/Icon.tsx');
  assert.ok(icon.includes("name === 'espera' ? 'nm-espera__gira keep-motion '"), 'wait icon');
  assert.ok(read('components/Sidebar.tsx').includes("spinning && 'nm-fila__gira keep-motion'"), 'Actualizar spinner');
  const luz = read('components/Luz.tsx');
  assert.ok(luz.includes("mode === 'trabaja' ? ' keep-motion' : ''"), 'working light');
  assert.ok(luz.includes('luzClass(mode, rhythm) + keep'), 'the class is added to the light');
  // The front screen's slogans also fade with reduced motion (only the slogan).
  const welcome = read('screens/Welcome.tsx');
  assert.ok(welcome.includes("className={i === index ? 'nm-lema keep-motion nm-lema--visible' : 'nm-lema keep-motion'}"), 'lema');
  assert.equal((welcome.match(/keep-motion/g) ?? []).length, 2, 'in Welcome only the slogan (visible and not visible)');
  // Only those files carry it: no light or decorative ornament.
  const all = ['components', 'screens'].flatMap((d) => readdirSync(new URL(`../src/${d}`, import.meta.url)).map((f) => `${d}/${f}`)).concat(['App.tsx', 'pieces.ts']);
  const withKeep = all.filter((f) => /\.tsx?$/.test(f) && read(f).includes('keep-motion')).sort();
  // The refresh buttons of the lists turn like the sidebar's while they work (spin.test.ts).
  assert.deepEqual(withKeep, ['components/Icon.tsx', 'components/Luz.tsx', 'components/Sidebar.tsx', 'screens/Inbox.tsx', 'screens/Sent.tsx', 'screens/Welcome.tsx']);
  assert.ok(read('screens/Sent.tsx').includes("spin.spinning && 'nm-fila__gira keep-motion'"), 'Enviados spinner, like the others');
  assert.equal((icon.match(/keep-motion/g) ?? []).length, 1);
});

test('app.css: the slogan fades with a transition', () => {
  const css = readFileSync(new URL('../src/styles/app.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  assert.match(css, /^\.nm-lema \{[^}]*transition: opacity \d+ms/m);
  assert.match(css, /^\.nm-lema--visible \{[^}]*transition: opacity \d+ms/m);
});

/** app.css without comments, and the body of each `@keyframes` by name. */
function keyframes() {
  const css = readFileSync(new URL('../src/styles/app.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  const frames = new Map<string, string>();
  for (const m of css.matchAll(/@keyframes ([\w-]+) \{(.*)\}$/gm)) frames.set(m[1], m[2]);
  return { css, frames };
}

test('app.css motion: entries move only transform and opacity, once (no loop), with the brand tokens', () => {
  const { css, frames } = keyframes();
  const entries = ['nm-vista-entra', 'nm-dialogo-entra', 'nm-fundido-entra', 'nm-menu-entra', 'nm-aviso-baja', 'nm-num-salta', 'nm-num-onda', 'nm-noche-asoma', 'nm-noche-llega'];
  for (const name of entries) {
    const body = frames.get(name);
    assert.ok(body, `@keyframes ${name}`);
    const props = [...body.matchAll(/([\w-]+):/g)].map((m) => m[1]);
    assert.ok(props.length > 0 && props.every((p) => p === 'opacity' || p === 'transform'), `${name} moves only transform and opacity: ${props}`);
    // Every use of it ends: no `infinite` and no iteration count.
    for (const use of css.matchAll(new RegExp(`animation: ${name} ([^;]*);`, 'g'))) {
      assert.doesNotMatch(use[1], /infinite|\b[2-9]\b/, `${name} ends`);
    }
  }
  // ★1 the containers that switch with `hidden` (only those, not nested ones).
  // Visible and quick: from nothing and from 97 %, over 220 ms with a curve that spreads it (the fast one was over in
  // ~4 frames; 380 ms from 95 % felt slow).
  assert.match(css, /\.nm-main > \.nm-paneles,\s*\.nm-main > \.nm-pagina,\s*\.nm-main > \.nm-redactar \{ animation: nm-vista-entra var\(--nm-mov-vista\) var\(--nm-curva-vista\); \}/);
  assert.equal(frames.get('nm-vista-entra'), ' from { opacity: 0; transform: scale(0.97); } to { opacity: 1; transform: none; } ');
  // The inbox swapping its empty state for the list in view is not a change of view (`quietSwap`, nav.test.ts).
  assert.match(css, /^\.nm-main > \.nm-vista--quieta \{ animation: none; \}/m);
  assert.ok(css.indexOf('.nm-main > .nm-vista--quieta') > css.indexOf('.nm-main > .nm-redactar {'), 'after the entrance, same weight');
  // ★2 dialog, its background and the menus.
  assert.match(css, /^\.nm-dialogo\[open\] \{ animation: nm-dialogo-entra var\(--nm-mov-medio\) var\(--nm-curva-sale\); \}/m);
  assert.match(css, /^\.nm-dialogo\[open\]::backdrop \{ animation: nm-fundido-entra var\(--nm-mov-medio\) var\(--nm-curva-suave\); \}/m);
  assert.equal(frames.get('nm-dialogo-entra'), ' from { opacity: 0; transform: scale(0.92); } to { opacity: 1; transform: none; } ');
  assert.match(css, /\.nm-menu-panel,\s*\.nm-estado-panel \{ animation: nm-menu-entra var\(--nm-mov-rapido\) var\(--nm-curva-sale\); \}/);
  // ★3 the press: buttons only (no list row), not when disabled; back with the spring.
  const press = /^:is\(([^)]*)\):active:not\(:disabled, \[aria-disabled="true"\]\) \{\s*--nm-pulsa: var\(--nm-mov-pulsar\) var\(--nm-curva-suave\);\s*transform: scale\(var\(--nm-hunde, 0\.95\)\);\s*\}/m.exec(css);
  assert.ok(press, 'press rule');
  for (const row of ['.nm-msg', '.nm-dir', '.nm-nav__item', '.nm-cuentas__fila', '.nm-eleccion']) assert.ok(!press[1].split(', ').includes(row), `${row} does not sink`);
  // How much it sinks by size: the edge of a button never moves more than ~2 px (a click released there is not lost).
  const sink = new Map([...css.matchAll(/^([^{}\n]+)\{ --nm-hunde: ([\d.]+); \}/gm)].map((m) => [m[1].trim(), Number(m[2])]));
  assert.deepEqual([...sink], [['.button', 0.98], ['.button.button-small, .button.button-for-icon', 0.95], ['.button.button-large, .button.w-full', 0.99]]);
  for (const [scale, widestPx] of [[0.95, 70], [0.98, 200], [0.99, 400]]) assert.ok(((1 - scale) * widestPx) / 2 <= 2.1, `${scale} on ${widestPx} px`);
  assert.match(css, /--nm-pulsa: 220ms var\(--nm-curva-muelle\);/);
  assert.match(css, /transform var\(--nm-pulsa\);/);
  // Hover: filled buttons lift with a shadow (not by growing), never over the keyboard ring.
  assert.match(css, /^:is\(\.button-solid-norm, \.button-solid-weak, \.button-solid-danger\):hover:not\(:disabled, \[aria-disabled="true"\], :focus-visible\) \{\s*box-shadow: var\(--shadow-norm\);\s*\}/m);
  // ★4 the badge jumps after 110 ms (the chime's high note) and the ring goes out once.
  // The badge's own animation lasts as long as the ring, so its end (`badgeJumps`) is the end of the whole effect.
  assert.match(css, /^\.nm-fila__num--llega \{ position: relative; animation: nm-num-salta 600ms var\(--nm-curva-muelle\) 110ms; \}/m);
  assert.match(css, /animation: nm-num-onda 600ms var\(--nm-curva-sale\) 110ms;/);
});

test('app.css motion: every motion token of the brand is used (no dead tokens)', () => {
  const { css } = keyframes();
  const tokens = readFileSync(new URL('../../../design/brand/tokens.css', import.meta.url), 'utf8');
  const motion = [...tokens.matchAll(/(--nm-(?:mov|curva|escalon)[\w-]*):/g)].map((m) => m[1]);
  assert.deepEqual(motion, ['--nm-mov-pulsar', '--nm-mov-rapido', '--nm-mov-medio', '--nm-mov-vista', '--nm-mov-escena', '--nm-curva-sale', '--nm-curva-vista', '--nm-curva-va', '--nm-curva-suave', '--nm-curva-muelle']);
  for (const token of motion) assert.ok(css.includes(`var(${token})`), `${token} is used`);
  // And the other way round: every motion token used exists. An undefined one makes the whole `animation` declaration
  // invalid, and the animation silently does not run (it happened to the sent card's fade-out, `--nm-curva-entra`).
  const used = new Set([...css.matchAll(/var\((--nm-(?:mov|curva)[\w-]*)\)/g)].map((m) => m[1]));
  for (const token of used) assert.ok(motion.includes(token), `${token} is defined in tokens.css`);
});

test('app.css motion: the night enters one light at a time, yours last, and hands over to the beats without a jump', () => {
  const { css } = keyframes();
  // The entrance moves the shapes inside each group; the beat is on the group itself: they never fight over a property.
  // Every delay is shortened by `--nm-noche-hace`: a night mounted by another step mid-entrance goes on from there.
  const hace = 'var\\(--nm-noche-hace, 0ms\\)';
  assert.match(css, new RegExp(`^\\.nm-noche--entra \\.nm-noche__luz > \\* \\{ animation: nm-noche-asoma 400ms var\\(--nm-curva-sale\\) calc\\(0ms - ${hace}\\) backwards; \\}`, 'm'));
  const delays = [...css.matchAll(/^\.nm-noche--entra \.nm-noche__luz--(\d) > \* \{ animation-delay: calc\((\d+)ms - var\(--nm-noche-hace, 0ms\)\); \}/gm)].map((m) => [Number(m[1]), Number(m[2])]);
  assert.deepEqual(delays, [[2, 60], [3, 120], [4, 180], [5, 240]]);
  assert.match(css, new RegExp(`^\\.nm-noche--entra \\.nm-noche__tuya > \\* \\{ animation: nm-noche-llega var\\(--nm-mov-escena\\) var\\(--nm-curva-sale\\) calc\\(100ms - ${hace}\\) backwards; \\}`, 'm'));
  assert.doesNotMatch(css, /\.nm-noche--entra \.nm-noche__(luz|tuya)(--\d)? \{/, 'no entrance rule on the beating groups');
  // The entrance is not paused in the background (only the groups' beats are).
  assert.doesNotMatch(css, /data-quieto\][^{]*nm-noche--entra/);
});
