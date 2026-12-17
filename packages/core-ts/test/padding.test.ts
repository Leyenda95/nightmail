// The bucket table, and the padding as the mailbox envelope writes and reads it.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createDecipheriv } from 'node:crypto';
import { BUCKETS, LENGTH_PREFIX_BYTES, MAX_BUCKET, MIN_BUCKET } from '../src/padding.ts';
import {
  ENVELOPE_V2_OVERHEAD, MAX_ENVELOPE_LENGTH, MAX_PLAINTEXT_LENGTH_V2, MailboxCryptoError, bucketForV2, bucketOfEnvelope,
  kemPublicKey, mailboxV2Schedule, openMailboxV2, sealMailboxV2, sealPaddedV2,
} from '../src/mailbox-v2.ts';
import { xwingDecapsulate, xwingEncapsulate } from '../src/xwing.ts';
import { toHex } from '../src/bytes.ts';

const seed = new Uint8Array(32).fill(0x31);
const addrKey = new Uint8Array(32).fill(0x32);
const publicKey = kemPublicKey(seed);
/** What the envelope takes from its bucket: 1170 bytes that are not message, less the 62 outside the bucket. */
const COST = 1108;

/** The padded buffer inside an envelope, decrypted here apart from the reader under test. */
function paddedOf(envelope: Uint8Array): Uint8Array {
  const { key, baseNonce } = mailboxV2Schedule(xwingDecapsulate(seed, envelope.subarray(2, 1122)), addrKey);
  const tagStart = envelope.length - 16;
  const decipher = createDecipheriv('chacha20-poly1305', key, baseNonce, { authTagLength: 16 });
  decipher.setAAD(envelope.subarray(0, 2), { plaintextLength: tagStart - 1154 });
  decipher.setAuthTag(envelope.subarray(tagStart));
  return Uint8Array.from(Buffer.concat([decipher.update(envelope.subarray(1154, tagStart)), decipher.final()]));
}

/** An envelope with a right commitment and tag around `start` and `fill` up to `paddedLength`. */
function sealRaw(start: number[], fill = 0, paddedLength = MIN_BUCKET - COST): Uint8Array {
  const padded = new Uint8Array(paddedLength).fill(fill);
  padded.set(start);
  return sealPaddedV2(addrKey, xwingEncapsulate(publicKey), padded);
}

test('the bucket table: powers of 2 from 4 KiB to 32 MiB', () => {
  assert.deepEqual([...BUCKETS], [
    4096, 8192, 16384, 32768, 65536, 131072, 262144, 524288,
    1048576, 2097152, 4194304, 8388608, 16777216, 33554432,
  ]);
  assert.equal(MIN_BUCKET, 4096);
  assert.equal(MAX_BUCKET, 33554432);
  assert.equal(LENGTH_PREFIX_BYTES, 4);
  assert.equal(ENVELOPE_V2_OVERHEAD - 62, COST);
  assert.equal(MAX_PLAINTEXT_LENGTH_V2, 33553320);
  assert.equal(MAX_ENVELOPE_LENGTH, 62 + 33554432);
  assert.ok(Object.isFrozen(BUCKETS));
});

test('bucketForV2: the smallest bucket that fits what the envelope takes, the length prefix and the message', () => {
  assert.equal(bucketForV2(0), 4096);
  assert.equal(bucketForV2(1), 4096);
  for (const bucket of BUCKETS) {
    const largest = bucket - COST - 4;
    assert.equal(bucketForV2(largest), bucket, `upper edge of ${bucket}`);
    assert.equal(bucketForV2(largest - 1), bucket, `just below the edge of ${bucket}`);
    if (bucket < MAX_BUCKET) assert.equal(bucketForV2(largest + 1), bucket * 2, `overflows ${bucket}`);
  }
  assert.equal(bucketForV2(MAX_PLAINTEXT_LENGTH_V2), MAX_BUCKET);
});

test('bucketForV2 rejects out-of-range lengths', () => {
  for (const bad of [MAX_PLAINTEXT_LENGTH_V2 + 1, MAX_BUCKET, -1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, 2 ** 53]) {
    assert.throws(() => bucketForV2(bad), RangeError, String(bad));
  }
});

test('bucketOfEnvelope: the total length minus 62, only for the lengths of the table', () => {
  for (const bucket of BUCKETS) assert.equal(bucketOfEnvelope(62 + bucket), bucket);
  for (const bad of [0, 61, 62, 62 + 4095, 62 + 4097, 4096, 62 + 2 * 33554432, 1.5, Number.NaN]) {
    assert.throws(() => bucketOfEnvelope(bad), RangeError, String(bad));
  }
});

