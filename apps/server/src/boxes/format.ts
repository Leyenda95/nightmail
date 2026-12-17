// Private boxes ("casilleros privados", behind NIGHTMAIL_BOXES=on): the public format of one box.
//
// A conversation channel is a sequence of boxes that only the two apps can tell belong together (the derivation
// lives in the app, apps/desktop/src-tauri/src/boxes.rs). What reaches the server:
//
//   box id (32)  an Ed25519 public key: the channel's root key blinded with a factor only the holders of the channel's
//                capabilities can work out. Two ids of one channel are, to anyone else, two unrelated random keys.
//   record (BOX_RECORD_BYTES, always): bind (32) ‖ collect tag (32) ‖ signature (64) ‖ nonce (12) ‖ ciphertext ‖ tag (16)
//     bind          the key of the send stamp the write was admitted with; random without a stamp.
//     collect tag   SHA-256("nightmail/box-collect/v1" ‖ id ‖ secret): whoever shows `secret` (a reader of the
//                   channel) has the box deleted once it has it ("collected"). To the reader it is also the box's
//                   key commitment: it opens a record only if this is the tag it works out itself. The server cannot
//                   check that (it has no secret until one is shown), so a writer can store a box no reader opens.
//     signature     Ed25519, by the blinded key (the id), over "nightmail/box/v1" ‖ id ‖ record without the signature.
//                   Only the channel's writer can make it; the server checks it and learns nothing else.
//   tombstone       Ed25519 by the same key over "nightmail/box-tombstone/v1" ‖ id: the writer deletes its box early.
//
// A send stamp is proved for one ephemeral X25519 key: whoever sees the stamp on its way must not be able
// to spend it on something else. A mailbox envelope is sealed with that key, so nobody else can make one that is of
// any use. A box is not, so its write also brings `NightMail-Stamp-For`: a signature by that same key over
// "nightmail/box-stamp/v1" ‖ id (`isStampFor`). Only whoever made the stamp can sign it, and only for this box.
//
// One size for every box: the smallest mailbox envelope (4158 bytes: the 4 KiB padding bucket + 62), so a box write
// is as long as the commonest delivery. They do not hold the same: a box carries 4002 bytes of its writer's (3997 of
// mail and its wrapper in the first box of a message), that envelope 2984, because 1108 of its bytes are its
// post-quantum key exchange and its commitment (packages/core-ts/src/mailbox-v2.ts).
import { createHash, createPublicKey, verify } from 'node:crypto';

export const BOX_ID_BYTES = 32;
export const BOX_RECORD_BYTES = 4158;
export const BOX_BIND_BYTES = 32;
export const BOX_COLLECT_TAG_BYTES = 32;
export const BOX_SIGNATURE_BYTES = 64;
export const BOX_COLLECT_SECRET_BYTES = 32;
const SIGNATURE_START = BOX_BIND_BYTES + BOX_COLLECT_TAG_BYTES;
const SIGNATURE_END = SIGNATURE_START + BOX_SIGNATURE_BYTES;

const RECORD_DOMAIN = Buffer.from('nightmail/box/v1', 'utf8');
const TOMBSTONE_DOMAIN = Buffer.from('nightmail/box-tombstone/v1', 'utf8');
const COLLECT_DOMAIN = Buffer.from('nightmail/box-collect/v1', 'utf8');
/** DER prefix of an Ed25519 SubjectPublicKeyInfo: the 32 raw key bytes follow. */
const ED25519_SPKI = Buffer.from('302a300506032b6570032100', 'hex');

/** Ed25519 by the key whose raw bytes are `id`; false for a key or a signature that is not one. */
function signedBy(id: Uint8Array, message: Uint8Array, signature: Uint8Array): boolean {
  try {
    const key = createPublicKey({ key: Buffer.concat([ED25519_SPKI, id]), format: 'der', type: 'spki' });
    return verify(null, message, key, signature);
  } catch {
    return false;
  }
}

export const bindOf = (record: Uint8Array): Uint8Array => record.subarray(0, BOX_BIND_BYTES);
export const collectTagOf = (record: Uint8Array): Uint8Array => record.subarray(BOX_BIND_BYTES, SIGNATURE_START);

/** Whether `record` is a whole box signed by the key `id`. */
export function isSignedRecord(id: Uint8Array, record: Uint8Array): boolean {
  if (id.length !== BOX_ID_BYTES || record.length !== BOX_RECORD_BYTES) return false;
  const message = Buffer.concat([RECORD_DOMAIN, id, record.subarray(0, SIGNATURE_START), record.subarray(SIGNATURE_END)]);
  return signedBy(id, message, record.subarray(SIGNATURE_START, SIGNATURE_END));
}

/** Whether `signature` is the writer's tombstone of box `id`. */
export function isTombstone(id: Uint8Array, signature: Uint8Array): boolean {
  if (id.length !== BOX_ID_BYTES || signature.length !== BOX_SIGNATURE_BYTES) return false;
  return signedBy(id, Buffer.concat([TOMBSTONE_DOMAIN, id]), signature);
}

const STAMP_FOR_DOMAIN = Buffer.from('nightmail/box-stamp/v1', 'utf8');
/** The field of Curve25519. */
const P = 2n ** 255n - 19n;

function power(base: bigint, exponent: bigint): bigint {
  let [result, square] = [1n, base % P];
  for (let e = exponent; e > 0n; e >>= 1n) {
    if (e & 1n) result = (result * square) % P;
    square = (square * square) % P;
  }
  return result;
}

/**
 * The Ed25519 public key (the one with sign bit 0) of the point an X25519 public key names: y = (u − 1) / (u + 1).
 * An X25519 key names a point and its negative alike; whoever holds its secret can sign for this one (the app negates
 * its scalar when needed, as XEdDSA does). Null for the one `u` with no such point.
 */
function edwardsKeyOf(x25519: Uint8Array): Buffer | null {
  const bytes = Buffer.from(x25519);
  bytes[31]! &= 0x7f;
  const u = BigInt(`0x${Buffer.from(bytes).reverse().toString('hex')}`) % P;
  if (u === P - 1n) return null;
  const y = ((u + P - 1n) * power(u + 1n, P - 2n)) % P;
  return Buffer.from(y.toString(16).padStart(64, '0'), 'hex').reverse();
}

/** Whether `proof` is the signature of the holder of the X25519 key `eph` (a send stamp's) for box `id`. */
export function isStampFor(eph: Uint8Array, id: Uint8Array, proof: Uint8Array): boolean {
  if (eph.length !== 32 || id.length !== BOX_ID_BYTES || proof.length !== BOX_SIGNATURE_BYTES) return false;
  const key = edwardsKeyOf(eph);
  return key !== null && signedBy(key, Buffer.concat([STAMP_FOR_DOMAIN, id]), proof);
}

/** The collect tag `secret` opens for box `id`. */
export function collectTagFor(id: Uint8Array, secret: Uint8Array): Buffer {
  return createHash('sha256').update(COLLECT_DOMAIN).update(id).update(secret).digest();
}
