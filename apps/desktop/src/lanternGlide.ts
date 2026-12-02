// Yours (the lantern with two wings) is one and the same on every picture of the front screen. When the picture
// changes (another step, the profile list, the unlock step), it does not vanish here and pop up there: it flies from
// where it was to its place in the new picture, in a slight arc, growing or shrinking to its new size. The rest of
// the old picture fades out over the new one (a still copy of it, without its lantern) while the new picture's own
// scene enters around it. The startup drawing ("Abriendo NightMail...") hands its lantern over too, so the first
// picture of the front screen receives it flying from the middle of the window.
// If the new picture's lantern is in another state (unlit, hidden in the grass), it changes while it flies: it lands
// already as the new picture has it (a light going out, on the restore step, finishes about a second after landing),
// and that picture's loop goes on from there. Also when the picture changes because
// another profile opened (a switch fades no box, but the lantern still flies). Never inside the mailbox (its drawings
// do not take part). Only transform and opacity, played once with the Web Animations API.
import { useLayoutEffect, useState, type RefObject } from 'react';

/** The flight: long enough to follow it with the eye, short enough not to wait for it. */
export const GLIDE_MS = 360;
/** Eases in and out: it leaves gently and lands gently (it is the same lantern moving, not something arriving). */
export const GLIDE_EASING = 'cubic-bezier(0.45,0,0.25,1)';
/** A light that goes out while flying (the restore step's lantern lands unlit) dims much more slowly than the flight:
 *  it leaves fully lit, is still mostly lit when it lands, and goes out over the next second, so the eye sees it go out.
 *  At 550 ms with the flight's curve it was nearly out on landing and read as switched off at once.
 *  It ends well before the restore loop's first spark arrives (2.5 s). */
export const LIGHT_OUT_MS = 1400;
/** Its curve: a gentle start and a soft end, even in the middle (the flight's curve bunches the change up). */
export const LIGHT_OUT_EASING = 'cubic-bezier(0.4,0,0.4,1)';
/** The old picture leaves faster than the new one enters, speeding up as it goes. */
export const FADE_MS = 160;
const FADE_EASING = 'cubic-bezier(0.4,0,1,1)';
/** A picture that went longer ago than this hands nothing over: the next one did not replace it, it came later. */
export const HANDOVER_MS = 400;
/** Where a picture leaves its still copy to fade out: only in the night panel of the front screen. */
export const PANEL = '.nm-portada__noche';

export interface Point {
  x: number;
  y: number;
}

/** A lantern: its centre and radius. */
export interface Circle extends Point {
  r: number;
}

/** A 2D affine matrix, as `getScreenCTM()` gives it. */
export interface Matrix {
  a: number;
  b: number;
  c: number;
  d: number;
  e: number;
  f: number;
}

/** A point of the screen in the user units of an element whose screen matrix is `m`. */
export function toLocal(m: Matrix, x: number, y: number): Point {
  const det = m.a * m.d - m.b * m.c;
  const px = x - m.e;
  const py = y - m.f;
  return { x: (m.d * px - m.c * py) / det, y: (-m.b * px + m.a * py) / det };
}

const round = (n: number) => Math.round(n * 1000) / 1000;

/** How many points the arc is drawn with: linear between them, they read as a curve. */
export const FLIGHT_STEPS = 8;

/** The flight's keyframes, in the user units of the flying group's parent: each one takes the lantern at rest (`to`)
 *  to a point of a gentle arc from `from` (and from its size) to `to`, ending with nothing moved. The arc rises above the
 *  straight line by 7.5 % of the distance (at most 18 units; its control point is twice as high): a lantern flies,
 *  it does not slide. */
