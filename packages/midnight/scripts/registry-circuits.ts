// The list of the registry's circuits and verifier keys the app and the server accept (registry-circuits.json, see
// src/circuits.ts).
//
//   npm run circuits -w packages/midnight            rewrites it from contracts/managed/registry/keys
//   npm run circuits -w packages/midnight -- --check fails if the compiled keys are not the first of each list
//
// Rewriting puts each compiled key first and keeps the earlier ones after it, so a contract that still runs the
// previous key is recognised (as an older version, not as a stranger). A circuit that is no longer compiled keeps its
// entry: remove it by hand once no deployment has it. `deployments` is never touched here: after a maintenance
// update is announced, add its counter there by hand (contracts/README.md, "Maintenance").
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const KEYS = fileURLToPath(new URL('../../../contracts/managed/registry/keys/', import.meta.url));
const FILE = fileURLToPath(new URL('../src/registry-circuits.json', import.meta.url));

if (!existsSync(KEYS)) {
  console.error('The registry is not compiled with keys: run `npm run compile -w contracts`');
  process.exit(1);
}
const compiled = new Map(readdirSync(KEYS).filter((f) => f.endsWith('.verifier')).sort()
  .map((f) => [f.slice(0, -'.verifier'.length), createHash('sha256').update(readFileSync(KEYS + f)).digest('hex')] as const));
const manifest = JSON.parse(readFileSync(FILE, 'utf8')) as { circuits: Record<string, string[]>; deployments: unknown };

if (process.argv.includes('--check')) {
  const wrong = [...compiled].filter(([name, hash]) => manifest.circuits[name]?.[0] !== hash).map(([name]) => name);
  if (wrong.length) {
    console.error(`registry-circuits.json does not list the compiled key of: ${wrong.join(', ')}. Run \`npm run circuits -w packages/midnight\`.`);
    process.exit(1);
  }
  console.log(`registry-circuits.json lists the compiled keys of ${compiled.size} circuits`);
  process.exit(0);
}
for (const [name, hash] of compiled) {
  manifest.circuits[name] = [hash, ...(manifest.circuits[name] ?? []).filter((h) => h !== hash)];
}
manifest.circuits = Object.fromEntries(Object.entries(manifest.circuits).sort(([a], [b]) => (a < b ? -1 : 1)));
writeFileSync(FILE, `${JSON.stringify(manifest, null, 2)}\n`);
console.log(`registry-circuits.json: ${compiled.size} compiled circuits written`);
