// Security notice about addresses whose keys do not add up: the registry data that
// reached the app contradicts what it had seen before (other keys for an address, or an address gone), or the mail
// server sealed mail for one of our mailboxes with a key that is not its own. The core already refused the data; this
// tells the user, in the notice strip, and stays (also after a restart) until closed. There is deliberately no button
// to accept the new keys. Texts and their rules: `keyAlarmNotice` (notices.ts).
import { useEffect, useState } from 'react';
import { api } from '../api.ts';
import type { KeyAlarmView } from '../bindings/KeyAlarmView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { t } from '../i18n/index.ts';
import { keyAlarmNotice } from '../notices.ts';

/** `reloadKey`: rises with each `keyAlarm` event and each sync round: it reads the alarms again. */
export function KeyAlarmNotice({ reloadKey }: { reloadKey: number }) {
  const [alarms, setAlarms] = useState<KeyAlarmView[]>([]);
  useEffect(() => {
    let live = true;
    api
      .listKeyAlarms()
      .then((list) => {
        if (live) setAlarms(list);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [reloadKey]);
  const notice = keyAlarmNotice(alarms);
  if (!notice) return null;
  const { ids } = notice;
  function dismiss() {
    setAlarms([]);
    // Only what was shown: an alarm raised meanwhile keeps its notice.
    api.dismissKeyAlarms(ids).catch(() => {});
  }
  const words = t().status.notices.keyAlarm;
  return (
    <Aviso tone="error" strip dismiss={{ label: words.dismiss, onDismiss: dismiss }}>
      <p>
        <strong>{notice.title}</strong>
      </p>
      {notice.registry && (
        <>
          <p>{notice.registry.cause}</p>
          <p className="nm-suave">{notice.registry.safe}</p>
        </>
      )}
      {notice.serverSeal && <p>{notice.serverSeal}</p>}
      {notice.serverAuth && <p>{notice.serverAuth}</p>}
      {notice.groups.map((g) => (
        <div key={g.key}>
          <p>{g.heading}</p>
          <ul>
            {g.addresses.map((a, i) => (
              <li key={`${i}-${a.display}`}>
                <span className="text-monospace">{a.display}</span>
                {a.own && <> ({words.own})</>}
              </li>
            ))}
            {g.others && <li>{g.others}</li>}
          </ul>
        </div>
      ))}
      <p>{notice.next}</p>
    </Aviso>
  );
}
