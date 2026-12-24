// The way in, one for every anonymous request (idea taken from Logos Messaging's pluggable spam
// protection): something that decides whether a request may store, read or remove something, without knowing who
// sends it. Every route that takes anonymous requests asks here, and only here:
//
//   StampAdmission      an anonymous send stamp (stamp/stamps.ts): a valid new one admits the write, with no work.
//                       Deliveries to a mailbox (deliver.ts) and private box writes (boxes.ts).
//   PowAdmission        the proof of work (pow.ts): the writes without a stamp, and the other writes (lists, packs,
//                       parcels). Always at least WRITE_BASE_LEVEL: a write without a stamp keeps something on the
//                       server for days, and free ones let anybody fill its store. More under heavy use.
//   FreeFirstAdmission  the reads and removals, and the mailbox owners' signed requests: free while their cap has room,
//                       and past it only with the proof of work, from a budget of their own. See there.
//
// A route asks a list of them in order (`admitThrough`) or a single one; what it is told to answer, it answers as is.
// A later one (a stamp with a penalty, a batch ticket) only has to implement `Admission`.
import type { IncomingHttpHeaders } from 'node:http';
import { GlobalCap, type RateLimit } from '../limits.ts';
import type { Logger } from '../log.ts';
import { POW_HEADER, type PowChallenge, type PowGate, type PowProof, powRequiredBody, type PowService } from '../pow.ts';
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

/**
 * A refusal: the reply as is, the reason for the debug log (never a header or an id), and whether a client should be
 * able to read it (`afterBody`): a route that has not read the body yet sends it once the body is read and dropped.
 */
export type Refusal = { kind: 'refused'; reply: Reply; reason: string; afterBody?: true };

export type AdmissionResult =
  | { kind: 'admitted'; ticket: Ticket }
  /** Not this admission's business (the request brings nothing for it): the next one decides. */
  | { kind: 'pass' }
  | Refusal;

const refused = (reply: Reply, reason: string, afterBody = false): Refusal =>
  ({ kind: 'refused', reply, reason, ...(afterBody && { afterBody: true as const }) });

export type AdmissionRequest = { headers: IncomingHttpHeaders; time: number };

export interface Admission {
  readonly name: string;
  admit(request: AdmissionRequest): AdmissionResult | Promise<AdmissionResult>;
}

export type Decided = Exclude<AdmissionResult, { kind: 'pass' }>;

/**
 * Asks each admission in order until one admits or refuses; with none left, refused as busy. Answers at once while
 * the admissions do (the proof of work), so a route can refuse before it reads anything; a promise once one is async
 * (a stamp being checked).
 */
export function admitThrough(admissions: readonly Admission[], request: AdmissionRequest): Decided | Promise<Decided> {
  for (const [i, admission] of admissions.entries()) {
    const result = admission.admit(request);
    if (result instanceof Promise) return result.then((r) => (r.kind === 'pass' ? admitThrough(admissions.slice(i + 1), request) : r));
    if (result.kind !== 'pass') return result;
  }
  return refused(BUSY, 'no-admission');
}

/**
 * The level of work every write without a stamp pays, whatever the load (within the operator's maximum: 0 asks
 * nothing): level 1, effort 64, a fraction of a second in the app. Heavy use raises it as on any gate.
 */
export const WRITE_BASE_LEVEL = 1;

/**
 * The level of work a write costs while its store is this full (a gate's `floor`): what is written stays for weeks, so
 * the last room is dearer than the first. Below half it is the base level, as with an empty store; the most is level
 * 4 (effort 4096: some 4 s in a usual computer, 15 s on average and some 40 at worst in one of two cores).
 */
export function levelForFill(fill: number): number {
  return fill >= 0.9 ? 4 : fill >= 0.75 ? 3 : fill >= 0.5 ? 2 : WRITE_BASE_LEVEL;
}

/** The proof of work of one route: nothing asked unless its gate is up; then a 428 with a challenge. */
export class PowAdmission implements Admission {
  readonly name = 'pow';
  private readonly pow: PowService;
  private readonly gate: PowGate;

  constructor(pow: PowService, gateName: string, caps: readonly GlobalCap[], options: Parameters<PowService['gate']>[2] = {}) {
    this.pow = pow;
    this.gate = pow.gate(gateName, caps, options);
  }

  /** The challenge a request needs now, or null if none (`GET /v1/pow`, `GET /v1/parcels/pow`): a fresh seed each time. */
  challenge(time: number): PowChallenge | null {
    return this.gate.effort(time) > 0 ? this.gate.challenge(time) : null;
  }

