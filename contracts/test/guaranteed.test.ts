// Which part of the transaction (guaranteed or fallible) each circuit runs in, and with what margin.
// midnight-js (and the sidecar) split a call's transcript with the ledger's `partitionTranscripts`, using
// the chain's ledger parameters; it only cuts at `ckpt` operations (kernel.checkpoint()). This contract
// has none, so the split is all-or-nothing: the whole transcript goes to the guaranteed part if it fits
// its budget, otherwise all of it goes to the fallible part. Effects are never left half-applied.
// - Guaranteed part: a failure is a node rejection before the block, with no fee.
// - Fallible part: a failing transaction lands in a block and pays a fee (with no effects). The relayer
//   refuses those (`fallible-transcript`): the operator would pay for users' failures.
//
// Costs are checked against the cost model of the real chain (fixtures/devnet-ledger-parameters.json,
// captured from the local devnet), not only `LedgerParameters.initialParameters()`: the chain's is 2-3x
// heavier and the guaranteed budget does not grow with the state, while the cost of the Map/Set accesses
// does. The two circuits the relayer forwards are measured against registries pre-filled to realistic
// sizes (test/cost.ts explains how the budget is measured).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { CompactTypeBytes } from '@midnight-ntwrk/compact-runtime';
import { budgetUsage, callOf, devnetParams, fillMap, findMap, initialParams, seededRand, partitionProgram, type Usage } from './cost.ts';
import { deploy, pc, Plan, PRICE, rand } from './sim.ts';

const CIRCUITS = ['issueBono', 'buyBono', 'setPrice', 'advancePeriod', 'createAlias', 'registerMailbox'];
/** Circuits whose transcript went through `partition` (and its `ckpt` check). */
const partitioned = new Set<string>();

/** What midnight-js builds for an executed call: [guaranteed, fallible]. */
function partition(executed: any, params: any) {
  const { circuitId, program, context } = callOf(executed);
  // The all-or-nothing invariant: without `ckpt` there is nowhere to cut the transcript.
  assert.ok(!program.includes('ckpt'), `${circuitId}: its transcript has a ckpt`);
  partitioned.add(circuitId);
  const [guaranteed, fallible] = partitionProgram(context, program, params);
  return { guaranteed, fallible, ops: program.length };
}

function assertAllGuaranteed(label: string, executed: any, params: any) {
  const p = partition(executed, params);
  assert.equal(p.fallible, undefined, `${label}: has a fallible part`);
  assert.equal(p.guaranteed?.program.length, p.ops, `${label}: the guaranteed part is not the whole transcript`);
}

for (const [name, params] of [['initial', initialParams()], ['devnet', devnetParams()]] as const) {
  test(`${name} parameters: no fallible part in buyBono (both branches), setPrice and the user circuits on a small registry`, async () => {
    const c = await deploy();
    const buy = (value: bigint) =>
      c.runFull('buyBono', {}, { nonce: rand(), color: c.paymentColor, value }, pc.bonoId(c.ctx, rand(), 0n));
    for (let i = 0; i < 40; i++) await c.issue(Plan.free); // a populated tree, not an empty contract
    const bono = await c.issue(Plan.paid);

    assertAllGuaranteed('buyBono at the current price', await buy(PRICE), params);
    assertAllGuaranteed('setPrice', await c.runFull('setPrice', { opSk: c.opSk }, 50n, c.time() + pc.oldPriceGrace()), params);
    assertAllGuaranteed('buyBono at the old price', await buy(PRICE), params); // the long branch: map lookup and block time
    assertAllGuaranteed('buyBono at the new price', await buy(50n), params);
    assertAllGuaranteed('setPrice (second change)', await c.runFull('setPrice', { opSk: c.opSk }, 70n, c.time() + pc.oldPriceGraceMax()), params);
    assertAllGuaranteed('buyBono with two old prices', await buy(50n), params);
    assertAllGuaranteed('advancePeriod', await c.runFull('advancePeriod', { opSk: c.opSk }), params);
    assertAllGuaranteed('buyBono in the next period', await buy(50n), params);

    assertAllGuaranteed('createAlias', await c.runFull('createAlias', { bono, j: 0n }, rand(), rand()), params);
    const m = c.mailbox('ana', bono, 0n);
    assertAllGuaranteed('registerMailbox', await c.runFull('registerMailbox', { bono, j: 0n }, m.name, m.encPk, m.authPk, m.nameCipher), params);
  });

  // issueBono (operator only, sent by its own queue, never relayed): all or nothing on either side. With
  // the initial parameters it sits right at the edge (an empty tree just fits, 40 leaves do not); with
  // the chain's it goes ENTIRELY to the fallible part, so an issueBono failing on chain lands in a block
  // and pays a fee, with no half-applied effects. If the devnet side changes, revisit the fee margin.
  test(`${name} parameters: issueBono goes ENTIRELY to ${name === 'devnet' ? 'the fallible part' : 'one part'} (all or nothing)`, async () => {
    const c = await deploy();
    for (const leaves of [0, 40]) {
      for (let i = 0; i < leaves; i++) await c.issue(Plan.free);
      const p = partition(await c.runFull('issueBono', { opSk: c.opSk }, pc.bonoId(c.ctx, rand(), 0n), Plan.free), params);
      if (name === 'devnet') assert.equal(p.guaranteed, undefined, 'issueBono now fits in the guaranteed part on devnet: update this test');
      const parts = [p.guaranteed, p.fallible].filter((x) => x !== undefined);
      assert.equal(parts.length, 1, `${leaves} leaves: issueBono is split between both parts`);
      assert.equal(parts[0].program.length, p.ops, `${leaves} leaves: one part is the whole transcript`);
    }
  });
}

