// Maintenance of a deployed contract (chain/maintenance.ts): changing its circuits or its
// maintenance authority with signatures made away from the server, after announcing the change.
//
//   npm run maintenance -w apps/server -- <command>
//
// On the operator's machine (reads the chain through the indexer; nothing here needs a maintenance key):
//   status [--contract registry|token] [--address <hex>]    circuits and authority on chain, next to the compiled ones
//   propose-upgrade --out <file> --reason <text>            a proposal that makes the deployed circuits the compiled
//       [--contract ..] [--address ..] [--notice-hours N]       ones (only what differs)
//       [--remove-extra]
//   propose-authority --out <file> --reason <text>          a proposal that hands the authority to a committee
//       --committee <key,key,...> --threshold N | --renounce    (or gives it up for good)
//       [--contract ..] [--notice-hours N]
//   submit <proposal> <signature>... [--apply]              checks everything; with --apply, sends it (the operator
//                                                           wallet pays the fee: stop the payer first)
// On each signer's machine (no network needed; needs this repository with the contracts compiled):
//   keygen <key file>                                       a new signing key (0600); prints its verifying key
//   pubkey <key file>                                       the verifying key of a key file
//   show <proposal> [--key <key file>]                      what a proposal does, checked against the compiled
//                                                           contracts; with --key, notes that this machine has seen it
//   sign <proposal> --key <key file> --out <file>           signs it, once its time has come
//
// Exit codes: 0 done (status: the chain is as compiled), 1 not done or not as compiled, 2 bad arguments.
// The whole procedure, with the announcement, is in contracts/README.md ("Maintenance").
import { chmodSync, existsSync, openSync, closeSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { parseArgs } from 'node:util';
import { sampleSigningKey } from '@midnightntwrk/ledger-v9';
import { circuitsProblem, circuitsTrusted, fetchCallStates, inspectCircuits, REGISTRY_CIRCUITS } from '@nightmail/midnight';
import { loadConfig, readRegistryAddress, readTokenContract, REPO_ROOT, type ServerConfig } from '../config.ts';
import {
  authorityOf, checkAgainstChain, checkCommittee, checkProposal, circuitsOf, type DeployedState, describeProposal, differenceFrom,
  expectedAfter, insertsOnlyCompiled, keyHash, MaintenanceError, maintenanceTx, newProposal, noticeHours, planCircuits, type Proposal,
  signedUpdate, signingKeyOf, signProposal, type Step, verifyingKeyOf,
} from '../chain/maintenance.ts';

const CONTRACTS = ['registry', 'token'] as const;
type Name = (typeof CONTRACTS)[number];
const TX_TTL_MS = 30 * 60_000;

class Usage extends Error {}
const usage = (message: string): never => { throw new Usage(message); };
const say = (line = '') => console.log(line);

/** Circuit → verifier key of the contract compiled on this machine. */
function compiledKeys(name: string): Map<string, Uint8Array> {
  const dir = path.join(REPO_ROOT, 'contracts', 'managed', name, 'keys');
  if (!CONTRACTS.includes(name as Name) || !existsSync(dir)) {
    throw new MaintenanceError(`contract ${name} is not compiled with keys here: run \`npm run compile -w contracts\``);
  }
  return new Map(readdirSync(dir).filter((f) => f.endsWith('.verifier')).sort()
    .map((f) => [f.slice(0, -'.verifier'.length), new Uint8Array(readFileSync(path.join(dir, f)))] as const));
}

const readJson = (file: string): unknown => {
  try {
    return JSON.parse(readFileSync(file, 'utf8'));
  } catch {
    throw new MaintenanceError(`${file} cannot be read as JSON`);
  }
};
const readProposal = (file: string): Proposal => checkProposal(readJson(file));

/** Writes a new file and never replaces one: a proposal or a signature that exists is somebody's record. */
function writeNew(file: string, content: string, mode = 0o644): void {
  let fd: number;
  try {
    fd = openSync(file, 'wx', mode);
  } catch {
    throw new MaintenanceError(`${file} already exists (or cannot be created): nothing was written`);
  }
  try {
    writeFileSync(fd, content);
  } finally {
    closeSync(fd);
  }
}

function contractName(value: string | undefined): Name {
  if (value === undefined) return 'registry';
  return CONTRACTS.includes(value as Name) ? (value as Name) : usage('--contract is registry or token');
}

/** The address given with --address (to look from a machine without the operator's records), or the recorded one. */
function addressFrom(value: string | undefined, config: ServerConfig, name: Name): string {
  if (value === undefined) return addressOf(config, name);
  return /^[0-9a-f]{64}$/.test(value) ? value : usage('--address is a contract address (64 hex characters)');
}

function addressOf(config: ServerConfig, name: Name): string {
  if (name === 'registry') return readRegistryAddress(config);
  const token = readTokenContract(config);
  if (!token) throw new MaintenanceError(`no token contract recorded for ${config.network}`);
  return token.address;
}

/** The contract's state at the indexer's latest block. No secret in what is printed: the indexer URL never is. */
async function deployedState(config: ServerConfig, address: string): Promise<DeployedState> {
  const { httpGraphQL } = await import('../registry/indexer.ts');
  const states = await fetchCallStates(httpGraphQL(config.indexer), address);
  if (!states) throw new MaintenanceError(`there is no contract at ${address} on ${config.network}`);
  return states.state as unknown as DeployedState;
}

/** The verifying key of the maintenance key that `deploy-contracts` left in the operator's folder, if it is there. */
function hotKey(config: ServerConfig, name: Name): string | null {
  const file = path.join(config.dataDir, `maintenance-key-${name}`);
  return existsSync(file) ? verifyingKeyOf(signingKeyOf(readFileSync(file, 'utf8'))) : null;
}

async function status(args: string[]): Promise<number> {
  const { values } = parseArgs({ args, options: { contract: { type: 'string' }, address: { type: 'string' } } });
  const name = contractName(values.contract);
  const config = loadConfig();
  const address = addressFrom(values.address, config, name);
  const state = await deployedState(config, address);
  const compiled = compiledKeys(name);
  const deployed = circuitsOf(state);
  const authority = authorityOf(state);
  say(`${name} ${address} on ${config.network}`);
  say(`authority: ${authority.threshold} of ${authority.committee.length} key(s), maintenance counter ${authority.counter}`);
  for (const key of authority.committee) say(`  ${key}`);
  const hot = hotKey(config, name);
  if (hot && authority.committee.includes(hot)) {
    say(`WARNING: the key in ${config.dataDir}/maintenance-key-${name} is in the committee. On a public network the`);
    say('maintenance keys do not live on the server: hand the authority over (propose-authority) and delete that file.');
  }
  let same = true;
  for (const circuit of [...new Set([...compiled.keys(), ...deployed.keys()])].sort()) {
    const [mine, theirs] = [compiled.get(circuit), deployed.get(circuit)];
    const verdict = !theirs ? 'MISSING on chain' : !mine ? 'NOT COMPILED HERE' : Buffer.from(mine).equals(theirs) ? 'as compiled' : 'ANOTHER KEY on chain';
    same &&= verdict === 'as compiled';
    say(`  ${circuit.padEnd(18)} ${verdict}${theirs ? `  sha256 ${keyHash(Buffer.from(theirs).toString('hex'))}` : ''}`);
  }
  if (name === 'registry') {
    // What every app decides from the same state (@nightmail/midnight circuits.ts).
    const verdict = inspectCircuits(state as never, address);
    say(circuitsTrusted(verdict)
      ? 'apps accept this contract (registry-circuits.json knows its circuits and its counter)'
      : `APPS REFUSE THIS CONTRACT: ${circuitsProblem(verdict)}`);
    if (!Object.hasOwn(REGISTRY_CIRCUITS.deployments, address)) say('(its maintenance counter is not pinned in registry-circuits.json)');
    same &&= circuitsTrusted(verdict);
  }
  return same ? 0 : 1;
}

function noticeFrom(value: string | undefined, network: string): number {
  if (value === undefined) return noticeHours(network);
  if (!/^[0-9]{1,5}$/.test(value)) usage('--notice-hours is a whole number of hours');
  return Number(value);
}

/** Writes the proposal and says what to do with it. */
function announce(p: Proposal, out: string, name: Name): void {
  writeNew(out, `${JSON.stringify(p, null, 2)}\n`);
  for (const line of describeProposal(p, compiledKeys(name))) say(line);
  say();
  say(`Written to ${out}. Publish that file where users can see it (the announcement), then have`);
  say(`${p.authority.threshold} of the committee run \`maintenance show\` and \`maintenance sign\` on their own machines.`);
  if (Object.hasOwn(REGISTRY_CIRCUITS.deployments, p.address)) {
    say(`Before it is applied, release an app whose packages/midnight/src/registry-circuits.json lists counter ${p.authority.counter + 1}`);
    say('for this deployment (and the new verifier keys): apps that do not know the change refuse the contract.');
  }
}

async function propose(args: string[], build: (state: DeployedState, name: Name, values: Record<string, string | boolean | undefined>) => Step[]): Promise<number> {
  const { values } = parseArgs({
    args,
    options: {
      contract: { type: 'string' }, address: { type: 'string' }, out: { type: 'string' }, reason: { type: 'string' }, 'notice-hours': { type: 'string' },
      'remove-extra': { type: 'boolean' }, committee: { type: 'string' }, threshold: { type: 'string' }, renounce: { type: 'boolean' },
    },
  });
  const name = contractName(values.contract);
  if (!values.out || !values.reason) usage('--out <file> and --reason <text> are required');
  const config = loadConfig();
  const address = addressFrom(values.address, config, name);
  const state = await deployedState(config, address);
  const steps = build(state, name, values);
  if (steps.length === 0) {
    say(`Nothing to propose: ${name} ${address} already runs the compiled circuits.`);
    return 0;
  }
  const p = newProposal(
    { network: config.network, contract: name, address, authority: authorityOf(state), steps, reason: values.reason! },
    new Date(), noticeFrom(values['notice-hours'], config.network),
  );
  announce(p, values.out!, name);
  return 0;
}

const proposeUpgrade = (args: string[]) => propose(args, (state, name, values) =>
  planCircuits(circuitsOf(state), compiledKeys(name), { removeExtra: values['remove-extra'] === true }));

const proposeAuthority = (args: string[]) => propose(args, (_state, _name, values) => {
  if (values['renounce'] === true) {
    if (values['committee'] !== undefined || values['threshold'] !== undefined) usage('--renounce goes without --committee and --threshold');
    return [{ op: 'replace-authority', committee: [], threshold: 1 }];
  }
  const committee = typeof values['committee'] === 'string' ? values['committee'].split(',').map((key) => key.trim()) : usage('--committee <key,key,...> is required');
  const threshold = typeof values['threshold'] === 'string' && /^[0-9]{1,2}$/.test(values['threshold']) ? Number(values['threshold']) : usage('--threshold N is required');
  if (committee.length === 0) usage('--committee names no key (to give the authority up, use --renounce)');
  checkCommittee(committee, threshold);
  return [{ op: 'replace-authority', committee, threshold }];
});

function keygen(args: string[]): number {
  const file = args[0] ?? usage('keygen <key file>');
  const key = sampleSigningKey() as { tag: 'schnorr'; value: string };
  writeNew(file, `${key.value}\n`, 0o600);
  chmodSync(file, 0o600);
  say(`New maintenance key written to ${file} (keep it off any server, and keep a copy: it cannot be recovered).`);
  say(`Its verifying key, to put in the committee: ${verifyingKeyOf(key)}`);
  return 0;
}

const readKey = (file: string | undefined) => signingKeyOf(readFileSync(file ?? usage('--key <key file> is required'), 'utf8'));

/**
 * When this machine first saw each proposal (digest → ISO time), in a file next to the key. The notice period of a
 * network counts from here for this signer, whatever dates the proposal claims (chain/maintenance.ts).
 */
function firstSeen(keyFile: string, digest: string, now: Date): number {
  const file = `${keyFile}.seen.json`;
  const seen = existsSync(file) ? (readJson(file) as Record<string, string>) : {};
  const known = Date.parse(seen[digest] ?? '');
  if (Number.isFinite(known)) return Math.min(known, now.getTime());
  writeFileSync(file, `${JSON.stringify({ ...seen, [digest]: now.toISOString() }, null, 2)}\n`, { mode: 0o600 });
  return now.getTime();
}

function show(args: string[]): number {
  const { values, positionals } = parseArgs({ args, options: { key: { type: 'string' } }, allowPositionals: true });
  const p = readProposal(positionals[0] ?? usage('show <proposal> [--key <key file>]'));
  const compiled = compiledKeys(p.contract);
  for (const line of describeProposal(p, compiled)) say(line);
  say();
  const mine = insertsOnlyCompiled(p, compiled);
  say(mine ? 'Every key it inserts is one compiled on this machine.'
    : 'IT INSERTS A KEY THAT WAS NOT COMPILED ON THIS MACHINE: do not sign unless you know where that circuit comes from.');
  if (values.key !== undefined) {
    const key = readKey(values.key);
    const seen = firstSeen(values.key, p.digest, new Date());
    const from = Math.max(Date.parse(p.notBefore), seen + noticeHours(p.network) * 3_600_000);
    say(p.authority.committee.includes(verifyingKeyOf(key))
      ? `This key is in the committee. First seen here ${new Date(seen).toISOString()}: it can be signed here from ${new Date(from).toISOString()}.`
      : 'This key is NOT in the committee that must sign it.');
  }
  return mine ? 0 : 1;
}

function sign(args: string[]): number {
  const { values, positionals } = parseArgs({ args, options: { key: { type: 'string' }, out: { type: 'string' }, 'any-key': { type: 'boolean' } }, allowPositionals: true });
  const p = readProposal(positionals[0] ?? usage('sign <proposal> --key <key file> --out <file>'));
  if (!values.out) usage('--out <file> is required');
  const key = readKey(values.key);
  const compiled = compiledKeys(p.contract);
  for (const line of describeProposal(p, compiled)) say(line);
  say();
  if (!insertsOnlyCompiled(p, compiled) && values['any-key'] !== true) {
    throw new MaintenanceError('it inserts a key that was not compiled on this machine: not signed (--any-key signs it all the same)');
  }
  const now = new Date();
  const signature = signProposal(p, key, now, firstSeen(values.key!, p.digest, now));
  writeNew(values.out!, `${JSON.stringify(signature, null, 2)}\n`);
  say(`Signed. Send ${values.out} to whoever submits the update (it holds no secret).`);
  return 0;
}

function pubkey(args: string[]): number {
  say(verifyingKeyOf(readKey(args[0] ?? usage('pubkey <key file>'))));
  return 0;
}

async function submit(args: string[]): Promise<number> {
  const { values, positionals } = parseArgs({ args, options: { apply: { type: 'boolean' } }, allowPositionals: true });
  const [proposalFile, ...signatureFiles] = positionals;
  if (!proposalFile || signatureFiles.length === 0) usage('submit <proposal> <signature>... [--apply]');
  const p = readProposal(proposalFile!);
  const signatures = signatureFiles.map(readJson);
  const config = loadConfig();
  if (p.network !== config.network) throw new MaintenanceError(`the proposal is for ${p.network}, this machine is set for ${config.network}`);
  const name = contractName(p.contract);
  if (addressOf(config, name) !== p.address) throw new MaintenanceError(`the proposal is not for the ${name} recorded here (contracts.json)`);
  for (const line of describeProposal(p, compiledKeys(name))) say(line);
  say();
  const before = await deployedState(config, p.address);
  checkAgainstChain(p, before);
  const now = new Date();
  signedUpdate(p, signatures, now); // every signature and the threshold, before anything is opened
  const expected = expectedAfter(p, before);
  if (values.apply !== true) {
    say('Everything checks: the signatures, the threshold and the state of the contract. Run again with --apply to send it.');
    return 0;
  }
  const { installOutputRedaction } = await import('../redact.ts');
  installOutputRedaction(config.secrets);
  const { balancesLine, ensureSpendableDust, openOperatorWallet } = await import('../wallet/operatorWallet.ts');
  const { openChain } = await import('../chain/midnight.ts');
  const wallet = await openOperatorWallet(config);
  try {
    say(balancesLine(await ensureSpendableDust(wallet)));
    const chain = await openChain(config, wallet);
    const bytes = await maintenanceTx(p, signatures, now, new Date(Date.now() + TX_TTL_MS));
    const outcome = await chain.send({ bytes, proveMs: 0, kinds: ['dust'] }, (sent) => say(`sending tx ${sent.txHash} (can be included until ${sent.validUntil.toISOString()})`));
    if (!outcome.ok) {
      say(`NOT APPLIED: ${outcome.status}${outcome.error ? ` (${outcome.error.slice(0, 600)})` : ''}`);
      if (outcome.status === 'unknown') say('It was sent and its outcome is unknown: wait half an hour and look with `maintenance status`. Do not send it again before.');
      return 1;
    }
    const difference = differenceFrom(expected, await deployedState(config, p.address));
    if (difference) {
      say(`The transaction was included but the contract is not as proposed yet: ${difference}. Look again with \`maintenance status\`.`);
      return 1;
    }
    say(`Applied. ${name} ${p.address} is now at maintenance counter ${expected.authority.counter}.`);
    return 0;
  } finally {
    await Promise.race([wallet.close(), new Promise((resolve) => setTimeout(resolve, 10_000))]);
  }
}

const COMMANDS: Record<string, (args: string[]) => number | Promise<number>> = {
  status, 'propose-upgrade': proposeUpgrade, 'propose-authority': proposeAuthority, submit, keygen, pubkey, show, sign,
};

const [command, ...rest] = process.argv.slice(2);
let code = 2;
try {
  const run = command !== undefined && Object.hasOwn(COMMANDS, command) ? COMMANDS[command]! : usage(`commands: ${Object.keys(COMMANDS).join(', ')}`);
  code = await run(rest);
} catch (e) {
  if (e instanceof Usage || (e instanceof TypeError && 'code' in e && String(e.code).startsWith('ERR_PARSE_ARGS'))) {
    console.error(`maintenance: ${e.message}`);
    code = 2;
  } else {
    const { WalletInUseError } = await import('../wallet/storage.ts');
    if (e instanceof WalletInUseError) console.error('maintenance: the operator wallet is in use: stop the payer first, and start it again afterwards');
    else console.error(`maintenance: ${e instanceof MaintenanceError ? e.message : `failed: ${e instanceof Error ? e.message.slice(0, 600) : 'error'}`}`);
    code = 1;
  }
}
process.exit(code);