  admit({ headers, time }: AdmissionRequest): AdmissionResult {
    const proof = this.pow.check(headers[POW_HEADER], time);
    const admission = this.gate.admit(proof, time);
    if (admission === 'required') return refused(json(428, powRequiredBody(this.gate.challenge(time))), 'pow');
    if (admission === 'busy') return refused(BUSY, 'pow-busy');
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
 * Send stamps (stamp/stamps.ts): the stamp is checked before anything else and spent only by what is really stored
 * (`claim`); checks that do not end valid have a cap of their own, and past half of it the proof of work is asked as
 * well before a stamp is looked at, so a stamp that fails is never cheaper than sending none. Once that cap is full,
 * `optional` answers stamp_invalid (the app sends again without a stamp, through the proof of work) and `required`
 * `limited`. Without the header: `pass`, unless the mode is `required` (429 stamp_required until the next UTC day).
 * With stamps off or the verifier down in `optional`: `pass`. A valid stamp is exempt from the proof of work, also
 * under the operator's manual minimum: only the load counts. The answers about the stamp itself are `afterBody`.
 */
export class StampAdmission implements Admission {
  readonly name = 'stamp';
  private readonly stamps: StampService;
  private readonly pow: PowService;
  private readonly failures: GlobalCap;
  private readonly gate: PowGate;
  private readonly limited: Reply;

  constructor(stamps: StampService, pow: PowService, gateName: string, failures: GlobalCap, limited: Reply) {
    this.stamps = stamps;
    this.pow = pow;
    this.failures = failures;
    this.gate = pow.gate(gateName, [failures], { loadOnly: true });
    this.limited = limited;
  }

  async admit({ headers, time }: AdmissionRequest): Promise<AdmissionResult> {
    const { stamps } = this;
    if (stamps.mode === 'off') return { kind: 'pass' };
    let stamp: string | undefined;
    if (headers[STAMP_HEADER] !== undefined) {
      stamp = stampHeader(headers[STAMP_HEADER]);
      if (stamp === undefined) return refused(STAMP_INVALID, 'stamp-malformed');
      if (!stamps.usable()) {
        if (stamps.mode === 'required') return refused(UNAVAILABLE, 'stamp-unavailable');
        stamp = undefined;
      }
    }
    if (stamp === undefined) {
      if (stamps.mode !== 'required') return { kind: 'pass' };
      return refused(json(429, { error: 'stamp_required' }, { 'Retry-After': String(secondsToNextDay(time)) }), 'stamp-required');
    }
    const proof = this.pow.check(headers[POW_HEADER], time);
    const admission = this.gate.admit(proof, time);
    if (admission === 'required') return refused(json(428, powRequiredBody(this.gate.challenge(time))), 'stamp-pow');
    if (admission === 'busy') return refused(BUSY, 'pow-busy');
    if (!this.failures.hit(time)) {
      if (proof?.spent) this.gate.paidRefused(time);
      return stamps.mode === 'optional' ? refused(STAMP_INVALID, 'stamp-limit', true) : refused(this.limited, 'stamp-limit');
    }
    // Not the sender's fault: neither the failure counted nor its proof of work stay spent.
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
            // A stamp is spent only by `claim`; the proof of work, if one was asked, paid for the check.
            refund: () => {},
            mismatched: (at) => {
              this.failures.hit(at);
              return STAMP_INVALID;
            },
            capRefused: () => {},
          },
        };
      }
      case 'used':
        return refused(STAMP_USED, 'stamp-used', true);
      case 'invalid':
        return refused(STAMP_INVALID, `stamp-invalid ${result.reason}`, true);
      case 'stale':
        return refused(STAMP_STALE, 'stamp-stale', true);
      case 'later':
        // Its root may be newer than the last read of the roots. In `optional` the stamp is not taken (the app sends
        // again without one); in `required` the sender is asked to come back once the roots can be read again.
        if (stamps.mode === 'optional') return refused(STAMP_INVALID, 'stamp-root-later', true);
        return refused(json(503, { error: 'root_unknown' }, { 'Retry-After': String(result.retryAfterS) }), 'stamp-root-later', true);
      case 'busy':
        notChecked();
        return refused(BUSY, 'stamp-busy');
      case 'unavailable':
        notChecked();
        // In `optional` a stamp that cannot be checked now is not taken: the app sends again without one.
        return refused(stamps.mode === 'optional' ? STAMP_INVALID : UNAVAILABLE, 'stamp-unavailable', true);
    }
  }
}

/** A cap from everyone with the proof of work past it (FreeFirstAdmission): `paid` more requests in the same window. */
export type OpenLimit = RateLimit & {
  /** Requests a window admits past `limit`, each with its proof of work (default: a tenth of `limit`). */
  paid?: number;
};

