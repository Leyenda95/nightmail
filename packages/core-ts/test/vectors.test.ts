// The envelope and signature formats must not change without deliberately regenerating the
// vectors (they are shared by the server and the app's Rust core).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import {
  MAIL_VECTORS_FILE, REQUEST_AUTH_VECTORS_FILE, SENT_BATCH_VECTORS_FILE, SENT_COPY_VECTORS_FILE,
  computeMailVectors, computeRequestAuthVectors, computeSentBatchVectors, computeSentCopyVectors, mailBodyPattern,
} from '../scripts/vectors.ts';
import {
  canonicalHost, encodeRequest, envelopeLengthForV2, fromHex, isUsableKemPublicKey, isWithinTimeWindow, kemPublicKey,
  openMailboxV2, parseAuthHeaders, sealMailboxV2, toHex, verifyRequest,
} from '../src/index.ts';
import type { MailboxRequest } from '../src/index.ts';
import {
  MAIL_VERSION_1, MAIL_VERSION_4, MAX_MAIL_LENGTH, MailEncodingError, MailOpenError, declaredSender, encodeMailPayload, isE2eMail,
  openMail, openMailEnvelope, SentCopyError, isSentCopy, openSentCopy, sealMail, sealSentCopy, signMail, signSentCopy,
  isSentBatch, openSentBatch, sealSentBatch, sentBatchLength, signSentBatch,
} from '../src/mail.ts';
import type { MailParty, OutgoingMail, ReceivedMail, SenderResolver } from '../src/mail.ts';
import { ed25519Sign } from '../src/request-auth.ts';
import { concatBytes, uintBE } from '../src/bytes.ts';
import { X25519_LOW_ORDER, X25519_NON_CANONICAL } from './fixtures.ts';

type RequestAuthVectors = ReturnType<typeof computeRequestAuthVectors>;
type RequestJson = RequestAuthVectors['valid'][number]['request'];
type MailVectors = ReturnType<typeof computeMailVectors>;

const requestAuth: RequestAuthVectors = JSON.parse(readFileSync(REQUEST_AUTH_VECTORS_FILE, 'utf8'));
const mail: MailVectors = JSON.parse(readFileSync(MAIL_VECTORS_FILE, 'utf8'));

const x25519Keys: { lowOrder: string[]; nonCanonical: string[] } = JSON.parse(
  readFileSync(new URL('../../test-vectors/crypto/x25519-keys.json', import.meta.url), 'utf8'),
);

/** X-Wing keys for the mails of the vectors, which hold no envelope: the sealing is checked by opening it. */
const kemKeys = (byte: number) => {
  const seed = new Uint8Array(32).fill(byte);
  return { seed, publicKey: kemPublicKey(seed) };
};
const recipient = kemKeys(0x11), own = kemKeys(0x22);

const toRequest = (json: RequestJson): MailboxRequest => ({ ...json, addrKey: fromHex(json.addrKey), nonce: fromHex(json.nonce) });
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

test('the current code reproduces the stored signing vectors exactly', () => {
  assert.deepEqual(computeRequestAuthVectors(), requestAuth);
});

test('the current code reproduces the stored e2e mail vectors exactly', () => {
  assert.deepEqual(computeMailVectors(), mail);
});

test('the vectors use lowercase hex without 0x', () => {
  const hexFields = /^(.*Keys?|nonce|plaintext|.*Sha256|message|signature|payload|messageId)$/;
  let checked = 0;
  const walk = (value: unknown, field: string) => {
    if (Array.isArray(value)) value.forEach((item) => walk(item, field));
    else if (value !== null && typeof value === 'object') Object.entries(value).forEach(([k, v]) => walk(v, k));
    else if (typeof value === 'string' && hexFields.test(field)) {
      assert.match(value, /^(?:[0-9a-f]{2})*$/, field);
      checked++;
    }
  };
  walk(requestAuth, '');
  walk(mail, '');
  assert.ok(checked > 500, `only ${checked} fields were checked`);
});

test('the X25519 keys nothing may be sealed to are the ones of the fixtures, and make an X-Wing key unusable', () => {
  assert.deepEqual(x25519Keys.lowOrder, X25519_LOW_ORDER);
  assert.deepEqual(x25519Keys.nonCanonical, X25519_NON_CANONICAL);
  const unusable = [...x25519Keys.lowOrder, ...x25519Keys.nonCanonical];
  assert.equal(unusable.length, 9 + 5);
  for (const half of unusable) {
    const key = concatBytes(recipient.publicKey.subarray(0, 1184), fromHex(half));
    assert.equal(isUsableKemPublicKey(key), false, half);
    assert.throws(() => sealMailboxV2(new Uint8Array(32), key, new Uint8Array(1)), { code: 'invalid-key' }, half);
  }
});

