// Notice while the operator sends the mail of the conversations to the recipients' mailboxes (`mail::detour` in the
// core): one sentence in the notice strip, over any view, with nothing to press. It goes away by itself when it ends.
import { useEffect, useState } from 'react';
import { api } from '../api.ts';
import { Aviso } from '../components/Aviso.tsx';
import { t } from '../i18n/index.ts';

/** It ends by the clock too, with no event: asked again this often (a call to the core, nothing goes out). */
const EVERY_MS = 60_000;

/** `reloadKey` rises with each sync round. */
export function DetourNotice({ reloadKey }: { reloadKey: number }) {
  const [on, setOn] = useState(false);
  useEffect(() => {
    let live = true;
    const ask = () =>
      api.mailDetoured().then(
        (now) => live && setOn(now),
        () => {},
      );
    void ask();
    const timer = setInterval(ask, EVERY_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [reloadKey]);
  if (!on) return null;
  return (
    <Aviso tone="info" strip>
      <p>{t().screensMail.detour}</p>
    </Aviso>
  );
}
