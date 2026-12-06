// Which client transactions the public relayer accepts: exactly one call to our registry (registerMailbox
// or createAlias), moving no value, with no fallible transcript (so a failure is a node
// rejection with no fee) and a ttl that leaves time to land in a block. The node checks the proof and the
// execution. ledger-v9 shapes (their fields), as in relayable.test.ts.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { checkRelayable, intentTtlMs, RELAYABLE_CIRCUITS, TTL_MAX_AHEAD_MS, TTL_MIN_AHEAD_MS } from '../src/relayer/validate.ts';

const REGISTRY = 'ab'.repeat(32);
const NOW = 1_800_000_000_000;
const MIN = 60_000;
const call = (o: Record<string, unknown> = {}) => ({
  address: REGISTRY, entryPoint: 'createAlias', guaranteedTranscript: {}, fallibleTranscript: undefined, ...o,
});
const txOf = (...actions: object[]) => ({ intents: new Map([[7, { actions, ttl: new Date(NOW + 30 * MIN) }]]) });
const check = (tx: Parameters<typeof checkRelayable>[0]) => checkRelayable(tx, REGISTRY, NOW);

test('relayer: a call to each allowed circuit of our registry, guaranteed only → accepted', () => {
  assert.deepEqual([...RELAYABLE_CIRCUITS], ['registerMailbox', 'createAlias']);
  for (const entryPoint of RELAYABLE_CIRCUITS) assert.equal(check(txOf(call({ entryPoint }))), null, entryPoint);
});

test('relayer: the circuit name may come as bytes (ledger-v9: string | Uint8Array)', () => {
  assert.equal(check(txOf(call({ entryPoint: new TextEncoder().encode('registerMailbox') }))), null);
  assert.equal(check(txOf(call({ entryPoint: new TextEncoder().encode('issueBono') }))), 'wrong-circuit');
});

test('relayer: as bytes, neither a leading BOM nor invalid UTF-8 passes as an allowed circuit', () => {
  const bom = new Uint8Array([0xef, 0xbb, 0xbf, ...new TextEncoder().encode('createAlias')]);
  assert.equal(check(txOf(call({ entryPoint: bom }))), 'wrong-circuit', 'the BOM is not stripped');
  const invalid = new Uint8Array([...new TextEncoder().encode('createAlias'), 0xff]);
  assert.equal(check(txOf(call({ entryPoint: invalid }))), 'wrong-circuit');
});

test('relayer: another registry circuit (the operator ones, or a case variant) → wrong-circuit', () => {
  for (const entryPoint of ['issueBono', 'setPrice', 'buybono', 'createalias', 'mint', '']) {
    assert.equal(check(txOf(call({ entryPoint }))), 'wrong-circuit', entryPoint);
  }
});

test('relayer: another contract → wrong-contract', () => {
  assert.equal(check(txOf(call({ address: 'cd'.repeat(32) }))), 'wrong-contract');
});

test('relayer: with a fallible transcript (a failure would charge a fee) → fallible-transcript', () => {
  assert.equal(check(txOf(call({ fallibleTranscript: {} }))), 'fallible-transcript');
});

test('relayer: no call, two calls, two intents or an action that is not a call → not-one-call', () => {
  assert.equal(check({}), 'not-one-call');
  assert.equal(check(txOf()), 'not-one-call');
  assert.equal(check(txOf(call(), call())), 'not-one-call');
  const intent = { actions: [call()], ttl: new Date(NOW + 30 * MIN) };
  assert.equal(check({ intents: new Map([[1, intent], [2, intent]]) }), 'not-one-call');
  const deploy = { address: REGISTRY }; // a deploy or maintenance update has no entryPoint
  assert.equal(check(txOf(deploy)), 'not-one-call');
});

