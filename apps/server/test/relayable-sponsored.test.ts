// What the payer pays for (chain/relayable.ts `screenSponsored`): plain calls (unsealed, no offers),
// sealed purchases (buyBono with the exact purchase offer) and test-token mints (exact mint offer, bounded amount), all
// balanced except for DUST and all in the guaranteed part. Doubles with the ledger-v9 field names, plus the real sealed
// purchase and the real paid mint from the 4.0 rehearsal (devnet, test/fixtures/).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { NotAClientTxError, readClientTx, withClientTx } from '../src/chain/clientTx.ts';
import {
  balanced, guaranteedOnly, MAX_MINT_AMOUNT, MAX_PURCHASE_INPUTS, mintOfferProblem, purchaseOfferProblem, screenSponsored,
  type SponsoredContracts, type TxShape,
} from '../src/chain/relayable.ts';

const REGISTRY = 'ab'.repeat(32);
const TOKEN = { address: 'cd'.repeat(32), color: 'ef'.repeat(32) };
const CONTRACTS: SponsoredContracts = { registry: REGISTRY, token: TOKEN };
const SHIELDED = { tag: 'shielded', raw: TOKEN.color };
const DUST = { tag: 'dust', raw: undefined };

const user = () => ({ contractAddress: undefined });
const toRegistry = () => ({ contractAddress: REGISTRY });
const call = (address: string, entryPoint: string, o: object = {}) => ({ address, entryPoint, guaranteedTranscript: {}, fallibleTranscript: undefined, ...o });
const zero = () => new Map<unknown, bigint>();

/** A purchase as the user seals it: 1 input, the price to the registry and the change back, nothing left over. */
function purchase(o: { offer?: object; call?: object; intent?: object; tx?: object; imbalances?: (s: number) => Map<unknown, bigint> } = {}): TxShape {
  return {
    intents: new Map([[17, { actions: [call(REGISTRY, 'buyBono', o.call)], ...o.intent }]]),
    guaranteedOffer: { inputs: [user()], outputs: [user(), toRegistry()], transients: [], deltas: new Map(), ...o.offer },
    imbalances: o.imbalances ?? zero,
    ...o.tx,
  };
}

/** A mint of `amount` to the user (the shielded imbalance is there, at 0, as on the devnet). */
function mint(amount = 100n, o: { offer?: object; imbalances?: (s: number) => Map<unknown, bigint> } = {}): TxShape {
  return {
    intents: new Map([[42, { actions: [call(TOKEN.address, 'mint')] }]]),
    guaranteedOffer: { inputs: [], outputs: [user()], transients: [], deltas: new Map([[TOKEN.color, -amount]]), ...o.offer },
    imbalances: o.imbalances ?? (() => new Map([[SHIELDED, 0n]])),
  };
}

const plainCall = (o: object = {}): TxShape => ({ intents: new Map([[3, { actions: [call(REGISTRY, 'createAlias')], ...o }]]) });

test('screenSponsored: a plain unsealed call → call; sealed → wrong-stage (that path is unchanged: unsealed only)', () => {
  assert.deepEqual(screenSponsored(plainCall(), 'Unbound', CONTRACTS), { kind: 'call', stage: 'Unbound' });
  assert.equal(screenSponsored(plainCall(), 'Finalized', CONTRACTS), 'wrong-stage');
});

test('screenSponsored: a sealed purchase in the exact shape → purchase; unsealed → wrong-stage', () => {
  assert.deepEqual(screenSponsored(purchase(), 'Finalized', CONTRACTS), { kind: 'purchase', stage: 'Finalized' });
  assert.equal(screenSponsored(purchase(), 'Unbound', CONTRACTS), 'wrong-stage');
});

test('screenSponsored: a mint, sealed or not → mint; off test networks (no token) → zswap-offer', () => {
  assert.deepEqual(screenSponsored(mint(), 'Finalized', CONTRACTS), { kind: 'mint', stage: 'Finalized' });
  assert.deepEqual(screenSponsored(mint(), 'Unbound', CONTRACTS), { kind: 'mint', stage: 'Unbound' });
  assert.equal(screenSponsored(mint(), 'Finalized', { registry: REGISTRY, token: null }), 'zswap-offer');
});

