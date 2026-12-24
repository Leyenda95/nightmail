// Maintenance updates (chain/maintenance.ts) against the real ledger, with no network: a registry is deployed on a
// blank local ledger and each update is applied to it as a node would (signatures checked). Covers a multi-signature authority (a
// committee with a threshold, the notice kept by each signer) and the one upgrade pending today: the registry deployed
// on preprod before bonos expired (its two changed verifier keys are in fixtures/registry-before-periods) brought to
// the compiled contract without redeploying.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { promisify } from 'node:util';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { CompiledContract } from '@midnight-ntwrk/compact-js';
import { createUnprovenDeployTxFromVerifierKeys } from '@midnight-ntwrk/midnight-js-contracts';
import { NodeZkConfigProvider } from '@midnight-ntwrk/midnight-js-node-zk-config-provider';
import {
  ContractDeploy, ContractMaintenanceAuthority, ContractOperation, ContractState, Intent, LedgerState, sampleSigningKey, Transaction,
  TransactionContext, WellFormedStrictness,
} from '@midnightntwrk/ledger-v9';
import { REGISTRY_CIRCUITS } from '@nightmail/midnight';
import { REPO_ROOT } from '../src/config.ts';
import {
  authorityOf, checkAgainstChain, checkCommittee, checkProposal, circuitsOf, DEFAULT_NOTICE_HOURS, describeProposal, differenceFrom,
  expectedAfter, insertsOnlyCompiled, keyHash, MaintenanceError, maintenanceTx, newProposal, noticeHours, planCircuits, type Proposal,
  type SigningKey, signingKeyOf, signProposal, type Step, verifyingKeyOf,
} from '../src/chain/maintenance.ts';
import { registryWitnesses } from '../src/chain/registry.ts';

const REGISTRY = path.join(REPO_ROOT, 'contracts', 'managed', 'registry');
const skip = existsSync(path.join(REGISTRY, 'keys')) ? false : 'the registry is not compiled with keys (npm run compile -w contracts)';
const BEFORE = new URL('./fixtures/registry-before-periods/', import.meta.url);
const NETWORK = 'undeployed';
const NOW = new Date('2026-12-13T12:00:00.000Z');
const HOUR = 3_600_000;
const sha256 = (b: Uint8Array) => createHash('sha256').update(b).digest('hex');

/** Circuit → compiled verifier key. */
function compiledKeys(): Map<string, Uint8Array> {
  const dir = path.join(REGISTRY, 'keys');
  return new Map(readdirSync(dir).filter((f) => f.endsWith('.verifier')).sort()
    .map((f) => [f.slice(0, -'.verifier'.length), new Uint8Array(readFileSync(path.join(dir, f)))] as const));
}

/** The circuits of the registry as it is on preprod today: no advancePeriod, and the earlier issueBono and buyBono. */
function keysBeforePeriods(): Map<string, Uint8Array> {
  const keys = compiledKeys();
  keys.delete('advancePeriod');
  for (const circuit of ['issueBono', 'buyBono']) keys.set(circuit, new Uint8Array(readFileSync(new URL(`${circuit}.verifier`, BEFORE))));
  return keys;
}

