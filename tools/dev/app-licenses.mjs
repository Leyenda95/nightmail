// Writes the licenses of everything built into the app's executable for Windows: the Rust libraries, those of the
// interface, the base stylesheet and the fonts.
//
//   node tools/dev/app-licenses.mjs <file>
//
// kit.ps1 puts it in the kit and release-sums.ps1 next to the executable of a release. Run it in the checkout the
// executable was built from: it needs its npm ci, Cargo (with the libraries of Cargo.lock, which it downloads if they
// are missing) and vendor/base-styles. It fails if a library has no license text.
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { licenseDocument, licenseFiles, keptText } from './licenses.mjs';

const REPO = fileURLToPath(new URL('../../', import.meta.url));
const APP = path.join(REPO, 'apps', 'desktop');
const TARGET = 'x86_64-pc-windows-msvc';
// The C libraries compiled into the executable come in packages that Cargo uses only while building.
const C_SOURCES = { 'openssl-src': ['openssl/LICENSE.txt'], 'sqlcipher-src': ['sqlcipher/LICENSE-sqlcipher', 'sqlcipher/LICENSE-libtomcrypt'] };
// C code inside a library, under a license of its own.
const INSIDE = {
  'zstd-sys': ['zstd/LICENSE'], 'liblzma-sys': ['xz/COPYING', 'xz/COPYING.0BSD'], ring: ['third_party/fiat/LICENSE'],
  'regex-syntax': ['src/unicode_tables/LICENSE-UNICODE'], 'tracing-core': ['src/spin/LICENSE'],
};

const text = (...file) => readFileSync(path.join(...file), 'utf8');

/** The Rust libraries the app is linked with, on Windows. */
function rust() {
  const args = ['metadata', '--locked', '--format-version', '1', '--filter-platform', TARGET, '--manifest-path', path.join(APP, 'src-tauri', 'Cargo.toml')];
  const { packages, resolve } = JSON.parse(execFileSync('cargo', args, { encoding: 'utf8', maxBuffer: 1 << 28, stdio: ['ignore', 'pipe', 'inherit'] }));
  const nodes = new Map(resolve.nodes.map((node) => [node.id, node]));
  const linked = new Set();
  const add = (id) => {
    if (linked.has(id)) return;
    linked.add(id);
    for (const { pkg, dep_kinds: kinds } of nodes.get(id).deps) if (kinds.some(({ kind }) => kind === null)) add(pkg);
  };
  add(resolve.root);
  return packages.filter(({ id, name }) => id !== resolve.root && (linked.has(id) || (name in C_SOURCES && nodes.has(id))))
    .map(({ name, version, license, repository, manifest_path: manifest }) => {
      const dir = path.dirname(manifest);
      const own = licenseFiles(dir);
      const inside = [...(C_SOURCES[name] ?? []), ...(INSIDE[name] ?? [])].map((file) => text(dir, file));
      if (name === 'webview2-com-sys') inside.push(...keptText('webview2-loader')); // Microsoft's loader, linked in
      return { name, version, license, source: repository, texts: own.length > 0 ? own : keptText(repositoryName(repository)), inside };
    });
}

/** The last part of a repository's address: `https://github.com/reem/rust-void.git` is `rust-void`. */
const repositoryName = (address) => (address ?? '').replace(/\/$/, '').replace(/\.git$/, '').split('/').at(-1);

/** The libraries of the interface: what apps/desktop depends on, and what those do. */
function npm() {
  const found = new Map();
  const add = (name, from) => {
    let dir = from;
    while (!existsSync(path.join(dir, 'node_modules', name, 'package.json'))) {
      if (dir === path.dirname(dir)) throw new Error(`${name} is not installed: run npm ci`);
      dir = path.dirname(dir);
    }
    dir = path.join(dir, 'node_modules', name);
    if (found.has(dir)) return;
    const { version, license, repository, dependencies } = JSON.parse(text(dir, 'package.json'));
    found.set(dir, { name, version, license, source: repository?.url ?? repository, texts: licenseFiles(dir) });
    for (const dependency of Object.keys(dependencies ?? {})) add(dependency, dir);
  };
  for (const name of Object.keys(JSON.parse(text(APP, 'package.json')).dependencies)) add(name, APP);
  return [...found.values()];
}

/** What is neither a Rust nor an npm library. */
function others() {
  const [, styles] = text(REPO, 'tools', 'vendor-base-styles.sh').match(/^COMMIT="(\w+)"$/m);
  const fonts = path.join(REPO, 'design', 'brand', 'fonts');
  const cable = path.join(APP, 'src-tauri', 'src', 'passkey', 'cable');
  return [
    { name: 'Rust standard library', license: 'MIT OR Apache-2.0', source: 'https://github.com/rust-lang/rust', texts: [] },
    { name: 'Base stylesheet (packages/styles and packages/atoms)', license: 'GPL-3.0', source: `https://github.com/ProtonMail/WebClients/tree/${styles}`,
      texts: [text(REPO, 'vendor', 'base-styles', 'LICENSE')] },
    { name: 'Figtree', license: 'OFL-1.1', texts: [text(fonts, 'OFL-Figtree.txt')] },
    { name: 'Atkinson Hyperlegible Mono', license: 'OFL-1.1', texts: [text(fonts, 'OFL-AtkinsonHyperlegibleMono.txt')] },
    ...(existsSync(cable) ? [{ name: 'webauthn-authenticator-rs (three files, changed)', version: '0.6.3', license: 'MPL-2.0',
      source: 'https://github.com/Leyenda95/nightmail/tree/main/apps/desktop/src-tauri/src/passkey/cable', texts: [text(cable, 'LICENSE-MPL-2.0.md')] }] : []),
  ];
}

const [file] = process.argv.slice(2);
if (!file) {
  console.error('Usage: node tools/dev/app-licenses.mjs <file>');
  process.exit(2);
}
const libraries = [...rust(), ...npm(), ...others()];
writeFileSync(file, licenseDocument('Licenses of the libraries and other works built into the NightMail app for Windows.', libraries));
console.log(`${file}: ${libraries.length} libraries`);
