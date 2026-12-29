// The round avatar of a sender: an initial on one of seven soft colours (`--nm-avatar-1` to `-7`, design/brand). Both
// come from the address alone, never from the name a mail gives itself, so an address always looks the same and nobody
// chooses how theirs looks. It is an ornament: the address is always written beside it.

/** How many colours there are. */
export const AVATAR_TONES = 7;

/** The colour of an address, from 1 to `AVATAR_TONES`: always the same, however it is capitalised. (FNV-1a: a small
 *  hash that spreads similar addresses over all the colours.) */
export function avatarTone(address: string): number {
  let hash = 0x811c9dc5;
  for (const char of address.trim().toLowerCase()) {
    hash = Math.imul(hash ^ (char.codePointAt(0) ?? 0), 0x01000193) >>> 0;
  }
  // The low bits of this hash are its weakest ones.
  return (((hash ^ (hash >>> 16)) >>> 0) % AVATAR_TONES) + 1;
}

/** The first letter or figure of an address, in capitals; nothing if it has none. */
export function avatarInitial(address: string): string {
  return address.match(/[\p{L}\p{N}]/u)?.[0].toUpperCase() ?? '';
}
