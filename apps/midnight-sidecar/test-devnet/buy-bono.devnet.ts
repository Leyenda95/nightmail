// wallet.buyBono on the local devnet with the real sidecar as a process (npm run test:devnet -w apps/midnight-sidecar):
// buys a paid bono with TestToken from the embedded wallet (sealed by it, sent to the relayer, whose payer adds the
// DUST fee) and checks it is idempotent (a retry with the same `id`, even after cancelling midway, does not pay again).
//
// It uses the user wallet of wallet.devnet.ts (.data/sidecar-devnet/). If it lacks TestToken, it mints with the
// faucet. Needs the server's relayer and payer (`NIGHTMAIL_NETWORK=undeployed npm run mail-server -w apps/server`).
// Do not run alongside other devnet tests (they share the devnet and the payer).
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { loadConfig, REPO_ROOT } from '../../server/src/config.ts';
import { CALL_REJECTED, eventually, relay, rpcError, seconds, Sidecar } from './sidecar-process.ts';

const CANCELLED = -32004;
const NO_EXPIRY = 2 ** 32 - 1;
/** validUntil of a leaf issued in the registry's first period (0): good until the next one (bonoPeriods). */
const ISSUED_UNTIL = 1;
const config = loadConfig('undeployed');
const contracts = JSON.parse(readFileSync(path.join(config.dataDir, 'contracts.json'), 'utf8'));
const R: string = contracts.registry.address;
const dataDir = path.join(REPO_ROOT, '.data', 'sidecar-devnet');
const secrets = JSON.parse(readFileSync(path.join(dataDir, 'secrets.json'), 'utf8'));
const timings: string[] = [];

let sidecar: Sidecar;
let price: bigint;

const tokens = async () => {
  const b = await sidecar.call('wallet.balance', {});
  return BigInt(b.tokens.find((t: any) => t.color === contracts.token.color)?.amount ?? '0');
};

/** Leaf of the paid bono with that id (using the contract's pure circuits, via the sidecar). */
async function leafOf(id: string): Promise<string> {
  const { results } = await sidecar.call('contract.hashes', { contractAddress: R, ops: [{ op: 'leaf', id, plan: 'paid', validUntil: ISSUED_UNTIL }] });
  return results[0];
}

async function positionOf(id: string): Promise<number | null> {
  const { positions } = await sidecar.call('contract.findBonos', { contractAddress: R, leaves: [await leafOf(id)] });
  return positions[0];
}

async function timed<T>(label: string, run: () => Promise<T>): Promise<T> {
  const t0 = performance.now();
  try {
    return await run();
  } finally {
    timings.push(`${label.padEnd(30)} ${seconds(performance.now() - t0)}`);
  }
}

const buy = (id: string, amount = price) =>
  timed(`wallet.buyBono ${id.slice(0, 8)}…`, () => sidecar.call('wallet.buyBono', { contractAddress: R, id, amount: amount.toString() }));

/** What the core does with a sealed purchase: relays it and waits for its ticket. */
async function relayed(result: any) {
  assert.equal(result.outcome, 'sealed', JSON.stringify(result));
  assert.match(result.tx, /^[0-9a-f]+$/);
  assert.ok(Number.isSafeInteger(result.expiresAt) && result.expiresAt > Date.now(), 'the TTL of the intent');
  const end = await timed('relay (buyBono)', () => relay(result.tx));
  assert.equal(end.outcome, 'included', JSON.stringify(end));
}

before(async () => {
  ({ sidecar } = await Sidecar.start());
  await sidecar.call('wallet.open', { ...secrets, stateDir: path.join(dataDir, 'wallet') });
  await sidecar.call('wallet.sync', {});
  price = BigInt((await sidecar.call('contract.snapshot', { contractAddress: R, limit: 1 })).price);
  if ((await tokens()) < 3n * price) {
    const before = await tokens();
    const minted = await sidecar.call('wallet.faucet', { tokenAddress: contracts.token.address, amount: (5n * price).toString() });
    assert.equal((await relay(minted.tx)).outcome, 'included');
    await eventually('the minted TestToken arrives', tokens, (t) => t >= before + 5n * price, 90, 2000);
  }
});

after(async () => {
  await sidecar?.call('wallet.close', {}).catch(() => {});
  assert.equal(await sidecar?.close(), 0, 'the sidecar exits cleanly');
  console.log(`\nTimings (buyBono):\n${timings.join('\n')}`);
});

test('an amount that is not the price is rejected locally without charging', async () => {
  const before = await tokens();
  const e = await rpcError(buy(randomBytes(32).toString('hex'), price + 1n));
  assert.equal(e.code, CALL_REJECTED);
  assert.deepEqual(e.data, { reason: 'wrong-amount' });
  assert.equal(await tokens(), before);
});

test('buys a bono through the relayer and a retry with the same id does not pay again', { timeout: 30 * 60_000 }, async () => {
  const id = randomBytes(32).toString('hex');
  const before = await tokens();
  await relayed(await buy(id));
  await eventually('the leaf is in the tree', () => positionOf(id), (p) => p !== null, 30, 2000);
  const again = await buy(id);
  assert.equal(again.outcome, 'included', 'the retry does not buy again');
  await eventually('the wallet sees the payment', tokens, (t) => t === before - price, 30, 2000);
});

test('a refused purchase is released: its coins come back at once', { timeout: 30 * 60_000 }, async () => {
  const id = randomBytes(32).toString('hex');
  const before = await tokens();
  const sealed = await buy(id);
  assert.equal(sealed.outcome, 'sealed');
  // As the core does after a definite refusal (here it is simply never sent).
  const { released } = await sidecar.call('wallet.releasePurchase', { contractAddress: R, id, expiresAt: sealed.expiresAt });
  assert.equal(released, true);
  assert.equal(await tokens(), before, 'nothing booked any more');
  await relayed(await buy(id)); // a new purchase at once, no wait
  await eventually('the wallet sees ONE payment', tokens, (t) => t === before - price, 30, 2000);
});

test('cancelled mid-purchase, the retry never pays twice', { timeout: 60 * 60_000 }, async () => {
  const id = randomBytes(32).toString('hex');
  const before = await tokens();
  const { id: requestId, result } = sidecar.request('wallet.buyBono', { contractAddress: R, id, amount: price.toString() });
  sidecar.onNotification = (n) => {
    if (n.method === 'progress' && n.params.requestId === requestId && n.params.stage === 'paying') {
      setTimeout(() => sidecar.cancel(requestId), 4000);
    }
  };
  const outcome = await result.then((r: any) => r, (e) => e.code);
  sidecar.onNotification = () => {};
  if (outcome !== CANCELLED) await relayed(outcome);
  // Cancelled before recording: nothing was handed out, a new purchase is sealed. After recording: the retry waits
  // until the first one's TTL passes (it was never sent) and then seals another.
  const retry = await buy(id);
  if (retry.outcome === 'sealed') await relayed(retry);
  else assert.equal(retry.outcome, 'included');
  assert.notEqual(await positionOf(id), null);
  await eventually('the wallet sees ONE payment', tokens, (t) => t === before - price, 30, 2000);
});
