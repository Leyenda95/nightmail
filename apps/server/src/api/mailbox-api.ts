// Mailbox API: the app downloads the mail of one address with requests signed by that address's
// Ed25519 key. No username or password, and nothing that links two addresses.
//
//   GET /v1/time                                  server time (Unix seconds): `{"time":<n>}`. Unsigned. With rounds
//                                                 (NIGHTMAIL_ROUNDS=on, mailbox/rounds.ts) also `round`, their length
//                                                 in seconds: they end at whole multiples of it since 1970, by this
//                                                 clock. Older apps ignore it; a server without rounds does not say it.
//   GET /v1/pow                                   the proof of work a delivery needs now: `{"pow":null}` or
//                                                 `{"pow":{"v":1,"seed","effort","ttlS"}}` (pow.ts), a fresh seed each
//                                                 time. Unsigned and free like /v1/time. The app asks it just before a
//                                                 delivery, on the same Tor path; a server without it answers 404.
//   GET /v1/bulletin                              the bulletin of news (mailbox/bulletin.ts): the tags of the mailboxes
//   GET /v1/bulletin/full                         that got mail in the last 2 hours, or (`/full`) the last 7 days.
//   GET /v1/bulletin?from=<s>                     Or only from `s` on (Unix seconds, a whole multiple of 5 minutes;
//                                                 any other `from` is 404): what an app that read one before needs.
//                                                 Unsigned, the same bytes for everybody: the app downloads it whole
//                                                 instead of asking each mailbox, and only reads a mailbox whose tag
//                                                 is there, so the server does not see which mailboxes a reader cares
//                                                 about nor when each one's owner is connected. A server without it
//                                                 answers 404 and the app asks each mailbox as before. Past
//                                                 `limits.bulletin` (from everyone), 428 with a proof of work to
//                                                 solve and send again (admission.ts), and 429 past its paid part.
//                                                 It also carries the operator's signed notice «use the mailboxes for
//                                                 now», when there is one (mailbox/detour.ts).
//   POST /v1/kem/<addrKey>                        the X-Wing public keys mail is sealed to (kem.ts): uploading an address's
//   GET /v1/kem?bits=<n>&prefix=<hex>             own, and reading them by groups of addresses. Both unsigned.
//   GET /v1/box/<addrKey>/messages[?since=<n>]    ids, size buckets, dates and read marks (once set) after cursor `since`.
//                                                 With the bulletin on, also `bulletin: {id, key}`: this mailbox's tag
//                                                 key (64 hex digits) and the id of the secret it comes from, for its
//                                                 owner to recognise its tags. Older apps ignore it.
//   GET /v1/box/<addrKey>/messages/<id>           the encrypted envelope, as is
//   POST /v1/box/<addrKey>/flags?read=<ids>&unread=<ids>
//                                                 the owner marks messages read or unread: each list is message
//                                                 ids written one after the other (32 hex digits each), either may be
//                                                 left out, at most 60 ids in all and none twice. Signed like the
//                                                 reads (method POST), no body. 200 `{"status":"saved"}`; ids that are
//                                                 not in the box are ignored. The listing then carries `read`.
//   POST /v1/box/<addrKey>/delete?ids=<ids>       the owner deletes messages for good: ids one after the other (32 hex
//                                                 digits each), 1 to 60, none twice. Signed like the reads (method
//                                                 POST), no body. 200 `{"status":"deleted"}`; ids that are not in the
//                                                 box are ignored, so a repeat after a lost answer is harmless. A
//                                                 route of its own, not a list on /flags: a server without it answers
//                                                 404 and the app does not take that as "no read marks". The freed
//                                                 bytes count toward the quota no more, and a deleted `seq` is never
//                                                 given again, so cursors past it stay valid.
//   GET /v1/box/<addrKey>/drawer                  only with NIGHTMAIL_DRAWER=on (mailbox/drawer.ts; 404 without it): the
//                                                 mail nobody downloaded in a week, no longer in the list, in sealed
//                                                 tranches. 200 `{"tranches":[<id>, …]}`, in order. The listing carries
//                                                 `drawer`, the id of the last one, while there is any.
//   GET /v1/box/<addrKey>/drawer/<id>             that tranche and the ones after it, up to DRAWER_READ: each one's id
//                                                 (16 bytes) and its TRANCHE_BYTES. 404 if it is not there.
//   POST /v1/box/<addrKey>/drawer/taken?ids=<ids> the owner has stored what those tranches hold (1 to 60 ids, as in
//                                                 /delete): they go. Any other tranche stays, also one that came
//                                                 meanwhile. 200 `{"status":"deleted"}`, also if they were not there.
//                                                 All three signed like the reads.
//   POST /v1/box/<addrKey>/deliver                stores an envelope sealed by the sender. Unsigned and anonymous:
//                                                 body `application/octet-stream` with Content-Length, exactly
//                                                 one envelope (see deliver.ts). 200 `{"status":"delivered"}`;
//                                                 400 bad_request, 404 not_found, 413 too_large,
//                                                 428 pow_required (with a challenge: solve it and send the same
//                                                 request with the NightMail-PoW header), 429 rate_limited | busy,
//                                                 503 unavailable. Over the box's own limits or quota the answer is
//                                                 the same 200 and the envelope is dropped (no 507 any more: it told
//                                                 anyone whether a box was full).
//                                                 Optional header `NightMail-Stamp: <base64url without padding of the
//                                                 serialized sendStamp transaction>` (anonymous send stamp, stamp/stamps.ts; at most 16 KiB): a valid stamp whose
//                                                 nullifier is new is stored WITHOUT asking the proof of work, and the
//                                                 nullifier is kept only if the envelope is stored. 400 stamp_invalid
//                                                 (proof, shape, unknown root, other ctx, day outside today or, during
//                                                 its first hour, yesterday UTC; also, in `optional`, a stamp that
//                                                 cannot be checked now: send again without it), 409 stamp_used (try
//                                                 the next send number), 503 root_unknown with Retry-After (`required`:
//                                                 its root is not known yet; the same stamp may come back then), 428
//                                                 (many failed stamps lately: the proof of work is asked as well).
//                                                 Without it, in `NIGHTMAIL_STAMP=required` mode: 429
//                                                 stamp_required, Retry-After until the next UTC day. In `off` mode the
//                                                 header is ignored.
//
// Auth (spec in packages/test-vectors/crypto/README.md): time window, then signature, then nonce. The
// signature covers one of the configured hosts (never the Host header), the method and the raw `req.url`, so the
// path's addrKey is signed; any path not matching a form above exactly is a 404. Every rejection is an
// identical 401 with `Date` for clock adjustment; the reason only reaches the debug log. Error bodies are fixed
// and no route sends CORS headers. A signed request for an address the index does not know yet waits a little for
// it before that 401 (`newAddressWaitMs`): it may have just been created and not be final on chain yet.
//
// Every response closes the connection, since one connection serving two addresses would link them.
// Large envelopes use a few send slots (429 when full) and all responses have a deadline, so a stalled
// reader cannot pin memory. `since` is a per-mailbox cursor, not a date (stored dates are rounded).
//
// No limit looks at the client's IP (the server never reads it): through the onion service every client arrives
// from tor itself. What holds is a cap from everyone on authenticated requests, the per-address limits of those, and
// the slots, connections and quotas. Both caps count a request only once its signature has been checked and holds:
// a forged request costs one Ed25519 check (tens of microseconds, about what accepting its connection and reading
// its head already cost), so counting it earlier bounded nothing that matters, while it let anyone shut out every
// mailbox with random signatures. Past the cap from everyone a signed request is served only with the proof of work
// (428 with a challenge: admission.ts `FreeFirstAdmission`, like every anonymous read), so that whoever holds many
// addresses cannot shut the others out for free. Requests that fail authentication count in a cap of their own that
// refuses nothing and only raises the operator's alarm. Cheap requests (`/v1/time`, unknown paths, a request without
// signature headers) count nowhere; deliveries have their own caps (deliver.ts). Reaching a global cap raises the
// operator's alarm (limits.ts).
//
// Known risk, to be solved with the anonymous sender stamp once it is `required` (a zero-knowledge proof of holding
// a plan, limited per sender and day without telling who; `optional` by default, which only spares the proof of
// work): anyone can use up the per-box limits or
// the quota of one given box with junk, so that legitimate senders' mail is dropped (answered as delivered) until its
// owner deletes mail or the window passes. Delivery is anonymous, so there is no sender to block. The per-box byte limit only slows
// it down (at least 7.5 hours to fill an empty 300 MiB box); it does not prevent it.
import http, { type IncomingMessage, type ServerResponse } from 'node:http';
import { authenticateRequest, MAILBOX_API_VERSION, type NonceStore, parseAuthHeaders } from '@nightmail/core-ts';
import { Alarm, GlobalCap, RateLimiter, type RateLimit, Slots } from '../limits.ts';
import { errorKind, type Logger } from '../log.ts';
import { FROM_STEP_S, type Bulletin } from '../mailbox/bulletin.ts';
import { type Drawer, MAX_TAKEN } from '../mailbox/drawer.ts';
import { MAX_DELETES, MAX_READ_MARKS, type MailboxStore } from '../mailbox/store.ts';
import type { AddressDirectory, DirectoryEntry } from '../registry/directory.ts';
import type { Boxes } from './boxes.ts';
import { parseBoxRoute } from './boxes.ts';
import { type Lists, parseListRoute } from './lists.ts';
import { type Packs, parsePackRoute } from './packs.ts';
import { type Parcels, parseParcelRoute } from './parcels.ts';
import { SINK_HEX, type Sink, type WriteTimes } from './sink.ts';
import { type Kem, parseKemRoute } from './kem.ts';
import { type DeliverLimits, Deliveries, deliverLimitsOf } from './deliver.ts';
import { POW_OFF, PowService } from '../pow.ts';
import { FreeFirstAdmission, type OpenLimit } from './admission.ts';
import type { StampService } from '../stamp/stamps.ts';
import { BUSY, INTERNAL_ERROR, json, NOT_FOUND, rateLimited, type Reply, send } from './reply.ts';

