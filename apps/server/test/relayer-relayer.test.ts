// The public relayer service: queue, forwarding to the payer and mapping its reply to a ticket. Everything uses
// doubles (parse, payer, clock): no network, no timers.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DEFAULT_RELAYER_LIMITS, MAX_TX_BYTES, Relayer, refusalText, type RelayerDeps } from '../src/relayer/relayer.ts';
import { capturingLogger } from './smtp-helpers.ts';
import { cheapPow, powHeader } from './pow-helpers.ts';

const REGISTRY = 'ab'.repeat(32);
const HOUR = 3_600_000;
const MIN = 60_000;
const T0 = 1_000_000;

/**
 * Test transaction. The first byte picks the shape: ee is not a tx; dd calls another circuit; bb expires in
 * 5 min; b4 expires in 34 min (the rest in 30); cc does not expose its identifiers; c0 has none. Identifiers
 * come only from the second byte, so `aa 01` and `aa 01 99` are the same intent with different bytes (another
 * proof). The ttl lives in the bytes (as in reality): fixed on first read and unchanged afterwards.
 */
function fakeParse(clock: { now: number }, parsed: number[], freed: number[]) {
  const ttls = new Map<string, number>();
  return (bytes: Uint8Array) => {
    parsed.push(bytes[1] ?? -1);
    if (bytes[0] === 0xee) throw new Error('not a tx');
    const entryPoint = bytes[0] === 0xdd ? 'issueBono' : 'createAlias';
    const ttlMin = bytes[0] === 0xbb ? 5 : bytes[0] === 0xb4 ? 34 : 30;
    const hex = Buffer.from(bytes).toString('hex');
    if (!ttls.has(hex)) ttls.set(hex, clock.now + ttlMin * MIN);
    const tx = {
      intents: new Map([[1, { actions: [{ address: REGISTRY, entryPoint, fallibleTranscript: undefined }], ttl: new Date(ttls.get(hex)!) }]]),
      identifiers: () => {
        if (bytes[0] === 0xcc) throw new Error('no identifiers');
        return bytes[0] === 0xc0 ? [] : [`id-${bytes[1]}`];
      },
      free: () => { freed.push(bytes[1] ?? -1); },
    };
    return { tx, stage: 'Unbound' as const };
  };
}
const tx = (n: number, first = 0xaa, ...rest: number[]) => Buffer.from([first, n, ...rest]).toString('hex');

type Reply = { status: number; body: unknown };
const flush = async () => { for (let i = 0; i < 10; i++) await new Promise<void>((r) => setImmediate(r)); };
const INCLUDED: Reply = { status: 200, body: { status: 'SucceedEntirely', txHash: 'f1' } };
const REJECTED: Reply = { status: 200, body: { status: 'rejected', code: 115 } };
const withCode = (code: string) => Object.assign(new Error(`connect ${code}`), { code });

/** `hold`: what the fake payer waits for before taking a forward (to keep it in flight). */
type Over = Partial<RelayerDeps> & { hold?: () => Promise<unknown> };

function setup({ hold, ...over }: Over = {}, reply: Reply | Error | (() => Reply) = INCLUDED) {
  const logs: string[] = [];
  const sent: string[] = [];
  const parsed: number[] = [];
  const freed: number[] = [];
  const clock = { now: T0 };
  const relayer = new Relayer({
    payer: {
      relay: async (hex) => {
        if (hold) await hold();
        sent.push(hex);
        if (reply instanceof Error) throw reply;
        return typeof reply === 'function' ? reply() : reply;
      },
    },
    registry: REGISTRY, parse: fakeParse(clock, parsed, freed),
    now: () => clock.now, log: capturingLogger(logs), ...over,
  } as RelayerDeps);
  return { relayer, logs, sent, clock, parsed, freed };
}

/** A promise resolved on demand, to hold back a forward. */
function gate<T = void>() {
  let open!: (v: T) => void;
  const promise = new Promise<T>((r) => { open = r; });
  return { promise, open };
}

/** The ticket; fails if there is none (an error must never pass for "some other ticket"). */
const ticketOf = (r: unknown) => {
  assert.ok(typeof r === 'object' && r !== null && 'ticket' in r, `expected a ticket: ${JSON.stringify(r)}`);
  return (r as { ticket: string }).ticket;
};
const RATE_LIMITED = { error: 'rate-limited', retryAfterS: 3600 };
/** The same bytes once no longer held and their ttl leaves no margin (how everything held ends up in reality). */
const BAD_TTL = { error: 'not-relayable', reason: 'bad-ttl' };
const BUSY = { error: 'busy', retryAfterS: 60 };

test('relayer: default limits (provisional) and a 64 KiB maximum size (a purchase; 32 KiB for the rest)', () => {
  assert.deepEqual(DEFAULT_RELAYER_LIMITS, { globalPerHour: 300, attemptsPerHour: 600, rejectedPerHour: 100, mintsPerHour: 20 });
  assert.equal(MAX_TX_BYTES, 64 * 1024);
});

test('relayer: malformed hex (uppercase, odd, not hex, empty, > 64 KiB) → bad-request, without deserializing', () => {
  const { relayer, parsed } = setup();
  for (const bad of ['AA01', 'aa0', 'zz', '', 'aa'.repeat(64 * 1024 + 1)]) {
    assert.deepEqual(relayer.submit(bad), { error: 'bad-request' }, bad.slice(0, 8));
  }
  assert.deepEqual(parsed, []);
});

test('relayer: a plain call of exactly 32 KiB is accepted; one byte more is too-large (only a purchase may be bigger)', () => {
  const { relayer } = setup();
  assert.ok('ticket' in relayer.submit('aa'.repeat(32 * 1024)));
  assert.deepEqual(relayer.submit(`aa02${'00'.repeat(32 * 1024 - 1)}`), { error: 'not-relayable', reason: 'too-large' });
});