test('signing: the valid ones verify and their message is the canonical encoding', () => {
  const authPublicKey = fromHex(requestAuth.auth.publicKey);
  assert.ok(requestAuth.valid.length >= 5);
  for (const { name, request, message, signature, headers } of requestAuth.valid) {
    assert.equal(toHex(encodeRequest(toRequest(request))), message, name);
    assert.equal(verifyRequest(authPublicKey, toRequest(request), fromHex(signature)), true, name);
    // The headers alone are enough to recover timestamp, nonce and signature.
    const credentials = parseAuthHeaders(headers);
    assert.ok(credentials, name);
    assert.equal(credentials.timestamp, request.timestamp, name);
    assert.equal(toHex(credentials.nonce), request.nonce, name);
    assert.equal(toHex(credentials.signature), signature, name);
  }
  assert.ok(requestAuth.valid.some((v) => v.request.path.length === 2048), 'there is a vector with the longest path');
  const first = requestAuth.valid[0]!;
  assert.equal(Object.values(requestAuth.encodingExample).join(''), first.message, 'the broken-down example is the first vector');
});

test('signing: the invalid ones are rejected and non-canonical requests are not encoded', () => {
  assert.ok(requestAuth.invalid.length >= 25);
  for (const { name, authPublicKey, request, signature } of requestAuth.invalid) {
    assert.equal(verifyRequest(fromHex(authPublicKey), toRequest(request), fromHex(signature)), false, name);
  }
  for (const { name, field, request } of requestAuth.rejectedRequests) {
    assert.throws(() => encodeRequest(toRequest(request)), { name: 'RequestEncodingError', field }, name);
  }
});

test('signing: rejected headers and host from the base URL', () => {
  const good = requestAuth.valid[0]!.headers;
  assert.ok(parseAuthHeaders(good));
  assert.ok(requestAuth.rejectedHeaders.length >= 10);
  for (const { name, header, value } of requestAuth.rejectedHeaders) {
    assert.equal(parseAuthHeaders({ ...good, [header]: value }), null, name);
  }
  for (const { baseUrl, host } of requestAuth.hosts) assert.equal(canonicalHost(baseUrl), host, baseUrl);
  assert.ok(requestAuth.rejectedBaseUrls.length >= 3);
  for (const baseUrl of requestAuth.rejectedBaseUrls) {
    assert.throws(() => canonicalHost(baseUrl), { name: 'RequestEncodingError', field: 'host' }, baseUrl);
  }
});

test('signing: the stored time window', () => {
  for (const { timestamp, now, toleranceSeconds, accepted } of requestAuth.timeWindow) {
    assert.equal(isWithinTimeWindow(timestamp, now, toleranceSeconds), accepted, `${timestamp - now} ± ${toleranceSeconds}`);
  }
});

// ---------- End-to-end mail (README §4), through the public API ----------

type PartyJson = { addrKey: string; address: string };
type MailJson = {
  messageId: string; date: number; sender: PartyJson; recipients: PartyJson[]; inReplyTo: string | null; subject: string;
}
  & ({ body: string } | { bodyPattern: string; bodyLength: number });

const toParty = (json: PartyJson): MailParty => ({ addrKey: fromHex(json.addrKey), address: json.address });
const toMail = (json: MailJson): OutgoingMail => ({
  messageId: fromHex(json.messageId), date: json.date, sender: toParty(json.sender), recipients: json.recipients.map(toParty),
  inReplyTo: json.inReplyTo === null ? null : fromHex(json.inReplyTo), subject: json.subject,
  body: 'body' in json ? json.body : mailBodyPattern(json.bodyLength),
});

/** The directory as the chain gives it: a key only for a registered addrKey with its own address text. */
const directory: SenderResolver = (addrKey, address) => {
  const entry = mail.directory.find((e) => e.addrKey === toHex(addrKey) && e.address === address);
  return entry ? fromHex(entry.authPublicKey) : null;
};

