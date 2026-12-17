// The version 2 envelope (X-Wing + HPKE key schedule + key commitment): the official vectors of its
// two standards, the vectors the app's Rust core writes, and the ones this package wrote for it.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createCipheriv, createHash, createPrivateKey, decapsulate, hkdfSync } from 'node:crypto';
import { readFileSync } from 'node:fs';
import {
  HPKE_VECTORS_FILE, KEM_KEY_VECTORS_FILE, KEYS_VECTORS_FILE, MAILBOX_V2_TS_VECTORS_FILE, MAILBOX_V2_VECTORS_FILE,
  XWING_VECTORS_FILE, patternBytes,
} from '../scripts/vectors-v2.ts';
import * as api from '../src/index.ts';
import {
  BUCKETS, ENVELOPE_V2_OVERHEAD, ENVELOPE_V2_STAMP_KEY_OFFSET, ENVELOPE_V2_SUITE, ENVELOPE_V2_VERSION, KEM_KEY_HASH_DOMAIN,
  KEM_PUBLIC_KEY_LENGTH, MAILBOX_V2_DOMAIN, MAX_ENVELOPE_LENGTH, MAX_PLAINTEXT_LENGTH_V2, MailboxCryptoError, bucketForV2,
  bucketOfEnvelope, concatBytes, envelopeLengthForV2, fromHex, isEnvelopeV2, isUsableKemPublicKey,
  kemKeyHash, kemPublicKey, openMailboxV2, sealMailboxV2, stampKeyOfEnvelopeV2, toHex,
} from '../src/index.ts';
import { HPKE_AEAD_CHACHA20_POLY1305, HPKE_KDF_HKDF_SHA256, HPKE_KEM_X25519, HPKE_KEM_XWING } from '../src/hpke.ts';
import { COMMITMENT_LENGTH, MAILBOX_V2_COMMIT_DOMAIN } from '../src/mailbox-v2.ts';
import {
  hpkeKeySchedule, mailboxV2Schedule, sealMailboxV2With, sealPaddedV2, xwingCombine, xwingDecapsulate, xwingEncapsulate,
  xwingPublicKey,
} from '../src/testing.ts';
import { XWING_CIPHERTEXT_LENGTH, XWingError } from '../src/xwing.ts';
import { uintBE } from '../src/bytes.ts';
import { x25519PublicKey } from '../src/keys.ts';
import { X25519_LOW_ORDER } from './fixtures.ts';

type Json = Record<string, any>;
const load = (file: string): Json => JSON.parse(readFileSync(file, 'utf8'));
const xwing = load(XWING_VECTORS_FILE);
const hpke = load(HPKE_VECTORS_FILE);
const rust = load(MAILBOX_V2_VECTORS_FILE);
const own = load(MAILBOX_V2_TS_VECTORS_FILE);
const kemKey = load(KEM_KEY_VECTORS_FILE);

const utf8 = (text: string) => new TextEncoder().encode(text);
const sha256 = (...parts: Uint8Array[]) => {
  const hash = createHash('sha256');
  for (const part of parts) hash.update(part);
  return toHex(hash.digest());
};
const INVALID = { name: 'MailboxCryptoError', code: 'invalid-envelope', message: 'invalid envelope' };
const INVALID_KEY = { name: 'MailboxCryptoError', code: 'invalid-key' };
const ENC = [2, 2 + XWING_CIPHERTEXT_LENGTH] as const;
const COMMITMENT = [ENC[1], ENC[1] + COMMITMENT_LENGTH] as const;

const recipient = {
  seed: fromHex(rust.recipient.seed), addrKey: fromHex(rust.recipient.addrKey), publicKey: fromHex(rust.recipient.publicKey),
};
const messageOf = (v: Json) => (v.plaintext === undefined ? patternBytes(v.plaintextLength) : fromHex(v.plaintext));

// --- xwing.json: Appendix C of draft-connolly-cfrg-xwing-kem-11 ---

test('X-Wing: the draft\'s vectors (key generation and decapsulation)', () => {
  assert.equal(xwing.vectors.length, 3);
  for (const v of xwing.vectors) {
    assert.equal(v.seed, v.sk);
    assert.equal(toHex(xwingPublicKey(fromHex(v.sk))), v.pk);
    assert.equal(toHex(xwingDecapsulate(fromHex(v.sk), fromHex(v.ct))), v.ss);
  }
});

