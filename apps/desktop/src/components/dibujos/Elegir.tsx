// 2. "Dos caminos": create or restore. Yours waits in the middle. On the left a new point appears (create), on the right
// a far one comes back and stays (restore), and yours leans a little towards each. Loop of 10 s.
import { Entra, Hierba, Lienzo, Punto, Tuya, type DrawingProps } from './piezas.tsx';

export function Elegir(props: DrawingProps) {
  return (
    <Lienzo id="elegir" w={360} h={270} {...props}>
      <Hierba wide />
      <Entra>
        <Punto cx={40} cy={52} r={2.4} o={0.6} beat={[7, -2]} />
        <Punto cx={118} cy={40} r={1.8} o={0.45} beat={[11, -6]} />
        <Punto cx={236} cy={196} r={2.8} o={0.6} beat={[9, -4]} />
        <circle className="dn-off" cx="70" cy="186" r="3" />
        <circle className="dn-anillo dn-an-n" cx="70" cy="186" r="4.6" />
        <g className="dn-cf dn-nueva">
          <Punto cx={70} cy={186} r={4.6} beat={[5]} />
        </g>
        <circle className="dn-anillo dn-an-v" cx="292" cy="80" r="4.2" />
        <g className="dn-cf dn-vuelve">
          <Punto cx={292} cy={80} r={4.2} beat={[5, -1]} />
        </g>
      </Entra>
      <g className="dn-mira">
        <Tuya x={166} y={136} />
      </g>
    </Lienzo>
  );
}