const expectedReceived = (json: MailJson, senderVerified: boolean): ReceivedMail => {
  const { messageId, date, sender, recipients, inReplyTo, subject, body } = toMail(json);
  return { messageId, date, sender, recipients, inReplyTo: inReplyTo ?? null, subject, body, senderVerified };
};

const isOpenError = (e: unknown) => e instanceof MailOpenError && e.code === 'invalid' && e.message === 'invalid mail';

test('e2e mail: the stored example is the first valid payload, field by field', () => {
  assert.equal(Object.values(mail.encodingExample).join(''), mail.valid[0]!.payload);
  assert.equal(mail.constants.fixedLength, 160);
  assert.ok(mail.valid.some((v) => v.mail.recipients.length === mail.constants.maxRecipients), 'a mail to the most recipients');
  assert.ok(mail.valid.some((v) => v.mail.inReplyTo !== null), 'there is a vector of a mail that answers another');
  assert.ok(mail.valid.some((v) => v.payloadLength + 64 === MAX_MAIL_LENGTH), 'there is a vector of the largest mail');
});

test('e2e mail: every valid vector is reproduced and opens with the sender verified', () => {
  const authSecretKey = fromHex(mail.sender.authSecretKey);
  for (const v of mail.valid) {
    const outgoing = toMail(v.mail);
    const payload = encodeMailPayload(outgoing);
    assert.equal(payload.length, v.payloadLength, v.name);
    assert.equal(sha256(payload), v.payloadSha256, v.name);
    if (v.payload !== undefined) assert.equal(toHex(payload), v.payload, v.name);
    const entry = mail.directory.find((e) => e.addrKey === v.mail.sender.addrKey);
    assert.equal(entry?.authPublicKey, mail.sender.authPublicKey, `${v.name}: signed with the sender key`);
    assert.deepEqual(signMail(authSecretKey, outgoing), concatBytes(payload, fromHex(v.signature)), v.name);
    const me = toParty(v.me);
    const envelope = sealMail(authSecretKey, me.addrKey, recipient.publicKey, outgoing);
    assert.equal(envelope.length, v.envelopeLength, v.name);
    const received = openMailEnvelope(recipient.seed, envelope, me, directory);
    assert.deepEqual(received, expectedReceived(v.mail, true), v.name);
  }
});

test('e2e mail: a version 0x04 mail (one recipient, as apps 0.4.x wrote it) still opens with the sender verified', () => {
  assert.equal(mail.constants.version4, MAIL_VERSION_4);
  assert.ok(mail.version4.length >= 3);
  for (const v of mail.version4) {
    const plaintext = fromHex(v.plaintext);
    assert.equal(plaintext[mail.constants.magic.length], MAIL_VERSION_4, v.name);
    assert.deepEqual(openMail(plaintext, toParty(v.mail.recipients[0]!), directory), expectedReceived(v.mail, true), v.name);
  }
});

test('e2e mail: a version 0x01 mail (no inReplyTo) still opens with the sender verified', () => {
  assert.equal(mail.constants.version1, MAIL_VERSION_1);
  assert.ok(mail.version1.length >= 3);
  for (const v of mail.version1) {
    const me = toParty(v.mail.recipients[0]!);
    const plaintext = fromHex(v.plaintext);
    assert.equal(plaintext[mail.constants.magic.length], MAIL_VERSION_1, v.name);
    assert.deepEqual(openMail(plaintext, me, directory), expectedReceived(v.mail, true), v.name);
    assert.equal(openMail(plaintext, me, directory).inReplyTo, null, v.name);
  }
});

test('e2e mail: the unverified vectors open, with senderVerified = false and the claimed sender', () => {
  const me = toParty(mail.recipient);
  assert.ok(mail.unverified.length >= 15);
  for (const v of mail.unverified) {
    const plaintext = fromHex(v.plaintext);
    assert.equal(isE2eMail(plaintext), true, v.name);
    assert.deepEqual(openMail(plaintext, me, directory), expectedReceived(v.mail, false), v.name);
    assert.deepEqual(declaredSender(plaintext), toParty(v.mail.sender), v.name);
  }
  assert.ok(mail.unverified.some((v) => !v.mail.sender.address.endsWith('@nightmail.local')), 'a sender in another domain');
});

test('e2e mail: a key with a small-order component gets the stored verdict (no cofactor)', () => {
  const me = toParty(mail.recipient);
  assert.deepEqual(mail.mixedOrderKey.map((v) => v.senderVerified), [true, false]);
  for (const v of mail.mixedOrderKey) {
    assert.deepEqual(openMail(fromHex(v.plaintext), me, directory), expectedReceived(v.mail, v.senderVerified), v.name);
  }
});

