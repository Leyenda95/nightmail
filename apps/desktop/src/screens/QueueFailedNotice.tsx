// Notice about mail that waited for its turn («Casilleros privados» on) and could not go: the form closed minutes ago,
// so without it the failure would only show in "Enviados". One for all of them, in the notice strip, over any view. It
// stays, also after a lock or a restart, until the user goes to see them or closes it (the core keeps which ones). It
// names no recipient and no subject. Rules: `queueFailedNotice` (notices.ts).
import { useEffect, useState } from 'react';
import { api } from '../api.ts';
import { Aviso } from '../components/Aviso.tsx';
import { t } from '../i18n/index.ts';
import { queueFailedNotice } from '../notices.ts';

interface Props {
  /** Rises when the state of a sent message may have changed (a sync round, a delivery of the queue): it reads again. */
  reloadKey: number;
  /** The message in view in "Enviados", which says by itself what happened to it; `null` in any other view. */
  openId: number | null;
  /** Shows that message in "Enviados", or with `null` the list. */
  onOpen: (id: number | null) => void;
}

export function QueueFailedNotice({ reloadKey, openId, onOpen }: Props) {
  const [failed, setFailed] = useState<number[]>([]);
  useEffect(() => {
    let live = true;
    api.listQueueFailures().then(
      (ids) => live && setFailed(ids),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [reloadKey]);
  const inView = openId !== null && failed.includes(openId);
  useEffect(() => {
    if (inView && openId !== null) api.dismissQueueFailures([openId]).catch(() => {});
  }, [inView, openId]);
  const notice = queueFailedNotice(failed, openId);
  if (!notice) return null;
  const { ids, openable } = notice;
  const words = t().screensMail.queueFailed;
  function dismiss() {
    setFailed([]);
    // Only what was shown. If it does not reach the core, the next read shows it again.
    api.dismissQueueFailures(ids).catch(() => {});
  }
  function open() {
    dismiss();
    onOpen(openable);
  }
  const actions = (
    <button type="button" className="button button-small button-outline-weak nm-btn" onClick={open}>
      {words.open}
    </button>
  );
  return (
    <Aviso tone="error" strip actions={actions} dismiss={{ label: words.dismiss, onDismiss: dismiss }}>
      <p>
        <strong>{notice.title}</strong> {words.next}
      </p>
    </Aviso>
  );
}
