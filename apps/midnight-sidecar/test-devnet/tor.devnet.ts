// On the local devnet: the real sidecar process with the Tor bridge set, every Midnight service named so
// that it is NOT this machine (`*.devnet.invalid`), and a SOCKS5 stub standing in for the core's bridge that sends
// those names on to the devnet. The socket audit (test/socket-audit.ts, preloaded into the sidecar) records every
// connection the process really opens and every DNS lookup it makes. The wallet opens and syncs (the SDK's HTTP and
// WebSocket), the node answers chain.head, the contract is read, ping runs, and the faucet proves on the local proof
// server (straight to 127.0.0.1, never through the bridge). Expected: no socket off this machine, no DNS lookup, the
// bridge asked by name with the circuit of each kind of traffic.
//
// Needs the devnet and the deployed contracts (`bash tools/dev/up.sh`; the relayer is not used).
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { loadConfig } from '../../server/src/config.ts';
import { type Audit, escaped } from '../test/socket-audit.ts';
import { socksStub, type SocksStub } from '../test/socks-stub.ts';
import { Sidecar } from './sidecar-process.ts';

const contracts = JSON.parse(readFileSync(path.join(loadConfig('undeployed').dataDir, 'contracts.json'), 'utf8'));
const R: string = contracts.registry.address;
const work = mkdtempSync(path.join(tmpdir(), 'nightmail-tor-devnet-'));
const auditFile = path.join(work, 'audit.json');
const PASSWORD = randomBytes(16).toString('hex');
const CIRCUITS = { wallet: 'circuit-wallet', indexer: 'circuit-indexer', node: 'circuit-node', health: 'circuit-health' };
/** What "Tor" resolves: the devnet's services, by names this machine's DNS does not know. */
const DEVNET: Record<string, number> = { 'indexer.devnet.invalid': 8088, 'node.devnet.invalid': 9944 };

let stub: SocksStub;
let sidecar: Sidecar;

before(async () => {
  stub = await socksStub(PASSWORD, (host, port) => (DEVNET[host] === port ? { host: '127.0.0.1', port } : null));
  const env = {
    NODE_OPTIONS: `--import ${fileURLToPath(new URL('../test/socket-audit.ts', import.meta.url))}`,
    NIGHTMAIL_SOCKET_AUDIT_OUT: auditFile,
  };
  const saved = Object.fromEntries(Object.keys(env).map((k) => [k, process.env[k]]));
  Object.assign(process.env, env);
  try {
    ({ sidecar } = await Sidecar.start({
      endpoints: {
        proofServer: 'http://127.0.0.1:6300',
        indexer: 'http://indexer.devnet.invalid:8088/api/v4/graphql',
        indexerWs: 'ws://indexer.devnet.invalid:8088/api/v4/graphql/ws',
        node: 'ws://node.devnet.invalid:9944',
      },
      tor: { port: stub.port, password: PASSWORD, circuits: CIRCUITS },
    }));
  } finally {
    for (const [k, v] of Object.entries(saved)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  }
});

after(async () => {
  await stub.close();
  rmSync(work, { recursive: true, force: true });
});

test('through the Tor bridge on the devnet: no socket off this machine, no DNS lookup, a circuit per kind of traffic', { timeout: 20 * 60_000 }, async () => {
  const t0 = performance.now();
  try {
    const pong = await sidecar.call('ping', {});
    assert.ok(pong.indexer && pong.proofServer, JSON.stringify(pong));
    assert.ok((await sidecar.call('chain.head', {})).timestamp > 0, 'the node answered through the bridge');
    const snapshot = await sidecar.call('contract.snapshot', { contractAddress: R, limit: 1 });
    await sidecar.call('wallet.open', { seed: randomBytes(32).toString('hex'), stateKey: randomBytes(32).toString('hex'), stateDir: path.join(work, 'wallet') });
    await sidecar.call('wallet.sync', {});
    const minted = await sidecar.call('wallet.faucet', { tokenAddress: contracts.token.address, amount: String(snapshot.price) });
    assert.ok(typeof minted.tx === 'string' && minted.tx.length > 0, 'proved on the local proof server and sealed');
    console.log(`flow through the bridge: ${((performance.now() - t0) / 1000).toFixed(1)} s`);
  } finally {
    await sidecar.call('wallet.close', {}).catch(() => {});
    assert.equal(await sidecar.close(), 0, 'the sidecar exits cleanly (and writes its audit)');
  }

  const audit = JSON.parse(readFileSync(auditFile, 'utf8')) as Audit;
  const byDestination = new Map<string, number>();
  for (const c of audit.connects) byDestination.set(`${c.host}:${c.port}`, (byDestination.get(`${c.host}:${c.port}`) ?? 0) + 1);
  console.log(`sockets opened by the sidecar: ${[...byDestination].map(([d, n]) => `${d} ×${n}`).join(', ')}`);
  const users = new Map<string, Set<string>>();
  for (const h of stub.hits) users.set(h.user, (users.get(h.user) ?? new Set()).add(`${h.host}:${h.port}`));
  console.log(`asked of the bridge: ${[...users].map(([u, d]) => `${u} → ${[...d].join(' ')}`).join(', ')}`);

  assert.deepEqual(escaped(audit), [], 'no socket off this machine');
  assert.deepEqual(audit.lookups, [], 'no name looked up in this machine\'s DNS');
  const allowed = new Set([`127.0.0.1:${stub.port}`, '127.0.0.1:6300']);
  for (const destination of byDestination.keys()) assert.ok(allowed.has(destination), `only the bridge and the prover: ${destination}`);
  assert.ok(byDestination.has('127.0.0.1:6300'), 'the proof server was reached directly');
  assert.ok(stub.hits.every((h) => h.atyp === 3), 'only names, never an address');
  assert.deepEqual(users.get(CIRCUITS.wallet), new Set(['indexer.devnet.invalid:8088']), 'the wallet SDK on its circuit');
  assert.deepEqual(users.get(CIRCUITS.indexer), new Set(['indexer.devnet.invalid:8088']), 'contract reads on theirs');
  assert.deepEqual(users.get(CIRCUITS.node), new Set(['node.devnet.invalid:9944']), 'chain.head on its own');
  assert.deepEqual(users.get(CIRCUITS.health), new Set(['indexer.devnet.invalid:8088']), 'ping on its own');
});
