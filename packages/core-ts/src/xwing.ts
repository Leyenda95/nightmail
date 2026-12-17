// X-Wing, the hybrid KEM of the version 2 envelope: ML-KEM-768 + X25519 combined with SHA3-256
// (draft-connolly-cfrg-xwing-kem-11). Written over `node:crypto` (OpenSSL's ML-KEM, X25519, SHA-3):
// the combiner is a few lines and there is no new dependency. Checked against the draft's own
// vectors (packages/test-vectors/crypto/xwing.json) and against the app's Rust core, which uses an
// unrelated implementation.
//
//   public key  (1216) = ML-KEM-768 encapsulation key (1184) ‖ X25519 public key (32)
//   ciphertext  (1120) = ML-KEM-768 ciphertext (1088) ‖ ephemeral X25519 public key (32)
//   private key   (32) = a seed; SHAKE256(seed, 96) = ML-KEM seed d ‖ z (64) ‖ X25519 secret (32)
//   shared secret (32) = SHA3-256(ss_M ‖ ss_X ‖ ct_X ‖ pk_X ‖ "\.//^\")
//
// OpenSSL cannot be handed the randomness of an ML-KEM encapsulation, so the draft's encapsulation
// vectors are checked by decapsulating; the X25519 half can be given (it is the key of a send stamp).
import {
  createHash, createPrivateKey, createPublicKey, decapsulate, diffieHellman, encapsulate, randomBytes,
} from 'node:crypto';
import type { KeyObject } from 'node:crypto';
import { concatBytes, isAllZero, withWiped } from './bytes.ts';
import { KEY_LENGTH, isCanonicalX25519PublicKey, privateKeyObject, publicKeyObject, x25519PublicKey } from './keys.ts';

export const MLKEM_PUBLIC_KEY_LENGTH = 1184;
export const MLKEM_CIPHERTEXT_LENGTH = 1088;
export const XWING_SEED_LENGTH = 32;
export const XWING_PUBLIC_KEY_LENGTH = MLKEM_PUBLIC_KEY_LENGTH + KEY_LENGTH;
export const XWING_CIPHERTEXT_LENGTH = MLKEM_CIPHERTEXT_LENGTH + KEY_LENGTH;

// "\.//^\"
const XWING_LABEL = Uint8Array.of(0x5c, 0x2e, 0x2f, 0x2f, 0x5e, 0x5c);
// DER around a raw ML-KEM-768 key (OID 2.16.840.1.101.3.4.4.2): SubjectPublicKeyInfo, and the
// PKCS#8 form that carries only the 64-byte seed.
const MLKEM_SPKI_HEADER = Buffer.from('308204b2300b0609608648016503040402038204a100', 'hex');
const MLKEM_SEED_PKCS8_HEADER = Buffer.from('3054020100300b060960864801650304040204428040', 'hex');
const MLKEM_Q = 3329;
// Any secret key detects a low-order point: with one, the shared secret is always zero.
const PROBE_SECRET_KEY = new Uint8Array(KEY_LENGTH).fill(0x42);

/** Thrown for a key or a ciphertext that cannot be used; callers turn it into their own error. */
export class XWingError extends Error {
  constructor() {
    super('invalid X-Wing input');
    this.name = 'XWingError';
  }
}

/**
 * The encapsulation key check of FIPS 203 §7.2: every 12-bit coefficient below q. Done here and
 * not left to OpenSSL, so the rule does not depend on its version.
 */
function isWellFormedMlkemPublicKey(key: Uint8Array): boolean {
  if (key.length !== MLKEM_PUBLIC_KEY_LENGTH) return false;
  // 3 × 256 coefficients, two per three bytes, little-endian; the last 32 bytes are a seed.
  for (let i = 0; i < MLKEM_PUBLIC_KEY_LENGTH - 32; i += 3) {
    const low = key[i]! | ((key[i + 1]! & 0x0f) << 8);
    const high = (key[i + 1]! >> 4) | (key[i + 2]! << 4);
    if (low >= MLKEM_Q || high >= MLKEM_Q) return false;
  }
  return true;
}

function mlkemPublicKeyObject(key: Uint8Array): KeyObject {
  return createPublicKey({ key: Buffer.concat([MLKEM_SPKI_HEADER, key]), format: 'der', type: 'spki' });
}

/** Raw X25519 that refuses a low-order point (an all-zero result), whatever OpenSSL does with it. */
function contributoryX25519(secretKey: Uint8Array, publicKey: Uint8Array): Uint8Array {
  let shared: Uint8Array;
  try {
    shared = diffieHellman({
      privateKey: privateKeyObject('x25519', secretKey), publicKey: publicKeyObject('x25519', publicKey),
    });
  } catch {
    throw new XWingError();
  }
  if (isAllZero(shared)) throw new XWingError();
  return shared;
}

/** `Combiner` of the draft (§5.3). */
export function xwingCombine(ssM: Uint8Array, ssX: Uint8Array, ctX: Uint8Array, pkX: Uint8Array): Uint8Array {
  const hash = createHash('sha3-256');
  for (const part of [ssM, ssX, ctX, pkX, XWING_LABEL]) hash.update(part);
  return Uint8Array.from(hash.digest());
}

