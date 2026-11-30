// Minimal edwards25519 arithmetic (extended coordinates, a = −1) and a plain RFC 8032 verifier, for the
// tests and the vector generator: Node's crypto has no point operations, and whether OpenSSL accepts a
// forged signature for a low-order key depends on its version (3.5.4 tested accepts it, 3.5.9 tested does not).
// Variable time, test data only.
import { createHash, verify } from 'node:crypto';
import { publicKeyObject } from '../src/keys.ts';

export const L_ED25519 = 2n ** 252n + 27742317777372353535851937790883648493n;
export const littleEndian = (bytes: Uint8Array) => bytes.reduceRight((acc, byte) => (acc << 8n) | BigInt(byte), 0n);

export function littleEndianBytes(value: bigint): Uint8Array {
  const out = new Uint8Array(32);
  for (let i = 0, rest = value; i < 32; i++, rest >>= 8n) out[i] = Number(rest & 0xffn);
  return out;
}

/** The Ed25519 secret scalar `a` of a seed (RFC 8032 §5.1.5: SHA-512, low half, clamped). */
export function ed25519Scalar(secretKey: Uint8Array): bigint {
  const h = Uint8Array.from(createHash('sha512').update(secretKey).digest().subarray(0, 32));
  h[0]! &= 248;
  h[31]! &= 127;
  h[31]! |= 64;
  return littleEndian(h);
}

/** k = SHA-512(R ‖ A ‖ M) mod L, with R and A as encoded (not reduced, not decoded). */
export const challenge = (r: Uint8Array, publicKey: Uint8Array, message: Uint8Array) =>
  littleEndian(createHash('sha512').update(r).update(publicKey).update(message).digest()) % L_ED25519;

const P_25519 = 2n ** 255n - 19n;
export type EdPoint = { x: bigint; y: bigint; z: bigint; t: bigint };
const modP = (value: bigint) => ((value % P_25519) + P_25519) % P_25519;

function powP(base: bigint, exponent: bigint): bigint {
  let result = 1n;
  for (let b = modP(base), e = exponent; e > 0n; e >>= 1n, b = (b * b) % P_25519) {
    if (e & 1n) result = (result * b) % P_25519;
  }
  return result;
}

const invP = (value: bigint) => powP(value, P_25519 - 2n);
const ED_D = modP(-121665n * invP(121666n));
const SQRT_M1 = powP(2n, (P_25519 - 1n) / 4n);
export const ED_IDENTITY_POINT: EdPoint = { x: 0n, y: 1n, z: 1n, t: 0n };

/** Unified addition (add-2008-hwcd-3), also valid for doubling. */
export function edAdd(p: EdPoint, q: EdPoint): EdPoint {
  const a = modP((p.y - p.x) * (q.y - q.x)), b = modP((p.y + p.x) * (q.y + q.x));
  const c = modP(2n * ED_D * p.t * q.t), d = modP(2n * p.z * q.z);
  const e = b - a, f = d - c, g = d + c, h = b + a;
  return { x: modP(e * f), y: modP(g * h), z: modP(f * g), t: modP(e * h) };
}

export function edMul(scalar: bigint, point: EdPoint): EdPoint {
  let result = ED_IDENTITY_POINT;
  for (let n = scalar, add = point; n > 0n; n >>= 1n, add = edAdd(add, add)) {
    if (n & 1n) result = edAdd(result, add);
  }
  return result;
}

const edNegate = (p: EdPoint): EdPoint => ({ x: modP(-p.x), y: p.y, z: p.z, t: modP(-p.t) });

/**
 * Lenient decoding, like a verifier that does not check the key: `y` is taken mod p (so p and p + 1
 * encode 0 and 1) and the sign bit of x = 0 is ignored. Throws if `y` is not on the curve.
 */
export function edDecode(bytes: Uint8Array): EdPoint {
  const y = littleEndian(bytes) & (2n ** 255n - 1n);
  const u = modP(y * y - 1n), v = modP(ED_D * y * y + 1n);
  let x = powP(u * invP(v), (P_25519 + 3n) / 8n);
  if (modP(v * x * x - u) !== 0n) x = modP(x * SQRT_M1);
  if (modP(v * x * x - u) !== 0n) throw new Error('not a curve point');
  if ((x & 1n) !== BigInt(bytes[31]! >> 7)) x = modP(-x);
  return { x, y, z: 1n, t: modP(x * y) };
}

export function edEncode(point: EdPoint): Uint8Array {
  const zInverse = invP(point.z);
  const out = littleEndianBytes(modP(point.y * zInverse));
  out[31]! |= Number(modP(point.x * zInverse) & 1n) << 7;
  return out;
}

export const ED_BASE = edDecode(Uint8Array.from(Buffer.from(`58${'66'.repeat(31)}`, 'hex')));
const sameBytes = (a: Uint8Array, b: Uint8Array) => Buffer.from(a).equals(Buffer.from(b));
const IDENTITY_ENCODING = edEncode(ED_IDENTITY_POINT);

/** Is this encoding a point whose order divides 8 (8·A = identity)? False if it is not a curve point. */
export function isSmallOrderPoint(publicKey: Uint8Array): boolean {
  try {
    return sameBytes(edEncode(edMul(8n, edDecode(publicKey))), IDENTITY_ENCODING);
  } catch {
    return false;
  }
}

/**
 * A plain Ed25519 verifier (RFC 8032 §5.1.7 without the cofactor, as ref10 and older OpenSSL (3.5.4 tested)
 * do it): S < L and the encoding of S·B − k·A equals the bytes of R. It does not check the key, so a
 * low-order key accepts the trivial signature (R = identity, S = 0) whenever k·A is the identity.
 */
export function plainVerify(publicKey: Uint8Array, message: Uint8Array, signature: Uint8Array): boolean {
  if (publicKey.length !== 32 || signature.length !== 64) return false;
  const r = signature.subarray(0, 32), s = littleEndian(signature.subarray(32));
  if (s >= L_ED25519) return false;
  let a: EdPoint;
  try {
    a = edDecode(publicKey);
  } catch {
    return false;
  }
  const k = challenge(r, publicKey, message);
  return sameBytes(edEncode(edAdd(edMul(s, ED_BASE), edMul(k, edNegate(a)))), r);
}

/**
 * OpenSSL's verdict, checked against `plainVerify`: OpenSSL may reject more (newer OpenSSL, 3.5.9 tested, refuses
 * low-order keys and R), but it must never accept a signature the plain verifier rejects.
 */
export function opensslVerify(publicKey: Uint8Array, message: Uint8Array, signature: Uint8Array): boolean {
  const accepted = verify(null, message, publicKeyObject('ed25519', publicKey), signature);
  if (accepted && !plainVerify(publicKey, message, signature)) {
    throw new Error('OpenSSL accepts a signature that the plain RFC 8032 verifier rejects');
  }
  return accepted;
}

/** Does this platform's OpenSSL accept the trivial signature for the identity key (any message)? */
export const opensslAcceptsTrivialForgery = verify(
  null, new Uint8Array(1), publicKeyObject('ed25519', IDENTITY_ENCODING), Buffer.concat([IDENTITY_ENCODING, Buffer.alloc(32)]),
);
