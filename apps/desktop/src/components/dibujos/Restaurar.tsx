// 4. "La luz vuelve": restoring from the 24 words. Your lantern starts unlit; six sparks arrive from the edges of the
// night one by one, each giving it more strength, and with the last it is whole and lets go a ring. Loop of 10 s.
// Arriving flying from the picture before (`lanternGlide.ts`), its light starts going out as it flies and finishes
// about a second after it lands (`LIGHT_OUT_MS`), before the loop's first spark arrives.
import type { CSSProperties } from 'react';
import { Entra, Hierba, Lienzo, Punto, Tuya, type DrawingProps } from './piezas.tsx';

const X0 = 172;
const Y0 = 142;
/** Where each spark starts, from yours (px), in the order they arrive (0.75 s apart). */
const FROM: readonly (readonly [number, number])[] = [
  [-150, -96],
  [158, -84],
  [-164, 38],
  [172, 52],
  [-52, -134],
  [96, -128],
];

export function Restaurar(props: DrawingProps) {
  return (
    <Lienzo id="restaurar" w={360} h={270} {...props}>
      <Hierba wide />
      <Entra>
        <Punto cx={38} cy={150} r={2.4} o={0.6} beat={[7, -2]} />
        <Punto cx={322} cy={196} r={2.8} o={0.6} beat={[9, -5]} />
        <Punto cx={286} cy={44} r={2} o={0.5} beat={[11, -4]} />
      </Entra>
      <Tuya x={X0} y={Y0} off={10.5} />
      <Entra>
        {FROM.map(([dx, dy], i) => (
          <g
            key={i}
            className="dn-cf dn-chispa"
            style={{ '--dx': `${dx}px`, '--dy': `${dy}px`, '--i': i } as CSSProperties}
          >
            <Punto cx={X0} cy={Y0} r={3} />
          </g>
        ))}
      </Entra>
    </Lienzo>
  );
}
