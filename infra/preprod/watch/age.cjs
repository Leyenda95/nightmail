// Encryption of the daily backup in the age format (https://age-encryption.org/v1), with one
// X25519 recipient, using only Node's own crypto: no package to install. The files it writes open with the standard
// `age -d -i <key file>` as well as with backup-key.cjs. Keys are age's: `age1...` (public, kept next to the backups'
// settings) and `AGE-SECRET-KEY-1...` (private, never on the server PC).
//
// Format, as the age v1 specification defines it:
//   age-encryption.org/v1
//   -> X25519 <ephemeral share, base64>
//   <file key wrapped with ChaCha20-Poly1305 under HKDF(shared secret), base64>
//   --- <HMAC-SHA256 of the header above, base64>
//   <16-byte nonce><payload: 64 KiB chunks, ChaCha20-Poly1305, 11-byte counter and a last-chunk flag as nonce>
'use strict';
const crypto = require('node:crypto');

const VERSION_LINE = 'age-encryption.org/v1';
const X25519_INFO = 'age-encryption.org/v1/X25519';
const CHUNK = 64 * 1024;
const TAG = 16;

// --- Bech32 (BIP 173), as age uses it for its keys ---
const CHARSET = 'qpzry9x8gf2tvdw0s3jn54khce6mua7l';
const GENERATORS = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];

function polymod(values) {
  let chk = 1;
  for (const v of values) {
    const top = chk >>> 25;
    chk = ((chk & 0x1ffffff) << 5) ^ v;
    for (let i = 0; i < 5; i++) if ((top >>> i) & 1) chk ^= GENERATORS[i];
  }
  return chk >>> 0;
}
const hrpExpand = (hrp) => [...hrp].map((c) => c.charCodeAt(0) >> 5).concat([0], [...hrp].map((c) => c.charCodeAt(0) & 31));

function convertBits(data, from, to, pad) {
  let acc = 0;
  let bits = 0;
  const out = [];
  const max = (1 << to) - 1;
  for (const value of data) {
    acc = (acc << from) | value;
    bits += from;
    while (bits >= to) {
      bits -= to;
      out.push((acc >> bits) & max);
    }
  }
  if (pad) {
    if (bits > 0) out.push((acc << (to - bits)) & max);
  } else if (bits >= from || ((acc << (to - bits)) & max)) {
    throw new Error('bech32: bad padding');
  }
  return out;
}

function bech32Encode(hrp, bytes) {
  const data = convertBits(bytes, 8, 5, true);
  const mod = polymod(hrpExpand(hrp).concat(data, [0, 0, 0, 0, 0, 0])) ^ 1;
  const checksum = [0, 1, 2, 3, 4, 5].map((i) => (mod >>> (5 * (5 - i))) & 31);
  return `${hrp}1${data.concat(checksum).map((d) => CHARSET[d]).join('')}`;
}

/** Decodes a Bech32 string (all lowercase or all uppercase) into its human part (lowercase) and its bytes. */
function bech32Decode(text) {
  if (text !== text.toLowerCase() && text !== text.toUpperCase()) throw new Error('bech32: mixed case');
  const lower = text.toLowerCase();
  const sep = lower.lastIndexOf('1');
  if (sep < 1 || sep + 7 > lower.length) throw new Error('bech32: malformed');
  const hrp = lower.slice(0, sep);
  const data = [...lower.slice(sep + 1)].map((c) => {
    const d = CHARSET.indexOf(c);
    if (d < 0) throw new Error('bech32: bad character');
    return d;
  });
  if (polymod(hrpExpand(hrp).concat(data)) !== 1) throw new Error('bech32: bad checksum');
  return { hrp, bytes: Buffer.from(convertBits(data.slice(0, -6), 5, 8, false)) };
}

// --- X25519 keys from and to raw bytes ---
const PKCS8_X25519 = Buffer.from('302e020100300506032b656e04220420', 'hex');
const SPKI_X25519 = Buffer.from('302a300506032b656e032100', 'hex');
const privateKey = (raw) => crypto.createPrivateKey({ key: Buffer.concat([PKCS8_X25519, raw]), format: 'der', type: 'pkcs8' });
const publicKey = (raw) => crypto.createPublicKey({ key: Buffer.concat([SPKI_X25519, raw]), format: 'der', type: 'spki' });
const rawPublic = (key) => key.export({ format: 'der', type: 'spki' }).subarray(SPKI_X25519.length);

function sharedSecret(secretRaw, publicRaw) {
  const shared = crypto.diffieHellman({ privateKey: privateKey(secretRaw), publicKey: publicKey(publicRaw) });
  if (shared.every((b) => b === 0)) throw new Error('age: low-order X25519 key');
  return shared;
}

