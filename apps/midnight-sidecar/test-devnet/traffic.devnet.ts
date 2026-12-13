// On the local devnet: the real sidecar process, recorded (traffic-recorder.ts) while a brand-new
// profile mints TestToken, buys the paid plan and registers a mailbox with it, sends nothing but the allowed traffic
// (test/traffic.ts): no NIGHT or DUST address, no seed or secret key, no viewing key, no per-transaction query, and
// nothing to the node but `chain.head` (a constant request). The test plays the core: it calls `chain.head` as the
// core does before re-proving and to time an inclusion, and sends the sealed transactions to the relayer itself (that
// traffic is the core's, not the sidecar's). test/traffic.test.ts runs the same check without a devnet.
//
// Needs the devnet, the deployed contracts and the relayer with its payer (`bash tools/dev/up.sh`). Do not run
// alongside other devnet tests (they share the devnet and the payer).
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { loadConfig } from '../../server/src/config.ts';
import { type Hit, nodeHttp, summary, trafficProblems, walletSecrets } from '../test/traffic.ts';
import { eventually, proveCall, relay, Sidecar } from './sidecar-process.ts';

const NO_EXPIRY = 2 ** 32 - 1;
/** validUntil of a leaf issued in the registry's first period (0): good until the next one (bonoPeriods). */
const ISSUED_UNTIL = 1;
const init = JSON.parse(readFileSync(new URL('../../../packages/test-vectors/rpc/initialize.json', import.meta.url), 'utf8'));
const contracts = JSON.parse(readFileSync(path.join(loadConfig('undeployed').dataDir, 'contracts.json'), 'utf8'));
const R: string = contracts.registry.address;
const rand = (n = 32) => randomBytes(n).toString('hex');
const work = mkdtempSync(path.join(tmpdir(), 'nightmail-traffic-devnet-'));
const seed = randomBytes(32);

let sidecar: Sidecar;

before(async () => {
  writeFileSync(path.join(work, 'secrets.json'), JSON.stringify(walletSecrets(seed, init.network)), { mode: 0o600 });
  // Only this child gets the recorder (the core clears the sidecar's environment, so the app never loads it).
  const env = {
    NODE_OPTIONS: `--import ${fileURLToPath(new URL('./traffic-recorder.ts', import.meta.url))}`,
    NIGHTMAIL_TRAFFIC_OUT: work,
    NIGHTMAIL_TRAFFIC_SECRETS: path.join(work, 'secrets.json'),
  };
  const saved = Object.fromEntries(Object.keys(env).map((k) => [k, process.env[k]]));
  Object.assign(process.env, env);
  try {
    ({ sidecar } = await Sidecar.start());
  } finally {
    for (const [k, v] of Object.entries(saved)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  }
});

after(() => rmSync(work, { recursive: true, force: true }));

test('a new profile mints, buys the plan and registers a mailbox sending only the allowed traffic', { timeout: 30 * 60_000 }, async () => {
  try {
    await sidecar.call('wallet.open', { seed: seed.toString('hex'), stateKey: rand(), stateDir: path.join(work, 'wallet') });
    await sidecar.call('wallet.sync', {});
    const tokens = async () => {
      const b = await sidecar.call('wallet.balance', {});
      return BigInt(b.tokens.find((t: any) => t.color === contracts.token.color)?.amount ?? '0');
    };
    const price = BigInt((await sidecar.call('contract.snapshot', { contractAddress: R, limit: 1 })).price);

    const minted = await sidecar.call('wallet.faucet', { tokenAddress: contracts.token.address, amount: price.toString() });
    assert.equal((await relay(minted.tx)).outcome, 'included');
    await eventually('the minted TestToken arrives', tokens, (t) => t === price, 90, 2000);

    const s = rand();
    const [id] = (await sidecar.call('contract.hashes', { contractAddress: R, ops: [{ op: 'idK', s, k: 0 }] })).results;
    const bought = await sidecar.call('wallet.buyBono', { contractAddress: R, id, amount: price.toString() });
    assert.equal(bought.outcome, 'sealed', JSON.stringify(bought));
    assert.equal((await relay(bought.tx)).outcome, 'included');
    const [leaf] = (await sidecar.call('contract.hashes', { contractAddress: R, ops: [{ op: 'leaf', id, plan: 'paid', validUntil: ISSUED_UNTIL }] })).results;
    await eventually('the bono is in the tree', () => sidecar.call('contract.findBonos', { contractAddress: R, leaves: [leaf] }),
      (r: any) => r.positions[0] !== null, 60, 2000);

    const mailbox = await proveCall(sidecar, {
      contractAddress: R, circuit: 'registerMailbox',
      args: { name: `traffic.${Date.now().toString(36)}`, encPk: rand(), authPk: rand(), nameCipher: rand(104) },
      witnesses: { s, k: 0, plan: 'paid', validUntil: ISSUED_UNTIL, j: 0 },
    });
    assert.equal((await relay(mailbox.tx)).outcome, 'included');
    assert.ok((await sidecar.call('chain.head', {})).timestamp > 0, 'the node answered chain.head');
  } finally {
    await sidecar.call('wallet.close', {}).catch(() => {});
    assert.equal(await sidecar.close(), 0, 'the sidecar exits cleanly (and writes its recording)');
  }

  const files = readdirSync(work).filter((f) => /^\d+\.json$/.test(f));
  assert.equal(files.length, 1, 'one recorded process');
  const { hits } = JSON.parse(readFileSync(path.join(work, files[0]), 'utf8')) as { hits: Hit[] };
  console.log(`sidecar traffic (mint, purchase, mailbox):\n${summary(hits)}`);
  const { indexer, indexerWs, proofServer, node } = init.endpoints;
  assert.deepEqual(trafficProblems(hits, {
    endpoints: { indexer, indexerWs, proofServer, node },
    contracts: [R, contracts.token.address],
    tcp: [new URL(indexer).host, new URL(proofServer).host],
  }), []);
  const sent = (doc: string) => hits.some((h) => (h.kind === 'ws-send' || h.kind === 'http') && h.body?.includes(doc));
  assert.ok(sent('zswapLedgerEvents'), 'the wallet followed the shielded stream');
  assert.ok(hits.some((h) => h.kind === 'http' && h.url === `${proofServer}/prove`), 'it proved');
  assert.ok(hits.some((h) => h.kind === 'http' && h.url === nodeHttp(node)), 'chain.head reached the node');
});
