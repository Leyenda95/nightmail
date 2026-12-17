// Mailbox encryption, version 2, the only one written or read: mail is sealed to the address's X-Wing key (ML-KEM-768 + X25519).
// Envelope, spec in packages/test-vectors/crypto/README.md §5. Its total lengths are the ones
// the withdrawn version 1 had (62 bytes plus a power of 2 between 4 KiB and 32 MiB):
//
//   version (1) = 0x02 ‖ suite (1) = 0x01 ‖ ct_M (1088) ‖ ct_X (32) ‖ commitment (32) ‖ ciphertext ‖ tag (16)
//   (ss, ct_M ‖ ct_X) = X-Wing.Encapsulate(recipient key)
//   (key, nonce, exporter) = HPKE KeySchedule(base, ss, info = "nightmail:mailbox:v2" ‖ addrKey)
//   commitment = HPKE Export("nightmail:mailbox:v2:commit", 32)
//   ciphertext ‖ tag = ChaCha20-Poly1305(key, nonce, AAD = version ‖ suite, padded message)
//
// `ct_X` is the ephemeral X25519 public key: the key a send stamp is proved for. The address
// publishes SHA-256("nightmail:kem-key:v1" ‖ suite ‖ key) as its `encPk`; the key itself travels
// apart and is checked against that hash.
import { createCipheriv, createDecipheriv, createHash, timingSafeEqual } from 'node:crypto';
import { concatBytes, readUint32BE, uintBE, withWiped } from './bytes.ts';
import { HPKE_KEM_XWING, hpkeKeySchedule } from './hpke.ts';
import type { HpkeSchedule } from './hpke.ts';
import { KEY_LENGTH } from './keys.ts';
import { BUCKETS, LENGTH_PREFIX_BYTES, MAX_BUCKET, MIN_BUCKET } from './padding.ts';
import {
  MLKEM_CIPHERTEXT_LENGTH, XWING_CIPHERTEXT_LENGTH, XWING_PUBLIC_KEY_LENGTH, XWING_SEED_LENGTH, isUsableXWingPublicKey,
  xwingDecapsulate, xwingEncapsulate, xwingPublicKey,
} from './xwing.ts';
import type { XWingEncapsulation } from './xwing.ts';

export const MAILBOX_V2_DOMAIN = 'nightmail:mailbox:v2';
export const MAILBOX_V2_COMMIT_DOMAIN = 'nightmail:mailbox:v2:commit';
export const KEM_KEY_HASH_DOMAIN = 'nightmail:kem-key:v1';
export const ENVELOPE_V2_VERSION = 0x02;
export const ENVELOPE_V2_SUITE = 0x01;
export const KEM_PUBLIC_KEY_LENGTH = XWING_PUBLIC_KEY_LENGTH;
export const KEM_SEED_LENGTH = XWING_SEED_LENGTH;
export const KEM_KEY_HASH_LENGTH = 32;
export const COMMITMENT_LENGTH = 32;
const TAG_LENGTH = 16;
const NONCE_LENGTH = 12;
const ADDR_KEY_LENGTH = 32;

const ENC_START = 2;
/** Where the ephemeral X25519 public key sits: the key a send stamp is proved for. */
export const ENVELOPE_V2_STAMP_KEY_OFFSET = ENC_START + MLKEM_CIPHERTEXT_LENGTH;
const COMMITMENT_START = ENC_START + XWING_CIPHERTEXT_LENGTH;
const CIPHERTEXT_START = COMMITMENT_START + COMMITMENT_LENGTH;
/** Header, KEM ciphertext, commitment and tag: every byte that is not padded message. */
export const ENVELOPE_V2_OVERHEAD = CIPHERTEXT_START + TAG_LENGTH;
/** Total envelope length minus its bucket. */
export const ENVELOPE_LENGTH_OVER_BUCKET = 62;
/** Largest envelope that will be opened; readers check it before allocating memory. */
export const MAX_ENVELOPE_LENGTH = ENVELOPE_LENGTH_OVER_BUCKET + MAX_BUCKET;
/** What the envelope takes from each bucket. */
const BUCKET_COST = ENVELOPE_V2_OVERHEAD - ENVELOPE_LENGTH_OVER_BUCKET;
/** Largest message that fits in the last bucket. */
export const MAX_PLAINTEXT_LENGTH_V2 = MAX_BUCKET - BUCKET_COST - LENGTH_PREFIX_BYTES;

