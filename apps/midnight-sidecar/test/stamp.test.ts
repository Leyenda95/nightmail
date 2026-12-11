// stamp.prove with a fake chain behind net.ts (see helpers.ts): the indexer serves the state of a simulator registry and
// the proof server replies with a recorded answer. What is checked is the resulting transaction: a single call to the
// fixed SendStamp whose public transcript, applied to SendStamp's state, writes (ctx, checkpoint root, day, nullifier).
// Proof validity is not checked here (the JS ledger cannot verify contract proofs): a Rust verifier on the devnet accepted a stamp made by this
// code.
import { test, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { ContractState, CostModel, QueryContext } from '@midnight-ntwrk/compact-runtime';
import { Transaction } from '@midnightntwrk/ledger-v9';
import { ctx as ctxOf, ledger as registryLedger, Plan } from '@nightmail/midnight';
import { ledger as stampLedger, pureCircuits as stampPc } from '@nightmail/contracts/managed/stamp/contract/index.js';
import deploy from '../../../packages/midnight/stamp/deploy.json' with { type: 'json' };
import { setFetchForTests } from '../src/net.ts';
import { codes } from '../src/codes.ts';
import { CHECKPOINT_LEAVES, DAY_MS, STAMP_ADDRESS, stampTtl } from '../src/stamp.ts';
import { contractStateOf, deploy as deployRegistry, hex } from '../../../packages/midnight/test/helpers.ts';
import {
  appError, ctx, deployedState, fakeChain, type FakeChain, INDEXER, type Notification, PROOF_SERVER, ready, replayProver,
} from './helpers.ts';

afterEach(() => setFetchForTests((...args) => fetch(...args)));

type Sim = any;
type Bono = { s: Uint8Array; k: bigint; plan: Plan; validUntil: bigint };

const today = () => Math.floor(Date.now() / DAY_MS);
const witnessesOf = (b: Bono) =>
  ({ s: hex(b.s), k: Number(b.k), plan: b.plan === Plan.paid ? 'paid' : 'free', validUntil: Number(b.validUntil) });
const stampCall = (c: Sim, b: Bono, sendIndex: number, day = today(), extra: object = {}) =>
  ({ contractAddress: c.address, witnesses: witnessesOf(b), day, sendIndex, ...extra });

/** The registry's root after each issue: roots.get(c)[m] is the root of its first m leaves. */
const roots = new WeakMap<Sim, bigint[]>();
const rootAt = (c: Sim, m: number) => roots.get(c)![m];

/** A registry with `count` bonos issued (one in three paid), noting its root after each. */
async function registry(count: number): Promise<{ c: Sim; bonos: Bono[] }> {
  const c = await deployRegistry();
  const issue = c.issue;
  roots.set(c, [registryLedger(c.contractState().data).bonos.root().field]);
  c.issue = async (...args: unknown[]) => {
    const bono = await issue(...args);
    roots.get(c)!.push(registryLedger(c.contractState().data).bonos.root().field);
    return bono;
  };
  const bonos: Bono[] = [];
  for (let i = 0; i < count; i++) bonos.push(await c.issue(i % 3 === 0 ? Plan.paid : Plan.free));
  return { c, bonos };
}

async function prove(c: Sim, call: object, chain: Partial<FakeChain> = {}, sent: Notification[] = []) {
  const state = deployedState(contractStateOf(c));
  const requests = fakeChain({ prover: replayProver('sendStamp'), ...chain, state });
  const result = (await ready())['stamp.prove'](call, ctx(undefined, sent)) as Promise<{ tx: string }>;
  return { requests, result };
}

/** The stamp's only call, and what its transcript writes when applied to SendStamp's fixed state. */
function opened(txHex: string) {
  const tx: any = Transaction.deserialize('signature', 'proof', 'pre-binding', Buffer.from(txHex, 'hex'));
  assert.deepEqual([tx.guaranteedOffer, tx.fallibleOffer], [undefined, undefined], 'no Zswap offers');
  const intents: any[] = [...tx.intents.values()];
  assert.equal(intents.length, 1);
  assert.equal(intents[0].actions.length, 1);
  assert.equal(intents[0].dustActions, undefined);
  const call = intents[0].actions[0];
  assert.deepEqual([call.address, call.entryPoint, call.fallibleTranscript], [STAMP_ADDRESS, 'sendStamp', undefined]);
  const q = new QueryContext(ContractState.deserialize(Buffer.from(deploy.contractState, 'hex')).data, STAMP_ADDRESS);
  const after = q.runTranscript(call.guaranteedTranscript, CostModel.initialCostModel());
  return { ttl: intents[0].ttl as Date, stamp: stampLedger(after.state).stamp };
}

test('the stamp is one call to the fixed SendStamp: ctx, the checkpoint root, the day and the nullifier of k', async () => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES + 5);
  const bono = bonos[4];
  const day = today();
  const sent: Notification[] = [];
  const { requests, result } = await prove(c, stampCall(c, bono, 7, day), {}, sent);
  const { tx } = await result;
  const { ttl, stamp } = opened(tx);
  const registryCtx = ctxOf(c.address);
  assert.equal(hex(stamp.ctx), hex(registryCtx));
  assert.equal(stamp.day, BigInt(day));
  assert.equal(hex(stamp.nul), hex(stampPc.sendNullifier(registryCtx, bono.s, BigInt(day), 7n)));
  // Not the current root (21 leaves) but the one of the first 16, which the registry had.
  assert.equal(stamp.root.field, rootAt(c, CHECKPOINT_LEAVES));
  assert.notEqual(stamp.root.field, registryLedger(c.contractState().data).bonos.root().field);
  assert.equal(ttl.getTime(), stampTtl(day).getTime(), 'the end of the day, whatever the clock');
  assert.equal(ttl.getTime(), (day + 1) * DAY_MS);

  // Network: the indexer, then only the local proof server, which cannot redirect; the secret goes nowhere else.
  assert.deepEqual(requests.map((r) => r.url), [INDEXER, INDEXER, `${PROOF_SERVER}/check`, `${PROOF_SERVER}/prove`]);
  for (const r of requests.slice(2)) assert.deepEqual([r.init.method, r.init.redirect], ['POST', 'error']);
  assert.ok(requests.slice(0, 2).every((r) => !String(r.init.body).includes(hex(bono.s))));
  assert.ok(!tx.includes(hex(bono.s)));
  assert.deepEqual(sent.map((n: any) => n.params.stage), ['reading-state', 'building', 'proving']);
});

