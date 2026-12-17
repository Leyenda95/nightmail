// The X-Wing public keys of the addresses (1216 bytes each). The registry only holds each key's hash, in `encPk`; the
// key itself is kept here, for whoever writes to the address and for what this server seals (SMTP mail, the drawer).
//
// - A key is kept only if its hash is the `encPk` of that address in this server's copy of the registry and it can be
//   sealed to. Both are fixed for good (a registration never changes), so there is one key per address, ever: the
//   same upload again changes nothing, another key cannot be the address's, and nothing is ever replaced or deleted.
//   The table can therefore hold no more than the registry does.
// - `keyOf` compares the hash again: the server never seals to a key the registry does not name, whatever the file says.
// - Nothing else is stored: not when a key came, nor in which order (the rows go by address, and there is no rowid).
//
// Reading goes by groups (`group`), never by one address: the prefix of `addrKey`, so many bits long, and every key
// stored under it. The app picks the longest prefix of its recipient's `addrKey` that holds at least `MIN_GROUP`
// addresses of the registry (the empty one if there are fewer in all): always the same group for the same address,
// so that asking again tells the server nothing new.
//
//   group = "NMK1" ‖ count (4, big-endian) ‖ count × ( addrKey (32) ‖ X-Wing public key (1216) ), by addrKey
//
// An address of the group whose key is not here is simply absent: the app knows from the registry that it exists.
//
// - **The cap.** A group of up to `MAX_GROUP` keys is always served. A larger one only if one of its two halves holds
//   fewer than `MIN_GROUP` keys, because then it can be the right prefix for an address of that half: addresses are
//   hashes, so this only happens if someone registers many addresses with a prefix of their choice. Any other large
//   group is nobody's right prefix, unless the app's copy of the registry is old: it is refused.
import { isUsableKemPublicKey, KEM_PUBLIC_KEY_LENGTH, kemKeyHash } from '@nightmail/core-ts';
import type { Database } from '../storage/db.ts';
import type { DirectoryEntry } from './directory.ts';

const ADDR_KEY_BYTES = 32;
export const ADDR_KEY_BITS = 8 * ADDR_KEY_BYTES;
export const GROUP_MAGIC = Buffer.from('NMK1', 'latin1');
export const GROUP_HEADER_BYTES = 8;
export const GROUP_ENTRY_BYTES = ADDR_KEY_BYTES + KEM_PUBLIC_KEY_LENGTH;
/** Fewest addresses of the registry the app's group holds. */
export const MIN_GROUP = 50;
/** Largest group served whatever its shape (about 312 KiB). A right one holds from 50 to some 150. */
export const MAX_GROUP = 256;

/** Created on every open: a database from before it just gets an empty table, and the apps upload their keys again. */
const SCHEMA = `
CREATE TABLE IF NOT EXISTS kem_key (
  addr_key BLOB PRIMARY KEY CHECK (length(addr_key) = ${ADDR_KEY_BYTES}),
  public_key BLOB NOT NULL CHECK (length(public_key) = ${KEM_PUBLIC_KEY_LENGTH})
) WITHOUT ROWID, STRICT;`;

/** The first `bits` bits of `bytes` (whole bytes, the bits left over in the last one are 0). */
export type Prefix = { bits: number; bytes: Uint8Array };
type Range = { from: Uint8Array; to: Uint8Array };

/** The prefix those bytes are, or undefined: they must be just as many as `bits` needs, with 0 in the bits left over. */
export function prefixOf(bits: number, bytes: Uint8Array): Prefix | undefined {
  if (!Number.isSafeInteger(bits) || bits < 0 || bits > ADDR_KEY_BITS || bytes.length !== Math.ceil(bits / 8)) return undefined;
  if (bits % 8 !== 0 && (bytes[bytes.length - 1]! & (0xff >> (bits % 8))) !== 0) return undefined;
  return { bits, bytes };
}

