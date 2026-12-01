// 7. "Una luz que sale de la tuya": the inbox with no address yet ("Crea tu primera dirección"). A small spark leaves
// your lantern, crosses the night and stays far away with its own pace: nothing ties them. Loop of 10 s, a 3 s flight.
import { Entra, Hierba, Lienzo, Punto, Tuya, type DrawingProps } from './piezas.tsx';

export function Primera(props: DrawingProps) {
  return (
    <Lienzo id="primera" w={320} h={180} {...props}>
      <Hierba wide={false} />
      <Entra>
        <Punto cx={40} cy={40} r={3} o={0.7} beat={[7, -2]} />
        <Punto cx={288} cy={128} r={3.6} o={0.8} beat={[9, -4]} />
        <Punto cx={196} cy={150} r={2.2} o={0.55} beat={[11, -6]} />
        <Punto cx={132} cy={26} r={1.8} o={0.45} beat={[13, -8]} />
      </Entra>
      <Tuya x={84} y={114} s={1.3} />
      <Entra>
        <circle className="dn-anillo dn-an-d" cx="236" cy="54" r="4.6" />
        <g className="dn-va-x">
          <g className="dn-va-y">
            <g className="dn-cf dn-va-s">
              <Punto cx={236} cy={54} r={4.6} beat={[5, -1]} />
            </g>
          </g>
        </g>
      </Entra>
    </Lienzo>
  );
}
