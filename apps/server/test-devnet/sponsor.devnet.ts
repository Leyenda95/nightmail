// On the devnet: the real payer process sponsors test-token mints (sealed and unsealed) and refuses, before
// spending anything, a mint over the cap and an unpaid purchase. Driven over its Unix socket as the relayer does.
// The full purchase (a user's shielded wallet paying the plan) was proved end to end in the 4.0 rehearsal
// and its real sealed bytes are a unit-test fixture (test/relayable-sponsored.test.ts); here
// the server-side SDK path of a sealed transaction runs for real: read as sealed, fee estimate, balanceFinalizedTransaction
// with DUST only, finalize without signing, submit, final answer.
// Needs the devnet running, contracts compiled with keys and the service payer stopped. Leaves test tokens minted to a
// throwaway key. Run only this one: cd apps/server && node --max-old-space-size=4096 --test --test-concurrency=1
//   --test-timeout=3600000 test-devnet/sponsor.devnet.ts
// With NIGHTMAIL_WRITE_FIXTURES=1 it also saves a client's sealed mint of 100, before the payer adds DUST, as
// test/fixtures/client-mint.hex (and the devnet token as client-mint.json) for test/relayable-sponsored.test.ts.
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, type ChildProcess } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import path from 'node:path';
import { Transaction, ZswapSecretKeys } from '@midnightntwrk/ledger-v9';
import { ctx as ctxOf, idK } from '@nightmail/midnight';
import { readClientTx } from '../src/chain/clientTx.ts';
import { openChain, type ChainContract } from '../src/chain/midnight.ts';
import { registryWitnesses } from '../src/chain/registry.ts';
import { loadConfig, readRegistryAddress, readTokenContract } from '../src/config.ts';
import { payerClient, payerSocketPath, type PayerReply } from '../src/payer/client.ts';
import { checkRelayable } from '../src/relayer/validate.ts';

const rand = () => new Uint8Array(randomBytes(32));
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const hex = (b: Uint8Array) => Buffer.from(b).toString('hex');

const config = loadConfig('undeployed');
const R = readRegistryAddress(config);
const TOKEN = readTokenContract(config) ?? assert.fail('no test token in contracts.json');
const client = payerClient(payerSocketPath(config.dataDir));
const output: string[] = [];
const timings: string[] = [];

let payer: ChildProcess | undefined;
let exited: Promise<number | null> | undefined;
let token: ChainContract;
let registry: ChainContract;

async function timed<T>(label: string, work: () => Promise<PayerReply<T>>): Promise<PayerReply<T>> {
  const t0 = performance.now();
  const reply = await work();
  timings.push(`${label.padEnd(36)} ${String(reply.status).padEnd(4)} ${JSON.stringify(reply.body).slice(0, 70).padEnd(70)} ${((performance.now() - t0) / 1000).toFixed(1).padStart(6)} s`);
  return reply;
}