/** The first and the last `addrKey` with that prefix. */
function rangeOf({ bits, bytes }: Prefix): Range {
  const from = new Uint8Array(ADDR_KEY_BYTES);
  from.set(bytes);
  const to = Uint8Array.from(from);
  const whole = Math.floor(bits / 8);
  if (whole < ADDR_KEY_BYTES) {
    to[whole]! |= 0xff >> (bits % 8);
    to.fill(0xff, whole + 1);
  }
  return { from, to };
}

/** The two halves of a prefix: one bit more, 0 and 1. */
function halvesOf({ bits, bytes }: Prefix): Range[] {
  if (bits === ADDR_KEY_BITS) return [];
  return [0, 1].map((bit) => {
    const longer = new Uint8Array(Math.ceil((bits + 1) / 8));
    longer.set(bytes);
    longer[Math.floor(bits / 8)]! |= bit << (7 - (bits % 8));
    return rangeOf({ bits: bits + 1, bytes: longer });
  });
}

/** Whether the bytes are the key the registry names for that address. */
const isKeyOf = ({ encPk }: DirectoryEntry, key: Uint8Array) => Buffer.from(kemKeyHash(key)).equals(encPk);

export type Put = 'stored' | 'mismatch' | 'unusable';

export class KemKeys {
  private readonly db: Database;

  constructor(db: Database) {
    this.db = db;
    db.exec(SCHEMA);
  }

  private read(addrKey: Uint8Array): Uint8Array | undefined {
    return (this.db.prepare('SELECT public_key FROM kem_key WHERE addr_key = ?').get(addrKey) as { public_key: Uint8Array } | undefined)?.public_key;
  }

  /** The key of that address, or undefined if it is not here. */
  keyOf(entry: DirectoryEntry): Uint8Array | undefined {
    const key = this.read(entry.addrKey);
    return key && isKeyOf(entry, key) ? key : undefined;
  }

  /**
   * Keeps the key (1216 bytes) of a registered address. `mismatch`: its hash is not the address's `encPk`; `unusable`:
   * it is, but nothing can be sealed to it. A key already here is `stored` again, with nothing written.
   */
  put(entry: DirectoryEntry, key: Uint8Array): Put {
    if (!isKeyOf(entry, key)) return 'mismatch';
    if (this.keyOf(entry)) return 'stored';
    if (!isUsableKemPublicKey(key)) return 'unusable';
    this.db.prepare('INSERT OR REPLACE INTO kem_key (addr_key, public_key) VALUES (?, ?)').run(entry.addrKey, key);
    return 'stored';
  }

  /** Keys in that range, counted up to `most`. */
  private count({ from, to }: Range, most: number): number {
    const row = this.db.prepare('SELECT count(*) AS n FROM (SELECT 1 FROM kem_key WHERE addr_key BETWEEN ? AND ? LIMIT ?)').get(from, to, most) as { n: number };
    return row.n;
  }

  /** Whether there are more than `MAX_GROUP` keys with that prefix and, if so, whether it can be anyone's right one. */
  sizeOf(prefix: Prefix): 'usual' | 'large' | 'too-large' {
    if (this.count(rangeOf(prefix), MAX_GROUP + 1) <= MAX_GROUP) return 'usual';
    return halvesOf(prefix).some((half) => this.count(half, MIN_GROUP) < MIN_GROUP) ? 'large' : 'too-large';
  }

  /** Every key stored under that prefix, in the format above. The caller asks `sizeOf` first. */
  group(prefix: Prefix): Buffer {
    const { from, to } = rangeOf(prefix);
    const rows = this.db
      .prepare('SELECT addr_key, public_key FROM kem_key WHERE addr_key BETWEEN ? AND ? ORDER BY addr_key')
      .all(from, to) as { addr_key: Uint8Array; public_key: Uint8Array }[];
    const body = Buffer.alloc(GROUP_HEADER_BYTES + rows.length * GROUP_ENTRY_BYTES);
    GROUP_MAGIC.copy(body, 0);
    body.writeUInt32BE(rows.length, 4);
    rows.forEach((row, i) => {
      const at = GROUP_HEADER_BYTES + i * GROUP_ENTRY_BYTES;
      body.set(row.addr_key, at);
      body.set(row.public_key, at + ADDR_KEY_BYTES);
    });
    return body;
  }
}
