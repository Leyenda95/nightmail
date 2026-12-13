// End-to-end mail between NightMail addresses (`nightmail:e2e`). Spec and vectors in
// packages/test-vectors/crypto/README.md §4:
//
//   payload   = "nightmail:e2e" (13) ‖ version (1) = 0x05 ‖ messageId (16) ‖ u64be(date)
//               ‖ sender addrKey (32) ‖ u8(len) ‖ sender address
//               ‖ u8(n) ‖ n × (recipient addrKey (32) ‖ u8(len) ‖ recipient address)   (1 ≤ n ≤ 10)
//               ‖ u16be(p) ‖ p zero bytes (the list padded by tiers)
//               ‖ inReplyTo (16, all zeros: answers none)
//               ‖ u16be(len) ‖ subject ‖ u32be(len) ‖ body
//   Version 0x04 (one recipient, no count and no padding) and 0x01 (also without inReplyTo) are
//   still read and never written.
//   signature = Ed25519(sender auth key, "nightmail:mail-sig:v1" ‖ payload)
//   mail      = payload ‖ signature (64), signed once and sealed whole in a mailbox envelope of its
//               own to each recipient's encPk (never the same envelope in two mailboxes)
//
// Anyone can encrypt to a public encPk (the server included), so only the signature inside the
// envelope says who wrote the mail. It covers the recipients too: a mail signed for some addresses
// does not verify when someone re-seals it to another.
//
// Receiving, with the sender looked up in the registry (asynchronous) between decrypting and verifying:
//
//   const plaintext = openMailbox(encSecretKey, envelope);   // not isE2eMail: a MIME message
//   const declared = declaredSender(plaintext);              // as written, not checked
//   const answer = await lookUpSender(declared);             // Uint8Array | null | SENDER_UNAVAILABLE
//   const mail = openMail(plaintext, me, senderResolverFor(declared, answer));
//   // MailOpenError with code 'sender-unavailable': keep the envelope and open it again later.
import { randomBytes, verify } from 'node:crypto';
import { concatBytes, uintBE, withWiped } from './bytes.ts';
import { KEY_LENGTH, isLowOrderEd25519PublicKey, isUsableAuthPublicKey, publicKeyObject } from './keys.ts';
import { NONCE_LENGTH, openMailbox, sealMailboxDeterministic } from './mailbox.ts';
import { MAX_PLAINTEXT_LENGTH } from './padding.ts';
import type { SealRandomness } from './mailbox.ts';
import { ADDR_KEY_LENGTH, SIGNATURE_LENGTH, ed25519Sign } from './request-auth.ts';

export const MAIL_MAGIC = 'nightmail:e2e';
/** The mail version written: a list of recipients. `0x02` and `0x03` are the sent copy and the sent batch. */
export const MAIL_VERSION = 0x05;
/** One recipient, with `inReplyTo` (app 0.4.x): still read, never written. */
export const MAIL_VERSION_4 = 0x04;
/** The first mail version, one recipient and without `inReplyTo`: still read, never written. */
export const MAIL_VERSION_1 = 0x01;
/** Most recipients of one mail. */
export const MAX_RECIPIENTS = 10;
/**
 * The recipient list is padded with zeros to at least `tier × RECIPIENT_PADDING_UNIT` bytes, the
 * tier being the first of these at or above the number of recipients. The reader only requires zeros.
 */
export const RECIPIENT_TIERS = [1, 4, MAX_RECIPIENTS] as const;
/** Bytes of one recipient entry with an address of 63 characters: the padding unit. */
export const RECIPIENT_PADDING_UNIT = 96;
/** Signing domain, distinct from the request one (`nightmail:mailbox-api:v1`) although the key is the same. */
export const MAIL_SIGNATURE_DOMAIN = 'nightmail:mail-sig:v1';
export const MESSAGE_ID_LENGTH = 16;
export const MAX_SUBJECT_LENGTH = 1024;
/** Largest encoded mail (payload and signature), the same 25 MiB the SMTP ingress accepts. */
export const MAX_MAIL_LENGTH = 25 * 1024 * 1024;
/**
 * Payload and signature without the variable fields (sender text, recipient list and its padding,
 * subject and body), as written (`MAIL_VERSION`).
 */
export const MAIL_FIXED_LENGTH =
  13 + 1 + MESSAGE_ID_LENGTH + 8 + (ADDR_KEY_LENGTH + 1) + 1 + 2 + MESSAGE_ID_LENGTH + 2 + 4 + SIGNATURE_LENGTH;
/** One recipient entry without its address text. */
const RECIPIENT_ENTRY_OVERHEAD = ADDR_KEY_LENGTH + 1;
/** Latest date (9999-12-31 23:59:59 UTC): any later one cannot be shown as a normal calendar date. */
export const MAX_MAIL_DATE = 253402300799;

