// The window's own bar on Windows, where the window has no title bar of the system's (`tauri.windows.conf.json`): what a
// press on it does, and how it stays in use under a modal dialog. No Tauri and no React here, so it can be tested with
// `node --test`; the bar itself is `components/WindowBar.tsx`, its styles `styles/window.css`.
import type { api } from './api.ts';
import { isWindows } from './dibujos.ts';

/** On `<html>`: the window has its own bar, and the styles leave room for it (`--nm-barra`). */
const BAR_ATTR = 'data-nm-ventana';
const OWN_BAR = 'propia';

/** Marks the page as having its own bar, on Windows only. */
export function markOwnBar(root: Pick<Element, 'setAttribute'>, userAgent: string): void {
  if (isWindows(userAgent)) root.setAttribute(BAR_ATTR, OWN_BAR);
}

export function hasOwnBar(root: Pick<Element, 'getAttribute'> = document.documentElement): boolean {
  return root.getAttribute(BAR_ATTR) === OWN_BAR;
}

/** The bar's buttons; `maximize` also restores. */
export type BarButton = 'minimize' | 'maximize' | 'close';
export type BarAction = BarButton | 'drag';

/** Does what the bar was asked for. A failure is only logged by the core: there is nothing to tell. */
export function runBar(
  action: BarAction,
  core: Pick<typeof api, 'minimizeWindow' | 'toggleMaximizeWindow' | 'closeWindow' | 'dragWindow'>,
): void {
  const run = { minimize: core.minimizeWindow, maximize: core.toggleMaximizeWindow, close: core.closeWindow, drag: core.dragWindow };
  run[action]().catch(() => undefined);
}

/** A press on the free space of the bar's row, by the click count of its `mousedown`: the first one drags the window, the
 *  second one maximizes or restores it. Any further one is part of the same burst and does nothing. */
export function stripPress(clicks: number): BarAction | null {
  if (clicks === 1) return 'drag';
  return clicks === 2 ? 'maximize' : null;
}

/** What answers to a press by itself. `[tabindex]` covers what is made pressable by hand (the list's width handle); a
 *  `-1` is only a place the focus can be sent to (a title, the open message). */
const PRESSABLE = [
  'button', 'a', 'input', 'select', 'textarea', 'label', 'summary', 'iframe', 'dialog',
  '[contenteditable]:not([contenteditable="false"])', '[role="button"]', '[role="menuitem"]', '[tabindex]:not([tabindex="-1"])',
].join();

/** Text of a header that can be selected: an address as the title of the list. */
const SELECTABLE = '.text-monospace';

/** The headers right under the bar (app.css): their free space is for the window too. */
const HEADERS = ['.nm-carril__marca', '.nm-menu__cab', '.nm-lista__cab', '.nm-lector__barra', '.nm-redactar__cab', '.nm-pagina__cab'].join();

/** The minimum of the element pressed that is needed to know what it is. */
export type Pressed = Pick<Element, 'closest' | 'getBoundingClientRect' | 'clientLeft' | 'clientTop' | 'clientWidth' | 'clientHeight'>;

/** Is the press on the element's own scrollbar? It lies between what the element shows (`client*`) and its edge.
 *  Inline elements report no such size, and have no scrollbar. */
function onScrollbar(x: number, y: number, el: Pressed): boolean {
  if (el.clientWidth === 0 || el.clientHeight === 0) return false;
  const { left, top } = el.getBoundingClientRect();
  return x >= left + el.clientLeft + el.clientWidth || y >= top + el.clientTop + el.clientHeight;
}

/** What a press anywhere in the page does to the window. It counts over the bar's height and in the headers below it, on
 *  what is not used by pressing it or selected: `null`, it is not for the window. */
export function headerPress(e: Pick<MouseEvent, 'button' | 'detail' | 'clientX' | 'clientY'>, target: Pressed, barHeight: number): BarAction | null {
  if (e.button !== 0 || (e.clientY >= barHeight && target.closest(HEADERS) === null)) return null;
  if (target.closest(PRESSABLE) !== null || target.closest(SELECTABLE) !== null || onScrollbar(e.clientX, e.clientY, target)) return null;
  return stripPress(e.detail);
}

/** Moves and maximizes the window from the free space of its top. It listens on the document, after everything in
 *  the page: an open dialog, which resolves its own presses, stops them before. Returns how to stop. */