/** A local ledger with one registry deployed, whose maintenance authority is `owner` alone. */
async function localRegistry(owner: SigningKey, circuits: Map<string, Uint8Array> = compiledKeys()) {
  const { Contract, pureCircuits } = await import(`${REGISTRY}/contract/index.js`);
  const compiled = CompiledContract.make('registry', Contract).pipe(
    CompiledContract.withWitnesses(registryWitnesses() as never), CompiledContract.withCompiledFileAssets(REGISTRY),
  );
  const built: any = await createUnprovenDeployTxFromVerifierKeys(
    new NodeZkConfigProvider<string>(REGISTRY), '0'.repeat(64),
    { compiledContract: compiled, initialPrivateState: {}, signingKey: owner, args: [pureCircuits.operatorKey(new Uint8Array(32).fill(7)), new Uint8Array(32).fill(1), 5n] } as never,
    '0'.repeat(64), { networkId: NETWORK, ttlSeconds: 1800 } as never,
  );
  // The same data and authority, with the circuits asked for (the deploy helper only knows the compiled ones).
  const initial: ContractState = built.private.unprovenTx.deserialize({ v9: Transaction }).intents.get(1).actions[0].initialState;
  const state = new ContractState();
  state.data = initial.data;
  state.maintenanceAuthority = new ContractMaintenanceAuthority(initial.maintenanceAuthority.committee, initial.maintenanceAuthority.threshold, 0n);
  for (const [circuit, key] of circuits) {
    const op = new ContractOperation();
    op.verifierKey = key;
    state.setOperation(circuit, op);
  }
  const deploy = new ContractDeploy(state);
  const strict = new WellFormedStrictness();
  strict.enforceBalancing = false; // nobody pays fees on this ledger; signatures and everything else are checked
  const seconds = BigInt(Math.floor(NOW.getTime() / 1000));
  const block = { secondsSinceEpoch: seconds, secondsSinceEpochErr: 0, parentBlockHash: '00'.repeat(32), lastBlockTime: seconds };
  let ledger = LedgerState.blank(NETWORK);
  /** Applies a transaction as a block would. Returns '' if it was applied whole, otherwise why not. */
  const apply = (tx: any): string => {
    try {
      const [next, result] = ledger.apply(tx.wellFormed(ledger, strict, NOW), new TransactionContext(ledger, block));
      if (result.type !== 'success') return `${result.type}: ${(result as { error?: string }).error ?? ''}`;
      ledger = next;
      return '';
    } catch (e) {
      return `refused: ${e instanceof Error ? e.message : e}`;
    }
  };
  assert.equal(apply(Transaction.fromParts(NETWORK, undefined, undefined, Intent.new(new Date(NOW.getTime() + HOUR)).addDeploy(deploy))), '');
  const address: string = deploy.address;
  const contract = () => ledger.index(address)!;
  return {
    address, contract, apply,
    /** Builds the transaction for those signatures (as `maintenance submit` does) and applies it. */
    submit: async (p: Proposal, signatures: unknown[], now = NOW) => {
      const bytes = await maintenanceTx(p, signatures, now, new Date(NOW.getTime() + HOUR));
      return apply(Transaction.deserialize('signature', 'proof', 'pre-binding', bytes));
    },
    propose: (steps: Step[], notice?: number) => newProposal(
      { network: NETWORK, contract: 'registry', address, authority: authorityOf(contract()), steps, reason: 'test' }, NOW, notice),
  };
}

const keys = (n: number) => Array.from({ length: n }, () => sampleSigningKey() as SigningKey);
const hashes = (circuits: Map<string, Uint8Array>) => Object.fromEntries([...circuits].map(([name, key]) => [name, sha256(key)]));

test('the fixture is the registry deployed before bonos expired, and the list of known keys names both versions', { skip }, () => {
  for (const circuit of ['issueBono', 'buyBono']) {
    const before = sha256(keysBeforePeriods().get(circuit)!);
    assert.notEqual(before, sha256(compiledKeys().get(circuit)!), circuit);
    assert.deepEqual(REGISTRY_CIRCUITS.circuits[circuit], [sha256(compiledKeys().get(circuit)!), before], circuit);
  }
});

test('the pending upgrade: the registry of before periods becomes the compiled one with a single signed update', { skip }, async () => {
  const [owner] = keys(1);
  const chain = await localRegistry(owner!, keysBeforePeriods());
  assert.deepEqual(authorityOf(chain.contract()), { committee: [verifyingKeyOf(owner!)], threshold: 1, counter: 0 });
  const steps = planCircuits(circuitsOf(chain.contract()), compiledKeys());
  assert.deepEqual(steps.map((s) => `${s.op} ${(s as { circuit: string }).circuit}`),
    ['insert advancePeriod', 'remove buyBono', 'insert buyBono', 'remove issueBono', 'insert issueBono'],
    'only what changed: createAlias, registerMailbox and setPrice are left alone');
  const p = chain.propose(steps);
  checkAgainstChain(p, chain.contract());
  assert.ok(insertsOnlyCompiled(p, compiledKeys()));
  const expected = expectedAfter(p, chain.contract());
  const before = chain.contract().data.state.toString();
  assert.equal(await chain.submit(p, [signProposal(p, owner!, NOW)]), '');
  assert.deepEqual(hashes(circuitsOf(chain.contract())), hashes(compiledKeys()), 'exactly the compiled circuits');
  assert.equal(differenceFrom(expected, chain.contract()), '');
  assert.deepEqual(authorityOf(chain.contract()), { committee: [verifyingKeyOf(owner!)], threshold: 1, counter: 1 }, 'the counter records the update');
  assert.equal(chain.contract().data.state.toString(), before, 'the state (bonos, addresses, price) is untouched');
  // Nothing left to do, and the same update cannot be applied twice.
  assert.deepEqual(planCircuits(circuitsOf(chain.contract()), compiledKeys()), []);
  assert.throws(() => checkAgainstChain(p, chain.contract()), /counter 1, the proposal was written for 0/);
  assert.match(await chain.submit(p, [signProposal(p, owner!, NOW)]), /did not match the expected one/);
  assert.equal(chain.contract().maintenanceAuthority.counter, 1n);
});