/** API limits. The defaults are provisional. */
export type ApiLimits = {
  /**
   * Authenticated requests from everyone (counted once the signature holds): bounds the work of serving them. Past it,
   * with the proof of work (admission.ts `FreeFirstAdmission`).
   */
  global: OpenLimit;
  /**
   * Signed requests that fail authentication, from everyone. Refuses nothing: past it, the operator's alarm goes off
   * (someone is sending forged or stale requests).
   */
  authFailures: RateLimit;
  /** Authenticated requests per address: only the key holder can use them up. */
  perAddress: RateLimit;
  /**
   * Bulletin downloads from everyone. They are unsigned and the full one can be large, so this bounds what serving
   * them costs; past it the proof of work is asked (428), and the operator's alarm goes off.
   */
  bulletin: OpenLimit;
  /** Messages per listing page. */
  pageSize: number;
  /** From this envelope size on, a download holds a slot while it is sent. */
  largeDownloadBytes: number;
  /** Concurrent large downloads. */
  largeDownloadSlots: number;
  /** Deadline to send a whole response; past it the connection is cut. */
  responseTimeoutMs: number;
  /** Open connections to the API server; past it new ones are dropped at once (`server.maxConnections`). */
  maxConnections: number;
  /**
   * How long a signed request for an address the index does not know yet waits for it before the 401. The payer
   * answers a mailbox creation once its transaction is in a block, while the index only learns it from the
   * finalized chain (~15 s later): without this wait the app's first requests for a new address are refused.
   * Unknown addresses are public anyway (the registry is on chain), so waiting reveals nothing. 0: no wait.
   */
  newAddressWaitMs: number;
  /** Requests waiting for a new address at once; past it an unknown address gets its 401 at once. */
  newAddressWaiters: number;
  /** Of those, how many may wait for one same address (only its key holder can sign for it). */
  newAddressWaitersPerAddress: number;
  /** How often a waiting request looks the address up again. */
  newAddressPollMs: number;
};

