// Runs inside a throwaway container started by backup.ps1 (`docker run --rm --network none ... node
// /watch/backup-copy.cjs`, this folder mounted read-only at /watch), with the volumes mounted read-only and the day's
// backup folder mounted at the destination. It only reads the volumes.
//
// Encrypted: every database and the payer's journal are written as `<name>.age`, encrypted to
// the public key in NIGHTMAIL_BACKUP_RECIPIENT (age1..., age.cjs), whose secret key is kept off the server PC. Without
// that key it writes nothing and fails: a backup is never left in the clear. Contract addresses, onion
// addresses and key hashes are public and stay readable.
//
//   node backup-copy.cjs <server volume root> <snapshot folder, relative> <operator folder> <issuer folder> <destination> [<onion volume root>]
//
// - Server: every `*.sqlite` of the snapshot folder (written by the server itself with VACUUM INTO, so it is
//   consistent). Each copy is checked with `PRAGMA integrity_check` before it counts.
// - Issuer: its own snapshot `<issuer folder>/snapshots/issuer.sqlite` (also VACUUM INTO, written by the server). The
//   issuer folder is in the server volume; while it holds nothing yet (an older layout), the
//   operator folder is read instead. Only if there is no snapshot yet (an image older than the snapshots), the live
//   issuer.sqlite with its WAL, checked and rewritten into one clean file with VACUUM INTO.
// - Operator: payer-issues.json and contracts.json (checked to be JSON). Never the seed, the
//   keys or the wallet state.
// - Onion (when the tor volume is given, `-` = not created yet): never the keys (they are exported once to the
//   secrets folder and the USB key backup, README step 5). Only each service's address, onion/<name>/hostname, and
//   onion/secret-keys.sha256 with the SHA-256 of each secret key (`<hash>  <name>`), so that backup.ps1 notices a key
//   that changed. A missing service folder or a key of the wrong size is an error.
// - SHA256SUMS in the `sha256sum -c` format.
// Prints one JSON line with what it did. Exit 0 = complete, 1 = error (message on stderr).
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { DatabaseSync } = require('node:sqlite');
const age = require('./age.cjs');

const [serverRoot, snapshotRel, operatorDir, issuerDirGiven, dst, onionRoot = '-'] = process.argv.slice(2);
if (!serverRoot || !snapshotRel || !operatorDir || !issuerDirGiven || !dst) {
  console.error('usage: node backup-copy.cjs <server root> <snapshot folder> <operator folder> <issuer folder> <destination> [<onion root>]');
  process.exit(1);
}
// One short line for backup.log instead of a stack trace.
process.on('uncaughtException', (e) => {
  console.error(e && e.message ? e.message : String(e));
  process.exit(1);
});
const recipient = process.env.NIGHTMAIL_BACKUP_RECIPIENT;
if (!recipient) {
  console.error('no backup key: set BackupRecipient (age1...) in watch\\config.json (README, "Backup key")');
  process.exit(1);
}
age.parseRecipient(recipient); // a malformed key stops here, before anything is written
const work = fs.mkdtempSync('/tmp/nightmail-backup-');
const written = [];
const notes = [];
const snapshots = [];

function checkIntegrity(file) {
  const db = new DatabaseSync(file);
  try {
    const rows = db.prepare('PRAGMA integrity_check').all();
    const result = rows.map((r) => Object.values(r)[0]).join(', ');
    if (result !== 'ok') throw new Error(`${path.basename(file)}: integrity check failed (${result.slice(0, 200)})`);
  } finally {
    db.close();
  }
}

function put(fromFile, relative) {
  const to = path.join(dst, relative);
  fs.mkdirSync(path.dirname(to), { recursive: true });
  fs.copyFileSync(fromFile, to);
  written.push(relative);
}

/** Like put, encrypted to the backup key: written as `<relative>.age`. */
function putSecret(fromFile, relative) {
  const to = path.join(dst, `${relative}.age`);
  fs.mkdirSync(path.dirname(to), { recursive: true });
  age.encryptFile(fromFile, to, recipient);
  written.push(`${relative}.age`);
}

// 1. Server snapshot(s).
const snapshotDir = path.join(serverRoot, snapshotRel);
const names = fs.existsSync(snapshotDir) ? fs.readdirSync(snapshotDir).filter((n) => n.endsWith('.sqlite')) : [];
if (names.length === 0) {
  console.error(`no server snapshot in ${snapshotRel} (is the server image the one that writes snapshots, and has it started once?)`);
  process.exit(1);
}
for (const name of names) {
  const source = path.join(snapshotDir, name);
  const copy = path.join(work, name);
  fs.copyFileSync(source, copy);
  checkIntegrity(copy);
  putSecret(copy, `server/${name}`);
  snapshots.push({ name, writtenAt: fs.statSync(source).mtime.toISOString() });
}

