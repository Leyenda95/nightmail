// The signer's side of `maintenance` (bin/maintenance.ts), run as the command a committee member runs on a machine
// with no network: keygen, pubkey, show and sign, with real files. (status, propose-* and submit need a chain: their
// logic is chain/maintenance.ts, tested against the real ledger in maintenance.test.ts.)
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { REPO_ROOT } from '../src/config.ts';
import { type Authority, newProposal, type Proposal, signedUpdate, type Step } from '../src/chain/maintenance.ts';

const KEYS = path.join(REPO_ROOT, 'contracts', 'managed', 'registry', 'keys');
const skip = existsSync(KEYS) ? false : 'the registry is not compiled with keys (npm run compile -w contracts)';
const BIN = path.join(REPO_ROOT, 'apps', 'server', 'src', 'bin', 'maintenance.ts');
const ADDRESS = 'c7'.repeat(32);

function run(...args: string[]) {
  // No network settings at all: these commands must not need any.
  const r = spawnSync(process.execPath, [BIN, ...args], { encoding: 'utf8', env: { PATH: process.env['PATH'] } });
  return { code: r.status, out: r.stdout, err: r.stderr };
}

const compiledKey = (circuit: string) => readFileSync(path.join(KEYS, `${circuit}.verifier`)).toString('hex');
const write = (file: string, value: unknown) => writeFileSync(file, JSON.stringify(value));

/**
 * Announced an hour ago by default: the command signs it in another process, reading the wall clock again, and a step
 * back of the system clock (a VM resyncing its time) must not make it "too early" there.
 */
function proposalFor(authority: Authority, steps: Step[], network = 'preprod', at = new Date(Date.now() - 3_600_000)): Proposal {
  return newProposal({ network, contract: 'registry', address: ADDRESS, authority, steps, reason: 'bonos that expire' }, at);
}

test('keygen writes a private key file once, and pubkey gives its verifying key', { skip }, () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'nm-maint-'));
  const file = path.join(dir, 'signer-a');
  const made = run('keygen', file);
  assert.equal(made.code, 0, made.err);
  const vk = /committee: ([0-9a-f]{64})/.exec(made.out)?.[1];
  assert.ok(vk);
  assert.match(readFileSync(file, 'utf8'), /^[0-9a-f]{64}\n$/);
  if (process.platform !== 'win32') assert.equal(statSync(file).mode & 0o777, 0o600);
  assert.ok(!made.out.includes(readFileSync(file, 'utf8').trim()), 'the key itself is never printed');
  assert.equal(run('pubkey', file).out.trim(), vk);
  const again = run('keygen', file);
  assert.equal(again.code, 1);
  assert.match(again.err, /already exists/);
  assert.equal(run('pubkey', file).out.trim(), vk, 'the first key is still there');
});

test('show and sign: two committee members sign a proposal on their own, and the signatures meet the threshold', { skip }, () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'nm-maint-'));
  const file = (name: string) => path.join(dir, name);
  const committee = ['a', 'b', 'c'].map((name) => {
    run('keygen', file(name));
    return run('pubkey', file(name)).out.trim();
  });
  const p = proposalFor({ committee, threshold: 2, counter: 3 }, [{ op: 'insert', circuit: 'advancePeriod', verifierKey: compiledKey('advancePeriod') }]);
  write(file('proposal.json'), p);

  const shown = run('show', file('proposal.json'), '--key', file('a'));
  assert.equal(shown.code, 0, shown.err);
  assert.match(shown.out, /to be signed by 2 of 3 key\(s\), at counter 3/);
  assert.match(shown.out, /insert a verifier key for advancePeriod: sha256 [0-9a-f]{64} \(the key compiled on this machine\)/);
  assert.match(shown.out, /This key is in the committee\. First seen here/);
  assert.deepEqual(Object.keys(JSON.parse(readFileSync(`${file('a')}.seen.json`, 'utf8'))), [p.digest]);

  for (const name of ['a', 'c']) {
    const signed = run('sign', file('proposal.json'), '--key', file(name), '--out', file(`${name}.sig.json`));
    assert.equal(signed.code, 0, signed.err);
  }
  const signatures = ['a', 'c'].map((name) => JSON.parse(readFileSync(file(`${name}.sig.json`), 'utf8')));
  assert.deepEqual(signatures.map((s) => s.signer), [committee[0], committee[2]]);
  assert.equal(signedUpdate(p, signatures, new Date()).signatures.length, 2);
  // A signature file is never replaced, and an outsider's key signs nothing.
  assert.match(run('sign', file('proposal.json'), '--key', file('a'), '--out', file('a.sig.json')).err, /already exists/);
  run('keygen', file('outsider'));
  const refused = run('sign', file('proposal.json'), '--key', file('outsider'), '--out', file('x.sig.json'));
  assert.equal(refused.code, 1);
  assert.match(refused.err, /not in the committee/);
  assert.match(run('show', file('proposal.json'), '--key', file('outsider')).out, /NOT in the committee/);
  assert.deepEqual(readdirSync(dir).filter((f) => f.endsWith('.sig.json')).sort(), ['a.sig.json', 'c.sig.json']);
});