export const DEFAULT_API_LIMITS: ApiLimits = {
  // Ten times the old per-IP limit (600 a minute): a profile polls each mailbox every 10-30 s (two signed requests at
  // most), so this serves a few hundred mailboxes polling at once, while signature checks stay around 100 a second.
  global: { limit: 6000, windowMs: 60_000, paid: 3000 },
  // An app's failures are rare (a clock far off, a request repeated after a lost answer).
  authFailures: { limit: 600, windowMs: 60_000 },
  perAddress: { limit: 120, windowMs: 60_000 },
  // A profile asks every 20 s on average, 5 s at the least (and the full one at each opening and every half hour or so):
  // room for 2000 profiles at once, and half as many again paying.
  bulletin: { limit: 6000, windowMs: 60_000, paid: 3000 },
  pageSize: 500,
  largeDownloadBytes: 1024 * 1024,
  largeDownloadSlots: 4,
  responseTimeoutMs: 120_000,
  // Well above the delivery slots (64 + 8) and downloads, still a small amount of sockets and memory.
  maxConnections: 512,
  // Finality (~13 s on the devnet) plus the indexer and the registry sync, with room to spare. Provisional: 45 s, not 25 s, for a public network, where finality runs over many validators and
  // the indexer and node are a remote service (Blockfrost) whose latency adds up. The wait ends as soon as the
  // address is known, so a quicker network answers just as fast. The settling window (registry/settling.ts, 60 s)
  // covers the same lag and stays longer.
  newAddressWaitMs: 45_000,
  newAddressWaiters: 32,
  // The app syncs an address one request at a time; 2 leaves room for a retry still open.
  newAddressWaitersPerAddress: 2,
  newAddressPollMs: 250,
};