test('the writer: length (u32 big-endian), message and zeros up to the end', () => {
  const padded = paddedOf(sealMailboxV2(addrKey, publicKey, new Uint8Array([0xaa, 0xbb, 0xcc])));
  assert.equal(padded.length, 4096 - COST);
  assert.equal(toHex(padded.subarray(0, 8)), '00000003aabbcc00');
  assert.ok(padded.subarray(7).every((b) => b === 0));

  const empty = paddedOf(sealMailboxV2(addrKey, publicKey, new Uint8Array(0)));
  assert.equal(empty.length, 4096 - COST);
  assert.ok(empty.every((b) => b === 0));

  const full = paddedOf(sealMailboxV2(addrKey, publicKey, new Uint8Array(2984).fill(0x11)));
  assert.equal(full.length, 4096 - COST);
  assert.equal(toHex(full.subarray(0, 5)), '00000ba811');
  assert.equal(full.at(-1), 0x11);

  const next = paddedOf(sealMailboxV2(addrKey, publicKey, new Uint8Array(2985).fill(0x22)));
  assert.equal(next.length, 8192 - COST);
  assert.equal(toHex(next.subarray(0, 5)), '00000ba922');
  assert.equal(next[4 + 2984], 0x22);
  assert.equal(next[4 + 2985], 0);
});

test('sealing does not modify its inputs', () => {
  const message = new Uint8Array([1, 2, 3]), key = Uint8Array.from(publicKey), address = Uint8Array.from(addrKey);
  sealMailboxV2(address, key, message);
  assert.deepEqual([...message], [1, 2, 3]);
  assert.deepEqual(key, publicKey);
  assert.deepEqual(address, addrKey);
});

test('sealPaddedV2 wipes the padding it receives (a copy of the plaintext), also on failure', () => {
  const padded = new Uint8Array(MIN_BUCKET - COST).fill(0x61);
  sealPaddedV2(addrKey, xwingEncapsulate(publicKey), padded);
  assert.ok(padded.every((b) => b === 0));
  const again = new Uint8Array(MIN_BUCKET - COST).fill(0x61);
  assert.throws(() => sealPaddedV2(addrKey.subarray(1), xwingEncapsulate(publicKey), again), TypeError);
  assert.ok(again.every((b) => b === 0));
});

test('the reader recovers the exact message at both sides of the edges', () => {
  for (const length of [0, 1, 3, 2983, 2984, 2985, 70000]) {
    const message = new Uint8Array(length).map((_, i) => (i * 7 + 1) % 256);
    const out = openMailboxV2(seed, addrKey, sealMailboxV2(addrKey, publicKey, message));
    assert.equal(toHex(out), toHex(message), `length ${length}`);
  }
});

test('the reader ignores the padding content', () => {
  assert.equal(toHex(openMailboxV2(seed, addrKey, sealRaw([0, 0, 0, 2, 0xaa, 0xbb], 0x99))), 'aabb');
  assert.equal(openMailboxV2(seed, addrKey, sealRaw([0, 0, 0, 0], 0xff)).length, 0);
  // The largest length that fits: the whole buffer after the prefix.
  assert.equal(openMailboxV2(seed, addrKey, sealRaw([0, 0, 0x0b, 0xa8], 0x11)).length, 2984);
});

test('a padding that declares more than it holds, or of a length off the table, does not open: one error with no details', () => {
  const cases = {
    'one byte more than it holds': sealRaw([0, 0, 0x0b, 0xa9]),
    'huge length': sealRaw([0xff, 0xff, 0xff, 0xff]),
    'top bit of the length': sealRaw([0x80, 0, 0, 0]),
    'one byte shorter than the bucket': sealRaw([0, 0, 0, 0], 0, MIN_BUCKET - COST - 1),
    'shorter than the prefix': sealRaw([0, 0, 0], 0, 3),
    'over the largest bucket': sealRaw([0, 0, 0, 0], 0, MAX_BUCKET - COST + 1),
    'no envelope': new Uint8Array(0),
  };
  for (const [name, envelope] of Object.entries(cases)) {
    assert.throws(() => openMailboxV2(seed, addrKey, envelope), (e) => {
      assert.ok(e instanceof MailboxCryptoError, name);
      assert.deepEqual([e.code, e.message, e.cause], ['invalid-envelope', 'invalid envelope', undefined], name);
      assert.deepEqual(Object.keys(e).sort(), ['code', 'name'], name);
      return true;
    }, name);
  }
});
