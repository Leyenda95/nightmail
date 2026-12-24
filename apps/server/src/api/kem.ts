// The addresses' X-Wing public keys (registry/kem-keys.ts): uploading one, and reading them by groups. Both anonymous.
//
//   POST /v1/kem/<addrKey>    the key of that address (64 hex digits): body `application/octet-stream` with
//                             Content-Length, exactly 1216 bytes. Always read whole before the answer.
//                             200 `{"status":"stored"}`: kept, now or before (a repeat is harmless).
//                             400 bad_request: another length or framing.
//                             400 key_unusable: it is the registry's, but nothing can be sealed to it. Final.
//                             404 unknown_address, Retry-After 15: the address is not in this server's copy of the
//                             registry (yet: it follows the finalized chain). The same upload may come back.
//                             409 key_mismatch: its hash is not the `encPk` of that address. Final.
//   GET /v1/kem?bits=<n>&prefix=<hex>
//                             every key stored for the addresses whose `addrKey` starts with those `n` bits (0 to 256,
//                             no leading zeros). `prefix`: ceil(n / 8) bytes in lowercase hex, with 0 in the bits left
//                             over; empty when `n` is 0.
//                             200 `application/octet-stream`: "NMK1" ‖ count (4, big-endian) ‖ count × (addrKey (32) ‖
//                             key (1216)), by addrKey; count 0 if there are none.
//                             400 bad_request: not the length `n` needs, or a bit left over is not 0.
//                             413 group_too_large: more than 256 keys, and no address's right prefix (kem-keys.ts): the
//                             app reads the registry again and works it out anew.
//                             428 the proof of work, past the cap from everyone (admission.ts); 429 rate_limited
//                             (past the paid part too) | busy (a large group, with its few slots taken).
//
// **The upload is not signed.** The registry already says which 1216 bytes are the address's: whoever sends them, they
// are the same, and any others are refused. A signature would protect nothing, and would show the server one more request
// made by that address's owner. For the same reason an upload cannot be used against anyone: the table holds at most one
// row per registered address, and what is refused costs a hash. So no cap refuses uploads (one would only let a
// stranger shut out the honest ones with made-up keys); keys that do not match raise the operator's alarm past
// `mismatches`. What bounds the bodies waiting is the server's connections and `bodyTimeoutMs`.
//
// **Nothing says who reads what**: no signature, no header looked at but the body's own, and no log line, not even in
// debug, of a group, a prefix or an address.
import type { IncomingMessage } from 'node:http';
import { KEM_PUBLIC_KEY_LENGTH } from '@nightmail/core-ts';
import { GlobalCap, type RateLimit, Slots } from '../limits.ts';
import type { Logger } from '../log.ts';
import { POW_OFF, PowService } from '../pow.ts';
import type { AddressDirectory } from '../registry/directory.ts';
import { type KemKeys, prefixOf } from '../registry/kem-keys.ts';
import { FreeFirstAdmission, type OpenLimit } from './admission.ts';
import { exactBody } from './boxes.ts';
import { BUSY, json, type Reply } from './reply.ts';

export type KemLimits = {
  /** Groups read by everyone; past it, with the proof of work (admission.ts `FreeFirstAdmission`). */
  reads: OpenLimit;
  /** Uploads whose key is not the registry's, from everyone. Refuses nothing: past it, the operator's alarm goes off. */
  mismatches: RateLimit;
  /** Groups of more than `MAX_GROUP` keys being sent at once. */
  largeGroupSlots: number;
  /** Longest time to receive an upload. */
  bodyTimeoutMs: number;
};

export const DEFAULT_KEM_LIMITS: KemLimits = {
  // An app asks once per new contact. A usual group is some 60 to 190 KB.
  reads: { limit: 3000, windowMs: 60_000, paid: 300 },
  mismatches: { limit: 600, windowMs: 60_000 },
  largeGroupSlots: 2,
  bodyTimeoutMs: 15_000,
};

export type KemRoute = { kind: 'upload'; addrKey: string } | { kind: 'group'; bits: number; prefix: string };