const CIPHER = 'chacha20-poly1305';
const HEADER = Uint8Array.of(ENVELOPE_V2_VERSION, ENVELOPE_V2_SUITE);
const ascii = (text: string) => new TextEncoder().encode(text);
const DOMAIN_BYTES = ascii(MAILBOX_V2_DOMAIN);
const COMMIT_BYTES = ascii(MAILBOX_V2_COMMIT_DOMAIN);
const KEY_HASH_BYTES = ascii(KEM_KEY_HASH_DOMAIN);

const MESSAGES = {
  'invalid-key': 'invalid key',
  'too-large': 'message too large',
  'invalid-envelope': 'invalid envelope',
};

export type MailboxErrorCode = keyof typeof MESSAGES;

/**
 * The only mailbox crypto error. When opening, every envelope failure (version, ephemeral key,
 * commitment, tag, padding) yields `invalid-envelope` with the same message and no cause, so it never
 * reveals which step failed.
 */
export class MailboxCryptoError extends Error {
  readonly code: MailboxErrorCode;

  constructor(code: MailboxErrorCode) {
    super(MESSAGES[code]);
    this.name = 'MailboxCryptoError';
    this.code = code;
  }
}

/**
 * Can mail be sealed to this X-Wing public key? 1216 bytes, a well-formed ML-KEM-768 key and a
 * canonical X25519 key that is not of low order. `sealMailboxV2` throws `invalid-key` for exactly
 * the keys this rejects.
 */
export function isUsableKemPublicKey(publicKey: Uint8Array): boolean {
  return isUsableXWingPublicKey(publicKey);
}

/**
 * The 32 bytes an address publishes as `encPk`: SHA-256(domain ‖ suite ‖ public key). A key is
 * that address's only if this equals the registry's `encPk`. Throws `invalid-key` for anything
 * that is not 1216 bytes.
 */
export function kemKeyHash(publicKey: Uint8Array): Uint8Array {
  if (!(publicKey instanceof Uint8Array) || publicKey.length !== KEM_PUBLIC_KEY_LENGTH) {
    throw new MailboxCryptoError('invalid-key');
  }
  const hash = createHash('sha256').update(KEY_HASH_BYTES).update(Uint8Array.of(ENVELOPE_V2_SUITE)).update(publicKey);
  return Uint8Array.from(hash.digest());
}

/** The X-Wing public key of an address's 32-byte seed. The server holds no seed: tests and scripts. */
export function kemPublicKey(seed: Uint8Array): Uint8Array {
  try {
    return xwingPublicKey(seed);
  } catch {
    throw new MailboxCryptoError('invalid-key');
  }
}

/** Bucket (total envelope length minus 62) for a message of `plaintextLength` bytes. */
export function bucketForV2(plaintextLength: number): number {
  if (!Number.isSafeInteger(plaintextLength) || plaintextLength < 0 || plaintextLength > MAX_PLAINTEXT_LENGTH_V2) {
    throw new RangeError('message length out of range');
  }
  let bucket = MIN_BUCKET;
  while (bucket < plaintextLength + LENGTH_PREFIX_BYTES + BUCKET_COST) bucket *= 2;
  return bucket;
}

/** Total envelope length for a message of `plaintextLength` bytes. */
export function envelopeLengthForV2(plaintextLength: number): number {
  return ENVELOPE_LENGTH_OVER_BUCKET + bucketForV2(plaintextLength);
}

/** Bucket of a stored envelope (its total length minus 62), the only size information ever exposed. */
export function bucketOfEnvelope(envelopeLength: number): number {
  const bucket = envelopeLength - ENVELOPE_LENGTH_OVER_BUCKET;
  if (!BUCKETS.includes(bucket)) throw new RangeError('envelope length outside the bucket table');
  return bucket;
}

