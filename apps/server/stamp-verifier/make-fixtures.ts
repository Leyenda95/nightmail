// Writes the stamp verifier's test stamps (tests/fixtures): sendStamp calls on the fixed SendStamp deployment
// (packages/midnight/stamp/deploy.json), proved on a local proof server, for bonos of the registry SIMULATOR
// (contracts/test/sim.ts: random secrets, no real data). The stamps are public by design (~6 KB each).
//
//   npm run compile:sim -w contracts           (the registry simulator)
//   node apps/server/stamp-verifier/make-fixtures.ts     proof server at PROOF_SERVER (default 127.0.0.1:6300)
//   PROVER=wasm node apps/server/stamp-verifier/make-fixtures.ts     no proof server: Midnight's WASM prover
//       (@midnightntwrk/zkir-v3, slower), with the public parameters of MIDNIGHT_PP or ~/.cache/midnight/zk-params
//       (the Compact compiler leaves them there).
//
// Regenerate only when SendStamp or its deployment change: the Rust tests check the values in fixtures.json.
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { CompiledContract } from '@midnight-ntwrk/compact-js';
import {
  createUnprovenCallTxFromInitialStates, createUnprovenDeployTxFromVerifierKeys,
} from '@midnight-ntwrk/midnight-js-contracts';
import { NodeZkConfigProvider } from '@midnight-ntwrk/midnight-js-node-zk-config-provider';
import {
  SerializedContractState, SerializedLedgerParameters, SerializedZswapChainState, ZKConfigRegistry, zkConfigToProvingKeyMaterial,
} from '@midnight-ntwrk/midnight-js-types';
import {
  CostModel, createCheckPayload, createProvingPayload, LedgerState, parseCheckResult, Transaction, TransactionContext,
  WellFormedStrictness, type ProvingProvider,
} from '@midnightntwrk/ledger-v9';
import { deploy, Plan, pc as regPc, hex } from '../../../contracts/test/sim.ts';

const STAMP_DIR = fileURLToPath(new URL('../../../contracts/managed/stamp', import.meta.url));
const DEPLOY = fileURLToPath(new URL('../../../packages/midnight/stamp/deploy.json', import.meta.url));
const OUT = fileURLToPath(new URL('./tests/fixtures/', import.meta.url));
const PROOF_SERVER = process.env['PROOF_SERVER'] ?? 'http://127.0.0.1:6300';
const NETWORK = 'undeployed';
const ZERO_KEY = '0'.repeat(64);
const DAY_MS = 86_400_000;

const { Contract, pureCircuits: stampPc } = await import(`${STAMP_DIR}/contract/index.js`);
type Bono = { s: Uint8Array; k: bigint; plan: number; validUntil: bigint };
type Priv = { bono: Bono; sendIndex: bigint; path: unknown };
const witnesses = {
  bonoSecret: ({ privateState: p }: any) => [p, p.bono.s],
  bonoLeafIndex: ({ privateState: p }: any) => [p, p.bono.k],
  bonoPlan: ({ privateState: p }: any) => [p, p.bono.plan],
  bonoValidUntil: ({ privateState: p }: any) => [p, p.bono.validUntil],
  sendIndex: ({ privateState: p }: any) => [p, p.sendIndex],
  bonoPath: ({ privateState: p }: any) => [p, p.path],
};
const zk = new NodeZkConfigProvider<string>(STAMP_DIR);
const compiled = CompiledContract.make('stamp', Contract).pipe(
  CompiledContract.withWitnesses(witnesses as never),
  CompiledContract.withCompiledFileAssets(STAMP_DIR),
);

const fixed = JSON.parse(readFileSync(DEPLOY, 'utf8'));
const fixedState = LedgerState.deserialize(Buffer.from(fixed.ledgerState, 'hex'));

/** Another local deployment of the same contract: same verifier key, another address. */
async function otherDeploy(): Promise<{ address: string; state: LedgerState }> {
  const dep: any = await createUnprovenDeployTxFromVerifierKeys(zk, ZERO_KEY,
    { compiledContract: compiled, initialPrivateState: undefined } as never, ZERO_KEY, { networkId: NETWORK, ttlSeconds: 1800 } as never);
  const tx: any = dep.private.unprovenTx.deserialize({ v9: Transaction });
  const blank = LedgerState.blank(NETWORK);
  const now = new Date();
  const strict = new WellFormedStrictness();
  strict.enforceBalancing = false;
  const seconds = BigInt(Math.floor(now.getTime() / 1000));
  const block = { secondsSinceEpoch: seconds, secondsSinceEpochErr: 0, parentBlockHash: '00'.repeat(32), lastBlockTime: seconds };
  const [state] = blank.apply(tx.wellFormed(blank, strict, now), new TransactionContext(blank, block));
  return { address: dep.public.contractAddress, state };
}

