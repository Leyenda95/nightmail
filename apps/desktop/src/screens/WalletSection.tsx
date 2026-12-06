// Payment wallet: the embedded wallet used to pay the plan in the shielded token (and its faucet on test networks).
// It holds only that token: the fees are paid by our sponsor, so there is no NIGHT or DUST to show or receive.
// It only changes how things look: while the plan uses it, its buttons stay disabled.
import { useEffect, useEffectEvent, useRef, useState } from 'react';
import { api, nextOp } from '../api.ts';
import type { Progress } from '../bindings/Progress.ts';
import type { WalletView } from '../bindings/WalletView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { Cifra } from '../components/Cifra.tsx';
import { Icon } from '../components/Icon.tsx';
import { Progreso } from '../components/Progreso.tsx';
import { refusedPaymentText } from '../errors.ts';
import { useMidnightGate, type Needs } from '../health.ts';
import { walletLoadButton } from '../payment.ts';
import { progressParts } from '../progress.ts';
import { t } from '../i18n/index.ts';
import type { CoreEvents } from '../useCoreEvents.ts';
import { BackgroundWalletSync, ErrorAviso, MidnightWaiting } from './common.tsx';
import { useAction, type Explain } from './useAction.ts';

const MEDIUM = 'button button-medium button-outline-weak nm-btn';

/** `hidden`: the page is not in view, so a new balance is shown at once instead of counting (`Cifra`). */
function WalletDetails({ wallet, hidden }: { wallet: WalletView; hidden: boolean }) {
  return (
    <dl className="nm-datos">
      <dt>{t().screensPlan.wallet.tokenName}</dt>
      <dd className="text-monospace">
        <Cifra value={wallet.token} format={(units) => t().screensPlan.plan.amount(units)} still={hidden} />
      </dd>
    </dl>
  );
}

interface ButtonsProps {
  wallet: WalletView | null;
  disabled: boolean;
  /** The background sync is running: its end shows the balance by itself. */
  syncing: boolean;
  onLoad: () => void;
  onFaucet: () => void;
}

/** "Actualizar" and, on test networks, the faucet. "Ver cartera" only when there is no balance and the background sync
 *  is not bringing one (it failed, or Midnight was not there when the profile opened). */
function WalletButtons({ wallet, disabled, syncing, onLoad, onFaucet }: ButtonsProps) {
  const faucet = wallet?.faucet ?? false;
  const load = walletLoadButton(wallet !== null, syncing);
  if (!load && !faucet) return null;
  return (
    <>
      <div className="nm-fila">
        {load && (
          <button type="button" className={MEDIUM} disabled={disabled} onClick={onLoad}>
            <Icon name={load === 'refresh' ? 'arrows-rotate' : 'wallet'} className="nm-ic" />
            {load === 'refresh' ? t().screensPlan.wallet.refresh : t().screensPlan.wallet.view}
          </button>
        )}
        {faucet && (
          <button type="button" className={MEDIUM} disabled={disabled} onClick={onFaucet}>
            {t().screensPlan.wallet.requestToken}
          </button>
        )}
      </div>
      {faucet && (
        <p className="nm-pista">{t().screensPlan.wallet.tokenNote}</p>
      )}
    </>
  );
}

/** The real stage; before the first, the wallet is being opened. */
function walletProgress(stage: Progress | undefined): { stage: string; note: string | null } {
  return stage ? progressParts(stage) : { stage: t().screensPlan.wallet.opening, note: t().screensPlan.wallet.openingNote };
}

interface Props {
  events: CoreEvents;
  /** Rises when the plan has paid (or tried to): the balance shown is no longer valid. */
  reloadKey: number;
  /** The page is not in view: a stale wallet is re-read on returning to it, not in the background. */
  hidden: boolean;
  /** The plan is using the wallet or the bono lock. */
  otherBusy: boolean;
  onBusy: (busy: boolean) => void;
}