test('every bono below the checkpoint gets the same root, until the next group of 16 is complete', async () => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES * 2 - 1);
  const rootOf = async (b: Bono, k = 0) => opened((await (await prove(c, stampCall(c, b, k))).result).tx).stamp.root.field;
  const first = await rootOf(bonos[0]);
  assert.equal(await rootOf(bonos[15], 3), first, 'another bono of the same group, another k');
  assert.equal(await rootOf(bonos[2]), first);
  await c.issue(Plan.free); // 32 leaves: a new checkpoint for everyone
  assert.equal(await rootOf(bonos[0]), rootAt(c, CHECKPOINT_LEAVES * 2));
  assert.notEqual(await rootOf(bonos[0]), first);
});

test('a bono past the last complete group waits (checkpoint-pending): nothing is proved', async () => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES + 3);
  const { requests, result } = await prove(c, stampCall(c, bonos[CHECKPOINT_LEAVES], 0));
  assert.deepEqual(await appError(result), { code: codes.CALL_REJECTED, message: 'Call rejected', data: { reason: 'checkpoint-pending' } });
  assert.ok(requests.every((r) => r.url === INDEXER));
  const few = await registry(5);
  const early = await prove(few.c, stampCall(few.c, few.bonos[0], 0));
  assert.deepEqual((await appError(early.result)).data, { reason: 'checkpoint-pending' }, 'fewer than 16 leaves: no checkpoint yet');
});

test('a quota spent or a leaf that is not a bono is CALL_REJECTED with its reason, before proving', async () => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES);
  const free = bonos[1];
  const paid = bonos[0];
  for (const [call, reason] of [
    [stampCall(c, free, 50), 'no-sends-left'],
    [stampCall(c, paid, 1000), 'no-sends-left'],
    [stampCall(c, { ...free, s: new Uint8Array(32).fill(9) }, 0), 'not-a-bono'],
    [stampCall(c, { ...free, plan: Plan.paid }, 0), 'not-a-bono'],
  ] as const) {
    const { requests, result } = await prove(c, call);
    assert.deepEqual((await appError(result)).data, { reason }, JSON.stringify(call.sendIndex));
    assert.ok(requests.every((r) => r.url === INDEXER), 'nothing goes to the proof server');
  }
  // The last of each quota is fine.
  assert.ok((await (await prove(c, stampCall(c, free, 49))).result).tx);
});

test('fresh state and the ratchet as in contract.proveCall; malformed parameters are invalid', async () => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES);
  const behind = await prove(c, stampCall(c, bonos[0], 0, today(), { minLeafCount: CHECKPOINT_LEAVES + 1 }));
  const stale = await appError(behind.result);
  assert.equal(stale.code, codes.STALE_STATE);
  assert.equal((stale.data as any).reason, 'behind');
  const old = await prove(c, stampCall(c, bonos[0], 0), { timestamp: Date.now() - 10 * 60_000 });
  assert.equal((await appError(old.result)).code, codes.STALE_STATE);
  for (const bad of [
    { ...stampCall(c, bonos[0], 0), day: -1 },
    { ...stampCall(c, bonos[0], 0), sendIndex: 1.5 },
    { ...stampCall(c, bonos[0], 0), witnesses: { ...witnessesOf(bonos[0]), s: 'zz' } },
    { ...stampCall(c, bonos[0], 0), contractAddress: 'ad' },
    { ...stampCall(c, bonos[0], 0), witnesses: undefined },
  ]) {
    const { result } = await prove(c, bad);
    assert.equal((await appError(result)).code, codes.INVALID_PARAMS, JSON.stringify(bad));
  }
});