const MAGIC_BYTES = new TextEncoder().encode(MAIL_MAGIC);
const DOMAIN_BYTES = new TextEncoder().encode(MAIL_SIGNATURE_DOMAIN);
/** `inReplyTo` of a mail that answers none. */
const NO_REPLY = new Uint8Array(MESSAGE_ID_LENGTH);
// Lowercase ASCII as `normalizeName` produces it, so comparing two addresses is comparing bytes.
const ADDRESS = /^[a-z0-9._-]{1,64}@[a-z0-9.-]{1,190}$/;
// With the `u` flag, `\p{Cs}` only matches unpaired surrogates, which TextEncoder would silently turn into U+FFFD.
const LONE_SURROGATE = /\p{Cs}/u;
// `ignoreBOM` keeps a leading U+FEFF: the decoded text must be exactly the signed bytes.
const UTF8 = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });

/** An address as written in the mail: its addrKey and its text (`name@domain`). */
export type MailParty = { addrKey: Uint8Array; address: string };

export type OutgoingMail = {
  /** 16 random bytes; the recipient drops a second mail with the same sender and id. */
  messageId: Uint8Array;
  /**
   * Unix seconds, 0 to `MAX_MAIL_DATE`. Never the raw local clock: the server time of the sending
   * address (README §4.3), since a clock offset shared by all of a user's addresses would link them.
   */
  date: number;
  sender: MailParty;
  /** 1 to `MAX_RECIPIENTS`, none twice, in the order written: each gets this same mail and sees the others. */
  recipients: MailParty[];
  /**
   * The `messageId` of the mail this one answers, received at or sent from the same address (never
   * one of another address of ours). Absent or `null`: it answers none. Never all zeros.
   */
  inReplyTo?: Uint8Array | null;
  subject: string;
  body: string;
};

export type MailField = 'messageId' | 'date' | 'sender' | 'recipient' | 'inReplyTo' | 'subject' | 'body';

/** A mail that cannot be built. The message names the field, never its value. */
export class MailEncodingError extends Error {
  readonly field: MailField;

  constructor(field: MailField) {
    super(`invalid mail field: ${field}`);
    this.name = 'MailEncodingError';
    this.field = field;
  }
}

/**
 * Why a mail cannot be opened now: `invalid` (the envelope does not open or does not hold a valid e2e
 * mail; it never says which check failed) or `sender-unavailable` (the resolver could not answer: open
 * it again later, it is not marked unverified). A bad signature is not an error (see `openMail`).
 */
export type MailOpenErrorCode = 'invalid' | 'sender-unavailable';

export class MailOpenError extends Error {
  readonly code: MailOpenErrorCode;

  constructor(code: MailOpenErrorCode = 'invalid') {
    super(code === 'invalid' ? 'invalid mail' : 'sender check unavailable');
    this.name = 'MailOpenError';
    this.code = code;
  }
}

export type ReceivedMail = {
  messageId: Uint8Array;
  /**
   * Set by the sender and checked by nobody, even when the sender is verified: show and sort mail by
   * the time it arrived, never by this.
   */
  date: number;
  /** As written in the mail. Only `senderVerified` says whether it is true. */
  sender: MailParty;
  /** The signature is valid, by the sender's on-chain key, and the mail was signed for this address. */
  senderVerified: boolean;
  /**
   * Every recipient as the sender wrote them (one for versions 0x01 and 0x04). Only this address
   * was checked; the others are the sender's word.
   */
  recipients: MailParty[];
  /**
   * The `messageId` of the mail it answers, as the sender wrote it: a link to follow only within
   * the same address and correspondent. `null` for a version `0x01` mail.
   */
  inReplyTo: Uint8Array | null;
  subject: string;
  body: string;
};

/** A resolver's answer when it cannot tell right now (the registry cannot be read, or not recently enough). */
export const SENDER_UNAVAILABLE = 'sender-unavailable';

/**
 * What a sender resolver answers: the sender's on-chain auth key, `null` ("not that sender") or
 * `SENDER_UNAVAILABLE` ("cannot tell now": `openMail` throws `MailOpenError` 'sender-unavailable').
 */
export type SenderLookup = Uint8Array | null | typeof SENDER_UNAVAILABLE;

/**
 * Gets the declared sender's addrKey and address text. It must return a key only if that text
 * resolves, with the same resolution used to send (domain exactly the configured one, an
 * alias-shaped local part only as an alias and by its full text, any other as the mailbox
 * `H(name)`, reserved names never), to that same addrKey, both compared byte for byte with the ones
 * found. A check of the local part alone would accept `name@other.domain`. The signature proves who
 * holds the key, not that the address text belongs to it.
 */
export type SenderResolver = (addrKey: Uint8Array, address: string) => SenderLookup;

export const isMailAddress = (address: unknown): address is string => typeof address === 'string' && ADDRESS.test(address);

