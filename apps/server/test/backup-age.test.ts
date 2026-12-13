// The encrypted daily backup of preprod: infra/preprod/watch/age.cjs, backup-key.cjs and
// backup-copy.cjs, run as backup.ps1 runs them (without Docker).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { fileURLToPath } from 'node:url';
import { tempDir } from './temp-dir.ts';

const WATCH = fileURLToPath(new URL('../../../infra/preprod/watch/', import.meta.url));
const require = createRequire(import.meta.url);
const age = require(path.join(WATCH, 'age.cjs')) as {
  encrypt(p: Buffer, r: string): Buffer; decrypt(f: Buffer, id: string): Buffer; encryptFile(s: string, t: string, r: string): void;
  generateIdentity(): { secret: string; recipient: string }; recipientOf(id: string): string; bech32Decode(t: string): unknown;
};
const backupKey = require(path.join(WATCH, 'backup-key.cjs')) as { newKey(f: string): string; openDay(k: string, d: string, o: string): string[] };

test('age: Bech32 keys as BIP 173 and age define them', () => {
  for (const valid of ['A12UEL5L', 'abcdef1qpzry9x8gf2tvdw0s3jn54khce6mua7lmqqqxw', 'age1ql3z7hjy54pw3hyww5ayyfg7zqgvc7w3j2elw8zmrj2kg5sfn9aqmcac8p']) {
    assert.doesNotThrow(() => age.bech32Decode(valid), valid);
  }
  for (const invalid of ['A1G7SGD8', 'abcdef1qpzry9x8gf2tvdw0s3jn54khce6mua7lmqqqxx', 'Age1ql3z7hjy54pw3hyww5ayyfg7zqgvc7w3j2elw8zmrj2kg5sfn9aqmcac8p']) {
    assert.throws(() => age.bech32Decode(invalid), invalid);
  }
  // A secret key of age's own test files and the public key it gives.
  assert.equal(age.recipientOf('AGE-SECRET-KEY-1XMWWC06LY3EE5RYTXM9MFLAZ2U56JJJ36S0MYPDRWSVLUL66MV4QX3S7F6'),
    'age1w3tyke4gev25vaxxsvcgqu4484rf6ejpmavs57p6yz6lhy2sfs5swrvwyn');
});

test('age: the header of a file made by the standard age opens with its key (the stanza and the MAC are age\'s)', () => {
  const identity = 'AGE-SECRET-KEY-1XMWWC06LY3EE5RYTXM9MFLAZ2U56JJJ36S0MYPDRWSVLUL66MV4QX3S7F6';
  const header = 'age-encryption.org/v1\n-> X25519 TEiF0ypqr+bpvcqXNyCVJpL7OuwPdVwPL7KQEbFDOCc\n'
    + 'EmECAEcKN+n/Vs9SbWiV+Hu0r+E8R77DdWYyd83nw7U\n--- Vn+54jqiiUCE+WZcEVY3f1sqHjlu/z1LCQ/T7Xm7qI0\n';
  // The payload here is made up, so it fails there: after the key unwrapped the file key and the header MAC matched.
  assert.throws(() => age.decrypt(Buffer.concat([Buffer.from(header), Buffer.alloc(40)]), identity), /authenticate/);
  const changed = header.replace('--- Vn', '--- Wn');
  assert.throws(() => age.decrypt(Buffer.concat([Buffer.from(changed), Buffer.alloc(40)]), identity), /header was changed/);
});

test('age: round trip at every chunk boundary, in memory and from a file; another key or a changed byte fails', (t) => {
  const { secret, recipient } = age.generateIdentity();
  const dir = tempDir(t);
  for (const size of [0, 1, 65535, 65536, 65537, 3 * 65536]) {
    const plain = randomBytes(size);
    assert.deepEqual(age.decrypt(age.encrypt(plain, recipient), secret), plain, `${size} bytes`);
    writeFileSync(path.join(dir, `p${size}`), plain);
    age.encryptFile(path.join(dir, `p${size}`), path.join(dir, `p${size}.age`), recipient);
    assert.deepEqual(age.decrypt(readFileSync(path.join(dir, `p${size}.age`)), secret), plain, `${size} bytes from a file`);
  }
  const sealed = age.encrypt(Buffer.from('correo'), recipient);
  assert.throws(() => age.decrypt(sealed, age.generateIdentity().secret), /cannot open/);
  const changed = Buffer.from(sealed);
  changed[changed.length - 1]! ^= 1;
  assert.throws(() => age.decrypt(changed, secret));
  assert.throws(() => age.decrypt(sealed.subarray(0, sealed.length - 1), secret), 'a cut file fails too');
});

