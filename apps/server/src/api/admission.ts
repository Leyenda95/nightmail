// The way in for anonymous writes, as a replaceable piece (idea taken from Logos Messaging's
// pluggable spam protection): something that decides whether an anonymous request may store something, without
// knowing who sends it. The private boxes route (boxes.ts) asks a list of them in order; today there are two, the
// same two checks a delivery passes (deliver.ts, which keeps its own code so that it behaves exactly as before):
//
//   StampAdmission   an anonymous send stamp (stamp/stamps.ts): a valid new one admits the write, with no work.
//   PowAdmission     the proof of work (pow.ts), asked only under heavy use.
//
// A later one (a stamp with a penalty, a batch ticket) only has to implement `Admission`.
import type { IncomingHttpHeaders } from 'node:http';
import type { GlobalCap } from '../limits.ts';
import { POW_HEADER, type PowGate, type PowProof, powRequiredBody, type PowService } from '../pow.ts';
import { secondsToNextDay, STAMP_HEADER, stampHeader, type StampService } from '../stamp/stamps.ts';
import { BUSY, json, rateLimited, type Reply } from './reply.ts';

/** Thrown by `Ticket.claim` inside the storing transaction when the admission was used meanwhile: nothing is stored. */
export class AdmissionSpent extends Error {
  readonly reply: Reply;

  constructor(reply: Reply) {
    super('admission spent');
    this.reply = reply;
  }
}

/** What an admitted request holds until it is stored or dropped. */
export type Ticket = {
  /**
   * 32 bytes (hex) the stored thing must carry, so the admission is good for that one thing only (a stamp's
   * ephemeral key). Absent: nothing to compare.
   */
  bind?: string;
  /** Runs inside the transaction that stores it: spends the admission for good, or throws `AdmissionSpent`. */
  claim?: () => void;
  /** Not stored through no fault of the sender (busy, full): what it paid is given back. */
  refund(): void;
  /** The body did not match `bind`: counted as a failed admission. */
  mismatched(time: number): Reply;
  /** A cap refused the request after it was admitted: the sign of pressure a gate may answer by asking more. */
  capRefused(time: number): void;
};

export type AdmissionResult =
  | { kind: 'admitted'; ticket: Ticket }
  /** Not this admission's business (the request brings nothing for it): the next one decides. */
  | { kind: 'pass' }
  | { kind: 'refused'; reply: Reply };

export type AdmissionRequest = { headers: IncomingHttpHeaders; time: number };

export interface Admission {
  readonly name: string;
  admit(request: AdmissionRequest): AdmissionResult | Promise<AdmissionResult>;
}

/** Asks each admission in order until one admits or refuses; with none left, refused as busy. */
export async function admitThrough(admissions: readonly Admission[], request: AdmissionRequest): Promise<Exclude<AdmissionResult, { kind: 'pass' }>> {
  for (const admission of admissions) {
    const result = await admission.admit(request);
    if (result.kind !== 'pass') return result;
  }
  return { kind: 'refused', reply: BUSY };
}

/** The proof of work of one route: nothing asked unless its gate is up; then a 428 with a challenge. */
export class PowAdmission implements Admission {
  readonly name = 'pow';
  private readonly pow: PowService;
  private readonly gate: PowGate;

  constructor(pow: PowService, gateName: string, caps: readonly GlobalCap[]) {
    this.pow = pow;
    this.gate = pow.gate(gateName, caps);
  }

  admit({ headers, time }: AdmissionRequest): AdmissionResult {
    const proof = this.pow.check(headers[POW_HEADER], time);
    const admission = this.gate.admit(proof, time);
    if (admission === 'required') return { kind: 'refused', reply: json(428, powRequiredBody(this.gate.challenge(time))) };
    if (admission === 'busy') return { kind: 'refused', reply: BUSY };
    return { kind: 'admitted', ticket: powTicket(this.pow, this.gate, proof) };
  }
}

function powTicket(pow: PowService, gate: PowGate, proof: PowProof | null): Ticket {
  return {
    refund: () => pow.refund(proof),
    mismatched: () => BUSY, // never: a proof of work binds nothing
    capRefused: (time) => {
      if (proof?.spent) gate.paidRefused(time);
    },
  };
}

