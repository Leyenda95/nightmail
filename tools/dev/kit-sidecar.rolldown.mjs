// Bundles the sidecar for the portable kit (tools/dev/kit.ps1): our TypeScript (the sidecar and @nightmail/midnight)
// becomes one plain JavaScript file, sidecar/index.mjs. Every other package stays outside, in the kit's
// sidecar/node_modules: the Midnight packages load their WASM from next to their own files, and two pairs of them use
// the same WASM file name, so they cannot be bundled. @nightmail/contracts stays outside too: the sidecar finds its
// compiled contracts and keys with import.meta.resolve.
//
//   NIGHTMAIL_KIT_SIDECAR_OUT=<file> rolldown -c tools/dev/kit-sidecar.rolldown.mjs
import { fileURLToPath } from 'node:url';

const out = process.env.NIGHTMAIL_KIT_SIDECAR_OUT;
if (!out) throw new Error('NIGHTMAIL_KIT_SIDECAR_OUT (the bundle file to write) is not set');

const ours = (id) => id.startsWith('.') || id === '@nightmail/midnight' || id.startsWith('@nightmail/midnight/');

export default {
  input: fileURLToPath(new URL('../../apps/midnight-sidecar/src/index.ts', import.meta.url)),
  platform: 'node',
  // Anything that is not a relative import or @nightmail/midnight is a package of node_modules (absolute paths are
  // our own files, already resolved).
  external: (id) => !ours(id) && !/^([a-zA-Z]:)?[\\/]/.test(id),
  output: { file: out, format: 'esm' },
};