test('screenSponsored: an offer on any other call or contract → zswap-offer (registerMailbox, another registry, buyBono on the token)', () => {
  const offer = purchase().guaranteedOffer;
  for (const c of [call(REGISTRY, 'registerMailbox'), call('99'.repeat(32), 'buyBono'), call(TOKEN.address, 'buyBono'), call(REGISTRY, 'mint')]) {
    assert.equal(screenSponsored({ intents: new Map([[1, { actions: [c] }]]), guaranteedOffer: offer, imbalances: zero }, 'Finalized', CONTRACTS), 'zswap-offer', `${c.entryPoint}`);
  }
  assert.equal(screenSponsored(purchase(), 'Finalized', { registry: null, token: TOKEN }), 'zswap-offer', 'no registry deployed');
});

test('screenSponsored: a purchase that is not exactly one intent with one call → zswap-offer', () => {
  const two = purchase();
  two.intents!.set(18, { actions: [] });
  assert.equal(screenSponsored(two, 'Finalized', CONTRACTS), 'zswap-offer', 'a second intent');
  const twoCalls = purchase();
  twoCalls.intents!.get(17)!.actions = [call(REGISTRY, 'buyBono'), call(REGISTRY, 'buyBono')];
  assert.equal(screenSponsored(twoCalls, 'Finalized', CONTRACTS), 'zswap-offer', 'two calls');
});

test('screenSponsored: anything fallible → refused (fallible transcript, fallible Zswap offer)', () => {
  assert.equal(screenSponsored(purchase({ call: { fallibleTranscript: {} } }), 'Finalized', CONTRACTS), 'fallible-transcript');
  assert.equal(screenSponsored(plainCall({ actions: [call(REGISTRY, 'createAlias', { fallibleTranscript: {} })] }), 'Unbound', CONTRACTS), 'fallible-transcript');
  assert.equal(screenSponsored(purchase({ tx: { fallibleOffer: new Map([[1, {}]]) } }), 'Finalized', CONTRACTS), 'zswap-offer');
  assert.equal(screenSponsored({ ...mint(), fallibleOffer: new Map([[1, {}]]) }, 'Finalized', CONTRACTS), 'zswap-offer');
});

test('screenSponsored: client DUST actions or unshielded offers on a purchase or a mint → refused like on any call', () => {
  assert.equal(screenSponsored(purchase({ intent: { dustActions: {} } }), 'Finalized', CONTRACTS), 'dust-actions');
  assert.equal(screenSponsored(purchase({ intent: { guaranteedUnshieldedOffer: {} } }), 'Finalized', CONTRACTS), 'unshielded-offer');
  assert.equal(screenSponsored(purchase({ intent: { fallibleUnshieldedOffer: {} } }), 'Finalized', CONTRACTS), 'unshielded-offer');
  assert.equal(screenSponsored({ ...purchase(), rewards: {} }, 'Finalized', CONTRACTS), 'no-call');
});

test('purchase offer: 1 to 6 inputs, the price to the registry, at most one change output, nothing else', () => {
  const offer = (o: object) => ({ inputs: [user()], outputs: [toRegistry(), user()], transients: [], deltas: new Map(), ...o });
  const ok = (o: object) => purchaseOfferProblem(offer(o), REGISTRY);
  assert.equal(MAX_PURCHASE_INPUTS, 6);
  assert.equal(ok({}), null);
  assert.equal(ok({ outputs: [toRegistry()] }), null, 'no change');
  assert.equal(ok({ inputs: Array.from({ length: 6 }, user) }), null, 'six inputs');
  assert.equal(ok({ inputs: Array.from({ length: 7 }, user) }), 'bad-offer', 'seven inputs');
  assert.equal(ok({ inputs: [] }), 'bad-offer', 'no input: unpaid');
  assert.equal(ok({ inputs: [toRegistry()] }), 'bad-offer', 'spends a contract coin');
  assert.equal(ok({ outputs: [user()] }), 'bad-offer', 'nothing to the registry');
  assert.equal(ok({ outputs: [toRegistry(), toRegistry()] }), 'bad-offer', 'twice to the registry');
  assert.equal(ok({ outputs: [toRegistry(), user(), user()] }), 'bad-offer', 'two change outputs');
  assert.equal(ok({ outputs: [toRegistry(), { contractAddress: '99'.repeat(32) }] }), 'bad-offer', 'to another contract');
  assert.equal(ok({ transients: [{}] }), 'bad-offer', 'a transient');
  assert.equal(ok({ deltas: new Map([[TOKEN.color, 5n]]) }), 'bad-offer', 'value left over');
  assert.equal(ok({ deltas: new Map([[TOKEN.color, 0n]]) }), null, 'a zero delta is no delta');
});