const paidOf = (limit: OpenLimit) => limit.paid ?? Math.max(1, Math.ceil(limit.limit / 10));

/**
 * The level a read pays while the places to send what it asks for are half taken: one for all, since an app
 * asked two different ones within half a minute leaves the second unpaid; effort 256, a fraction of a second.
 */
export const HALF_SENDING_LEVEL = 2;

/**
 * Reads, removals and the like. They cost nothing to make, and the server knows no client
 * (no IP, no account: everything arrives through Tor), so a cap from everyone was all that held them, and anyone
 * could use it up and leave everyone else without reading. Now:
 *
 * - **While the cap has room, nothing is asked**: the apps' usual reads (the news every round of 30 s, the bulletin
 *   every 20 s on average, the boxes the news announce) never meet anything.
 * - **Past it, the proof of work**, at least level 1 (pow.ts) and up to the operator's maximum, from a budget of its
 *   own (`paid`) whose refusals of paid requests raise the level, as on the writes. Whoever wants to read more than
 *   everyone's share pays for each request, the same for all, and nothing ties two requests to one another.
 * - **Or while `pressed` says so** (the places to send large answers more than half taken): work from the
 *   level it gives, though the cap has room; whoever pays it counts in the cap as always.
 * - With the proof of work off (maximum level 0) a full cap refuses, as before.
 *
 * Why not a pass bought with one proof of work and good for many reads: it would tie together the reads of one
 * installation (the boxes of one person, which the rounds and the news keep apart). A stamp is a mail's, a day's
 * quota: spending it on reads would make every read cost a mail. The cost is that an app has to answer a 428 on its
 * reads too, as it already does on its writes.
 */
export class FreeFirstAdmission implements Admission {
  readonly name = 'free-first';
  private readonly pow: PowService;
  private readonly free: GlobalCap;
  private readonly paid: GlobalCap;
  private readonly gate: PowGate;
  private readonly freeLimited: Reply;
  private readonly paidLimited: Reply;
  private readonly pressed: () => number;

  /**
   * `name` names its caps (`<name>` and `<name>-paid`, for the operator's alarm) and its gate. `level`: the least
   * level asked past the free cap (default 1), for a route whose answers are large (the groups of boxes). `pressed`:
   * the level asked now whatever the cap (default: 0, none).
   */
  constructor(pow: PowService, name: string, limit: OpenLimit, log: Pick<Logger, 'warn'>, level = 1, pressed: () => number = () => 0) {
    this.pow = pow;
    this.pressed = pressed;
    this.free = new GlobalCap(name, limit, log);
    const paid = { limit: paidOf(limit), windowMs: limit.windowMs };
    this.paid = new GlobalCap(`${name}-paid`, paid, log);
    this.gate = pow.gate(name, [this.paid], { loadOnly: true, floor: (now) => Math.max(this.free.fill(now) >= 1 ? level : 0, pressed()) });
    this.freeLimited = rateLimited(limit);
    this.paidLimited = rateLimited(paid);
  }

  admit({ headers, time }: AdmissionRequest): AdmissionResult {
    const pressed = this.pressed() > 0 && this.gate.effort(time) > 0;
    if (!pressed && this.free.hit(time)) return { kind: 'admitted', ticket: freeTicket(this.free, time) };
    if (this.gate.effort(time) === 0) return refused(this.freeLimited, 'limit');
    const proof = this.pow.check(headers[POW_HEADER], time);
    const admission = this.gate.admit(proof, time);
    if (admission === 'required') return refused(json(428, powRequiredBody(this.gate.challenge(time))), 'pow');
    if (admission === 'busy') return refused(BUSY, 'pow-busy');
    const cap = pressed && this.free.allows(time) ? this.free : this.paid;
    if (!cap.hit(time)) {
      if (proof?.spent) this.gate.paidRefused(time);
      this.pow.refund(proof);
      return refused(this.paidLimited, 'paid-limit');
    }
    return {
      kind: 'admitted',
      ticket: {
        refund: () => {
          cap.refund(time);
          this.pow.refund(proof);
        },
        mismatched: () => BUSY, // never: nothing is bound
        capRefused: () => {},
      },
    };
  }

  /** The reply of a refusal, or undefined when admitted: for the routes that answer at once (all of them do). */
  check(headers: IncomingHttpHeaders, time: number): Reply | undefined {
    const result = this.admit({ headers, time });
    return result.kind === 'refused' ? result.reply : undefined;
  }
}

function freeTicket(free: GlobalCap, time: number): Ticket {
  return { refund: () => free.refund(time), mismatched: () => BUSY, capRefused: () => {} };
}
