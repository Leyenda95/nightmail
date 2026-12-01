// Pure rules of the sender seal: which mark a received message carries. The seal only comes from `senderVerified`
// (the signature was checked against the registry), never from `e2e` alone. SMTP mail (not e2e) carries none.
// No React or DOM, so it can be tested with `node --test`.

/**
 * `verified`: sealed end to end and sender checked. `checking`: sealed end to end, the registry did not have the
 * sender yet (an address created a moment ago) and it is being looked up again: no verdict yet. `unverified`: sealed
 * end to end but the sender could not be checked, for good.
 */
export type SenderSeal = 'verified' | 'checking' | 'unverified' | 'none';

interface SealFlags {
  e2e: boolean;
  senderVerified: boolean;
  senderChecking: boolean;
}

export function senderSeal({ e2e, senderVerified, senderChecking }: SealFlags): SenderSeal {
  if (!e2e) return 'none';
  if (senderVerified) return 'verified';
  return senderChecking ? 'checking' : 'unverified';
}