function startPayer(): { child: ChildProcess; exit: Promise<number | null> } {
  const child = spawn(process.execPath, ['--max-old-space-size=4096', 'src/bin/operator-wallet.ts'], {
    cwd: path.resolve(import.meta.dirname, '..'),
    env: { ...process.env, NIGHTMAIL_NETWORK: 'undeployed' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  for (const stream of [child.stdout!, child.stderr!]) {
    stream.setEncoding('utf8');
    stream.on('data', (chunk: string) => { output.push(...chunk.split('\n').filter((line) => line && !line.includes('RPC-CORE'))); });
  }
  return { child, exit: new Promise((resolve) => child.once('exit', (code) => resolve(code))) };
}

async function health(): Promise<any> {
  return (await client.health()).body;
}

/** Waits until the payer is ready again (its DUST change may take a few blocks to come back). */
async function readyAgain(): Promise<void> {
  for (let i = 0; i < 90; i++, await sleep(1000)) if ((await health()).ready) return;
  assert.fail('the payer did not become ready again');
}

before(async () => {
  const started = startPayer();
  payer = started.child;
  exited = started.exit;
  const outcome = await Promise.race([
    started.exit.then((code) => ({ code })),
    (async () => {
      for (;;) {
        const h = await client.health().catch(() => undefined);
        if (h?.status === 200 && (h.body as { ready: boolean }).ready) return { ready: true };
        await sleep(500);
      }
    })(),
  ]);
  assert.ok('ready' in outcome, `the payer exited with code ${(outcome as { code: unknown }).code}:\n${output.join('\n')}`);
  // "The user": midnight-js with a throwaway shielded key, no wallet (never balances or submits). The mint's coin goes to it.
  const keys = ZswapSecretKeys.fromSeed(rand());
  const key = (k: string) => ({ toHexString: () => k });
  const user = { facade: { waitForSyncedState: async () => ({ shielded: { coinPublicKey: key(keys.coinPublicKey), encryptionPublicKey: key(keys.encryptionPublicKey) } }) } };
  const chain = await openChain(config, user as never);
  token = await chain.contract('token');
  registry = await chain.contract('registry', registryWitnesses(() => undefined));
});

after(async () => {
  if (payer) {
    payer.kill('SIGTERM');
    const code = await Promise.race([exited!, sleep(30_000).then(() => 'timeout' as const)]);
    if (code !== 0) console.log(`[sponsor.devnet] the payer exited with ${code}`);
  }
  console.log(`\nSponsored relays over the payer socket (devnet):\n${timings.join('\n')}`);
  console.log(`\nPayer output:\n${output.filter((line) => !line.startsWith('[wallet] syncing')).join('\n')}`);
});

/** A proved mint of `amount` to the throwaway key, sealed by "the user" or not. */
async function mintTx(amount: bigint, sealed: boolean): Promise<Uint8Array> {
  const t0 = performance.now();
  const prepared = await token.prepare(TOKEN.address, 'mint', {}, [amount, rand()]);
  timings.push(`${`user: prove mint ${amount}`.padEnd(36)} ${`${prepared.bytes.length} B`.padEnd(75)} ${((performance.now() - t0) / 1000).toFixed(1).padStart(6)} s`);
  if (!sealed) return prepared.bytes;
  return Transaction.deserialize('signature', 'proof', 'pre-binding', prepared.bytes).bind().serialize();
}

test('/health: ready, with the purchase and mint caps of their own', async () => {
  const h = await health();
  assert.equal(h.ready, true);
  assert.deepEqual(Object.keys(h.dustCapPerHour).sort(), ['issue', 'mint', 'purchase', 'relay']);
  assert.ok(BigInt(h.dustCapPerHour.mint) > 0n && BigInt(h.dustCapPerHour.purchase) > 0n);
});

test('a sealed mint: the relayer accepts it and the payer pays only its DUST, answered once final, counted as a mint', async () => {
  const bytes = await mintTx(100n, true);
  const { tx, stage } = readClientTx(bytes);
  assert.equal(stage, 'Finalized');
  assert.equal(checkRelayable(tx as never, { registry: R, token: TOKEN }, Date.now(), { stage, bytes: bytes.length }), null, 'the public relayer accepts it (real bytes, ttl included)');
  assert.equal(checkRelayable(tx as never, { registry: R, token: null }, Date.now(), { stage, bytes: bytes.length }), 'wrong-contract', 'not on mainnet');
  const before = await health();
  const relayed = await timed('relay (sealed mint 100)', () => client.relay(hex(bytes)));
  assert.equal(relayed.status, 200, JSON.stringify(relayed.body));
  assert.equal((relayed.body as { status: string }).status, 'SucceedEntirely', JSON.stringify(relayed.body));
  const after = await health();
  const fee = BigInt(after.dustSpentLastHour.mint) - BigInt(before.dustSpentLastHour.mint);
  timings.push(`${'mint fee (DUST)'.padEnd(36)} ${(Number(fee) / 1e15).toFixed(4)}`);
  assert.ok(fee > 0n && fee <= 10n ** 15n, `a mint costs the payer under 1 DUST (${fee})`);
  assert.equal(after.dustSpentLastHour.relay, before.dustSpentLastHour.relay, 'not counted as a plain call');
  await readyAgain();
});

test('fixture: a client sealed mint before the payer adds DUST (only with NIGHTMAIL_WRITE_FIXTURES=1)', { skip: process.env.NIGHTMAIL_WRITE_FIXTURES !== '1' }, async () => {
  const bytes = await mintTx(100n, true);
  const fixtures = new URL('../test/fixtures/', import.meta.url);
  writeFileSync(new URL('client-mint.hex', fixtures), `${hex(bytes)}\n`);
  writeFileSync(new URL('client-mint.json', fixtures), `${JSON.stringify({ registry: R, token: TOKEN }, null, 2)}\n`);
});

test('an unsealed mint is paid for too', async () => {
  const relayed = await timed('relay (unsealed mint 100)', async () => client.relay(hex(await mintTx(100n, false))));
  assert.equal((relayed.body as { status: string }).status, 'SucceedEntirely', JSON.stringify(relayed.body));
  await readyAgain();
});

test('a mint over the cap (1001) → 422 mint-too-large, without spending anything', async () => {
  const before = await health();
  const relayed = await timed('relay (sealed mint 1001)', async () => client.relay(hex(await mintTx(1001n, true))));
  assert.deepEqual([relayed.status, relayed.body], [422, { error: 'not-relayable', reason: 'mint-too-large' }]);
  assert.equal((await health()).dustSpentLastHour.mint, before.dustSpentLastHour.mint);
});

test('an unpaid sealed purchase (no coin pays the price) → 422 not-relayable, without spending anything', async () => {
  const price: bigint = (await registry.ledgerState(R)).price;
  const id = idK(ctxOf(R), rand(), 0n);
  const prepared = await registry.prepare(R, 'buyBono', { bono: undefined, j: 0n, opSk: new Uint8Array(32) }, [{ nonce: rand(), color: Buffer.from(TOKEN.color, 'hex'), value: price }, id]);
  const sealed = Transaction.deserialize('signature', 'proof', 'pre-binding', prepared.bytes).bind().serialize();
  const { tx, stage } = readClientTx(sealed);
  assert.equal(checkRelayable(tx as never, { registry: R, token: TOKEN }, Date.now(), { stage, bytes: sealed.length }), 'bad-offer', 'no input: the relayer refuses it');
  const before = await health();
  const relayed = await timed('relay (unpaid purchase)', () => client.relay(hex(sealed)));
  assert.equal(relayed.status, 422, JSON.stringify(relayed.body));
  assert.equal((relayed.body as { error: string }).error, 'not-relayable');
  assert.equal((await health()).dustSpentLastHour.purchase, before.dustSpentLastHour.purchase);
});

test('the same sealed mint twice: the node rejects the second with no fee, and the DUST it booked comes back', async () => {
  const bytes = hex(await mintTx(100n, true));
  assert.equal(((await timed('relay (sealed mint, first)', () => client.relay(bytes))).body as { status: string }).status, 'SucceedEntirely');
  await readyAgain();
  const before = await health();
  const again = await timed('relay (sealed mint, again)', () => client.relay(bytes));
  assert.equal((again.body as { status: string }).status, 'rejected', JSON.stringify(again.body));
  assert.equal((await health()).dustSpentLastHour.mint, before.dustSpentLastHour.mint, 'a rejection spends nothing');
  const coins: number[] = [];
  for (let i = 0; i < 12; i++, await sleep(5000)) {
    coins.push((await health()).dustCoins);
    if (coins.at(-1)! >= before.dustCoins) break;
  }
  timings.push(`${'DUST coins after the rejection'.padEnd(36)} ${before.dustCoins} → ${coins.join(' ')}`);
  assert.ok(coins.at(-1)! >= before.dustCoins, `coins: ${before.dustCoins} before, ${coins.at(-1)} after`);
});
