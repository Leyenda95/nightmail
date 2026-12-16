// Reminder to make a copy of the history: there is mail here and no copy of the last 30 days. It
// goes in the notice strip; closed, it comes back after 30 more days (the core keeps when). Texts: `copyReminder`.
import { useEffect, useState } from 'react';
import { api } from '../api.ts';
import type { CopiesView } from '../bindings/CopiesView.ts';
import { Aviso } from '../components/Aviso.tsx';
import { t } from '../i18n/index.ts';
import { copyReminder } from './devices.ts';

/** `reloadKey`: rises when there may be new mail: it asks again. `hidden`: in Settings, whose card says it itself. */
export function CopyNotice({ reloadKey, hidden, onOpen }: { reloadKey: number; hidden: boolean; onOpen: () => void }) {
  const [copies, setCopies] = useState<CopiesView | null>(null);
  useEffect(() => {
    let live = true;
    api.getCopies().then(
      (read) => live && setCopies(read),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [reloadKey, hidden]);
  const reminder = copyReminder(copies);
  if (reminder === null || hidden) return null;
  const s = t().settings.copies;
  function dismiss() {
    setCopies(null);
    // If it does not reach the core, the next read shows it again.
    api.dismissCopyReminder().catch(() => {});
  }
  const actions = (
    <button type="button" className="button button-small button-outline-weak nm-btn" onClick={onOpen}>
      {s.remindOpen}
    </button>
  );
  return (
    <Aviso tone="atencion" strip actions={actions} dismiss={{ label: s.remindDismiss, onDismiss: dismiss }}>
      <p>{reminder}</p>
    </Aviso>
  );
}
