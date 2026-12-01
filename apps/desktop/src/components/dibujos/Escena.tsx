// Any drawing by its id (`dibujos.ts`), for the places where the step decides which one (each front-screen step, the
// empty inbox).
import type { DrawingId } from '../../dibujos.ts';
import { Arranque } from './Arranque.tsx';
import { Clave } from './Clave.tsx';
import { Elegir } from './Elegir.tsx';
import { Enviado } from './Enviado.tsx';
import { Frase } from './Frase.tsx';
import { Nombre } from './Nombre.tsx';
import type { DrawingProps } from './piezas.tsx';
import { Primera } from './Primera.tsx';
import { Recuperando } from './Recuperando.tsx';
import { Restaurar } from './Restaurar.tsx';
import { Vacia } from './Vacia.tsx';

const SCENES: Record<DrawingId, (props: DrawingProps) => React.JSX.Element> = {
  arranque: Arranque,
  elegir: Elegir,
  frase: Frase,
  restaurar: Restaurar,
  clave: Clave,
  nombre: Nombre,
  recuperando: Recuperando,
  primera: Primera,
  enviado: Enviado,
  vacia: Vacia,
};

export function Escena({ id, ...props }: DrawingProps & { id: DrawingId }) {
  const Scene = SCENES[id];
  return <Scene {...props} />;
}
