// How a sign-up proves it is a person (free plan) or that it paid (paid plan). In the MVP both are simulated by
// comparing with fixed tokens (start.ts): the demo words are in the repository and in the app, so they prove nothing.
// Outside the local network the paid plan is therefore off unless the operator sets a token of
// their own (a secret given to trusted testers), and the free plan always asks a fixed proof of work as well.
//
// This is where a real CAPTCHA that works over Tor and a real payment check plug in: give `startIssuer` checks of
// your own (`StartIssuerOptions.checks`). A check may be asynchronous (a call to the provider); the issuer API then
// holds one of a few check slots while it waits (`IssuerLimits.checkSlots`, 503 busy when they are all taken), so that
// slow or flooded providers cannot pile up requests. A check must never log the token, and must answer false, not
// throw, for a token it does not accept.
import { createHash, timingSafeEqual } from 'node:crypto';

export type SignupChecks = {
  /** Whether the free plan's token proves a person (a CAPTCHA answer). */
  captcha(token: string): boolean | Promise<boolean>;
  /** Whether the paid plan's token proves a payment. */
  card(token: string): boolean | Promise<boolean>;
};

/** Constant-time comparison; hashing first makes it independent of length too. */
function sameToken(expected: string): (given: string) => boolean {
  const digest = (s: string) => createHash('sha256').update(s).digest();
  const want = digest(expected);
  return (given) => timingSafeEqual(digest(given), want);
}

/** The MVP's simulated checks: each token must be exactly the configured one. */
export function simulatedChecks(tokens: { captchaToken: string; cardToken: string }): SignupChecks {
  return { captcha: sameToken(tokens.captchaToken), card: sameToken(tokens.cardToken) };
}