async function buildCall(state: LedgerState, address: string, args: unknown[], priv: Priv, ttl: Date) {
  const cs = state.index(address as never)!;
  const options = {
    compiledContract: compiled, contractAddress: address, circuitId: 'sendStamp', args, coinPublicKey: ZERO_KEY,
    initialContractState: SerializedContractState.fromBytes('v9', cs.serialize()),
    initialZswapChainState: SerializedZswapChainState.fromBytes('v9', state.zswap.serialize()),
    ledgerParameters: SerializedLedgerParameters.fromBytes('v9', state.parameters.serialize()),
    config: { networkId: NETWORK, ttlSeconds: 1800 },
    initialPrivateState: priv,
  };
  const built: any = await createUnprovenCallTxFromInitialStates(zk, options as never, ZERO_KEY);
  const tx: any = built.private.unprovenTx.deserialize({ v9: Transaction });
  const intents = tx.intents!;
  for (const [segment, intent] of intents) {
    intent.ttl = ttl;
    intents.set(segment, intent);
  }
  tx.intents = intents;
  return tx;
}

async function prove(unproven: any): Promise<Uint8Array> {
  const registry = new ZKConfigRegistry([zk]);
  const lookupKey = async (location: string) => {
    const config = await registry.resolveKeyLocation(location);
    return config === undefined ? undefined : zkConfigToProvingKeyMaterial(config);
  };
  const post = async (path: string, body: Uint8Array) => {
    const res = await fetch(`${PROOF_SERVER}${path}`, { method: 'POST', headers: { 'Content-Type': 'application/octet-stream' }, body: body as never });
    if (!res.ok) throw new Error(`proof server ${path}: HTTP ${res.status}`);
    return new Uint8Array(await res.arrayBuffer());
  };
  if (process.env['PROVER'] === 'wasm') {
    const ZKIR: string = '@midnightntwrk/zkir-v3';
    const { provingProvider } = await import(ZKIR);
    const dir = process.env['MIDNIGHT_PP'] ?? `${homedir()}/.cache/midnight/zk-params`;
    const wasm = provingProvider({ lookupKey, getParams: async (k: number) => new Uint8Array(readFileSync(`${dir}/bls_midnight_2p${k}`)) });
    return (await unproven.prove(wasm as ProvingProvider, CostModel.initialCostModel())).serialize();
  }
  const provider = {
    lookupKey,
    getParams: undefined as never,
    check: async (preimage: any, location: string) => parseCheckResult(await post('/check', createCheckPayload(preimage, (await lookupKey(location))?.ir))),
    prove: async (preimage: any, location: string, overwrite: any) => post('/prove', createProvingPayload(preimage, overwrite, await lookupKey(location))),
  } as unknown as ProvingProvider;
  return (await unproven.prove(provider, CostModel.initialCostModel())).serialize();
}

const reg = await deploy();
// A period other than 0, so that the stamps carry a period that shows in the transcript.
await reg.advancePeriod();
const ctx: Uint8Array = regPc.ctxOf({ bytes: Buffer.from(reg.address, 'hex') });
for (let i = 0; i < 3; i++) await reg.issue(Plan.free);
const bono = await reg.issue(Plan.paid);
await reg.issue(Plan.free);
const root = reg.view().bonos.root();
const path = reg.pathNow(bono);
const day = BigInt(Math.floor(Date.now() / DAY_MS));
const endOfDay = new Date(Number(day + 1n) * DAY_MS);
const period = reg.view().period as bigint;
/** The envelope and the server each stamp is for: fixed values, so the tests can look for them. */
const eph = (k: bigint) => new Uint8Array(32).fill(0xe0 + Number(k));
const server: Uint8Array = stampPc.serverId(new Uint8Array(64).fill(0).map((_, i) => 'nightmail.local'.charCodeAt(i) || 0));
const args = (k: bigint) => [ctx, root, day, period, eph(k), server];

mkdirSync(OUT, { recursive: true });
const expected: Record<string, unknown> = {};
const fieldHex = (f: bigint) => f.toString(16).padStart(64, '0');
for (const k of [0n, 1n]) {
  const bytes = await prove(await buildCall(fixedState, fixed.address, args(k), { bono, sendIndex: k, path }, endOfDay));
  const nul: Uint8Array = stampPc.sendNullifier(ctx, bono.s, day, k);
  writeFileSync(`${OUT}valid-${k}.bin`, bytes);
  expected[`valid-${k}.bin`] = {
    ctx: hex(ctx), root: fieldHex(root.field), day: Number(day), nul: hex(nul), period: Number(period), eph: hex(eph(k)), server: hex(server),
  };
}
// A valid proof whose TTL is not the end of its day (one hour earlier).
writeFileSync(`${OUT}wrong-ttl.bin`,
  await prove(await buildCall(fixedState, fixed.address, args(2n), { bono, sendIndex: 2n, path }, new Date(endOfDay.getTime() - 3_600_000))));
// A valid proof on another deployment of the same contract (another address).
const other = await otherDeploy();
writeFileSync(`${OUT}other-address.bin`,
  await prove(await buildCall(other.state, other.address, args(3n), { bono, sendIndex: 3n, path }, endOfDay)));
writeFileSync(`${OUT}fixtures.json`, `${JSON.stringify({ address: fixed.address, otherAddress: other.address, stamps: expected }, null, 2)}\n`);
console.log(`fixtures written to ${OUT} (day ${day}, root ${fieldHex(root.field).slice(0, 16)}…)`);