// --- Margin on the real cost model as the registry grows ---------------------------------------------

/**
 * Entries added to each growing collection (slotNullifiers, addresses and the roots history of bonos)
 * and what each size must meet. The hard rule is the relayer's: every call goes entirely to the
 * guaranteed part (the real partition, not the measured share). `maxUsage` adds a margin for the cost
 * model getting heavier. Measured on 2026-12-01 (worst of many samples): registerMailbox 60 % / 87 % /
 * ~101 % / ~105 % with 0 / 100 / 1k / 10k, createAlias 54 % / 80 % / 86 % / 95 %. So: margin up to 100
 * entries; 1k and 10k are only measured (a rare deep trie path reaches the limit at 1k, and some
 * registrations already go to the fallible part at 10k). The registries are filled with fixed seeds, so
 * the filler is the same on every run (the sample entries still vary: at 100 entries the worst case over
 * 12 runs was 87 %, so the limit is 95 %). The measured budget is exact up to one padding step (~3 %),
 * hence a share slightly over 100 % can still be guaranteed.
 */
const ALL_SIZES: { size: number; mustBeGuaranteed: boolean; maxUsage?: number; big?: boolean }[] = [
  { size: 0, mustBeGuaranteed: true, maxUsage: 0.95 },
  { size: 100, mustBeGuaranteed: true, maxUsage: 0.95 },
  { size: 1000, mustBeGuaranteed: false },
  { size: 10_000, mustBeGuaranteed: false, big: true },
];
/** Mutation testing (scripts/mutate.ts) runs the suite once per mutant: only the small, asserted sizes. */
const QUICK = process.env['NIGHTMAIL_MUTANTS'] === '1';
/** The 10k case is slow: only with NIGHTMAIL_COST_10K=1. */
const WITH_10K = process.env['NIGHTMAIL_COST_10K'] === '1';
const SIZES = ALL_SIZES.filter((s) => (QUICK ? s.size <= 100 : !s.big || WITH_10K));
/** New keys land at random depths of the tries: each circuit is measured on this many fresh registries… */
const REGISTRIES = QUICK ? 1 : 2;
/** …and this many calls on each (the paid plan has 4 mailbox slots left after the first mailbox). */
const SAMPLES = 4;

const BYTES32 = new CompactTypeBytes(32);
const key32 = (b: Uint8Array) => ({ value: BYTES32.toValue(b), alignment: BYTES32.alignment() }) as any;

/**
 * A registry with `size` extra entries in each collection the two circuits touch. One real bono, alias
 * and mailbox are created first (they give each collection a sample entry and locate it in the state);
 * the rest are random keys, as hashes are.
 */
async function registryOf(size: number, seed: string) {
  const c = await deploy();
  const bono = await c.issue(Plan.paid);
  await c.alias(bono, 0n);
  const first = c.mailbox(`first${size}`, bono, 0n);
  await c.register(first);
  c.editState((root) => {
    const at = (has: (m: any) => boolean, what: string) => findMap(root, has) ?? assert.fail(`no ${what} in the state`);
    const addresses = at((m) => m.get(key32(first.addrKey)) !== undefined, 'addresses map');
    const nullifiers = at((m) => m.get(key32(first.slotNul)) !== undefined, 'slotNullifiers set');
    const roots = at((m) => m.keys()[0]?.alignment[0]?.value?.tag === 'field', 'bonos roots history');
    // Fixed seed: the same keys (so the same trie depths) on every run.
    const rng = seededRand(seed);
    return [addresses, nullifiers, roots].reduce((r, path) => fillMap(r, path, size, rng), root);
  });
  // A fresh slot per call (the paid plan has 5 mailboxes and 20 aliases); the calls are not applied.
  let alias = 1n, mailbox = 1n;
  return {
    createAlias: () => c.prove('createAlias', { bono, j: alias++ }, rand(), rand()),
    registerMailbox: () => {
      const m = c.mailbox(`n${size}x${mailbox}`, bono, mailbox++);
      return c.prove('registerMailbox', { bono, j: m.j }, m.name, m.encPk, m.authPk, m.nameCipher);
    },
  };
}

