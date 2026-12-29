// Round avatar with the initial of an address (`avatar.ts`), before a row of the list and in the reader's header.
// Decorative: the address is always written beside it.
import { avatarInitial, avatarTone } from '../avatar.ts';
import { classes } from '../pieces.ts';

/** `address`: whose it is; `undefined` (a mail with no recipient) leaves it empty. `large`, the reader's. */
export function Avatar({ address = '', large = false }: { address?: string; large?: boolean }) {
  return (
    <span className={classes('nm-avatar', `nm-avatar--${avatarTone(address)}`, large && 'nm-avatar--l')} aria-hidden="true">
      {avatarInitial(address)}
    </span>
  );
}
