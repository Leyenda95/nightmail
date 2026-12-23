// SendStamp proves against NightMailRegistry's `bonos` tree: its copies of bonoId and bonoLeaf must
// stay the registry's, or no stamp could ever match a real root. Its own hash must not collide with the registry's.
//
// The circuit itself is run here in the simulator with hostile witnesses: someone else's leaf, a plan or
// an expiry that are not the leaf's, a send number past the quota, a path of another tree, an expired bono. And the
// compiled circuit is pinned by the hash of its ZKIR (test/fixtures/stamp-zkir.sha256), so a change of the circuit
// never goes unnoticed: it changes the verifier key, and app and server must move together.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { createCircuitContext, createConstructorContext, sampleContractAddress } from '@midnight-ntwrk/compact-runtime';
import { Contract, ledger, pureCircuits as stamp } from '../managed/stamp-sim/contract/index.js';
import { type Bono, deploy, hex, NO_EXPIRY, pc, Plan, rand } from './sim.ts';

test('SendStamp computes the registry bono id and leaf, for both plans', () => {
  for (let i = 0; i < 8; i++) {
    const [ctx, s] = [rand(), rand()];
    const k = BigInt(i);
    const id = pc.bonoId(ctx, s, k);
    assert.deepEqual(stamp.bonoId(ctx, s, k), id);
    for (const plan of [Plan.free, Plan.paid]) {
      for (const validUntil of [0n, 1n, 7n, 4294967295n]) {
        assert.deepEqual(stamp.bonoLeaf(ctx, id, plan, validUntil), pc.bonoLeaf(ctx, id, plan, validUntil));
      }
    }
  }
});

test('the send quota is 50 a day free and 500 paid, and its nullifier depends on context, secret, day and number', () => {
  assert.equal(stamp.sendLimit(Plan.free), 50n);
  assert.equal(stamp.sendLimit(Plan.paid), 500n);
  const [ctx, s] = [rand(), rand()];
  const n = stamp.sendNullifier(ctx, s, 20433n, 0n);
  assert.notDeepEqual(stamp.sendNullifier(ctx, s, 20434n, 0n), n);
  assert.notDeepEqual(stamp.sendNullifier(ctx, s, 20433n, 1n), n);
  assert.notDeepEqual(stamp.sendNullifier(rand(), s, 20433n, 0n), n);
  assert.notDeepEqual(stamp.sendNullifier(ctx, rand(), 20433n, 0n), n);
});

test('the send nullifier is exactly SHA-256 of its domain string, context, secret, day and number', () => {
  const [ctx, s] = [rand(), rand()];
  const dom = Buffer.alloc(32); // zero-padded
  dom.write('nightmail:send:');
  const numbers = Buffer.alloc(8); // day and k, 4 bytes little-endian each
  numbers.writeUInt32LE(20433, 0);
  numbers.writeUInt32LE(7, 4);
  const expected = createHash('sha256').update(dom).update(ctx).update(s).update(numbers).digest();
  assert.equal(hex(stamp.sendNullifier(ctx, s, 20433n, 7n)), expected.toString('hex'));
});

test('the server identity depends on the whole domain and is no registry hash', () => {
  const domain = (text: string) => {
    const out = new Uint8Array(64);
    out.set(new TextEncoder().encode(text));
    return out;
  };
  const id = stamp.serverId(domain('nightmail.example'));
  assert.equal(id.length, 32);
  assert.notDeepEqual(stamp.serverId(domain('nightmail.exampl')), id);
  assert.notDeepEqual(stamp.serverId(domain('nightmail.example.')), id);
  // Same preimage shape as addressKey (two 64-byte blocks), another domain string: never the same value.
  assert.notDeepEqual(pc.addressKey(domain('nightmail.example')), id);
  // The exact value the app and the mail server compute outside the circuit (packages/midnight stampServerId):
  // SHA-256 of the domain string and the mail domain, each zero-padded to 64 bytes.
  const expected = createHash('sha256').update(domain('nightmail:stamp-server:')).update(domain('nightmail.example')).digest();
  assert.equal(hex(id), expected.toString('hex'));
});

// --- The circuit, with the witnesses a cheating prover would supply --------------------------------------------

const DAY = 20_800n;
type Priv = { bono: Bono; sendIndex: bigint; path: unknown };
const witnesses = {
  bonoSecret: (c: any) => [c.privateState, c.privateState.bono.s],
  bonoLeafIndex: (c: any) => [c.privateState, c.privateState.bono.k],
  bonoPlan: (c: any) => [c.privateState, c.privateState.bono.plan],
  bonoValidUntil: (c: any) => [c.privateState, c.privateState.bono.validUntil],
  sendIndex: (c: any) => [c.privateState, c.privateState.sendIndex],
  bonoPath: (c: any) => [c.privateState, c.privateState.path],
};

