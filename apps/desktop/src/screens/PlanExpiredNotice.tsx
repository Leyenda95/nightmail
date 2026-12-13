// Notice that the plan in force has expired (its bono's period ran out), in the strip above the panels: what still
// works, and a button that opens "Plan y cartera", where it is renewed (the plan asked for again: the core requests
// the same bono's next leaf). Not shown on the plan's own screen, which says it itself. Texts: `renewalParts`.
import { useEffect, useState } from 'react';
import { api } from '../api.ts';
import type { PlanView } from '../bindings/PlanView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { renewalParts } from '../payment.ts';

/** `reloadKey`: rises when the plan may have changed (a sync round, a payment): it reads the plan again. */
export function PlanExpiredNotice({ reloadKey, hidden, onPlan }: { reloadKey: number; hidden: boolean; onPlan: () => void }) {
  const [plan, setPlan] = useState<PlanView | null>(null);
  useEffect(() => {
    let live = true;
    api
      .getPlan()
      .then((read) => {
        if (live) setPlan(read);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [reloadKey]);
  const renewal = renewalParts(plan);
  if (!renewal || hidden) return null;
  const actions = (
    <button type="button" className="button button-small button-outline-weak nm-btn" onClick={onPlan}>
      {renewal.open}
    </button>
  );
  return (
    <Aviso tone="atencion" strip actions={actions}>
      <p>
        <strong>{renewal.title}</strong> {renewal.note}
      </p>
    </Aviso>
  );
}
