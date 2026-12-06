// The sidecar's embedded wallet (wallet.*) on the local devnet, with the real sidecar as a process (npm run test:devnet -w
// apps/midnight-sidecar). The test plays the core: it opens the wallet with a user seed (stored in .data/sidecar-devnet/
// to reuse state and funds across runs), mints TestToken with the faucet (sealed by the wallet and sent to the relayer,
// whose payer adds the DUST fee: the user wallet holds no NIGHT or DUST) and checks the balance, closing, and
// reopening with the state restored. A state saved before 0.3 (with NIGHT and DUST wallets) restores the same way.
//
// It needs the devnet running, the contracts deployed (.data/operator/undeployed/contracts.json) and the server's
// relayer and payer (`NIGHTMAIL_NETWORK=undeployed npm run mail-server -w apps/server`). Do not run alongside other
// devnet tests (they share the devnet and the payer).
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { loadConfig, REPO_ROOT } from '../../server/src/config.ts';
import { eventually, relay, rpcError, seconds, Sidecar } from './sidecar-process.ts';

const WALLET_UNAVAILABLE = -32013;
const MINT = 1_000n;

const config = loadConfig('undeployed');
const dataDir = path.join(REPO_ROOT, '.data', 'sidecar-devnet');
const stateDir = path.join(dataDir, 'wallet');
const contracts = JSON.parse(readFileSync(path.join(config.dataDir, 'contracts.json'), 'utf8'));
const timings: string[] = [];

/** Seed and state key of the devnet's "user": created once and reused. */
function userSecrets(): { seed: string; stateKey: string } {
  const file = path.join(dataDir, 'secrets.json');
  if (!existsSync(file)) {
    mkdirSync(dataDir, { recursive: true, mode: 0o700 });
    writeFileSync(file, JSON.stringify({ seed: randomBytes(32).toString('hex'), stateKey: randomBytes(32).toString('hex') }), { mode: 0o600, flag: 'wx' });
  }
  return JSON.parse(readFileSync(file, 'utf8'));
}

async function timed<T>(label: string, run: () => Promise<T>): Promise<T> {
  const t0 = performance.now();
  try {
    return await run();
  } finally {
    timings.push(`${label.padEnd(30)} ${seconds(performance.now() - t0)}`);
  }
}

let sidecar: Sidecar;
const secrets = userSecrets();
const open = () => sidecar.call('wallet.open', { ...secrets, stateDir });

before(async () => {
  ({ sidecar } = await Sidecar.start());
});

after(async () => {
  await sidecar?.call('wallet.close', {}).catch(() => {});
  assert.equal(await sidecar?.close(), 0, 'the sidecar exits cleanly');
  console.log(`\nTimings (embedded wallet):\n${timings.join('\n')}`);
});

test('before opening, the wallet is not available', async () => {
  const e = await rpcError(sidecar.call('wallet.balance', {}));
  assert.equal(e.code, WALLET_UNAVAILABLE);
  assert.deepEqual(e.data, { reason: 'not-open' });
});

test('opens, syncs and mints TestToken through the relayer', { timeout: 60 * 60_000 }, async () => {
  const opened = await timed('wallet.open', open);
  assert.match(opened.shieldedAddress, /^mn_shield-addr_undeployed1/);
  assert.ok(!('unshieldedAddress' in opened), 'no NIGHT address');
  assert.equal(opened.stateDiscarded, false);
  assert.deepEqual((await rpcError(open())).data, { reason: 'already-open' });

  const balance = await timed('wallet.sync', () => sidecar.call('wallet.sync', {}));
  assert.deepEqual(Object.keys(balance).sort(), ['synced', 'tokens'], 'shielded tokens only');
  assert.equal(balance.synced, true);

  const colorTokens = (b: any) => BigInt(b.tokens.find((t: any) => t.color === contracts.token.color)?.amount ?? '0');
  const before = colorTokens(balance);
  const minted = await timed('wallet.faucet (seal)', () =>
    sidecar.call('wallet.faucet', { tokenAddress: contracts.token.address, amount: MINT.toString() }));
  assert.match(minted.tx, /^[0-9a-f]+$/);
  const end = await timed('relay (mint)', () => relay(minted.tx));
  assert.equal(end.outcome, 'included', JSON.stringify(end));
  await eventually('the minted TestToken reaches the wallet', () => sidecar.call('wallet.balance', {}),
    (b: any) => colorTokens(b) === before + MINT, 90, 2000);
});

test('closes saving the state and reopens restoring it', { timeout: 30 * 60_000 }, async () => {
  const before = await sidecar.call('wallet.balance', {});
  await sidecar.call('wallet.close', {});
  assert.deepEqual((await rpcError(sidecar.call('wallet.balance', {}))).data, { reason: 'not-open' });
  const reopened = await timed('wallet.open (restored)', open);
  assert.equal(reopened.restored, true);
  const after = await timed('wallet.sync (restored)', () => sidecar.call('wallet.sync', {}));
  assert.deepEqual(after.tokens, before.tokens);
});