const isEnvelopeLength = (length: number) => BUCKETS.includes(length - ENVELOPE_LENGTH_OVER_BUCKET);

/** Does it have the header of version 2 and a length of the table? What a server can check of an envelope. */
export function isEnvelopeV2(envelope: Uint8Array): boolean {
  return isEnvelopeLength(envelope.length) && envelope[0] === ENVELOPE_V2_VERSION && envelope[1] === ENVELOPE_V2_SUITE;
}

/** The ephemeral X25519 public key of a version 2 envelope (a copy), or `null` if it is not one. */
export function stampKeyOfEnvelopeV2(envelope: Uint8Array): Uint8Array | null {
  if (!isEnvelopeV2(envelope)) return null;
  return Uint8Array.from(envelope.subarray(ENVELOPE_V2_STAMP_KEY_OFFSET, ENVELOPE_V2_STAMP_KEY_OFFSET + KEY_LENGTH));
}

/** `u32be(len) ‖ message ‖ zeros` up to the bucket minus what the envelope takes from it. */
function padV2(plaintext: Uint8Array): Uint8Array {
  const padded = new Uint8Array(bucketForV2(plaintext.length) - BUCKET_COST);
  padded.set(uintBE(plaintext.length, LENGTH_PREFIX_BYTES));
  padded.set(plaintext, LENGTH_PREFIX_BYTES);
  return padded;
}

function requireAddrKey(addrKey: Uint8Array): void {
  if (!(addrKey instanceof Uint8Array) || addrKey.length !== ADDR_KEY_LENGTH) throw new TypeError('addrKey must be 32 bytes');
}

/** HPKE's schedule for an envelope to `addrKey`, with the commitment. The caller wipes the secrets. */
export function mailboxV2Schedule(sharedSecret: Uint8Array, addrKey: Uint8Array): HpkeSchedule & { commitment: Uint8Array } {
  const schedule = hpkeKeySchedule(HPKE_KEM_XWING, sharedSecret, concatBytes(DOMAIN_BYTES, addrKey));
  return { ...schedule, commitment: schedule.exportSecret(COMMIT_BYTES, COMMITMENT_LENGTH) };
}

/**
 * Builds the envelope around an encapsulation already made, wiping its shared secret and `padded`
 * (a plaintext copy). Outside tests and vectors, always go through `sealMailboxV2`.
 */
export function sealPaddedV2(addrKey: Uint8Array, encapsulation: XWingEncapsulation, padded: Uint8Array): Uint8Array {
  const { sharedSecret, ciphertext: enc } = encapsulation;
  return withWiped(padded, () => withWiped(sharedSecret, () => {
    requireAddrKey(addrKey);
    if (enc.length !== XWING_CIPHERTEXT_LENGTH) throw new RangeError('the KEM ciphertext must be 1120 bytes');
    const { key, baseNonce, exporterSecret, commitment } = mailboxV2Schedule(sharedSecret, addrKey);
    exporterSecret.fill(0);
    const cipher = withWiped(key, () => createCipheriv(CIPHER, key, baseNonce, { authTagLength: TAG_LENGTH }));
    cipher.setAAD(HEADER, { plaintextLength: padded.length });
    const ciphertext = cipher.update(padded);
    cipher.final();
    return concatBytes(HEADER, enc, commitment, ciphertext, cipher.getAuthTag());
  }));
}

/**
 * `sealMailboxV2` with a given X25519 ephemeral secret: the key of a send stamp, or a fixed one in
 * tests. It must never seal two envelopes. The ML-KEM half is always freshly random.
 */
export function sealMailboxV2With(
  addrKey: Uint8Array, recipientPublicKey: Uint8Array, plaintext: Uint8Array, ephemeralSecretKey?: Uint8Array,
): Uint8Array {
  // A string or array also has `length` and would silently be "encrypted" as zeros.
  if (!(plaintext instanceof Uint8Array)) throw new TypeError('the message must be a Uint8Array');
  requireAddrKey(addrKey);
  if (plaintext.length > MAX_PLAINTEXT_LENGTH_V2) throw new MailboxCryptoError('too-large');
  let encapsulation: XWingEncapsulation;
  try {
    encapsulation = xwingEncapsulate(recipientPublicKey, ephemeralSecretKey);
  } catch {
    throw new MailboxCryptoError('invalid-key');
  }
  return sealPaddedV2(addrKey, encapsulation, padV2(plaintext));
}