const budgets = new Map<string, number>();
const worst = new Map<string, Usage>();

const fallibleCount = new Map<string, number>();
const pct = (u: Usage) => `${(u.usage * 100).toFixed(1)}%`;

for (const { size, mustBeGuaranteed, maxUsage } of SIZES) {
  const rule = !mustBeGuaranteed ? 'measured only' : maxUsage ? `always guaranteed, at most ${maxUsage * 100}% of the budget` : 'always guaranteed';
  test(`devnet cost model, ${size} entries per collection: registerMailbox and createAlias (${rule})`, async () => {
    const params = devnetParams();
    const failures: string[] = [];
    for (let reg = 0; reg < REGISTRIES; reg++) {
      const r = await registryOf(size, `registry-${size}-${reg}`);
      for (const circuit of ['createAlias', 'registerMailbox'] as const) {
        for (let i = 0; i < SAMPLES; i++) {
          const executed = await r[circuit]();
          // The budget depends on the transaction's size, not on the state: measured once, on the smallest.
          const u = budgetUsage(executed, params, budgets.get(circuit));
          if (!budgets.has(circuit)) budgets.set(circuit, u.budgetUs);
          const k = `${circuit}@${size}`;
          if (!worst.has(k) || u.usage > worst.get(k)!.usage) worst.set(k, u);
          if (!u.guaranteed) fallibleCount.set(k, (fallibleCount.get(k) ?? 0) + 1);
          if ((mustBeGuaranteed && !u.guaranteed) || (maxUsage !== undefined && u.usage > maxUsage)) {
            failures.push(`${circuit}: ${u.costUs.toFixed(0)} of ${u.budgetUs.toFixed(0)} µs = ${pct(u)}${u.guaranteed ? '' : ' (FALLIBLE)'}`);
          }
        }
      }
    }
    assert.deepEqual(failures, [], `${size} entries: ${rule}`);
  });
}

// --- buyBono as the registry grows (the sponsor pays for purchases) -------------------------------------
//
// The payer pays for a purchase only if it runs entirely in the guaranteed part (relayer and payer both refuse a
// fallible transcript), so a purchase that stops fitting is a purchase nobody can make. What grows for buyBono is the
// roots history of the `bonos` tree (one root per inserted leaf); the price branch adds work too (the old price is a map
// lookup plus a time check). Measured in the 4.0 rehearsal (worst of 2 x 4 samples):
// current price 72 / 76 / 77 / 77 %, old price 79 / 82 / 79 / 84 % with 0 / 100 / 1k / 10k roots, against the budget
// of the shape the ledger derives (one Zswap output, ~13.5 ms). Unlike the two circuits above, it is asserted at every
// size run: always guaranteed and at most 95 % (a margin for the cost model getting heavier).
const BUY_MAX_USAGE = 0.95;
/** Each (size, branch) runs on this many fresh registries, `SAMPLES` purchases each. */
const BUY_REGISTRIES = QUICK ? 1 : 2;

for (const { size } of SIZES) {
  for (const branch of ['current price', 'old price'] as const) {
    test(`devnet cost model, ${size} roots in the bonos history: buyBono at the ${branch} (always guaranteed, at most ${BUY_MAX_USAGE * 100}% of the budget)`, async () => {
      const params = devnetParams();
      const failures: string[] = [];
      for (let reg = 0; reg < BUY_REGISTRIES; reg++) {
        const c = await deploy();
        for (let i = 0; i < 40; i++) await c.issue(Plan.free); // a populated tree, not an empty contract
        if (branch === 'old price') await c.runFull('setPrice', { opSk: c.opSk }, 50n, c.time() + pc.oldPriceGrace());
        c.editState((root) => {
          const roots = findMap(root, (m) => m.keys()[0]?.alignment[0]?.value?.tag === 'field') ?? assert.fail('no bonos roots history in the state');
          return fillMap(root, roots, size, seededRand(`buy-${size}-${branch}-${reg}`));
        });
        for (let i = 0; i < SAMPLES; i++) {
          const executed = await c.prove('buyBono', {}, { nonce: rand(), color: c.paymentColor, value: PRICE }, pc.bonoId(c.ctx, rand(), 0n));
          const u = budgetUsage(executed, params, budgets.get('buyBono'));
          if (!budgets.has('buyBono')) budgets.set('buyBono', u.budgetUs);
          const k = `buyBono (${branch})@${size}`;
          if (!worst.has(k) || u.usage > worst.get(k)!.usage) worst.set(k, u);
          if (!u.guaranteed) fallibleCount.set(k, (fallibleCount.get(k) ?? 0) + 1);
          if (!u.guaranteed || u.usage > BUY_MAX_USAGE) {
            failures.push(`${u.costUs.toFixed(0)} of ${u.budgetUs.toFixed(0)} µs = ${pct(u)}${u.guaranteed ? '' : ' (FALLIBLE)'}`);
          }
        }
      }
      assert.deepEqual(failures, [], `${size} roots, ${branch}`);
    });
  }
}

