// Yours is one lantern on the front screen: it flies from one picture to the next instead of vanishing and popping up
// somewhere else (lanternGlide.ts), and the drawings' entrances are short.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';
import { STARTUP_DRAWING_MS } from '../src/dibujos.ts';
import { FADE_MS, FLIGHT_STEPS, flightFrames, GLIDE_EASING, GLIDE_MS, HANDOVER_MS, LIGHT_OUT_EASING, LIGHT_OUT_MS, lightChanges, lightTiming, takesOver, toLocal, type Matrix } from '../src/lanternGlide.ts';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');

/** Applies `translate(a, b) scale(s) translate(c, d)` (the shape of every frame) to a point. */
function apply(frame: string, x: number, y: number) {
  const n = [...frame.matchAll(/-?[\d.]+/g)].map((m) => Number(m[0]));
  const [a, b, s, c, d] = n;
  return { x: a + s * (x + c), y: b + s * (y + d), s };
}

test('toLocal undoes the screen matrix (scale, rotation and offset)', () => {
  const m: Matrix = { a: 2, b: 0.5, c: -0.25, d: 1.5, e: 40, f: 12 };
  const local = { x: 37, y: -9 };
  const screen = { x: m.a * local.x + m.c * local.y + m.e, y: m.b * local.x + m.d * local.y + m.f };
  const back = toLocal(m, screen.x, screen.y);
  assert.ok(Math.abs(back.x - local.x) < 1e-9 && Math.abs(back.y - local.y) < 1e-9);
});

test('the flight starts where the old lantern was, at its size, rises in an arc and ends with nothing moved', () => {
  const from = { x: 300, y: 60, r: 20 };
  const to = { x: 120, y: 160, r: 16 };
  const frames = flightFrames(from, to);
  assert.equal(frames.length, FLIGHT_STEPS + 1);
  const first = apply(frames[0], to.x, to.y);
  assert.deepEqual([first.x, first.y, first.s], [300, 60, 1.25], 'the lantern at rest is drawn where the old one was, 20/16 as big');
  const last = apply(frames.at(-1) ?? '', 55, 77);
  assert.deepEqual([last.x, last.y, last.s], [55, 77, 1], 'the last frame moves nothing');
  // The middle is above the straight line (smaller y on screen): it flies.
  const mid = apply(frames[FLIGHT_STEPS / 2], to.x, to.y);
  assert.ok(mid.y < (from.y + to.y) / 2 - 10, `arc: ${mid.y}`);
  // The arc never rises more than 18 units (half its control point), however far it goes.
  const far = apply(flightFrames({ x: 0, y: 100, r: 10 }, { x: 2000, y: 100, r: 10 })[FLIGHT_STEPS / 2], 2000, 100);
  assert.ok(far.y >= 100 - 18 - 1e-9, `${far.y}`);
});

test('a picture takes the lantern over only from another one, just gone, and visible', () => {
  const owner = {};
  const prev = { at: 1000, owner: {}, r: 12 };
  assert.equal(takesOver(prev, 1100, owner), true);
  assert.equal(takesOver(null, 1100, owner), false, 'nothing before');
  assert.equal(takesOver({ ...prev, owner }, 1100, owner), false, "React's double effect: not to itself");
  assert.equal(takesOver(prev, 1000 + HANDOVER_MS + 1, owner), false, 'it came later: nothing to continue');
  assert.equal(takesOver({ ...prev, r: 0 }, 1100, owner), false, 'the old one was hidden (narrow window)');
});

test('switching profile from the list still flies the lantern (it used to jump: the first picture after a switch took nothing over)', () => {
  // The old picture leaves in the same commit the new one mounts (the whole UI is mounted anew with a new key), so the
  // handover is never late: the only thing that stopped it was the switch itself.
  const glide = read('../src/lanternGlide.ts');
  assert.doesNotMatch(glide, /quiet/);
  assert.match(read('../src/components/dibujos/piezas.tsx'), /useLanternGlide\(svg, glide && !still, GLIDE\);/);
  assert.match(read('../src/App.tsx'), /<ProfileApp key=\{opened\.times\}/);
});

