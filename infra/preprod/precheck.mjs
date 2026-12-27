// One-shot check of the preprod server (infra/preprod/docker-compose.yml), run before the payer starts.
// It never deploys, writes keys or moves funds. It refuses to go on when:
//   - the Blockfrost key file is not mounted at /app/.env (config.ts reads it there),
//   - the operator folder copied in is missing, incomplete or readable by others,
//   - contracts.json does not describe the preprod registry,
//   - the contracts compiled in this image are not the deployed ones (their verifier keys differ; after an update of
//     the contracts, the network is asked),
//   - a wallet lock is left in the folder (a copy taken while a payer was running).
// It also asks the preprod indexer whether the registry exists, and only warns when it cannot tell.
// Exit 0: go on. Exit 1: refused (the reason is printed). Nothing secret is printed.
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { parseEnv } from 'node:util';
import path from 'node:path';

const ROOT = '/app';
const DIR = path.join(ROOT, '.data/operator/preprod');
const KEYS_FILE = path.join(DIR, 'contracts-keys.sha256');
const REQUIRED = ['seed', 'operator-sk', 'maintenance-key-registry', 'maintenance-key-token', 'contracts.json'];

const say = (line) => console.log(`[precheck] ${line}`);
function refuse(...lines) {
  for (const line of lines) say(`ERROR: ${line}`);
  say('Nothing was changed or deleted.');
  process.exit(1);
}

// 1. Blockfrost key, mounted as a file (never printed).
const envFile = path.join(ROOT, '.env');
if (!existsSync(envFile)) refuse('the Blockfrost key file is not mounted at /app/.env (BLOCKFROST_ENV_FILE in infra/preprod/.env).');
const projectId = parseEnv(readFileSync(envFile, 'utf8'))['BLOCKFROST_PROJECT_ID'];
if (!projectId) refuse('the Blockfrost key file has no line BLOCKFROST_PROJECT_ID=<key>.');

// 2. Operator folder: present, complete, closed to others.
if (!existsSync(DIR)) refuse('the operator folder is not in the volume. Copy it in first (README, step "Copy the operator keys").');
for (const dir of [path.dirname(DIR), DIR]) {
  if ((statSync(dir).mode & 0o077) !== 0) refuse(`${dir} can be read by others: it must be mode 0700 (README, step "Copy the operator keys").`);
}
const missing = REQUIRED.filter((f) => !existsSync(path.join(DIR, f)));
if (missing.length > 0) refuse(`the operator folder lacks: ${missing.join(', ')}.`);
const open = readdirSync(DIR).filter((f) => (statSync(path.join(DIR, f)).mode & 0o077) !== 0);
if (open.length > 0) refuse(`these files can be read by others (they must be mode 0600): ${open.join(', ')}.`);
// A lock of this compose file's payer (fixed host name) is fine: the payer is running, or it left a stale lock that it
// clears itself on start (packages/midnight/src/privateFiles.ts). A lock from any other host came in with the copy:
// a payer elsewhere was using these keys when it was taken, and this payer would honor that lock forever.
const PAYER_HOST = 'nightmail-payer';
const lockFile = path.join(DIR, 'lock');
if (existsSync(lockFile)) {
  let host;
  try {
    host = JSON.parse(readFileSync(lockFile, 'utf8')).host;
  } catch {
    host = undefined;
  }
  if (host !== PAYER_HOST) {
    refuse(`the operator folder holds a wallet lock ("lock") taken ${typeof host === 'string' ? `on host ${host}` : 'outside this server'}, not by this payer.`,
      'The folder was copied while another payer was using these keys. Stop that payer for good, then, in the volume,',
      'rename the file to lock.stale-copied (README, "Copy the operator keys"). Never run two payers with the same keys.');
  }
}