export function flightFrames(from: Circle, to: Circle): string[] {
  const k = from.r / to.r;
  const dist = Math.hypot(to.x - from.x, to.y - from.y);
  const control = { x: (from.x + to.x) / 2, y: (from.y + to.y) / 2 - Math.min(dist * 0.15, 36) };
  const frames: string[] = [];
  for (let i = 0; i <= FLIGHT_STEPS; i++) {
    const t = i / FLIGHT_STEPS;
    const u = 1 - t;
    const x = u * u * from.x + 2 * u * t * control.x + t * t * to.x;
    const y = u * u * from.y + 2 * u * t * control.y + t * t * to.y;
    const s = k + (1 - k) * t;
    frames.push([`translate(${round(x)}px,${round(y)}px)`, `scale(${round(s)})`, `translate(${round(-to.x)}px,${round(-to.y)}px)`].join(' '));
  }
  return frames;
}

/** What a picture leaves behind when it goes: where its lantern was on the screen, how lit (its light and its halo,
 *  `GlideOptions.light`), when, and a still copy of it. */
export interface Handover extends Circle {
  light: number[];
  at: number;
  /** The picture that left it (React's double effect in development mounts the same one again: it does not fly to itself). */
  owner: object;
  copy: { svg: SVGSVGElement; box: DOMRect } | null;
}

/** Does the new picture take the lantern over? Only from another picture, recently, and visible. */
export function takesOver(prev: Pick<Handover, 'at' | 'owner' | 'r'> | null, now: number, owner: object): boolean {
  return prev !== null && prev.owner !== owner && prev.r > 0 && now - prev.at <= HANDOVER_MS;
}

/** The light parts whose opacity has to change during the flight: those that are not already as the new picture has
 *  them (a lantern with no light parts counts as fully lit). */
export function lightChanges(from: readonly number[], to: readonly number[]): number[] {
  return to.flatMap((now, i) => (Math.abs((from[i] ?? 1) - now) > 0.02 ? [i] : []));
}

/** How a light part changes during the flight: going out (lit, landing unlit: only the restore step) in `LIGHT_OUT_MS`
 *  with its own curve, any other change (lighting up, the halo dimming in the grass) with the flight's time and curve. */
export function lightTiming(from: number, to: number): { duration: number; easing: string } {
  return to <= 0.02 && from > to ? { duration: LIGHT_OUT_MS, easing: LIGHT_OUT_EASING } : { duration: GLIDE_MS, easing: GLIDE_EASING };
}

/** The last picture that went (one at a time: the front screen shows one). */
let last: Handover | null = null;

export interface GlideOptions {
  /** The group that flies: the lantern with its halo and wings. */
  lantern: string;
  /** The lantern's own circle, to measure where it is. */
  core: string;
  /** The class the picture gets when its lantern arrived flying (its own entrance of the lantern does not run). */
  arriving: string;
  /** Its light and its halo, in this order: their opacity says how lit it is. */
  light: readonly [string, string];
}

/** How lit each light part is now. */
function lightOf(svg: SVGSVGElement, opts: GlideOptions): number[] {
  return opts.light.map((sel) => {
    const el = svg.querySelector(sel);
    return el ? Number(getComputedStyle(el).opacity) : 1;
  });
}

/** A still copy of the picture as it is painted now: every shape keeps its current opacity and transform, nothing
 *  animates, and the lantern is left out (it flies). */
function stillCopy(svg: SVGSVGElement, lantern: string): SVGSVGElement {
  const copy = svg.cloneNode(true) as SVGSVGElement;
  const from = svg.querySelectorAll('*');
  const to = copy.querySelectorAll<SVGElement>('*');
  from.forEach((el, i) => {
    const style = getComputedStyle(el);
    const target = to[i];
    target.style.animation = 'none';
    target.style.opacity = style.opacity;
    if (style.transform !== 'none') target.style.transform = style.transform;
  });
  copy.querySelector(lantern)?.remove();
  copy.removeAttribute('id');
  return copy;
}

