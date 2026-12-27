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
//
// **A group of boxes, as it is read** (`GET /v1/boxes/group/<n>`; which boxes make a group: store.ts).
// Whoever wants one box asks for the group it is in and gets all of it, so the request does not say which one:
//
//   "NMG1" ‖ nonce (16) ‖ GROUP_SLOTS × slot (GROUP_SLOT_BYTES)                    always GROUP_BYTES bytes
//   slot = ChaCha20-Poly1305(key, 12 zero bytes, no associated data; kind (1) ‖ content (BOX_RECORD_BYTES)) ‖ tag (16)
//   key  = SHA-256("nightmail/box-group/v1" ‖ id ‖ nonce)
//   kind 1: the record. kind 2: the box is gone; content = length (1: 0, 32 or 64) ‖ what deleted it ‖ zeros.
//
// - Each slot is sealed under its own box's id, with a nonce drawn for every answer: whoever knows an id opens that
//   slot and no other, and finds in it exactly what `GET /v1/boxes/<id>` would give (the record, or what deleted the
//   box). So an answer gives nobody an id, nor a record to whoever lacks its id: the id is still what
//   opens a box.
// - The slots go in an order drawn for every answer, and the ones no box takes (a group still filling, boxes
//   expired, a number no group has) are random bytes: an answer is 20 slots that look alike and are new each time.
//   Whoever has no id cannot tell how many boxes a group holds, whether it exists, nor that a box came or went.
//
// **The boxes of a round, as every app reads them** (`GET /v1/boxes/round/<n>`; what a round holds: news.ts):
//
//   "NMR1" ‖ run (8) ‖ round (8) ‖ until (8) ‖ nonce (16) ‖ count (4) ‖
//   count × (tag (8) ‖ masked group (3) ‖ slot (GROUP_SLOT_BYTES))                        sorted by tag; big-endian
//   slot = as a group's, with key = SHA-256("nightmail/box-round/v1" ‖ id ‖ nonce)
//
// - The tag and the masked group are the ones of the news (news.ts), and `run` and `round` those of their header.
//   `until` is when the round was published, in Unix seconds.
// - One nonce for the whole file, drawn when it is built: the bytes are the same for whoever asks, whenever. A slot
//   sealed for a file opens in no group's answer, and the other way round.
// - The slot of a made-up tag is random bytes: whoever lacks the ids cannot tell it from a box's.
import { createCipheriv, createHash, createPublicKey, randomBytes, randomInt, verify } from 'node:crypto';
import { isUsableAuthPublicKey } from '@nightmail/core-ts';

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

/**
 * Ed25519 by the key whose raw bytes are `id`; false for a key or a signature that is not one. A key of small order
 * (or not in canonical form) is refused: anyone can make a signature that such a key accepts, and no
 * real key is one. Also for the conversation lists and the backpacks (boxes/lists.ts, boxes/packs.ts).
 */
