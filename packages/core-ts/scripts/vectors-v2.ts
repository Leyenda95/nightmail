// Envelopes of version 2 sealed by this package, for the app's Rust core to open.
//   node scripts/vectors-v2.ts   → writes packages/test-vectors/crypto/mailbox-v2-ts.json
// Unlike the other generators this one cannot be replayed byte for byte: OpenSSL draws the ML-KEM
// randomness itself, so every run seals different envelopes. The tests of both sides only read the
// stored file (they open `open` and reject `openFailures`). The spec is in that folder's README, §5.
import { createHash, createPublicKey, encapsulate } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { concatBytes, fromHex, toHex, uintBE } from '../src/bytes.ts';
import { x25519PublicKey } from '../src/keys.ts';
import {
  ENVELOPE_V2_OVERHEAD, ENVELOPE_V2_STAMP_KEY_OFFSET, envelopeLengthForV2, kemKeyHash, kemPublicKey, sealMailboxV2,
  sealMailboxV2With, sealPaddedV2,
} from '../src/mailbox-v2.ts';
import { MLKEM_PUBLIC_KEY_LENGTH, xwingCombine, xwingEncapsulate } from '../src/xwing.ts';
import { X25519_LOW_ORDER } from '../test/fixtures.ts';

const VECTORS_DIR = new URL('../../test-vectors/crypto/', import.meta.url);
export const MAILBOX_V2_VECTORS_FILE = fileURLToPath(new URL('mailbox-v2.json', VECTORS_DIR));
export const MAILBOX_V2_TS_VECTORS_FILE = fileURLToPath(new URL('mailbox-v2-ts.json', VECTORS_DIR));
export const KEM_KEY_VECTORS_FILE = fileURLToPath(new URL('kem-key.json', VECTORS_DIR));
export const XWING_VECTORS_FILE = fileURLToPath(new URL('xwing.json', VECTORS_DIR));
export const HPKE_VECTORS_FILE = fileURLToPath(new URL('hpke.json', VECTORS_DIR));
export const KEYS_VECTORS_FILE = fileURLToPath(new URL('keys.json', VECTORS_DIR));

const utf8 = (text: string) => new TextEncoder().encode(text);
const fixed = (label: string) => Uint8Array.from(createHash('sha256').update(`nightmail:test-vectors:${label}`).digest());

/** Filler message: byte `i` is `i mod 251`. */
export const patternBytes = (length: number) => Uint8Array.from({ length }, (_, i) => i % 251);

const MLKEM_SPKI_HEADER = Buffer.from('308204b2300b0609608648016503040402038204a100', 'hex');

function computeVectors() {
  const seed = fixed('mailbox-v2 recipient seed');
  const addrKey = fixed('mailbox-v2 recipient addrKey');
  const publicKey = kemPublicKey(seed);
  const stampSecret = fixed('mailbox-v2 stamp secret');

  const open = [
    { name: 'empty', plaintext: new Uint8Array(0) },
    { name: 'text', plaintext: utf8('hola, buzón poscuántico') },
    { name: 'largest in the smallest envelope', plaintext: patternBytes(2984) },
    { name: 'smallest in the second envelope', plaintext: patternBytes(2985) },
    { name: 'largest in the second envelope', plaintext: patternBytes(7080) },
  ].map(({ name, plaintext }) => {
    const envelope = sealMailboxV2(addrKey, publicKey, plaintext);
    if (envelope.length !== envelopeLengthForV2(plaintext.length)) throw new Error('unexpected envelope length');
    return { name, plaintext: toHex(plaintext), envelope: toHex(envelope) };
  });
  const stamped = sealMailboxV2With(addrKey, publicKey, utf8('stamped'), stampSecret);
  open.push({ name: 'with the key of a send stamp', plaintext: toHex(utf8('stamped')), envelope: toHex(stamped) });

  // An envelope anyone can build around a low-order ephemeral X25519 key: the X25519 secret is then all
  // zeros whatever the recipient's key, so the commitment and the tag are right for a reader that
  // accepts such a key. Only the refusal of non-contributory keys stops it.
  const pkM = publicKey.subarray(0, MLKEM_PUBLIC_KEY_LENGTH);
  const pkX = publicKey.subarray(MLKEM_PUBLIC_KEY_LENGTH);
  const paddedLength = envelopeLengthForV2(0) - ENVELOPE_V2_OVERHEAD;
  const padded = (text: string) => concatBytes(uintBE(text.length, 4), utf8(text), new Uint8Array(paddedLength - 4 - text.length));
  const openFailures = X25519_LOW_ORDER.map((point) => {
    const ctX = fromHex(point);
    const mlkem = createPublicKey({ key: Buffer.concat([MLKEM_SPKI_HEADER, pkM]), format: 'der', type: 'spki' });
    const { sharedKey: ssM, ciphertext: ctM } = encapsulate(mlkem);
    const sharedSecret = xwingCombine(ssM, new Uint8Array(32), ctX, pkX);
    const envelope = sealPaddedV2(addrKey, { sharedSecret, ciphertext: concatBytes(ctM, ctX) }, padded('forged'));
    return { name: `low-order ephemeral X25519 key ${point}`, envelope: toHex(envelope) };
  });
  const beyond = concatBytes(uintBE(paddedLength - 3, 4), new Uint8Array(paddedLength - 4));
  openFailures.push({
    name: 'length prefix beyond the padded message',
    envelope: toHex(sealPaddedV2(addrKey, xwingEncapsulate(publicKey), beyond)),
  });

  return {
    description: 'NightMail mailbox envelope, version 2, sealed by packages/core-ts (node scripts/vectors-v2.ts) with OpenSSL\'s ML-KEM. The app\'s Rust core must open `open` and reject `openFailures`. Not reproducible: the ML-KEM randomness is OpenSSL\'s, so a new run writes other envelopes. The specification is in README.md §5. Lowercase hex without 0x.',
    recipient: { seed: toHex(seed), addrKey: toHex(addrKey), publicKey: toHex(publicKey), keyHash: toHex(kemKeyHash(publicKey)) },
    stamp: { stampSecret: toHex(stampSecret), stampKey: toHex(x25519PublicKey(stampSecret)), stampKeyOffset: ENVELOPE_V2_STAMP_KEY_OFFSET },
    open,
    openFailures,
  };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  writeFileSync(MAILBOX_V2_TS_VECTORS_FILE, `${JSON.stringify(computeVectors(), null, 2)}\n`);
  console.log(`written ${MAILBOX_V2_TS_VECTORS_FILE}`);
}