test('a key that this machine did not compile is not signed, and neither is an altered file', { skip }, () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'nm-maint-'));
  const file = (name: string) => path.join(dir, name);
  run('keygen', file('a'));
  const authority = { committee: [run('pubkey', file('a')).out.trim()], threshold: 1, counter: 0 };
  // A "rekey" circuit with some valid key: what an intruder would ask the committee to sign.
  write(file('rekey.json'), proposalFor(authority, [{ op: 'insert', circuit: 'rekey', verifierKey: compiledKey('setPrice') }]));
  const shown = run('show', file('rekey.json'));
  assert.equal(shown.code, 1);
  assert.match(shown.out, /NOT the key compiled on this machine/);
  const refused = run('sign', file('rekey.json'), '--key', file('a'), '--out', file('rekey.sig.json'));
  assert.equal(refused.code, 1);
  assert.match(refused.err, /not compiled on this machine: not signed/);
  assert.ok(!existsSync(file('rekey.sig.json')));

  const good = proposalFor(authority, [{ op: 'remove', circuit: 'setPrice' }]);
  write(file('altered.json'), { ...good, steps: [{ op: 'remove', circuit: 'createAlias' }] });
  const altered = run('sign', file('altered.json'), '--key', file('a'), '--out', file('altered.sig.json'));
  assert.equal(altered.code, 1);
  assert.match(altered.err, /the file was altered/);
});

test('on a network with a notice period the signer waits from the day this machine first saw the proposal', { skip }, () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'nm-maint-'));
  const file = (name: string) => path.join(dir, name);
  run('keygen', file('a'));
  const authority = { committee: [run('pubkey', file('a')).out.trim()], threshold: 1, counter: 0 };
  // Announced "two weeks ago", says the file; this machine has never seen it.
  const p = proposalFor(authority, [{ op: 'remove', circuit: 'setPrice' }], 'mainnet', new Date(Date.now() - 14 * 24 * 3_600_000));
  write(file('p.json'), p);
  const early = run('sign', file('p.json'), '--key', file('a'), '--out', file('p.sig.json'));
  assert.equal(early.code, 1);
  assert.match(early.err, /too early: this proposal may be signed here from/);
  assert.ok(!existsSync(file('p.sig.json')));
  // Once it has known it for the whole period (the note it keeps next to the key), it signs.
  write(`${file('a')}.seen.json`, { [p.digest]: new Date(Date.now() - 8 * 24 * 3_600_000).toISOString() });
  assert.equal(run('sign', file('p.json'), '--key', file('a'), '--out', file('p.sig.json')).code, 0);
});

test('bad arguments end with code 2 and say what was expected', { skip }, () => {
  assert.equal(run().code, 2);
  assert.match(run('nonsense').err, /commands: status, propose-upgrade, propose-authority, submit, keygen, pubkey, show, sign/);
  assert.equal(run('sign').code, 2);
  assert.equal(run('show', '--bogus').code, 2);
});
