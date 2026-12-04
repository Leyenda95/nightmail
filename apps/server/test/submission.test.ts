// The wallet's submission service with inclusion reports (wallet/submission.ts), over a scripted node status stream.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Stream } from 'effect';
import { NodeClientError, SubmissionEvent } from '@midnightntwrk/wallet-sdk/node-client/effect';
import { classifySubmissionFailure } from '@midnightntwrk/wallet-sdk-capabilities/submission';
import { type EventStream, gatedEvents, watchedSubmission } from '../src/wallet/submission.ts';
import { RetryGate } from '../src/retry.ts';

const bytes = new Uint8Array([1, 2, 3]) as never;
const submitted = SubmissionEvent.Submitted({ tx: bytes, txHash: '0x01' });
const inBlock = (n: number) => SubmissionEvent.InBlock({ tx: bytes, txHash: '0x01', blockHash: `0xb${n}`, blockHeight: BigInt(n) });
const finalized = (n: number) => SubmissionEvent.Finalized({ tx: bytes, txHash: '0x01', blockHash: `0xb${n}`, blockHeight: BigInt(n) });
const tx = () => ({ serialize: () => new Uint8Array([1, 2, 3]) });

/** A service whose node answers every submission with `events`; `closed` counts closes. */
function serviceOver(events: SubmissionEvent.SubmissionEvent[], failWith?: unknown) {
  const counts = { closed: 0, streams: 0 };
  const stream: EventStream = () => {
    counts.streams += 1;
    const scripted = Stream.fromIterable(events);
    return failWith === undefined ? scripted : Stream.concat(scripted, Stream.fail(failWith));
  };
  return { submission: watchedSubmission(stream, async () => { counts.closed += 1; }), counts };
}

test('waits for the status the wallet asks for (Finalized) and reports the first block on the way', async () => {
  const { submission, counts } = serviceOver([submitted, inBlock(7), finalized(7)]);
  const watchedTx = tx();
  const blocks: unknown[] = [];
  submission.watch(watchedTx, (block) => blocks.push(block));
  const event = await submission.service.submitTransaction(watchedTx, 'Finalized');
  assert.equal(event._tag, 'Finalized');
  assert.deepEqual(blocks, [{ blockHash: '0xb7', blockHeight: 7n }]);
  assert.equal(counts.streams, 1, 'submitted once');
  await submission.service.close();
  assert.equal(counts.closed, 1);
});

test('a retracted block: reported once (the first), the wallet still gets the final block', async () => {
  const { submission } = serviceOver([inBlock(7), submitted, inBlock(8), finalized(8)]);
  const watchedTx = tx();
  const blocks: unknown[] = [];
  submission.watch(watchedTx, (block) => blocks.push(block));
  const event = await submission.service.submitTransaction(watchedTx, 'Finalized');
  assert.deepEqual([event._tag, (event as { blockHeight: bigint }).blockHeight], ['Finalized', 8n]);
  assert.deepEqual(blocks, [{ blockHash: '0xb7', blockHeight: 7n }]);
});

test('only the watched object is reported, and not after it stops watching; a failing watcher changes nothing', async () => {
  const { submission } = serviceOver([inBlock(7), finalized(7)]);
  const watchedTx = tx();
  let calls = 0;
  const stop = submission.watch(watchedTx, () => { calls += 1; });
  await submission.service.submitTransaction(tx(), 'Finalized');
  stop();
  await submission.service.submitTransaction(watchedTx, 'Finalized');
  assert.equal(calls, 0);
  submission.watch(watchedTx, () => { throw new Error('watcher bug'); });
  assert.equal((await submission.service.submitTransaction(watchedTx, 'Finalized'))._tag, 'Finalized');
});

test('the default status is InBlock, as in the SDK default service', async () => {
  const { submission } = serviceOver([submitted, inBlock(3), finalized(3)]);
  assert.equal((await submission.service.submitTransaction(tx()))._tag, 'InBlock');
});

test('failures are wrapped like the SDK default, so the wallet classifies them the same', async () => {
  const invalid = new NodeClientError.TransactionInvalidError({ message: 'invalid', txData: bytes });
  const refused = serviceOver([], invalid).submission;
  const error = await refused.service.submitTransaction(tx(), 'Finalized').then(() => assert.fail('should fail'), (e: unknown) => e);
  assert.equal(classifySubmissionFailure(error)._tag, 'NotIncluded', 'refused: the wallet may release its coins');

  const ended = serviceOver([submitted, inBlock(4)]).submission;
  const unsure = await ended.service.submitTransaction(tx(), 'Finalized').then(() => assert.fail('should fail'), (e: unknown) => e);
  assert.equal(classifySubmissionFailure(unsure)._tag, 'Undetermined', 'ended after a block without finality: may be in it');
});

test('an unreachable node: further submissions fail at once (no network) until the backoff wait has passed', async () => {
  const clock = { now: 0 };
  let gaveUp = 0;
  const gate = new RetryGate({ policy: { initialMs: 1000, maxMs: 4000, giveUpMs: 10_000 }, onGiveUp: () => { gaveUp += 1; }, now: () => clock.now });
  let streams = 0;
  let reachable = false;
  const down = new NodeClientError.ConnectionError({ message: 'Could not connect before the configured reconnectionTimeout elapsed' });
  const events: EventStream = () => {
    streams += 1;
    return reachable ? Stream.fromIterable([submitted, inBlock(5)]) : Stream.fail(down);
  };
  const submission = watchedSubmission(gatedEvents(events, gate), async () => {});
  const submit = () => submission.service.submitTransaction(tx()).then((e) => e._tag, (e: unknown) => e);

  const first = await submit();
  assert.equal(streams, 1);
  assert.equal(classifySubmissionFailure(first)._tag, 'NotIncluded', 'never sent: the wallet may release its coins');
  await submit();
  assert.equal(streams, 1, 'refused without touching the network during the wait');
  clock.now += 1000;
  await submit();
  assert.equal(streams, 2, 'one attempt once the wait has passed');
  assert.equal(gate.waitMs(), 2000, 'and a longer wait after it fails again');

  reachable = true;
  clock.now += 2000;
  assert.equal(await submit(), 'InBlock');
  assert.equal(gate.waitMs(), 0, 'an answer clears the wait');

  reachable = false;
  for (let i = 0; i < 8; i++) {
    await submit();
    clock.now += 4000;
  }
  assert.ok(gaveUp >= 1, 'no answer for the give-up time: the payer is told to stop');
});

test('a node that answers and refuses the transaction is an answer, not a connection failure', async () => {
  const gate = new RetryGate({ onGiveUp: () => assert.fail('must not give up') });
  const invalid = new NodeClientError.TransactionInvalidError({ message: 'invalid', txData: bytes });
  const submission = watchedSubmission(gatedEvents(() => Stream.fail(invalid), gate), async () => {});
  await submission.service.submitTransaction(tx()).catch(() => {});
  assert.equal(gate.waitMs(), 0);
});
