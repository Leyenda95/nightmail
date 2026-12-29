// The window's own bar on Windows (`windowBar.ts`): what a press on it does, also with a modal dialog open, and the room
// the styles leave for it. `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import {
  barAt, hasOwnBar, headerPress, markOwnBar, oneAtATime, runBar, stripPress, watchBackdropBar, watchHeader,
  type BarAction, type BarLayout, type Box, type Pressed,
} from '../src/windowBar.ts';

const box = (left: number, top: number, right: number, bottom: number): Box => ({ left, top, right, bottom });
// A window 1200 wide: a strip 36 high (whatever it is, it is measured) with three buttons of 46 at its end.
const BAR: BarLayout = {
  strip: box(0, 0, 1200, 36),
  buttons: [
    { button: 'minimize', box: box(1062, 0, 1108, 36) },
    { button: 'maximize', box: box(1108, 0, 1154, 36) },
    { button: 'close', box: box(1154, 0, 1200, 36) },
  ],
};
const DIALOG = box(392, 200, 808, 600);

test('the page has its own bar only on Windows', () => {
  const marks = (userAgent: string) => {
    const attributes = new Map<string, string>();
    markOwnBar({ setAttribute: (name, value) => void attributes.set(name, value) }, userAgent);
    return hasOwnBar({ getAttribute: (name) => attributes.get(name) ?? null });
  };
  assert.equal(marks('Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0'), true);
  assert.equal(marks('Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 Version/26.0 Safari/605.1.15'), false);
});

test('what of the bar is at a point: a button, the strip or nothing', () => {
  assert.equal(barAt(10, 10, BAR, DIALOG), 'strip');
  assert.equal(barAt(1061.9, 10, BAR, DIALOG), 'strip');
  assert.equal(barAt(1062, 0, BAR, DIALOG), 'minimize');
  assert.equal(barAt(1108, 35, BAR, DIALOG), 'maximize', 'the edge between two buttons belongs to one');
  assert.equal(barAt(1199, 0, BAR, DIALOG), 'close', 'the corner of the screen closes, maximized');
  assert.equal(barAt(1199, 36, BAR, DIALOG), null, 'below the strip');
  assert.equal(barAt(600, 100, BAR, DIALOG), null, 'the backdrop');
  assert.equal(barAt(600, 10, null, DIALOG), null, 'no bar outside Windows');
  assert.equal(barAt(1170, 20, BAR, box(300, 10, 1190, 700)), null, 'covered by the dialog');
});

test('the strip drags on the first press and maximizes on the second, once', () => {
  assert.deepEqual([1, 2, 3, 4].map(stripPress), ['drag', 'maximize', null, null]);
});

/** Something of the page's top row, by what it is inside of: `closest` finds the first of those the selector asks for. */
const pressed = (within: readonly string[], more: Partial<Pressed> = {}): Pressed => ({
  closest: (selector: string) => (selector.split(',').some((s) => within.includes(s)) ? ({} as Element) : null),
  getBoundingClientRect: () => box(300, 0, 700, 800) as DOMRect,
  clientLeft: 0, clientTop: 0, clientWidth: 392, clientHeight: 800,
  ...more,
});
const at = (clientX: number, clientY: number, more = {}) => ({ button: 0, detail: 1, clientX, clientY, ...more });

test('the free space of the top moves the window; what is used by pressing it does not', () => {
  const free = pressed(['header', 'div']);
  assert.equal(headerPress(at(400, 10), free, 48), 'drag');
  assert.equal(headerPress(at(400, 47.5), free, 48), 'drag');
  assert.equal(headerPress(at(400, 10, { detail: 2 }), free, 48), 'maximize');
  assert.equal(headerPress(at(400, 10, { detail: 3 }), free, 48), null, 'the same burst');
  assert.equal(headerPress(at(400, 48), free, 48), null, 'below the bar');
  assert.equal(headerPress(at(400, 60), pressed(['.nm-lista__cab']), 48), 'drag', 'the header under it');
  assert.equal(headerPress(at(400, 60), pressed(['.nm-lista__cab', 'button']), 48), null, 'its buttons');
  assert.equal(headerPress(at(400, 60), pressed(['.nm-lista__cab', '.text-monospace']), 48), null, 'an address in it, which can be selected');
  assert.equal(headerPress(at(400, 10, { button: 2 }), free, 48), null, 'another button of the mouse');
  assert.equal(headerPress(at(695, 10), free, 48), null, 'its scrollbar');
  assert.equal(headerPress(at(695, 10), pressed([], { clientWidth: 0, clientHeight: 0 }), 48), 'drag', 'inline text has none');
  for (const used of ['button', 'a', 'input', 'select', 'textarea', 'label', 'summary', 'iframe', 'dialog', '[role="button"]', '[role="menuitem"]', '[tabindex]:not([tabindex="-1"])', '[contenteditable]:not([contenteditable="false"])']) {
    assert.equal(headerPress(at(400, 10), pressed([used]), 48), null, used);
  }
});