// The largest cost factor for buyBono is where its leaf lands in the `bonos` tree (63 to 86 % in the 4.0 rehearsal):
// worst just before a power of two (2^k - 1), when the insert rewrites the most nodes. The factors add up, so each
// branch walks the positions on one registry and, at the last one, also measures with 1000 extra roots in the history.
// Measured (worst of 4, 2026-12-06): current price 74 / 79 / 82-85 / 82 % at 15 / 255 / 1023 / 4095, old price
// 76-78 / 81-84 / 84-87 / 86 %. Issuing up to 1023 and 4095 takes minutes: only with NIGHTMAIL_COST_10K=1.
const LEAF_POSITIONS = QUICK ? [15] : WITH_10K ? [15, 255, 1023, 4095] : [15, 255];

for (const branch of ['current price', 'old price'] as const) {
  test(`devnet cost model, leaf positions ${LEAF_POSITIONS.join(', ')} (+1000 roots at the last): buyBono at the ${branch} (always guaranteed, at most ${BUY_MAX_USAGE * 100}%)`, async () => {
    const params = devnetParams();
    const failures: string[] = [];
    const c = await deploy();
    if (branch === 'old price') await c.runFull('setPrice', { opSk: c.opSk }, 50n, c.time() + pc.oldPriceGrace());
    let leaves = 0;
    const measure = async (label: string) => {
      for (let i = 0; i < SAMPLES; i++) {
        const executed = await c.prove('buyBono', {}, { nonce: rand(), color: c.paymentColor, value: PRICE }, pc.bonoId(c.ctx, rand(), 0n));
        const u = budgetUsage(executed, params, budgets.get('buyBono'));
        if (!budgets.has('buyBono')) budgets.set('buyBono', u.budgetUs);
        const k = `buyBono (${branch})@leaf ${label}`;
        if (!worst.has(k) || u.usage > worst.get(k)!.usage) worst.set(k, u);
        if (!u.guaranteed) fallibleCount.set(k, (fallibleCount.get(k) ?? 0) + 1);
        if (!u.guaranteed || u.usage > BUY_MAX_USAGE) {
          failures.push(`leaf ${label}: ${u.costUs.toFixed(0)} of ${u.budgetUs.toFixed(0)} µs = ${pct(u)}${u.guaranteed ? '' : ' (FALLIBLE)'}`);
        }
      }
    };
    for (const position of LEAF_POSITIONS) {
      for (; leaves < position; leaves++) await c.issue(Plan.free);
      await measure(String(position));
    }
    c.editState((root) => {
      const roots = findMap(root, (m) => m.keys()[0]?.alignment[0]?.value?.tag === 'field') ?? assert.fail('no bonos roots history in the state');
      return fillMap(root, roots, 1000, seededRand(`leaf-${branch}`));
    });
    await measure(`${leaves} +1000 roots`);
    assert.deepEqual(failures, [], branch);
  });
}

test('cost table (informative): worst share of the guaranteed budget, and fallible calls, per size', (t) => {
  for (const [k, u] of worst) {
    t.diagnostic(`${k}: ${u.costUs.toFixed(0)}/${u.budgetUs.toFixed(0)} µs = ${pct(u)}, fallible ${fallibleCount.get(k) ?? 0}/${REGISTRIES * SAMPLES}`);
  }
});

test('no circuit has a ckpt: the partition of any transcript is all or nothing', () => {
  // The transcripts run by the first tests already checked this, one per circuit.
  assert.deepEqual([...partitioned].sort(), [...CIRCUITS].sort(), 'the transcript of some circuit is not checked');
  // Nor is there a ckpt in a branch those tests did not run: the compiled contract emits none.
  const compiled = readFileSync(new URL('../managed/registry-sim/contract/index.js', import.meta.url), 'utf8');
  assert.ok(!compiled.includes('ckpt'), 'the compiled contract emits a ckpt (kernel.checkpoint())');
  assert.ok(compiled.includes('popeq'), 'the compiled contract no longer uses the expected operation names');
});