export function signedBy(id: Uint8Array, message: Uint8Array, signature: Uint8Array): boolean {
  if (!isUsableAuthPublicKey(id)) return false;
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

export const GROUP_SLOTS = 20;
export const GROUP_NONCE_BYTES = 16;
const GROUP_TAG_BYTES = 16;
export const GROUP_SLOT_BYTES = 1 + BOX_RECORD_BYTES + GROUP_TAG_BYTES;
export const GROUP_MAGIC = Buffer.from('NMG1', 'latin1');
export const GROUP_BYTES = GROUP_MAGIC.length + GROUP_NONCE_BYTES + GROUP_SLOTS * GROUP_SLOT_BYTES;
const GROUP_DOMAIN = Buffer.from('nightmail/box-group/v1', 'utf8');
const ROUND_DOMAIN = Buffer.from('nightmail/box-round/v1', 'utf8');
const GROUP_RECORD = 1;
const GROUP_GONE = 2;
const NO_NONCE = Buffer.alloc(12);

/** A box of a group: its record, or (gone) what deleted it, null for a row from before that was kept. */
export type GroupBox = { id: Uint8Array; record: Uint8Array | null; proof: Uint8Array | null };

/** What is held of `box`, sealed for whoever knows its id in an answer of `domain` with `nonce`. */
function sealedSlot(domain: Uint8Array, box: GroupBox, nonce: Uint8Array): Buffer {
  const plain = Buffer.alloc(1 + BOX_RECORD_BYTES);
  if (box.record) {
    plain[0] = GROUP_RECORD;
    plain.set(box.record, 1);
  } else {
    plain[0] = GROUP_GONE;
    plain[1] = box.proof?.length ?? 0;
    if (box.proof) plain.set(box.proof, 2);
  }
  const key = createHash('sha256').update(domain).update(box.id).update(nonce).digest();
  const cipher = createCipheriv('chacha20-poly1305', key, NO_NONCE, { authTagLength: GROUP_TAG_BYTES });
  return Buffer.concat([cipher.update(plain), cipher.final(), cipher.getAuthTag()]);
}

/** The slot of `box` in a group's answer with `nonce`. */
export const groupSlot = (box: GroupBox, nonce: Uint8Array): Buffer => sealedSlot(GROUP_DOMAIN, box, nonce);

/** The slot of `box` in the file of a round with `nonce`. */
export const roundSlot = (box: GroupBox, nonce: Uint8Array): Buffer => sealedSlot(ROUND_DOMAIN, box, nonce);

/**
 * The answer for a group that holds `boxes` (at most GROUP_SLOTS; none: a group with nothing, or no group at all):
 * see the header. Built anew for every request, so no two answers have a byte in common.
 */
export function groupAnswer(boxes: readonly GroupBox[]): Buffer {
  if (boxes.length > GROUP_SLOTS) throw new RangeError('boxes: a group of more boxes than slots');
  const nonce = randomBytes(GROUP_NONCE_BYTES);
  const slots = boxes.map((box) => groupSlot(box, nonce));
  while (slots.length < GROUP_SLOTS) slots.push(randomBytes(GROUP_SLOT_BYTES));
  for (let i = slots.length - 1; i > 0; i--) {
    const j = randomInt(i + 1);
    [slots[i], slots[j]] = [slots[j]!, slots[i]!];
  }
  return Buffer.concat([GROUP_MAGIC, nonce, ...slots]);
}

export const ROUND_MAGIC = Buffer.from('NMR1', 'latin1');
export const ROUND_HEADER_BYTES = 48;
/** A tag (8), the masked group (3) and the slot. */
export const ROUND_ENTRY_BYTES = 11 + GROUP_SLOT_BYTES;

/** An entry of a round's file: `box` is null for a made-up tag. */
export type RoundEntry = { tag: bigint; group: number; box: GroupBox | null };

/** The file of round `round` (see the header), published at `until`. */
export function roundFile(run: Uint8Array, round: number, until: number, entries: readonly RoundEntry[]): Buffer {
  const nonce = randomBytes(GROUP_NONCE_BYTES);
  const body = Buffer.alloc(ROUND_HEADER_BYTES + entries.length * ROUND_ENTRY_BYTES);
  ROUND_MAGIC.copy(body, 0);
  body.set(run, 4);
  body.writeBigUInt64BE(BigInt(round), 12);
  body.writeBigUInt64BE(BigInt(until), 20);
  nonce.copy(body, 28);
  body.writeUInt32BE(entries.length, 44);
  [...entries].sort((a, b) => (a.tag < b.tag ? -1 : a.tag > b.tag ? 1 : 0)).forEach(({ tag, group, box }, i) => {
    const at = ROUND_HEADER_BYTES + i * ROUND_ENTRY_BYTES;
    body.writeBigUInt64BE(tag, at);
    body.writeUIntBE(group, at + 8, 3);
    (box ? roundSlot(box, nonce) : randomBytes(GROUP_SLOT_BYTES)).copy(body, at + 11);
  });
  return body;
}