test('relayer: anything that moves value (offers, DUST) → moves-value, even if the call is fine', () => {
  const intent = (extra: object) => ({ intents: new Map([[1, { actions: [call()], ttl: new Date(NOW + 30 * MIN), ...extra }]]) });
  assert.equal(check(intent({ guaranteedUnshieldedOffer: {} })), 'moves-value');
  assert.equal(check(intent({ fallibleUnshieldedOffer: {} })), 'moves-value');
  assert.equal(check(intent({ dustActions: {} })), 'moves-value');
  assert.equal(check({ ...intent({}), guaranteedOffer: {} }), 'moves-value');
  assert.equal(check({ ...intent({}), fallibleOffer: new Map([[1, {}]]) }), 'moves-value');
});

test('relayer: a rewards transaction is not a call → not-one-call', () => {
  assert.equal(check({ ...txOf(call()), rewards: {} }), 'not-one-call');
});

// An intent that expires within seconds ends up `unknown` (counts against the cap without being charged and
// frees the slot). The app sets ttl = (block time + 30 min) rounded down to 10 min (sidecar, callTtl), so
// [now+10, now+35] min is required.
test('relayer: intent ttl between now+10 min and now+35 min (both included), outside → bad-ttl', () => {
  assert.deepEqual([TTL_MIN_AHEAD_MS, TTL_MAX_AHEAD_MS], [10 * MIN, 35 * MIN]);
  const withTtl = (ttl: unknown) => ({ intents: new Map([[1, { actions: [call()], ttl }]]) });
  assert.equal(check(withTtl(new Date(NOW + 10 * MIN))), null);
  assert.equal(check(withTtl(new Date(NOW + 35 * MIN))), null);
  assert.equal(check(withTtl(new Date(NOW + 10 * MIN - 1))), 'bad-ttl');
  assert.equal(check(withTtl(new Date(NOW + 35 * MIN + 1))), 'bad-ttl');
  assert.equal(check(withTtl(new Date(NOW - MIN))), 'bad-ttl', 'already expired');
  for (const odd of [undefined, NOW + 30 * MIN, new Date(Number.NaN)]) assert.equal(check(withTtl(odd)), 'bad-ttl', String(odd));
});

test('relayer: the ttl is checked after the shape (a shape reason takes priority)', () => {
  const bad = { intents: new Map([[1, { actions: [call({ entryPoint: 'issueBono' })], ttl: new Date(NOW) }]]) };
  assert.equal(check(bad), 'wrong-circuit');
});

test('intentTtlMs: the ttl of the single intent in ms, or undefined if there is none with a valid date', () => {
  assert.equal(intentTtlMs(txOf(call())), NOW + 30 * MIN);
  assert.equal(intentTtlMs({}), undefined);
  assert.equal(intentTtlMs({ intents: new Map([[1, { actions: [], ttl: 5 }]]) }), undefined);
  assert.equal(intentTtlMs({ intents: new Map([[1, { ttl: new Date(1) }], [2, { ttl: new Date(1) }]]) }), undefined);
});

// --- Purchases and test-token mints -----------------------------------------------------------------------

const TOKEN = { address: 'cd'.repeat(32), color: 'ef'.repeat(32) };
const OURS = { registry: REGISTRY, token: TOKEN };
const user = () => ({ contractAddress: undefined });
const zero = () => new Map<unknown, bigint>();
const purchase = (o: { call?: object; offer?: object; imbalances?: () => Map<unknown, bigint> } = {}) => ({
  intents: new Map([[7, { actions: [call({ entryPoint: 'buyBono', ...o.call })], ttl: new Date(NOW + 30 * MIN) }]]),
  guaranteedOffer: { inputs: [user()], outputs: [{ contractAddress: REGISTRY }, user()], transients: [], deltas: new Map(), ...o.offer },
  imbalances: o.imbalances ?? zero,
});
const mint = (amount = 100n, o: { call?: object } = {}) => ({
  intents: new Map([[9, { actions: [call({ address: TOKEN.address, entryPoint: 'mint', ...o.call })], ttl: new Date(NOW + 30 * MIN) }]]),
  guaranteedOffer: { inputs: [], outputs: [user()], transients: [], deltas: new Map([[TOKEN.color, -amount]]) },
  imbalances: zero,
});
const SEALED = { stage: 'Finalized' as const };
const checkWith = (tx: Parameters<typeof checkRelayable>[0], received = {}) => checkRelayable(tx, OURS, NOW, received);