const isText = (value: unknown): value is string => typeof value === 'string' && !LONE_SURROGATE.test(value);
/**
 * Characters that change how a text looks without being seen (README §4.2): C1 controls; the
 * bidirectional marks, embeddings, overrides and isolates, which can show `fdp.exe` as `exe.pdf`; and
 * the invisible spaces, joiners and operators that hide text or make two different texts look the
 * same. ZWNJ and ZWJ (U+200C, U+200D) are allowed: Persian, Indic scripts and emoji sequences need
 * them, and they neither reorder nor hide text. All are in the BMP, so UTF-16 code units suffice.
 */
const isDeceptive = (unit: number) =>
  (unit >= 0x80 && unit <= 0x9f) || unit === 0x61c || unit === 0x200b || unit === 0x200e || unit === 0x200f
  || (unit >= 0x202a && unit <= 0x202e) || (unit >= 0x2060 && unit <= 0x206f) || unit === 0xfeff;
/**
 * A single line: no C0 controls (line breaks included), DEL, line or paragraph separators (U+2028,
 * U+2029) nor `isDeceptive` characters.
 */
function isSubject(subject: string): boolean {
  for (let i = 0; i < subject.length; i++) {
    const unit = subject.charCodeAt(i);
    if (unit < 0x20 || unit === 0x7f || unit === 0x2028 || unit === 0x2029 || isDeceptive(unit)) return false;
  }
  return true;
}
/**
 * Tab, line feed and carriage return are the only controls; no DEL nor `isDeceptive` characters,
 * except a byte order mark (U+FEFF) as the very first character, kept as is.
 */
function isBody(body: string): boolean {
  for (let i = body.charCodeAt(0) === 0xfeff ? 1 : 0; i < body.length; i++) {
    const unit = body.charCodeAt(i);
    const control = unit < 0x20 && unit !== 0x09 && unit !== 0x0a && unit !== 0x0d;
    if (control || unit === 0x7f || isDeceptive(unit)) return false;
  }
  return true;
}
const isDate = (date: unknown): date is number =>
  typeof date === 'number' && Number.isSafeInteger(date) && date >= 0 && date <= MAX_MAIL_DATE;

function party(value: MailParty | undefined, field: 'sender' | 'recipient'): Uint8Array {
  const { addrKey, address } = value ?? {};
  if (!(addrKey instanceof Uint8Array) || addrKey.length !== ADDR_KEY_LENGTH || !isMailAddress(address)) {
    throw new MailEncodingError(field);
  }
  return concatBytes(addrKey, uintBE(address.length, 1), new TextEncoder().encode(address));
}

const sameKey = (a: Uint8Array, b: Uint8Array) => a.length === b.length && a.every((byte, i) => byte === b[i]);

/** 1 to `MAX_RECIPIENTS` recipients, none twice (by addrKey or by text). */
function isRecipientList(recipients: MailParty[]): boolean {
  return recipients.length >= 1 && recipients.length <= MAX_RECIPIENTS
    && recipients.every((r, i) => recipients.slice(0, i).every(o => !sameKey(o.addrKey, r.addrKey) && o.address !== r.address));
}

/** The zero bytes the writer puts after a list whose address texts have these lengths. */
export function recipientPadding(addressLengths: number[]): number {
  const entries = addressLengths.reduce((n, length) => n + RECIPIENT_ENTRY_OVERHEAD + length, 0);
  const tier = RECIPIENT_TIERS.find(t => t >= addressLengths.length) ?? MAX_RECIPIENTS;
  return Math.max(0, tier * RECIPIENT_PADDING_UNIT - entries);
}

/** Bytes of a mail as `signMail` writes it, signature included, from the byte lengths of its texts. */
export function mailLength(sender: number, recipients: number[], subject: number, body: number): number {
  return MAIL_FIXED_LENGTH + sender + recipientPadding(recipients) + subject + body
    + recipients.reduce((n, length) => n + RECIPIENT_ENTRY_OVERHEAD + length, 0);
}

