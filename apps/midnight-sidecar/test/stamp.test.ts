// stamp.checkpoint and stamp.prove with a fake chain behind net.ts (see helpers.ts): the indexer serves the state of a
// simulator registry and the proof server replies with a recorded answer. What is checked is the resulting transaction: a single call to the
// fixed SendStamp whose public transcript, applied to SendStamp's state, writes (ctx, checkpoint root, day, nullifier,
// period, envelope key, server).
// Proof validity is not checked here (the JS ledger cannot verify contract proofs): a Rust verifier on the devnet accepted a stamp made by this
// code.
import { test, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { ContractState, CostModel, QueryContext } from '@midnight-ntwrk/compact-runtime';
import { Transaction } from '@midnightntwrk/ledger-v9';
import { ctx as ctxOf, ledger as registryLedger, Plan, rootHex, stampServerId } from '@nightmail/midnight';
import { ledger as stampLedger, pureCircuits as stampPc } from '@nightmail/contracts/managed/stamp/contract/index.js';
import deploy from '../../../packages/midnight/stamp/deploy.json' with { type: 'json' };
import { setFetchForTests } from '../src/net.ts';
import { codes } from '../src/codes.ts';
import { CHECKPOINT_LEAVES, CHECKPOINT_MAX_AGE_MS, DAY_MS, STAMP_ADDRESS, stampTtl } from '../src/stamp.ts';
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
const EPH = 'e9'.repeat(32);
const DOMAIN = 'nightmail.local';
const stampCall = (c: Sim, b: Bono, sendIndex: number, day = today(), extra: object = {}) =>
  ({ contractAddress: c.address, witnesses: witnessesOf(b), day, sendIndex, eph: EPH, mailDomain: DOMAIN, ...extra });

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

type Handlers = Awaited<ReturnType<typeof ready>>;

/** `stamp.checkpoint` of the registry as it is now, on `handlers` (a sidecar of its own by default). */
async function checkpoint(c: Sim, chain: Partial<FakeChain> = {}, extra: object = {}, handlers?: Handlers, sent: Notification[] = []) {
  const state = deployedState(contractStateOf(c));
  const requests = fakeChain({ prover: replayProver('sendStamp'), ...chain, state });
  const sidecar = handlers ?? (await ready());
  const result = sidecar['stamp.checkpoint']({ contractAddress: c.address, ...extra }, ctx(undefined, sent)) as Promise<{ root: string; period: number; leaves: number }>;
  return { requests, result, sidecar };
}

/** A checkpoint of the registry as it is now, then `stamp.prove`: the requests are those of the proof alone. */
async function prove(c: Sim, call: object, chain: Partial<FakeChain> = {}, sent: Notification[] = []) {
  const read = await checkpoint(c, chain);
  await read.result;
  const state = deployedState(contractStateOf(c));
  const requests = fakeChain({ prover: replayProver('sendStamp'), ...chain, state });
  const result = read.sidecar['stamp.prove'](call, ctx(undefined, sent)) as Promise<{ tx: string; root: string; period: number }>;
  return { requests, result, sidecar: read.sidecar };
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

test('the stamp is one call to the fixed SendStamp: ctx, the checkpoint root, the day, the nullifier of k, the period, the envelope and the server', async () => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES + 5);
  const bono = bonos[4];
  const day = today();
  const sent: Notification[] = [];
  const { requests, result } = await prove(c, stampCall(c, bono, 7, day), {}, sent);
  const { tx, root, period } = await result;
  const { ttl, stamp } = opened(tx);
  const registryCtx = ctxOf(c.address);
  assert.equal(hex(stamp.ctx), hex(registryCtx));
  assert.equal(stamp.day, BigInt(day));
  assert.equal(hex(stamp.nul), hex(stampPc.sendNullifier(registryCtx, bono.s, BigInt(day), 7n)));
  // Not the current root (21 leaves) but the one of the first 16, which the registry had.
  assert.equal(stamp.root.field, rootAt(c, CHECKPOINT_LEAVES));
  assert.notEqual(stamp.root.field, registryLedger(c.contractState().data).bonos.root().field);
  assert.equal(root, rootHex(rootAt(c, CHECKPOINT_LEAVES)));
  assert.deepEqual([stamp.period, period], [0n, 0]);
  assert.equal(hex(stamp.eph), EPH);
  assert.equal(hex(stamp.server), hex(stampServerId(DOMAIN)));
  assert.equal(ttl.getTime(), stampTtl(day).getTime(), 'the end of the day, whatever the clock');
  assert.equal(ttl.getTime(), (day + 1) * DAY_MS);

  // Network: only the local proof server, which cannot redirect. Nothing is read from the indexer to make a stamp.
  assert.deepEqual(requests.map((r) => r.url), [`${PROOF_SERVER}/check`, `${PROOF_SERVER}/prove`]);
  for (const r of requests) assert.deepEqual([r.init.method, r.init.redirect], ['POST', 'error']);
  assert.ok(!tx.includes(hex(bono.s)));
  assert.deepEqual(sent.map((n: any) => n.params.stage), ['building', 'proving']);
});