/** A new key pair: `{ secret: 'AGE-SECRET-KEY-1...', recipient: 'age1...' }`. */
function generateIdentity() {
  const secretRaw = crypto.randomBytes(32);
  const recipientRaw = rawPublic(crypto.createPublicKey(privateKey(secretRaw)));
  return { secret: bech32Encode('age-secret-key-', secretRaw).toUpperCase(), recipient: bech32Encode('age', recipientRaw) };
}

function parseRecipient(text) {
  const { hrp, bytes } = bech32Decode(String(text).trim());
  if (hrp !== 'age' || bytes.length !== 32) throw new Error('not an age X25519 public key (age1...)');
  return bytes;
}

/** The secret key in a key file: the first `AGE-SECRET-KEY-1...` line (age-keygen's files have comments too). */
function parseIdentity(text) {
  const line = String(text).split(/\r?\n/).map((l) => l.trim()).find((l) => l.startsWith('AGE-SECRET-KEY-1'));
  if (!line) throw new Error('no AGE-SECRET-KEY-1... line in the key file');
  const { hrp, bytes } = bech32Decode(line);
  if (hrp !== 'age-secret-key-' || bytes.length !== 32) throw new Error('not an age X25519 secret key');
  return bytes;
}

/** The recipient (age1...) of a secret key. */
function recipientOf(identityText) {
  return bech32Encode('age', rawPublic(crypto.createPublicKey(privateKey(parseIdentity(identityText)))));
}

// --- Primitives ---
const b64 = (bytes) => Buffer.from(bytes).toString('base64').replace(/=+$/, '');
function unb64(text) {
  if (!/^[A-Za-z0-9+/]*$/.test(text) || text.length % 4 === 1) throw new Error('age: bad base64');
  const bytes = Buffer.from(text, 'base64');
  if (b64(bytes) !== text) throw new Error('age: non-canonical base64');
  return bytes;
}
const hkdf = (ikm, salt, info) => Buffer.from(crypto.hkdfSync('sha256', ikm, salt, info, 32));

function seal(key, nonce, plaintext) {
  const cipher = crypto.createCipheriv('chacha20-poly1305', key, nonce, { authTagLength: TAG });
  return Buffer.concat([cipher.update(plaintext), cipher.final(), cipher.getAuthTag()]);
}
function open(key, nonce, sealed) {
  if (sealed.length < TAG) throw new Error('age: truncated');
  const decipher = crypto.createDecipheriv('chacha20-poly1305', key, nonce, { authTagLength: TAG });
  decipher.setAuthTag(sealed.subarray(sealed.length - TAG));
  return Buffer.concat([decipher.update(sealed.subarray(0, sealed.length - TAG)), decipher.final()]);
}
function chunkNonce(counter, last) {
  const nonce = Buffer.alloc(12);
  nonce.writeUIntBE(counter, 5, 6); // the counter's top bytes stay 0: no backup reaches 2^48 chunks
  nonce[11] = last ? 1 : 0;
  return nonce;
}

/** Encrypts `plaintext` (a Buffer) to one recipient (age1...). Returns the whole age file. */
function encrypt(plaintext, recipient) {
  const recipientRaw = parseRecipient(recipient);
  const fileKey = crypto.randomBytes(16);
  const ephemeralRaw = crypto.randomBytes(32);
  const share = rawPublic(crypto.createPublicKey(privateKey(ephemeralRaw)));
  const wrapKey = hkdf(sharedSecret(ephemeralRaw, recipientRaw), Buffer.concat([share, recipientRaw]), X25519_INFO);
  const body = b64(seal(wrapKey, Buffer.alloc(12), fileKey)); // 43 characters: one line, shorter than 64
  const header = `${VERSION_LINE}\n-> X25519 ${b64(share)}\n${body}\n---`;
  const mac = crypto.createHmac('sha256', hkdf(fileKey, Buffer.alloc(0), 'header')).update(header).digest();
  const nonce = crypto.randomBytes(16);
  const payloadKey = hkdf(fileKey, nonce, 'payload');
  const chunks = [];
  const count = Math.max(1, Math.ceil(plaintext.length / CHUNK));
  for (let i = 0; i < count; i++) {
    chunks.push(seal(payloadKey, chunkNonce(i, i === count - 1), plaintext.subarray(i * CHUNK, (i + 1) * CHUNK)));
  }
  return Buffer.concat([Buffer.from(`${header} ${b64(mac)}\n`), nonce, ...chunks]);
}

/**
 * Encrypts the file `source` into `target` (created, never overwritten) chunk by chunk, so a large database never
 * has to fit in memory. The same bytes as `encrypt` would give for its content.
 */
