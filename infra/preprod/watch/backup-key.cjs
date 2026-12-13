// The backup key (README, "Backup key"). Plain Node, nothing to install; on the server PC it runs
// inside the backend image (the README gives the docker command). The files are age's, so the standard `age` and
// `age-keygen` work as well.
//
//   node backup-key.cjs new <key file>                          new key: writes the secret key file (refuses to
//                                                                overwrite) and prints the public key (age1...)
//   node backup-key.cjs public <key file>                       prints the public key of a key file
//   node backup-key.cjs open <key file> <backup day> <output>   checks a day's SHA256SUMS, then writes the day into
//                                                                <output> (a new folder) with every .age file opened,
//                                                                and a SHA256SUMS of the opened files
//
// The secret key must stay off the server PC (a USB key, another PC): with it and a backup, the copies of
// the last days open.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const age = require('./age.cjs');

const sha256 = (file) => crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');

function newKey(file) {
  const { secret, recipient } = age.generateIdentity();
  fs.writeFileSync(file, `# created: ${new Date().toISOString()}\n# public key: ${recipient}\n${secret}\n`, { flag: 'wx', mode: 0o600 });
  return recipient;
}

function readSums(dir) {
  const list = fs.readFileSync(path.join(dir, 'SHA256SUMS'), 'utf8').split('\n').filter((l) => l.trim() !== '');
  return list.map((line) => {
    const m = /^([0-9a-f]{64}) {2}(.+)$/.exec(line);
    if (!m || m[2].split('/').includes('..') || path.isAbsolute(m[2])) throw new Error(`SHA256SUMS: bad line: ${line}`);
    return { hash: m[1], name: m[2] };
  });
}

/** Opens one backup day into `output` (which must not exist). Returns the files written. */
function openDay(keyFile, day, output) {
  const identity = fs.readFileSync(keyFile, 'utf8');
  const sums = readSums(day);
  for (const { hash, name } of sums) {
    if (sha256(path.join(day, name)) !== hash) throw new Error(`${name}: does not match SHA256SUMS (a damaged copy: choose another day)`);
  }
  fs.mkdirSync(output); // fails if it exists: nothing is overwritten
  const written = [];
  for (const { name } of sums) {
    const plain = name.endsWith('.age') ? name.slice(0, -4) : name;
    const to = path.join(output, plain);
    fs.mkdirSync(path.dirname(to), { recursive: true });
    const from = path.join(day, name);
    const content = name.endsWith('.age') ? age.decrypt(fs.readFileSync(from), identity) : fs.readFileSync(from);
    fs.writeFileSync(to, content, { flag: 'wx', mode: 0o600 });
    written.push(plain);
  }
  fs.writeFileSync(path.join(output, 'SHA256SUMS'), written.map((n) => `${sha256(path.join(output, n))}  ${n}\n`).join(''));
  return written;
}

module.exports = { newKey, openDay };

if (require.main === module) {
  const [command, ...args] = process.argv.slice(2);
  try {
    if (command === 'new' && args.length === 1) {
      console.log(newKey(args[0]));
    } else if (command === 'public' && args.length === 1) {
      console.log(age.recipientOf(fs.readFileSync(args[0], 'utf8')));
    } else if (command === 'open' && args.length === 3) {
      for (const name of openDay(args[0], args[1], args[2])) console.log(name);
    } else {
      console.error('usage: node backup-key.cjs new <key file> | public <key file> | open <key file> <backup day> <output>');
      process.exit(2);
    }
  } catch (error) {
    console.error(error && error.message ? error.message : String(error));
    process.exit(1);
  }
}