test('stamp.checkpoint is the one that reads the indexer: the root of the last complete group of 16, the period and its leaves', async () => {
  const { c } = await registry(CHECKPOINT_LEAVES * 2 + 3);
  const sent: Notification[] = [];
  const { requests, result } = await checkpoint(c, {}, {}, undefined, sent);
  assert.deepEqual(await result, { root: rootHex(rootAt(c, CHECKPOINT_LEAVES * 2)), period: 0, leaves: CHECKPOINT_LEAVES * 2 });
  assert.deepEqual(requests.map((r) => r.url), [INDEXER, INDEXER]);
  assert.deepEqual(sent.map((n: any) => n.params.stage), ['reading-state']);
  await c.advancePeriod();
  assert.equal((await (await checkpoint(c)).result).period, 1);
  const few = await registry(5);
  assert.deepEqual(await (await checkpoint(few.c)).result, { root: '0'.repeat(64), period: 0, leaves: 0 }, 'fewer than 16 leaves: no checkpoint yet');
});

test('every bono below the checkpoint gets the same root, until a checkpoint reads the next complete group of 16', async () => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES * 2 - 1);
  const read = await checkpoint(c);
  await read.result;
  const rootOf = async (b: Bono, k = 0) => {
    fakeChain({ prover: replayProver('sendStamp'), state: deployedState(contractStateOf(c)) });
    return opened((await (read.sidecar['stamp.prove'](stampCall(c, b, k), ctx()) as Promise<{ tx: string }>)).tx).stamp.root.field;
  };
  const first = await rootOf(bonos[0]);
  assert.equal(first, rootAt(c, CHECKPOINT_LEAVES));
  assert.equal(await rootOf(bonos[15], 3), first, 'another bono of the same group, another k');
  assert.equal(await rootOf(bonos[2]), first);
  await c.issue(Plan.free); // 32 leaves: a new checkpoint for everyone...
  assert.equal(await rootOf(bonos[0]), first, '...once stamp.checkpoint reads it: until then, the one it read');
  await (await checkpoint(c, {}, {}, read.sidecar)).result;
  assert.equal(await rootOf(bonos[0]), rootAt(c, CHECKPOINT_LEAVES * 2));
});

test('without a checkpoint read, of this registry and recent, nothing is proved (no-checkpoint)', async (t) => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES);
  const sidecar = await ready();
  const requests = fakeChain({ prover: replayProver('sendStamp'), state: deployedState(contractStateOf(c)) });
  const tryProve = (registryOf: Sim = c) => appError(sidecar['stamp.prove'](stampCall(registryOf, bonos[0], 0), ctx()) as Promise<unknown>);
  assert.deepEqual((await tryProve()).data, { reason: 'no-checkpoint' });
  assert.equal(requests.length, 0, 'it reads nothing by itself');
  const other = await registry(CHECKPOINT_LEAVES);
  await (await checkpoint(other.c, {}, {}, sidecar)).result;
  assert.deepEqual((await tryProve()).data, { reason: 'no-checkpoint' }, 'the checkpoint of another registry');
  await (await checkpoint(c, {}, {}, sidecar)).result;
  const now = performance.now.bind(performance);
  t.mock.method(performance, 'now', () => now() + CHECKPOINT_MAX_AGE_MS + 1);
  assert.deepEqual((await tryProve()).data, { reason: 'no-checkpoint' }, 'too old');
});