export type ApiDeps = {
  /**
   * Hosts a request may be signed for: `canonicalHost` of each configured base URL (the clearnet name and the onion
   * address), asked on every request since the onion address can appear while the server runs. An empty list rejects
   * every signed request. The Host header plays no part.
   */
  hosts: () => readonly string[];
  directory: Pick<AddressDirectory, 'box'>;
  store: Pick<MailboxStore, 'list' | 'get' | 'envelopeSize' | 'deliver' | 'hasRoomFor' | 'setRead' | 'delete'>;
  nonceStore: NonceStore;
  log: Logger;
  limits?: Partial<ApiLimits>;
  /** Limits of the anonymous delivery route. */
  deliverLimits?: Partial<DeliverLimits>;
  /** Current time in milliseconds. */
  now?: () => number;
  /** Whether the address index is up to date (`RegistrySync.healthy`; always true by default). */
  directoryHealthy?: () => boolean;
  /** The mail service's proof of work, for deliveries (default: off; the server's start passes the operator's). */
  pow?: PowService;
  /** The proof of work of the reads past their caps (default: `pow`; the server's start gives them one of their own). */
  readPow?: PowService;
  /** Send stamps on deliveries (default: none, as `NIGHTMAIL_STAMP=off`). */
  stamps?: StampService;
  /** The bulletin of news (default: none; its routes then answer 404, like a server older than it). */
  bulletin?: Pick<Bulletin, 'serve' | 'keyOf' | 'id'>;
  /** The drawers of mail nobody downloaded (NIGHTMAIL_DRAWER=on; default: none, and their paths answer 404). */
  drawer?: Pick<Drawer, 'list' | 'newest' | 'read' | 'taken'>;
  /** The addresses' X-Wing public keys (api/kem.ts; default: none, and their paths answer 404). */
  kem?: Pick<Kem, 'handle'>;
  /** The private boxes (NIGHTMAIL_BOXES=on; default: none, and their paths answer 404 like any unknown one). */
  boxes?: Pick<Boxes, 'handle'>;
  /** The conversation lists (with the private boxes; default: none, and their paths answer 404). */
  lists?: Pick<Lists, 'handle'>;
  /** The backpacks (with the private boxes; default: none, and their paths answer 404). */
  packs?: Pick<Packs, 'handle'>;
  /** The parcels of long mail (with the private boxes and their own switch; default: none, and their paths answer 404). */
  parcels?: Pick<Parcels, 'handle'>;
  /**
   * The sink of the apps' cover traffic (NIGHTMAIL_ROUNDS=on; api/sink.ts): deliveries to the
   * reserved mailbox `SINK_HEX` and, with the boxes on, writes of the box `SINK_HEX` are dropped. Default: none, and
   * those are an unknown mailbox (404) and a box write with a bad signature (400), as before.
   */
  sink?: Pick<Sink, 'deliver' | 'box'>;
  /** Where the time real deliveries take is noted, for the sink to answer as late (api/sink.ts; default: nowhere). */
  writeTimes?: WriteTimes;
  /** The length of a round in seconds, told in `/v1/time` (with rounds; default: none, and nothing is told). */
  roundS?: number;
};

export type Route =
  | { kind: 'time' }
  | { kind: 'pow' }
  | { kind: 'bulletin'; full: boolean; from?: number }
  | { kind: 'list'; addrKey: string; since: number }
  | { kind: 'message'; addrKey: string; id: string }
  | { kind: 'flags'; addrKey: string; read: string[]; unread: string[] }
  | { kind: 'delete'; addrKey: string; ids: string[] }
  | { kind: 'drawer'; addrKey: string }
  | { kind: 'tranches'; addrKey: string; id: string }
  | { kind: 'taken'; addrKey: string; ids: string[] }
  | { kind: 'deliver'; addrKey: string };

const TIME_PATH = '/v1/time';
const POW_PATH = '/v1/pow';
const BULLETIN_PATH = '/v1/bulletin';
const BULLETIN_FULL_PATH = '/v1/bulletin/full';
const BULLETIN_FROM_PATH = /^\/v1\/bulletin\?from=(0|[1-9][0-9]{0,11})$/;
const LIST_PATH = /^\/v1\/box\/([0-9a-f]{64})\/messages(?:\?since=(0|[1-9][0-9]{0,14}))?$/;
const MESSAGE_PATH = /^\/v1\/box\/([0-9a-f]{64})\/messages\/([0-9a-f]{32})$/;
const FLAGS_PATH =
  /^\/v1\/box\/([0-9a-f]{64})\/flags\?(?:read=((?:[0-9a-f]{32})+)(?:&unread=((?:[0-9a-f]{32})+))?|unread=((?:[0-9a-f]{32})+))$/;
