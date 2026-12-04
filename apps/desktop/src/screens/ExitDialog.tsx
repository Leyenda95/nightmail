// Asks before closing while the wallet is busy (`exitDeferred`), modelled on `AbandonAddressDialog`. "Seguir esperando"
// comes first (`Dialogo` focuses it) and, like Esc, only hides the question: the app still closes on its own when the
// operation finishes. "Cerrar" closes now (`confirm_exit`). The texts are in `exitAsk.ts`.
import type { BusyKind } from '../bindings/BusyKind.ts';
import { api } from '../api.ts';
import { Dialogo } from '../components/Dialogo.tsx';
import { exitAskTexts } from '../exitAsk.ts';

interface Props {
  busy: BusyKind;
  onStay: () => void;
}

export function ExitDialog({ busy, onStay }: Props) {
  const text = exitAskTexts(busy);
  // If the request does not reach the core, the question goes away and the app keeps waiting, as before.
  const close = () => void api.confirmExit().catch(onStay);
  const footer = (
    <>
      <button type="button" className="button button-medium button-solid-weak nm-btn" onClick={onStay}>
        {text.stay}
      </button>
      <button
        type="button"
        className={`button button-medium ${text.danger ? 'button-solid-danger' : 'button-solid-norm'} nm-btn`}
        onClick={close}
      >
        {text.close}
      </button>
    </>
  );
  return (
    <Dialogo title={text.title} size="s" footer={footer} onClose={onStay} described>
      {text.body.map((p) => (
        <p key={p}>{p}</p>
      ))}
    </Dialogo>
  );
}
