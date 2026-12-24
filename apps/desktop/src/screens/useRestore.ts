// Whether the open profile was restored with its 24 words, and whether its mailboxes are still being fetched for the
// first time after it (`profile_restored`): the lists then say «Restaurando…» instead of looking empty. Asked again
// when `reloadKey` changes and, while it is restoring, every few seconds (the core says nothing when it ends).
import { useEffect, useState } from 'react';
import { api } from '../api.ts';
import type { ProfileRestore } from '../bindings/ProfileRestore.ts';

/** How often it asks again while restoring. */
const RESTORING_POLL_MS = 5000;

/** `null` until the first answer (or if it cannot be read). */
export function useRestore(reloadKey: number): ProfileRestore | null {
  const [restore, setRestore] = useState<ProfileRestore | null>(null);
  const [tick, setTick] = useState(0);
  useEffect(() => {
    let live = true;
    api.profileRestored().then(
      (read) => live && setRestore(read),
      () => {},
    );
    return () => {
      live = false;
    };
  }, [reloadKey, tick]);
  useEffect(() => {
    if (restore !== 'restoring') return;
    const timer = window.setTimeout(() => setTick((n) => n + 1), RESTORING_POLL_MS);
    return () => window.clearTimeout(timer);
  }, [restore, tick]);
  return restore;
}
