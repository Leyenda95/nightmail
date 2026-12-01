// 3. "Veinticuatro chispas": next to the 24 words just made. 24 sparks leave yours, one per word, each further away;
// with the 24th yours lets go a ring, then they all go out together. Loop of 10 s, one spark every quarter second
// (styles/dibujos.css: one keyframe block per spark).
import { Fragment } from 'react';
import { Entra, Hierba, Lienzo, Punto, Tuya, type DrawingProps } from './piezas.tsx';

const CX = 180;
const CY = 204;
/** Where each spark goes: further each time, spread by the golden angle over a fan above yours. */
const SPARKS = Array.from({ length: 24 }, (_, i) => {
  const r = 58 + 4.5 * i + [0, 7, -5, 4, -8, 6][i % 6];
  const angle = ((-90 + (((i * 0.618034 + 0.31) % 1) * 124 - 62)) * Math.PI) / 180;
  return {
    x: +(CX + r * Math.cos(angle)).toFixed(1),
    y: +(CY + r * Math.sin(angle)).toFixed(1),
    r: +(1.8 + ((i * 7) % 5) * 0.4).toFixed(1),
  };
});

export function Frase(props: DrawingProps) {
  return (
    <Lienzo id="frase" w={360} h={270} {...props}>
      <Hierba wide />
      <Entra>
        <Punto cx={26} cy={198} r={2} o={0.5} beat={[9, -3]} />
        <Punto cx={336} cy={180} r={2.4} o={0.6} beat={[7, -5]} />
        {SPARKS.map(({ x, y, r }, i) => (
          <Fragment key={i}>
            <circle className="dn-off" cx={x} cy={y} r={+(r * 0.8).toFixed(1)} fillOpacity=".45" />
            <g className={`dn-cf dn-pal dn-pal-${i}`}>
              <Punto cx={x} cy={y} r={r} />
            </g>
          </Fragment>
        ))}
      </Entra>
      <Tuya x={CX} y={CY} />
    </Lienzo>
  );
}