/** Bytes that get signed after the domain. Throws `MailEncodingError` if a field breaks the rules. */
export function encodeMailPayload(mail: OutgoingMail): Uint8Array {
  const { messageId, date, subject, body } = mail;
  if (!(messageId instanceof Uint8Array) || messageId.length !== MESSAGE_ID_LENGTH) throw new MailEncodingError('messageId');
  if (!isDate(date)) throw new MailEncodingError('date');
  const sender = party(mail.sender, 'sender');
  const list = mail.recipients;
  if (!Array.isArray(list)) throw new MailEncodingError('recipient');
  const recipients = list.map(r => party(r, 'recipient'));
  if (!isRecipientList(list)) throw new MailEncodingError('recipient');
  const padding = recipientPadding(list.map(r => r.address.length));
  const inReplyTo = mail.inReplyTo ?? NO_REPLY;
  if (!(inReplyTo instanceof Uint8Array) || inReplyTo.length !== MESSAGE_ID_LENGTH
    || (mail.inReplyTo != null && inReplyTo.every(byte => byte === 0))) {
    throw new MailEncodingError('inReplyTo');
  }
  if (!isText(subject) || !isSubject(subject)) throw new MailEncodingError('subject');
  const subjectBytes = new TextEncoder().encode(subject);
  if (subjectBytes.length > MAX_SUBJECT_LENGTH) throw new MailEncodingError('subject');
  if (!isText(body) || !isBody(body)) throw new MailEncodingError('body');
  const bodyBytes = new TextEncoder().encode(body);
  const length = mailLength(
    mail.sender.address.length, list.map(r => r.address.length), subjectBytes.length, bodyBytes.length,
  );
  // The body is the only field with no limit of its own.
  if (length > MAX_MAIL_LENGTH) throw new MailEncodingError('body');
  return concatBytes(
    MAGIC_BYTES, Uint8Array.of(MAIL_VERSION), messageId, uintBE(date, 8), sender,
    Uint8Array.of(list.length), ...recipients, uintBE(padding, 2), new Uint8Array(padding), inReplyTo,
    uintBE(subjectBytes.length, 2), subjectBytes, uintBE(bodyBytes.length, 4), bodyBytes,
  );
}

/** `payload ‖ signature`: the plaintext that goes inside the envelope. */
export function signMail(authSecretKey: Uint8Array, mail: OutgoingMail): Uint8Array {
  const payload = encodeMailPayload(mail);
  return concatBytes(payload, ed25519Sign(authSecretKey, concatBytes(DOMAIN_BYTES, payload)));
}

/**
 * A mail already signed (`signMail`) sealed to one recipient's encPk with fresh randomness: every
 * recipient gets an envelope of its own.
 */
export function sealSigned(recipientEncPublicKey: Uint8Array, signed: Uint8Array): Uint8Array {
  const randomness = { ephemeralSecretKey: randomBytes(KEY_LENGTH), nonce: randomBytes(NONCE_LENGTH) };
  return withWiped(randomness.ephemeralSecretKey, () => sealMailboxDeterministic(recipientEncPublicKey, signed, randomness));
}

/** Deterministic variant of `sealMail` for test vectors. Not the default API. */
export function sealMailDeterministic(
  authSecretKey: Uint8Array, recipientEncPublicKey: Uint8Array, mail: OutgoingMail, randomness: SealRandomness,
): Uint8Array {
  const signed = signMail(authSecretKey, mail);
  return withWiped(signed, () => sealMailboxDeterministic(recipientEncPublicKey, signed, randomness));
}

/**
 * Signs the mail with the sender address's auth key and seals it to the recipient's encPk. Throws
 * `MailEncodingError` for a field that breaks the rules and `MailboxCryptoError` (`invalid-key`)
 * for an encPk that cannot receive mail.
 */
export function sealMail(authSecretKey: Uint8Array, recipientEncPublicKey: Uint8Array, mail: OutgoingMail): Uint8Array {
  const randomness = { ephemeralSecretKey: randomBytes(KEY_LENGTH), nonce: randomBytes(NONCE_LENGTH) };
  return withWiped(
    randomness.ephemeralSecretKey, () => sealMailDeterministic(authSecretKey, recipientEncPublicKey, mail, randomness),
  );
}

/** Does this decrypted envelope hold an end-to-end mail (of any version) rather than a MIME message? */
export function isE2eMail(plaintext: Uint8Array): boolean {
  return plaintext.length >= MAGIC_BYTES.length && MAGIC_BYTES.every((byte, i) => plaintext[i] === byte);
}

class Reader {
  private offset = 0;
  private readonly bytes: Uint8Array;

  constructor(bytes: Uint8Array) {
    this.bytes = bytes;
  }

  take(length: number): Uint8Array {
    if (length > this.bytes.length - this.offset) throw new MailOpenError();
    this.offset += length;
    return this.bytes.subarray(this.offset - length, this.offset);
  }

  uint(byteLength: number): number {
    return this.take(byteLength).reduce((value, byte) => value * 256 + byte, 0);
  }

  party(): MailParty {
    const addrKey = Uint8Array.from(this.take(ADDR_KEY_LENGTH));
    const address = UTF8.decode(this.take(this.uint(1)));
    if (!isMailAddress(address)) throw new MailOpenError();
    return { addrKey, address };
  }

  get done(): boolean {
    return this.offset === this.bytes.length;
  }

  get position(): number {
    return this.offset;
  }
}

type DecodedMail = Omit<ReceivedMail, 'senderVerified'> & { payload: Uint8Array; signature: Uint8Array };

