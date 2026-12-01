// The front screen's illustration inline (the same strokes as design/brand/ilustracion-bandeja-vacia.svg; a test compares them)
// so each light has its class and can move with CSS. The motion lives in app.css: once per opening of the front screen
// the lights appear one by one and yours rises with them (`nm-noche--entra`, `nightOpening.ts`); the beats run always.
// Yours is the same lantern as in the step drawings: it flies in from the picture before (`lanternGlide.ts`).
import { useCallback, useEffect, useId, useRef, useState, type CSSProperties } from 'react';
import { useLanternGlide } from '../lanternGlide.ts';
import { ENTRANCE_LAST, ENTRANCE_MS, ENTRANCE_OFFSET_VAR, useNightEntrance } from '../nightOpening.ts';

/** The entrance's class runs once: it goes when yours has arrived (its last animation), so the night shown again after
 *  being hidden (a narrow window hides it) does not enter again. Hidden from the start, there is no entrance at all
 *  (checked when the svg is attached). `ENTRANCE_OFFSET_VAR`: how far into the entrance this night starts (a step
 *  changed while it was under way). */
function useEntrance() {
  const offset = useNightEntrance();
  const [on, setOn] = useState(offset !== null);
  const attach = useCallback((svg: SVGSVGElement | null) => {
    if (svg && getComputedStyle(svg).display === 'none') setOn(false);
  }, []);
  const onAnimationEnd = (e: { animationName: string }) => {
    if (e.animationName === ENTRANCE_LAST) setOn(false);
  };
  // When yours arrived flying its own animation does not run (`.nm-noche--viaja`): the class goes once the time of the
  // whole entrance is over, so the lights do not enter again either.
  useEffect(() => {
    if (!on) return;
    const timer = setTimeout(() => setOn(false), ENTRANCE_MS + 100);
    return () => clearTimeout(timer);
  }, [on]);
  const style = on && offset ? ({ [ENTRANCE_OFFSET_VAR]: `${Math.round(offset)}ms` } as CSSProperties) : undefined;
  return { on, attach, style, onAnimationEnd };
}

const PUNTOS: ReadonlyArray<readonly [number, number, number, number, number]> = [
  // cx, cy, halo radius, light radius, light opacity
  [52, 46, 18, 3.5, 0.7],
  [262, 34, 12, 2.2, 0.5],
  [286, 112, 24, 4.8, 0.85],
  [108, 126, 10, 1.8, 0.45],
  [206, 150, 15, 2.8, 0.6],
];

/** The lantern that flies between pictures, its circle and its light and halo (`lanternGlide.ts`). */
const GLIDE = {
  lantern: '.nm-noche__viaje',
  core: '.nm-noche__tuya > circle:last-of-type',
  arriving: 'nm-noche--viaja',
  light: ['.nm-noche__tuya > circle:last-of-type', '.nm-noche__tuya > circle:first-of-type'],
} as const;

export function Noche() {
  const halo = `halo-${useId().replace(/:/g, '')}`;
  const { on, attach, style, onAnimationEnd } = useEntrance();
  const svg = useRef<SVGSVGElement | null>(null);
  const ref = useCallback(
    (el: SVGSVGElement | null) => {
      svg.current = el;
      attach(el);
    },
    [attach],
  );
  useLanternGlide(svg, true, GLIDE);
  return (
    <svg
      ref={ref}
      className={on ? 'nm-noche nm-noche--entra' : 'nm-noche'}
      style={style}
      onAnimationEnd={onAnimationEnd}
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 320 180"
      aria-hidden="true"
    >
      <defs>
        <radialGradient id={halo} cx=".5" cy=".5" r=".5">
          <stop offset="0" stopColor="#ffcf5c" stopOpacity=".45" />
          <stop offset=".5" stopColor="#ffcf5c" stopOpacity=".12" />
          <stop offset="1" stopColor="#ffcf5c" stopOpacity="0" />
        </radialGradient>
      </defs>
      <path
        fill="none"
        stroke="#1e3650"
        strokeWidth="3"
        strokeLinecap="round"
        d="M14 180v-22M31 180v-36M47 180v-15M70 180v-28M96 180v-12M118 180v-31M139 180v-18M171 180v-25M190 180v-13M214 180v-34M236 180v-20M262 180v-27M283 180v-14M305 180v-30"
      />
      {PUNTOS.map(([cx, cy, rh, r, o], i) => (
        <g key={i} className={`nm-noche__luz nm-noche__luz--${i + 1}`}>
          <circle cx={cx} cy={cy} r={rh} fill={`url(#${halo})`} />
          <circle cx={cx} cy={cy} r={r} fill="#ffcf5c" fillOpacity={o} />
        </g>
      ))}
      <g className="nm-noche__viaje">
        <g className="nm-noche__tuya">
          <circle cx="144.25" cy="91.75" r="52" fill={`url(#${halo})`} />
          <path
            fill="#f5f0e4"
            d="M158.97 73.03 153.12 55.56A8.4 8.4 0 1 1 168.33 57.15zM162.97 77.04 178.86 67.68A8.4 8.4 0 1 1 180.45 82.89z"
          />
          <circle cx="144.25" cy="91.75" r="15.75" fill="#ffcf5c" />
        </g>
      </g>
    </svg>
  );
}