const STAMP_INVALID = json(400, { error: 'stamp_invalid' });
const STAMP_STALE = json(400, { error: 'stamp_stale' });
const STAMP_USED = json(409, { error: 'stamp_used' });
const UNAVAILABLE = json(503, { error: 'unavailable' }, { 'Retry-After': '30' });

/**
 * Send stamps, with the answers of a delivery (deliver.ts `stamped`): the stamp is checked before anything else and
 * spent only by what is really stored (`claim`); checks that do not end valid have a cap of their own, and past
 * half of it the proof of work is asked as well before a stamp is looked at. Without the header: `pass`, unless the
 * mode is `required` (429 stamp_required). With stamps off or the verifier down in `optional`: `pass`.
 */
export class StampAdmission implements Admission {
  readonly name = 'stamp';
  private readonly stamps: StampService;
  private readonly pow: PowService;
  private readonly failures: GlobalCap;
  private readonly gate: PowGate;
  private readonly limited: Reply;

  constructor(stamps: StampService, pow: PowService, gateName: string, failures: GlobalCap, failuresWindowMs: number) {
    this.stamps = stamps;
    this.pow = pow;
    this.failures = failures;
    this.gate = pow.gate(gateName, [failures], { loadOnly: true });
    this.limited = rateLimited({ limit: 1, windowMs: failuresWindowMs });
  }

  async admit({ headers, time }: AdmissionRequest): Promise<AdmissionResult> {
    const { stamps } = this;
    const refused = (reply: Reply): AdmissionResult => ({ kind: 'refused', reply });
    if (stamps.mode === 'off') return { kind: 'pass' };
    let stamp: string | undefined;
    if (headers[STAMP_HEADER] !== undefined) {
      stamp = stampHeader(headers[STAMP_HEADER]);
      if (stamp === undefined) return refused(STAMP_INVALID);
      if (!stamps.usable()) {
        if (stamps.mode === 'required') return refused(UNAVAILABLE);
        stamp = undefined;
      }
    }
    if (stamp === undefined) {
      if (stamps.mode !== 'required') return { kind: 'pass' };
      return refused(json(429, { error: 'stamp_required' }, { 'Retry-After': String(secondsToNextDay(time)) }));
    }
    const proof = this.pow.check(headers[POW_HEADER], time);
    const admission = this.gate.admit(proof, time);
    if (admission === 'required') return refused(json(428, powRequiredBody(this.gate.challenge(time))));
    if (admission === 'busy') return refused(BUSY);
    if (!this.failures.hit(time)) {
      if (proof?.spent) this.gate.paidRefused(time);
      return refused(stamps.mode === 'optional' ? STAMP_INVALID : this.limited);
    }
    const notChecked = () => {
      this.failures.refund(time);
      this.pow.refund(proof);
    };
    const result = await stamps.check(stamp, time);
    switch (result.kind) {
      case 'valid': {
        this.failures.refund(time);
        const claimed = { day: result.day, nul: result.nul };
        return {
          kind: 'admitted',
          ticket: {
            bind: result.eph,
            claim: () => {
              if (!stamps.claim(claimed)) throw new AdmissionSpent(STAMP_USED);
            },
            refund: () => {}, // a stamp is spent only by `claim`
            mismatched: (at) => {
              this.failures.hit(at);
              return STAMP_INVALID;
            },
            capRefused: () => {},
          },
        };
      }
      case 'used':
        return refused(STAMP_USED);
      case 'invalid':
        return refused(STAMP_INVALID);
      case 'stale':
        return refused(STAMP_STALE);
      case 'later':
        if (stamps.mode === 'optional') return refused(STAMP_INVALID);
        return refused(json(503, { error: 'root_unknown' }, { 'Retry-After': String(result.retryAfterS) }));
      case 'busy':
        notChecked();
        return refused(BUSY);
      case 'unavailable':
        notChecked();
        return refused(stamps.mode === 'optional' ? STAMP_INVALID : UNAVAILABLE);
    }
  }
}