const DELETE_PATH = /^\/v1\/box\/([0-9a-f]{64})\/delete\?ids=((?:[0-9a-f]{32})+)$/;
const DRAWER_PATH = /^\/v1\/box\/([0-9a-f]{64})\/drawer(?:\/([0-9a-f]{32}))?$/;
const TAKEN_PATH = /^\/v1\/box\/([0-9a-f]{64})\/drawer\/taken\?ids=((?:[0-9a-f]{32})+)$/;
const DELIVER_PATH = /^\/v1\/box\/([0-9a-f]{64})\/deliver$/;

/** Tranches of a drawer in one answer: just under 1 MiB. */
export const DRAWER_READ = 15;

/** Message ids written one after the other. */
const idsIn = (text: string | undefined) => text?.match(/.{32}/g) ?? [];

/** The read marks of a flags path, or undefined if there are too many or one is repeated. */
function flagsRoute(match: RegExpExecArray): Route | undefined {
  const read = idsIn(match[2]);
  const unread = idsIn(match[3] ?? match[4]);
  const ids = [...read, ...unread];
  if (ids.length > MAX_READ_MARKS || new Set(ids).size !== ids.length) return undefined;
  return { kind: 'flags', addrKey: match[1]!, read, unread };
}

/** The ids of a delete path (or of a drawer's confirmation), or undefined if there are too many or one is repeated. */
function idsRoute(kind: 'delete' | 'taken', match: RegExpExecArray, most: number): Route | undefined {
  const ids = idsIn(match[2]);
  if (ids.length > most || new Set(ids).size !== ids.length) return undefined;
  return { kind, addrKey: match[1]!, ids };
}

/** Route of a request from its raw target; undefined unless it is exactly one of those above. */
export function parseRoute(url: string | undefined): Route | undefined {
  if (url === undefined) return undefined;
  if (url === TIME_PATH) return { kind: 'time' };
  if (url === POW_PATH) return { kind: 'pow' };
  if (url === BULLETIN_PATH) return { kind: 'bulletin', full: false };
  if (url === BULLETIN_FULL_PATH) return { kind: 'bulletin', full: true };
  const bulletinFrom = BULLETIN_FROM_PATH.exec(url);
  if (bulletinFrom) {
    const from = Number(bulletinFrom[1]);
    return from % FROM_STEP_S === 0 ? { kind: 'bulletin', full: false, from } : undefined;
  }
  const list = LIST_PATH.exec(url);
  if (list) return { kind: 'list', addrKey: list[1]!, since: Number(list[2] ?? 0) };
  const message = MESSAGE_PATH.exec(url);
  if (message) return { kind: 'message', addrKey: message[1]!, id: message[2]! };
  const flags = FLAGS_PATH.exec(url);
  if (flags) return flagsRoute(flags);
  const remove = DELETE_PATH.exec(url);
  if (remove) return idsRoute('delete', remove, MAX_DELETES);
  const drawer = DRAWER_PATH.exec(url);
  if (drawer) return drawer[2] ? { kind: 'tranches', addrKey: drawer[1]!, id: drawer[2] } : { kind: 'drawer', addrKey: drawer[1]! };
  const taken = TAKEN_PATH.exec(url);
  if (taken) return idsRoute('taken', taken, MAX_TAKEN);
  const deliver = DELIVER_PATH.exec(url);
  return deliver ? { kind: 'deliver', addrKey: deliver[1]! } : undefined;
}

// Errors: fixed body, no details.
const UNAUTHORIZED = json(401, { error: 'unauthorized' }, { 'WWW-Authenticate': 'NightMail-Signature' });
const methodNotAllowed = (allow: string) => json(405, { error: 'method_not_allowed' }, { Allow: allow });
const GET_ONLY = methodNotAllowed('GET');
const POST_ONLY = methodNotAllowed('POST');

type DrawerRoute = Extract<Route, { kind: 'drawer' | 'tranches' | 'taken' }>;
type BoxRoute = Extract<Route, { kind: 'list' | 'message' | 'flags' | 'delete' }> | DrawerRoute;
const SAVED: Reply = json(200, { status: 'saved' });
const DELETED: Reply = json(200, { status: 'deleted' });
type Credentials = NonNullable<ReturnType<typeof parseAuthHeaders>>;

