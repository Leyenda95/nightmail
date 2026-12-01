// The pieces every drawing shares: the frame (`Lienzo`), a far point with its halo (`Punto`), yours (`Tuya`, the brand
// symbol with its wings) and the grass (`Hierba`). Inline SVG, decorative (`aria-hidden`), moved only by
// styles/dibujos.css (transform and opacity). Each drawing has its own gradient id (`useId`), so two drawings on screen
// never share one.
import { useId, useRef, type ReactNode } from 'react';
import { useLanternGlide } from '../../lanternGlide.ts';
import { classes } from '../../pieces.ts';
import { beatStyle, HaloId, useHalo, type Beat } from './halo.ts';

export interface DrawingProps {
  /** Static version: every shape at rest (the drawings setting off, inside the mailbox). */
  still?: boolean;
  /** Without its entrance (the first step after switching profile: a switch shows no transition). */
  quiet?: boolean;
  /** Yours takes part in the front screen's single lantern (`lanternGlide.ts`): it flies in from the picture before
   *  and hands itself over to the next one. Only on the front screen and at startup, never inside the mailbox. */
  glide?: boolean;
}

/** The lantern that flies between pictures, its circle and its light and halo (`lanternGlide.ts`). */
const GLIDE = { lantern: '.dn-viaje', core: '.dn-farol', arriving: 'dn--viaja', light: ['.dn-farol-w', '.dn-halo-w'] } as const;

interface LienzoProps extends DrawingProps {
  /** The scene: its class is `dn-<id>` (styles/dibujos.css). */
  id: string;
  w: number;
  h: number;
  children: ReactNode;
}

/** The svg of a drawing, with its halo gradient (always night: the same colours in both themes). */
export function Lienzo({ id, w, h, still = false, quiet = false, glide = false, children }: LienzoProps) {
  const svg = useRef<SVGSVGElement>(null);
  useLanternGlide(svg, glide && !still, GLIDE);
  const halo = `dn-halo-${useId().replace(/[^\w-]/g, '')}`;
  return (
    <svg
      ref={svg}
      className={classes('dn', `dn-${id}`, still && 'dn--fijo', quiet && 'dn--sin-entrada')}
      xmlns="http://www.w3.org/2000/svg"
      viewBox={`0 0 ${w} ${h}`}
      aria-hidden="true"
      focusable="false"
    >
      <defs>
        <radialGradient id={halo} cx=".5" cy=".5" r=".5">
          <stop offset="0" stopColor="#ffcf5c" stopOpacity=".45" />
          <stop offset=".5" stopColor="#ffcf5c" stopOpacity=".12" />
          <stop offset="1" stopColor="#ffcf5c" stopOpacity="0" />
        </radialGradient>
      </defs>
      <HaloId.Provider value={halo}>{children}</HaloId.Provider>
    </svg>
  );
}

interface PuntoProps {
  cx: number;
  cy: number;
  r: number;
  /** Opacity of the core (1: full). */
  o?: number;
  /** Halo radius; by default 5.2 times the core's. */
  rh?: number;
  beat?: Beat;
  className?: string;
}

/** A far point of the night: its halo and its core. With `beat`, it beats at its own pace. */
export function Punto({ cx, cy, r, o = 1, rh, beat, className }: PuntoProps) {
  const halo = useHalo();
  return (
    <g className={classes('dn-luz', beat && 'dn-late', className)} style={beatStyle(beat)}>
      <circle cx={cx} cy={cy} r={rh ?? Math.round(r * 5.2 * 10) / 10} fill={halo} />
      <circle className="dn-nucleo" cx={cx} cy={cy} r={r} fillOpacity={o < 1 ? o : undefined} />
    </g>
  );
}

interface TuyaProps {
  /** Centre of the lantern. */
  x: number;
  y: number;
  /** Scale of the 48 grid of the brand symbol. */
  s?: number;
  /** Radius of the unlit lantern under it (only where it starts unlit). */
  off?: number;
}

