// Bundles the sidecar: its code, @nightmail/midnight and the libraries they use become one plain JavaScript file, so
// Node reads about a hundred files to start it instead of thousands. The portable kit (kit.ps1) ships that file, and
// window.sh and window.ps1 make it again every time they open the app.
//
//   node tools/dev/sidecar-bundle.mjs <folder> [--launcher]
//
// Writes <folder>/index.mjs and <folder>/THIRD-PARTY-LICENSES.txt (the licenses of the libraries in it and of those it
// needs outside), and prints the packages index.mjs still needs from a node_modules above it, one per line. With
// --launcher it also writes <folder>/src/index.ts, which only imports index.mjs: that makes <folder> a
// NIGHTMAIL_SIDECAR_DIR (the app runs `node src/index.ts` there).
//
// Outside the bundle:
// - the packages with WebAssembly, which load their .wasm from next to their own files (and two pairs of them use the
//   same file name), and compact-runtime, which the compiled contracts import too;
// - scale-codec, under the GPL: it stays a package of its own, as published, instead of part of our file;
// - every dependency of those: a library in both places would be two copies, each with its own classes and state;
// - @nightmail/contracts: the sidecar finds the compiled contracts and their keys with import.meta.resolve.
// These run before the first line of the bundle, so before stdio.ts and egress.ts: only packages that neither write nor
// open connections while they load may be here.
import { existsSync, globSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { rolldown } from 'rolldown';
import { licenseDocument, licenseFiles } from './licenses.mjs';

const REPO = fileURLToPath(new URL('../../', import.meta.url));
const SIDECAR = path.join(REPO, 'apps', 'midnight-sidecar');
const CONTRACTS = '@nightmail/contracts';
const OUTSIDE = [
  '@midnight-ntwrk/compact-runtime', '@midnight-ntwrk/onchain-runtime-v3', '@midnightntwrk/ledger-v8', '@midnightntwrk/ledger-v9',
  '@midnightntwrk/onchain-runtime-v4', '@subsquid/scale-codec',
];
// Bundled modules that use the path of their own file, which in the bundle is another. undici only writes it in stack
// traces. The other two start the wallet SDK's prover inside this process, which the sidecar never uses: it proves on
// the local proof server.
const USES_ITS_OWN_PATH = [
  'undici/index.js', '@midnightntwrk/wallet-sdk-prover-client/dist/effect/WasmProver.js', 'web-worker/src/node/index.js',
];

// Packages that do not name their license: the one of the repository they are made from (midnightntwrk/midnight-ledger).
const UNDECLARED_LICENSES = {
  '@midnight-ntwrk/onchain-runtime-v3': 'Apache-2.0', '@midnightntwrk/ledger-v8': 'Apache-2.0',
  '@midnightntwrk/ledger-v9': 'Apache-2.0', '@midnightntwrk/onchain-runtime-v4': 'Apache-2.0',
};

const packageName = (specifier) => specifier.split('/').slice(0, specifier.startsWith('@') ? 2 : 1).join('/');
const manifest = (dir) => JSON.parse(readFileSync(path.join(dir, 'package.json'), 'utf8'));

/** The folder of package `name` as Node finds it from `from`, or null. */
function findPackage(name, from) {
  for (let dir = from; ; dir = path.dirname(dir)) {
    const found = path.join(dir, 'node_modules', name);
    if (existsSync(path.join(found, 'package.json'))) return found;
    if (dir === path.dirname(dir)) return null;
  }
}

/** The folders of the packages of OUTSIDE and of everything they depend on (types only packages aside). */
function outsideFolders() {
  const folders = new Set();
  const add = (name, from) => {
    const dir = findPackage(name, from);
    if (dir === null) throw new Error(`${name} is not installed: run npm ci`);
    if (folders.has(dir)) return;
    folders.add(dir);
    for (const dependency of Object.keys(manifest(dir).dependencies ?? {})) if (!dependency.startsWith('@types/')) add(dependency, dir);
  };
  for (const name of OUTSIDE) add(name, SIDECAR);
  return folders;
}

/** The folder of the package that `file` belongs to, or null for our own code. */
function packageFolder(file) {
  const at = file.lastIndexOf(`${path.sep}node_modules${path.sep}`);
  if (at < 0) return null;
  const inside = at + `${path.sep}node_modules${path.sep}`.length;
  return file.slice(0, inside) + packageName(file.slice(inside).split(path.sep).join('/')).split('/').join(path.sep);
}

/** Fails if a bundled module needs a file of its own package, which it would not find from the bundle. */
function checkSelfContained(modules, folders) {
  for (const dir of folders) {
    const [binary] = globSync('**/*.{wasm,node}', { cwd: dir, exclude: ['node_modules/**'] });
    if (binary) throw new Error(`${dir} loads ${binary}: add the package to OUTSIDE`);
  }
  for (const [file, { code }] of modules) {
    const known = USES_ITS_OWN_PATH.some((end) => file.split(path.sep).join('/').endsWith(`/node_modules/${end}`));
    if (packageFolder(file) !== null && !known && /import\.meta\.(url|dirname|filename)|\b__(dirname|filename)\b/.test(code ?? '')) {
      throw new Error(`${file} uses its own path: check that it works from the bundle`);
    }
  }
}

/** The license of every package the sidecar uses, in the bundle or outside it, which travels with them. */
function licenses(folders) {
  return licenseDocument('Licenses of the libraries the sidecar uses, in index.mjs and in node_modules.', [...folders].map((dir) => {
    const { name, version, license, repository } = manifest(dir);
    return { name, version, license: license ?? UNDECLARED_LICENSES[name], source: repository?.url ?? repository, texts: licenseFiles(dir) };
  }));
}

/** Whole or not at all: a sidecar may be starting from the file that is being replaced. */
function write(file, content) {
  writeFileSync(`${file}.${process.pid}`, content);
  renameSync(`${file}.${process.pid}`, file);
}

/** Bundles the sidecar into `folder`. Returns the packages it needs outside, as paths inside node_modules (with /). */
export async function bundleSidecar(folder, { launcher = false } = {}) {
  const outside = outsideFolders();
  const bundle = await rolldown({
    cwd: REPO, // the paths written in the bundle are relative to it: the same wherever it is made
    input: path.join(SIDECAR, 'src', 'index.ts'),
    platform: 'node',
    plugins: [{
      name: 'outside',
      resolveId(specifier, importer) {
        if (importer === undefined || /^[./#\0]|^node:|^[a-zA-Z]:[\\/]/.test(specifier)) return null;
        const name = packageName(specifier);
        if (name === CONTRACTS) return { id: specifier, external: true };
        const dir = findPackage(name, path.dirname(importer));
        if (dir === null || !outside.has(dir)) return null;
        // The bundle finds it from its own folder, not from the importer's.
        if (dir !== path.join(REPO, 'node_modules', name)) throw new Error(`${importer} uses ${dir}, which the bundle would not find`);
        return { id: specifier, external: true };
      },
    }],
  });
  // One file, so what the SDK imports on demand is in it too. keepNames: a class renamed to avoid a clash keeps its `name`.
  const { output: [chunk] } = await bundle.generate({ format: 'esm', codeSplitting: false, keepNames: true });
  await bundle.close();

  const modules = Object.entries(chunk.modules).filter(([, { renderedLength }]) => renderedLength > 0);
  const bundled = new Set(modules.map(([file]) => packageFolder(file)).filter((dir) => dir !== null));
  checkSelfContained(modules, bundled);
  mkdirSync(folder, { recursive: true });
  write(path.join(folder, 'THIRD-PARTY-LICENSES.txt'), licenses(new Set([...bundled, ...outside])));
  write(path.join(folder, 'index.mjs'), chunk.code);
  if (launcher) {
    mkdirSync(path.join(folder, 'src'), { recursive: true });
    write(path.join(folder, 'src', 'index.ts'), "import '../index.mjs';\n");
  }
  return [...outside].map((dir) => path.relative(path.join(REPO, 'node_modules'), dir).split(path.sep).join('/')).sort();
}

if (import.meta.main) {
  const [folder, option] = process.argv.slice(2);
  if (!folder || (option !== undefined && option !== '--launcher')) {
    console.error('Usage: node tools/dev/sidecar-bundle.mjs <folder> [--launcher]');
    process.exit(2);
  }
  for (const name of await bundleSidecar(path.resolve(folder), { launcher: option === '--launcher' })) console.log(name);
}
