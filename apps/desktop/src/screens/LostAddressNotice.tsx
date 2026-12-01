// Notice about addresses that were shown as created and that Midnight never confirmed: the core removed them from the
// list and, unless their slot was spent by someone else, creates them again on its own (they show in "En proceso"
// meanwhile). It goes in the notice strip and stays, also after a restart, until the user closes it. Texts and their
// rules: `lostNotice` (notices.ts).
import { useEffect, useState } from 'react';
import { api } from '../api.ts';
import type { LostAddressView } from '../bindings/LostAddressView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { t } from '../i18n/index.ts';
import { lostNotice } from '../notices.ts';

/** `reloadKey`: rises when the address list may have changed (`addressesChanged`, a sync round): it reads it again. */
export function LostAddressNotice({ reloadKey }: { reloadKey: number }) {
  const [lost, setLost] = useState<LostAddressView[]>([]);
  useEffect(() => {
    let live = true;
    api
      .listLostAddresses()
      .then((list) => {
        if (live) setLost(list);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [reloadKey]);
  const notice = lostNotice(lost);
  if (!notice) return null;
  const { ids } = notice;
  function dismiss() {
    setLost([]);
    // Only what was shown: one lost meanwhile keeps its notice. If it does not reach the core, the next read shows
    // them again.
    api.dismissLostAddresses(ids).catch(() => {});
  }
  return (
    <Aviso tone="atencion" strip dismiss={{ label: t().status.notices.lost.dismiss, onDismiss: dismiss }}>
      <p>
        <strong>{notice.title}</strong> {notice.cause}
      </p>
      {notice.groups.map((g) => (
        <div key={g.key}>
          <ul>
            {g.addresses.map((display, i) => (
              <li key={`${i}-${display}`}>
                <span className="text-monospace">{display}</span>
              </li>
            ))}
          </ul>
          <p>{g.next}</p>
        </div>
      ))}
    </Aviso>
  );
}