/** Yours: the brand symbol (lantern and two wings, 48 grid) with its halo and the ring it can let go. The outer group
 *  (`.dn-viaje`) is the one that flies from one picture to the next (`lanternGlide.ts`): keep it outside `Entra`, so
 *  yours is never faded in while it flies. */
export function Tuya({ x, y, s = 1.5, off = 0 }: TuyaProps) {
  const halo = useHalo();
  const tx = +(x - 13.5 * s).toFixed(2);
  const ty = +(y - 34.5 * s).toFixed(2);
  return (
    <g className="dn-viaje">
      <g transform={`matrix(${s},0,0,${s},${tx},${ty})`}>
        <g className="dn-tuya">
          <g className="dn-cf dn-halo-w">
            <circle className="dn-tuya-halo" cx="13.5" cy="34.5" r="34.67" fill={halo} />
          </g>
          <circle className="dn-anillo dn-an-t" cx="13.5" cy="34.5" r="10.5" />
          <g className="dn-ala-w dn-ala-w1">
            <path className="dn-ala dn-ala-1" d="M23.31 22.02 19.41 10.37A5.6 5.6 0 1 1 29.55 11.43z" />
          </g>
          <g className="dn-ala-w dn-ala-w2">
            <path className="dn-ala dn-ala-2" d="M25.98 24.69 36.57 18.45A5.6 5.6 0 1 1 37.63 28.59z" />
          </g>
          {off > 0 && <circle className="dn-farol-off" cx="13.5" cy="34.5" r={off} />}
          <g className="dn-cf dn-farol-w">
            <circle className="dn-farol" cx="13.5" cy="34.5" r="10.5" />
          </g>
        </g>
      </g>
    </g>
  );
}

/** The grass, which never moves: on the 360 × 270 canvases of the front screen, or on the 320 × 180 ones inside the
 *  mailbox (the strokes of design/brand/ilustracion-bandeja-vacia.svg; `back`: with the second, lower row). */
export function Hierba({ wide, back = true }: { wide: boolean; back?: boolean }) {
  if (wide) {
    return (
      <>
        <path
          className="dn-hierba-2"
          d="M21 270v-10M58 270v-16M83 270v-8M107 270v-14M128 270v-19M155 270v-9M181 270v-15M203 270v-11M225 270v-18M249 270v-8M272 270v-13M294 270v-17M316 270v-9M336 270v-14M353 270v-10"
        />
        <path
          className="dn-hierba"
          d="M12 270v-22M30 270v-36M47 270v-15M70 270v-28M96 270v-12M118 270v-31M139 270v-18M171 270v-25M190 270v-13M214 270v-34M236 270v-20M262 270v-27M283 270v-14M305 270v-30M326 270v-17M344 270v-26"
        />
      </>
    );
  }
  return (
    <>
      {back && (
        <path
          className="dn-hierba-2"
          d="M22 180v-9M39 180v-14M58 180v-7M83 180v-13M107 180v-17M128 180v-8M155 180v-12M181 180v-16M203 180v-9M225 180v-15M249 180v-7M272 180v-12M294 180v-15M312 180v-8"
        />
      )}
      <path
        className="dn-hierba"
        d="M14 180v-22M31 180v-36M47 180v-15M70 180v-28M96 180v-12M118 180v-31M139 180v-18M171 180v-25M190 180v-13M214 180v-34M236 180v-20M262 180v-27M283 180v-14M305 180v-30"
      />
    </>
  );
}

/** A group that appears with a short fade, `delay` seconds after the drawing mounts (`.dn-entra`). */
export function Entra({ delay, children }: { delay?: number; children: ReactNode }) {
  return (
    <g className="dn-entra" style={delay === undefined ? undefined : { animationDelay: `${delay}s` }}>
      {children}
    </g>
  );
}
