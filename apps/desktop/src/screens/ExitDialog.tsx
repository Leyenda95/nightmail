// Asks before closing (`exitDeferred`), modelled on `AbandonAddressDialog`. The harmless control comes first
// (`Dialogo` focuses it) and, like Esc, only hides the question: with the wallet busy, the button "Seguir esperando"
// (the app still closes on its own when the operation finishes); with something not gone out yet, the X in the corner
// (the app stays open and the mail goes at its pace). "Cerrar" closes now (`confirm_exit`; what has not gone out goes
// at the next opening). With something not gone out yet, «Enviar ahora y cerrar» sends it at once and the app closes
// when it has gone (`send_now_and_exit`): it goes first, on the left, and the two are centred together. Neither is the
// main button: sending now gives up the wait for a turn, so both weigh the same and the body says what
// sending now costs. The texts are in `exitAsk.ts`.
import type { BusyKind } from '../bindings/BusyKind.ts';
import { api } from '../api.ts';
import { Dialogo } from '../components/Dialogo.tsx';
import { exitAskTexts } from '../exitAsk.ts';

interface Props {
  busy: BusyKind;
  onStay: () => void;
  /** «Enviar ahora y cerrar» was pressed: the strip says the app closes on its own. */
  onSendNow: () => void;
  /** «Enviar ahora y cerrar» did not reach the core: the question and that strip go, the app stays open. */
  onSendFailed: () => void;
}

export function ExitDialog({ busy, onStay, onSendNow, onSendFailed }: Props) {
  const text = exitAskTexts(busy);
  // If the request does not reach the core, the question goes away and the app stays as it was.
  const close = () => void api.confirmExit().catch(onStay);
  const sendNow = () => {
    onSendNow();
    void api.sendNowAndExit().catch(onSendFailed);
  };
  // With something not gone out yet: «Enviar ahora y cerrar» on the left and «Cerrar sin enviar» on the right, side by
  // side in the middle of the footer (only in this dialog), with the same weight.
  const footer = text.sendNow ? (
    <div className="nm-dialogo__pie-centro">
      <button type="button" className="button button-medium button-outline-weak nm-btn" onClick={sendNow}>
        {text.sendNow}
      </button>
      <button type="button" className="button button-medium button-outline-weak nm-btn" onClick={close}>
        {text.close}
      </button>
    </div>
  ) : (
    <>
      {text.stay && (
        <button type="button" className="button button-medium button-solid-weak nm-btn" onClick={onStay}>
          {text.stay}
        </button>
      )}
      <button type="button" className={`button button-medium ${text.danger ? 'button-solid-danger' : 'button-solid-norm'} nm-btn`} onClick={close}>
        {text.close}
      </button>
    </>
  );
  return (
    <Dialogo title={text.title} size="s" footer={footer} onClose={onStay} closeLabel={text.keepOpen} described>
      {text.body.map((p) => (
        <p key={p}>{p}</p>
      ))}
    </Dialogo>
  );
}
