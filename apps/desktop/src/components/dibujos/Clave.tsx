// 5. "A cubierto entre la hierba": the unlock screen. Yours rests behind tall grass that covers it without closing it in
// (tapered blades, never bars). Six password dots are typed above; with the sixth the grass parts and yours rises into
// view, then the grass closes again. Loop of 10 s that starts with the sixth dot, so the first rise is at once: it
// starts at 0.05 s and is up at 0.65 s (it used to wait 4.25 s and take 1.5 s). If yours arrives flying from the
// picture before (`lanternGlide.ts`), it flies into the grass and lands hidden: the loop starts 7 s in, the dots are
// typed again and with the sixth it rises as always.
import { Entra, Hierba, Lienzo, Punto, Tuya, type DrawingProps } from './piezas.tsx';

const DOTS = [0, 1, 2, 3, 4, 5];

export function Clave(props: DrawingProps) {
  return (
    <Lienzo id="clave" w={360} h={270} {...props}>
      <Hierba wide />
      <Entra>
        <Punto cx={44} cy={60} r={2.6} o={0.65} beat={[7, -2]} />
        <Punto cx={318} cy={52} r={2} o={0.5} beat={[11, -6]} />
        <Punto cx={300} cy={170} r={3} o={0.7} beat={[9, -4]} />
        <Punto cx={66} cy={180} r={1.8} o={0.45} beat={[13, -8]} />
        <rect className="dn-campo" x="117" y="40" width="126" height="30" rx="15" />
        <rect className="dn-campo dn-campo-ok" x="117" y="40" width="126" height="30" rx="15" />
        {DOTS.map((k) => (
          <circle key={k} className={`dn-tinta dn-cf dn-pt dn-pt-${k}`} cx={142.5 + 15 * k} cy={55} r={3.4} />
        ))}
      </Entra>
      {/* Yours, outside the scene's fade (it may arrive flying, `lanternGlide.ts`): up, above the tufts, is y 162. */}
      <g className="dn-asoma">
        <Tuya x={180} y={162} />
      </g>
      {/* The two tufts, each a back and a front row of blades, that part around yours. */}
      <g className="dn-cort-i">
        <path
          className="dn-mata-2"
          d="M133 270Q129.5 210 123 150Q133.3 210 141 270ZM153 270Q152 198 153 126Q158.8 198 161 270ZM170 270Q170.75 208 177 146Q179.65 208 178 270Z"
        />
        <path
          className="dn-mata"
          d="M127.5 270Q124.5 219 120 168Q129.9 219 136.5 270ZM137 270Q135.75 201 137 132Q144.25 201 147 270ZM147.5 270Q145.25 210 143 150Q151.55 210 156.5 270ZM156 270Q155.5 191 159 112Q164.9 191 166 270ZM165.5 270Q164 204 164 138Q171.2 204 174.5 270ZM173 270Q173.25 196 179 122Q183.55 196 183 270Z"
        />
      </g>
      <g className="dn-cort-d">
        <path
          className="dn-mata-2"
          d="M187 270Q189 208 199 146Q199.4 208 195 270ZM206 270Q206.5 201 212 132Q215.1 201 214 270ZM224 270Q228 213 244 156Q240.8 213 232 270Z"
        />
        <path
          className="dn-mata"
          d="M182 270Q182.75 200 190 130Q193.65 200 192 270ZM191 270Q190.25 192 193 114Q199.35 192 201 270ZM200.5 270Q201.75 206 210 142Q212.25 206 209.5 270ZM209 270Q211.25 195 223 120Q223.95 195 219 270ZM218.5 270Q220.25 212 230 154Q231.35 212 227.5 270ZM228 270Q231.5 220 246 170Q243.7 220 236 270Z"
        />
      </g>
    </Lienzo>
  );
}