// 3. contracts.json describes the preprod registry.
let contracts;
try {
  contracts = JSON.parse(readFileSync(path.join(DIR, 'contracts.json'), 'utf8'));
} catch {
  refuse('contracts.json cannot be read as JSON.');
}
const registry = contracts.registry?.address;
if (contracts.network !== 'preprod' || !/^[0-9a-f]{64}$/.test(registry ?? '') || !contracts.token?.color || !contracts.deployedAt) {
  refuse('contracts.json does not describe a finished deployment on preprod.');
}
if (contracts.pending && Object.keys(contracts.pending).length > 0) refuse('contracts.json records an unfinished deployment.');
say(`registry ${registry}, deployed ${contracts.deployedAt}`);

// 4. The contracts compiled in this image are the deployed ones (same fingerprint as infra/backend/deploy.sh). Only
// those deployed on chain: SendStamp (managed/stamp) never is.
const DEPLOYED = ['registry', 'token'];
const hash = createHash('sha256');
for (const contract of DEPLOYED) {
  const dir = path.join(ROOT, 'contracts/managed', contract, 'keys');
  for (const file of readdirSync(dir).filter((f) => f.endsWith('.verifier')).sort()) hash.update(readFileSync(path.join(dir, file)));
}
const keys = hash.digest('hex');
const recorded = existsSync(KEYS_FILE) ? readFileSync(KEYS_FILE, 'utf8').trim() : undefined;
const expected = process.env['NIGHTMAIL_EXPECTED_CONTRACT_KEYS'] || recorded;
const NOT_THESE = 'The app would make proofs the deployed contracts reject. Use an image built from the sources of the deployment.';
if (!expected) refuse('no contract fingerprint to compare with (NIGHTMAIL_EXPECTED_CONTRACT_KEYS is unset).');
if (keys !== expected) {
  refuse(`the contracts in this image (keys ${keys.slice(0, 12)}…) are not the expected ones (${expected.slice(0, 12)}…).`, NOT_THESE);
}
if (recorded !== undefined && recorded !== keys) {
  // Another version ran here before. Right only if the deployed contracts were updated to this one (contracts/README.md,
  // "Maintenance"): the network says so, circuit by circuit. Its answer is needed, unlike in step 5.
  say(`this server last ran with other contracts (keys ${recorded.slice(0, 12)}…): asking the network which ones are deployed`);
  for (const contract of DEPLOYED) {
    const asked = spawnSync(process.execPath, ['apps/server/src/bin/maintenance.ts', 'status', '--contract', contract],
      { cwd: ROOT, encoding: 'utf8', timeout: 120_000 });
    if (asked.status === 0) continue;
    for (const line of (asked.stdout ?? '').split('\n').filter((l) => /^ {2}\w+ .*(chain|compiled)/.test(l))) say(line.trim());
    refuse(`the ${contract} contract on preprod could not be confirmed to be the one in this image.`,
      'If the lines above say MISSING or ANOTHER KEY, update the contract first (contracts/README.md, "Maintenance").',
      'If there are none, the network did not answer: check the connection and try again.');
  }
  say('the deployed contracts were updated to the ones in this image');
}
if (recorded !== keys) {
  writeFileSync(KEYS_FILE, `${keys}\n`, { mode: 0o600 });
  say('contract fingerprint recorded in the operator folder');
}
say(`contracts in this image match the deployment (keys ${keys.slice(0, 12)}…)`);

// 5. The registry exists on preprod (read-only query). The URL carries the key: it is never printed.
const url = `https://midnight-preprod.blockfrost.io/api/v0?project_id=${encodeURIComponent(projectId)}`;
try {
  const res = await fetch(url, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ query: `{ contractAction(address: "${registry}") { __typename } }` }),
    signal: AbortSignal.timeout(30_000),
  });
  const body = await res.json();
  if (body.data?.contractAction) say('the registry exists on preprod');
  else if (res.ok && !body.errors) refuse('the registry recorded in contracts.json is not on preprod.');
  else say(`WARNING: the preprod indexer did not answer the question (HTTP ${res.status}). Continuing.`);
} catch (error) {
  say(`WARNING: could not reach the preprod indexer (${error?.name ?? 'error'}). Continuing.`);
}
process.exit(0);