/** A registry with bonos and a SendStamp to call against its roots. */
async function setup() {
  const registry = await deploy();
  const contract = new Contract<Priv>(witnesses as any);
  const address = sampleContractAddress();
  const blank = { bono: { s: rand(), k: 0n, plan: Plan.free, validUntil: 0n }, sendIndex: 0n, path: undefined };
  const init = await contract.initialState(createConstructorContext(blank, '0'.repeat(64)));
  const root = () => registry.view().bonos.root();
  type Call = { bono: Bono; sendIndex?: bigint; path?: unknown; root?: unknown; day?: bigint; period?: bigint; eph?: Uint8Array; server?: Uint8Array; ctx?: Uint8Array };
  /** Runs sendStamp; by default an honest call for `bono` in the registry's current period. */
  async function send(call: Call) {
    const priv: Priv = { bono: call.bono, sendIndex: call.sendIndex ?? 0n, path: call.path ?? registry.pathNow(call.bono) };
    const cx: any = createCircuitContext({
      circuitId: 'sendStamp', contractAddress: address, coinPublicKeyOrZswapState: '0'.repeat(64),
      contractState: init.currentContractState.data, privateState: priv, time: 0,
    } as any);
    const [eph, server] = [call.eph ?? rand(), call.server ?? rand()];
    const r: any = await (contract.impureCircuits as any).sendStamp(
      cx, call.ctx ?? registry.ctx, call.root ?? root(), call.day ?? DAY, call.period ?? registry.view().period, eph, server);
    return { nul: r.result as Uint8Array, written: ledger(r.context.callContext.currentQueryContext.state).stamp, eph, server };
  }
  return { registry, send, root };
}

test('an honest stamp publishes exactly its public values and the nullifier of its secret, day and number', async () => {
  const { registry, send, root } = await setup();
  for (let i = 0; i < 5; i++) await registry.issue(Plan.free);
  const bono = await registry.issue(Plan.free);
  const sent = await send({ bono, sendIndex: 7n });
  assert.deepEqual(sent.nul, stamp.sendNullifier(registry.ctx, bono.s, DAY, 7n));
  const w = sent.written;
  assert.equal(hex(w.ctx), hex(registry.ctx));
  assert.equal(w.root.field, root().field);
  assert.equal(w.day, DAY);
  assert.deepEqual(w.nul, sent.nul);
  assert.equal(w.period, 0n);
  assert.deepEqual(w.eph, sent.eph);
  assert.deepEqual(w.server, sent.server);
  // Another envelope or server: the same nullifier (the quota is not per envelope), other public values.
  const again = await send({ bono, sendIndex: 7n });
  assert.deepEqual(again.nul, sent.nul);
  assert.notDeepEqual(again.written.eph, w.eph);
});

test('the quota is the plan of the leaf: the last number passes, the next and any larger one do not', async () => {
  const { registry, send } = await setup();
  const [free, paid] = [await registry.issue(Plan.free), await registry.buy()];
  await send({ bono: free, sendIndex: 49n });
  await send({ bono: paid, sendIndex: 499n });
  for (const sendIndex of [50n, 51n, 499n, 500n, 2n ** 32n - 1n]) {
    await assert.rejects(send({ bono: free, sendIndex }), /No sends left/);
  }
  for (const sendIndex of [500n, 1000n, 2n ** 32n - 1n]) await assert.rejects(send({ bono: paid, sendIndex }), /No sends left/);
});

test('a free bono cannot claim the paid quota, nor another expiry: the leaf would not be the one in the tree', async () => {
  const { registry, send } = await setup();
  const free = await registry.issue(Plan.free);
  for (const forged of [{ ...free, plan: Plan.paid }, { ...free, validUntil: NO_EXPIRY }, { ...free, validUntil: free.validUntil + 1n }, { ...free, k: 1n }]) {
    // The honest path of the real leaf: it is for another leaf than the one the claims rebuild.
    await assert.rejects(send({ bono: forged, sendIndex: 60n, path: registry.pathNow(free) }), /Path is for another bono/);
    // A path at the real position claiming the forged leaf: its root is not the tree's.
    await assert.rejects(send({ bono: forged, sendIndex: 0n, path: registry.pathClaiming(free, forged) }), /Not a bono/);
  }
});

