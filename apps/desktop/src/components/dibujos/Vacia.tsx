// 10. "La noche en calma": the empty inbox. The brand's illustration (design/brand/ilustracion-bandeja-vacia.svg, the
// same points as `Noche.tsx`), now moving: yours is there from the start (it used to arrive after 1.25 s, on every
// change of view) and rises and falls very slowly, the five points appear around it one by one, 60 ms apart, then each
// beats at its own pace. Entrance of 0.55 s (it was 2 s).
import { Entra, Hierba, Lienzo, Punto, Tuya, type DrawingProps } from './piezas.tsx';

/** cx, cy, halo radius, radius, opacity, beat period and delay. */
const POINTS: readonly (readonly [number, number, number, number, number, number, number])[] = [
  [52, 46, 18, 3.5, 0.7, 5, 0],
  [262, 34, 12, 2.2, 0.5, 7, -2],
  [286, 112, 24, 4.8, 0.85, 11, -6],
  [108, 126, 10, 1.8, 0.45, 13, -4],
  [206, 150, 15, 2.8, 0.6, 9, -7],
];

export function Vacia(props: DrawingProps) {
  return (
    <Lienzo id="vacia" w={320} h={180} {...props}>
      <Hierba wide={false} back={false} />
      {POINTS.map(([cx, cy, rh, r, o, period, delay], i) => (
        <Entra key={i} delay={0.06 * i}>
          <Punto cx={cx} cy={cy} r={r} o={o} rh={rh} beat={[period, delay]} />
        </Entra>
      ))}
      <Tuya x={144.25} y={91.75} />
    </Lienzo>
  );
}