test('a press that is for the window selects nothing and leaves the focus where it was; any other is untouched', () => {
  const run = (target: unknown, y: number, layout: BarLayout | null = BAR) => {
    const doc = new EventTarget();
    const actions: BarAction[] = [];
    const stop = watchHeader(doc as unknown as Document, () => layout, (action) => actions.push(action));
    const send = () => {
      const e = Object.assign(new Event('mousedown', { cancelable: true }), at(400, y));
      Object.defineProperties(e, { detail: { value: 1 }, target: { value: target } });
      doc.dispatchEvent(e);
      return e.defaultPrevented;
    };
    const prevented = send();
    stop();
    send();
    return { actions, prevented };
  };
  assert.deepEqual(run(pressed([]), 10), { actions: ['drag'], prevented: true });
  assert.deepEqual(run(pressed([]), 36), { actions: [], prevented: false }, 'below the bar');
  assert.deepEqual(run(pressed(['button']), 10), { actions: [], prevented: false });
  assert.deepEqual(run(pressed([]), 10, null), { actions: [], prevented: false }, 'no bar outside Windows');
  assert.deepEqual(run({}, 10), { actions: [], prevented: false }, 'the document itself');
});

test('each action is one command of the core, and a failure goes nowhere', async () => {
  const calls: string[] = [];
  const command = (name: string) => () => {
    calls.push(name);
    return Promise.reject(new Error('refused'));
  };
  const core = {
    minimizeWindow: command('minimize'), toggleMaximizeWindow: command('toggle'), closeWindow: command('close'), dragWindow: command('drag'),
  };
  for (const action of ['minimize', 'maximize', 'close', 'drag'] as const) runBar(action, core);
  await new Promise((done) => setImmediate(done));
  assert.deepEqual(calls, ['minimize', 'toggle', 'close', 'drag']);
});

/** A dialog whose events say whether they were let through and whether their default was kept. */
function openDialog(layout: BarLayout | null = BAR) {
  const actions: BarAction[] = [];
  const dialog = Object.assign(new EventTarget(), { getBoundingClientRect: () => DIALOG as DOMRect });
  const stop = watchBackdropBar(dialog as unknown as HTMLDialogElement, () => layout, (action) => actions.push(action));
  const send = (type: string, x: number, y: number, more: { detail?: number; button?: number; target?: object } = {}) => {
    const { detail = 1, button = 0, target } = more;
    const e = Object.assign(new Event(type, { bubbles: true, cancelable: true }), { clientX: x, clientY: y, button });
    Object.defineProperty(e, 'detail', { value: detail });
    if (target) Object.defineProperty(e, 'target', { value: target });
    let stopped = false;
    e.stopPropagation = () => {
      stopped = true;
    };
    dialog.dispatchEvent(e);
    return { stopped, prevented: e.defaultPrevented };
  };
  /** A whole press, released at the same point or at another. */
  const press = (from: [number, number], to = from, more = {}) => {
    const events = [send('pointerdown', ...from, more), send('mousedown', ...from, more), send('click', ...to, more)];
    return events.map((e) => e.stopped);
  };
  return { actions, send, press, stop };
}

test('with a dialog open, a press over the bar acts on the bar and nobody else hears of it', () => {
  const d = openDialog();
  assert.deepEqual(d.press([600, 10]), [true, true, true]);
  assert.deepEqual(d.press([1070, 10]), [true, true, true]);
  assert.deepEqual(d.press([1120, 10]), [true, true, true]);
  assert.deepEqual(d.press([1190, 10]), [true, true, true]);
  assert.deepEqual(d.actions, ['drag', 'minimize', 'maximize', 'close']);
  assert.equal(d.send('mousedown', 600, 10, { detail: 2 }).prevented, true, 'the focus stays in the dialog');
  assert.deepEqual(d.actions.slice(4), ['maximize'], 'double click');
});