function decodeMail(plaintext: Uint8Array): DecodedMail {
  if (plaintext.length > MAX_MAIL_LENGTH || !isE2eMail(plaintext)) throw new MailOpenError();
  const reader = new Reader(plaintext);
  reader.take(MAGIC_BYTES.length);
  const version = reader.uint(1);
  if (version !== MAIL_VERSION && version !== MAIL_VERSION_4 && version !== MAIL_VERSION_1) throw new MailOpenError();
  const messageId = Uint8Array.from(reader.take(MESSAGE_ID_LENGTH));
  // Read as two halves: 2^64 − 1 does not fit in a JavaScript number.
  const dateHigh = reader.uint(4), dateLow = reader.uint(4);
  const date = dateHigh * 2 ** 32 + dateLow;
  if (dateHigh >= 2 ** 21 || !isDate(date)) throw new MailOpenError();
  const sender = reader.party();
  let recipients: MailParty[];
  if (version === MAIL_VERSION) {
    const count = reader.uint(1);
    recipients = Array.from({ length: count }, () => reader.party());
    const padding = reader.take(reader.uint(2));
    if (!padding.every(byte => byte === 0) || !isRecipientList(recipients)) throw new MailOpenError();
  } else {
    recipients = [reader.party()];
  }
  let inReplyTo: Uint8Array | null = null;
  if (version !== MAIL_VERSION_1) {
    inReplyTo = Uint8Array.from(reader.take(MESSAGE_ID_LENGTH));
    if (inReplyTo.every(byte => byte === 0)) inReplyTo = null;
  }
  const subjectLength = reader.uint(2);
  if (subjectLength > MAX_SUBJECT_LENGTH) throw new MailOpenError();
  const subject = UTF8.decode(reader.take(subjectLength));
  const body = UTF8.decode(reader.take(reader.uint(4)));
  if (!isSubject(subject) || !isBody(body)) throw new MailOpenError();
  const payload = plaintext.subarray(0, reader.position);
  const signature = reader.take(SIGNATURE_LENGTH);
  if (!reader.done) throw new MailOpenError();
  return { messageId, date, sender, recipients, inReplyTo, subject, body, payload, signature };
}

/**
 * Ed25519 with the same verdicts as `ed25519-dalek`'s `verify_strict` (the Rust core): besides
 * OpenSSL's checks (canonical S, R compared byte for byte), it rejects unusable keys and a low-order
 * R. The key holder can build a signature with R = identity that some OpenSSL versions accept.
 * Neither side uses the cofactor, so they also agree on a key with a small-order component
 * (`mixedOrderKey` vectors).
 */
function verifyMailSignature(
  authPublicKey: Uint8Array, payload: Uint8Array, signature: Uint8Array, domain: Uint8Array = DOMAIN_BYTES,
): boolean {
  try {
    if (!isUsableAuthPublicKey(authPublicKey) || signature.length !== SIGNATURE_LENGTH) return false;
    if (isLowOrderEd25519PublicKey(signature.subarray(0, KEY_LENGTH))) return false;
    return verify(null, concatBytes(domain, payload), publicKeyObject('ed25519', authPublicKey), signature);
  } catch {
    return false;
  }
}

const sameParty = (a: MailParty, b: MailParty) =>
  a.address === b.address && a.addrKey.length === b.addrKey.length && a.addrKey.every((byte, i) => byte === b.addrKey[i]);

function decodeOrThrow(plaintext: Uint8Array): DecodedMail {
  try {
    return decodeMail(plaintext);
  } catch {
    throw new MailOpenError();
  }
}

/**
 * The sender as the decrypted mail declares it (addrKey and address text), without checking anything
 * but the format: what to look up in the registry before `openMail`, never something to show as the
 * sender. A plaintext `openMail` would refuse as `invalid` throws the same `MailOpenError` here.
 */
export function declaredSender(plaintext: Uint8Array): MailParty {
  return decodeOrThrow(plaintext).sender;
}

/**
 * `SenderResolver` from an answer already obtained (asynchronously) for the sender that the mail
 * declares (`declaredSender`): it gives that answer only when asked about exactly that sender.
 */
export function senderResolverFor(declared: MailParty, answer: SenderLookup): SenderResolver {
  return (addrKey, address) => (sameParty(declared, { addrKey, address }) ? answer : null);
}

/**
 * Decodes the plaintext of an envelope (`isE2eMail`) and checks the sender. `me` is the address that
 * received it; the resolver is not asked when the mail was signed for someone else. A mail that does
 * not decode (unknown version, truncated, a field out of its limits) throws `MailOpenError`
 * (`invalid`); one that decodes but whose signature, sender or recipient do not check out is
 * returned with `senderVerified: false`. If the resolver answers `SENDER_UNAVAILABLE`, it throws
 * `MailOpenError` (`sender-unavailable`): open it again later.
 */