test('a lantern in another state changes during the flight: only the parts that differ, from how it left', () => {
  assert.deepEqual(lightChanges([1, 1], [0, 0]), [0, 1], 'lit to unlit (the restore step)');
  assert.deepEqual(lightChanges([1, 1], [1, 0.6]), [1], 'only the halo dims (hidden in the grass)');
  assert.deepEqual(lightChanges([0.995, 1], [1, 1]), [], 'already as it lands');
  assert.deepEqual(lightChanges([], [0, 1]), [0], 'a lantern with no light parts counts as lit');
  const glide = read('../src/lanternGlide.ts');
  // Only the first keyframe (offset 0): it ends on whatever the new picture's own animation gives (no jump at the end).
  assert.match(glide, /\.animate\(\[\{ opacity: String\(prev\.light\[i\] \?\? 1\), offset: 0 \}\], timing\)/);
  assert.match(glide, /const timing = lightTiming\(prev\.light\[i\] \?\? 1, now\[i\]\);/);
  assert.match(read('../src/components/dibujos/piezas.tsx'), /light: \['\.dn-farol-w', '\.dn-halo-w'\]/);
  assert.match(read('../src/components/Noche.tsx'), /light: \['\.nm-noche__tuya > circle:last-of-type', '\.nm-noche__tuya > circle:first-of-type'\]/);
});