test('a committee of 2 of 3: one signature is not enough, two are, whoever sends the transaction', { skip }, async () => {
  const [owner, a, b, c] = keys(4);
  const chain = await localRegistry(owner!);
  const committee = [a!, b!, c!].map(verifyingKeyOf);
  // The single key of the deployment hands the authority over to the committee.
  const handover = chain.propose([{ op: 'replace-authority', committee, threshold: 2 }]);
  const afterHandover = expectedAfter(handover, chain.contract());
  assert.equal(await chain.submit(handover, [signProposal(handover, owner!, NOW)]), '');
  assert.deepEqual(authorityOf(chain.contract()), { committee, threshold: 2, counter: 1 });
  assert.equal(differenceFrom(afterHandover, chain.contract()), '');

  // From now on the old key is worth nothing.
  const steps: Step[] = [{ op: 'remove', circuit: 'setPrice' }];
  const p = chain.propose(steps);
  assert.throws(() => signProposal(p, owner!, NOW), /not in the committee/);
  const one = signProposal(p, a!, NOW);
  await assert.rejects(chain.submit(p, [one]), /1 valid signature\(s\), 2 needed/);
  await assert.rejects(chain.submit(p, [one, one]), /1 valid signature\(s\), 2 needed/, 'a key counts once');
  await assert.rejects(chain.submit(p, [one, { ...signProposal(p, c!, NOW), signer: verifyingKeyOf(b!) }]), /signature of .* is not valid/);
  await assert.rejects(chain.submit(p, [one, { ...signProposal(p, c!, NOW), digest: 'ab'.repeat(32) }]), /another proposal/);
  assert.ok(chain.contract().operation('setPrice'), 'nothing was applied');
  // Signatures given out of committee order are put in order.
  assert.equal(await chain.submit(p, [signProposal(p, c!, NOW), one]), '');
  assert.equal(chain.contract().operation('setPrice'), undefined);
  assert.equal(chain.contract().maintenanceAuthority.counter, 2n);
});

test('the ledger itself refuses what the checks here refuse: too few signatures, a foreign key, a key not removed first', { skip }, async () => {
  const [owner, a, b, stranger] = keys(4);
  const chain = await localRegistry(owner!);
  const committee = [a!, b!].map(verifyingKeyOf);
  const handover = chain.propose([{ op: 'replace-authority', committee, threshold: 2 }]);
  assert.equal(await chain.submit(handover, [signProposal(handover, owner!, NOW)]), '');
  const rekey = compiledKeys().get('createAlias')!;
  const p = chain.propose([{ op: 'insert', circuit: 'rekey', verifierKey: Buffer.from(rekey).toString('hex') }]);
  // Built by hand, past every check of maintenance.ts, as an attacker with the server (and one key) would.
  const { MaintenanceUpdate, VerifierKeyInsert, ContractOperationVersionedVerifierKey, signData } = await import('@midnightntwrk/ledger-v9');
  const raw = (signers: [number, SigningKey][], circuit = 'rekey') => {
    let update = new MaintenanceUpdate(chain.address, [new VerifierKeyInsert(circuit, new ContractOperationVersionedVerifierKey('v4', rekey))], 1n);
    const data = update.dataToSign;
    for (const [index, key] of signers) update = update.addSignature(BigInt(index), signData(key, data));
    return Transaction.fromParts(NETWORK, undefined, undefined, Intent.new(new Date(NOW.getTime() + HOUR)).addMaintenanceUpdate(update));
  };
  const { CostModel } = await import('@midnightntwrk/ledger-v9');
  const nothingToProve = { check: async () => [], prove: async () => new Uint8Array(), lookupKey: async () => undefined };
  const tryRaw = async (tx: any) => chain.apply(await tx.prove(nothingToProve as never, CostModel.initialCostModel()));
  assert.match(await tryRaw(raw([[0, a!]])), /does not meet required threshold \(1\/2 signatures\)/);
  assert.match(await tryRaw(raw([[0, a!], [1, stranger!]])), /signature for key id 1 invalid/);
  assert.match(await tryRaw(raw([[0, a!], [1, b!]], 'createAlias')), /already present/);
  assert.equal(chain.contract().operation('rekey'), undefined);
  assert.equal(chain.contract().maintenanceAuthority.counter, 1n);
  // With both signatures the circuit goes in: the committee can do anything, which is why the app watches (circuits.ts).
  assert.equal(await chain.submit(p, [signProposal(p, a!, NOW), signProposal(p, b!, NOW)]), '');
  assert.ok(chain.contract().operation('rekey'));
});