export function openMail(plaintext: Uint8Array, me: MailParty, resolveSender: SenderResolver): ReceivedMail {
  const { payload, signature, ...mail } = decodeOrThrow(plaintext);
  let senderVerified = false;
  if (mail.recipients.some(r => sameParty(r, me))) {
    const answer = resolveSender(mail.sender.addrKey, mail.sender.address);
    if (answer === SENDER_UNAVAILABLE) throw new MailOpenError('sender-unavailable');
    senderVerified = answer instanceof Uint8Array && verifyMailSignature(answer, payload, signature);
  }
  return { ...mail, senderVerified };
}

/**
 * `openMailbox` followed by `openMail`, for a resolver that can answer right away. Any envelope
 * failure throws `MailOpenError` (`invalid`) too. With an asynchronous registry lookup, open the
 * envelope first and use `declaredSender` (see the top of this file).
 */
export function openMailEnvelope(
  recipientEncSecretKey: Uint8Array, envelope: Uint8Array, me: MailParty, resolveSender: SenderResolver,
): ReceivedMail {
  let plaintext: Uint8Array;
  try {
    plaintext = openMailbox(recipientEncSecretKey, envelope);
  } catch {
    throw new MailOpenError();
  }
  return withWiped(plaintext, () => openMail(plaintext, me, resolveSender));
}

// ---------- Sent copies (README §4.7) ----------
//
//   copy      = "nightmail:e2e" (13) ‖ 0x02 ‖ mail ‖ signature (64)
//   mail      = a mail (payload ‖ signature, version 0x01, 0x04 or 0x05) exactly as signed for its recipient
//   signature = Ed25519(sender auth key, "nightmail:sent-copy-sig:v1" ‖ "nightmail:e2e" ‖ 0x02 ‖ mail)
//
// Sealed to the sender's own encPk and delivered to its own address, so that a restore with the 24
// words brings «Sent» back. The byte after the magic is where a mail has its version: readers of
// mail alone refuse a copy as a mail of an unknown version.

/** The byte after the magic of a sent copy. No mail version will take it. */
export const SENT_COPY_MARK = 0x02;
/** Signing domain of a sent copy, distinct from the mail and request ones (same key). */
export const SENT_COPY_SIGNATURE_DOMAIN = 'nightmail:sent-copy-sig:v1';
/** Magic, mark and the copy's own signature around the mail. */
export const SENT_COPY_OVERHEAD = MAGIC_BYTES.length + 1 + SIGNATURE_LENGTH;
/** Largest sent copy: the largest mail and `SENT_COPY_OVERHEAD`. */
export const MAX_SENT_COPY_LENGTH = MAX_MAIL_LENGTH + SENT_COPY_OVERHEAD;

const SENT_COPY_DOMAIN_BYTES = new TextEncoder().encode(SENT_COPY_SIGNATURE_DOMAIN);

/** A sent copy as opened: the mail inside, sent by this very address (both signatures checked). */
export type SentCopy = Omit<ReceivedMail, 'senderVerified'>;

/**
 * Why a sent copy is not taken: `invalid` (it does not decode, nor the mail inside; it never says
 * which check failed) or `forged` (it decodes, but the mail was not sent from this address or a
 * signature does not check out against its own auth key).
 */
export type SentCopyErrorCode = 'invalid' | 'forged';

export class SentCopyError extends Error {
  readonly code: SentCopyErrorCode;

  constructor(code: SentCopyErrorCode) {
    super(code === 'invalid' ? 'invalid sent copy or batch' : 'forged sent copy or batch');
    this.name = 'SentCopyError';
    this.code = code;
  }
}

/** Does this decrypted envelope hold a sent copy rather than a mail? */
export function isSentCopy(plaintext: Uint8Array): boolean {
  return isE2eMail(plaintext) && plaintext[MAGIC_BYTES.length] === SENT_COPY_MARK;
}

/** The plaintext of a sent copy of `mail`. Throws `MailEncodingError` like `signMail`. */
export function signSentCopy(authSecretKey: Uint8Array, mail: OutgoingMail): Uint8Array {
  const signed = concatBytes(MAGIC_BYTES, Uint8Array.of(SENT_COPY_MARK), signMail(authSecretKey, mail));
  return concatBytes(signed, ed25519Sign(authSecretKey, concatBytes(SENT_COPY_DOMAIN_BYTES, signed)));
}

/** Deterministic variant of `sealSentCopy` for test vectors. Not the default API. */
export function sealSentCopyDeterministic(
  authSecretKey: Uint8Array, ownEncPublicKey: Uint8Array, mail: OutgoingMail, randomness: SealRandomness,
): Uint8Array {
  const copy = signSentCopy(authSecretKey, mail);
  return withWiped(copy, () => sealMailboxDeterministic(ownEncPublicKey, copy, randomness));
}