test('X-Wing: encapsulating with the draft\'s X25519 randomness gives its X25519 half, and decapsulates', () => {
  for (const v of xwing.vectors) {
    const eseed = fromHex(v.eseed);
    const { sharedSecret, ciphertext } = xwingEncapsulate(fromHex(v.pk), eseed.subarray(32));
    assert.equal(ciphertext.length, 1120);
    // The ML-KEM half is OpenSSL's own randomness; the X25519 half is the vector's.
    assert.equal(toHex(ciphertext.subarray(1088)), v.ct.slice(2 * 1088));
    assert.notEqual(toHex(ciphertext.subarray(0, 1088)), v.ct.slice(0, 2 * 1088));
    assert.deepEqual(xwingDecapsulate(fromHex(v.sk), ciphertext), sharedSecret);
  }
});

test('X-Wing: a low-order ephemeral key is refused, and a changed ML-KEM ciphertext gives another secret', () => {
  const v = xwing.vectors[0];
  const ct = fromHex(v.ct);
  for (const point of X25519_LOW_ORDER) {
    assert.throws(() => xwingDecapsulate(fromHex(v.sk), concatBytes(ct.subarray(0, 1088), fromHex(point))), XWingError);
  }
  ct[0]! ^= 1;
  assert.notEqual(toHex(xwingDecapsulate(fromHex(v.sk), ct)), v.ss);
  assert.throws(() => xwingDecapsulate(fromHex(v.sk), ct.subarray(1)), XWingError);
  assert.throws(() => xwingDecapsulate(fromHex(v.sk).subarray(1), fromHex(v.ct)), XWingError);
});

// --- hpke.json: RFC 9180, A.2.1 ---

test('HPKE: the RFC\'s key schedule, encryptions and exported values', () => {
  const { setup } = hpke;
  assert.deepEqual(
    [setup.mode, setup.kem_id, setup.kdf_id, setup.aead_id], [0, HPKE_KEM_X25519, HPKE_KDF_HKDF_SHA256, HPKE_AEAD_CHACHA20_POLY1305],
  );
  const schedule = hpkeKeySchedule(setup.kem_id, fromHex(setup.shared_secret), fromHex(setup.info));
  assert.equal(toHex(schedule.key), setup.key);
  assert.equal(toHex(schedule.baseNonce), setup.base_nonce);
  assert.equal(toHex(schedule.exporterSecret), setup.exporter_secret);

  assert.equal(hpke.encryptions.length, 6);
  for (const v of hpke.encryptions) {
    // The envelope only uses sequence number 0 (the base nonce); the others follow the RFC's rule here.
    const nonce = Uint8Array.from(schedule.baseNonce);
    const sequence = uintBE(v.sequence_number, 12);
    for (let i = 0; i < 12; i++) nonce[i]! ^= sequence[i]!;
    assert.equal(toHex(nonce), v.nonce);
    const cipher = createCipheriv('chacha20-poly1305', schedule.key, nonce, { authTagLength: 16 });
    cipher.setAAD(fromHex(v.aad), { plaintextLength: v.pt.length / 2 });
    const sealed = concatBytes(cipher.update(fromHex(v.pt)), cipher.final(), cipher.getAuthTag());
    assert.equal(toHex(sealed), v.ct, `sequence number ${v.sequence_number}`);
  }

  assert.equal(hpke.exports.length, 3);
  for (const v of hpke.exports) {
    assert.equal(toHex(schedule.exportSecret(fromHex(v.exporter_context), v.L)), v.exported_value);
  }
});

// --- mailbox-v2.json: written by the app's Rust core ---

