// Bucketed mail padding, so the stored size does not reveal the exact size.
//
//   padded = length (u32 big-endian) ‖ message ‖ zeros up to the bucket minus what the envelope takes
//
// Padding goes inside the authenticated encryption, so the real length is encrypted and
// authenticated. Buckets are powers of 2 from 4 KiB to 32 MiB. Writers pad with zeros; readers
// ignore the padding content. The padding itself is written and read in mailbox-v2.ts.

export const LENGTH_PREFIX_BYTES = 4;
export const MIN_BUCKET = 4096;
export const MAX_BUCKET = 33_554_432;

function buildBuckets(): number[] {
  const buckets: number[] = [];
  for (let bucket = MIN_BUCKET; bucket <= MAX_BUCKET; bucket *= 2) buckets.push(bucket);
  return buckets;
}

export const BUCKETS: readonly number[] = Object.freeze(buildBuckets());
