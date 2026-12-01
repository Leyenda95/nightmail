// B. "Tus luces vuelven a encenderse": the wait "Recuperando tus direcciones". Around yours, five dark points come back
// one by one, each with its ring, like the addresses found; then they go out together and it starts again. Loop of 10 s.
import { Fragment } from 'react';
import { Entra, Hierba, Lienzo, Punto, Tuya, type DrawingProps } from './piezas.tsx';

/** x, y and radius of each address. */
const PLACES: readonly (readonly [number, number, number])[] = [
  [72, 88, 3.8],
  [284, 70, 3.2],
  [100, 194, 3],
  [270, 178, 4.2],
  [204, 44, 2.8],
];
/** The beat of each one once back. */
const PERIODS = [5, 7, 9, 11, 13];

export function Recuperando(props: DrawingProps) {
  return (
    <Lienzo id="recuperando" w={360} h={270} {...props}>
      <Hierba wide />
      <Entra>
        <Punto cx={34} cy={160} r={2} o={0.5} beat={[9, -3]} />
        <Punto cx={330} cy={128} r={2.4} o={0.55} beat={[7, -5]} />
        <Punto cx={134} cy={36} r={1.8} o={0.45} beat={[11, -2]} />
        {PLACES.map(([x, y, r], k) => (
          <Fragment key={k}>
            <circle className="dn-off" cx={x} cy={y} r={+(r * 0.75).toFixed(1)} />
            <circle className={`dn-anillo dn-an-${k}`} cx={x} cy={y} r={r} />
            <g className={`dn-cf dn-dir dn-dir-${k}`}>
              <Punto cx={x} cy={y} r={r} beat={[PERIODS[k], -k]} />
            </g>
          </Fragment>
        ))}
      </Entra>
      <Tuya x={172} y={140} />
    </Lienzo>
  );
}
