// 6. "Una luz con nombre": the step where the profile name and the password are chosen. Next to yours floats a plate,
// like a row of the profile list; the name is written letter by letter, then the plate takes the colour of yours and
// yours lets go a ring. The plate rises and falls with it. Loop of 10 s.
import { Entra, Hierba, Lienzo, Punto, Tuya, type DrawingProps } from './piezas.tsx';

interface Letter {
  x: number;
  y: number;
  w: number;
  h: number;
  rx: number;
}

/** The letters of the name, 4 apart (the first one, a capital, taller). */
const LETTERS = [10, 7, 12, 6, 9, 11].reduce<Letter[]>((out, w, k) => {
  const last = out.at(-1);
  const x = last ? last.x + last.w + 4 : 222;
  out.push({ x, y: k === 0 ? 139.5 : 142.5, w, h: k === 0 ? 11 : 8, rx: k === 0 ? 3.5 : 4 });
  return out;
}, []);

export function Nombre(props: DrawingProps) {
  return (
    <Lienzo id="nombre" w={360} h={270} {...props}>
      <Hierba wide />
      <Entra>
        <Punto cx={52} cy={48} r={3} o={0.7} beat={[7, -2]} />
        <Punto cx={300} cy={60} r={2.2} o={0.5} beat={[11, -6]} />
        <Punto cx={318} cy={196} r={3.4} o={0.8} beat={[9, -4]} />
        <Punto cx={72} cy={204} r={1.8} o={0.45} beat={[13, -8]} />
        <Punto cx={214} cy={36} r={1.6} o={0.45} beat={[5, -1]} />
      </Entra>
      <g className="dn-flota6">
        <Tuya x={124} y={158} />
        <Entra>
          <rect className="dn-placa" x="194" y="129" width="126" height="34" rx="17" />
          <rect className="dn-placa dn-placa-ok" x="194" y="129" width="126" height="34" rx="17" />
          <circle className="dn-nucleo" cx="210" cy="146" r="3.6" />
          {LETTERS.map(({ x, y, w, h, rx }, k) => (
            <rect key={k} className={`dn-tinta dn-cf dn-lt dn-lt-${k}`} x={x} y={y} width={w} height={h} rx={rx} />
          ))}
        </Entra>
      </g>
    </Lienzo>
  );
}
