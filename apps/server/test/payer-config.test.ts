// Payer limits read from the environment (the defaults are provisional).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DEFAULT_PAYER_LIMITS, DUST_UNIT, loadEarlyRelayAnswer, loadPayerLimits } from '../src/payer/config.ts';

test('without variables: default caps of 100 DUST/h for relay, 50 for issue, 50 for purchases, 10 for mints, 1000 a day, a queue of 32, early answer on', () => {
  assert.deepEqual(loadPayerLimits({}), { ...DEFAULT_PAYER_LIMITS, maxFeePerTx: {} });
  assert.deepEqual(DEFAULT_PAYER_LIMITS, {
    relayDustPerHour: 100n * 10n ** 15n, issueDustPerHour: 50n * 10n ** 15n, purchaseDustPerHour: 50n * 10n ** 15n,
    mintDustPerHour: 10n * 10n ** 15n, dustPerDay: 1000n * 10n ** 15n, maxQueue: 32, earlyRelayAnswer: true,
  });
  assert.equal(DUST_UNIT, 10n ** 15n);
});

test('the variables give the caps in whole DUST and the queue size', () => {
  const limits = loadPayerLimits({
    NIGHTMAIL_PAYER_RELAY_DUST_PER_HOUR: '7', NIGHTMAIL_PAYER_ISSUE_DUST_PER_HOUR: '0', NIGHTMAIL_PAYER_MAX_QUEUE: '5',
    NIGHTMAIL_PAYER_PURCHASE_DUST_PER_HOUR: '3', NIGHTMAIL_PAYER_MINT_DUST_PER_HOUR: '0', NIGHTMAIL_PAYER_DUST_PER_DAY: '40',
  });
  assert.deepEqual(limits, {
    relayDustPerHour: 7n * DUST_UNIT, issueDustPerHour: 0n, purchaseDustPerHour: 3n * DUST_UNIT, mintDustPerHour: 0n,
    dustPerDay: 40n * DUST_UNIT, maxQueue: 5, earlyRelayAnswer: true,
    maxFeePerTx: {},
  });
  for (const name of ['PURCHASE', 'MINT']) {
    assert.throws(() => loadPayerLimits({ [`NIGHTMAIL_PAYER_${name}_DUST_PER_HOUR`]: '-1' }), new RegExp(name));
  }
  assert.throws(() => loadPayerLimits({ NIGHTMAIL_PAYER_DUST_PER_DAY: '1.5' }), /NIGHTMAIL_PAYER_DUST_PER_DAY/);
  assert.equal(loadPayerLimits({ NIGHTMAIL_PAYER_RELAY_DUST_PER_HOUR: '1000000000' }).relayDustPerHour, 10n ** 9n * DUST_UNIT);
  // The queue size accepts 1 to 10000, inclusive.
  assert.equal(loadPayerLimits({ NIGHTMAIL_PAYER_MAX_QUEUE: '1' }).maxQueue, 1);
  assert.equal(loadPayerLimits({ NIGHTMAIL_PAYER_MAX_QUEUE: '10000' }).maxQueue, 10_000);
});

test('a value that is not an unsigned integer (or a queue of 0) is a configuration error, not a default', () => {
  for (const bad of ['', ' 5', '-1', '1.5', '1e3', 'abc', '12345678901234567890']) {
    assert.throws(() => loadPayerLimits({ NIGHTMAIL_PAYER_RELAY_DUST_PER_HOUR: bad }), /NIGHTMAIL_PAYER_RELAY_DUST_PER_HOUR/, bad);
    assert.throws(() => loadPayerLimits({ NIGHTMAIL_PAYER_ISSUE_DUST_PER_HOUR: bad }), /NIGHTMAIL_PAYER_ISSUE_DUST_PER_HOUR/, bad);
    assert.throws(() => loadPayerLimits({ NIGHTMAIL_PAYER_MAX_QUEUE: bad }), /NIGHTMAIL_PAYER_MAX_QUEUE/, bad);
  }
  assert.throws(() => loadPayerLimits({ NIGHTMAIL_PAYER_MAX_QUEUE: '0' }), /NIGHTMAIL_PAYER_MAX_QUEUE/);
  assert.throws(() => loadPayerLimits({ NIGHTMAIL_PAYER_MAX_QUEUE: '10001' }), /NIGHTMAIL_PAYER_MAX_QUEUE/);
});

test('the early relay answer is on unless NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER is exactly 0', () => {
  assert.equal(loadPayerLimits({}).earlyRelayAnswer, true, 'on by default');
  assert.equal(loadPayerLimits({ NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER: '0' }).earlyRelayAnswer, false, 'the switch still turns it off');
  assert.equal(loadPayerLimits({ NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER: '1' }).earlyRelayAnswer, true);
  assert.equal(loadEarlyRelayAnswer({}), true, 'the mail server reads the same default');
  assert.equal(loadEarlyRelayAnswer({ NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER: '0' }), false);
  for (const bad of ['', 'true', 'yes', '01', ' 1']) {
    assert.throws(() => loadPayerLimits({ NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER: bad }), /NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER/, bad);
  }
});

test('per-transaction caps: unset keeps the defaults of payer.ts, set ones in DUST with up to 3 decimals', () => {
  assert.deepEqual(loadPayerLimits({}).maxFeePerTx, {});
  const limits = loadPayerLimits({
    NIGHTMAIL_PAYER_CALL_MAX_FEE: '0.5', NIGHTMAIL_PAYER_PURCHASE_MAX_FEE: '3', NIGHTMAIL_PAYER_MINT_MAX_FEE: '0.125',
  });
  assert.deepEqual(limits.maxFeePerTx, { call: DUST_UNIT / 2n, purchase: 3n * DUST_UNIT, mint: DUST_UNIT / 8n });
  assert.deepEqual(loadPayerLimits({ NIGHTMAIL_PAYER_MINT_MAX_FEE: '0' }).maxFeePerTx, { mint: 0n });
  for (const bad of ['-1', '1.2345', '.5', '1.', '01', 'abc', '']) {
    assert.throws(() => loadPayerLimits({ NIGHTMAIL_PAYER_CALL_MAX_FEE: bad }), /NIGHTMAIL_PAYER_CALL_MAX_FEE/, bad);
  }
});
