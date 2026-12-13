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

/** A registry whose checkpoint of `m` leaves has root `rootHex(m)`. */
function registryOf(state: { leaves: number; period: number }, read: () => Promise<void> = async () => {}) {
  const computed: number[] = [];
  const load = async () => {
    await read();
    return { ...state, rootAt: (leaves: number) => { computed.push(leaves); return rootHex(BigInt(leaves)); } };
  };
  return { load, computed };
}

test('bonos roots: only the roots of the last checkpoints are accepted; an older one for a while after it was seen superseded, then it is stale; no other root of the tree is', async () => {
  const state = { leaves: 70, period: 4 };
  const { load, computed } = registryOf(state);
  const roots = new BonoRoots(load, capturingLogger([]), { minRefreshMs: 30_000, maxAgeMs: 60_000, keep: 3, graceMs: 600_000 });
  assert.equal(rootHex(255n), `${'0'.repeat(62)}ff`);
  assert.equal(await roots.refresh(0), true);
  assert.deepEqual(computed, [64, 48, 32], 'the last three checkpoints, and nothing else, are computed');
  assert.equal(roots.size, 3);
  for (const m of [64n, 48n, 32n]) assert.equal(await roots.check(rootHex(m), 4, 1000), 'known');
  // The root of a checkpoint older than those, and the root of the whole tree (70 leaves): not accepted.
  assert.deepEqual(await roots.check(rootHex(16n), 4, 1000), { readableInMs: 29_000 });
  assert.equal(await roots.check(rootHex(16n), 4, 30_000), 'unknown');
  assert.equal(await roots.check(rootHex(70n), 4, 60_000), 'unknown');
  // A group closes: 80 leaves. The one that leaves the last three is still good for graceMs, then stale.
  state.leaves = 81;
  assert.deepEqual(await roots.check(rootHex(80n), 4, 60_000), { readableInMs: 30_000 });
  assert.equal(await roots.check(rootHex(80n), 4, 100_000), 'known');
  assert.deepEqual(computed, [64, 48, 32, 80], 'only the new checkpoint is computed');
  assert.equal(await roots.check(rootHex(32n), 4, 100_000 + 599_999), 'known');
  assert.equal(await roots.check(rootHex(32n), 4, 100_000 + 600_000), 'stale');
  assert.equal(await roots.check(rootHex(48n), 4, 100_000 + 600_000), 'known', 'among the last three: whatever its age');
  // A tree without a full group has no checkpoint: nothing is accepted.
  const empty = new BonoRoots(registryOf({ leaves: 15, period: 0 }).load, capturingLogger([]));
  await empty.refresh(0);
  assert.equal(empty.size, 0);
  assert.equal(await empty.check(rootHex(0n), 0, 100_000), 'unknown');
});

test('bonos roots: the stamp\'s period is the registry\'s, or the one before for a while after it moved; a later one is read for', async () => {
  const state = { leaves: 32, period: 4 };
  const logs: string[] = [];
  const roots = new BonoRoots(registryOf(state).load, capturingLogger(logs), { minRefreshMs: 30_000, maxAgeMs: 60_000, graceMs: 600_000 });
  await roots.refresh(0);
  assert.equal(roots.currentPeriod, 4);
  const root = rootHex(32n);
  assert.equal(await roots.check(root, 4, 1000), 'known');
  assert.equal(await roots.check(root, 3, 1000), 'stale', 'the period before the first one read: nobody knows since when');
  assert.deepEqual(await roots.check(root, 5, 1000), { readableInMs: 29_000 }, 'a later period may be newer than the last read');
  state.period = 5;
  assert.equal(await roots.check(root, 5, 40_000), 'known');
  assert.ok(logs.includes('info stamps: the registry is at period 5'));
  assert.equal(await roots.check(root, 4, 40_000 + 599_999), 'known', 'stamps made just before the period moved');
  assert.equal(await roots.check(root, 4, 40_000 + 600_000), 'stale');
  assert.equal(await roots.check(root, 3, 41_000), 'stale');
  assert.equal(await roots.check(root, 6, 700_000), 'unknown');
});

test('bonos roots: one read at a time; a stamp checked long after the last read starts one in the background; failures are unavailable', async () => {
  const logs: string[] = [];
  const state = { leaves: 16, period: 0 };
  let reads = 0;
  let fail = false;
  let gate: Promise<void> = Promise.resolve();
  const { load } = registryOf(state, async () => {
    reads++;
    await gate;
    if (fail) throw new Error('indexer down');
  });
  const roots = new BonoRoots(load, capturingLogger(logs), { minRefreshMs: 30_000, maxAgeMs: 300_000, graceMs: 600_000 });
  assert.equal(await roots.refresh(0), true);
  let release = () => {};
  gate = new Promise<void>((resolve) => { release = resolve; });
  state.leaves = 32;
  const both = Promise.all([roots.check(rootHex(32n), 0, 60_000), roots.check(rootHex(9n), 0, 60_001)]);
  release();
  assert.deepEqual(await both, ['known', 'unknown']);
  assert.equal(reads, 2, 'the second joined the read in flight');
  // Known, and the last read is old: answered at once, and the registry is read again behind.
  state.leaves = 96;
  assert.equal(await roots.check(rootHex(32n), 0, 360_000), 'known');
  assert.equal(reads, 3);
  await roots.refresh(360_000);
  assert.equal(await roots.check(rootHex(96n), 0, 360_001), 'known');
  assert.equal(await roots.check(rootHex(16n), 0, 360_001), 'known', 'superseded just now');
  assert.equal(await roots.check(rootHex(16n), 0, 960_000), 'stale');
  await roots.refresh(960_000); // the read that check started behind
  fail = true;
  assert.equal(await roots.check(rootHex(4n), 0, 1_000_000), 'unavailable');
  assert.ok(logs.includes('warn stamps: cannot read the registry\'s bonos (Error)'));
  // A registry that goes back (fewer leaves, an earlier period) is a failed read: nothing changes.
  fail = false;
  state.leaves = 40;
  assert.equal(await roots.refresh(2_000_000), false);
  assert.equal(await roots.check(rootHex(96n), 0, 2_000_001), 'known');
});

test('stamp service: old nullifiers are forgotten once a day, at the first stamp checked', async () => {
  const nullifiers = new StampNullifiers(openDatabase(MEMORY));
  nullifiers.claim(DAY - 2, 'aa'.repeat(32));
  nullifiers.claim(DAY - 1, 'bb'.repeat(32));
  const verifier: StampVerifier = {
    available: () => true, inspect: async () => ({ ok: false, reason: 'shape' }), verify: async () => ({ ok: false, reason: 'shape' }), close: async () => {},
  };
  const service = new StampService({
    mode: 'optional', verifier, roots: { check: async () => 'known' }, nullifiers, ctx: 'cc'.repeat(32), server: '55'.repeat(32), log: capturingLogger([]),
  });
  assert.deepEqual(await service.check('AAAA', DAY * DAY_MS + 5), { kind: 'invalid', reason: 'shape' });
  assert.equal(nullifiers.count(), 1);
  assert.equal(nullifiers.has('bb'.repeat(32)), true);
  assert.equal(service.usable(), true);
  assert.equal(new StampService({ mode: 'off', verifier, roots: { check: async () => 'known' }, nullifiers, ctx: '', server: '', log: capturingLogger([]) }).usable(), false);
});
