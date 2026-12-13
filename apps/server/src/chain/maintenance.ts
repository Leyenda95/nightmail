// Maintenance updates of a deployed contract, signed away from the machine that serves.
//
// A Midnight contract carries a maintenance authority: a committee of signature keys and a threshold. A maintenance
// update signed by `threshold` of them can insert or remove the verifier key of any circuit (that is: add, replace or
// disable a circuit) and replace the authority itself. Whoever can do that can do anything to the contract's state, so
// for mainnet the authority is a committee (2 of 3) whose keys never touch the server, and every change is announced
// before it is applied.
//
// What the ledger enforces (checked against the real ledger in test/maintenance.test.ts): the signatures and the
// threshold; the authority's counter, which every update must name and which grows by one with each (no replay, and a
// trace of every update, see @nightmail/midnight circuits.ts); that a verifier key is removed before another is
// inserted for the same circuit. What it does NOT enforce is any delay: an update with enough signatures applies at
// once. The notice period is therefore kept by the signers, each on their own machine: `signProposal` refuses to
// sign before the proposal's `notBefore`, and before this machine has known the proposal for the network's notice
// period (`firstSeen`, kept next to the key). One compromised machine, the server included, cannot skip the wait.
//
// The flow (bin/maintenance.ts): the proposal is a JSON file anyone can read and recompute; each signer checks it
// against their own compiled contracts and writes a signature file; whoever holds `threshold` of them builds the
// transaction, and the operator wallet only pays its fee. A signature covers the update alone (contract address,
// steps and counter), not the transaction around it, so it does not expire while signatures are collected.
import { createHash } from 'node:crypto';
import {
  ContractMaintenanceAuthority, ContractOperationVersion, ContractOperationVersionedVerifierKey, CostModel, Intent, MaintenanceUpdate,
  ReplaceAuthority, signatureVerifyingKey, signData, type SingleUpdate, Transaction, VerifierKeyInsert, VerifierKeyRemove, verifySignature,
} from '@midnightntwrk/ledger-v9';

export const PROPOSAL_FORMAT = 'nightmail-maintenance-proposal/1';
export const SIGNATURE_FORMAT = 'nightmail-maintenance-signature/1';

/** The version of the proof system the compiled verifier keys belong to (Compact 0.36, ledger 9). */
const KEY_VERSION = 'v4';

/**
 * Hours a proposal must have been public before a signer signs it, per network. Test networks have none (preprod
 * holds test data and its authority is one key); any network not listed here gets DEFAULT_NOTICE_HOURS.
 */
export const NOTICE_HOURS: Readonly<Record<string, number>> = { undeployed: 0, preprod: 0 };
export const DEFAULT_NOTICE_HOURS = 7 * 24;
export const noticeHours = (network: string): number => (Object.hasOwn(NOTICE_HOURS, network) ? NOTICE_HOURS[network]! : DEFAULT_NOTICE_HOURS);

/** A maintenance proposal or signature that must not be used; the message says why. */
export class MaintenanceError extends Error {}

export type SigningKey = { tag: 'schnorr'; value: string };

/** One instruction of an update, in the order they are applied. Keys and verifier keys in hex. */
export type Step =
  | { op: 'remove'; circuit: string }
  | { op: 'insert'; circuit: string; verifierKey: string }
  | { op: 'replace-authority'; committee: string[]; threshold: number };

/** A contract's maintenance authority as read from the chain. */
export type Authority = { committee: string[]; threshold: number; counter: number };

export type Proposal = {
  format: typeof PROPOSAL_FORMAT;
  network: string;
  /** Which compiled contract it is (`registry`, `token`) and where it is deployed. */
  contract: string;
  address: string;
  /** The authority that must sign, and its counter: the update is only valid while the contract is at it. */
  authority: Authority;
  steps: Step[];
  /** Why, in a sentence, for those who sign and those who read the announcement. */
  reason: string;
  /** When it was written and the earliest moment it may be signed (ISO 8601). */
  announcedAt: string;
  notBefore: string;
  /** SHA-256 of the bytes the committee signs. Recomputed by everyone who reads the file, never trusted. */
  digest: string;
};

export type SignatureFile = {
  format: typeof SIGNATURE_FORMAT;
  digest: string;
  /** Verifying key of the signer (one of the committee). */
  signer: string;
  signature: string;
};

const HEX32 = /^[0-9a-f]{64}$/;
const HEX = /^(?:[0-9a-f]{2})+$/;
const CIRCUIT = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;
const MAX_COMMITTEE = 16;