test('e2e mail: the open failures and the oversized mail are rejected with the same error', () => {
  const me = toParty(mail.recipient);
  assert.ok(mail.openFailures.length >= 25);
  for (const v of mail.openFailures) {
    assert.throws(() => openMail(fromHex(v.plaintext), me, directory), isOpenError, v.name);
    assert.throws(() => declaredSender(fromHex(v.plaintext)), isOpenError, v.name);
  }
  // The largest mail that can be encoded plus one body byte, signed like any other.
  const o = mail.openFailureOversized;
  const outgoing = toMail(o.mail);
  const fits = encodeMailPayload({ ...outgoing, body: outgoing.body.slice(0, -1) });
  const bodyStart = fits.length - (outgoing.body.length - 1);
  const payload = concatBytes(
    fits.subarray(0, bodyStart - 4), uintBE(outgoing.body.length, 4), fits.subarray(bodyStart),
    new TextEncoder().encode(outgoing.body.slice(-1)),
  );
  const domain = new TextEncoder().encode(mail.constants.signatureDomain);
  const plaintext = concatBytes(payload, ed25519Sign(fromHex(mail.sender.authSecretKey), concatBytes(domain, payload)));
  assert.equal(plaintext.length, o.plaintextLength);
  assert.equal(sha256(plaintext), o.plaintextSha256);
  assert.throws(() => openMail(plaintext, me, directory), isOpenError);
});

test('e2e mail: the encode failures are refused, naming the field, and repairing that field fixes them', () => {
  const valid = toMail(mail.valid[0]!.mail);
  assert.ok(mail.encodeFailures.length >= 25);
  for (const v of mail.encodeFailures) {
    // The `recipient` field is the list: repaired by putting back the valid list.
    const repaired = (v.field === 'recipient' ? 'recipients' : v.field) as keyof OutgoingMail;
    const broken = toMail(v.mail);
    assert.throws(() => encodeMailPayload(broken), (e) => e instanceof MailEncodingError && e.field === v.field, v.name);
    assert.doesNotThrow(() => encodeMailPayload({ ...broken, [repaired]: valid[repaired] }), v.name);
  }
});

test('e2e mail: subject and body accept a code point exactly as the stored rules say', () => {
  const base = toMail(mail.valid[0]!.mail);
  const deceptive = (cp: number) => mail.constants.deceptiveCharacters.some(([first, last]) => cp >= first! && cp <= last!);
  const encodes = (change: Partial<OutgoingMail>) => {
    try {
      encodeMailPayload({ ...base, ...change });
      return true;
    } catch {
      return false;
    }
  };
  // Every BMP code point (the listed ones all are), and one in every 256 above it.
  for (let cp = 0; cp <= 0x10ffff; cp += cp < 0x10000 ? 1 : 0x100) {
    if (cp >= 0xd800 && cp <= 0xdfff) continue;
    const ch = String.fromCodePoint(cp);
    const subjectOk = cp >= 0x20 && cp !== 0x7f && cp !== 0x2028 && cp !== 0x2029 && !deceptive(cp);
    const bodyOk = (cp >= 0x20 || cp === 0x09 || cp === 0x0a || cp === 0x0d) && cp !== 0x7f && !deceptive(cp);
    assert.equal(encodes({ subject: `a${ch}` }), subjectOk, `subject U+${cp.toString(16)}`);
    assert.equal(encodes({ body: `a${ch}` }), bodyOk, `body U+${cp.toString(16)}`);
  }
  // A byte order mark only as the first character of the body.
  assert.equal(encodes({ body: '﻿a' }), true);
  assert.equal(encodes({ subject: '﻿a' }), false);
});

// ---------- Sent copies (README §4.7) ----------

type SentCopyVectors = ReturnType<typeof computeSentCopyVectors>;
const sentCopy: SentCopyVectors = JSON.parse(readFileSync(SENT_COPY_VECTORS_FILE, 'utf8'));
const copyError = (code: string) => (e: unknown) => e instanceof SentCopyError && e.code === code;

test('the current code reproduces the stored sent-copy vectors exactly', () => {
  assert.deepEqual(computeSentCopyVectors(), sentCopy);
});