// 2. Issuer database: its snapshot, or else the live file copied with its WAL, checked and rewritten as one file.
const holdsIssuer = (dir) => fs.existsSync(path.join(dir, 'issuer.sqlite')) || fs.existsSync(path.join(dir, 'snapshots', 'issuer.sqlite'));
const issuerDir = holdsIssuer(issuerDirGiven) || !holdsIssuer(operatorDir) ? issuerDirGiven : operatorDir;
if (issuerDir === operatorDir) notes.push('issuer files still in the operator folder (older layout)');
const issuerSnapshot = path.join(issuerDir, 'snapshots', 'issuer.sqlite');
const issuer = path.join(issuerDir, 'issuer.sqlite');
if (fs.existsSync(issuerSnapshot)) {
  const copy = path.join(work, 'issuer.sqlite');
  fs.copyFileSync(issuerSnapshot, copy);
  checkIntegrity(copy);
  putSecret(copy, 'operator/issuer.sqlite');
  snapshots.push({ name: 'issuer.sqlite', writtenAt: fs.statSync(issuerSnapshot).mtime.toISOString() });
} else if (fs.existsSync(issuer)) {
  notes.push('no issuer snapshot, live issuer.sqlite copied');
  const dir = fs.mkdtempSync(path.join(work, 'issuer-'));
  fs.copyFileSync(issuer, path.join(dir, 'issuer.sqlite'));
  if (fs.existsSync(`${issuer}-wal`)) fs.copyFileSync(`${issuer}-wal`, path.join(dir, 'issuer.sqlite-wal'));
  checkIntegrity(path.join(dir, 'issuer.sqlite'));
  const clean = path.join(work, 'issuer.sqlite');
  const db = new DatabaseSync(path.join(dir, 'issuer.sqlite'));
  try {
    db.exec(`VACUUM INTO '${clean.replaceAll("'", "''")}'`);
  } finally {
    db.close();
  }
  checkIntegrity(clean);
  putSecret(clean, 'operator/issuer.sqlite');
} else {
  notes.push('issuer.sqlite not found (the server has not started yet)');
}

// 3. Small JSON files of the operator folder.
for (const name of ['payer-issues.json', 'contracts.json']) {
  const file = path.join(operatorDir, name);
  if (!fs.existsSync(file)) {
    notes.push(`${name} not found`);
    continue;
  }
  JSON.parse(fs.readFileSync(file, 'utf8')); // a torn or broken file stops the backup
  // The payer's journal names issuances in flight; contracts.json is public.
  if (name === 'payer-issues.json') putSecret(file, `operator/${name}`);
  else put(file, `operator/${name}`);
}

// 4. Onion services (infra/preprod/tor/torrc: /var/lib/tor/onion/<name>/): addresses and key hashes, never the keys.
// The secret key as tor writes it: a 32-byte header and the 64-byte expanded key.
const ONION_SERVICES = ['correo', 'emisor', 'direcciones'];
const onionKeys = {};
if (onionRoot === '-') {
  notes.push('no onion volume (tor has not started yet)');
} else {
  for (const name of ONION_SERVICES) {
    const dir = path.join(onionRoot, 'onion', name);
    if (!fs.existsSync(dir)) throw new Error(`onion/${name} not found in the onion volume`);
    const key = fs.readFileSync(path.join(dir, 'hs_ed25519_secret_key'));
    if (key.length !== 96) throw new Error(`onion/${name}/hs_ed25519_secret_key: ${key.length} bytes, expected 96`);
    onionKeys[name] = crypto.createHash('sha256').update(key).digest('hex');
    const hostname = fs.readFileSync(path.join(dir, 'hostname'), 'utf8');
    if (!/^[a-z2-7]{56}\.onion\n?$/.test(hostname)) throw new Error(`onion/${name}/hostname is not an onion address`);
    put(path.join(dir, 'hostname'), `onion/${name}/hostname`);
  }
  const list = path.join(work, 'secret-keys.sha256');
  fs.writeFileSync(list, ONION_SERVICES.map((name) => `${onionKeys[name]}  ${name}\n`).join(''));
  put(list, 'onion/secret-keys.sha256');
}

// 5. Checksums.
const sums = written.map((relative) => {
  const hash = crypto.createHash('sha256').update(fs.readFileSync(path.join(dst, relative))).digest('hex');
  return `${hash}  ${relative}\n`;
});
fs.writeFileSync(path.join(dst, 'SHA256SUMS'), sums.join(''));
fs.rmSync(work, { recursive: true, force: true });
process.stdout.write(`${JSON.stringify({ files: written, snapshots, notes })}\n`);