const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');
const bytes = (hex: string) => new Uint8Array(Buffer.from(hex, 'hex'));
const fail = (message: string): never => { throw new MaintenanceError(message); };
const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);

/** Hash of a verifier key, as `registry-circuits.json` and `sha256sum keys/*.verifier` give it. */
export const keyHash = (verifierKeyHex: string) => sha256(bytes(verifierKeyHex));

/** The verifying key (hex) of a signing key. */
export const verifyingKeyOf = (key: SigningKey): string => signatureVerifyingKey(key).value;

/** A signing key from the text of its file (64 hex characters, as wallet/storage.ts writes secrets). */
export function signingKeyOf(text: string): SigningKey {
  const value = text.trim();
  if (!HEX32.test(value)) fail('the key file does not hold a signing key (64 hex characters)');
  return { tag: 'schnorr', value };
}

/** Validates a committee and threshold someone asked for. An authority nobody can meet is only built on purpose. */
export function checkCommittee(committee: readonly string[], threshold: number): void {
  if (committee.length > MAX_COMMITTEE) fail(`a committee has at most ${MAX_COMMITTEE} keys`);
  if (!committee.every((key) => HEX32.test(key))) fail('every committee key is a verifying key (64 hex characters)');
  if (new Set(committee).size !== committee.length) fail('the committee repeats a key');
  if (!Number.isSafeInteger(threshold) || threshold < 1) fail('the threshold is at least 1');
  if (committee.length > 0 && threshold > committee.length) fail(`a threshold of ${threshold} can never be met by ${committee.length} key(s)`);
}

/**
 * The steps that make the deployed circuits those of `compiled` (circuit → verifier key): a missing circuit is
 * inserted, one with another key is removed and inserted, one with the same key is left alone. A deployed circuit
 * that is not compiled is only removed with `removeExtra`; otherwise it is an error (it should not be there, and
 * whoever runs this must decide knowingly).
 */
export function planCircuits(
  deployed: ReadonlyMap<string, Uint8Array>, compiled: ReadonlyMap<string, Uint8Array>, { removeExtra = false } = {},
): Step[] {
  const steps: Step[] = [];
  const extra = [...deployed.keys()].filter((circuit) => !compiled.has(circuit)).sort();
  if (extra.length && !removeExtra) fail(`the contract has circuit(s) that are not compiled here: ${extra.join(', ')} (--remove-extra removes them)`);
  for (const circuit of extra) steps.push({ op: 'remove', circuit });
  for (const circuit of [...compiled.keys()].sort()) {
    const now = deployed.get(circuit);
    const wanted = Buffer.from(compiled.get(circuit)!);
    if (now && wanted.equals(now)) continue;
    if (now) steps.push({ op: 'remove', circuit });
    steps.push({ op: 'insert', circuit, verifierKey: wanted.toString('hex') });
  }
  return steps;
}

function singleUpdate(step: Step, counter: number): SingleUpdate {
  switch (step.op) {
    case 'remove': return new VerifierKeyRemove(step.circuit, new ContractOperationVersion(KEY_VERSION));
    case 'insert': return new VerifierKeyInsert(step.circuit, new ContractOperationVersionedVerifierKey(KEY_VERSION, bytes(step.verifierKey)));
    // The new authority starts at the counter the contract will be at once this update is applied.
    case 'replace-authority':
      return new ReplaceAuthority(new ContractMaintenanceAuthority(
        step.committee.map((value) => ({ tag: 'schnorr' as const, value })), step.threshold, BigInt(counter + 1),
      ));
  }
}

type Unsigned = Pick<Proposal, 'address' | 'authority' | 'steps'>;

/** The ledger's update for those steps, unsigned. MaintenanceError if a verifier key is not one. */
function updateOf(p: Unsigned): MaintenanceUpdate {
  try {
    return new MaintenanceUpdate(p.address, p.steps.map((step) => singleUpdate(step, p.authority.counter)), BigInt(p.authority.counter));
  } catch (e) {
    return fail(`the update cannot be built: ${e instanceof Error ? e.message : 'error'}`);
  }
}

/** SHA-256 of the bytes the committee signs for those steps. */
export const digestOf = (p: Unsigned): string => sha256(updateOf(p).dataToSign);