export function watchHeader(doc: Pick<Document, 'addEventListener' | 'removeEventListener'>, layout: () => BarLayout | null, run: (action: BarAction) => void): () => void {
  const onDown = (e: MouseEvent) => {
    const bar = layout();
    const target = e.target as Partial<Pressed> | null;
    if (bar === null || typeof target?.closest !== 'function') return;
    const action = headerPress(e, target as Pressed, bar.strip.bottom);
    if (action === null) return;
    // Neither a text selection nor a change of focus: it is the window that was pressed.
    e.preventDefault();
    run(action);
  };
  doc.addEventListener('mousedown', onDown);
  return () => doc.removeEventListener('mousedown', onDown);
}

export type Box = Pick<DOMRect, 'left' | 'top' | 'right' | 'bottom'>;
export interface BarLayout {
  strip: Box;
  buttons: readonly { button: BarButton; box: Box }[];
}

/** As the browser does it: the start edge is inside, the end edge is not (two buttons side by side never overlap). */
const inside = (x: number, y: number, box: Box): boolean => x >= box.left && x < box.right && y >= box.top && y < box.bottom;

/** What of the bar is at a point: a button, the rest of the strip, or nothing. Nothing either where the dialog's box
 *  (`over`) covers it: that press is for the dialog. */
export function barAt(x: number, y: number, bar: BarLayout | null, over: Box): BarButton | 'strip' | null {
  if (!bar || inside(x, y, over) || !inside(x, y, bar.strip)) return null;
  return bar.buttons.find(({ box }) => inside(x, y, box))?.button ?? 'strip';
}

/** Where the bar is now, or `null` without one. An inert element keeps its place, so this works under a dialog. */
export function readBar(): BarLayout | null {
  const strip = document.querySelector('.nm-ventana');
  if (!strip) return null;
  const buttons = Array.from(strip.querySelectorAll<HTMLElement>('[data-boton]')).map((el) => ({
    button: el.dataset.boton as BarButton,
    box: el.getBoundingClientRect(),
  }));
  return { strip: strip.getBoundingClientRect(), buttons };
}

/** Keeps the bar in use while a modal dialog is open. The dialog makes everything outside it inert, and what is pressed
 *  over its backdrop arrives at the `<dialog>` element itself. A press over the bar is resolved here by its position,
 *  and nobody else hears of it: it is not a press on the backdrop. The strip acts on pressing, a button on releasing
 *  over the same one, as in the bar. Returns how to stop. */
export function watchBackdropBar(dialog: HTMLDialogElement, layout: () => BarLayout | null, run: (action: BarAction) => void): () => void {
  let pressed: BarButton | 'strip' | null = null;
  const at = (e: MouseEvent) =>
    e.target === dialog && e.button === 0 ? barAt(e.clientX, e.clientY, layout(), dialog.getBoundingClientRect()) : null;
  const onPointer = (e: PointerEvent) => {
    if (at(e) !== null) e.stopPropagation();
  };
  const onDown = (e: MouseEvent) => {
    pressed = at(e);
    if (pressed === null) return;
    e.stopPropagation();
    // The focus stays where it was in the dialog, as with a system title bar.
    e.preventDefault();
    const action = pressed === 'strip' ? stripPress(e.detail) : null;
    if (action) run(action);
  };
  const onClick = (e: MouseEvent) => {
    if (e.target !== dialog || pressed === null) return;
    e.stopPropagation();
    const button = pressed;
    pressed = null;
    if (button !== 'strip' && at(e) === button) run(button);
  };
  dialog.addEventListener('pointerdown', onPointer);
  dialog.addEventListener('mousedown', onDown);
  dialog.addEventListener('click', onClick);
  return () => {
    dialog.removeEventListener('pointerdown', onPointer);
    dialog.removeEventListener('mousedown', onDown);
    dialog.removeEventListener('click', onClick);
  };
}

/** Runs `read` one at a time: asked again meanwhile, once more at the end, however many times it was asked. Resizing
 *  the window by its edge reports every step, and only the last state matters. */
export function oneAtATime(read: () => Promise<void>): () => void {
  let running = false;
  let again = false;
  const next = () => {
    if (running) {
      again = true;
      return;
    }
    running = true;
    again = false;
    void read()
      .catch(() => undefined)
      .then(() => {
        running = false;
        if (again) next();
      });
  };
  return next;
}
