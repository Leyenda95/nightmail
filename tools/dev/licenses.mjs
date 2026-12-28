// The licenses of the libraries we ship, for the THIRD-PARTY-LICENSES.txt that has to travel with them
// (sidecar-bundle.mjs for the sidecar, app-licenses.mjs for the app).
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const TEXTS = fileURLToPath(new URL('./licenses/', import.meta.url));
const read = (file) => readFileSync(path.join(TEXTS, file), 'utf8');

// For a library that names its license but brings no copy of it: the texts of that license, the first one of an "OR"
// that is here. Those with the author's name in them (MIT, BSD) are in licenses/libraries, one per repository.
const STANDARD = {
  'Apache-2.0': ['Apache-2.0.txt'], 'CC0-1.0': ['CC0-1.0.txt'], 'MPL-2.0': ['MPL-2.0.txt'],
  'GPL-3.0-or-later': ['GPL-3.0.txt'], 'LGPL-3.0-only': ['LGPL-3.0.txt', 'GPL-3.0.txt'],
};

/** The license files at the top of `dir`. */
export function licenseFiles(dir) {
  return readdirSync(dir).filter((f) => /^(licen[cs]e|copying|copyright|notice|unlicense)/i.test(f)).sort()
    .map((f) => path.join(dir, f)).filter((file) => statSync(file).isFile()).map((file) => readFileSync(file, 'utf8'));
}

/** The text kept in `licenses/libraries/<name>.txt`, in an array; empty if there is none. */
export const keptText = (name) => (existsSync(path.join(TEXTS, 'libraries', `${name}.txt`)) ? [read(`libraries/${name}.txt`)] : []);

function standardTexts({ name, license }) {
  const known = (license ?? '').split(/\s+OR\s+|\//).find((option) => STANDARD[option.trim()]);
  if (known === undefined) throw new Error(`${name} brings no license text (${license ?? 'none declared'}): add it to tools/dev/licenses`);
  return STANDARD[known.trim()].map(read);
}

/**
 * The document: every different text once, after the list of the libraries it is for. `libraries`: `{ name, version,
 * license, source, texts, inside }`; one without `texts` gets those of its license, and it fails if they are not here.
 * `inside`: the texts of the code of others that it carries.
 */
export function licenseDocument(title, libraries) {
  const groups = new Map();
  for (const library of libraries) {
    const { name, version, license, source, texts, inside = [] } = library;
    const entry = `${name}${version ? ` ${version}` : ''} (${license ?? 'see its text'})${source ? ` ${source.replace(/^git\+/, '')}` : ''}`;
    for (const text of [...(texts.length > 0 ? texts : standardTexts(library)), ...inside]) {
      const key = text.replace(/\s+/g, ' ').trim();
      if (!groups.has(key)) groups.set(key, { text: text.replace(/\r\n/g, '\n').replace(/^\s*\n|\s+$/g, ''), entries: new Set() });
      groups.get(key).entries.add(entry);
    }
  }
  const line = '-'.repeat(100);
  const sections = [...groups.values()].map(({ text, entries }) => `${line}\n${[...entries].sort().join('\n')}\n${line}\n\n${text}\n`);
  return `${title}\n\n${sections.sort().join('\n')}`;
}