test('without a bono: someone else\'s path, a path of another tree and a made-up root are refused', async () => {
  const { registry, send, root } = await setup();
  const victim = await registry.buy();
  const attacker: Bono = { s: rand(), k: 0n, plan: Plan.paid, validUntil: victim.validUntil }; // never issued
  await assert.rejects(send({ bono: attacker, path: registry.pathNow(victim) }), /Path is for another bono/);
  await assert.rejects(send({ bono: attacker, path: registry.pathClaiming(victim, attacker) }), /Not a bono/);
  // A tree of the attacker's own (another registry) where the leaf does exist: not this registry's root.
  const own = await deploy({ address: registry.address });
  const planted = await own.issue(Plan.paid, attacker.s);
  await assert.rejects(send({ bono: planted, path: own.pathNow(planted) }), /Not a bono/);
  // ...unless the root given is that tree's: the proof holds, and it is the server that refuses the root.
  const foreign = await send({ bono: planted, path: own.pathNow(planted), root: own.view().bonos.root() });
  assert.notEqual(foreign.written.root.field, root().field);
  // A bono of another deployment (another ctx) is not one of this registry, even with this registry's ctx claimed.
  const other = await deploy();
  const theirs = await other.issue(Plan.paid);
  await assert.rejects(send({ bono: theirs, path: other.pathNow(theirs), root: other.view().bonos.root() }), /Path is for another bono/);
});

test('a path against an earlier root holds for that root only', async () => {
  const { registry, send, root } = await setup();
  const bono = await registry.issue(Plan.free);
  const [oldRoot, oldPath] = [root(), registry.pathNow(bono)];
  await registry.issue(Plan.free);
  await send({ bono, path: oldPath, root: oldRoot });
  await assert.rejects(send({ bono, path: oldPath }), /Not a bono/);
  await assert.rejects(send({ bono, root: oldRoot }), /Not a bono/);
});

test('an expired bono gives no stamp: good through validUntil, not in the period after it', async () => {
  const { registry, send } = await setup();
  const bono = await registry.issue(Plan.paid); // period 0: good in 0 and 1
  assert.equal(bono.validUntil, 1n);
  await send({ bono, period: 0n });
  await send({ bono, period: 1n });
  for (const period of [2n, 3n, 2n ** 32n - 1n]) await assert.rejects(send({ bono, period }), /Bono expired/);
  // Claiming a later expiry changes the leaf.
  await assert.rejects(send({ bono: { ...bono, validUntil: 9n }, period: 2n, path: registry.pathNow(bono) }), /Path is for another bono/);
  // Renewed with another leaf of the same secret: stamps again, with the same nullifiers (no extra quota).
  await registry.advancePeriod();
  await registry.advancePeriod();
  const renewed = await registry.issue(Plan.paid, bono.s, 1n);
  const [before, after] = [await send({ bono, period: 1n, sendIndex: 3n }), await send({ bono: renewed, sendIndex: 3n })];
  assert.equal(after.written.period, 2n);
  assert.deepEqual(after.nul, before.nul);
  // A leaf from before periods (noExpiry) is good in any period.
  assert.equal(pc.noExpiry(), NO_EXPIRY);
});

test('two leaves of one secret share the quota: the nullifier ignores the leaf and the plan', async () => {
  const { registry, send } = await setup();
  const free = await registry.issue(Plan.free);
  const paid = await registry.issue(Plan.paid, free.s, 1n);
  const [a, b] = [await send({ bono: free, sendIndex: 12n }), await send({ bono: paid, sendIndex: 12n })];
  assert.deepEqual(a.nul, b.nul);
  assert.notDeepEqual((await send({ bono: paid, sendIndex: 13n })).nul, a.nul);
  assert.notDeepEqual((await send({ bono: paid, sendIndex: 12n, day: DAY + 1n })).nul, a.nul);
});

test('the compiled circuit is the pinned one (its ZKIR hash)', { skip: !existsSync(new URL('../managed/stamp/zkir/sendStamp.zkir', import.meta.url)) && 'contracts not compiled with keys (npm run compile -w contracts)' }, () => {
  const zkir = readFileSync(new URL('../managed/stamp/zkir/sendStamp.zkir', import.meta.url));
  const pinned = readFileSync(new URL('./fixtures/stamp-zkir.sha256', import.meta.url), 'utf8').trim();
  assert.equal(createHash('sha256').update(zkir).digest('hex'), pinned,
    'SendStamp changed: its verifier key changes too (see packages/midnight/stamp/README.md), then update this hash');
});