test('the notice is kept by each signer: not before the announced time, nor before this machine has known it long enough', { skip }, async () => {
  const [owner] = keys(1);
  const chain = await localRegistry(owner!);
  const p = chain.propose([{ op: 'remove', circuit: 'setPrice' }], 48);
  assert.equal(p.notBefore, new Date(NOW.getTime() + 48 * HOUR).toISOString());
  assert.throws(() => signProposal(p, owner!, new Date(NOW.getTime() + 47 * HOUR)), /too early: this proposal may be signed here from 2026-12-15T12:00:00.000Z/);
  const late = new Date(NOW.getTime() + 48 * HOUR);
  const signature = signProposal(p, owner!, late);
  // Nor is it applied early by whoever holds the signatures.
  await assert.rejects(chain.submit(p, [signature], NOW), /too early: this proposal may be applied from/);
  assert.equal(await chain.submit(p, [signature], late), '');

  // A network with a notice period (any that is not a test network): a proposal cannot promise less, a backdated one
  // does not fool a signer who has only just seen it, and an edited date breaks nothing but is still too early.
  assert.equal(noticeHours('undeployed'), 0);
  assert.equal(noticeHours('preprod'), 0);
  assert.equal(noticeHours('mainnet'), DEFAULT_NOTICE_HOURS);
  const main = { network: 'mainnet', contract: 'registry', address: chain.address, authority: authorityOf(chain.contract()), steps: p.steps, reason: 'test' };
  assert.throws(() => newProposal(main, NOW, 24), /announced at least 168 h before/);
  const backdated = newProposal(main, new Date(NOW.getTime() - 200 * HOUR));
  assert.throws(() => signProposal(backdated, owner!, NOW, NOW.getTime()), /too early: this proposal may be signed here from 2026-12-20T12:00:00.000Z/);
  assert.throws(() => signProposal(backdated, owner!, NOW, NOW.getTime() - 167 * HOUR), /too early/);
  assert.equal(signProposal(backdated, owner!, NOW, NOW.getTime() - 168 * HOUR).digest, backdated.digest);
  assert.throws(() => checkProposal({ ...backdated, notBefore: backdated.announcedAt }), /less notice than mainnet requires/);
});