test('with a dialog open, a button acts only if it is released over it', () => {
  const d = openDialog();
  d.send('mousedown', 1190, 10);
  assert.deepEqual(d.actions, [], 'not on pressing');
  assert.equal(d.send('click', 1120, 10).stopped, true);
  d.press([1190, 10], [600, 300]);
  d.press([600, 10], [1190, 10]);
  assert.deepEqual(d.actions, ['drag'], 'only the strip, which acts on pressing');
});

test('with a dialog open, everything else is left alone: the backdrop, the dialog, other buttons of the mouse', () => {
  const d = openDialog();
  assert.deepEqual(d.press([600, 100]), [false, false, false], 'the backdrop below the bar');
  assert.deepEqual(d.press([600, 300]), [false, false, false], 'the dialog\'s own padding');
  assert.deepEqual(d.press([600, 10], [600, 10], { target: {} }), [false, false, false], 'something inside the dialog');
  assert.deepEqual(d.press([1190, 10], [1190, 10], { button: 2 }), [false, false, false], 'the right button');
  assert.equal(d.send('click', 0, 0, { detail: 0 }).stopped, false, 'a click without a press');
  assert.deepEqual(d.actions, []);
  const linux = openDialog(null);
  assert.deepEqual(linux.press([1190, 10]), [false, false, false], 'no bar outside Windows');
  d.stop();
  assert.deepEqual(d.press([1190, 10]), [false, false, false]);
  assert.deepEqual([...d.actions, ...linux.actions], []);
});

test('the window\'s state is read one at a time, and once more if it changed meanwhile', async () => {
  const pending: (() => void)[] = [];
  let reads = 0;
  const read = oneAtATime(() => {
    reads += 1;
    return new Promise((done, fail) => pending.push(reads === 1 ? () => fail(new Error('refused')) : done));
  });
  const settle = () => new Promise((done) => setImmediate(done));
  read();
  read();
  read();
  assert.equal(reads, 1);
  pending[0]();
  await settle();
  assert.equal(reads, 2, 'also after a failure');
  pending[1]();
  await settle();
  assert.equal(reads, 2, 'nothing changed since');
  read();
  assert.equal(reads, 3);
});

const css = readFileSync(new URL('../src/styles/window.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');

test('the styles change nothing without the bar, and name no colour of their own', () => {
  assert.match(css, /:root \{ --nm-barra: 0px; [^}]*--nm-linea: calc\(var\(--nm-barra\) \+ var\(--nm-cabecera\)\); \}/);
  assert.match(css, /:root\[data-nm-ventana="propia"\] \{ --nm-barra: 2rem; --nm-cabecera: 2\.875rem; --nm-bajo: 0\.5625rem; \}/);
  // Presses reach what is under the strip, not what is under its buttons.
  assert.match(css, /\.nm-ventana \{[^}]*pointer-events: none;/);
  assert.match(css, /\.nm-ventana__boton \{[^}]*pointer-events: auto;/);
  assert.doesNotMatch(css, /#[0-9a-f]{3,8}\b|\brgb|\bhsl|\bwhite\b|\bblack\b/i);
  // Any rule on a screen of the app asks for the bar first.
  const selectors = [...css.matchAll(/([^{}]+)\{/g)].flatMap(([, list]) => list.split(',')).map((s) => s.trim());
  const others = selectors.filter((s) => !/^(:root$|:root\[data-nm-ventana="propia"\]|(:root\[data-quieto\] )?\.nm-ventana|@container)/.test(s));
  assert.deepEqual(others, []);
});

test('the bar has no Tab stop and its buttons are named', () => {
  const source = readFileSync(new URL('../src/components/WindowBar.tsx', import.meta.url), 'utf8');
  assert.equal(source.split('<button').length, 2, 'one place builds the three');
  assert.match(source, /tabIndex=\{-1\}/);
  assert.match(source, /aria-label=\{label\}/);
});
