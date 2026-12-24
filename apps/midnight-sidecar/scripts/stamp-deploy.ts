// The fixed local "deployment" of SendStamp (contracts/src/SendStamp.compact): its deploy transaction,
// built from the compiled verifier key, applied to a blank ledger. Nothing goes to any network. Run ONCE: the address
// it draws (the deploy carries a random nonce) is what app and server must share, so a second run would split users.
//
//   node apps/midnight-sidecar/scripts/stamp-deploy.ts          writes packages/midnight/stamp/deploy.json if missing
//   node apps/midnight-sidecar/scripts/stamp-deploy.ts --check  checks that its verifier key is the compiled one
//
// When SendStamp.compact itself changes (as when it changed to have stamps bound to their envelope and
// server, bonos that expire) there is no way around a new deployment: delete deploy.json, run this again and follow
// the list in apps/server/README.md (the pinned address and state hash, the verifier's test stamps). Apps and server
// are then updated together.
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { CompiledContract } from '@midnight-ntwrk/compact-js';
import { createUnprovenDeployTxFromVerifierKeys } from '@midnight-ntwrk/midnight-js-contracts';
import { NodeZkConfigProvider } from '@midnight-ntwrk/midnight-js-node-zk-config-provider';
import { LedgerState, Transaction, TransactionContext, WellFormedStrictness } from '@midnightntwrk/ledger-v9';

const STAMP_DIR = fileURLToPath(new URL('../../../contracts/managed/stamp', import.meta.url));
const OUT = fileURLToPath(new URL('../../../packages/midnight/stamp/deploy.json', import.meta.url));
/** Never on chain: one fixed network id for every app and server, whatever network the registry is on. */
const NETWORK = 'undeployed';
const ZERO_KEY = '0'.repeat(64);

const verifier = readFileSync(`${STAMP_DIR}/keys/sendStamp.verifier`);
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

if (process.argv.includes('--check')) {
  const fixed = JSON.parse(readFileSync(OUT, 'utf8'));
  if (fixed.verifierSha256 !== sha256(verifier)) {
    console.error('SendStamp changed: its verifier key is not the one deployed in packages/midnight/stamp/deploy.json');
    process.exit(1);
  }
  console.log(`SendStamp ${fixed.address}: verifier key matches`);
  process.exit(0);
}
if (existsSync(OUT)) {
  console.error(`${OUT} exists: SendStamp's address is fixed. Delete it only for a new incompatible version.`);
  process.exit(1);
}

const { Contract } = await import(pathToFileURL(`${STAMP_DIR}/contract/index.js`).href);
const unused = () => { throw new Error('not called by a deploy'); };
const witnesses = Object.fromEntries(
  ['bonoSecret', 'bonoLeafIndex', 'bonoPlan', 'bonoValidUntil', 'sendIndex', 'bonoPath'].map((name) => [name, unused]),
);
const compiled = CompiledContract.make('stamp', Contract).pipe(
  CompiledContract.withWitnesses(witnesses as never),
  CompiledContract.withCompiledFileAssets(STAMP_DIR),
);
const zk = new NodeZkConfigProvider<string>(STAMP_DIR);
const deploy: any = await createUnprovenDeployTxFromVerifierKeys(
  zk,
  ZERO_KEY,
  { compiledContract: compiled, initialPrivateState: undefined } as never,
  ZERO_KEY,
  { networkId: NETWORK, ttlSeconds: 1800 } as never,
);
const tx: any = deploy.private.unprovenTx.deserialize({ v9: Transaction });
const blank = LedgerState.blank(NETWORK);
const now = new Date();
const strict = new WellFormedStrictness();
strict.enforceBalancing = false;
const seconds = BigInt(Math.floor(now.getTime() / 1000));
const block = { secondsSinceEpoch: seconds, secondsSinceEpochErr: 0, parentBlockHash: '00'.repeat(32), lastBlockTime: seconds };
const [state, result] = blank.apply(tx.wellFormed(blank, strict, now), new TransactionContext(blank, block));
if (result.type !== 'success') throw new Error(`SendStamp deploy: ${result.type}`);
const address: string = deploy.public.contractAddress;
const contract = state.index(address as never);
if (!contract?.operation('sendStamp')) throw new Error('SendStamp deploy: no sendStamp operation');
writeFileSync(
  OUT,
  `${JSON.stringify(
    {
      network: NETWORK,
      address,
      verifierSha256: sha256(verifier),
      contractState: Buffer.from(contract.serialize()).toString('hex'),
      ledgerState: Buffer.from(state.serialize()).toString('hex'),
    },
    null,
    2,
  )}\n`,
);
console.log(`SendStamp fixed at ${address}`);
