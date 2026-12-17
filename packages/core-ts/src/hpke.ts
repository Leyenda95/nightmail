// The key schedule of HPKE (RFC 9180 §4, §5.1 and §5.3) in base mode, for one suite of KDF and
// AEAD: HKDF-SHA256 and ChaCha20-Poly1305. Only what the version 2 envelope needs: from a KEM
// shared secret to the AEAD key, its nonce and the exporter. Checked against the RFC's own
// vectors (packages/test-vectors/crypto/hpke.json).
import { createHmac } from 'node:crypto';
import { concatBytes, uintBE, withWiped } from './bytes.ts';

export const HPKE_KDF_HKDF_SHA256 = 0x0001;
export const HPKE_AEAD_CHACHA20_POLY1305 = 0x0003;
/** DHKEM(X25519, HKDF-SHA256): the KEM of the RFC's vectors. */
export const HPKE_KEM_X25519 = 0x0020;
/** X-Wing: the number its draft requests, not assigned yet. */
export const HPKE_KEM_XWING = 0x647a;

const HASH_LENGTH = 32;
const KEY_LENGTH = 32;
const NONCE_LENGTH = 12;
const ascii = (text: string) => new TextEncoder().encode(text);
const VERSION_LABEL = ascii('HPKE-v1');
const EMPTY = new Uint8Array(0);

const hmac = (key: Uint8Array, ...parts: Uint8Array[]): Uint8Array => {
  const mac = createHmac('sha256', key);
  for (const part of parts) mac.update(part);
  return Uint8Array.from(mac.digest());
};

/** `LabeledExtract`: HKDF-Extract(salt, "HPKE-v1" ‖ suite_id ‖ label ‖ ikm). */
function labeledExtract(suiteId: Uint8Array, salt: Uint8Array, label: string, ikm: Uint8Array): Uint8Array {
  return hmac(salt, VERSION_LABEL, suiteId, ascii(label), ikm);
}

/** `LabeledExpand`: HKDF-Expand(prk, u16be(L) ‖ "HPKE-v1" ‖ suite_id ‖ label ‖ info, L). */
function labeledExpand(prk: Uint8Array, suiteId: Uint8Array, label: string, info: Uint8Array, length: number): Uint8Array {
  const labeledInfo = concatBytes(uintBE(length, 2), VERSION_LABEL, suiteId, ascii(label), info);
  const out = new Uint8Array(length);
  let block: Uint8Array = EMPTY;
  for (let offset = 0, counter = 1; offset < length; offset += HASH_LENGTH, counter++) {
    block = hmac(prk, block, labeledInfo, Uint8Array.of(counter));
    out.set(block.subarray(0, Math.min(HASH_LENGTH, length - offset)), offset);
  }
  block.fill(0);
  return out;
}

export type HpkeSchedule = {
  /** ChaCha20-Poly1305 key. The caller wipes it. */
  key: Uint8Array;
  /** The nonce of the first message (sequence number 0), the only one this code seals. */
  baseNonce: Uint8Array;
  /** The caller wipes it. */
  exporterSecret: Uint8Array;
  /** `Context.Export(exporter_context, L)`. */
  exportSecret: (exporterContext: Uint8Array, length: number) => Uint8Array;
};

/** `KeySchedule(mode_base, shared_secret, info)` with the default (empty) `psk` and `psk_id`. */
export function hpkeKeySchedule(kemId: number, sharedSecret: Uint8Array, info: Uint8Array): HpkeSchedule {
  const suiteId = concatBytes(
    ascii('HPKE'), uintBE(kemId, 2), uintBE(HPKE_KDF_HKDF_SHA256, 2), uintBE(HPKE_AEAD_CHACHA20_POLY1305, 2),
  );
  const context = concatBytes(
    Uint8Array.of(0x00),
    labeledExtract(suiteId, EMPTY, 'psk_id_hash', EMPTY),
    labeledExtract(suiteId, EMPTY, 'info_hash', info),
  );
  const secret = labeledExtract(suiteId, sharedSecret, 'secret', EMPTY);
  return withWiped(secret, () => {
    const exporterSecret = labeledExpand(secret, suiteId, 'exp', context, HASH_LENGTH);
    return {
      key: labeledExpand(secret, suiteId, 'key', context, KEY_LENGTH),
      baseNonce: labeledExpand(secret, suiteId, 'base_nonce', context, NONCE_LENGTH),
      exporterSecret,
      exportSecret: (exporterContext, length) => labeledExpand(exporterSecret, suiteId, 'sec', exporterContext, length),
    };
  });
}