test('relayer: the parsed stage and the token reach the checks (a sealed plain call is wrong-stage; a mint needs a token)', () => {
  const sealed = setup({ parse: (b: Uint8Array) => ({ ...fakeParse({ now: T0 }, [], [])(b), stage: 'Finalized' as const }) });
  assert.deepEqual(sealed.relayer.submit(tx(1)), { error: 'not-relayable', reason: 'wrong-stage' });
  const TOKEN = { address: 'cd'.repeat(32), color: 'ef'.repeat(32) };
  const mintTx = (b: Uint8Array) => ({
    tx: {
      intents: new Map([[1, { actions: [{ address: TOKEN.address, entryPoint: 'mint', fallibleTranscript: undefined }], ttl: new Date(T0 + 30 * MIN) }]]),
      guaranteedOffer: { inputs: [], outputs: [{ contractAddress: undefined }], transients: [], deltas: new Map([[TOKEN.color, -100n]]) },
      imbalances: () => new Map([[{ tag: 'shielded', raw: TOKEN.color }, 0n]]),
      identifiers: () => [`mint-${b[1]}`],
    },
    stage: 'Finalized' as const,
  });
  assert.deepEqual(setup({ parse: mintTx }).relayer.submit(tx(1)), { error: 'not-relayable', reason: 'wrong-contract' }, 'no token: mainnet');
  assert.ok('ticket' in setup({ parse: mintTx, token: TOKEN }).relayer.submit(tx(1)), 'with the test token');
});

test('relayer: parse throws → invalid-tx, checkRelayable rejects → not-relayable with the reason (also bad-ttl)', () => {
  const { relayer } = setup();
  assert.deepEqual(relayer.submit(tx(1, 0xee)), { error: 'invalid-tx' });
  assert.deepEqual(relayer.submit(tx(1, 0xdd)), { error: 'not-relayable', reason: 'wrong-circuit' });
  assert.deepEqual(relayer.submit(tx(1, 0xbb)), { error: 'not-relayable', reason: 'bad-ttl' });
});

test('relayer: every refusal is logged with its reason, never with a ticket', () => {
  const { relayer, logs } = setup();
  relayer.submit('zz');
  relayer.submit(tx(1, 0xee));
  relayer.submit(tx(1, 0xdd));
  relayer.submit(tx(1, 0xbb));
  const accepted = ticketOf(relayer.submit(tx(2)));
  assert.deepEqual(logs.filter((l) => l.includes('refused')), [
    'info relayer: refused, bad-request',
    'info relayer: refused, invalid-tx',
    'info relayer: refused, not-relayable (wrong-circuit)',
    'info relayer: refused, not-relayable (bad-ttl)',
  ]);
  assert.deepEqual(logs.filter((l) => l.includes('203.0.113') || l.includes(accepted)), []);
});

test('relayer: if the identifiers cannot be read, or there are none → invalid-tx', () => {
  const { relayer } = setup();
  assert.deepEqual(relayer.submit(tx(1, 0xcc)), { error: 'invalid-tx' });
  assert.deepEqual(relayer.submit(tx(1, 0xc0)), { error: 'invalid-tx' });
});

test('relayer: every deserialized transaction is freed (free), accepted or not', () => {
  const { relayer, freed } = setup({ hold: () => new Promise(() => {}) });
  relayer.submit(tx(1));
  relayer.submit(tx(2, 0xdd));
  relayer.submit(tx(3, 0xbb));
  relayer.submit(tx(4, 0xcc));
  relayer.submit(tx(5, 0xee)); // never became a transaction: nothing to free
  relayer.submit(tx(1, 0xaa, 0x99)); // duplicate
  assert.deepEqual(freed, [1, 2, 3, 4, 1]);
});

test('relayer: 16-byte hex ticket, queued while waiting and done when finished (included)', async () => {
  const hold = gate();
  const { relayer, sent } = setup({ hold: () => hold.promise });
  const result = relayer.submit(tx(1));
  assert.match(ticketOf(result), /^[0-9a-f]{32}$/);
  assert.deepEqual(relayer.status(ticketOf(result)), { state: 'queued' });
  await flush();
  assert.deepEqual(sent, []); // the payer has not taken it yet
  hold.open();
  await flush();
  assert.deepEqual(relayer.status(ticketOf(result)), { state: 'done', outcome: 'included', txHash: 'f1' });
  assert.deepEqual(sent, [tx(1)]);
});

test('relayer: unknown ticket → undefined', () => {
  assert.equal(setup().relayer.status('00'.repeat(16)), undefined);
});

const MAPPINGS: [string, Reply | Error, Record<string, unknown>][] = [
  ['rejected', REJECTED, { outcome: 'rejected', code: 115 }],
  ['rejected without a code', { status: 200, body: { status: 'rejected', code: null } }, { outcome: 'rejected', code: null }],
  ['unknown', { status: 200, body: { status: 'unknown', txHash: 'u1', validUntil: 5 } }, { outcome: 'unknown', txHash: 'u1', validUntil: 5 }],
  ['FailFallible', { status: 200, body: { status: 'FailFallible', txHash: 'e1' } }, { outcome: 'failed', status: 'FailFallible', txHash: 'e1' }],
  ['422', { status: 422, body: { error: 'not-relayable' } }, { outcome: 'refused', error: 'not-relayable' }],
  ['429 with retryAfterS', { status: 429, body: { error: 'x', retryAfterS: 30 } }, { outcome: 'busy', retryAfterS: 30 }],
  ['503 without retryAfterS', { status: 503, body: { error: 'dust-unavailable' } }, { outcome: 'busy', retryAfterS: 60 }],
  ['500', { status: 500, body: {} }, { outcome: 'unknown' }],
  ['200 with an odd shape', { status: 200, body: 'hola' }, { outcome: 'unknown' }],
  ['the payer throws without a code', new Error('payer: no answer in time'), { outcome: 'unknown' }],
  ['cut halfway (ECONNRESET)', withCode('ECONNRESET'), { outcome: 'unknown' }],
  ['payer stopped (ECONNREFUSED)', withCode('ECONNREFUSED'), { outcome: 'busy', retryAfterS: 60 }],
  ['no socket (ENOENT)', withCode('ENOENT'), { outcome: 'busy', retryAfterS: 60 }],
];

