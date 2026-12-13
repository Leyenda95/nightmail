// Pure rules of the shielded payment (no DOM).
import type { BonoView } from './bindings/BonoView.ts';
import type { PlanView } from './bindings/PlanView.ts';
import type { WalletView } from './bindings/WalletView.ts';
import { t } from './i18n/index.ts';

const isUnits = (text: string): boolean => /^\d+$/.test(text);

/**
 * Why `price` CANNOT be paid with this wallet, or `null` if it can be attempted. Checked before confirming because
 * a failed attempt leaves the payment leaf claimed and blocks the simulated payment.
 */
export function cannotPay(price: string, wallet: WalletView): string | null {
  const words = t().status.payment;
  if (!isUnits(price) || !isUnits(wallet.token)) return words.unreadable;
  if (BigInt(wallet.token) < BigInt(price)) return words.insufficient(wallet.token, price, wallet.faucet);
  return null;
}

// Presentation of the "Plan y cartera" page. Labels only: it does not decide what can be paid.
export type PlanKind = 'none' | 'free' | 'paid';

/** The plan you have, counting only confirmed bonos (in the tree): a pending payment does not give quota yet. */
export function planKind(bonos: readonly Pick<BonoView, 'paid' | 'included'>[]): PlanKind {
  const confirmed = bonos.filter((b) => b.included);
  if (confirmed.length === 0) return 'none';
  return confirmed.some((b) => b.paid) ? 'paid' : 'free';
}

/** The bonos listed in "Tu plan": with a confirmed Night Plus bono the confirmed free ones are left out (the paid plan
 *  is the one in force) and of several confirmed Night Plus bonos only the latest one is listed (highest `n`, then
 *  highest `k`: the most recently bought, the one the user cares about). Pending ones always stay: they can still be cancelled. */
export function shownBonos<B extends Pick<BonoView, 'n' | 'k' | 'paid' | 'included'> & { expired?: boolean }>(all: readonly B[]): B[] {
  // An expired leaf already renewed (a later confirmed leaf of the same bono and plan is good) is history: left out.
  const renewed = (b: B) =>
    b.expired === true && all.some((o) => o.n === b.n && o.paid === b.paid && o.k > b.k && o.included && o.expired !== true);
  const bonos = all.filter((b) => !renewed(b));
  if (planKind(bonos) !== 'paid') return [...bonos];
  const confirmedPaid = bonos.filter((b) => b.paid && b.included);
  const latest = confirmedPaid.reduce((a, b) => (b.n > a.n || (b.n === a.n && b.k > a.k) ? b : a));
  return bonos.filter((b) => b === latest || !b.included);
}

/** What to renew, with its texts: the plan in force has expired (`PlanView.renew`). `null`: nothing to renew. */
export interface RenewalParts {
  readonly plan: 'free' | 'paid';
  /** "Tu plan gratis ha caducado." */
  readonly title: string;
  /** What still works and what does not. */
  readonly note: string;
  /** What to do, in the plan's own screen. */
  readonly how: string;
  /** The notice strip's button, which opens the plan's screen. */
  readonly open: string;
}

export function renewalParts(plan: Pick<PlanView, 'renew'> | null): RenewalParts | null {
  if (!plan?.renew) return null;
  const words = t().status.payment.renewal;
  const paid = plan.renew === 'paid';
  return { plan: plan.renew, title: words.title(paid), note: words.note, how: paid ? words.howPaid : words.howFree, open: words.open };
}

/** The wallet card's read button: "Actualizar" once a balance is shown; "Ver cartera" only when there is none and the
 *  background sync is not bringing one (it failed, or Midnight was not there when the profile opened); none while that
 *  sync runs (its progress is shown and its end fills in the balance). */
export function walletLoadButton(shown: boolean, syncing: boolean): 'refresh' | 'view' | null {
  if (shown) return 'refresh';
  return syncing ? null : 'view';
}

/** Title of the purchase card; `null` with the paid plan: buying another bono is folded away. */
export function offerTitle(kind: PlanKind, renew: PlanView['renew'] = null): string | null {
  if (renew) return t().status.payment.renewal.offer(renew === 'paid');
  if (kind === 'none') return t().status.payment.offerNone;
  return kind === 'free' ? t().status.payment.offerFree : null;
}

/** A bono row: kind, state (with its tone and icon: never colour alone), when it can be used and, if pending, how to abandon it. */
export interface BonoParts {
  /** The kind, as a code (not shown: the text is `title`). */
  readonly kind: 'de pago' | 'gratis';
  /** "Bono gratis" / "Bono Night Plus": without the internal counters (`n/k`), which go apart, for support. */
  readonly title: string;
  /** Only shown if there is something to know: a confirmed bono carries no label. */
  readonly state: string | null;
  readonly tone: 'exito' | 'atencion';
  readonly icon: 'checkmark-circle' | 'espera' | 'exclamation-circle';
  /** Text for screen readers only (the confirmed icon has no visible label). */
  readonly srOnly: string | null;
  /** Cancelling it: the button, and the title, text and "yes" of its confirmation dialog. */
  readonly abandon: {
    readonly button: string;
    /** What a screen reader says for the button: it starts with its text and says what is cancelled. */
    readonly label: string;
    readonly title: string;
    readonly note: string;
    readonly yes: string;
  } | null;
}

export function bonoParts(b: Pick<BonoView, 'paid' | 'included'> & { expired?: boolean }): BonoParts {
  const words = t().status.payment;
  const kind = b.paid ? 'de pago' : 'gratis';
  const title = words.bonoTitle(b.paid);
  // In the tree but past its period: said in words, never as confirmed.
  if (b.included && b.expired) return { kind, title, state: words.expired, tone: 'atencion', icon: 'exclamation-circle', srOnly: null, abandon: null };
  if (b.included) return { kind, title, state: null, tone: 'exito', icon: 'checkmark-circle', srOnly: words.confirmed, abandon: null };
  // A real button that says only "Cancelar". What is cancelled is said by the row (and the dialog).
  const dialog = b.paid ? words.cancelPaid : words.cancelFree;
  const abandon = { button: words.cancel, label: dialog.label(title), title: dialog.title, note: dialog.note, yes: dialog.yes };
  return { kind, title, state: words.pending, tone: 'atencion', icon: 'espera', srOnly: null, abandon };
}