test('a light going out (the restore step) dims slowly and visibly, any other change keeps the time of the flight', () => {
  const out = { duration: LIGHT_OUT_MS, easing: LIGHT_OUT_EASING };
  const flight = { duration: GLIDE_MS, easing: GLIDE_EASING };
  assert.deepEqual(lightTiming(1, 0), out, 'lit to unlit');
  assert.deepEqual(lightTiming(0.6, 0.01), out, 'half lit to unlit');
  assert.deepEqual(lightTiming(0, 1), flight, 'lighting up (the startup drawing, leaving the restore step)');
  assert.deepEqual(lightTiming(1, 0.6), flight, 'only the halo dims (hidden in the grass)');
  // 550 ms read as switched off at once. Roughly 1.2 to 1.5 s, and over before the restore loop's
  // first spark arrives (2.5 s, its light is at 0 until then).
  assert.ok(LIGHT_OUT_MS >= 1200 && LIGHT_OUT_MS <= 1500, String(LIGHT_OUT_MS));
  assert.match(read('../src/styles/dibujos.css'), /@keyframes dn-restaurar-farol\{0%\{opacity:0\}25%\{opacity:0;/);
  assert.notEqual(LIGHT_OUT_EASING, GLIDE_EASING);
});

test('the times of the flight: a short glide, and the old picture leaves faster than it', () => {
  assert.ok(GLIDE_MS >= 300 && GLIDE_MS <= 400, `${GLIDE_MS}`);
  assert.ok(FADE_MS < GLIDE_MS && FADE_MS <= 200, `${FADE_MS}`);
  const glide = read('../src/lanternGlide.ts');
  // Only transform and opacity move.
  assert.match(glide, /frames\.map\(\(transform\) => \(\{ transform \}\)\)/);
  assert.match(glide, /copy\.animate\(\[\{ opacity: 1 \}, \{ opacity: 0 \}\]/);
  assert.doesNotMatch(glide, /filter|blur/);
});

test('who takes part: the front screen pictures and startup, not the mailbox', () => {
  const welcome = read('../src/screens/Welcome.tsx');
  assert.match(welcome, /<Escena id=\{id\} quiet=\{quiet\} glide \/>/);
  assert.match(welcome, /<Noche \/>/);
  assert.match(read('../src/App.tsx'), /<Arranque glide \/>/);
  assert.match(read('../src/screens/Inbox.tsx'), /<Escena id=\{emptyDrawing\(state\.kind\)\} still=\{drawings === 'off'\} \/>/);
  assert.doesNotMatch(read('../src/screens/SentDrawing.tsx'), /glide/);
  const noche = read('../src/components/Noche.tsx');
  assert.match(noche, /useLanternGlide\(svg, true, GLIDE\);/);
  assert.match(noche, /<g className="nm-noche__viaje">\s*<g className="nm-noche__tuya">/);
  // The flying groups are measured from the origin, in the user units of their parent.
  assert.match(read('../src/styles/app.css'), /^\.nm-noche__viaje \{ transform-box: view-box; transform-origin: 0 0; \}/m);
  assert.match(read('../src/styles/dibujos.css'), /^\.dn \.dn-viaje \{ transform-box: view-box; transform-origin: 0 0; \}/m);
  // Arriving flying, yours has no entrance of its own (nor the grass parting on the unlock step).
  assert.match(read('../src/styles/app.css'), /^\.nm-noche--viaja \.nm-noche__tuya > \* \{ animation: none; \}/m);
  // On the unlock step, shown with no entrance its loop starts 0.65 s in (up, the grass parted). Arriving flying it
  // starts 7 s in: it lands hidden in the closed grass (closed from 57.5 %, up again at 100.5 %), before the dots are
  // typed again (from 75 %). That rule comes later, so it wins when a profile switch gives both classes.
  const dib = read('../src/styles/dibujos.css');
  const parts = String.raw`:is\(\.dn-cort-i,\.dn-cort-d,\.dn-asoma,\.dn-halo-w,\.dn-pt,\.dn-campo-ok\)`;
  const still = dib.search(new RegExp(String.raw`^\.dn\.dn-clave\.dn--sin-entrada ${parts}\{animation-delay:-\.65s\}`, 'm'));
  const flying = dib.search(new RegExp(String.raw`^\.dn\.dn-clave\.dn--viaja ${parts}\{animation-delay:-7s\}`, 'm'));
  assert.ok(still > 0 && flying > still, `${still} ${flying}`);
  const hidden = 70 + (GLIDE_MS / 10000) * 100;
  assert.ok(hidden > 57.5 && hidden < 75, `${hidden}`);
});

test('yours is never inside a fading group (it would be faded while it flies)', () => {
  const dir = new URL('../src/components/dibujos/', import.meta.url);
  for (const file of readdirSync(dir).filter((f) => f.endsWith('.tsx') && f !== 'piezas.tsx' && f !== 'Escena.tsx')) {
    const code = readFileSync(new URL(file, dir), 'utf8');
    for (const m of code.matchAll(/<Tuya /g)) {
      const before = code.slice(0, m.index);
      const open = (before.match(/<Entra[ >]/g) ?? []).length;
      const close = (before.match(/<\/Entra>/g) ?? []).length;
      assert.equal(open, close, `${file}: <Tuya> inside <Entra>`);
    }
  }
});

test('the drawings enter fast: nothing waits long, and every entrance is over in about 0.7 s', () => {
  const css = read('../src/styles/dibujos.css').replace(/\/\*[\s\S]*?\*\//g, '');
  assert.match(css, /\.dn \.dn-entra\{animation:dn-aparece \.3s cubic-bezier\(\.2,\.8,\.2,1\) both\}/);
  // Startup: every one-off animation (not infinite) ends by 0.7 s (the unlock step is checked below).
  for (const scene of ['arranque']) {
    for (const [, duration, delay] of css.matchAll(new RegExp(`\\.dn-${scene} [^{]+\\{animation:[\\w-]+ ([\\d.]+)s [^;}]*?([\\d.]+)s (?:both|backwards|forwards)\\}`, 'g'))) {
      assert.ok(Number(duration) + Number(delay) <= 0.7 + 1e-9, `${scene}: ${duration}s after ${delay}s`);
      assert.ok(Number(delay) <= 0.4, `${scene}: waits ${delay}s`);
    }
  }
  // The unlock step keeps its 10 s story (the sixth dot, the rise, the grass closing again), but the loop starts with
  // the sixth dot: the rise starts at 0.05 s and is up at 0.65 s (it used to wait 4.25 s and take 1.5 s).
  assert.match(css, /\.dn-clave \.dn-asoma\{animation:dn-clave-asoma 10s infinite\}/);
  assert.match(css, /@keyframes dn-clave-asoma\{0%\{transform:translateY\(40px\)\}\.5%\{[^}]*\}6\.5%\{transform:translateY\(0\)\}/);
  assert.match(css, /@keyframes dn-clave-pt5\{0%\{opacity:0;[^}]*\}2\.5%\{opacity:1;/);
  // The restore step: arriving flying, its loop starts as always, unlit (its light goes out during the flight).
  assert.doesNotMatch(css, /dn-restaurar\.dn--viaja|d-hace/);
  assert.match(css, /@keyframes dn-restaurar-farol\{0%\{opacity:0\}25%\{opacity:0;/);
  const arranque = read('../src/components/dibujos/Arranque.tsx');
  for (const [, delay] of arranque.matchAll(/<Entra delay=\{([\d.]+)\}>/g)) assert.ok(Number(delay) + 0.3 <= 0.7 + 1e-9, delay);
  // Before the page paints, the window is the opening card's night, not white. Once the page paints, its own background
  // covers it in both themes. On Windows the window has no colour of its own (tauri.windows.conf.json): it is glass.
  const conf = JSON.parse(read('../src-tauri/tauri.conf.json'));
  const night = /--nm-noche-950: (#[0-9a-f]{6});/.exec(read('../../../design/brand/tokens.css'))?.[1];
  assert.equal(conf.app.windows[0].backgroundColor, night);
  assert.match(read('../src/styles/app.css'), /^\.nm-arranque \{[^}]*background: var\(--nm-noche-950\);/m);
  // Startup: the first screen waits until the startup drawing's entrance is over, even when everything is read at once.
  assert.ok(STARTUP_DRAWING_MS >= 700 && STARTUP_DRAWING_MS <= 800, `${STARTUP_DRAWING_MS}`);
  const app = read('../src/App.tsx');
  assert.match(app, /timer = window\.setTimeout\(done, STARTUP_DRAWING_MS\);/);
  assert.match(app, /return \(\) => window\.clearTimeout\(timer\);/);
  const vacia = read('../src/components/dibujos/Vacia.tsx');
  assert.match(vacia, /<Entra key=\{i\} delay=\{0\.06 \* i\}>/);
});

test('every animation used in app.css and dibujos.css has its @keyframes', () => {
  const css = ['../src/styles/app.css', '../src/styles/dibujos.css'].map((f) => read(f).replace(/\/\*[\s\S]*?\*\//g, '')).join('\n');
  const defined = new Set([...css.matchAll(/@keyframes ([\w-]+)/g)].map((m) => m[1]));
  const keywords = /^(none|inherit|initial|unset|infinite|linear|ease(-in|-out|-in-out)?|both|forwards|backwards|alternate|reverse|normal|paused|running|steps\(|cubic-bezier\(|var\(|calc\(|[\d.-])/;
  const used = new Set<string>();
  for (const [, prop, value] of css.matchAll(/(animation-name|animation):\s*([^;}]+)/g)) {
    for (const part of value.replace('!important', '').split(/,(?![^(]*\))/)) {
      const tokens = part.trim().split(/\s+(?![^(]*\))/);
      const name = prop === 'animation-name' ? tokens[0] : tokens.find((tok) => !keywords.test(tok));
      if (name && !keywords.test(name)) used.add(name);
    }
  }
  assert.ok(used.has('dn-clave-ok') && used.has('nm-vista-entra'), 'the uses were read');
  assert.deepEqual([...used].filter((name) => !defined.has(name)), []);
});
