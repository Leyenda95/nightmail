// After restoring with the 24 words: the words bring back the addresses and the mail still waiting
// on the server, never the history. If the user had put a copy of it on the server (Settings, «Copia del historial»),
// it is offered here once the first fetch after the restore ends: the server is asked once, then, and not at every
// opening. It goes in the notice strip until it is taken or closed.
import { useEffect, useRef, useState } from 'react';
import { api } from '../api.ts';
import type { ProfileRestore } from '../bindings/ProfileRestore.ts';
import type { ServerCopy } from '../bindings/ServerCopy.ts';
import { Aviso } from '../components/Aviso.tsx';
import { formatDateTime } from '../format.ts';
import { t } from '../i18n/index.ts';
import { ErrorAviso } from './common.tsx';
import { useAction } from './useAction.ts';

/** `restore`: as `useRestore` reads it. `onOpen`: to Settings, where the copy is seen coming. */
export function ServerCopyOffer({ restore, onOpen }: { restore: ProfileRestore | null; onOpen: () => void }) {
  const [copy, setCopy] = useState<ServerCopy | null>(null);
  const { error, run } = useAction();
  /** The restore was seen going on in this session: its end is the moment to ask. */
  const restoring = useRef(false);
  useEffect(() => {
    if (restore === 'restoring') restoring.current = true;
    if (restore !== 'restored' || !restoring.current) return;
    restoring.current = false;
    let live = true;
    api.getServerCopy().then(
      (there) => live && setCopy(there.copy),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [restore]);
  if (copy === null) return null;
  const s = t().settings.copies;
  function bring() {
    void run(async () => {
      await api.downloadCopy();
      setCopy(null);
      onOpen();
    });
  }
  const actions = (
    <button type="button" className="button button-small button-outline-weak nm-btn" onClick={bring}>
      {s.offerBring}
    </button>
  );
  return (
    <Aviso tone="info" strip actions={actions} dismiss={{ label: s.offerDismiss, onDismiss: () => setCopy(null) }}>
      <p>{s.offer(formatDateTime(copy.since))}</p>
      <ErrorAviso message={error} />
    </Aviso>
  );
}