test('mint offer: one output to the user, no inputs, a negative delta in the token color of at most 1000 units', () => {
  const offer = (o: object) => ({ inputs: [], outputs: [user()], transients: [], deltas: new Map([[TOKEN.color, -100n]]), ...o });
  const ok = (o: object) => mintOfferProblem(offer(o), TOKEN.color);
  assert.equal(MAX_MINT_AMOUNT, 1000n);
  assert.equal(ok({}), null);
  assert.equal(ok({ deltas: new Map([[TOKEN.color, -1000n]]) }), null, 'exactly the cap');
  assert.equal(ok({ deltas: new Map([[TOKEN.color, -1001n]]) }), 'mint-too-large');
  assert.equal(ok({ deltas: new Map([[TOKEN.color, 100n]]) }), 'bad-offer', 'positive: spends instead of minting');
  assert.equal(ok({ deltas: new Map() }), 'bad-offer', 'no delta');
  assert.equal(ok({ deltas: new Map([['11'.repeat(32), -100n]]) }), 'bad-offer', 'another color');
  assert.equal(ok({ deltas: new Map([[TOKEN.color, -100n], ['11'.repeat(32), -1n]]) }), 'bad-offer', 'two colors');
  assert.equal(ok({ inputs: [user()] }), 'bad-offer', 'an input');
  assert.equal(ok({ outputs: [user(), user()] }), 'bad-offer', 'two outputs');
  assert.equal(ok({ outputs: [{ contractAddress: REGISTRY }] }), 'bad-offer', 'to a contract');
  assert.equal(ok({ transients: [{}] }), 'bad-offer');
  assert.equal(screenSponsored(mint(5000n), 'Finalized', CONTRACTS), 'mint-too-large');
});

test('balanced: every token but DUST at 0, in segment 0 and every intent segment; unreadable → not balanced', () => {
  const asked: number[] = [];
  const tx = (m: (s: number) => Map<unknown, bigint>) => ({ intents: new Map([[17, {}], [3, {}]]), imbalances: (s: number) => { asked.push(s); return m(s); } });
  assert.equal(balanced(tx(() => new Map<unknown, bigint>([[DUST, 526n], [SHIELDED, 0n]]))), true, 'only DUST is ours to add');
  assert.deepEqual(asked.sort((a, b) => a - b), [0, 3, 17]);
  assert.equal(balanced(tx((s) => new Map(s === 17 ? [[SHIELDED, -100n]] : []))), false, 'an intent segment short');
  assert.equal(balanced(tx(() => new Map([[SHIELDED, 1n]]))), false, 'a surplus too');
  assert.equal(balanced(tx(() => new Map([[{ tag: 'unshielded', raw: 'aa' }, -1n]]))), false);
  assert.equal(balanced(tx(() => { throw new Error('invalid segment'); })), false);
  assert.equal(balanced({ intents: new Map() }), false, 'cannot be asked');
});

test('screenSponsored: an unpaid purchase (the price not covered) or an unbalanced mint → unbalanced, before any DUST', () => {
  const unpaid = purchase({ imbalances: (s) => new Map(s === 0 ? [[SHIELDED, -100n]] : []) });
  assert.equal(screenSponsored(unpaid, 'Finalized', CONTRACTS), 'unbalanced');
  assert.equal(screenSponsored(mint(100n, { imbalances: () => new Map([[SHIELDED, -100n]]) }), 'Finalized', CONTRACTS), 'unbalanced');
});

