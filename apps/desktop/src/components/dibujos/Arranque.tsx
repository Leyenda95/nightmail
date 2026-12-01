// 1. "El logo se enciende": the startup screen, over "Abriendo NightMail…". The lantern is unlit, lights up with a ring,
// the two wings open and the far points appear. Then the halo beats slowly while the wait lasts. Entrance of 0.7 s
// (it was 2.75 s). Its lantern then flies on to the first picture of the front screen (`lanternGlide.ts`).
import { Entra, Lienzo, Punto, Tuya, type DrawingProps } from './piezas.tsx';

export function Arranque(props: DrawingProps) {
  return (
    <Lienzo id="arranque" w={360} h={270} {...props}>
      <Entra delay={0.25}>
        <Punto cx={58} cy={62} r={2.6} o={0.7} beat={[7, -2]} />
      </Entra>
      <Entra delay={0.3}>
        <Punto cx={312} cy={172} r={3.4} o={0.8} beat={[9, -4]} />
      </Entra>
      <Entra delay={0.35}>
        <Punto cx={300} cy={48} r={2} o={0.5} beat={[11, -6]} />
      </Entra>
      <Entra delay={0.4}>
        <Punto cx={84} cy={196} r={1.8} o={0.45} beat={[13, -3]} />
      </Entra>
      <Tuya x={156} y={150} s={2.4} off={6.5} />
    </Lienzo>
  );
}
