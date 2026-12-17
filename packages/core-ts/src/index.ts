// Public API of @nightmail/core-ts. Sealing with given randomness (for tests and vectors) is
// deliberately not exported here; import it from `@nightmail/core-ts/testing`.
export { concatBytes, fromHex, toHex } from './bytes.ts';
export {
  KEY_LENGTH, ed25519PublicKey, generateSecretKey, isLowOrderEd25519PublicKey, isUsableAuthPublicKey,
} from './keys.ts';
export { BUCKETS, MAX_BUCKET, MIN_BUCKET } from './padding.ts';
export {
  ENVELOPE_LENGTH_OVER_BUCKET, ENVELOPE_V2_OVERHEAD, ENVELOPE_V2_STAMP_KEY_OFFSET, ENVELOPE_V2_SUITE, ENVELOPE_V2_VERSION,
  KEM_KEY_HASH_DOMAIN, KEM_KEY_HASH_LENGTH, KEM_PUBLIC_KEY_LENGTH, KEM_SEED_LENGTH, MAILBOX_V2_DOMAIN, MAX_ENVELOPE_LENGTH,
  MAX_PLAINTEXT_LENGTH_V2, MailboxCryptoError, bucketForV2, bucketOfEnvelope, envelopeLengthForV2, isEnvelopeV2,
  isUsableKemPublicKey, kemKeyHash, kemPublicKey, openMailboxV2, sealMailboxV2, stampKeyOfEnvelopeV2,
} from './mailbox-v2.ts';
export type { MailboxErrorCode } from './mailbox-v2.ts';
export {
  MAIL_FIXED_LENGTH, MAIL_MAGIC, MAIL_SIGNATURE_DOMAIN, MAIL_VERSION, MAIL_VERSION_1, MAIL_VERSION_4, MAX_MAIL_DATE,
  MAX_MAIL_LENGTH, MAX_RECIPIENTS, MAX_SUBJECT_LENGTH, RECIPIENT_PADDING_UNIT, RECIPIENT_TIERS, mailLength,
  recipientPadding, sealSigned,
  MESSAGE_ID_LENGTH, MailEncodingError, MailOpenError, SENDER_UNAVAILABLE, declaredSender, encodeMailPayload, isE2eMail,
  isMailAddress, openMail, openMailEnvelope, sealMail, senderResolverFor, signMail,
  MAX_SENT_COPY_LENGTH, SENT_COPY_MARK, SENT_COPY_OVERHEAD, SENT_COPY_SIGNATURE_DOMAIN, SentCopyError, isSentCopy,
  openSentCopy, sealSentCopy, signSentCopy,
  MAX_SENT_BATCH_ENTRIES, MAX_SENT_BATCH_LENGTH, SENT_BATCH_ENTRY_OVERHEAD, SENT_BATCH_FORMAT, SENT_BATCH_MAIL,
  SENT_BATCH_MARK, SENT_BATCH_OVERHEAD, SENT_BATCH_SIGNATURE_DOMAIN, isSentBatch, openSentBatch, sealSentBatch,
  sentBatchLength, signSentBatch,
} from './mail.ts';
export type {
  MailField, MailOpenErrorCode, MailParty, OutgoingMail, ReceivedMail, SenderLookup, SenderResolver, SentBatch, SentCopy,
  SentCopyErrorCode,
} from './mail.ts';
export {
  ADDR_KEY_LENGTH, MAILBOX_API_VERSION, MAX_CLOCK_SKEW_SECONDS, REQUEST_AUTH_DOMAIN, REQUEST_NONCE_LENGTH,
  RequestEncodingError, SIGNATURE_LENGTH, encodeRequest, isWithinTimeWindow, nonceRetentionDeadline,
  signRequest, verifyRequest,
} from './request-auth.ts';
export type { MailboxRequest, RequestField } from './request-auth.ts';
export { MemoryNonceStore, authenticateRequest } from './authenticate.ts';
export type { AuthContext, AuthFailure, AuthResult, NonceEntry, NonceStore } from './authenticate.ts';
export {
  NONCE_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER, canonicalHost, encodeAuthHeaders, parseAuthHeaders,
} from './transport.ts';
export type { IncomingHeaders, RequestCredentials } from './transport.ts';
export {
  MAX_POW_EFFORT, POW_CHALLENGE_LENGTH, POW_DOMAIN, POW_NONCE_LENGTH, POW_SEED_LENGTH, POW_SOLUTION_LENGTH, POW_VERSION,
  equixSolve, equixVerify, meetsEffort, powChallenge, solvePow, verifyPow,
} from './pow.ts';
export type { PowSolution } from './pow.ts';