/**
 * Encrypts `plaintext` to the address `addrKey`, whose X-Wing public key is `recipientPublicKey`,
 * with fresh randomness. The caller has already checked the key against the address's `encPk`
 * (`kemKeyHash`). Throws `MailboxCryptoError` `invalid-key` (a key `isUsableKemPublicKey` rejects)
 * or `too-large` (over `MAX_PLAINTEXT_LENGTH_V2` bytes), and `TypeError` if the message is not a
 * `Uint8Array` or `addrKey` is not 32 bytes.
 */
export function sealMailboxV2(addrKey: Uint8Array, recipientPublicKey: Uint8Array, plaintext: Uint8Array): Uint8Array {
  return sealMailboxV2With(addrKey, recipientPublicKey, plaintext);
}

function decryptV2(seed: Uint8Array, addrKey: Uint8Array, envelope: Uint8Array): Uint8Array | null {
  if (!isEnvelopeV2(envelope)) return null;
  const sharedSecret = xwingDecapsulate(seed, envelope.subarray(ENC_START, COMMITMENT_START));
  const { key, baseNonce, exporterSecret, commitment } = withWiped(sharedSecret, () => mailboxV2Schedule(sharedSecret, addrKey));
  exporterSecret.fill(0);
  return withWiped(key, () => {
    // The key commitment first, in constant time: nothing is decrypted under a key that is not the sender's.
    if (!timingSafeEqual(commitment, envelope.subarray(COMMITMENT_START, CIPHERTEXT_START))) return null;
    const tagStart = envelope.length - TAG_LENGTH;
    const decipher = createDecipheriv(CIPHER, key, baseNonce, { authTagLength: TAG_LENGTH });
    decipher.setAAD(HEADER, { plaintextLength: tagStart - CIPHERTEXT_START });
    decipher.setAuthTag(envelope.subarray(tagStart));
    const padded = decipher.update(envelope.subarray(CIPHERTEXT_START, tagStart));
    try {
      decipher.final(); // checks the tag; without it `padded` is unauthenticated
    } catch (error) {
      padded.fill(0);
      throw error;
    }
    return padded;
  });
}

/** Copies the message into its own Uint8Array and wipes the padded buffer. */
function takeMessage(padded: Uint8Array): Uint8Array | null {
  return withWiped(padded, () => {
    if (padded.length < LENGTH_PREFIX_BYTES) return null;
    const length = readUint32BE(padded);
    if (length > padded.length - LENGTH_PREFIX_BYTES) return null;
    // `Uint8Array.from`, not `slice`: on a Buffer `slice` is a view, and the padded buffer is wiped.
    return Uint8Array.from(padded.subarray(LENGTH_PREFIX_BYTES, LENGTH_PREFIX_BYTES + length));
  });
}

/**
 * Opens an envelope sent to `addrKey` with that address's X-Wing seed. Any envelope failure throws
 * the same `MailboxCryptoError` (`invalid-envelope`); a seed or an `addrKey` of the wrong length is
 * a usage error (`invalid-key`). The app uses the Rust core for this; this version serves tests
 * and demo scripts.
 */
export function openMailboxV2(seed: Uint8Array, addrKey: Uint8Array, envelope: Uint8Array): Uint8Array {
  const usable = (bytes: Uint8Array, length: number) => bytes instanceof Uint8Array && bytes.length === length;
  if (!usable(seed, KEM_SEED_LENGTH) || !usable(addrKey, ADDR_KEY_LENGTH)) throw new MailboxCryptoError('invalid-key');
  let plaintext: Uint8Array | null = null;
  try {
    const padded = decryptV2(seed, addrKey, envelope);
    if (padded) plaintext = takeMessage(padded);
  } catch {
    // Same error for every failure.
  }
  if (plaintext === null) throw new MailboxCryptoError('invalid-envelope');
  return plaintext;
}