test('guaranteedOnly: a purchase or a mint is never answered early (only once final)', () => {
  assert.equal(guaranteedOnly(plainCall() as never), true);
  assert.equal(guaranteedOnly(purchase() as never), false);
  assert.equal(guaranteedOnly(mint() as never), false);
});

// --- The real transactions of the 4.0 rehearsal (devnet, 2026-12-06) -----------------------------------------------

const fixture = (name: string) => new Uint8Array(Buffer.from(readFileSync(new URL(`./fixtures/${name}`, import.meta.url), 'utf8').trim(), 'hex'));
/** The devnet contracts the rehearsal used (.data/operator/undeployed/contracts.json at the time). */
const DEVNET: SponsoredContracts = {
  registry: 'b4edbe12a09f3219032865f4997c91f3c7ea16fb3b16f9ae7f13b83f95292bc1',
  token: { address: 'd90d9b6f0d58a3c66ba510bee8bba2f03f8af227bcca33d998cc3ba134c8bbb1', color: '6f5d580db6c26c9cc92c2c391f33e41225729642b67f842b12e88b3ccb638c6e' },
};

test('real sealed purchase (21,467 bytes, 1 input + price + change): read as Finalized and paid for as a purchase', () => {
  const bytes = fixture('sealed-buybono.hex');
  assert.equal(bytes.length, 21_467);
  const { tx, stage } = readClientTx(bytes);
  assert.equal(stage, 'Finalized');
  assert.deepEqual(screenSponsored(tx as never, stage, DEVNET), { kind: 'purchase', stage: 'Finalized' });
  assert.equal(screenSponsored(tx as never, stage, { ...DEVNET, registry: 'ab'.repeat(32) }), 'zswap-offer', 'another registry');
  assert.equal(guaranteedOnly(tx as never), false, 'answered only once final');
});

test('real paid mint (the payer already added DUST): a client may not send that → dust-actions', () => {
  const { tx, stage } = readClientTx(fixture('paid-mint.hex'));
  assert.equal(stage, 'Finalized');
  assert.equal(screenSponsored(tx as never, stage, DEVNET), 'dust-actions');
});

test('withClientTx: the rules see the same through the view, and the transaction is freed afterwards', () => {
  let kept: { imbalances(segment: number): unknown } | undefined;
  const screened = withClientTx(fixture('sealed-buybono.hex'), (view, stage) => {
    kept = view;
    return screenSponsored(view as never, stage, DEVNET);
  });
  assert.deepEqual(screened, { kind: 'purchase', stage: 'Finalized' });
  assert.throws(() => kept!.imbalances(0), 'the WASM object is gone');
  assert.throws(() => withClientTx(new Uint8Array([1, 2, 3]), () => 0), NotAClientTxError);
});

// Saved by test-devnet/sponsor.devnet.ts with NIGHTMAIL_WRITE_FIXTURES=1 (devnet, 2026-12-06): a sealed mint of 100.
test('real client mint (sealed, before the payer adds DUST): the positive path of the mint rules', () => {
  const contracts = JSON.parse(readFileSync(new URL('./fixtures/client-mint.json', import.meta.url), 'utf8')) as SponsoredContracts;
  const { tx, stage } = readClientTx(fixture('client-mint.hex'));
  assert.equal(stage, 'Finalized');
  const view = tx as unknown as { guaranteedOffer: never };
  assert.equal(mintOfferProblem(view.guaranteedOffer, contracts.token!.color), null);
  assert.equal(balanced(tx as never), true);
  assert.deepEqual(screenSponsored(tx as never, stage, contracts), { kind: 'mint', stage: 'Finalized' });
  assert.equal(screenSponsored(tx as never, stage, { ...contracts, token: null }), 'zswap-offer', 'off test networks');
});

test('readClientTx: bytes that are no transaction → NotAClientTxError', () => {
  assert.throws(() => readClientTx(new Uint8Array([1, 2, 3])), NotAClientTxError);
});