class MailboxApi {
  private readonly deps: ApiDeps;
  private readonly limits: ApiLimits;
  private readonly now: () => number;
  private readonly global: FreeFirstAdmission;
  private readonly authFailures: GlobalCap;
  private readonly perAddress: RateLimiter;
  private readonly bulletins: FreeFirstAdmission;
  private readonly downloads: Slots;
  private readonly newAddressWaiters: Slots;
  private readonly waitersFull: Alarm;
  /** Waiting requests per address (hex addrKey; absent: none). */
  private readonly waitingByAddress = new Map<string, number>();
  private readonly deliveries: Deliveries;

  constructor(deps: ApiDeps) {
    this.deps = deps;
    this.limits = { ...DEFAULT_API_LIMITS, ...deps.limits };
    this.now = deps.now ?? Date.now;
    const readPow = deps.readPow ?? deps.pow ?? new PowService('mail', POW_OFF, deps.log);
    this.global = new FreeFirstAdmission(readPow, 'api-requests', this.limits.global, deps.log);
    this.authFailures = new GlobalCap('api-auth-failures', this.limits.authFailures, deps.log);
    this.perAddress = new RateLimiter(this.limits.perAddress);
    this.bulletins = new FreeFirstAdmission(readPow, 'api-bulletins', this.limits.bulletin, deps.log);
    this.downloads = new Slots(this.limits.largeDownloadSlots);
    this.newAddressWaiters = new Slots(this.limits.newAddressWaiters);
    this.waitersFull = new Alarm(deps.log, 'new-address-waiters', `${this.limits.newAddressWaiters} at once`);
    this.deliveries = new Deliveries({
      directory: deps.directory, store: deps.store, log: deps.log, now: this.now,
      ...(deps.deliverLimits && { limits: deps.deliverLimits }),
      ...(deps.directoryHealthy && { directoryHealthy: deps.directoryHealthy }),
      ...(deps.pow && { pow: deps.pow }),
      ...(deps.stamps && { stamps: deps.stamps }),
      ...(deps.writeTimes && { times: deps.writeTimes }),
    });
  }

  /** Whether the request comes from the key holder of `box`: authentic, fresh and not replayed. */
  private authenticate(req: IncomingMessage, box: DirectoryEntry, credentials: Credentials, seconds: number): boolean {
    const { hosts, nonceStore, log } = this.deps;
    const request = {
      version: MAILBOX_API_VERSION, method: req.method!, path: req.url!, addrKey: box.addrKey,
      timestamp: credentials.timestamp, nonce: credentials.nonce,
    };
    // One host after another until the signature matches one. Only a bad signature moves on: a stale request is stale
    // for every host, and the nonce is stored (or found replayed) only once a signature has matched.
    let result: ReturnType<typeof authenticateRequest> = { ok: false, reason: 'bad-signature' };
    for (const host of hosts()) {
      result = authenticateRequest({ ...request, host }, credentials.signature, { authPublicKey: box.authPk, now: seconds, nonceStore });
      if (result.ok || result.reason !== 'bad-signature') break;
    }
    if (!result.ok) log.debug(`api: unauthorized (${result.reason})`);
    return result.ok;
  }

