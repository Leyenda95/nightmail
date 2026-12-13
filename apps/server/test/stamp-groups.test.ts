// Closing the open group of bonos by time (src/stamp/groups.ts).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { fillerIssue, GroupCloser } from '../src/stamp/groups.ts';
import { capturingLogger } from './smtp-helpers.ts';

const HOUR = 3_600_000;

function world(leaves: number) {
  const w = {
    leaves, clock: 0, issued: [] as string[], asked: [] as string[], logs: [] as string[], next: 0,
    answer: (_id: string): 'issued' | 'later' | 'failed' => 'issued',
    closer: undefined as unknown as GroupCloser,
  };
  w.closer = new GroupCloser({
    leaves: async () => w.leaves,
    issue: async (id) => {
      w.asked.push(id);
      const outcome = w.answer(id);
      if (outcome === 'issued') {
        w.issued.push(id);
        w.leaves += 1;
      }
      return outcome;
    },
    log: capturingLogger(w.logs), closeAfterMs: HOUR, now: () => w.clock, randomId: () => `filler-${w.next++}`,
  });
  return w;
}

test('a group open for less than the time, or a tree of whole groups, is left alone', async () => {
  const w = world(19);
  await w.closer.tick();
  w.clock = HOUR - 1;
  await w.closer.tick();
  assert.deepEqual(w.asked, []);
  const whole = world(32);
  whole.clock = 10 * HOUR;
  await whole.closer.tick();
  assert.deepEqual(whole.asked, []);
});

test('a group open for the whole time is filled up to 16 with filler leaves, once', async () => {
  const w = world(19);
  await w.closer.tick();
  w.clock = HOUR;
  await w.closer.tick();
  assert.equal(w.leaves, 32);
  assert.equal(w.issued.length, 13);
  assert.equal(new Set(w.issued).size, 13, 'a different id each');
  assert.ok(w.logs.includes('info stamps: 13 filler leaves issued to close a group of bonos open for over 60 min'));
  w.clock = 5 * HOUR;
  await w.closer.tick();
  assert.equal(w.leaves, 32, 'nothing more once the group is whole');
});

test('the wait starts again with each group: sign-ups that close it themselves cost nothing', async () => {
  const w = world(30);
  await w.closer.tick();
  w.clock = HOUR / 2;
  w.leaves = 35; // the group closed by itself and another one opened
  await w.closer.tick();
  w.clock = HOUR + HOUR / 2 - 1;
  await w.closer.tick();
  assert.deepEqual(w.asked, [], 'the new group has not been open for an hour yet');
  w.clock = HOUR + HOUR / 2;
  await w.closer.tick();
  assert.equal(w.leaves, 48);
});

test('a filler the payer cannot issue now is asked again with the same id, never with a new one; others joining meanwhile need fewer', async () => {
  const w = world(14);
  await w.closer.tick();
  w.clock = HOUR;
  w.answer = () => 'later';
  await w.closer.tick();
  assert.deepEqual(w.asked, ['filler-0'], 'it stops at the first one that must wait');
  w.leaves = 15; // someone signed up meanwhile
  w.answer = () => 'issued';
  await w.closer.tick();
  assert.deepEqual(w.asked, ['filler-0', 'filler-0']);
  assert.equal(w.leaves, 16);
  // A failed one is dropped (the payer said it will not be issued) and the next look draws another.
  const f = world(15);
  await f.closer.tick();
  f.clock = HOUR;
  f.answer = () => 'failed';
  await f.closer.tick();
  f.answer = () => 'issued';
  await f.closer.tick();
  assert.deepEqual(f.asked, ['filler-0', 'filler-1']);
  assert.equal(f.leaves, 16);
});

test('a tree that cannot be read is a warning, and the next look goes on', async () => {
  const logs: string[] = [];
  let fail = true;
  const closer = new GroupCloser({
    leaves: async () => {
      if (fail) throw new Error('indexer down');
      return 16;
    },
    issue: async () => 'issued', log: capturingLogger(logs), closeAfterMs: HOUR,
  });
  await closer.tick();
  assert.deepEqual(logs, ['warn stamps: could not look at the open group of bonos (Error)']);
  fail = false;
  await closer.tick();
  assert.equal(logs.length, 1);
});

test('fillerIssue: a free bono through the payer; issued or already issued is in the tree, pending or unavailable is later', async () => {
  const asked: unknown[] = [];
  const outcomes = [{ status: 'issued' }, { status: 'already-issued' }, { status: 'pending' }, { status: 'unavailable', reason: 'dust-cap' }, { status: 'failed', reason: 'id-conflict' }] as const;
  const got: string[] = [];
  for (const outcome of outcomes) {
    got.push(await fillerIssue({ issue: async (id, plan) => { asked.push([id, plan]); return outcome; } })('ab'.repeat(32)));
  }
  assert.deepEqual(got, ['issued', 'issued', 'later', 'later', 'failed']);
  assert.deepEqual(asked[0], ['ab'.repeat(32), 'free']);
});
