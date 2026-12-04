// Network retry policy (retry.ts): backoff up to the cap, give-up after the silence time, env overrides.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DEFAULT_RETRY_POLICY, giveUpMessage, loadRetryPolicy, RetryClock, RetryGate, watchSilence } from '../src/retry.ts';

const MIN = 60_000;

test('defaults: first retry after 1 s, at most one attempt every 5 min, give up after 1 h', () => {
  assert.deepEqual(DEFAULT_RETRY_POLICY, { initialMs: 1000, maxMs: 5 * MIN, giveUpMs: 60 * MIN });
  assert.deepEqual(loadRetryPolicy({}), DEFAULT_RETRY_POLICY);
});

test('the cap and the give-up time can be changed, a malformed value fails', () => {
  assert.deepEqual(loadRetryPolicy({ NIGHTMAIL_RETRY_MAX_S: '600', NIGHTMAIL_GIVE_UP_MIN: '90' }), { initialMs: 1000, maxMs: 600_000, giveUpMs: 90 * MIN });
  assert.equal(loadRetryPolicy({ NIGHTMAIL_RETRY_MAX_S: '1' }).initialMs, 1000);
  assert.throws(() => loadRetryPolicy({ NIGHTMAIL_RETRY_MAX_S: '0' }), /NIGHTMAIL_RETRY_MAX_S/);
  assert.throws(() => loadRetryPolicy({ NIGHTMAIL_GIVE_UP_MIN: 'x' }), /NIGHTMAIL_GIVE_UP_MIN/);
  assert.throws(() => loadRetryPolicy({ NIGHTMAIL_GIVE_UP_MIN: '' }), /NIGHTMAIL_GIVE_UP_MIN/);
});

test('the message says what did not answer and that it is started by hand', () => {
  assert.equal(giveUpMessage('the indexer', 60 * MIN), 'no answer from the indexer for 1 h, stopping; start it again by hand');
  assert.equal(giveUpMessage('the node', 90 * MIN), 'no answer from the node for 90 min, stopping; start it again by hand');
});

test('RetryClock: the wait doubles from 1 s up to 5 min; a success starts again from 1 s', () => {
  const clock = { now: 0 };
  const retry = new RetryClock(DEFAULT_RETRY_POLICY, () => clock.now);
  const waits: (number | null)[] = [];
  for (let i = 0; i < 12; i++) {
    const wait = retry.failed();
    waits.push(wait);
    clock.now += wait ?? 0;
  }
  assert.deepEqual(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300].map((s) => s * 1000));
  retry.succeeded();
  assert.equal(retry.failed(), 1000);
});

test('RetryClock: gives up after 1 h of failures since the first one, not before; a success resets the clock', () => {
  const clock = { now: 5 * MIN }; // time before the first failure (a success long ago) does not count
  const retry = new RetryClock(DEFAULT_RETRY_POLICY, () => clock.now);
  let attempts = 0;
  let wait = retry.failed();
  while (wait !== null) {
    attempts += 1;
    clock.now += wait;
    wait = retry.failed();
  }
  assert.equal(clock.now - 5 * MIN >= 60 * MIN, true);
  assert.equal(clock.now - 5 * MIN < 65 * MIN, true, 'within one capped wait of the hour');
  assert.equal(attempts, 9 + 11, 'fast at first, then one every 5 min: about 20 attempts in the hour');

  const fresh = new RetryClock(DEFAULT_RETRY_POLICY, () => clock.now);
  fresh.failed();
  clock.now += 59 * MIN;
  fresh.succeeded();
  clock.now += 59 * MIN;
  assert.equal(fresh.failed(), 1000, 'the hour counts from the first failure after the last success');
});

test('RetryClock: two isolated failures an hour apart (calls on demand, nothing in between) do not give up', () => {
  const clock = { now: 0 };
  const retry = new RetryClock(DEFAULT_RETRY_POLICY, () => clock.now);
  retry.succeeded(); // 02:00 the node answers
  clock.now += MIN;
  assert.equal(retry.failed(), 1000); // a blip
  clock.now += 65 * MIN; // no submissions until 03:05
  assert.equal(retry.failed(), 1000, 'a new run: same first wait, and no give-up after only two attempts');
  // Sustained from here: it gives up an hour later, not before.
  let wait = retry.failed();
  let elapsed = 0;
  while (wait !== null) { clock.now += wait; elapsed += wait; wait = retry.failed(); }
  assert.ok(elapsed >= 60 * MIN - 5 * MIN && elapsed < 65 * MIN);
});

test('RetryClock: even across the give-up time, fewer than 3 failures in a run never give up', () => {
  const clock = { now: 0 };
  const retry = new RetryClock({ initialMs: 1000, maxMs: 60 * MIN, giveUpMs: 60 * MIN }, () => clock.now);
  retry.failed();
  clock.now += 61 * MIN;
  assert.notEqual(retry.failed(), null, 'second failure');
  clock.now += MIN;
  assert.equal(retry.failed(), null, 'third');
});

test('RetryGate: after a failure, no attempt until the wait has passed; giving up calls onGiveUp', () => {
  const clock = { now: 0 };
  let gaveUp = 0;
  const gate = new RetryGate({ policy: { initialMs: 1000, maxMs: 4000, giveUpMs: 10_000 }, onGiveUp: () => { gaveUp += 1; }, now: () => clock.now });
  assert.equal(gate.waitMs(), 0);
  gate.failed();
  assert.equal(gate.waitMs(), 1000);
  clock.now += 400;
  assert.equal(gate.waitMs(), 600);
  clock.now += 600;
  assert.equal(gate.waitMs(), 0);
  gate.failed();
  assert.equal(gate.waitMs(), 2000);
  gate.succeeded();
  assert.equal(gate.waitMs(), 0);
  for (let i = 0; i < 3; i++) {
    gate.failed();
    clock.now += 4000;
  }
  assert.equal(gaveUp, 0, 'failures for 8 s: under the give-up time');
  gate.failed();
  assert.equal(gaveUp, 1, 'a sustained run over the give-up time');
  assert.equal(gate.waitMs(), 4000, 'still refuses for the longest wait');
});

test('watchSilence: gives up once after the silence time without an ok check; an ok check restarts the count', (t) => {
  t.mock.timers.enable({ apis: ['setInterval'] });
  const clock = { now: 0 };
  let ok = false;
  let gaveUp = 0;
  const stop = watchSilence({ isOk: () => ok, giveUpMs: 60 * MIN, onGiveUp: () => { gaveUp += 1; }, everyMs: 30_000, now: () => clock.now });
  t.after(stop);
  const advance = (ms: number) => { for (let left = ms; left > 0; left -= 30_000) { clock.now += 30_000; t.mock.timers.tick(30_000); } };
  advance(59 * MIN);
  ok = true;
  advance(30_000); // connected at one check
  ok = false;
  advance(59 * MIN);
  assert.equal(gaveUp, 0, 'the hour counts from the last ok check');
  advance(MIN);
  assert.equal(gaveUp, 1);
  advance(3 * 60 * MIN);
  assert.equal(gaveUp, 1, 'only once');
});