for (const [name, reply, expected] of MAPPINGS) {
  test(`relayer: payer response "${name}" → ${JSON.stringify(expected)}`, async () => {
    const { relayer } = setup({}, reply);
    const ticket = ticketOf(relayer.submit(tx(1)));
    await flush();
    assert.deepEqual(relayer.status(ticket), { state: 'done', ...expected });
  });
}

test('relayer: same bytes queued or in flight → the same ticket, without spending limits or attempts', async () => {
  const hold = gate();
  const { relayer, sent, parsed } = setup({ hold: () => hold.promise, limits: { globalPerHour: 1, attemptsPerHour: 1 } });
  const first = relayer.submit(tx(1));
  assert.deepEqual(relayer.submit(tx(1)), first);
  assert.deepEqual(relayer.submit(tx(1)), first);
  assert.equal(parsed.length, 1, 'not deserialized again');
  hold.open();
  await flush();
  assert.equal(sent.length, 1);
});

// The same intent with different bytes (e.g. another proof) is the same transaction to the node.
test('relayer: the same intent with other bytes while the first is still alive → duplicate, without a foreign ticket or quota', async () => {
  const hold = gate();
  const { relayer, sent } = setup({ hold: () => hold.promise, limits: { globalPerHour: 1 } });
  ticketOf(relayer.submit(tx(1)));
  assert.deepEqual(relayer.submit(tx(1, 0xaa, 0x99)), { error: 'duplicate' });
  hold.open();
  await flush();
  assert.deepEqual(relayer.submit(tx(1, 0xaa, 0x99)), { error: 'duplicate' }, 'included: still held');
  assert.equal(sent.length, 1);
});

// Resending bytes that already have a reply is useless (the node would reject them) and is exactly what left
// operator DUST locked for 3 h (see `releaseDust` in src/chain/midnight.ts). The ticket that already holds the
// reply is returned without resending, for as long as the ticket lives (1 h > transaction validity, 30 min).
for (const [name, reply] of [
  ['included', INCLUDED],
  ['failed', { status: 200, body: { status: 'FailFallible', txHash: 'e1' } }],
  ['refused', { status: 422, body: { error: 'not-relayable' } }],
] as [string, Reply][]) {
  test(`relayer: after finishing (${name}) the same bytes give the same ticket, without resending, for 1 h`, async () => {
    const { relayer, sent, clock } = setup({}, reply);
    const first = ticketOf(relayer.submit(tx(1)));
    await flush();
    clock.now += HOUR - 1;
    assert.equal(ticketOf(relayer.submit(tx(1))), first);
    await flush();
    assert.equal(sent.length, 1, 'not resent');
    clock.now += 1;
    assert.deepEqual(relayer.submit(tx(1)), BAD_TTL, 'once the ticket expires, they are no longer held');
  });
}

// A reveal rejected because the round had not advanced yet would be valid shortly after with the same bytes.
test('relayer: after rejected the same bytes give the same ticket for only 2 min, then they can be sent again', async () => {
  const { relayer, sent, clock } = setup({}, REJECTED);
  const first = ticketOf(relayer.submit(tx(1)));
  await flush();
  clock.now += 2 * MIN - 1;
  assert.equal(ticketOf(relayer.submit(tx(1))), first);
  assert.deepEqual(relayer.submit(tx(1, 0xaa, 0x99)), { error: 'duplicate' });
  clock.now += 1;
  const second = ticketOf(relayer.submit(tx(1)));
  assert.notEqual(second, first);
  assert.equal(relayer.status(first)?.state, 'done', 'the ticket of the first one still answers');
  await flush();
  assert.equal(sent.length, 2);
});

for (const [name, reply] of [
  ['busy', { status: 503, body: { error: 'dust-unavailable', retryAfterS: 60 } }],
  ['payer stopped (ECONNREFUSED: not sent)', withCode('ECONNREFUSED')],
  ['no socket (ENOENT: not sent)', withCode('ENOENT')],
] as [string, Reply | Error][]) {
  test(`relayer: after ${name} the same bytes can be sent again (legitimate retry)`, async () => {
    const { relayer, sent } = setup({}, reply);
    const first = ticketOf(relayer.submit(tx(1)));
    await flush();
    assert.notEqual(ticketOf(relayer.submit(tx(1))), first);
    await flush();
    assert.equal(sent.length, 2);
  });
}

test('relayer: unknown keeps the bytes "in flight" until validUntil + 60 s', async () => {
  const { relayer, clock } = setup({}, { status: 200, body: { status: 'unknown', txHash: 'u', validUntil: T0 + 600_000 } });
  const first = ticketOf(relayer.submit(tx(1)));
  await flush();
  assert.equal(ticketOf(relayer.submit(tx(1))), first);
  clock.now = T0 + 660_000 - 1;
  assert.equal(ticketOf(relayer.submit(tx(1))), first);
  clock.now = T0 + 660_000;
  assert.notEqual(ticketOf(relayer.submit(tx(1))), first);
});

// Only "could not connect" is certainly not sent. A dropped connection, a timeout or an odd reply may have
// left it in the mempool, so it is held until it can no longer land: max(ttl, now + 30 min) + 60 s.
for (const [name, reply] of [
  ['ECONNRESET', withCode('ECONNRESET')],
  ['a client timeout', new Error('payer: no answer in time')],
  ['a 500', { status: 500, body: {} }],
] as [string, Reply | Error][]) {
  test(`relayer: unknown without validUntil (${name}) holds the bytes until max(ttl, end+30 min) + 60 s`, async () => {
    const { relayer, clock, sent } = setup({}, reply);
    const first = ticketOf(relayer.submit(tx(1))); // ttl = T0 + 30 min
    await flush();
    clock.now = T0 + 31 * MIN - 1;
    assert.equal(ticketOf(relayer.submit(tx(1))), first);
    assert.deepEqual(relayer.submit(tx(1, 0xaa, 0x99)), { error: 'duplicate' });
    clock.now = T0 + 31 * MIN;
    assert.deepEqual(relayer.submit(tx(1)), BAD_TTL, 'liberados');
    await flush();
    assert.equal(sent.length, 1);
  });
}

