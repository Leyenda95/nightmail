#!/usr/bin/env node
// Renders the landscapes behind the app's sidebar: each design/landscapes/*.svg, blurred, to a small WebP in
// apps/desktop/src/assets. The app ships the picture instead of blurring the drawing live: a live blur is painted again
// with every beat of the address lights that sit on top of it.
//
//   node design/landscapes/tools/render.mjs <path to a Chromium or chrome-headless-shell>
//
// The browser draws, blurs and encodes; nothing else is needed. The picture is stretched to the sidebar's size, whatever
// it is, so its proportion only has to be close. A grain of one level hides the steps of so slow a gradient (an 8-bit
// picture has few levels to spread over 800 px), and the quality keeps that grain.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const WIDTH = 316;
const HEIGHT = 800;
/** Drawn past every edge, so the blur does not fade into nothing at the sides. */
const MARGIN = 60;
const BLUR = 30;
const QUALITY = 0.99;

const browser = process.argv[2];
if (!browser) {
  console.error('Usage: node design/landscapes/tools/render.mjs <path to Chromium>');
  process.exit(2);
}
const source = fileURLToPath(new URL('..', import.meta.url));
const target = fileURLToPath(new URL('../../../apps/desktop/src/assets/', import.meta.url));

/** Runs in the page. The grain comes from a fixed seed: the same drawing always gives the same file. */
async function draw({ svg, WIDTH, HEIGHT, MARGIN, BLUR, QUALITY }) {
  const w = WIDTH + 2 * MARGIN;
  const h = HEIGHT + 2 * MARGIN;
  const image = new Image(w, h);
  image.src = `data:image/svg+xml,${encodeURIComponent(svg.replace('<svg ', `<svg width="${w}" height="${h}" `))}`;
  await image.decode();
  const canvas = Object.assign(document.createElement('canvas'), { width: WIDTH, height: HEIGHT });
  const context = canvas.getContext('2d');
  context.filter = `blur(${BLUR}px)`;
  context.drawImage(image, -MARGIN, -MARGIN, w, h);
  const pixels = context.getImageData(0, 0, WIDTH, HEIGHT);
  let seed = 1;
  const random = () => ((seed = (seed * 48271) % 2147483647) / 2147483647) - 0.5;
  for (let i = 0; i < pixels.data.length; i += 4) {
    const grain = random() + random();
    for (let c = 0; c < 3; c++) pixels.data[i + c] = Math.round(pixels.data[i + c] + grain * 1.5);
    pixels.data[i + 3] = 255;
  }
  context.putImageData(pixels, 0, 0);
  document.body.textContent = canvas.toDataURL('image/webp', QUALITY);
}

const work = mkdtempSync(join(tmpdir(), 'landscapes-'));
try {
  for (const name of readdirSync(source).filter((file) => file.endsWith('.svg'))) {
    const svg = readFileSync(join(source, name), 'utf8');
    const page = join(work, 'page.html');
    const options = JSON.stringify({ svg, WIDTH, HEIGHT, MARGIN, BLUR, QUALITY }).replaceAll('<', '\\u003c');
    writeFileSync(page, `<!doctype html><meta charset="utf-8"><body></body><script>(${draw})(${options})</script>`);
    const dom = execFileSync(browser, ['--headless', '--no-sandbox', '--virtual-time-budget=5000', '--dump-dom', `file://${page}`], { encoding: 'utf8', maxBuffer: 1 << 26, stdio: ['ignore', 'pipe', 'ignore'] });
    const data = /data:image\/webp;base64,([A-Za-z0-9+/=]+)/.exec(dom)?.[1];
    if (!data) throw new Error(`${name}: the browser gave no WebP picture`);
    const file = join(target, `paisaje-${name.replace('.svg', '.webp')}`);
    const bytes = Buffer.from(data, 'base64');
    writeFileSync(file, bytes);
    console.log(`${file} (${bytes.length} bytes)`);
  }
} finally {
  rmSync(work, { recursive: true, force: true });
}