function leave(svg: SVGSVGElement, owner: object, opts: GlideOptions): Handover | null {
  const core = svg.querySelector(opts.core);
  if (!core) return null;
  const r = core.getBoundingClientRect();
  if (r.width === 0) return null;
  const copy = svg.parentElement?.matches(PANEL) ? { svg: stillCopy(svg, opts.lantern), box: svg.getBoundingClientRect() } : null;
  return { x: r.left + r.width / 2, y: r.top + r.height / 2, r: r.width / 2, light: lightOf(svg, opts), at: performance.now(), owner, copy };
}

function arrive(svg: SVGSVGElement, prev: Handover, opts: GlideOptions) {
  const lantern = svg.querySelector<SVGGraphicsElement>(opts.lantern);
  const core = svg.querySelector(opts.core);
  const parent = lantern?.parentNode;
  if (!lantern || !core || !(parent instanceof SVGGraphicsElement)) return;
  // First without its own entrance, so it is measured where it rests. The class is set outside React: a later
  // render that changes the svg's className would drop it (harmless today).
  svg.classList.add(opts.arriving);
  const r = core.getBoundingClientRect();
  const m = parent.getScreenCTM();
  if (r.width === 0 || !m) {
    svg.classList.remove(opts.arriving);
    return;
  }
  const from = toLocal(m, prev.x, prev.y);
  const to = toLocal(m, r.left + r.width / 2, r.top + r.height / 2);
  const frames = flightFrames({ ...from, r: prev.r }, { ...to, r: r.width / 2 });
  lantern.animate(
    frames.map((transform) => ({ transform })),
    { duration: GLIDE_MS, easing: GLIDE_EASING },
  );
  // Lit or unlit as it left, and as the new picture has it on landing: only the first keyframe, so it ends on
  // whatever that picture's own animation gives at each moment (no jump when the flight ends). A light going out
  // takes much longer (`lightTiming`).
  const now = lightOf(svg, opts);
  for (const i of lightChanges(prev.light, now)) {
    const timing = lightTiming(prev.light[i] ?? 1, now[i]);
    svg.querySelector(opts.light[i])?.animate([{ opacity: String(prev.light[i] ?? 1), offset: 0 }], timing);
  }
  const host = svg.parentElement;
  if (prev.copy && host) {
    const { svg: copy, box } = prev.copy;
    const hostBox = host.getBoundingClientRect();
    Object.assign(copy.style, {
      position: 'absolute',
      left: `${box.left - hostBox.left - host.clientLeft + host.scrollLeft}px`,
      top: `${box.top - hostBox.top - host.clientTop + host.scrollTop}px`,
      width: `${box.width}px`,
      height: `${box.height}px`,
      margin: '0',
      pointerEvents: 'none',
    });
    host.append(copy);
    const fade = copy.animate([{ opacity: 1 }, { opacity: 0 }], { duration: FADE_MS, easing: FADE_EASING, fill: 'forwards' });
    const done = () => copy.remove();
    fade.onfinish = done;
    fade.oncancel = done;
  }
}

/** For a picture that takes part (`on`): on mounting, its lantern flies in from the one that just went; on going, it
 *  leaves its own. */
export function useLanternGlide(ref: RefObject<SVGSVGElement | null>, on: boolean, opts: GlideOptions) {
  const [owner] = useState(() => ({}));
  const { lantern, core, arriving } = opts;
  const [glow, halo] = opts.light;
  useLayoutEffect(() => {
    const svg = ref.current;
    if (!on || !svg) return;
    const options: GlideOptions = { lantern, core, arriving, light: [glow, halo] };
    const prev = last;
    last = null;
    if (prev !== null && takesOver(prev, performance.now(), owner)) arrive(svg, prev, options);
    // Measured while it is still painted: the cleanup runs before the old picture leaves the page.
    return () => {
      const handover = leave(svg, owner, options);
      last = handover;
      // Nobody took it in time (the mailbox opened, say): let the copy go.
      if (handover) setTimeout(() => {
        if (last === handover) last = null;
      }, HANDOVER_MS);
    };
  }, [ref, on, owner, lantern, core, arriving, glow, halo]);
}