test('v2: the constants are the ones of the Rust core', () => {
  const c = rust.constants;
  assert.deepEqual(
    [c.version, c.suite, c.domain, c.commitDomain, c.keyHashDomain],
    [ENVELOPE_V2_VERSION, ENVELOPE_V2_SUITE, MAILBOX_V2_DOMAIN, MAILBOX_V2_COMMIT_DOMAIN, KEM_KEY_HASH_DOMAIN],
  );
  assert.deepEqual([c.hpkeKemId, c.hpkeKdfId, c.hpkeAeadId], [HPKE_KEM_XWING, HPKE_KDF_HKDF_SHA256, HPKE_AEAD_CHACHA20_POLY1305]);
  assert.deepEqual(
    [c.kemPublicKeyLength, c.kemCiphertextLength, c.commitmentLength, c.stampKeyOffset, c.overhead],
    [KEM_PUBLIC_KEY_LENGTH, XWING_CIPHERTEXT_LENGTH, COMMITMENT_LENGTH, ENVELOPE_V2_STAMP_KEY_OFFSET, ENVELOPE_V2_OVERHEAD],
  );
  assert.deepEqual([c.maxPlaintextLength, c.maxEnvelopeLength], [MAX_PLAINTEXT_LENGTH_V2, MAX_ENVELOPE_LENGTH]);
  assert.deepEqual(c.buckets, BUCKETS);
  assert.equal(ENVELOPE_V2_OVERHEAD, 1170);
  assert.equal(ENVELOPE_V2_STAMP_KEY_OFFSET, 1090);
});

test('v2: the recipient key and its hash', () => {
  assert.equal(toHex(kemPublicKey(recipient.seed)), rust.recipient.publicKey);
  assert.equal(toHex(kemKeyHash(recipient.publicKey)), rust.recipient.keyHash);
  assert.ok(isUsableKemPublicKey(recipient.publicKey));
});

test('v2: the padding table gives 62 bytes plus a power of 2', () => {
  assert.equal(rust.padding.length, 1 + 14 * 2 - 1);
  for (const { plaintextLength, bucket, envelopeLength } of rust.padding) {
    assert.equal(bucketForV2(plaintextLength), bucket, String(plaintextLength));
    assert.equal(envelopeLengthForV2(plaintextLength), envelopeLength);
    assert.equal(bucketOfEnvelope(envelopeLength), bucket);
    assert.equal(envelopeLength, 62 + bucket);
  }
  assert.equal(envelopeLengthForV2(0), 4158);
  assert.equal(envelopeLengthForV2(2984), 4158);
  assert.equal(envelopeLengthForV2(2985), 8254);
  assert.throws(() => bucketForV2(rust.sealFailures.plaintextLengthTooLarge), RangeError);
  assert.throws(() => bucketForV2(-1), RangeError);
});

test('v2: every envelope sealed by the Rust core opens, and is rebuilt byte for byte from its KEM ciphertext', () => {
  assert.equal(rust.seal.length, 8);
  let whole = 0;
  for (const v of rust.seal) {
    const message = messageOf(v);
    const enc = fromHex(v.kemCiphertext);
    const sharedSecret = xwingDecapsulate(recipient.seed, enc);
    assert.equal(toHex(sharedSecret), v.sharedSecret, v.name);
    const schedule = mailboxV2Schedule(sharedSecret, recipient.addrKey);
    assert.equal(toHex(schedule.key), v.key, v.name);
    assert.equal(toHex(schedule.baseNonce), v.baseNonce, v.name);
    assert.equal(toHex(schedule.commitment), v.commitment, v.name);

    const padded = new Uint8Array(v.envelopeLength - ENVELOPE_V2_OVERHEAD);
    padded.set(uintBE(message.length, 4));
    padded.set(message, 4);
    const rebuilt = sealPaddedV2(recipient.addrKey, { sharedSecret, ciphertext: enc }, padded);
    assert.equal(rebuilt.length, v.envelopeLength);
    assert.equal(rebuilt.length, envelopeLengthForV2(message.length));
    assert.equal(sha256(rebuilt), v.envelopeSha256, v.name);
    assert.deepEqual(openMailboxV2(recipient.seed, recipient.addrKey, rebuilt), message, v.name);
    if (v.envelope !== undefined) {
      whole++;
      assert.equal(toHex(rebuilt), v.envelope, v.name);
    }
  }
  assert.equal(whole, 6);
});

test('v2: the envelope of a send stamp carries the stamp\'s key where the server looks for it', () => {
  const { stamp } = rust;
  const envelope = fromHex(stamp.envelope);
  assert.equal(stamp.stampKeyOffset, ENVELOPE_V2_STAMP_KEY_OFFSET);
  assert.equal(toHex(x25519PublicKey(fromHex(stamp.stampSecret))), stamp.stampKey);
  assert.equal(toHex(stampKeyOfEnvelopeV2(envelope)!), stamp.stampKey);
  assert.equal(toHex(envelope.subarray(1090, 1122)), stamp.stampKey);
  assert.equal(toHex(openMailboxV2(recipient.seed, recipient.addrKey, envelope)), stamp.plaintext);
});