test('sent copy: every valid vector is reproduced, opens at its own address and is no mail to anyone', () => {
  const authSecretKey = fromHex(sentCopy.sender.authSecretKey);
  const authPublicKey = fromHex(sentCopy.sender.authPublicKey);
  assert.equal(sentCopy.constants.overhead, 78);
  assert.ok(sentCopy.valid.some((v) => v.plaintextLength === MAX_MAIL_LENGTH + 78), 'there is a copy of the largest mail');
  for (const v of sentCopy.valid) {
    const outgoing = toMail(v.mail);
    const plaintext = signSentCopy(authSecretKey, outgoing);
    assert.equal(plaintext.length, v.plaintextLength, v.name);
    assert.equal(sha256(plaintext), v.plaintextSha256, v.name);
    if (v.plaintext !== undefined) assert.equal(toHex(plaintext), v.plaintext, v.name);
    const envelope = sealSentCopy(authSecretKey, fromHex(v.me), own.publicKey, outgoing);
    assert.equal(envelope.length, v.envelopeLength, v.name);
    const opened = openMailboxV2(own.seed, fromHex(v.me), envelope);
    assert.equal(isSentCopy(opened), true, v.name);
    const { senderVerified: _, ...expected } = expectedReceived(v.mail, true);
    assert.deepEqual(openSentCopy(opened, fromHex(v.me), authPublicKey), expected, v.name);
    // A reader of mail alone takes it for a mail of an unknown version.
    assert.throws(() => openMail(opened, outgoing.sender, directory), isOpenError, v.name);
  }
});

test('sent copy: a copy holding a version 0x01 mail is still taken', () => {
  const authPublicKey = fromHex(sentCopy.sender.authPublicKey);
  assert.ok(sentCopy.version1.length >= 1);
  for (const v of sentCopy.version1) {
    const { senderVerified: _, ...expected } = expectedReceived(v.mail, true);
    assert.deepEqual(openSentCopy(fromHex(v.plaintext), fromHex(v.me), authPublicKey), expected, v.name);
  }
});

test('sent copy: the forged ones are refused as forged and the invalid ones as invalid', () => {
  const authPublicKey = fromHex(sentCopy.sender.authPublicKey);
  assert.ok(sentCopy.forged.length >= 8 && sentCopy.invalid.length >= 10);
  for (const v of sentCopy.forged) {
    assert.throws(() => openSentCopy(fromHex(v.plaintext), fromHex(v.me), authPublicKey), copyError('forged'), v.name);
  }
  const me = fromHex(sentCopy.sender.addrKey);
  for (const v of sentCopy.invalid) {
    assert.throws(() => openSentCopy(fromHex(v.plaintext), me, authPublicKey), copyError('invalid'), v.name);
  }
});

test('sent copy: sealing uses fresh randomness and a mail is never a copy', () => {
  const v = sentCopy.valid[0]!;
  const outgoing = toMail(v.mail);
  const authSecretKey = fromHex(sentCopy.sender.authSecretKey);
  const [a, b] = [0, 1].map(() => sealSentCopy(authSecretKey, fromHex(v.me), own.publicKey, outgoing));
  assert.notEqual(toHex(a!), toHex(b!));
  assert.equal(toHex(openMailboxV2(own.seed, fromHex(v.me), a!)), v.plaintext);
  assert.equal(isSentCopy(signMail(authSecretKey, outgoing)), false);
});

// ---------- Sent batches (README §4.8) ----------

type SentBatchVectors = ReturnType<typeof computeSentBatchVectors>;
const sentBatch: SentBatchVectors = JSON.parse(readFileSync(SENT_BATCH_VECTORS_FILE, 'utf8'));
const batchKeys = {
  authSecretKey: fromHex(sentBatch.sender.authSecretKey),
  authPublicKey: fromHex(sentBatch.sender.authPublicKey),
};
const asSentCopy = (json: MailJson) => {
  const { senderVerified: _, ...mail } = expectedReceived(json, true);
  return mail;
};

test('the current code reproduces the stored sent-batch vectors exactly', () => {
  assert.deepEqual(computeSentBatchVectors(), sentBatch);
});