test('relayer: unknown without validUntil that finishes late → held until end + 30 min + 60 s (longer than the ttl)', async () => {
  const { relayer, clock } = setup({ hold: async () => { clock.now += 10 * MIN; } }, withCode('ECONNRESET'));
  const first = ticketOf(relayer.submit(tx(1))); // ttl = T0 + 30 min; finishes at T0 + 10 min
  await flush();
  clock.now = T0 + 41 * MIN - 1;
  assert.equal(ticketOf(relayer.submit(tx(1))), first);
  clock.now = T0 + 41 * MIN;
  assert.deepEqual(relayer.submit(tx(1)), BAD_TTL);
});

test('relayer: the payer throws something that is not an Error (undefined, null) → unknown, without breaking the worker', async () => {
  for (const thrown of [undefined, null]) {
    const { relayer } = setup({ payer: { relay: async () => { throw thrown; } } });
    const ticket = ticketOf(relayer.submit(tx(1)));
    await flush();
    assert.deepEqual(relayer.status(ticket), { state: 'done', outcome: 'unknown' }, String(thrown));
  }
});

test('relayer: unknown without validUntil with a ttl longer than 30 min → held until ttl + 60 s', async () => {
  const { relayer, clock } = setup({}, withCode('ECONNRESET'));
  const first = ticketOf(relayer.submit(tx(1, 0xb4))); // ttl = T0 + 34 min
  await flush();
  clock.now = T0 + 35 * MIN - 1;
  assert.equal(ticketOf(relayer.submit(tx(1, 0xb4))), first);
  clock.now = T0 + 35 * MIN;
  assert.deepEqual(relayer.submit(tx(1, 0xb4)), BAD_TTL);
});

test('relayer: unknown outliving its ticket: once the ticket expires its bytes and identifiers are forgotten too', async () => {
  const { relayer, sent, clock } = setup({}, { status: 200, body: { status: 'unknown', txHash: 'u', validUntil: T0 + 2 * HOUR } });
  const first = ticketOf(relayer.submit(tx(1)));
  await flush();
  clock.now += HOUR;
  const second = ticketOf(relayer.submit(tx(1, 0xaa, 0x99))); // same intent: no longer counts as in flight
  assert.notEqual(second, first, 'a ticket that no longer exists is not returned');
  assert.equal(relayer.status(first), undefined);
  await flush();
  assert.equal(sent.length, 2);
});

test('relayer: the accepted cap (only accepted ones count) is the same for every client, raises one alarm and resets after an hour', () => {
  const { relayer, clock, logs } = setup({ hold: () => new Promise(() => {}), limits: { globalPerHour: 2 } });
  assert.ok('ticket' in relayer.submit(tx(1)));
  assert.deepEqual(relayer.submit(tx(1, 0xee)), { error: 'invalid-tx' }); // rejected: does not count
  assert.ok('ticket' in relayer.submit(tx(2)));
  assert.deepEqual(relayer.submit(tx(3)), RATE_LIMITED);
  assert.deepEqual(relayer.submit(tx(4)), RATE_LIMITED);
  assert.deepEqual(logs.filter((l) => l.startsWith('warn ')), ['warn limits: global cap reached, relayer-accepted (2 per hour)']);
  clock.now += HOUR;
  assert.ok('ticket' in relayer.submit(tx(5)));
});

// Test-token mints have a cap of their own inside the accepted one, so the faucet cannot
// use the whole hour of relays. It is shared by everyone (no client address is read).
// First byte 77 is a valid test-token mint; anything else is fakeParse's plain call.
const TOKEN = { address: 'cd'.repeat(32), color: 'ef'.repeat(32) };
function mintSetup(over: Over = {}, reply: Reply | (() => Reply) = INCLUDED) {
  const clock = { now: T0 };
  const plain = fakeParse(clock, [], []);
  const parse = (b: Uint8Array) => (b[0] !== 0x77 ? plain(b) : {
    tx: {
      intents: new Map([[1, { actions: [{ address: TOKEN.address, entryPoint: 'mint', fallibleTranscript: undefined }], ttl: new Date(clock.now + 30 * MIN) }]]),
      guaranteedOffer: { inputs: [], outputs: [{ contractAddress: undefined }], transients: [], deltas: new Map([[TOKEN.color, -100n]]) },
      imbalances: () => new Map([[{ tag: 'shielded', raw: TOKEN.color }, 0n]]),
      identifiers: () => [`mint-${b[1]}`],
    },
    stage: 'Finalized' as const,
  });
  return { ...setup({ token: TOKEN, parse, now: () => clock.now, ...over }, reply), clock };
}
const mint = (n: number) => tx(n, 0x77);

test('relayer D: 20 mints an hour by default, shared by everyone; past the cap only mints wait until the window frees', async () => {
  assert.equal(DEFAULT_RELAYER_LIMITS.mintsPerHour, 20);
  const { relayer, clock, logs } = mintSetup({ limits: { mintsPerHour: 3 } });
  for (const n of [1, 2, 3]) {
    assert.ok('ticket' in relayer.submit(mint(n)), `mint ${n}`);
    await flush();
    clock.now += 10 * MIN;
  }
  assert.deepEqual(relayer.submit(mint(4)), { error: 'rate-limited', retryAfterS: 30 * 60, limit: 'mint' }, 'the window frees in 30 min');
  assert.equal(refusalText({ error: 'rate-limited', retryAfterS: 30 * 60, limit: 'mint' }), 'rate-limited, mints (retry in 1800 s)');
  assert.ok('ticket' in relayer.submit(tx(5)), 'plain calls are not mints');
  assert.deepEqual(logs.filter((l) => l.startsWith('warn ')), ['warn limits: global cap reached, relayer-mints (3 per hour)']);
  await flush();
  clock.now += 30 * MIN;
  assert.ok('ticket' in relayer.submit(mint(7)), 'an hour after the first mint, one more');
});