/** Volumes as preprod lays them out: a server snapshot, the issuer's folder, the operator's small files. */
function volumes(root: string) {
  const sqlite = (file: string, row: string) => {
    mkdirSync(path.dirname(file), { recursive: true });
    const db = new DatabaseSync(file);
    db.exec('CREATE TABLE t (x TEXT)');
    db.prepare('INSERT INTO t VALUES (?)').run(row);
    db.close();
  };
  sqlite(path.join(root, 'server/preprod/snapshots/ab.sqlite'), 'sobre-secreto');
  sqlite(path.join(root, 'server/preprod/issuer/snapshots/issuer.sqlite'), 'peticion');
  mkdirSync(path.join(root, 'operator/preprod'), { recursive: true });
  writeFileSync(path.join(root, 'operator/preprod/contracts.json'), '{"network":"preprod"}');
  writeFileSync(path.join(root, 'operator/preprod/payer-issues.json'), '{"issues":[]}');
  writeFileSync(path.join(root, 'operator/preprod/seed'), 'never copied');
  mkdirSync(path.join(root, 'dst'));
}
const runCopy = (root: string, env: Record<string, string>) => spawnSync(process.execPath, ['--no-warnings', path.join(WATCH, 'backup-copy.cjs'),
  path.join(root, 'server'), 'preprod/snapshots', path.join(root, 'operator/preprod'), path.join(root, 'server/preprod/issuer'), path.join(root, 'dst'), '-'],
{ env: { PATH: process.env['PATH'] ?? '', ...env }, encoding: 'utf8' });

test('backup: databases and the payer journal are written only encrypted, and open with the key on another PC', (t) => {
  const root = tempDir(t);
  volumes(root);
  const keyFile = path.join(root, 'backup-key.txt');
  const recipient = backupKey.newKey(keyFile);
  assert.throws(() => backupKey.newKey(keyFile), 'never overwrites a key');
  const run = runCopy(root, { NIGHTMAIL_BACKUP_RECIPIENT: recipient });
  assert.equal(run.status, 0, run.stderr);
  const files = JSON.parse(run.stdout.trim().split('\n').at(-1)!).files as string[];
  assert.deepEqual(files.sort(), ['operator/contracts.json', 'operator/issuer.sqlite.age', 'operator/payer-issues.json.age', 'server/ab.sqlite.age']);
  for (const name of files.filter((f) => f.endsWith('.age'))) {
    const bytes = readFileSync(path.join(root, 'dst', name));
    assert.ok(bytes.subarray(0, 21).equals(Buffer.from('age-encryption.org/v1')), name);
    assert.equal(bytes.includes(Buffer.from('sobre-secreto')) || bytes.includes(Buffer.from('peticion')), false, `${name} holds no plaintext`);
  }
  const opened = path.join(root, 'opened');
  backupKey.openDay(keyFile, path.join(root, 'dst'), opened);
  const db = new DatabaseSync(path.join(opened, 'server/ab.sqlite'));
  assert.deepEqual(db.prepare('SELECT x FROM t').all().map((r) => r['x']), ['sobre-secreto']);
  db.close();
  assert.equal(readFileSync(path.join(opened, 'operator/payer-issues.json'), 'utf8'), '{"issues":[]}');
  assert.match(readFileSync(path.join(opened, 'SHA256SUMS'), 'utf8'), /  server\/ab\.sqlite\n/);
  assert.throws(() => backupKey.openDay(keyFile, path.join(root, 'dst'), opened), 'never writes over an opened day');
});

test('backup: without a key, or with a malformed one, nothing is written and it fails', (t) => {
  const root = tempDir(t);
  volumes(root);
  for (const env of [{}, { NIGHTMAIL_BACKUP_RECIPIENT: 'age1notakey' }] as Record<string, string>[]) {
    const run = runCopy(root, env);
    assert.equal(run.status, 1);
    assert.deepEqual(readdirSync(path.join(root, 'dst')), []);
  }
  assert.match(runCopy(root, {}).stderr, /no backup key/);
  assert.equal(existsSync(path.join(root, 'dst/SHA256SUMS')), false);
});
