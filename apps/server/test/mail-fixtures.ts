// Mail server test data: addresses as the registry provides them, with their keys.
import { randomBytes } from 'node:crypto';
import { ed25519PublicKey, generateSecretKey, kemKeyHash, kemPublicKey, openMailboxV2, sealMailboxV2, toHex } from '@nightmail/core-ts';
import { addrKey, aliasAddress, Kind, type RegistryAddress, type RegistryAt, type RegistrySnapshot } from '@nightmail/midnight';
import { KemKeys } from '../src/registry/kem-keys.ts';
import type { Database } from '../src/storage/db.ts';

export type TestAddress = {
  entry: RegistryAddress;
  /** Local part mail is sent to. */
  localPart: string;
  addrKey: Uint8Array;
  /** The seed of its X-Wing key, and the public key whose hash is `entry.encPk`. */
  kemSeed: Uint8Array;
  kemKey: Uint8Array;
  authSecretKey: Uint8Array;
};

function withKeys(key: Uint8Array, kind: Kind, localPart: string, overrides: Partial<RegistryAddress>): TestAddress {
  const kemSeed = generateSecretKey();
  const kemKey = kemPublicKey(kemSeed);
  const authSecretKey = generateSecretKey();
  const entry: RegistryAddress = {
    addrKey: toHex(key),
    encPk: toHex(kemKeyHash(kemKey)),
    authPk: toHex(ed25519PublicKey(authSecretKey)),
    kind,
    nameCipher: '00'.repeat(104),
    slotNul: toHex(randomBytes(32)),
    ...overrides,
  };
  return { entry, localPart, addrKey: key, kemSeed, kemKey, authSecretKey };
}

/** What a sender's app does: an envelope for that address. */
export const sealTo = (address: TestAddress, message: string | Uint8Array): Buffer =>
  Buffer.from(sealMailboxV2(address.addrKey, address.kemKey, typeof message === 'string' ? Buffer.from(message) : message));

/** What its owner's app does: the message in an envelope. */
export const openedBy = (address: TestAddress, envelope: Uint8Array): Buffer =>
  Buffer.from(openMailboxV2(address.kemSeed, address.addrKey, envelope));

/** The keys of those addresses in that database, as if their apps had uploaded them. */
export function kemKeysOf(db: Database, addresses: readonly TestAddress[]): KemKeys {
  const keys = new KemKeys(db);
  for (const { addrKey, entry, authSecretKey, kemKey } of addresses) {
    keys.put({ addrKey, encPk: Buffer.from(entry.encPk, 'hex'), authPk: ed25519PublicKey(authSecretKey) }, kemKey);
  }
  return keys;
}

/** A mailbox with that name (its addrKey comes from the contract's pure circuit). */
export function mailbox(name: string, overrides: Partial<RegistryAddress> = {}): TestAddress {
  return withKeys(addrKey(name), Kind.mailbox, name, overrides);
}

/** An alias with that addrKey (random if omitted). */
export function alias(key: Uint8Array = new Uint8Array(randomBytes(32)), overrides: Partial<RegistryAddress> = {}): TestAddress {
  return withKeys(key, Kind.alias, aliasAddress(key), overrides);
}

/** Another addrKey with the same alias suffix (first 60 bits) and a different remainder. */
export function sameSuffixKey(key: Uint8Array): Uint8Array {
  const other = new Uint8Array(randomBytes(32));
  other.set(key.subarray(0, 8));
  return other;
}

/** Registry state with those addresses (everything else empty). */
export function snapshotOf(addresses: RegistryAddress[]): RegistrySnapshot {
  return {
    price: 100n,
    period: 0n,
    oldPrices: [],
    slotNullifiers: [],
    addresses: [...addresses].sort((a, b) => (a.addrKey < b.addrKey ? -1 : 1)),
    bonos: { leafCount: 0n, root: 0n },
  };
}

/** Made-up hash of the block at that height in the tests' fake chains. */
export const blockHashOf = (height: number): string => height.toString(16).padStart(64, '0');

/** The circuits watch's verdict for a contract that runs nothing unknown (@nightmail/midnight circuits.ts). */
export const KNOWN_CIRCUITS: RegistryAt['circuits'] = { unknown: [], changed: [], authority: { committee: ['aa'.repeat(32)], threshold: 1, counter: 0 }, counterKnown: true };

/** What `fetchRegistry` returns for a block with those addresses in the registry. */
export function registryAt(height: number, addresses: RegistryAddress[]): RegistryAt {
  return {
    blockHeight: height, blockHash: blockHashOf(height), blockTimestamp: 0, stateBytes: 1000, snapshot: snapshotOf(addresses), circuits: KNOWN_CIRCUITS,
  };
}

/** Low-order Ed25519 key (y = 1, the identity): anyone could forge valid signatures. */
export const LOW_ORDER_AUTH_PK = '01' + '00'.repeat(31);
