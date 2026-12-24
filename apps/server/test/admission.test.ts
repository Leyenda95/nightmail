// The way in shared by every anonymous route (src/api/admission.ts): the reads past their caps (FreeFirstAdmission),
// and the order of a list of admissions (`admitThrough`).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { type Admission, type AdmissionResult, admitThrough, FreeFirstAdmission } from '../src/api/admission.ts';
import { json } from '../src/api/reply.ts';
import { POW_RAISE_EVERY_MS, type PowChallenge } from '../src/pow.ts';
import { capturingLogger } from './smtp-helpers.ts';
import { cheapPow, powHeader } from './pow-helpers.ts';

const T = 1_794_873_600_000;
const challengeOf = (result: AdmissionResult): PowChallenge => {
  assert.equal(result.kind, 'refused');
  const reply = result.kind === 'refused' ? result.reply : undefined;
  assert.equal(reply?.status, 428);
  return (JSON.parse(Buffer.from(reply!.body).toString()) as { pow: PowChallenge }).pow;
};
const statusOf = (result: AdmissionResult) => (result.kind === 'refused' ? result.reply.status : result.kind);

test('reads: free while the cap has room; past it, only with the proof of work, from a budget of their own', () => {
  const logs: string[] = [];
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 3 }, capturingLogger(logs));
  const reads = new FreeFirstAdmission(pow, 'box-reads', { limit: 3, windowMs: 60_000, paid: 2 }, capturingLogger(logs));
  const ask = (headers: Record<string, string> = {}, time = T) => reads.admit({ headers, time });
  assert.deepEqual([1, 2, 3].map(() => statusOf(ask())), ['admitted', 'admitted', 'admitted'], 'the usual use asks nothing');
  const challenge = challengeOf(ask());
  assert.ok(challenge.effort >= 1, 'at least level 1 once the free part is used up');
  const header = powHeader(challenge);
  assert.equal(statusOf(ask({ 'nightmail-pow': header })), 'admitted');
  assert.equal(statusOf(ask({ 'nightmail-pow': header })), 428, 'a solution pays for one read');
  assert.equal(statusOf(ask({ 'nightmail-pow': powHeader(challengeOf(ask())) })), 'admitted');
  const over = ask({ 'nightmail-pow': powHeader(challengeOf(ask())) });
  assert.equal(statusOf(over), 429, 'the paid part has a cap too');
  assert.equal(over.kind === 'refused' && over.reply.headers?.['Retry-After'], '60');
  assert.ok(logs.includes('warn limits: global cap reached, box-reads (3 per minute)'), logs.join('\n'));
  assert.ok(logs.includes('warn limits: global cap reached, box-reads-paid (2 per minute)'), logs.join('\n'));
  assert.equal(statusOf(ask({}, T + 60_000)), 'admitted', 'a new window: free again');
});

test('reads: paid requests the paid cap refuses raise the work, as on the writes; with the proof of work off, a full cap refuses as before', () => {
  const pow = cheapPow('mail', { minLevel: 0, maxLevel: 3 }, capturingLogger([]));
  const reads = new FreeFirstAdmission(pow, 'box-news', { limit: 1, windowMs: 60_000, paid: 1 }, capturingLogger([]));
  const paid = (time: number) => reads.admit({ headers: { 'nightmail-pow': powHeader(challengeOf(reads.admit({ headers: {}, time }))) }, time });
  reads.admit({ headers: {}, time: T });
  const before = challengeOf(reads.admit({ headers: {}, time: T })).effort;
  assert.equal(statusOf(paid(T)), 'admitted');
  assert.equal(statusOf(paid(T + 1)), 429);
  const later = T + POW_RAISE_EVERY_MS;
  reads.admit({ headers: {}, time: later }); // the free one of a new window
  paid(later);
  assert.equal(statusOf(paid(later + 1)), 429);
  assert.ok(challengeOf(reads.admit({ headers: {}, time: later + 2 })).effort > before, 'more work is asked');

  const off = new FreeFirstAdmission(cheapPow('mail', { minLevel: 0, maxLevel: 0 }, capturingLogger([])), 'box-reads', { limit: 1, windowMs: 60_000 }, capturingLogger([]));
  assert.equal(statusOf(off.admit({ headers: {}, time: T })), 'admitted');
  const refused = off.admit({ headers: {}, time: T });
  assert.equal(statusOf(refused), 429);
  assert.deepEqual(refused.kind === 'refused' && JSON.parse(Buffer.from(refused.reply.body).toString()), { error: 'rate_limited' });
});

test('reads: the operator\'s manual minimum does not tax them (only their load does)', () => {
  const pow = cheapPow('mail', { minLevel: 2, maxLevel: 3 }, capturingLogger([]));
  const reads = new FreeFirstAdmission(pow, 'box-reads', { limit: 2, windowMs: 60_000 }, capturingLogger([]));
  assert.equal(statusOf(reads.admit({ headers: {}, time: T })), 'admitted');
  assert.equal(reads.check({}, T), undefined);
  assert.equal(reads.check({}, T)?.status, 428);
});

test('admitThrough: in order, at once while the admissions answer at once, a promise once one is async; none left is busy', async () => {
  const seen: string[] = [];
  const of = (name: string, result: AdmissionResult, async = false): Admission => ({
    name,
    admit: () => {
      seen.push(name);
      return async ? Promise.resolve(result) : result;
    },
  });
  const pass: AdmissionResult = { kind: 'pass' };
  const no: AdmissionResult = { kind: 'refused', reply: json(400, { error: 'x' }), reason: 'x' };
  const request = { headers: {}, time: T };
  const now = admitThrough([of('a', pass), of('b', no), of('c', pass)], request);
  assert.ok(!(now instanceof Promise));
  assert.equal(now.kind, 'refused');
  assert.deepEqual(seen.splice(0), ['a', 'b']);
  const later = admitThrough([of('a', pass, true), of('b', pass), of('c', no)], request);
  assert.ok(later instanceof Promise);
  assert.equal((await later).kind, 'refused');
  assert.deepEqual(seen.splice(0), ['a', 'b', 'c']);
  const none = await admitThrough([of('a', pass)], request);
  assert.equal(none.kind === 'refused' && none.reply.status, 429);
});