function checkStep(step: unknown): Step {
  if (!isObject(step)) return fail('a step is malformed');
  if (step['op'] === 'replace-authority') {
    const { committee, threshold } = step;
    if (!Array.isArray(committee) || typeof threshold !== 'number') return fail('a replace-authority step is malformed');
    checkCommittee(committee as string[], threshold);
    return { op: 'replace-authority', committee: [...(committee as string[])], threshold };
  }
  const circuit = step['circuit'];
  if (typeof circuit !== 'string' || !CIRCUIT.test(circuit)) return fail('a step names no valid circuit');
  if (step['op'] === 'remove') return { op: 'remove', circuit };
  const verifierKey = step['verifierKey'];
  if (step['op'] !== 'insert' || typeof verifierKey !== 'string' || !HEX.test(verifierKey)) return fail('a step is malformed');
  return { op: 'insert', circuit, verifierKey };
}

function checkAuthority(value: unknown): Authority {
  if (!isObject(value) || !Array.isArray(value['committee'])) return fail('the proposal names no authority');
  const committee = value['committee'] as string[];
  const { threshold, counter } = value;
  if (typeof threshold !== 'number' || typeof counter !== 'number') return fail('the proposal names no authority');
  if (committee.length === 0) fail('the contract has no maintenance authority: nothing can be signed for it');
  checkCommittee(committee, threshold);
  if (!Number.isSafeInteger(counter) || counter < 0 || counter >= 2 ** 32 - 1) fail('the counter is not valid');
  return { committee: [...committee], threshold, counter };
}

const instant = (value: unknown, what: string): number => {
  const at = typeof value === 'string' ? Date.parse(value) : NaN;
  return Number.isFinite(at) ? at : fail(`${what} is not a date`);
};

/**
 * A proposal for those steps, announced now. `notice` (hours) cannot be shorter than the network's; the earliest
 * signing time is written in the proposal so that everyone who reads the announcement knows it.
 */
export function newProposal(
  input: { network: string; contract: string; address: string; authority: Authority; steps: Step[]; reason: string },
  now: Date, notice: number = noticeHours(input.network),
): Proposal {
  if (!Number.isFinite(notice) || notice < noticeHours(input.network)) {
    fail(`changes on ${input.network} are announced at least ${noticeHours(input.network)} h before they are signed`);
  }
  const draft = {
    format: PROPOSAL_FORMAT, ...input, announcedAt: now.toISOString(), notBefore: new Date(now.getTime() + notice * 3_600_000).toISOString(),
  };
  return checkProposal({ ...draft, digest: digestOf(draft) });
}

/** Validates a proposal read from anywhere and recomputes its digest. Returns a clean copy. */
export function checkProposal(value: unknown): Proposal {
  if (!isObject(value) || value['format'] !== PROPOSAL_FORMAT) return fail(`not a maintenance proposal (${PROPOSAL_FORMAT})`);
  const { network, contract, address, reason, digest } = value;
  if (typeof network !== 'string' || !/^[a-z0-9-]{1,32}$/.test(network)) return fail('the proposal names no network');
  if (typeof contract !== 'string' || !/^[a-z]{1,32}$/.test(contract)) return fail('the proposal names no contract');
  if (typeof address !== 'string' || !HEX32.test(address)) return fail('the proposal names no contract address');
  if (typeof reason !== 'string' || reason.trim() === '' || reason.length > 500) return fail('the proposal gives no reason (at most 500 characters)');
  const authority = checkAuthority(value['authority']);
  if (!Array.isArray(value['steps']) || value['steps'].length === 0 || value['steps'].length > 64) return fail('the proposal has no steps');
  const steps = value['steps'].map(checkStep);
  if (steps.filter((s) => s.op === 'replace-authority').length > 1) fail('the proposal replaces the authority more than once');
  const announced = instant(value['announcedAt'], 'announcedAt');
  const notBefore = instant(value['notBefore'], 'notBefore');
  if (notBefore - announced < noticeHours(network) * 3_600_000) fail(`the proposal gives less notice than ${network} requires (${noticeHours(network)} h)`);
  const p: Proposal = {
    format: PROPOSAL_FORMAT, network, contract, address, authority, steps, reason,
    announcedAt: new Date(announced).toISOString(), notBefore: new Date(notBefore).toISOString(), digest: digestOf({ address, authority, steps }),
  };
  if (digest !== p.digest) fail('the digest written in the proposal is not that of its steps: the file was altered');
  return p;
}

/**
 * What the proposal does, line by line, for a person to read before signing. `compiled` (circuit → verifier key of
 * the contracts compiled on this machine) tells whether each inserted key is one this machine built itself.
 */
