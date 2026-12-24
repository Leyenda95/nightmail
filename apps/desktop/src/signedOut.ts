// Another device of the profile signed this one out («Cerrar sesión» there, `signedOut` event): the core removes the
// open profile from this computer (`leave_signed_out`) and the whole UI starts again, from the profile list or the
// welcome screen, as if it had never been here. One line says why (`takeSignedOutNotice`), without the profile's name.
import { api } from './api.ts';
import type { DeleteOutcome } from './bindings/DeleteOutcome.ts';
import { profileOpened } from './profileSwitch.ts';

/** What the root is told once the core answers: `null` when nothing opened in its place (refused, or not reached). */
export function afterLeaving(outcome: DeleteOutcome | null): { opened: boolean; error: unknown } {
  if (outcome?.kind !== 'switched') return { opened: false, error: null };
  return { opened: true, error: outcome.error };
}

let leaving: Promise<void> | null = null;
let notice = false;

/** Read once, by the next screens after leaving: whether to say «Tu sesión se ha cerrado desde otro dispositivo.» */
export function takeSignedOutNotice(): boolean {
  const shown = notice;
  notice = false;
  return shown;
}

/** Asks once at a time: the event may come again from a session that opens before the first answer. */
export function leaveSignedOut(leave: () => Promise<DeleteOutcome> = api.leaveSignedOut, opened: (error: unknown) => void = profileOpened): Promise<void> {
  leaving ??= leave()
    .then(
      (outcome) => afterLeaving(outcome),
      () => afterLeaving(null),
    )
    .then((next) => {
      if (!next.opened) return;
      // Only once the profile is gone: a deletion that failed opens the same profile again, with its own error.
      notice = next.error === null;
      opened(next.error);
    })
    .finally(() => {
      leaving = null;
    });
  return leaving;
}