test('v2: every envelope that must fail gives the one error', () => {
  assert.equal(rust.openFailures.length, 19);
  for (const v of rust.openFailures) {
    assert.throws(() => openMailboxV2(fromHex(v.seed), fromHex(v.addrKey), fromHex(v.envelope)), INVALID, v.name);
  }
});

test('v2: a wrong key is caught by the commitment, before anything is decrypted', () => {
  const commitmentHolds = (name: string) => {
    const v = rust.openFailures.find((f: Json) => f.name === name);
    const envelope = fromHex(v.envelope);
    const shared = xwingDecapsulate(fromHex(v.seed), envelope.subarray(...ENC));
    const { commitment } = mailboxV2Schedule(shared, fromHex(v.addrKey));
    return toHex(commitment) === toHex(envelope.subarray(...COMMITMENT));
  };
  for (const name of [
    'key commitment changed', 'ML-KEM ciphertext changed', 'ML-KEM ciphertext changed in its last byte',
    'ephemeral X25519 key changed', 'sealed to another address with the same key', 'another key',
  ]) assert.equal(commitmentHolds(name), false, name);
  for (const name of ['message ciphertext changed', 'tag changed', 'length prefix beyond the padded message']) {
    assert.equal(commitmentHolds(name), true, name);
  }
});

// --- kem-key.json: written by the app's Rust core ---

test('kem-key: from `master` to the seed, the public key and the hash published as encPk', () => {
  const keys = load(KEYS_VECTORS_FILE);
  assert.equal(kemKey.master, keys.derivation.master);
  assert.equal(kemKey.addresses.length, keys.derivation.addresses.length);
  assert.equal(kemKey.constants.keyHashDomain, KEM_KEY_HASH_DOMAIN);
  assert.equal(kemKey.constants.publicKeyLength, KEM_PUBLIC_KEY_LENGTH);
  const seen = new Set<string>();
  for (const { n, kind, j, kem } of kemKey.addresses) {
    assert.equal(kem.label, `addr/${n}/${kind}/${j}/kem`);
    assert.equal(kem.info, toHex(utf8(`${kemKey.constants.labelPrefix}${kem.label}`)));
    // HKDF-SHA256(master, empty salt, info, 32), as every other label of keys.json.
    const okm = new Uint8Array(hkdfSync('sha256', fromHex(kemKey.master), new Uint8Array(0), fromHex(kem.info), 32));
    assert.equal(toHex(okm), kem.okm);
    assert.equal(toHex(kemPublicKey(okm)), kem.publicKey);
    const publicKey = fromHex(kem.publicKey);
    assert.ok(isUsableKemPublicKey(publicKey));
    // Written out here, apart from the code under test.
    assert.equal(sha256(utf8('nightmail:kem-key:v1'), Uint8Array.of(1), publicKey), kem.keyHash);
    assert.equal(toHex(kemKeyHash(publicKey)), kem.keyHash);
    seen.add(kem.keyHash);
    // And mail sealed to it opens with the seed.
    const addrKey = new Uint8Array(32).fill(j + 1);
    assert.deepEqual(openMailboxV2(okm, addrKey, sealMailboxV2(addrKey, publicKey, utf8('hola'))), utf8('hola'));
  }
  assert.equal(seen.size, kemKey.addresses.length);
});

test('kem-key: keys nobody may seal to', () => {
  assert.equal(kemKey.rejected.length, 9 + 9 + 5);
  const addrKey = new Uint8Array(32);
  for (const { name, publicKey } of kemKey.rejected) {
    const key = fromHex(publicKey);
    assert.equal(isUsableKemPublicKey(key), false, name);
    assert.throws(() => sealMailboxV2(addrKey, key, utf8('x')), INVALID_KEY, name);
  }
  for (const length of [0, 32, 1215, 1217]) assert.throws(() => kemKeyHash(new Uint8Array(length)), INVALID_KEY);
  assert.equal(isUsableKemPublicKey('00'.repeat(1216) as unknown as Uint8Array), false);
});

// --- mailbox-v2-ts.json: sealed by this package, opened by the Rust core too ---