test('a proposal is recomputed by whoever reads it: an altered file, or a key that is not the compiled one, shows', { skip }, async () => {
  const [owner] = keys(1);
  const chain = await localRegistry(owner!, keysBeforePeriods());
  const p = chain.propose(planCircuits(circuitsOf(chain.contract()), compiledKeys()));
  assert.deepEqual(checkProposal(JSON.parse(JSON.stringify(p))), p, 'survives being written to a file');
  // Someone swaps the key of issueBono for another valid one and leaves the digest alone.
  const other = Buffer.from(compiledKeys().get('setPrice')!).toString('hex');
  const swapped = { ...p, steps: p.steps.map((s) => (s.op === 'insert' && s.circuit === 'issueBono' ? { ...s, verifierKey: other } : s)) };
  assert.throws(() => checkProposal(swapped), /the file was altered/);
  assert.throws(() => signProposal(swapped as Proposal, owner!, NOW), /the file was altered/);
  // With the digest recomputed too, the file is consistent, but the signer's own compiled contracts give it away.
  const forged = newProposal({ network: p.network, contract: p.contract, address: p.address, authority: p.authority, steps: swapped.steps as Step[], reason: p.reason }, NOW);
  assert.equal(insertsOnlyCompiled(forged, compiledKeys()), false);
  assert.ok(describeProposal(forged, compiledKeys()).some((line) => /issueBono: sha256 [0-9a-f]{64} \(NOT the key compiled on this machine\)/.test(line)));
  const lines = describeProposal(p, compiledKeys());
  assert.ok(lines.includes(`- insert a verifier key for advancePeriod: sha256 ${keyHash(Buffer.from(compiledKeys().get('advancePeriod')!).toString('hex'))} (the key compiled on this machine)`));
  assert.ok(lines.includes('- remove the verifier key of buyBono'));
  assert.ok(lines.includes('to be signed by 1 of 1 key(s), at counter 0'));
  // Malformed things are refused with a reason, never half used.
  for (const bad of [null, {}, { ...p, format: 'x' }, { ...p, address: 'zz' }, { ...p, steps: [] }, { ...p, reason: '' },
    { ...p, steps: [{ op: 'insert', circuit: 'a b', verifierKey: '00' }] }, { ...p, steps: [{ op: 'insert', circuit: 'x', verifierKey: '00' }] },
    { ...p, authority: { ...p.authority, counter: -1 } }, { ...p, authority: { ...p.authority, committee: [] } }, { ...p, notBefore: 'soon' }]) {
    assert.throws(() => checkProposal(bad), MaintenanceError);
  }
});

test('planning: an unknown deployed circuit is an error unless its removal is asked for; committees are validated', { skip }, async () => {
  const [owner, a] = keys(2);
  const extra = compiledKeys();
  extra.set('rekey', extra.get('setPrice')!);
  const chain = await localRegistry(owner!, extra);
  assert.throws(() => planCircuits(circuitsOf(chain.contract()), compiledKeys()), /circuit\(s\) that are not compiled here: rekey/);
  const steps = planCircuits(circuitsOf(chain.contract()), compiledKeys(), { removeExtra: true });
  assert.deepEqual(steps, [{ op: 'remove', circuit: 'rekey' }]);
  const p = chain.propose(steps);
  assert.equal(await chain.submit(p, [signProposal(p, owner!, NOW)]), '');
  assert.deepEqual(hashes(circuitsOf(chain.contract())), hashes(compiledKeys()));
  // A stale proposal is told apart before anything is sent.
  assert.throws(() => checkAgainstChain(chain.propose([{ op: 'remove', circuit: 'rekey' }]), chain.contract()), /no circuit rekey to remove/);
  const again = chain.propose([{ op: 'insert', circuit: 'setPrice', verifierKey: Buffer.from(compiledKeys().get('setPrice')!).toString('hex') }]);
  assert.throws(() => checkAgainstChain(again, chain.contract()), /already has a circuit setPrice/);

  const vk = verifyingKeyOf(a!);
  assert.throws(() => checkCommittee([vk, vk], 1), /repeats a key/);
  assert.throws(() => checkCommittee([vk], 2), /can never be met/);
  assert.throws(() => checkCommittee([vk], 0), /at least 1/);
  assert.throws(() => checkCommittee(['zz'], 1), /verifying key/);
  assert.throws(() => signingKeyOf('not a key'), /64 hex characters/);
  assert.equal(verifyingKeyOf(signingKeyOf(`${a!.value}\n`)), vk);
});

test('the authority can be given up for good: afterwards nobody can change the contract', { skip }, async () => {
  const [owner] = keys(1);
  const chain = await localRegistry(owner!);
  const p = chain.propose([{ op: 'replace-authority', committee: [], threshold: 1 }]);
  assert.ok(describeProposal(p).some((line) => line.startsWith('- GIVE UP the maintenance authority for good')));
  assert.equal(await chain.submit(p, [signProposal(p, owner!, NOW)]), '');
  assert.deepEqual(authorityOf(chain.contract()), { committee: [], threshold: 1, counter: 1 });
  assert.throws(() => chain.propose([{ op: 'remove', circuit: 'setPrice' }]), /no maintenance authority/);
});

