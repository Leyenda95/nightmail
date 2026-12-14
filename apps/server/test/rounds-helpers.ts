// With NIGHTMAIL_TEST_ROUNDS=on (`npm run test:rounds`) the delivery suites run again with what is
// received held for the round (mailbox/rounds.ts), to check that the limits and the
// answers stay the same. The tests' view of the store publishes what waits before reading it.
import { HeldMailboxes } from '../src/mailbox/rounds.ts';
import type { MailboxStore } from '../src/mailbox/store.ts';
import type { Database } from '../src/storage/db.ts';

export const ROUNDS = process.env['NIGHTMAIL_TEST_ROUNDS'] === 'on';

/** With ROUNDS: the store the API takes in through (held) and the tests' view of it (publishing first). */
export function intakeOf(db: Database, store: MailboxStore, nowMs: () => number): { intake: MailboxStore | HeldMailboxes; view: MailboxStore } {
  if (!ROUNDS) return { intake: store, view: store };
  const held = new HeldMailboxes(db, store);
  const view = new Proxy(store, {
    get(target, prop, receiver) {
      const value: unknown = Reflect.get(target, prop, receiver);
      if (typeof value !== 'function') return value;
      return (...args: unknown[]) => {
        held.flush(Math.floor(nowMs() / 1000));
        return (value as (...a: unknown[]) => unknown).apply(target, args);
      };
    },
  });
  return { intake: held, view };
}
