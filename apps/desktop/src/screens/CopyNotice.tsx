// Reminder to make a copy of the history: there is mail here and no copy of the last 30 days. It
// goes in the notice strip. At most once a month: the core counts the month from when it was shown (the first one, after
// 30 days of use), so it is marked as soon as it shows; it stays until closed or until a copy is made. Texts:
// `copyReminder`.
import { useEffect, useRef, useState } from 'react';
import { api } from '../api.ts';
import { Aviso } from '../components/Aviso.tsx';
import { t } from '../i18n/index.ts';
import { copyReminder } from './devices.ts';

/** `reloadKey`: rises when there may be new mail: it asks again. `hidden`: in the section of Settings whose card says it itself. */
export function CopyNotice({ reloadKey, hidden, onOpen }: { reloadKey: number; hidden: boolean; onOpen: () => void }) {
  const [reminder, setReminder] = useState<string | null>(null);
  /** When it was shown (Unix seconds): a copy made after it takes it away. */
  const shownAt = useRef<number | null>(null);
  useEffect(() => {
    let live = true;
    api.getCopies().then(
      (read) => {
        if (!live) return;
        const text = copyReminder(read);
        if (text !== null && !hidden) {
          shownAt.current = Math.floor(Date.now() / 1000);
          setReminder(text);
          // Shown: not again for a month. If it does not reach the core, a later read shows it again.
          api.dismissCopyReminder().catch(() => {});
        } else if (shownAt.current !== null && read.lastCopy !== null && read.lastCopy.at >= shownAt.current) {
          shownAt.current = null;
          setReminder(null);
        }
      },
      () => {},
    );
    return () => {
      live = false;
    };
  }, [reloadKey, hidden]);
  if (reminder === null || hidden) return null;
  const s = t().settings.copies;
  function dismiss() {
    shownAt.current = null;
    setReminder(null);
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
