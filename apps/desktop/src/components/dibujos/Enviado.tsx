// 9. "De una ventana a otra": a message just sent. A point leaves the lit window at once, crosses the sky in an arc and
// almost fades half way (nobody can follow it), shows again on arriving (2.9 s, it was 3.75 s after waiting 0.75 s)
// and the other window lights with a ring. Once, 5 s (`SENT_DRAWING_MS`); then both windows stay lit.
import { useHalo } from './halo.ts';
import { Hierba, Lienzo, Punto, type DrawingProps } from './piezas.tsx';

export function Enviado(props: DrawingProps) {
  return (
    <Lienzo id="enviado" w={320} h={180} {...props}>
      <Casas />
      <Punto cx={150} cy={34} r={2} o={0.5} beat={[7, -2]} />
      <Punto cx={112} cy={84} r={2.6} o={0.6} beat={[11, -6]} />
      <Punto cx={196} cy={62} r={1.8} o={0.45} beat={[9, -4]} />
      <Punto cx={214} cy={128} r={2.2} o={0.55} beat={[13, -8]} />
      <g className="dn-vx">
        <g className="dn-vy">
          <g className="dn-cf dn-vs">
            <Punto cx={48} cy={133} r={4} rh={20} />
          </g>
        </g>
      </g>
      <Hierba wide={false} />
    </Lienzo>
  );
}

/** The two little houses: the sender's window lit from the start, the other dark until the point arrives. */
function Casas() {
  const halo = useHalo();
  return (
    <>
      <path className="dn-muro dn-tejado" d="M19 113 48 93 77 113z" />
      <rect className="dn-muro" x="24" y="110" width="48" height="74" rx="3" />
      <path className="dn-muro dn-tejado" d="M245 95 273 76 301 95z" />
      <rect className="dn-muro" x="250" y="92" width="46" height="92" rx="3" />
      <g className="dn-cf dn-late" style={{ animationDuration: '5s' }}>
        <circle cx="48" cy="133" r="26" fill={halo} />
      </g>
      <rect className="dn-vent-on" x="40" y="124" width="16" height="18" rx="3" />
      <path className="dn-cruz" d="M48 124v18M40 133h16" />
      <rect className="dn-vent-off" x="265" y="106" width="16" height="18" rx="3" />
      <g className="dn-llega">
        <circle cx="273" cy="115" r="26" fill={halo} />
        <rect className="dn-vent-on" x="265" y="106" width="16" height="18" rx="3" />
      </g>
      <path className="dn-cruz" d="M273 106v18M265 115h16" />
      <circle className="dn-anillo dn-an-l" cx="273" cy="115" r="9" />
    </>
  );
}