  /**
   * The box for an address the index does not know yet, once it learns it (see `newAddressWaitMs`); undefined if it
   * does not within the wait, or too many requests are already waiting. The address only ever comes from the index,
   * which only holds what the finalized chain has: nothing is trusted earlier.
   */
  private async newAddress(addrKeyHex: string): Promise<DirectoryEntry | undefined> {
    const { newAddressWaitMs, newAddressPollMs, newAddressWaitersPerAddress } = this.limits;
    if (newAddressWaitMs <= 0) return undefined;
    const waiting = this.waitingByAddress.get(addrKeyHex) ?? 0;
    if (waiting >= newAddressWaitersPerAddress) return undefined;
    if (!this.newAddressWaiters.tryAcquire()) {
      const now = this.now();
      this.waitersFull.raise(now, now + 60_000);
      return undefined;
    }
    this.waitingByAddress.set(addrKeyHex, waiting + 1);
    try {
      // Measured on the monotonic clock: a step of the wall clock (NTP, a VM resyncing its time) must neither cut the
      // wait short nor stretch it.
      const deadline = performance.now() + newAddressWaitMs;
      while (performance.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, Math.min(newAddressPollMs, Math.max(0, deadline - performance.now()))).unref());
        const box = this.deps.directory.box(addrKeyHex);
        if (box) return box;
      }
      return undefined;
    } finally {
      this.newAddressWaiters.release();
      const left = (this.waitingByAddress.get(addrKeyHex) ?? 1) - 1;
      if (left > 0) this.waitingByAddress.set(addrKeyHex, left);
      else this.waitingByAddress.delete(addrKeyHex);
    }
  }

  /** A message's envelope; if large, it holds a slot released once sending finishes. */
  private message(box: DirectoryEntry, id: string): Reply {
    const { store } = this.deps;
    const size = store.envelopeSize(box.addrKey, id);
    if (size === undefined) return NOT_FOUND;
    if (size <= this.limits.largeDownloadBytes) return this.envelope(box, id);
    if (!this.downloads.tryAcquire()) return BUSY;
    try {
      return { ...this.envelope(box, id), release: () => this.downloads.release() };
    } catch (error) {
      this.downloads.release();
      throw error;
    }
  }

  private envelope(box: DirectoryEntry, id: string): Reply {
    const envelope = this.deps.store.get(box.addrKey, id);
    return envelope ? { status: 200, type: 'application/octet-stream', body: envelope } : NOT_FOUND;
  }

  private serve(box: DirectoryEntry, route: BoxRoute): Reply {
    if (route.kind === 'message') return this.message(box, route.id);
    if (route.kind === 'flags') {
      this.deps.store.setRead(box.addrKey, route.read, route.unread);
      return SAVED;
    }
    if (route.kind === 'delete') {
      this.deps.store.delete(box.addrKey, route.ids);
      return DELETED;
    }
    const { bulletin, drawer } = this.deps;
    if (route.kind !== 'list') return drawer ? this.drawer(drawer, box, route) : NOT_FOUND;
    const page = this.deps.store.list(box.addrKey, route.since, this.limits.pageSize);
    const newest = drawer?.newest(box.addrKey, this.seconds());
    return json(200, {
      ...page,
      ...(bulletin && { bulletin: { id: bulletin.id, key: bulletin.keyOf(box.addrKey) } }),
      ...(newest !== undefined && { drawer: newest }),
    });
  }

  private seconds(): number {
    return Math.floor(this.now() / 1000);
  }

  private drawer(drawer: NonNullable<ApiDeps['drawer']>, { addrKey }: DirectoryEntry, route: DrawerRoute): Reply {
    if (route.kind === 'taken') {
      drawer.taken(addrKey, route.ids);
      return DELETED;
    }
    if (route.kind === 'drawer') return json(200, { tranches: drawer.list(addrKey, this.seconds()) });
    const tranches = drawer.read(addrKey, route.id, DRAWER_READ, this.seconds());
    if (tranches.length === 0) return NOT_FOUND;
    return { status: 200, type: 'application/octet-stream', body: Buffer.concat(tranches.flatMap(({ id, sealed }) => [id, sealed])) };
  }

  /** The bulletin of news: the same bytes for whoever asks. */
  private bulletin(req: IncomingMessage, full: boolean, from: number | undefined, time: number): Reply {
    const { bulletin } = this.deps;
    if (!bulletin) return NOT_FOUND;
    const refused = this.bulletins.check(req.headers, time);
    if (refused) return refused;
    return { status: 200, type: 'application/octet-stream', body: bulletin.serve(time, full, from) };
  }

  /**
   * A mailbox route: authenticate, count against that address's limit, then serve. An address the index does not
   * know yet may be one just created: the request waits for it (`newAddress`) before its 401.
   */
  private box(req: IncomingMessage, route: BoxRoute, time: number): Reply | Promise<Reply> {
    const credentials = parseAuthHeaders(req.headers);
    if (!credentials) {
      this.deps.log.debug('api: unauthorized (bad-headers)');
      return UNAUTHORIZED;
    }
    const known = this.deps.directory.box(route.addrKey);
    if (known) return this.authorized(req, route, time, credentials, known);
    return this.newAddress(route.addrKey).then((box) => {
      if (box) return this.authorized(req, route, time, credentials, box);
      this.deps.log.debug('api: unauthorized (unknown-address)');
      return UNAUTHORIZED;
    });
  }

  /**
   * Authenticates against `box` with the time the request arrived, then counts it (from everyone, then for its
   * address) and serves it. A request that fails is counted only for the operator's alarm.
   */
  private authorized(req: IncomingMessage, route: BoxRoute, time: number, credentials: Credentials, box: DirectoryEntry): Reply {
    if (!this.authenticate(req, box, credentials, Math.floor(time / 1000))) {
      this.authFailures.hit(time);
      return UNAUTHORIZED;
    }
    const refused = this.global.check(req.headers, time);
    if (refused) return refused;
    if (!this.perAddress.hit(route.addrKey, time)) return rateLimited(this.limits.perAddress);
    return this.serve(box, route);
  }

  /** A reply now (the body is not read), or a promise of one from the delivery route (null: connection lost). */
  private route(req: IncomingMessage): Reply | Promise<Reply | null> {
    const time = this.now();
    const route = parseRoute(req.url);
    const { sink } = this.deps;
    if (!route) {
      const kem = this.deps.kem && parseKemRoute(req.url);
      if (kem) return this.deps.kem!.handle(req, kem, time);
      const list = this.deps.lists && parseListRoute(req.url);
      if (list) return this.deps.lists!.handle(req, list, time);
      const pack = this.deps.packs && parsePackRoute(req.url);
      if (pack) return this.deps.packs!.handle(req, pack, time);
      const parcel = this.deps.parcels && parseParcelRoute(req.url);
      if (parcel) return this.deps.parcels!.handle(req, parcel, time);
      const box = this.deps.boxes && parseBoxRoute(req.url);
      if (box && sink && box.kind === 'box' && box.id === SINK_HEX && req.method === 'POST') return sink.box(req, time);
      return box ? this.deps.boxes!.handle(req, box, time) : NOT_FOUND;
    }
    if (route.kind === 'deliver' && sink && route.addrKey === SINK_HEX && req.method === 'POST') return sink.deliver(req, time);
    if (route.kind === 'deliver') return req.method === 'POST' ? this.deliveries.deliver(req, route.addrKey, time) : POST_ONLY;
    if ((route.kind === 'drawer' || route.kind === 'tranches' || route.kind === 'taken') && !this.deps.drawer) return NOT_FOUND;
    if (route.kind === 'flags' || route.kind === 'delete' || route.kind === 'taken') return req.method === 'POST' ? this.box(req, route, time) : POST_ONLY;
    if (req.method !== 'GET') return GET_ONLY;
    if (route.kind === 'time') return json(200, { time: Math.floor(time / 1000), ...(this.deps.roundS !== undefined && { round: this.deps.roundS }) });
    if (route.kind === 'pow') return json(200, { pow: this.deliveries.powChallenge(time) });
    if (route.kind === 'bulletin') return this.bulletin(req, route.full, route.from, time);
    return this.box(req, route, time);
  }

  private internalError(error: unknown): Reply {
    this.deps.log.warn(`api: internal error (${errorKind(error)})`);
    return INTERNAL_ERROR;
  }

  handle(req: IncomingMessage, res: ServerResponse): void {
    // A pipelined request on the same connection arrives without a socket: the previous one closes the
    // connection (`Connection: close`) so this response could never be sent. It is not processed at all,
    // so it costs no signature check, nonce or slot.
    if (res.socket === null) return;
    let outcome: Reply | Promise<Reply | null>;
    try {
      outcome = this.route(req);
    } catch (error) {
      outcome = this.internalError(error);
    }
    if (!(outcome instanceof Promise)) {
      req.resume(); // the body, if any, is not needed: discarded while the connection closes
      send(res, outcome, this.limits.responseTimeoutMs);
      return;
    }
    void outcome.catch((error: unknown) => this.internalError(error)).then((reply) => {
      if (reply === null || res.destroyed || !res.socket || res.socket.destroyed) res.destroy();
      else send(res, reply, this.limits.responseTimeoutMs);
    });
  }
}

