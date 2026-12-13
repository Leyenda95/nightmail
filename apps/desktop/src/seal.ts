// Pure rules of the sender seal: which mark a received message carries. The seal only comes from `senderVerified`
// (the signature was checked against the registry), never from `e2e` alone. SMTP mail (not e2e) carries none, unless
// it claims to come from our own mail domain: NightMail only sends end-to-end mail, so that one is forged.
// No React or DOM, so it can be tested with `node --test`.

import type { SenderProblemView } from './bindings/SenderProblemView.ts';
import { t } from './i18n/index.ts';

/**
 * `verified`: sealed end to end and sender checked. `checking`: sealed end to end, the registry did not have the
 * sender yet (an address created a moment ago) and it is being looked up again: no verdict yet. `unverified`: sealed
 * end to end, but the sender's address is not in the registry even after looking it up again (not proof of a
 * forgery: it can still be answered). `notAuthentic`: sealed end to end, but proof that it is not what it says (sent
 * to someone else, a signature that does not match the sender, or a reason an older version did not keep).
 * `forged`: not sealed end to end, yet its sender is an address of our mail domain (or of a subdomain). Sync drops
 * such mail on arrival; this catches any stored before. `unchecked`: not sealed end to end and not taken by the
 * mail server on its own SMTP entrance either: someone handed it in with the anonymous delivery, where anyone can
 * write any sender, so nothing stands behind its `from`. `none`: other mail from outside NightMail.
 */
export type SenderSeal = 'verified' | 'checking' | 'unverified' | 'notAuthentic' | 'forged' | 'unchecked' | 'none';

export interface SealFlags {
  e2e: boolean;
  senderVerified: boolean;
  senderChecking: boolean;
  /** Why the sender did not check out; `null` on mail stored before the reason was kept. */
  senderProblem: SenderProblemView | null;
  /** `Name <address>`, `<address>` or just the address, as stored. */
  from: string | null;
  /** Not end-to-end mail, and it did not come by the mail server's own SMTP entrance. */
  senderUnchecked?: boolean;
}

/** The address of a received message's sender: that inside `<...>` or the text itself (`null` if there is none). */
export function senderOf(from: string | null): string | null {
  const text = from?.trim() ?? '';
  if (text === '') return null;
  if (text.endsWith('>')) {
    const open = text.lastIndexOf('<');
    if (open !== -1) return text.slice(open + 1, -1).trim() || null;
  }
  return text;
}

// Characters a domain is read without: controls, bidi controls, invisibles (as in the Rust parser's `is_invisible`),
// format characters (general category Cf) and variation selectors (as its `is_format`), and `[`/`]` (domain literals).
const HIDDEN = new RegExp(
  '[\\p{Cc}\\u061C\\u200E\\u200F\\u202A-\\u202E\\u2066-\\u2069' +
    '\\u00AD\\u034F\\u115F\\u1160\\u17B4\\u17B5\\u3164\\uFFA0\\u180E\\u200B-\\u200D\\u2028\\u2029\\u2060-\\u2064\\uFEFF' +
    '\\u{E0000}-\\u{E007F}' +
    '\\u0600-\\u0605\\u06DD\\u070F\\u0890\\u0891\\u08E2\\u200B-\\u200F\\u202A-\\u202E\\u2060-\\u206F\\uFE00-\\uFE0F' +
    '\\uFFF9-\\uFFFB\\u{110BD}\\u{110CD}\\u{13430}-\\u{1343F}\\u{1BCA0}-\\u{1BCA3}\\u{1D173}-\\u{1D17A}\\u{E0100}-\\u{E01EF}' +
    '\\[\\]]',
  'gu',
);

/** Characters that look like a dot and that NFKC leaves as they are (or turns into U+3002). */
const DOT_LOOKALIKES = /[۔܁܂․⸼。﹒．｡]/gu;