/** A sent copy of `mail`, sealed to the sender's own encPk. Throws like `sealMail`. */
export function sealSentCopy(authSecretKey: Uint8Array, ownEncPublicKey: Uint8Array, mail: OutgoingMail): Uint8Array {
  const randomness = { ephemeralSecretKey: randomBytes(KEY_LENGTH), nonce: randomBytes(NONCE_LENGTH) };
  return withWiped(
    randomness.ephemeralSecretKey, () => sealSentCopyDeterministic(authSecretKey, ownEncPublicKey, mail, randomness),
  );
}

/**
 * Opens a sent copy that arrived at our address `me` (its addrKey), whose own auth public key is
 * `authPublicKey`: the mail inside must have been sent from `me`, and both signatures must check out
 * against that key. No registry lookup. Throws `SentCopyError`.
 */
export function openSentCopy(plaintext: Uint8Array, me: Uint8Array, authPublicKey: Uint8Array): SentCopy {
  if (plaintext.length > MAX_SENT_COPY_LENGTH || plaintext.length < SENT_COPY_OVERHEAD || !isSentCopy(plaintext)) {
    throw new SentCopyError('invalid');
  }
  const signed = plaintext.subarray(0, plaintext.length - SIGNATURE_LENGTH);
  const signature = plaintext.subarray(plaintext.length - SIGNATURE_LENGTH);
  let decoded: DecodedMail;
  try {
    decoded = decodeMail(signed.subarray(MAGIC_BYTES.length + 1));
  } catch {
    throw new SentCopyError('invalid');
  }
  const { payload, signature: mailSignature, ...mail } = decoded;
  const fromMe = mail.sender.addrKey.length === me.length && mail.sender.addrKey.every((byte, i) => byte === me[i]);
  const genuine = fromMe
    && verifyMailSignature(authPublicKey, signed, signature, SENT_COPY_DOMAIN_BYTES)
    && verifyMailSignature(authPublicKey, payload, mailSignature);
  if (!genuine) throw new SentCopyError('forged');
  return mail;
}

// ---------- Sent batches (README §4.8) ----------
//
//   batch     = "nightmail:e2e" (13) ‖ 0x03 ‖ format (1) = 0x01 ‖ u16be(count ≥ 1) ‖ entry × count ‖ signature (64)
//   entry     = kind (1) ‖ u32be(length) ‖ body; kind 0x01: a mail (version 0x01, 0x04 or 0x05) exactly as
//               signed for its recipient
//   signature = Ed25519(sender auth key, "nightmail:sent-batch-sig:v1" ‖ everything before it)
//
// Many sent mails of one address in one envelope to its own address, padded like any envelope.
// Opening keeps every good entry when one is bad and then says the batch is `opaque`: an app must
// never repack nor delete an envelope that holds something it could not read.

/** The byte after the magic of a sent batch. */
export const SENT_BATCH_MARK = 0x03;
/** The layout after the mark; another one is invalid. */
export const SENT_BATCH_FORMAT = 0x01;
/** Entry kind of a sent mail. `0x02` is kept for the mailbox state; a new entry type is always a new kind. */
export const SENT_BATCH_MAIL = 0x01;
/** Signing domain of a sent batch, distinct from the mail, copy and request ones (same key). */
export const SENT_BATCH_SIGNATURE_DOMAIN = 'nightmail:sent-batch-sig:v1';
/** Magic, mark, format, count and the batch signature. */
export const SENT_BATCH_OVERHEAD = MAGIC_BYTES.length + 1 + 1 + 2 + SIGNATURE_LENGTH;
/** Kind and length before each entry body. */
export const SENT_BATCH_ENTRY_OVERHEAD = 1 + 4;
/** Largest batch: what one envelope holds. */
export const MAX_SENT_BATCH_LENGTH = MAX_PLAINTEXT_LENGTH;
/** Most entries in one batch: what the count holds. */
export const MAX_SENT_BATCH_ENTRIES = 0xffff;

const SENT_BATCH_DOMAIN_BYTES = new TextEncoder().encode(SENT_BATCH_SIGNATURE_DOMAIN);

/** A sent batch as opened: the mails taken, in order, and whether an entry was skipped. */
export type SentBatch = { mails: SentCopy[]; opaque: boolean };

/** Does this decrypted envelope hold a sent batch rather than a mail or a single copy? */
export function isSentBatch(plaintext: Uint8Array): boolean {
  return isE2eMail(plaintext) && plaintext[MAGIC_BYTES.length] === SENT_BATCH_MARK;
}

/** Bytes of a batch holding mails of these lengths, as `signSentBatch` writes it. */
export const sentBatchLength = (mailLengths: number[]) =>
  mailLengths.reduce((total, length) => total + SENT_BATCH_ENTRY_OVERHEAD + length, SENT_BATCH_OVERHEAD);

/**
 * The plaintext of a sent batch of `mails`, each signed as for its recipient, in order. Throws
 * `MailEncodingError` like `signMail`, and `RangeError` for no mail, too many or too many bytes.
 */