export function WalletSection({ events, reloadKey, hidden, otherBusy, onBusy }: Props) {
  const [wallet, setWallet] = useState<WalletView | null>(null);
  const [shownFor, setShownFor] = useState(reloadKey);
  const [op, setOp] = useState<number | null>(null);
  // Only that it was requested is stored: the text is translated when painting (the language changes while the app is open).
  const [faucetDone, setFaucetDone] = useState(false);
  const { busy, error, code, run, setError } = useAction(onBusy);
  const midnight = useMidnightGate();
  const disabled = busy || otherBusy;
  // If during the check the plan section takes the wallet, nothing starts here.
  const otherBusyNow = useRef(otherBusy);
  useEffect(() => {
    otherBusyNow.current = otherBusy;
  }, [otherBusy]);

  async function canStart(needs: Needs): Promise<boolean> {
    if (disabled || midnight.checking) return false;
    setFaucetDone(false);
    const ok = await midnight.gate(needs);
    if (!ok) setError(null);
    return ok && !otherBusyNow.current;
  }

  // After a payment the balance shown is no longer valid. If the wallet was open, it stays open and is re-read by itself
  // (as on pressing "Actualizar") as soon as the plan releases it. If it cannot be read, it is hidden until looked at again.
  const [stale, setStale] = useState(false);
  if (shownFor !== reloadKey) {
    setShownFor(reloadKey);
    if (wallet) setStale(true);
  }

  // The balance the background sync read when it finished: shown by itself, with no button. If the wallet is in use
  // right now that balance may already be old, so it is re-read (as with "Actualizar") once it is released.
  const [adopted, setAdopted] = useState<WalletView | null>(null);
  if (events.walletRead !== adopted) {
    setAdopted(events.walletRead);
    if (events.walletRead) {
      if (disabled) setStale(true);
      else setWallet(events.walletRead);
    }
  }

  async function tracked<T>(action: (op: number) => Promise<T>, explain?: Explain): Promise<T | undefined> {
    const myOp = nextOp();
    setOp(myOp);
    return run(() => action(myOp), explain);
  }

  async function readWallet() {
    const w = await tracked((o) => api.walletInfo(o));
    if (w) setWallet(w);
  }

  async function refresh() {
    setStale(false);
    if (!(await canStart('red'))) {
      // If the plan took the wallet again during the check, it retries when it releases it.
      if (otherBusyNow.current) setStale(true);
      else setWallet(null);
      return;
    }
    const fresh = await tracked((o) => api.walletInfo(o));
    setWallet(fresh ?? null);
  }

  const refreshNow = useEffectEvent(() => void refresh());
  useEffect(() => {
    // oxlint-disable-next-line react/set-state-in-effect -- reads from the backend (external system), like the plan load; the only synchronous part is useAction's busy flag and lowering `stale`, which is intended.
    if (stale && !hidden && !disabled && !midnight.checking) refreshNow();
  }, [stale, hidden, disabled, midnight.checking]);

  // Before starting it is checked that Midnight answers: without a network, the wallet would wait without saying anything.
  async function load() {
    if (await canStart('red')) await readWallet();
  }

  async function faucet() {
    if (!(await canStart('pruebas'))) return;
    const ok = await tracked(async (o) => {
      await api.faucet(o);
      return true;
    }, refusedPaymentText('tokens'));
    if (ok) {
      await readWallet();
      setFaucetDone(true);
    }
  }

  const shown = walletProgress(op !== null ? events.progress[op] : undefined);
  return (
    <section className="nm-tarjeta">
      <h2 className="nm-tarjeta__titulo">{t().screensPlan.wallet.title}</h2>
      <p className="nm-suave">{t().screensPlan.wallet.intro}</p>
      {wallet && <WalletDetails wallet={wallet} hidden={hidden} />}
      {otherBusy && !busy && <p className="nm-pista">{t().screensPlan.wallet.waitForPlan}</p>}
      {/* The background sync only while neither card runs an operation (the plan's would show its own sync). */}
      {busy ? (
        <Progreso stage={shown.stage} note={shown.note ?? undefined} />
      ) : (
        !otherBusy && <BackgroundWalletSync sync={events.walletSync} />
      )}
      <MidnightWaiting show={busy && midnight.waiting} />
      <WalletButtons wallet={wallet} disabled={disabled} syncing={events.walletSync !== null} onLoad={load} onFaucet={faucet} />
      {faucetDone && (
        <Aviso tone="info">
          <p>{t().screensPlan.wallet.faucetDone}</p>
        </Aviso>
      )}
      <ErrorAviso message={midnight.blocker} tone="atencion" />
      <ErrorAviso message={error} code={code} />
    </section>
  );
}
