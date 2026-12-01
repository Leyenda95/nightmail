// The front screen's inline illustration uses the same strokes as the brand SVG.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { ENTRANCE_LAST, ENTRANCE_MS, ENTRANCE_OFFSET_VAR, entranceOffset } from '../src/nightOpening.ts';

const marca = readFileSync(new URL('../../../design/brand/ilustracion-bandeja-vacia.svg', import.meta.url), 'utf8');
const noche = readFileSync(new URL('../src/components/Noche.tsx', import.meta.url), 'utf8');

const trazos = (s: string) => [...s.matchAll(/\sd="([^"]+)"/g)].map((m) => m[1]);

test('Noche.tsx has the same paths (d=) as the brand SVG', () => {
  assert.equal(trazos(marca).length, 2);
  assert.deepEqual(trazos(noche), trazos(marca));
});

test('Noche.tsx has the same lights as the brand SVG', () => {
  const luces = [...marca.matchAll(/<circle cx="([\d.]+)" cy="([\d.]+)" r="([\d.]+)" fill="url\(#halo\)"\/><circle cx="[\d.]+" cy="[\d.]+" r="([\d.]+)" fill="#ffcf5c" fill-opacity="([\d.]+)"/g)];
  assert.equal(luces.length, 5);
  for (const [, cx, cy, rh, r, o] of luces) {
    assert.ok(noche.includes(`[${cx}, ${cy}, ${rh}, ${r}, ${Number(o)}]`), `missing light ${cx},${cy}`);
  }
  assert.ok(noche.includes('cx="144.25" cy="91.75" r="15.75"'));
});

test('the night makes its entrance once per opening of the front screen, and not right after switching profile', () => {
  // Every step mounts its own night (`Portada`): only the first one under an opening (`Welcome`) enters.
  const opening = readFileSync(new URL('../src/nightOpening.ts', import.meta.url), 'utf8');
  assert.ok(opening.includes('entranceOffset(started.get(opening), mounted)'));
  assert.ok(opening.includes('if (opening !== null && !started.has(opening)) started.set(opening, mounted);'), 'marked once mounted');
  assert.ok(noche.includes("className={on ? 'nm-noche nm-noche--entra' : 'nm-noche'}"));
  // It runs once: the class goes when yours has arrived (a narrow window hides the night and shows it again), and a night
  // hidden from the start has none.
  assert.ok(noche.includes('if (e.animationName === ENTRANCE_LAST) setOn(false);'));
  assert.ok(noche.includes("if (svg && getComputedStyle(svg).display === 'none') setOn(false);"));
  // The names it relies on are the ones in app.css: yours arriving is the last animation, and the offset variable.
  const css = readFileSync(new URL('../src/styles/app.css', import.meta.url), 'utf8');
  assert.ok(css.includes(`.nm-noche--entra .nm-noche__tuya > * { animation: ${ENTRANCE_LAST} `));
  assert.ok(css.includes(`calc(100ms - var(${ENTRANCE_OFFSET_VAR}, 0ms))`));
  const welcome = readFileSync(new URL('../src/screens/Welcome.tsx', import.meta.url), 'utf8');
  assert.ok(welcome.includes('const [opening] = useState(() => (switched ? null : {}));'), 'after a switch, no opening');
  assert.ok(welcome.includes('<NightOpening.Provider value={opening}>'));
});

test('entranceOffset: the first night starts the entrance, one mounted mid-entrance goes on from there, later ones are just there', () => {
  assert.equal(entranceOffset(undefined, 5000), 0, 'the first night of the opening');
  assert.equal(entranceOffset(5000, 5400), 400, 'another step 400 ms later: its lights go on from 400 ms, no jump to full');
  assert.equal(entranceOffset(5000, 5000 + ENTRANCE_MS), null, 'over: the night is simply there');
  assert.equal(entranceOffset(5000, 4990), 0, 'never negative');
  assert.equal(ENTRANCE_MS, 650, 'yours starts at 100 ms and takes 550 ms (app.css): the whole entrance under 700 ms');
});