export function signSentBatch(authSecretKey: Uint8Array, mails: OutgoingMail[]): Uint8Array {
  const signed = mails.map((mail) => signMail(authSecretKey, mail));
  if (signed.length === 0 || signed.length > MAX_SENT_BATCH_ENTRIES
    || sentBatchLength(signed.map((mail) => mail.length)) > MAX_SENT_BATCH_LENGTH) {
    throw new RangeError('sent batch out of size');
  }
  const body = concatBytes(
    MAGIC_BYTES, Uint8Array.of(SENT_BATCH_MARK, SENT_BATCH_FORMAT), uintBE(signed.length, 2),
    ...signed.flatMap((mail) => [Uint8Array.of(SENT_BATCH_MAIL), uintBE(mail.length, 4), mail]),
  );
  return concatBytes(body, ed25519Sign(authSecretKey, concatBytes(SENT_BATCH_DOMAIN_BYTES, body)));
}

/** Deterministic variant of `sealSentBatch` for test vectors. Not the default API. */
export function sealSentBatchDeterministic(
  authSecretKey: Uint8Array, ownEncPublicKey: Uint8Array, mails: OutgoingMail[], randomness: SealRandomness,
): Uint8Array {
  const batch = signSentBatch(authSecretKey, mails);
  return withWiped(batch, () => sealMailboxDeterministic(ownEncPublicKey, batch, randomness));
}

/** A sent batch of `mails`, sealed to the sender's own encPk. Throws like `signSentBatch` and `sealMail`. */
export function sealSentBatch(authSecretKey: Uint8Array, ownEncPublicKey: Uint8Array, mails: OutgoingMail[]): Uint8Array {
  const randomness = { ephemeralSecretKey: randomBytes(KEY_LENGTH), nonce: randomBytes(NONCE_LENGTH) };
  return withWiped(
    randomness.ephemeralSecretKey, () => sealSentBatchDeterministic(authSecretKey, ownEncPublicKey, mails, randomness),
  );
}

/** The entries (kind, body) of a batch's signed part, or `null` if its layout is not right. */
function sentBatchEntries(signed: Uint8Array): [number, Uint8Array][] | null {
  try {
    const reader = new Reader(signed);
    reader.take(MAGIC_BYTES.length + 1);
    if (reader.uint(1) !== SENT_BATCH_FORMAT) return null;
    const count = reader.uint(2);
    if (count === 0) return null;
    const entries: [number, Uint8Array][] = [];
    for (let i = 0; i < count; i++) {
      const kind = reader.uint(1);
      entries.push([kind, reader.take(reader.uint(4))]);
    }
    return reader.done ? entries : null;
  } catch {
    return null;
  }
}

/** The entry as a mail, or `null` if it is of another kind or does not decode. */
function batchMail(kind: number, body: Uint8Array): DecodedMail | null {
  if (kind !== SENT_BATCH_MAIL) return null;
  try {
    return decodeMail(body);
  } catch {
    return null;
  }
}

/**
 * Opens a sent batch that arrived at our address `me` (its addrKey), whose own auth public key is
 * `authPublicKey`. Throws `SentCopyError` 'invalid' for a layout that is not right and 'forged' for a
 * batch signature that does not check out. Then each entry on its own: a mail sent from `me` whose
 * own signature checks out is taken; anything else is skipped and the batch comes back `opaque`.
 */
export function openSentBatch(plaintext: Uint8Array, me: Uint8Array, authPublicKey: Uint8Array): SentBatch {
  if (plaintext.length > MAX_SENT_BATCH_LENGTH || plaintext.length < SENT_BATCH_OVERHEAD || !isSentBatch(plaintext)) {
    throw new SentCopyError('invalid');
  }
  const signed = plaintext.subarray(0, plaintext.length - SIGNATURE_LENGTH);
  const signature = plaintext.subarray(plaintext.length - SIGNATURE_LENGTH);
  const entries = sentBatchEntries(signed);
  if (entries === null) throw new SentCopyError('invalid');
  if (!verifyMailSignature(authPublicKey, signed, signature, SENT_BATCH_DOMAIN_BYTES)) throw new SentCopyError('forged');
  const batch: SentBatch = { mails: [], opaque: false };
  for (const [kind, body] of entries) {
    const decoded = batchMail(kind, body);
    if (decoded === null) {
      batch.opaque = true;
      continue;
    }
    const { payload, signature: mailSignature, ...mail } = decoded;
    const fromMe = mail.sender.addrKey.length === me.length && mail.sender.addrKey.every((byte, i) => byte === me[i]);
    if (fromMe && verifyMailSignature(authPublicKey, payload, mailSignature)) batch.mails.push(mail);
    else batch.opaque = true;
  }
  return batch;
}
