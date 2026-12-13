// The copy of contracts.json the payer keeps in the shared folder (config.ts loadOperatorPaths):
// the mail server reads the contract addresses there and never mounts the operator folder with the keys. Written at
// every payer start, 0640 (the server reads it through the shared group), atomically: a reader sees the old copy or
// the new one, never half of one. Nothing to do when the shared folder is the operator folder itself.
import { closeSync, fsyncSync, openSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';

const CONTRACTS = 'contracts.json';

/** Copies `<dataDir>/contracts.json` to `<sharedDir>`; returns whether it copied (false: same folder or no file yet). */
export function publishContracts(dataDir: string, sharedDir: string): boolean {
  if (path.resolve(dataDir) === path.resolve(sharedDir)) return false;
  let content: Buffer;
  try {
    content = readFileSync(path.join(dataDir, CONTRACTS));
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return false;
    throw error;
  }
  JSON.parse(content.toString('utf8')); // never publish a damaged file
  const file = path.join(sharedDir, CONTRACTS);
  const tmp = `${file}.tmp`;
  rmSync(tmp, { force: true });
  const fd = openSync(tmp, 'wx', 0o640);
  try {
    writeFileSync(fd, content);
    fsyncSync(fd);
  } finally {
    closeSync(fd);
  }
  renameSync(tmp, file);
  return true;
}