export function createMailboxApi(deps: ApiDeps): (req: IncomingMessage, res: ServerResponse) => void {
  const api = new MailboxApi(deps);
  return (req, res) => api.handle(req, res);
}

/** Largest request head (the stamp header is up to MAX_STAMP_HEADER_LENGTH, 16 KiB, plus the rest). */
export const MAX_HEADER_BYTES = 20 * 1024;

/** API HTTP server; the caller runs `listen(port, '127.0.0.1')`. */
export function createApiServer(deps: ApiDeps): http.Server {
  // The request deadline only matters for a delivery body (the other routes answer as soon as the headers are
  // in, which `headersTimeout` bounds). The route cuts a body at `bodyTimeoutMs` at the latest; this is the backstop.
  const requestTimeout = deliverLimitsOf(deps.deliverLimits).bodyTimeoutMs + 5000;
  const { maxConnections } = { ...DEFAULT_API_LIMITS, ...deps.limits };
  if (!Number.isSafeInteger(maxConnections) || maxConnections < 1) throw new RangeError('maxConnections: expected a positive integer');
  const server = http.createServer(
    // connectionsCheckingInterval: without it, header and request timeouts are only checked every 30 s.
    // maxHeaderSize: a NightMail-Stamp header alone is about 7.9 KB.
    { maxHeaderSize: MAX_HEADER_BYTES, headersTimeout: 5000, requestTimeout, keepAliveTimeout: 5000, connectionsCheckingInterval: 1000 },
    createMailboxApi(deps),
  );
  server.maxConnections = maxConnections;
  return server;
}