test('sent batch: every valid vector is reproduced, opens whole at its own address and is no mail nor copy', () => {
  const { authSecretKey, authPublicKey } = batchKeys;
  assert.equal(sentBatch.constants.overhead, 81);
  assert.equal(sentBatch.constants.entryOverhead, 5);
  assert.ok(sentBatch.valid.some((v) => v.plaintextLength === MAX_MAIL_LENGTH + 86), 'there is a batch of the largest mail');
  for (const v of sentBatch.valid) {
    const mails = v.mails.map(toMail);
    const plaintext = signSentBatch(authSecretKey, mails);
    assert.equal(plaintext.length, v.plaintextLength, v.name);
    assert.equal(plaintext.length, sentBatchLength(mails.map((mail) => signMail(authSecretKey, mail).length)), v.name);
    assert.equal(sha256(plaintext), v.plaintextSha256, v.name);
    if (v.plaintext !== undefined) assert.equal(toHex(plaintext), v.plaintext, v.name);
    const envelope = sealSentBatch(authSecretKey, fromHex(v.me), own.publicKey, mails);
    assert.equal(envelope.length, v.envelopeLength, v.name);
    const opened = openMailboxV2(own.seed, fromHex(v.me), envelope);
    assert.equal(isSentBatch(opened) && !isSentCopy(opened), true, v.name);
    const expected = { mails: v.mails.map(asSentCopy), opaque: false };
    assert.deepEqual(openSentBatch(opened, fromHex(v.me), authPublicKey), expected, v.name);
    // Readers of mail alone, or of single copies, refuse it.
    assert.throws(() => openMail(opened, mails[0]!.sender, directory), isOpenError, v.name);
    assert.throws(() => openSentCopy(opened, fromHex(v.me), authPublicKey), copyError('invalid'), v.name);
  }
});

test('sent batch: a batch of one mail is padded like the mail, with no floor', () => {
  const { authSecretKey } = batchKeys;
  for (const v of sentBatch.valid.filter((v) => v.mails.length === 1)) {
    const mailLength = signMail(authSecretKey, toMail(v.mails[0]!)).length;
    assert.equal(v.envelopeLength, envelopeLengthForV2(mailLength), v.name);
  }
  assert.equal(sentBatch.valid[0]!.envelopeLength, envelopeLengthForV2(0), 'a short mail stays in the smallest bucket');
});

test('sent batch: the partial ones give their good mails and say opaque', () => {
  const { authPublicKey } = batchKeys;
  assert.ok(sentBatch.partial.length >= 8);
  for (const v of sentBatch.partial) {
    const batch = openSentBatch(fromHex(v.plaintext), fromHex(v.me), authPublicKey);
    assert.deepEqual(batch.mails.map((mail) => toHex(mail.messageId)), v.taken, v.name);
    assert.equal(batch.opaque, true, v.name);
  }
});

test('sent batch: the forged ones are refused as forged and the invalid ones as invalid', () => {
  const { authPublicKey } = batchKeys;
  assert.ok(sentBatch.forged.length >= 7 && sentBatch.invalid.length >= 15);
  for (const v of sentBatch.forged) {
    assert.throws(() => openSentBatch(fromHex(v.plaintext), fromHex(v.me), authPublicKey), copyError('forged'), v.name);
  }
  const me = fromHex(sentBatch.sender.addrKey);
  for (const v of sentBatch.invalid) {
    assert.throws(() => openSentBatch(fromHex(v.plaintext), me, authPublicKey), copyError('invalid'), v.name);
  }
});

test('sent batch: 500 mails go and come back in order, no mail is refused, every seal is fresh', () => {
  const { authSecretKey, authPublicKey } = batchKeys;
  const base = toMail(sentBatch.valid[0]!.mails[0]!);
  const mails = Array.from({ length: 500 }, (_, i) => ({
    ...base, messageId: concatBytes(base.messageId.subarray(0, 14), uintBE(i, 2)), subject: `Correo ${i}`,
  }));
  const envelope = sealSentBatch(authSecretKey, base.sender.addrKey, own.publicKey, mails);
  const batch = openSentBatch(openMailboxV2(own.seed, base.sender.addrKey, envelope), base.sender.addrKey, authPublicKey);
  assert.equal(batch.opaque, false);
  assert.deepEqual(batch.mails.map((mail) => mail.subject), mails.map((mail) => mail.subject));
  assert.throws(() => signSentBatch(authSecretKey, []), RangeError);
  const [a, b] = [0, 1].map(() => sealSentBatch(authSecretKey, base.sender.addrKey, own.publicKey, mails.slice(0, 1)));
  assert.notEqual(toHex(a!), toHex(b!), 'fresh randomness');
});