/** The Latin letter each Cyrillic, Greek or Latin lookalike passes for (as the Rust parser's `latin_lookalike`). */
const LATIN_LOOKALIKES: Record<string, string> = {
  'а': 'a', 'α': 'a', 'ɑ': 'a',
  'ԁ': 'd',
  'е': 'e', 'ε': 'e',
  'ɡ': 'g',
  'һ': 'h',
  'і': 'i', 'ı': 'i', 'ι': 'i', 'ɩ': 'i',
  'ј': 'j', 'ȷ': 'j',
  'к': 'k', 'κ': 'k',
  'ӏ': 'l',
  'п': 'n', 'η': 'n',
  'о': 'o', 'ο': 'o', 'σ': 'o',
  'р': 'p', 'ρ': 'p',
  'ԛ': 'q',
  'ѕ': 's',
  'т': 't', 'τ': 't',
  'υ': 'u',
  'ν': 'v',
  'ԝ': 'w', 'ω': 'w',
  'х': 'x', 'χ': 'x',
  'у': 'y', 'γ': 'y',
};

/**
 * A domain as it reads on screen: NFKC folded, dot lookalikes as dots, lower case, without invisibles, format
 * characters, controls, `[`/`]`, surrounding spaces or a final dot.
 */
function readDomain(text: string): string {
  const shown = text.normalize('NFKC').replace(DOT_LOOKALIKES, '.').replace(HIDDEN, '').toLowerCase();
  return shown.trim().replace(/\.+$/, '');
}

/**
 * Is `address` at `domain` or at one of its subdomains, read as it shows on screen? A domain with any character
 * outside ASCII also counts when, with lookalike letters taken as the Latin ones and everything outside `[a-z0-9.-]`
 * dropped, it equals or ends with `domain`. Same rule as the Rust parser's `at_domain`.
 */
export function atDomain(address: string, domain: string | null): boolean {
  const ours = readDomain(domain ?? '');
  const text = address.normalize('NFKC');
  const at = text.lastIndexOf('@');
  if (ours === '' || at === -1) return false;
  const host = readDomain(text.slice(at + 1));
  if (host === ours || host.endsWith(`.${ours}`)) return true;
  if (Array.from(host).every((c) => c.charCodeAt(0) < 0x80)) return false;
  const skeleton = Array.from(host, (c) => LATIN_LOOKALIKES[c] ?? c)
    .join('')
    .replace(/[^a-z0-9.-]/g, '');
  return skeleton.endsWith(ours);
}

/** Does a message that is not end-to-end mail claim to come from our mail `domain` (`null` if unknown)? */
export function claimsOurDomain(from: string | null, domain: string | null): boolean {
  const address = senderOf(from);
  return address !== null && atDomain(address, domain);
}

/** The seal of a received message; `domain` is our mail domain (`null` if unknown: then nothing is `forged`). Only a
 *  sender missing from the registry is `unverified`: any other reason, none (an older version did not keep it) or one
 *  this version does not know is `notAuthentic`. */
export function senderSeal(flags: SealFlags, domain: string | null): SenderSeal {
  const { e2e, senderVerified, senderChecking, senderProblem, from } = flags;
  if (!e2e) {
    if (claimsOurDomain(from, domain)) return 'forged';
    return flags.senderUnchecked ? 'unchecked' : 'none';
  }
  if (senderVerified) return 'verified';
  if (senderChecking) return 'checking';
  return senderProblem === 'senderNotFound' ? 'unverified' : 'notAuthentic';
}

/** Why a `notAuthentic` message is not authentic, in the current language: one line per reason, and a general one for
 *  a message whose reason was not kept (or that this version does not know). */
export function notAuthenticReason(problem: SenderProblemView | null): string {
  const words = t().screensMail.reader;
  switch (problem) {
    case 'wrongRecipient':
      return words.sealWrongRecipient;
    case 'keyMismatch':
    case 'badSignature':
      return words.sealBadSignature;
    case 'undecodable':
      return words.sealUndecodable;
    default:
      return words.sealNotAuthenticUnknown;
  }
}
