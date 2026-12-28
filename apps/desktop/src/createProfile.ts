// Rules of the last step of creating a profile (`Create`, Welcome.tsx). Pure, so they can be tested with `node --test`.
import { refusesPassword } from './screens/password.ts';

/** Whether saving can be tried again with the same words and password: the core keeps the draft when writing fails
 *  (disk, memory). Not when the draft is gone (`notFound`), the profile already has its words, or the password itself is
 *  refused: those go back to the password. */
export function canSaveAgain(code: string | null): boolean {
  return code !== 'notFound' && code !== 'seedExists' && !refusesPassword(code);
}