export function describeProposal(p: Proposal, compiled?: ReadonlyMap<string, Uint8Array>): string[] {
  const lines = [
    `${p.contract} ${p.address} on ${p.network}`,
    `reason: ${p.reason}`,
    `announced ${p.announcedAt}, may be signed from ${p.notBefore}`,
    `to be signed by ${p.authority.threshold} of ${p.authority.committee.length} key(s), at counter ${p.authority.counter}`,
    `digest ${p.digest}`,
  ];
  for (const step of p.steps) {
    if (step.op === 'remove') lines.push(`- remove the verifier key of ${step.circuit}`);
    else if (step.op === 'insert') {
      const mine = compiled?.get(step.circuit);
      const judged = !compiled ? '' : mine && Buffer.from(mine).toString('hex') === step.verifierKey
        ? ' (the key compiled on this machine)' : ' (NOT the key compiled on this machine)';
      lines.push(`- insert a verifier key for ${step.circuit}: sha256 ${keyHash(step.verifierKey)}${judged}`);
    } else if (step.committee.length === 0) {
      lines.push('- GIVE UP the maintenance authority for good: nobody will ever be able to change this contract');
    } else {
      lines.push(`- replace the authority: ${step.threshold} of ${step.committee.length} key(s)`, ...step.committee.map((key) => `    ${key}`));
    }
  }
  return lines;
}

/** Whether every inserted key is the one compiled on this machine (see describeProposal). */
export function insertsOnlyCompiled(p: Proposal, compiled: ReadonlyMap<string, Uint8Array>): boolean {
  return p.steps.every((step) => step.op !== 'insert'
    || (compiled.has(step.circuit) && Buffer.from(compiled.get(step.circuit)!).toString('hex') === step.verifierKey));
}

/**
 * Signs the proposal with one committee key. Refuses a key that is not in the committee, a proposal whose time has
 * not come, and one this machine has known (`firstSeen`, ms) for less than the network's notice period: the wait is
 * kept here, by each signer, because the chain does not keep it.
 */
export function signProposal(proposal: Proposal, key: SigningKey, now: Date, firstSeen: number = now.getTime()): SignatureFile {
  const p = checkProposal(proposal);
  const signer = verifyingKeyOf(key);
  if (!p.authority.committee.includes(signer)) fail('this key is not in the committee that must sign the proposal');
  const from = Math.max(Date.parse(p.notBefore), firstSeen + noticeHours(p.network) * 3_600_000);
  if (now.getTime() < from) fail(`too early: this proposal may be signed here from ${new Date(from).toISOString()}`);
  return { format: SIGNATURE_FORMAT, digest: p.digest, signer, signature: signData(key, updateOf(p).dataToSign).value };
}

function checkSignature(value: unknown): SignatureFile {
  if (!isObject(value) || value['format'] !== SIGNATURE_FORMAT) return fail(`not a maintenance signature (${SIGNATURE_FORMAT})`);
  const { digest, signer, signature } = value;
  if (typeof digest !== 'string' || typeof signer !== 'string' || !HEX32.test(signer) || typeof signature !== 'string' || !HEX.test(signature)) {
    return fail('a signature file is malformed');
  }
  return { format: SIGNATURE_FORMAT, digest, signer, signature };
}

/**
 * The update with the signatures of the committee: each must be for this proposal, by a committee key and valid;
 * a key counts once; there must be `threshold` of them. Also refused before `notBefore`.
 */
export function signedUpdate(proposal: Proposal, signatures: readonly unknown[], now: Date): MaintenanceUpdate {
  const p = checkProposal(proposal);
  if (now.getTime() < Date.parse(p.notBefore)) fail(`too early: this proposal may be applied from ${p.notBefore}`);
  const unsigned = updateOf(p);
  const data = unsigned.dataToSign;
  const bySigner = new Map<number, string>();
  for (const raw of signatures) {
    const s = checkSignature(raw);
    if (s.digest !== p.digest) fail('a signature is for another proposal');
    const index = p.authority.committee.indexOf(s.signer);
    if (index < 0) fail(`a signature is by a key outside the committee (${s.signer})`);
    let valid = false;
    try {
      valid = verifySignature({ tag: 'schnorr', value: s.signer }, data, { tag: 'schnorr', value: s.signature });
    } catch {
      valid = false;
    }
    if (!valid) fail(`the signature of ${s.signer} is not valid`);
    bySigner.set(index, s.signature);
  }
  if (bySigner.size < p.authority.threshold) fail(`${bySigner.size} valid signature(s), ${p.authority.threshold} needed`);
  // In committee order: the ledger refuses signatures out of order ("not in normal form").
  return [...bySigner].sort(([a], [b]) => a - b)
    .reduce((update, [index, value]) => update.addSignature(BigInt(index), { tag: 'schnorr', value }), unsigned);
}