test('relayer D: mints also count against the accepted cap; a mint never sent (busy) is refunded', async () => {
  const counted = mintSetup({ limits: { globalPerHour: 2 } });
  assert.ok('ticket' in counted.relayer.submit(mint(1)));
  await flush();
  assert.ok('ticket' in counted.relayer.submit(tx(2)));
  await flush();
  assert.deepEqual(counted.relayer.submit(mint(3)), RATE_LIMITED, 'the accepted cap: not marked as the mint cap');

  // Over both caps, the accepted cap answers (unmarked): the client must hold back everything, not only its mints.
  const both = mintSetup({ limits: { globalPerHour: 1, mintsPerHour: 1 } });
  assert.ok('ticket' in both.relayer.submit(mint(1)));
  await flush();
  assert.deepEqual(both.relayer.submit(mint(2)), RATE_LIMITED);

  let busy = true;
  const refunded = mintSetup({ limits: { mintsPerHour: 1 } }, () => (busy ? { status: 503, body: { error: 'queue-full', retryAfterS: 30 } } : INCLUDED));
  assert.ok('ticket' in refunded.relayer.submit(mint(1)));
  await flush();
  busy = false;
  assert.ok('ticket' in refunded.relayer.submit(mint(2)), 'the busy mint did not use the quota');
  await flush();
  assert.deepEqual(refunded.relayer.submit(mint(3)), { error: 'rate-limited', retryAfterS: 3600, limit: 'mint' });
});

// Deserializing (WASM, synchronous) is the expensive part, so attempts are capped before it, whether or not they count
// afterwards. The cap is shared by everyone.
test('relayer: attempts per hour from everyone before deserializing (invalid ones too), then rate-limited without parse', () => {
  const { relayer, parsed, clock, logs } = setup({ hold: () => new Promise(() => {}), limits: { attemptsPerHour: 2 } });
  assert.deepEqual(relayer.submit(tx(1, 0xee)), { error: 'invalid-tx' });
  assert.ok('ticket' in relayer.submit(tx(2)));
  assert.deepEqual(relayer.submit(tx(3)), RATE_LIMITED);
  assert.deepEqual(relayer.submit(tx(5)), RATE_LIMITED, 'whoever sends it');
  assert.deepEqual(parsed, [1, 2], 'neither is deserialized');
  assert.deepEqual(logs.filter((l) => l.startsWith('warn ')), ['warn limits: global cap reached, relayer-attempts (2 per hour)']);
  clock.now += HOUR;
  assert.ok('ticket' in relayer.submit(tx(3)));
});

// With broken proofs (free to make) a client could exhaust the accepted quota. A node rejection returns it and counts
// in a cap of its own (beyond it, busy for everyone for the rest of the hour).
test('relayer: a rejected one returns its global quota, an included one does not', async () => {
  const rejected = setup({ limits: { globalPerHour: 1 } }, REJECTED);
  rejected.relayer.submit(tx(1));
  await flush();
  assert.ok('ticket' in rejected.relayer.submit(tx(2)), 'the global quota was returned');

  const included = setup({ limits: { globalPerHour: 1 } });
  included.relayer.submit(tx(1));
  await flush();
  assert.deepEqual(included.relayer.submit(tx(2)), RATE_LIMITED);
});

test('relayer: rejections are not charged to a client: the next submissions go in while the rejection cap has room', async () => {
  const { relayer, logs, parsed } = setup({ limits: { rejectedPerHour: 3 } }, REJECTED);
  for (const n of [1, 2, 3]) {
    assert.ok('ticket' in relayer.submit(tx(n)), `submission ${n}`);
    await flush();
  }
  const before = parsed.length;
  assert.deepEqual(relayer.submit(tx(4)), { error: 'busy', retryAfterS: 3600 }, 'the cap is full: busy for everyone');
  assert.equal(parsed.length, before, 'without deserializing');
  assert.deepEqual(logs.filter((l) => l.startsWith('warn ')), ['warn limits: global cap reached, relayer-rejected (3 per hour)']);
});



test('relayer: a refused from the payer counts as a rejection (in the rejection cap, and returns the accepted quota)', async () => {
  const { relayer } = setup({ limits: { rejectedPerHour: 2, globalPerHour: 1 } }, { status: 422, body: { error: 'not-relayable' } });
  relayer.submit(tx(1));
  await flush();
  assert.ok('ticket' in relayer.submit(tx(2)), 'the accepted quota was returned');
  await flush();
  assert.deepEqual(relayer.submit(tx(3)), { error: 'busy', retryAfterS: 3600 }, 'two rejections: the cap is full');
});

test('relayer: the payer\'s fee-over-cap is the operator\'s limit: nothing in `rejected`, the accepted quota returned', async () => {
  const { relayer } = setup(
    { limits: { rejectedPerHour: 1, globalPerHour: 1 } },
    { status: 422, body: { error: 'fee-over-cap' } },
  );
  const first = ticketOf(relayer.submit(tx(1)));
  await flush();
  assert.deepEqual(relayer.status(first), { state: 'done', outcome: 'refused', error: 'fee-over-cap' });
  const second = relayer.submit(tx(2));
  assert.ok('ticket' in second, 'nothing in rejected and the accepted quota returned');
  await flush();
  assert.ok('ticket' in relayer.submit(tx(3)), 'the accepted quota returned and the rejection cap untouched');
});