test('relayer: a sealed purchase in the exact shape → accepted; unsealed → wrong-stage', () => {
  assert.equal(checkWith(purchase(), SEALED), null);
  assert.equal(checkWith(purchase()), 'wrong-stage');
  assert.equal(checkWith(purchase(), { stage: 'Unbound' }), 'wrong-stage');
});

test('relayer: a purchase outside the exact offer → bad-offer; unpaid → unbalanced; without an offer → bad-offer', () => {
  assert.equal(checkWith(purchase({ offer: { inputs: Array.from({ length: 7 }, user) } }), SEALED), 'bad-offer');
  assert.equal(checkWith(purchase({ offer: { outputs: [user(), user()] } }), SEALED), 'bad-offer');
  assert.equal(checkWith(purchase({ imbalances: () => new Map([[{ tag: 'shielded', raw: TOKEN.color }, -100n]]) }), SEALED), 'unbalanced');
  const { guaranteedOffer: _offer, ...bare } = purchase();
  assert.equal(checkWith(bare, { stage: 'Unbound' }), 'bad-offer');
});

test('relayer: a purchase with a fallible transcript → fallible-transcript; a fallible offer or DUST actions → moves-value', () => {
  assert.equal(checkWith(purchase({ call: { fallibleTranscript: {} } }), SEALED), 'fallible-transcript');
  assert.equal(checkWith({ ...purchase(), fallibleOffer: new Map([[1, {}]]) }, SEALED), 'moves-value');
  const paid = purchase();
  Object.assign(paid.intents.get(7)!, { dustActions: {} });
  assert.equal(checkWith(paid, SEALED), 'moves-value', 'the client may not bring DUST');
});

test('relayer: a mint of the test token, sealed or not → accepted; over 1000 units → bad-offer; mainnet (no token) → wrong-contract', () => {
  assert.equal(checkWith(mint(), SEALED), null);
  assert.equal(checkWith(mint()), null);
  assert.equal(checkWith(mint(1000n), SEALED), null);
  assert.equal(checkWith(mint(1001n), SEALED), 'bad-offer');
  assert.equal(checkRelayable(mint(), { registry: REGISTRY, token: null }, NOW, SEALED), 'wrong-contract');
  assert.equal(checkRelayable(mint(), REGISTRY, NOW, SEALED), 'wrong-contract');
  assert.equal(checkWith(mint(100n, { call: { entryPoint: 'burn' } }), SEALED), 'wrong-circuit');
});

test('relayer: sizes per kind: a purchase up to 64 KiB, everything else up to 32 KiB → too-large', () => {
  assert.equal(checkWith(purchase(), { ...SEALED, bytes: 64 * 1024 }), null);
  assert.equal(checkWith(purchase(), { ...SEALED, bytes: 64 * 1024 + 1 }), 'too-large');
  assert.equal(checkWith(mint(), { ...SEALED, bytes: 32 * 1024 }), null);
  assert.equal(checkWith(mint(), { ...SEALED, bytes: 32 * 1024 + 1 }), 'too-large');
  assert.equal(checkWith(txOf(call()), { bytes: 32 * 1024 + 1 }), 'too-large');
  assert.equal(checkWith(txOf(call()), { bytes: 32 * 1024 }), null);
});

test('relayer: a plain call arriving sealed → wrong-stage (registerMailbox and createAlias stay unsealed)', () => {
  assert.equal(checkWith(txOf(call()), SEALED), 'wrong-stage');
});

test('relayer: a purchase or mint is checked for ttl too, after the shape', () => {
  const late = purchase();
  late.intents.get(7)!.ttl = new Date(NOW + 40 * MIN);
  assert.equal(checkWith(late, SEALED), 'bad-ttl');
});