/** A proving provider for a transaction with nothing to prove: a maintenance update carries signatures, not proofs. */
const NOTHING_TO_PROVE = {
  check: async () => fail('a maintenance update has nothing to check'),
  prove: async () => fail('a maintenance update has nothing to prove'),
  lookupKey: async () => undefined,
};

/**
 * The transaction that carries the signed update, ready for a wallet to pay its fee and submit (`Prepared.bytes` of
 * chain/midnight.ts: proved, not sealed). `ttl` is the deadline of the transaction, not of the signatures.
 */
export async function maintenanceTx(proposal: Proposal, signatures: readonly unknown[], now: Date, ttl: Date): Promise<Uint8Array> {
  const update = signedUpdate(proposal, signatures, now);
  const unproven = Transaction.fromParts(proposal.network, undefined, undefined, Intent.new(ttl).addMaintenanceUpdate(update));
  return (await unproven.prove(NOTHING_TO_PROVE as never, CostModel.initialCostModel())).serialize();
}

/** What is needed of a contract state here (compact-runtime's and the ledger's ContractState both offer it). */
export type DeployedState = {
  operations(): Array<string | Uint8Array>;
  operation(name: string | Uint8Array): { verifierKey: Uint8Array } | undefined;
  maintenanceAuthority: { committee: Array<{ value: string }>; threshold: number; counter: bigint };
};

export const authorityOf = (state: DeployedState): Authority => ({
  committee: state.maintenanceAuthority.committee.map((key) => key.value),
  threshold: state.maintenanceAuthority.threshold,
  counter: Number(state.maintenanceAuthority.counter),
});

/** Circuit → verifier key of a deployed contract. A circuit named with raw bytes is shown as hex. */
export function circuitsOf(state: DeployedState): Map<string, Uint8Array> {
  return new Map(state.operations().map((name) =>
    [typeof name === 'string' ? name : `0x${Buffer.from(name).toString('hex')}`, state.operation(name)?.verifierKey ?? new Uint8Array()] as const));
}

const sameAuthority = (a: Authority, b: Authority) =>
  a.threshold === b.threshold && a.counter === b.counter && a.committee.length === b.committee.length && a.committee.every((key, i) => key === b.committee[i]);

/** The proposal was written for the contract as it is now: same authority, same counter. Otherwise it is stale. */
export function checkAgainstChain(p: Proposal, state: DeployedState): void {
  const now = authorityOf(state);
  if (now.counter !== p.authority.counter) {
    fail(`the contract is at maintenance counter ${now.counter}, the proposal was written for ${p.authority.counter}: it was applied already, or another update got in first`);
  }
  if (!sameAuthority(now, p.authority)) fail('the authority of the contract is not the one the proposal names');
  const deployed = circuitsOf(state);
  for (const step of p.steps) {
    if (step.op === 'remove' && !deployed.has(step.circuit)) fail(`the contract has no circuit ${step.circuit} to remove`);
    if (step.op === 'insert' && deployed.has(step.circuit) && !p.steps.some((s) => s.op === 'remove' && s.circuit === step.circuit)) {
      fail(`the contract already has a circuit ${step.circuit}: it must be removed in the same proposal`);
    }
  }
}

/** What the contract must look like once the proposal is applied: its circuits (name → key hash) and authority. */
export function expectedAfter(p: Proposal, state: DeployedState): { circuits: Map<string, string>; authority: Authority } {
  const circuits = new Map([...circuitsOf(state)].map(([name, key]) => [name, sha256(key)] as const));
  let authority: Authority = { ...p.authority, counter: p.authority.counter + 1 };
  for (const step of p.steps) {
    if (step.op === 'remove') circuits.delete(step.circuit);
    else if (step.op === 'insert') circuits.set(step.circuit, keyHash(step.verifierKey));
    else authority = { committee: step.committee, threshold: step.threshold, counter: p.authority.counter + 1 };
  }
  return { circuits, authority };
}

/** '' if the contract is what `expectedAfter` said; otherwise what differs. */
export function differenceFrom(expected: ReturnType<typeof expectedAfter>, state: DeployedState): string {
  const circuits = new Map([...circuitsOf(state)].map(([name, key]) => [name, sha256(key)] as const));
  const names = [...new Set([...circuits.keys(), ...expected.circuits.keys()])].sort();
  const wrong = names.filter((name) => circuits.get(name) !== expected.circuits.get(name));
  if (wrong.length) return `circuit(s) ${wrong.join(', ')} are not as proposed`;
  return sameAuthority(authorityOf(state), expected.authority) ? '' : 'the authority is not as proposed';
}