function encryptFile(source, target, recipient) {
  const fs = require('node:fs');
  const recipientRaw = parseRecipient(recipient);
  const fileKey = crypto.randomBytes(16);
  const ephemeralRaw = crypto.randomBytes(32);
  const share = rawPublic(crypto.createPublicKey(privateKey(ephemeralRaw)));
  const wrapKey = hkdf(sharedSecret(ephemeralRaw, recipientRaw), Buffer.concat([share, recipientRaw]), X25519_INFO);
  const header = `${VERSION_LINE}\n-> X25519 ${b64(share)}\n${b64(seal(wrapKey, Buffer.alloc(12), fileKey))}\n---`;
  const mac = crypto.createHmac('sha256', hkdf(fileKey, Buffer.alloc(0), 'header')).update(header).digest();
  const nonce = crypto.randomBytes(16);
  const payloadKey = hkdf(fileKey, nonce, 'payload');
  const input = fs.openSync(source, 'r');
  const output = fs.openSync(target, 'wx', 0o600);
  try {
    const size = fs.fstatSync(input).size;
    const count = Math.max(1, Math.ceil(size / CHUNK));
    fs.writeSync(output, Buffer.concat([Buffer.from(`${header} ${b64(mac)}\n`), nonce]));
    const buffer = Buffer.alloc(CHUNK);
    for (let i = 0; i < count; i++) {
      const want = Math.min(CHUNK, size - i * CHUNK);
      let got = 0;
      while (got < want) {
        const n = fs.readSync(input, buffer, got, want - got, i * CHUNK + got);
        if (n === 0) throw new Error(`${source} shrank while it was encrypted`);
        got += n;
      }
      fs.writeSync(output, seal(payloadKey, chunkNonce(i, i === count - 1), buffer.subarray(0, want)));
    }
    fs.fsyncSync(output);
  } finally {
    fs.closeSync(input);
    fs.closeSync(output);
  }
}

/** Decrypts an age file made for the X25519 secret key in `identityText`. Throws if it is not, or was changed. */
function decrypt(file, identityText) {
  const secretRaw = parseIdentity(identityText);
  const recipientRaw = rawPublic(crypto.createPublicKey(privateKey(secretRaw)));
  const end = file.indexOf('\n--- ');
  if (end < 0) throw new Error('age: no header');
  const lineEnd = file.indexOf('\n', end + 1);
  if (lineEnd < 0) throw new Error('age: truncated header');
  const headerText = file.subarray(0, end + 4).toString('latin1');
  const mac = unb64(file.subarray(end + 5, lineEnd).toString('latin1'));
  const lines = headerText.split('\n');
  if (lines[0] !== VERSION_LINE) throw new Error('age: not an age v1 file');
  let fileKey;
  for (let i = 1; i < lines.length - 1; i++) {
    if (!lines[i].startsWith('-> ')) throw new Error('age: malformed header');
    const args = lines[i].slice(3).split(' ');
    const bodyLines = [];
    while (++i < lines.length - 1) {
      bodyLines.push(lines[i]);
      if (lines[i].length < 64) break;
    }
    if (fileKey || args[0] !== 'X25519' || args.length !== 2) continue;
    const share = unb64(args[1]);
    if (share.length !== 32) throw new Error('age: bad X25519 share');
    const wrapKey = hkdf(sharedSecret(secretRaw, share), Buffer.concat([share, recipientRaw]), X25519_INFO);
    try {
      fileKey = open(wrapKey, Buffer.alloc(12), unb64(bodyLines.join('')));
    } catch {
      // another recipient's stanza
    }
  }
  if (!fileKey || fileKey.length !== 16) throw new Error('age: this key cannot open the file');
  const expected = crypto.createHmac('sha256', hkdf(fileKey, Buffer.alloc(0), 'header')).update(headerText).digest();
  if (mac.length !== 32 || !crypto.timingSafeEqual(mac, expected)) throw new Error('age: the header was changed');
  const nonce = file.subarray(lineEnd + 1, lineEnd + 17);
  if (nonce.length !== 16) throw new Error('age: truncated');
  const payloadKey = hkdf(fileKey, nonce, 'payload');
  const payload = file.subarray(lineEnd + 17);
  const sealedChunk = CHUNK + TAG;
  const count = Math.max(1, Math.ceil(payload.length / sealedChunk));
  const out = [];
  for (let i = 0; i < count; i++) {
    const piece = payload.subarray(i * sealedChunk, (i + 1) * sealedChunk);
    const plain = open(payloadKey, chunkNonce(i, i === count - 1), piece);
    if (i === count - 1 && plain.length === 0 && i > 0) throw new Error('age: empty last chunk');
    out.push(plain);
  }
  return Buffer.concat(out);
}

module.exports = { bech32Decode, bech32Encode, decrypt, encrypt, encryptFile, generateIdentity, parseRecipient, recipientOf };