/**
 * Can a secret be encapsulated to this X-Wing public key? 1216 bytes, a well-formed ML-KEM-768 key
 * and a canonical X25519 key that is not of low order.
 */
export function isUsableXWingPublicKey(publicKey: Uint8Array): boolean {
  if (!(publicKey instanceof Uint8Array) || publicKey.length !== XWING_PUBLIC_KEY_LENGTH) return false;
  const pkX = publicKey.subarray(MLKEM_PUBLIC_KEY_LENGTH);
  if (!isWellFormedMlkemPublicKey(publicKey.subarray(0, MLKEM_PUBLIC_KEY_LENGTH))) return false;
  if (!isCanonicalX25519PublicKey(pkX)) return false;
  try {
    mlkemPublicKeyObject(publicKey.subarray(0, MLKEM_PUBLIC_KEY_LENGTH));
    contributoryX25519(PROBE_SECRET_KEY, pkX);
    return true;
  } catch {
    return false;
  }
}

export type XWingEncapsulation = { sharedSecret: Uint8Array; ciphertext: Uint8Array };

/**
 * `Encapsulate` of the draft (§5.4). `ephemeralSecretKey` is the X25519 ephemeral secret (fresh
 * random bytes when omitted); the ML-KEM randomness is always OpenSSL's. Throws `XWingError` for a
 * key `isUsableXWingPublicKey` rejects.
 */
export function xwingEncapsulate(publicKey: Uint8Array, ephemeralSecretKey?: Uint8Array): XWingEncapsulation {
  if (!isUsableXWingPublicKey(publicKey)) throw new XWingError();
  const pkX = publicKey.subarray(MLKEM_PUBLIC_KEY_LENGTH);
  const ekX = ephemeralSecretKey ? Uint8Array.from(ephemeralSecretKey) : Uint8Array.from(randomBytes(KEY_LENGTH));
  return withWiped(ekX, () => {
    if (ekX.length !== KEY_LENGTH) throw new XWingError();
    const ctX = x25519PublicKey(ekX);
    const ssX = contributoryX25519(ekX, pkX);
    const { sharedKey: ssM, ciphertext: ctM } = encapsulate(mlkemPublicKeyObject(publicKey.subarray(0, MLKEM_PUBLIC_KEY_LENGTH)));
    try {
      return { sharedSecret: xwingCombine(ssM, ssX, ctX, pkX), ciphertext: concatBytes(ctM, ctX) };
    } finally {
      ssM.fill(0);
      ssX.fill(0);
    }
  });
}

type Expanded = { mlkem: KeyObject; skX: Uint8Array; pkX: Uint8Array };

/** `expandDecapsulationKey` of the draft (§5.2). The caller wipes `skX`. */
function expand(seed: Uint8Array): Expanded {
  if (!(seed instanceof Uint8Array) || seed.length !== XWING_SEED_LENGTH) throw new XWingError();
  const expanded = createHash('shake256', { outputLength: 96 }).update(seed).digest();
  try {
    const mlkem = createPrivateKey({
      key: Buffer.concat([MLKEM_SEED_PKCS8_HEADER, expanded.subarray(0, 64)]), format: 'der', type: 'pkcs8',
    });
    const skX = Uint8Array.from(expanded.subarray(64));
    return { mlkem, skX, pkX: x25519PublicKey(skX) };
  } finally {
    expanded.fill(0);
  }
}

/** The X-Wing public key of a seed (`GenerateKeyPairDerand`, §5.2.1). */
export function xwingPublicKey(seed: Uint8Array): Uint8Array {
  const { mlkem, skX, pkX } = expand(seed);
  skX.fill(0);
  const spki = createPublicKey(mlkem).export({ format: 'der', type: 'spki' });
  return concatBytes(spki.subarray(spki.length - MLKEM_PUBLIC_KEY_LENGTH), pkX);
}

/**
 * `Decapsulate` of the draft (§5.5), refusing a low-order ephemeral X25519 key. A changed ML-KEM
 * ciphertext does not throw: ML-KEM answers with another secret (implicit rejection).
 */
export function xwingDecapsulate(seed: Uint8Array, ciphertext: Uint8Array): Uint8Array {
  if (ciphertext.length !== XWING_CIPHERTEXT_LENGTH) throw new XWingError();
  const { mlkem, skX, pkX } = expand(seed);
  return withWiped(skX, () => {
    const ctX = ciphertext.subarray(MLKEM_CIPHERTEXT_LENGTH);
    const ssX = contributoryX25519(skX, ctX);
    let ssM: Uint8Array;
    try {
      ssM = decapsulate(mlkem, ciphertext.subarray(0, MLKEM_CIPHERTEXT_LENGTH));
    } catch {
      ssX.fill(0);
      throw new XWingError();
    }
    try {
      return xwingCombine(ssM, ssX, ctX, pkX);
    } finally {
      ssM.fill(0);
      ssX.fill(0);
    }
  });
}
