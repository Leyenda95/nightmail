// Send stamp pieces: days, header form, nullifiers in the database, the bonos roots cache.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { sealMailbox } from '@nightmail/core-ts';
import { MailboxStore, QuotaExceeded } from '../src/mailbox/store.ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';
import { StampNullifiers } from '../src/stamp/nullifiers.ts';
import { BonoRoots, rootHex } from '../src/stamp/roots.ts';
import { acceptedDays, DAY_MS, dayOf, MAX_STAMP_HEADER_LENGTH, secondsToNextDay, stampHeader, StampService } from '../src/stamp/stamps.ts';
import type { StampVerifier } from '../src/stamp/verifier.ts';
import { mailbox } from './mail-fixtures.ts';
import { capturingLogger } from './smtp-helpers.ts';

const DAY = 20_774;
const HOUR = 3_600_000;

test('days: UTC days since 1970; yesterday accepted only during the first hour; time to the next day', () => {
  assert.equal(dayOf(DAY * DAY_MS), DAY);
  assert.equal(dayOf(DAY * DAY_MS - 1), DAY - 1);
  assert.deepEqual(acceptedDays(DAY * DAY_MS), [DAY, DAY - 1]);
  assert.deepEqual(acceptedDays(DAY * DAY_MS + HOUR - 1), [DAY, DAY - 1]);
  assert.deepEqual(acceptedDays(DAY * DAY_MS + HOUR), [DAY]);
  assert.equal(secondsToNextDay(DAY * DAY_MS), 86_400);
  assert.equal(secondsToNextDay((DAY + 1) * DAY_MS - 1), 1);
});

test('stamp header: base64url without padding, at most 16 KiB', () => {
  assert.equal(MAX_STAMP_HEADER_LENGTH, 16_384);
  for (const ok of ['AAAA', 'AAA', 'AA', 'a-_9'.repeat(10), 'A'.repeat(16_384)]) assert.equal(stampHeader(ok), ok);
  for (const bad of [undefined, ['AAAA'], '', 'A', 'AAAAA', 'AAA=', 'AA AA', 'AA+/', 'A'.repeat(16_388)]) assert.equal(stampHeader(bad as never), undefined);
});

test('nullifiers: claimed once, kept per day and forgotten before the oldest day kept', () => {
  const nullifiers = new StampNullifiers(openDatabase(MEMORY));
  const a = 'aa'.repeat(32);
  assert.equal(nullifiers.has(a), false);
  assert.equal(nullifiers.claim(DAY, a), true);
  assert.equal(nullifiers.claim(DAY, a), false);
  assert.equal(nullifiers.claim(DAY - 1, a), false, 'a nullifier is unique whatever the day');
  assert.equal(nullifiers.claim(DAY - 1, 'bb'.repeat(32)), true);
  assert.equal(nullifiers.claim(DAY - 2, 'cc'.repeat(32)), true);
  assert.equal(nullifiers.prune(DAY - 1), 1);
  assert.equal(nullifiers.count(), 2);
  assert.throws(() => nullifiers.claim(DAY, 'zz'), RangeError);
  assert.throws(() => nullifiers.claim(-1, a), RangeError);
});

test('a nullifier claimed in the delivery transaction is undone with it, and a claim that fails undoes the envelope', () => {
  const db = openDatabase(MEMORY);
  const juan = mailbox('juan.perez');
  const addrKey = Buffer.from(juan.entry.addrKey, 'hex');
  const envelope = Buffer.from(sealMailbox(Buffer.from(juan.entry.encPk, 'hex'), Buffer.from('hola')));
  const store = new MailboxStore(db, { quotaBytes: envelope.length });
  const nullifiers = new StampNullifiers(db);
  const nul = 'ab'.repeat(32);
  // Quota exceeded after the claim would run: nothing at all is kept.
  store.deliver([{ addrKey, envelope }], 0);
  assert.throws(() => store.deliver([{ addrKey, envelope }], 0, () => assert.ok(nullifiers.claim(DAY, nul))), QuotaExceeded);
  assert.equal(nullifiers.count(), 0);
  // The claim fails (used meanwhile): the envelope is not stored.
  const roomy = new MailboxStore(db);
  nullifiers.claim(DAY, nul);
  const before = roomy.list(addrKey, 0, 10).messages.length;
  assert.throws(() => roomy.deliver([{ addrKey, envelope }], 0, () => {
    if (!nullifiers.claim(DAY, nul)) throw new Error('used');
  }), /used/);
  assert.equal(roomy.list(addrKey, 0, 10).messages.length, before);
});

test('bonos roots: read again for an unknown root at most once per minRefreshMs (until then, when it may be read), one read at a time; failures are unavailable', async () => {
  const logs: string[] = [];
  let reads = 0;
  let current = [rootHex(1n)];
  let fail = false;
  let gate: Promise<void> = Promise.resolve();
  const roots = new BonoRoots(async () => {
    reads++;
    await gate;
    if (fail) throw new Error('indexer down');
    return current;
  }, capturingLogger(logs), { minRefreshMs: 30_000 });
  assert.equal(rootHex(255n), `${'0'.repeat(62)}ff`);
  assert.equal(await roots.refresh(0), true);
  assert.equal(await roots.check(rootHex(1n), 1000), 'known');
  current = [rootHex(1n), rootHex(2n)];
  assert.deepEqual(await roots.check(rootHex(2n), 1000), { readableInMs: 29_000 }, 'too soon after the last read: not invalid, read again later');
  assert.equal(reads, 1);
  assert.equal(await roots.check(rootHex(2n), 30_000), 'known');
  assert.equal(reads, 2);
  let release = () => {};
  gate = new Promise<void>((resolve) => { release = resolve; });
  current = [rootHex(3n)];
  const both = Promise.all([roots.check(rootHex(3n), 60_000), roots.check(rootHex(9n), 60_001)]);
  release();
  assert.deepEqual(await both, ['known', 'unknown']);
  assert.equal(reads, 3, 'the second joined the read in flight');
  assert.equal(roots.size, 3, 'roots are kept: the set only grows');
  fail = true;
  assert.equal(await roots.check(rootHex(4n), 100_000), 'unavailable');
  assert.ok(logs.includes('warn stamps: cannot read the bonos roots (Error)'));
});

test('stamp service: old nullifiers are forgotten once a day, at the first stamp checked', async () => {
  const nullifiers = new StampNullifiers(openDatabase(MEMORY));
  nullifiers.claim(DAY - 2, 'aa'.repeat(32));
  nullifiers.claim(DAY - 1, 'bb'.repeat(32));
  const verifier: StampVerifier = {
    available: () => true, inspect: async () => ({ ok: false, reason: 'shape' }), verify: async () => ({ ok: false, reason: 'shape' }), close: async () => {},
  };
  const service = new StampService({
    mode: 'optional', verifier, roots: { check: async () => 'known' }, nullifiers, ctx: 'cc'.repeat(32), log: capturingLogger([]),
  });
  assert.deepEqual(await service.check('AAAA', DAY * DAY_MS + 5), { kind: 'invalid', reason: 'shape' });
  assert.equal(nullifiers.count(), 1);
  assert.equal(nullifiers.has('bb'.repeat(32)), true);
  assert.equal(service.usable(), true);
  assert.equal(new StampService({ mode: 'off', verifier, roots: { check: async () => 'known' }, nullifiers, ctx: '', log: capturingLogger([]) }).usable(), false);
});