const UPLOAD_PATH = /^\/v1\/kem\/([0-9a-f]{64})$/;
const GROUP_PATH = /^\/v1\/kem\?bits=(0|[1-9][0-9]{0,2})&prefix=([0-9a-f]{0,64})$/;

export function parseKemRoute(url: string | undefined): KemRoute | undefined {
  if (url === undefined) return undefined;
  const upload = UPLOAD_PATH.exec(url);
  if (upload) return { kind: 'upload', addrKey: upload[1]! };
  const group = GROUP_PATH.exec(url);
  return group ? { kind: 'group', bits: Number(group[1]), prefix: group[2]! } : undefined;
}

const STORED = json(200, { status: 'stored' });
const BAD_REQUEST = json(400, { error: 'bad_request' });
const KEY_UNUSABLE = json(400, { error: 'key_unusable' });
const UNKNOWN_ADDRESS = json(404, { error: 'unknown_address' }, { 'Retry-After': '15' });
const KEY_MISMATCH = json(409, { error: 'key_mismatch' });
const GROUP_TOO_LARGE = json(413, { error: 'group_too_large' });
const methodNotAllowed = (allow: string) => json(405, { error: 'method_not_allowed' }, { Allow: allow });

export type KemDeps = {
  keys: KemKeys;
  directory: Pick<AddressDirectory, 'box'>;
  log: Logger;
  now: () => number;
  /** The proof of work of the reads past their cap (default: none, and a full cap refuses). */
  readPow?: PowService;
  limits?: Partial<KemLimits>;
};

export class Kem {
  private readonly deps: KemDeps;
  private readonly limits: KemLimits;
  private readonly reads: FreeFirstAdmission;
  private readonly mismatches: GlobalCap;
  private readonly largeGroups: Slots;

  constructor(deps: KemDeps) {
    this.deps = deps;
    this.limits = { ...DEFAULT_KEM_LIMITS, ...deps.limits };
    this.reads = new FreeFirstAdmission(deps.readPow ?? new PowService('mail', POW_OFF, deps.log), 'kem-reads', this.limits.reads, deps.log);
    this.mismatches = new GlobalCap('kem-mismatches', this.limits.mismatches, deps.log);
    this.largeGroups = new Slots(this.limits.largeGroupSlots);
  }

  handle(req: IncomingMessage, route: KemRoute, time: number): Reply | Promise<Reply | null> {
    if (route.kind === 'group') return req.method === 'GET' ? this.group(req, route, time) : methodNotAllowed('GET');
    return req.method === 'POST' ? this.upload(req, route.addrKey) : methodNotAllowed('POST');
  }

  private async upload(req: IncomingMessage, addrKeyHex: string): Promise<Reply | null> {
    const key = await exactBody(req, KEM_PUBLIC_KEY_LENGTH, this.limits.bodyTimeoutMs);
    if (key === null) return null;
    if (key === 'bad') return BAD_REQUEST;
    const entry = this.deps.directory.box(addrKeyHex);
    if (!entry) return UNKNOWN_ADDRESS;
    const put = this.deps.keys.put(entry, key);
    if (put === 'stored') return STORED;
    if (put === 'unusable') return KEY_UNUSABLE;
    this.mismatches.hit(this.deps.now());
    return KEY_MISMATCH;
  }

  private group(req: IncomingMessage, route: Extract<KemRoute, { kind: 'group' }>, time: number): Reply {
    // `Buffer.from` drops an odd digit at the end: an odd prefix is refused here.
    const prefix = route.prefix.length % 2 === 0 ? prefixOf(route.bits, Buffer.from(route.prefix, 'hex')) : undefined;
    if (!prefix) return BAD_REQUEST;
    const refused = this.reads.check(req.headers, time);
    if (refused) return refused;
    const { keys } = this.deps;
    const size = keys.sizeOf(prefix);
    if (size === 'too-large') return GROUP_TOO_LARGE;
    const serve = (): Reply => ({ status: 200, type: 'application/octet-stream', body: keys.group(prefix) });
    if (size === 'usual') return serve();
    if (!this.largeGroups.tryAcquire()) return BUSY;
    try {
      return { ...serve(), release: () => this.largeGroups.release() };
    } catch (error) {
      this.largeGroups.release();
      throw error;
    }
  }
}