/** A local indexer that serves that contract state at its latest block, as `fetchCallStates` asks for it. */
async function fakeIndexer(state: () => Uint8Array) {
  const server = createServer((req, res) => {
    let body = '';
    req.on('data', (chunk) => { body += chunk; });
    req.on('end', () => {
      const { variables } = JSON.parse(body);
      const block = variables.offset
        ? { height: 42, hash: '00'.repeat(32), timestamp: Date.now(), ledgerParameters: '00', contractZswapState: '00' }
        : { height: 42 };
      const contract = variables.offset ? { state: Buffer.from(state()).toString('hex') } : undefined;
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ data: { block, contract } }));
    });
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address() as { port: number };
  return { url: `http://127.0.0.1:${port}/api/v4/graphql`, close: () => new Promise((resolve) => server.close(resolve)) };
}

test('the command itself, against an indexer: status tells the old registry apart, propose-upgrade writes the proposal that fixes it', { skip }, async () => {
  const [owner] = keys(1);
  const chain = await localRegistry(owner!, keysBeforePeriods());
  const indexer = await fakeIndexer(() => chain.contract().serialize());
  const dir = mkdtempSync(path.join(tmpdir(), 'nm-maint-'));
  const run = async (...args: string[]) => {
    const env = { PATH: process.env['PATH'], NIGHTMAIL_NETWORK: 'undeployed', NIGHTMAIL_DEVNET_INDEXER_URL: indexer.url };
    try {
      const { stdout } = await promisify(execFile)(process.execPath, [path.join(REPO_ROOT, 'apps/server/src/bin/maintenance.ts'), ...args], { env });
      return { code: 0, out: stdout };
    } catch (e) {
      const failed = e as { code: number; stdout: string; stderr: string };
      return { code: failed.code, out: failed.stdout + failed.stderr };
    }
  };
  try {
    const before = await run('status', '--address', chain.address);
    assert.equal(before.code, 1, before.out);
    assert.match(before.out, /authority: 1 of 1 key\(s\), maintenance counter 0/);
    assert.match(before.out, /advancePeriod +MISSING on chain/);
    assert.match(before.out, /issueBono +ANOTHER KEY on chain  sha256 9d58f3027684bfe9a5c736d49f7a22b665b93ba9ba929f578861adb661d696ab/);
    assert.match(before.out, /createAlias +as compiled/);
    assert.match(before.out, /apps accept this contract/, 'the earlier keys are known ones: an older contract, not a stranger');

    const file = path.join(dir, 'upgrade.json');
    const proposed = await run('propose-upgrade', '--address', chain.address, '--out', file, '--reason', 'bonos that expire');
    assert.equal(proposed.code, 0, proposed.out);
    const p = checkProposal(JSON.parse(readFileSync(file, 'utf8')));
    assert.deepEqual(p.steps.map((s) => `${s.op} ${(s as { circuit: string }).circuit}`),
      ['insert advancePeriod', 'remove buyBono', 'insert buyBono', 'remove issueBono', 'insert issueBono']);
    assert.deepEqual(p.authority, authorityOf(chain.contract()));
    assert.equal((await run('propose-upgrade', '--address', chain.address, '--out', file, '--reason', 'again')).code, 1, 'a proposal file is never replaced');

    // The command announced it now, with no notice on this network. It is signed and applied at that announced time,
    // not at a second reading of the wall clock: that one, in another process, can read earlier when the system
    // clock is stepped back (a VM resyncing its time), and the proposal would rightly be "too early".
    const announced = Date.parse(p.announcedAt);
    assert.ok(Math.abs(Date.now() - announced) < 10 * 60_000, `announced now (${p.announcedAt})`);
    assert.equal(p.notBefore, p.announcedAt, 'no notice on a test network');
    const when = new Date(announced);
    assert.throws(() => signProposal(p, owner!, new Date(announced - 1)), /too early/);
    // Signed and applied (on the local ledger), the same command finds nothing left to do.
    assert.equal(await chain.submit(p, [signProposal(p, owner!, when)], when), '');
    const after = await run('status', '--address', chain.address);
    assert.equal(after.code, 0, after.out);
    assert.match(after.out, /maintenance counter 1/);
    assert.doesNotMatch(after.out, /MISSING|ANOTHER KEY|NOT COMPILED/);
    const nothing = await run('propose-upgrade', '--address', chain.address, '--out', path.join(dir, 'none.json'), '--reason', 'nothing');
    assert.match(nothing.out, /Nothing to propose/);
    assert.equal(existsSync(path.join(dir, 'none.json')), false);
  } finally {
    await indexer.close();
  }
});