// With the payer stopped or out of DUST, a retry must not consume quota when nothing was sent.
test('relayer M-2: what was not sent (busy, payer stopped) returns the accepted quota', async () => {
  for (const reply of [{ status: 503, body: { error: 'not-ready' } }, withCode('ECONNREFUSED')] as (Reply | Error)[]) {
    const { relayer } = setup({ limits: { globalPerHour: 1 } }, reply);
    relayer.submit(tx(1));
    await flush();
    assert.ok('ticket' in relayer.submit(tx(2)), String(reply));
  }
});

/** One forward in flight (held by the payer) and `tx(1)` waiting behind it; the accepted cap is full. */
function queuedBehindOne() {
  const hold = gate();
  let first = true;
  const h = setup({ maxInFlight: 1, hold: () => (first ? ((first = false), hold.promise) : Promise.resolve()), limits: { globalPerHour: 2 } });
  ticketOf(h.relayer.submit(tx(9)));
  const ticket = ticketOf(h.relayer.submit(tx(1))); // ttl = T0 + 30 min
  return { ...h, hold, ticket };
}

test('relayer: if it has less than 3 min of ttl left when leaving the queue → expired, without sending or spending quota', async () => {
  const { relayer, clock, sent, hold, ticket } = queuedBehindOne();
  clock.now += 27 * MIN + 1;
  hold.open();
  await flush();
  assert.deepEqual(relayer.status(ticket), { state: 'done', outcome: 'expired' });
  assert.deepEqual(sent, [tx(9)]);
  assert.ok('ticket' in relayer.submit(tx(2)), 'the quota was returned');
});

test('relayer: exactly 3 min before the ttl it is still sent', async () => {
  const { clock, sent, hold } = queuedBehindOne();
  clock.now += 27 * MIN;
  hold.open();
  await flush();
  assert.deepEqual(sent, [tx(9), tx(1)]);
});

test('relayer: global hourly rejection cap → busy for everyone, without deserializing, until the hour ends', async () => {
  const { relayer, clock, parsed } = setup({ limits: { rejectedPerHour: 2 } }, REJECTED);
  for (const key of ['a', 'b']) {
    relayer.submit(tx(key.charCodeAt(0)));
    await flush();
  }
  clock.now += 15 * MIN;
  const before = parsed.length;
  assert.deepEqual(relayer.submit(tx(3)), { error: 'busy', retryAfterS: 45 * 60 }, 'the rest of the hour');
  assert.equal(parsed.length, before, 'without deserializing or spending attempts');
  clock.now += 45 * MIN;
  assert.ok('ticket' in relayer.submit(tx(3)));
});

test('relayer: submit takes only the transaction and the proof-of-work header: no client key exists to keep', () => {
  assert.equal(Relayer.prototype.submit.length, 2);
});

test('relayer: with more than maxInFlight*4 waiting → busy 60 s, without spending quota', async () => {
  const hold = gate();
  const { relayer } = setup({ hold: () => hold.promise, maxInFlight: 1, limits: { globalPerHour: 100, attemptsPerHour: 100 } });
  const results = [1, 2, 3, 4, 5, 6].map((n) => relayer.submit(tx(n))); // 1 in flight + 4 waiting
  assert.ok(results.slice(0, 5).every((r) => 'ticket' in r));
  assert.deepEqual(results[5], BUSY);
});

test('relayer: never more than maxInFlight forwards at once, the others wait their turn', async () => {
  const gates = [gate<Reply>(), gate<Reply>(), gate<Reply>()];
  let running = 0;
  let peak = 0;
  let i = 0;
  const { relayer } = setup({
    maxInFlight: 2,
    payer: { relay: async () => { running++; peak = Math.max(peak, running); const r = await gates[i++]!.promise; running--; return r; } },
  });
  const tickets = [1, 2, 3].map((n) => ticketOf(relayer.submit(tx(n))));
  await flush();
  assert.equal(running, 2);
  gates[0]!.open({ status: 200, body: { status: 'SucceedEntirely', txHash: 'a' } });
  await flush();
  assert.equal(running, 2);
  gates[1]!.open({ status: 200, body: { status: 'SucceedEntirely', txHash: 'b' } });
  gates[2]!.open({ status: 200, body: { status: 'SucceedEntirely', txHash: 'c' } });
  await flush();
  assert.equal(peak, 2);
  assert.ok(tickets.every((t) => relayer.status(t)?.state === 'done'));
});

test('relayer: a finished ticket expires 1 h after finishing', async () => {
  const { relayer, clock } = setup();
  const ticket = ticketOf(relayer.submit(tx(1)));
  await flush();
  clock.now += HOUR - 1;
  assert.equal(relayer.status(ticket)?.state, 'done');
  clock.now += 1;
  assert.equal(relayer.status(ticket), undefined);
});

test('relayer: memory is bounded (expired entries purged on each submit)', async () => {
  const { relayer, clock } = setup({ limits: { globalPerHour: 100 } });
  const old = ticketOf(relayer.submit(tx(1)));
  await flush();
  clock.now += HOUR;
  relayer.submit(tx(2));
  assert.equal(relayer.status(old), undefined);
});

test('relayer: the log carries no IP, ticket or hash of an included one, but does carry the hash of unknown and failed', async () => {
  const included = setup();
  const ticket = ticketOf(included.relayer.submit(tx(1)));
  await flush();
  assert.deepEqual(included.logs.filter((l) => /203\.0\.113|f1|aa01/.test(l) || l.includes(ticket)), []);

  const unknown = setup({}, { status: 200, body: { status: 'unknown', txHash: 'u9', validUntil: 1 } });
  unknown.relayer.submit(tx(1));
  await flush();
  assert.ok(unknown.logs.some((l) => l.startsWith('warn') && l.includes('u9')));
  assert.ok(!unknown.logs.some((l) => l.includes('203.0.113')));

  const failed = setup({}, { status: 200, body: { status: 'FailFallible', txHash: 'e7' } });
  failed.relayer.submit(tx(1));
  await flush();
  assert.ok(failed.logs.some((l) => l.startsWith('warn') && l.includes('e7')));

  const rejected = setup({}, REJECTED);
  rejected.relayer.submit(tx(1));
  await flush();
  assert.deepEqual(rejected.logs.filter((l) => /203\.0\.113/.test(l)), [], 'a strike does not log the IP either');
});

