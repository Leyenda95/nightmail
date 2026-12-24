// The pairing on the device that has the mail: a new device of the profile asked for the history
// and this one answered by itself, so its user never pressed anything. Wherever the user is, a dialog shows the code to
// compare with the new device's screen, and then how the history goes up. It appears once there is a code: an answer
// that ends before (the new device took another one's, or gave up) is never shown. The core says when something
// changed (`pairing` events); while the dialog is open it is read every second as well, for the progress. The device
// that asked sees its side in Settings (DevicesCard.tsx).
import { useCallback, useEffect, useState } from 'react';
import { api } from '../api.ts';
import type { CopiesView } from '../bindings/CopiesView.ts';
import type { PairingView } from '../bindings/PairingView.ts';
import { Dialogo } from '../components/Dialogo.tsx';
import { t } from '../i18n/index.ts';
import { ErrorAviso } from './common.tsx';
import { type Act, PairingState } from './DevicesCard.tsx';
import { copyRunLine, pairingLine } from './devices.ts';
import { useAction } from './useAction.ts';

const POLL_MS = 1000;

/** `tick`: rises with each `pairing` event. */
export function PairingDialog({ tick }: { tick: number }) {
  const [pairing, setPairing] = useState<PairingView | null>(null);
  const [copies, setCopies] = useState<CopiesView | null>(null);
  const { error, run } = useAction();
  const read = useCallback(async () => {
    const [devices, read] = await Promise.all([api.getDevices(), api.getCopies()]);
    setPairing(devices.pairing?.role === 'old' ? devices.pairing : null);
    setCopies(read);
  }, []);
  useEffect(() => {
    // Not on mounting: a pairing lives only in an unlocked session, and reading the devices also makes the core watch
    // the channel for a while (`get_devices`).
    if (tick > 0) read().catch(() => {});
  }, [tick, read]);
  const open = pairing !== null;
  useEffect(() => {
    if (!open) return;
    const timer = window.setInterval(() => void read().catch(() => {}), POLL_MS);
    return () => window.clearInterval(timer);
  }, [open, read]);
  if (pairing === null) return null;
  const s = t().settings.devices.pair;
  const act: Act = (fn) => {
    void run(async () => {
      await fn();
      await read();
    });
  };
  const running = copies?.running ?? null;
  const own = running !== null && running.task === 'pairSend' ? copyRunLine(running) : null;
  // Closing it while comparing says they differ; once the history goes, it cancels; once over, it only closes.
  const close = () => act(api.cancelPairing);
  return (
    <Dialogo title={s.dialogTitle} size="s" footer={null} onClose={close} described>
      {pairing.phase === 'compare' && <p>{s.dialogText}</p>}
      <PairingState pairing={pairing} line={pairingLine(pairing)} own={own} last={copies?.last ?? null} onAct={act} />
      <ErrorAviso message={error} />
    </Dialogo>
  );
}