const ownRecipient = {
  seed: fromHex(own.recipient.seed), addrKey: fromHex(own.recipient.addrKey), publicKey: fromHex(own.recipient.publicKey),
};

test('v2: the envelopes this package stored for the Rust core still open', () => {
  assert.equal(toHex(kemPublicKey(ownRecipient.seed)), own.recipient.publicKey);
  assert.equal(toHex(kemKeyHash(ownRecipient.publicKey)), own.recipient.keyHash);
  assert.equal(own.open.length, 6);
  for (const v of own.open) {
    const envelope = fromHex(v.envelope);
    assert.equal(envelope.length, envelopeLengthForV2(v.plaintext.length / 2), v.name);
    assert.equal(toHex(openMailboxV2(ownRecipient.seed, ownRecipient.addrKey, envelope)), v.plaintext, v.name);
  }
  const stamped = fromHex(own.open.at(-1).envelope);
  assert.equal(toHex(stampKeyOfEnvelopeV2(stamped)!), own.stamp.stampKey);
  assert.equal(toHex(x25519PublicKey(fromHex(own.stamp.stampSecret))), own.stamp.stampKey);
});

test('v2: a low-order ephemeral key with a right commitment and tag is refused', () => {
  const forged = own.openFailures.filter((v: Json) => v.name.startsWith('low-order'));
  assert.equal(forged.length, X25519_LOW_ORDER.length);
  const pkX = ownRecipient.publicKey.subarray(1184);
  for (const v of forged) {
    const envelope = fromHex(v.envelope);
    const ctX = envelope.subarray(1090, 1122);
    assert.ok(X25519_LOW_ORDER.includes(toHex(ctX)));
    // The commitment is the one of the all-zero X25519 secret: a reader without the check would go on.
    const ssM = mlkemDecapsulate(ownRecipient.seed, envelope.subarray(2, 1090));
    const lenient = xwingCombine(ssM, new Uint8Array(32), ctX, pkX);
    const { commitment } = mailboxV2Schedule(lenient, ownRecipient.addrKey);
    assert.equal(toHex(commitment), toHex(envelope.subarray(...COMMITMENT)), v.name);
    assert.throws(() => openMailboxV2(ownRecipient.seed, ownRecipient.addrKey, envelope), INVALID, v.name);
  }
  assert.equal(own.openFailures.length, forged.length + 1);
  for (const v of own.openFailures) {
    assert.throws(() => openMailboxV2(ownRecipient.seed, ownRecipient.addrKey, fromHex(v.envelope)), INVALID, v.name);
  }
});

/** The ML-KEM half of an X-Wing decapsulation alone, written out here apart from the code under test. */
function mlkemDecapsulate(seed: Uint8Array, ctM: Uint8Array): Uint8Array {
  const expanded = createHash('shake256', { outputLength: 96 }).update(seed).digest();
  const pkcs8 = Buffer.concat([Buffer.from('3054020100300b060960864801650304040204428040', 'hex'), expanded.subarray(0, 64)]);
  return decapsulate(createPrivateKey({ key: pkcs8, format: 'der', type: 'pkcs8' }), ctM);
}

// --- Behaviour ---

test('v2: sealing uses fresh randomness, and binds the address', () => {
  const { seed, addrKey, publicKey } = recipient;
  const [a, b] = [sealMailboxV2(addrKey, publicKey, utf8('hola')), sealMailboxV2(addrKey, publicKey, utf8('hola'))];
  assert.equal(a.length, 4158);
  assert.notEqual(toHex(a.subarray(2, 1090)), toHex(b.subarray(2, 1090)));
  assert.notEqual(toHex(a.subarray(1090, 1122)), toHex(b.subarray(1090, 1122)));
  assert.notEqual(toHex(a.subarray(...COMMITMENT)), toHex(b.subarray(...COMMITMENT)));
  assert.deepEqual(openMailboxV2(seed, addrKey, a), utf8('hola'));
  assert.deepEqual(openMailboxV2(seed, addrKey, b), utf8('hola'));
  assert.ok(isEnvelopeV2(a));
  assert.throws(() => openMailboxV2(seed, new Uint8Array(32).fill(1), a), INVALID);
  assert.throws(() => openMailboxV2(new Uint8Array(32).fill(1), addrKey, a), INVALID);
  // The message is a copy of its own, not a view of the padded buffer.
  const opened = openMailboxV2(seed, addrKey, a);
  assert.equal(opened.byteLength, 4);
  assert.equal(opened.buffer.byteLength, 4);
});