test('a bono past the last complete group waits (checkpoint-pending): nothing is proved', async () => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES + 3);
  const { requests, result } = await prove(c, stampCall(c, bonos[CHECKPOINT_LEAVES], 0));
  assert.deepEqual(await appError(result), { code: codes.CALL_REJECTED, message: 'Call rejected', data: { reason: 'checkpoint-pending' } });
  assert.equal(requests.length, 0);
  const few = await registry(5);
  const early = await prove(few.c, stampCall(few.c, few.bonos[0], 0));
  assert.deepEqual((await appError(early.result)).data, { reason: 'checkpoint-pending' }, 'fewer than 16 leaves: no checkpoint yet');
});

test('a quota spent, an expired bono or a leaf that is not a bono is CALL_REJECTED with its reason, before proving', async () => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES);
  const free = bonos[1];
  const paid = bonos[0];
  for (const [call, reason] of [
    [stampCall(c, free, 50), 'no-sends-left'],
    [stampCall(c, paid, 500), 'no-sends-left'],
    [stampCall(c, { ...free, s: new Uint8Array(32).fill(9) }, 0), 'not-a-bono'],
    [stampCall(c, { ...free, plan: Plan.paid }, 0), 'not-a-bono'],
    [stampCall(c, { ...free, validUntil: 7n }, 0), 'not-a-bono'],
  ] as const) {
    const { requests, result } = await prove(c, call);
    assert.deepEqual((await appError(result)).data, { reason }, JSON.stringify(call.sendIndex));
    assert.equal(requests.length, 0, 'nothing goes to the proof server');
  }
  // The last of each quota is fine.
  assert.ok((await (await prove(c, stampCall(c, free, 49))).result).tx);
  assert.ok((await (await prove(c, stampCall(c, paid, 499))).result).tx);
  // Issued in period 0, the leaves are good in periods 0 and 1 and expired from period 2 on.
  await c.advancePeriod();
  assert.equal(opened((await (await prove(c, stampCall(c, free, 0))).result).tx).stamp.period, 1n);
  await c.advancePeriod();
  assert.deepEqual((await appError((await prove(c, stampCall(c, free, 0))).result)).data, { reason: 'expired' });
});

test('the checkpoint read has the freshness rules and the ratchet of contract.proveCall; malformed parameters are invalid', async () => {
  const { c, bonos } = await registry(CHECKPOINT_LEAVES);
  const behind = await checkpoint(c, {}, { minLeafCount: CHECKPOINT_LEAVES + 1 });
  const stale = await appError(behind.result);
  assert.equal(stale.code, codes.STALE_STATE);
  assert.equal((stale.data as any).reason, 'behind');
  const old = await checkpoint(c, { timestamp: Date.now() - 10 * 60_000 });
  assert.equal((await appError(old.result)).code, codes.STALE_STATE);
  assert.equal((await appError((await checkpoint(c, {}, { contractAddress: 'ad' })).result)).code, codes.INVALID_PARAMS);
  for (const bad of [
    { ...stampCall(c, bonos[0], 0), day: -1 },
    { ...stampCall(c, bonos[0], 0), sendIndex: 1.5 },
    { ...stampCall(c, bonos[0], 0), witnesses: { ...witnessesOf(bonos[0]), s: 'zz' } },
    { ...stampCall(c, bonos[0], 0), contractAddress: 'ad' },
    { ...stampCall(c, bonos[0], 0), witnesses: undefined },
    { ...stampCall(c, bonos[0], 0), eph: 'e9' },
    { ...stampCall(c, bonos[0], 0), eph: undefined },
    { ...stampCall(c, bonos[0], 0), mailDomain: 'NightMail.local' },
    { ...stampCall(c, bonos[0], 0), mailDomain: undefined },
  ]) {
    const { result } = await prove(c, bad);
    assert.equal((await appError(result)).code, codes.INVALID_PARAMS, JSON.stringify(bad));
  }
});