test('relayer: a rejection is logged with its reason only (node code, or the payer error word)', async () => {
  const node = setup({}, REJECTED);
  const ticket = ticketOf(node.relayer.submit(tx(1)));
  await flush();
  assert.deepEqual(node.logs, ['info relayer: rejected by the node (code 115)']);
  assert.ok(!node.logs.some((l) => l.includes(ticket)));

  const noCode = setup({}, { status: 200, body: { status: 'rejected', code: null } });
  noCode.relayer.submit(tx(1));
  await flush();
  assert.deepEqual(noCode.logs, ['info relayer: rejected by the node (code none)']);

  const payer = setup({}, { status: 422, body: { error: 'fee-over-cap' } });
  payer.relayer.submit(tx(1));
  await flush();
  assert.deepEqual(payer.logs, ['info relayer: refused by the payer, fee-over-cap']);

  const odd = setup({}, { status: 422, body: { error: 'Secret Detail 0xabc' } });
  odd.relayer.submit(tx(1));
  await flush();
  assert.deepEqual(odd.logs, ['info relayer: refused by the payer, other'], 'free text from the payer is never logged');
});

test('relayer: an odd status or a payer failure leaves a warn with only the HTTP status / the error class', async () => {
  const odd = setup({}, { status: 418, body: { secret: 'tx-detail' } });
  odd.relayer.submit(tx(1));
  await flush();
  assert.deepEqual(odd.logs, ['warn relayer: unexpected payer reply (HTTP 418)']);

  const down = setup({}, Object.assign(new Error('connect to /secret/path'), { code: 'ECONNREFUSED' }));
  down.relayer.submit(tx(1));
  await flush();
  assert.deepEqual(down.logs, ['warn relayer: payer unreachable (Error/ECONNREFUSED)']);
});

test('relayer: close() rejects new work and waits for what is in flight', async () => {
  const hold = gate<Reply>();
  const { relayer } = setup({ payer: { relay: () => hold.promise } });
  const ticket = ticketOf(relayer.submit(tx(1)));
  await flush();
  let closed = false;
  const closing = relayer.close().then(() => { closed = true; });
  await flush();
  assert.equal(closed, false);
  assert.deepEqual(relayer.submit(tx(2)), BUSY);
  hold.open(INCLUDED);
  await closing;
  assert.equal(relayer.status(ticket)?.state, 'done');
});

test('relayer: the sha256 of the bytes is the identity (same bytes in hex, same ticket)', () => {
  const { relayer } = setup({ hold: () => new Promise(() => {}) });
  const a = relayer.submit('aabb');
  assert.deepEqual(relayer.submit('aabb'), a);
  assert.notDeepEqual(relayer.submit('aabc'), a);
});

test('relayer: a null body from the payer (200 or 422) does not throw: unknown / refused "unknown"', async () => {
  for (const [reply, expected] of [
    [{ status: 200, body: null }, { outcome: 'unknown' }],
    [{ status: 422, body: null }, { outcome: 'refused', error: 'unknown' }],
  ] as [Reply, Record<string, unknown>][]) {
    const { relayer } = setup({}, reply);
    const ticket = ticketOf(relayer.submit(tx(1)));
    await flush();
    assert.deepEqual(relayer.status(ticket), { state: 'done', ...expected });
  }
});

test('relayer: a 0 or an empty text from the payer is respected (code 0, retryAfterS 0, empty error)', async () => {
  for (const [reply, expected] of [
    [{ status: 200, body: { status: 'rejected', code: 0 } }, { outcome: 'rejected', code: 0 }],
    [{ status: 429, body: { retryAfterS: 0 } }, { outcome: 'busy', retryAfterS: 0 }],
    [{ status: 422, body: { error: '' } }, { outcome: 'refused', error: '' }],
  ] as [Reply, Record<string, unknown>][]) {
    const { relayer } = setup({}, reply);
    const ticket = ticketOf(relayer.submit(tx(1)));
    await flush();
    assert.deepEqual(relayer.status(ticket), { state: 'done', ...expected });
  }
});

test('relayer: a 200 without status or without txHash (even with the other one) → unknown, neither included nor failed', async () => {
  for (const body of [{ status: 'SucceedEntirely' }, { txHash: 'f1' }, { status: 'FailFallible' }]) {
    const { relayer } = setup({}, { status: 200, body });
    const ticket = ticketOf(relayer.submit(tx(1)));
    await flush();
    assert.deepEqual(relayer.status(ticket), { state: 'done', outcome: 'unknown' }, JSON.stringify(body));
  }
});

test('relayer: maxInFlight 0 is respected (it does not fall back to the default)', async () => {
  const none = setup({ maxInFlight: 0 });
  assert.deepEqual(none.relayer.submit(tx(1)), BUSY);
});

test('relayer: onIncluded is told of each included forward before its ticket says so, and of nothing else', async () => {
  const seen: unknown[] = [];
  let included = 0;
  const replies = [INCLUDED, REJECTED, INCLUDED];
  const { relayer } = setup({ onIncluded: () => { included += 1; seen.push(relayer.status(ticket)); } }, () => replies.shift()!);
  let ticket = ticketOf(relayer.submit(tx(1)));
  await flush();
  assert.equal(included, 1);
  assert.deepEqual(seen, [{ state: 'queued' }], 'the window starts before the client can read included');
  ticket = ticketOf(relayer.submit(tx(2)));
  await flush();
  assert.equal(included, 1, 'a rejection is not an inclusion');
  ticket = ticketOf(relayer.submit(tx(3)));
  await flush();
  assert.equal(included, 2);
});