test('v2: a given X25519 ephemeral secret puts its public key in the envelope', () => {
  const { seed, addrKey, publicKey } = recipient;
  const stampSecret = new Uint8Array(32).fill(0x24);
  const a = sealMailboxV2With(addrKey, publicKey, utf8('x'), stampSecret);
  const b = sealMailboxV2With(addrKey, publicKey, utf8('x'), stampSecret);
  assert.deepEqual(stampKeyOfEnvelopeV2(a), x25519PublicKey(stampSecret));
  assert.deepEqual(stampKeyOfEnvelopeV2(b), x25519PublicKey(stampSecret));
  assert.notEqual(toHex(a.subarray(2, 1090)), toHex(b.subarray(2, 1090)), 'the ML-KEM half is fresh each time');
  assert.deepEqual(openMailboxV2(seed, addrKey, a), utf8('x'));
  assert.equal(stampSecret[0], 0x24, 'the caller\'s secret is left alone');
});

test('v2: what is not an envelope of this version', () => {
  const { addrKey, publicKey } = recipient;
  const envelope = sealMailboxV2(addrKey, publicKey, utf8('x'));
  assert.equal(isEnvelopeV2(envelope.subarray(1)), false);
  assert.equal(stampKeyOfEnvelopeV2(envelope.subarray(1)), null);
  assert.equal(isEnvelopeV2(concatBytes(Uint8Array.of(1, 1), envelope.subarray(2))), false);
  assert.equal(isEnvelopeV2(concatBytes(Uint8Array.of(2, 2), envelope.subarray(2))), false);
  assert.equal(isEnvelopeV2(new Uint8Array(0)), false);
  const copy = stampKeyOfEnvelopeV2(Buffer.from(envelope))!;
  copy.fill(0);
  assert.equal(copy.buffer.byteLength, 32, 'a copy, not a view, of a Buffer too');
});

test('v2: usage errors', () => {
  const { seed, addrKey, publicKey } = recipient;
  assert.throws(() => sealMailboxV2(addrKey, publicKey, 'hola' as unknown as Uint8Array), TypeError);
  assert.throws(() => sealMailboxV2(addrKey.subarray(1), publicKey, utf8('x')), TypeError);
  assert.throws(() => sealMailboxV2(addrKey, publicKey.subarray(1), utf8('x')), INVALID_KEY);
  assert.throws(
    () => sealMailboxV2(addrKey, publicKey, new Uint8Array(MAX_PLAINTEXT_LENGTH_V2 + 1)),
    (error: unknown) => error instanceof MailboxCryptoError && error.code === 'too-large',
  );
  const envelope = sealMailboxV2(addrKey, publicKey, utf8('x'));
  assert.throws(() => openMailboxV2(seed.subarray(1), addrKey, envelope), INVALID_KEY);
  assert.throws(() => openMailboxV2(seed, addrKey.subarray(1), envelope), INVALID_KEY);
  assert.throws(() => kemPublicKey(seed.subarray(1)), INVALID_KEY);
});

test('v2: the largest message fits the largest envelope and opens', () => {
  const { seed, addrKey, publicKey } = recipient;
  const message = patternBytes(MAX_PLAINTEXT_LENGTH_V2);
  const envelope = sealMailboxV2(addrKey, publicKey, message);
  assert.equal(envelope.length, MAX_ENVELOPE_LENGTH);
  assert.ok(Buffer.from(openMailboxV2(seed, addrKey, envelope)).equals(message));
});

test('v2: the public API exports what the server needs and not the deterministic internals', () => {
  for (const name of [
    'sealMailboxV2', 'openMailboxV2', 'kemKeyHash', 'isUsableKemPublicKey', 'kemPublicKey', 'stampKeyOfEnvelopeV2',
    'isEnvelopeV2', 'envelopeLengthForV2', 'ENVELOPE_V2_STAMP_KEY_OFFSET', 'KEM_PUBLIC_KEY_LENGTH',
  ]) assert.ok(name in api, name);
  for (const name of ['sealPaddedV2', 'sealMailboxV2With', 'xwingEncapsulate', 'hpkeKeySchedule']) {
    assert.equal(name in api, false, name);
  }
});
