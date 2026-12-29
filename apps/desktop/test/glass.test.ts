// The sidebar's text reads over what is behind it: over every colour of the landscapes ("Con fondo"), over the darkest
// and the lightest thing that can be behind the window's glass ("Sin fondo"), and over the plain colour.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');
const uncommented = (css: string) => css.replace(/\/\*[\s\S]*?\*\//g, '');

type Color = readonly [r: number, g: number, b: number, a: number];
type Theme = 'light' | 'dark';

function parse(value: string): Color {
  const hex = /^#([0-9a-f]{6})$/i.exec(value)?.[1];
  if (hex) return [0, 2, 4].map((i) => parseInt(hex.slice(i, i + 2), 16)).concat(1) as unknown as Color;
  const rgb = /^rgb\((\d+) (\d+) (\d+) \/ ([\d.]+)\)$/.exec(value);
  assert.ok(rgb, `a colour: ${value}`);
  return [Number(rgb[1]), Number(rgb[2]), Number(rgb[3]), Number(rgb[4])];
}

/** `top` painted over an opaque `bottom`. */
const over = (top: Color, bottom: Color, opacity = 1): Color => {
  const a = top[3] * opacity;
  return [0, 1, 2].map((i) => top[i]! * a + bottom[i]! * (1 - a)).concat(1) as unknown as Color;
};

function luminance(c: Color): number {
  const [r, g, b] = [c[0], c[1], c[2]].map((v) => (v / 255 <= 0.04045 ? v / 255 / 12.92 : ((v / 255 + 0.055) / 1.055) ** 2.4)) as [number, number, number];
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(text: Color, background: Color): number {
  const [a, b] = [luminance(over(text, background)), luminance(background)];
  return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
}

const TOKENS = uncommented(read('../../../design/brand/tokens.css'));
/** A token of a theme: from its own block, or from the common one. */
function token(theme: Theme, name: string): Color {
  const blocks = [...TOKENS.matchAll(/([^{}]+)\{([^{}]*)\}/g)];
  const own = blocks.filter(([, selector]) => selector?.includes(`[data-theme="${theme}"]`) || (theme === 'light' && /:root\s*$/.test(selector ?? '')));
  for (const [, , body] of own) {
    const value = body?.match(new RegExp(`(?:^|[;\\s])--${name}:\\s*([^;]+);`))?.[1];
    if (value) return parse(value.trim());
  }
  assert.fail(`--${name} is missing in the ${theme} theme`);
}

const LANDSCAPES = { light: 'alba', dark: 'sierra' } as const;
/** Every colour a drawing is made of. The see-through lights, over what is painted before them: the hills or, if there
 *  are none yet, the sky. Blurring only mixes all these. */
function colours(theme: Theme): Color[] {
  const svg = read(`../../../design/landscapes/${LANDSCAPES[theme]}.svg`);
  const all = (text: string, tag: RegExp) => [...text.matchAll(tag)].map((m) => parse(m[1]!));
  const sky = all(svg, /stop-color="(#[0-9a-f]{6})"/g);
  const hills = all(svg, /<path fill="(#[0-9a-f]{6})"/g);
  const lights = [...svg.matchAll(/<circle [^>]*fill="(#[0-9a-f]{6})" fill-opacity="([\d.]+)"/g)].flatMap((m) => {
    const before = all(svg.slice(0, m.index), /<path fill="(#[0-9a-f]{6})"/g);
    return (before.length > 0 ? before : sky).map((ground) => over(parse(m[1]!), ground, Number(m[2])));
  });
  assert.ok(sky.length >= 4 && hills.length >= 2 && lights.length >= 1, 'the drawing was not read');
  return [...sky, ...hills, ...lights];
}

const GLASS = uncommented(read('../src/styles/glass.css'));
const LANDSCAPE_OPACITY = Number(GLASS.match(/\.nm-side::before \{[^}]*opacity: ([\d.]+);/)?.[1]);

const TEXTS = ['nm-cristal-texto', 'nm-cristal-texto-suave'];
const PANES = ['carril', 'menu'];
const MIN = 4.5;

function check(theme: Theme, background: Color, where: string) {
  for (const text of TEXTS) {
    const ratio = contrast(token(theme, text), background);
    assert.ok(ratio >= MIN, `${theme}, ${where}: --${text} ${ratio.toFixed(2)}`);
  }
}

test('with the landscape, the text reads over every colour of it', () => {
  assert.equal(LANDSCAPE_OPACITY, 0.8);
  for (const theme of ['light', 'dark'] as const) {
    const base = token(theme, 'nm-background-norm');
    for (const pane of PANES) {
      const veil = token(theme, `nm-velo-${pane}-con`);
      for (const colour of colours(theme)) check(theme, over(veil, over(colour, base, LANDSCAPE_OPACITY)), `${pane} over ${colour.map(Math.round)}`);
    }
  }
});

test('without it, the text reads with something black or something white behind the window', () => {
  for (const theme of ['light', 'dark'] as const) {
    for (const pane of PANES) {
      const veil = token(theme, `nm-velo-${pane}-sin`);
      for (const behind of ['#000000', '#ffffff']) check(theme, over(veil, parse(behind)), `${pane} over ${behind}`);
    }
    check(theme, token(theme, 'nm-background-weak'), 'the plain colour');
  }
});

test('the landscapes are the pictures of the drawings, one per theme, and nothing is blurred live', () => {
  for (const name of Object.values(LANDSCAPES)) assert.ok(GLASS.includes(`url('../assets/paisaje-${name}.webp')`), name);
  assert.doesNotMatch(GLASS, /filter\s*:/);
});