// Proof of work: the `relay` gate before counting the attempt, the `relay-mint` gate once a mint is known.
type Challenge = Parameters<typeof powHeader>[0];
/** The challenge of a pow-required refusal; fails on anything else. */
function askedFor(result: unknown): Challenge {
  assert.ok(typeof result === 'object' && result !== null && (result as { error?: unknown }).error === 'pow-required',
    `expected pow-required: ${JSON.stringify(result)}`);
  return (result as { pow: Challenge }).pow;
}
const powSetup = (minLevel: number, over: Over = {}) =>
  setup({ pow: cheapPow('relayer', { minLevel, maxLevel: 4 }, capturingLogger([])), ...over });

test('relayer pow: off asks nothing; on, a challenge first, then the same transaction with the header is accepted', () => {
  assert.ok('ticket' in powSetup(0).relayer.submit(tx(1)), 'level 0: nothing asked');

  const { relayer, parsed, logs } = powSetup(2);
  const challenge = askedFor(relayer.submit(tx(2)));
  assert.equal(challenge.effort, 2);
  assert.deepEqual(parsed, [], 'nothing deserialized before the work');
  assert.ok(logs.includes('info relayer: refused, pow-required'));
  const header = powHeader(challenge);
  ticketOf(relayer.submit(tx(2), header));
  askedFor(relayer.submit(tx(3), header)); // a used header pays for nothing else
});

test('relayer pow: too little work or garbage gets a new challenge and counts no attempt', () => {
  const { relayer } = powSetup(3, { limits: { attemptsPerHour: 1 } });
  const challenge = askedFor(relayer.submit(tx(1)));
  askedFor(relayer.submit(tx(1), powHeader(challenge, 1)));
  askedFor(relayer.submit(tx(1), 'v1.garbage'));
  ticketOf(relayer.submit(tx(1), powHeader(challenge))); // the one attempt of the hour is still there
});

test('relayer pow: the same bytes again get their ticket without work', () => {
  const { relayer } = powSetup(2);
  const ticket = ticketOf(relayer.submit(tx(1), powHeader(askedFor(relayer.submit(tx(1))))));
  assert.deepEqual(relayer.submit(tx(1)), { ticket });
});

test('relayer pow: a mint needs the mint gate\'s effort; plain relays only the relay gate\'s', () => {
  const pow = cheapPow('relayer', { minLevel: 0, maxLevel: 4 }, capturingLogger([]));
  const { relayer, clock } = mintSetup({ pow, limits: { mintsPerHour: 2 } });
  ticketOf(relayer.submit(mint(1))); // nothing asked yet
  // 1 of 2 mints: 50 %, so the relay-mint gate turns on (level 1); plain relays still ask nothing.
  const challenge = askedFor(relayer.submit(mint(2)));
  assert.equal(challenge.effort, 1);
  ticketOf(relayer.submit(tx(5)));
  ticketOf(relayer.submit(mint(2), powHeader(challenge)));
  // The mint cap is full now: a paid mint refused by it raises the mint gate (5 min after it turned on).
  clock.now += 5 * MIN;
  const refused = relayer.submit(mint(3), powHeader(askedFor(relayer.submit(mint(3)))));
  assert.ok('error' in refused && refused.error === 'rate-limited' && refused.limit === 'mint', JSON.stringify(refused));
  assert.equal(askedFor(relayer.submit(mint(4))).effort, 2, 'raised to level 2');
  ticketOf(relayer.submit(tx(6))); // plain relays still ask nothing
});

// Junk that fills the rejections or the attempts no longer closes the relayer; it asks the most work.
test('relayer: with the rejection cap full, every submission must do the maximum work, and one that does goes in', async () => {
  const rejecting = setup({ pow: cheapPow('relayer', { minLevel: 0, maxLevel: 4 }, capturingLogger([])), limits: { rejectedPerHour: 2 } }, REJECTED);
  for (const n of [1, 2]) {
    const first = rejecting.relayer.submit(tx(n));
    ticketOf('ticket' in first ? first : rejecting.relayer.submit(tx(n), powHeader(askedFor(first))));
    await flush();
  }
  const challenge = askedFor(rejecting.relayer.submit(tx(3)));
  assert.equal(challenge.effort, 4, 'the operator\'s maximum level, not busy for the rest of the hour');
  askedFor(rejecting.relayer.submit(tx(3), powHeader(challenge, 3))); // less than the maximum is not enough
  ticketOf(rejecting.relayer.submit(tx(3), powHeader(askedFor(rejecting.relayer.submit(tx(3))))));
});

test('relayer: with the attempts full, a submission that did the maximum work goes in without counting; less is refused', async () => {
  const { relayer } = setup({ pow: cheapPow('relayer', { minLevel: 0, maxLevel: 4 }, capturingLogger([])), limits: { attemptsPerHour: 2 } });
  ticketOf(relayer.submit(tx(1))); // 1 of 2: half full, the gate turns on
  ticketOf(relayer.submit(tx(2), powHeader(askedFor(relayer.submit(tx(2))))));
  const most = askedFor(relayer.submit(tx(3)));
  assert.equal(most.effort, 4);
  ticketOf(relayer.submit(tx(3), powHeader(most)));
  ticketOf(relayer.submit(tx(4), powHeader(askedFor(relayer.submit(tx(4))))));
  // With the proof of work switched off, a full cap still refuses (nothing else holds junk back).
  const off = setup({ limits: { attemptsPerHour: 1 } });
  ticketOf(off.relayer.submit(tx(1)));
  assert.equal((off.relayer.submit(tx(2)) as { error: string }).error, 'rate-limited');
});

test('relayer: a node rejection raises the relay gate like a refused paid request', async () => {
  const pow = cheapPow('relayer', { minLevel: 1, maxLevel: 4 }, capturingLogger([]));
  const { relayer, clock } = setup({ pow, limits: { rejectedPerHour: 100 } }, REJECTED);
  clock.now += 5 * MIN;
  ticketOf(relayer.submit(tx(1), powHeader(askedFor(relayer.submit(tx(1))))));
  await flush();
  assert.equal(askedFor(relayer.submit(tx(2))).effort, 2, 'one level up after the rejection');
});
