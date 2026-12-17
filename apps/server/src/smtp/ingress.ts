// SMTP ingress: receives mail for registry addresses and stores it sealed.
//
// RCPT TO: every non-deliverable address gets the same `550`. Past a per-IP `550` limit the IP gets
// `451` for everything, so it cannot probe which addresses exist; while chain sync is unhealthy,
// unknown addresses get `451` instead of a permanent `550`. Per IP here, unlike the HTTP services: SMTP comes from
// other mail servers, straight and never through Tor, so their addresses do tell them apart.
// An address whose X-Wing key is not here yet (registry/kem-keys.ts) gets `451`, only for that recipient: there is no
// other encryption to fall back to, so nothing of its mail is taken, and the sender's server keeps it and tries again.
// DATA: kept in memory only, byte-counted as it arrives (SIZE alone is not trusted). Large messages take
// one of a few slots, since sealing 25 MiB needs about 96 MiB transiently. Sealed per recipient and
// stored all or nothing; the received chunks and the assembled plaintext are zeroed, and they are never logged or
// written to disk (the library keeps DATA in memory too; in the preprod container the root file system is read-only).
// On a real domain, RFC 5321 requires accepting `postmaster`, which must then be routed to the operator
// before the registry lookup (reserved names currently get `550`).
//
// Before the port is ever published (today it is not): STARTTLS is offered only with a
// certificate (NIGHTMAIL_SMTP_TLS_CERT_FILE and NIGHTMAIL_SMTP_TLS_KEY_FILE, TLS 1.2 or later); each IP may hold a few
// connections at once and every connection has an overall deadline besides the idle one, so that one sender cannot
// take every slot by sending a byte now and then; bytes are capped per box and per hour like the delivery route
// (over the box's budget the copy is dropped, answered as stored) and from everyone (451 past it, so the disk
// cannot grow without bound); VRFY and EXPN are off. What is still missing: sender authentication (SPF, DKIM,
// DMARC) and `postmaster`.
import { readFileSync } from 'node:fs';
import type { Socket } from 'node:net';
import { SMTPServer, type SMTPServerAddress, type SMTPServerDataStream, type SMTPServerSession } from 'smtp-server';
import { envelopeLengthForV2, MAX_PLAINTEXT_LENGTH_V2, sealMailboxV2 } from '@nightmail/core-ts';
import { GlobalCap, RateLimiter, type RateLimit, Slots } from '../limits.ts';
import { errorKind, type Logger } from '../log.ts';
import { type Delivery, type MailboxStore, QuotaExceeded } from '../mailbox/store.ts';
import type { AddressDirectory, DirectoryEntry } from '../registry/directory.ts';
import type { KemKeys } from '../registry/kem-keys.ts';

/** SMTP ingress limits. The defaults are provisional. */
export type IngressLimits = {
  /** Maximum message size (DATA bytes, after dot-unstuffing). */
  maxMessageBytes: number;
  /** From this size on, a message holds a "large message" slot while it is received and sealed. */
  largeMessageBytes: number;
  /** Concurrent large messages. */
  largeMessageSlots: number;
  /** Recipients per message (each one is a separate sealing). */
  maxRecipients: number;
  /** Concurrent connections. */
  maxClients: number;
  /** `550`s per IP before answering `451` to everything. */
  unknownRecipients: RateLimit;
  /** Maximum connection idle time. */
  socketTimeoutMs: number;
  /** Longest a connection may last, however active (it is then closed). */
  sessionTimeoutMs: number;
  /** Concurrent connections from one IP (421 past it). */
  maxClientsPerIp: number;
  /** Stored envelope bytes per destination box (over it, that box's copy is dropped and the message still accepted). */
  bytesPerBox: RateLimit;
  /** Stored envelope bytes from everyone (451 past it, try again later). */
  bytesGlobal: RateLimit;
};

export const DEFAULT_INGRESS_LIMITS: IngressLimits = {
  maxMessageBytes: 25 * 1024 * 1024,
  largeMessageBytes: 1024 * 1024,
  largeMessageSlots: 2,
  maxRecipients: 10,
  maxClients: 20,
  unknownRecipients: { limit: 10, windowMs: 60_000 },
  socketTimeoutMs: 60_000,
  // A 25 MiB message takes well under a minute on any link a mail server uses; 10 minutes leaves room for several.
  sessionTimeoutMs: 10 * 60_000,
  maxClientsPerIp: 3,
  // The same as the delivery route (api/deliver.ts): one largest message and 8 MiB more an hour per box, 1 GiB an hour
  // from everyone.
  bytesPerBox: { limit: 40 * 1024 * 1024, windowMs: 3_600_000 },
  bytesGlobal: { limit: 1024 * 1024 * 1024, windowMs: 3_600_000 },
};

/** STARTTLS certificate and key (PEM), read once at start. Absent: STARTTLS is not offered. */
export type SmtpTls = { cert: Buffer; key: Buffer };

export type IngressDeps = {
  /** Mail domain, lowercase (`nightmail.local`). */
  domain: string;
  directory: Pick<AddressDirectory, 'recipient'>;
  /** The X-Wing keys mail is sealed to. */
  kemKeys: Pick<KemKeys, 'keyOf'>;
  store: Pick<MailboxStore, 'deliver' | 'hasRoomFor'>;
  log: Logger;
  limits?: Partial<IngressLimits>;
  /** Current time in milliseconds. */
  now?: () => number;
  /** Whether the address index is up to date (`RegistrySync.healthy`; always true by default). */
  directoryHealthy?: () => boolean;
  /** STARTTLS (absent: not offered). */
  tls?: SmtpTls;
};

type SmtpReply = Error & { responseCode: number };
/** SMTP error reply; `smtp-server` prepends the enhanced status code matching the reply code. */
const reply = (responseCode: number, text: string): SmtpReply => Object.assign(new Error(text), { responseCode });

// Fixed texts (the library adds the enhanced code: 550 → 5.1.1, 552 → 5.2.2, 451 → 4.3.0). A full mailbox has no
// answer of its own: its mail is accepted like any other and dropped, so that nobody can ask
// whether a box is full.
const NO_SUCH_MAILBOX = () => reply(550, 'No such mailbox here');
const DIRECTORY_STALE = () => reply(451, 'Recipient not verifiable now, try again later');
const NO_KEY_YET = () => reply(451, 'Mailbox not ready yet, try again later');
const TOO_MANY_UNKNOWN = () => reply(451, 'Too many unknown recipients, try again later');
const TOO_BIG = () => reply(552, 'Message too big');
const BUSY = () => reply(451, 'Server busy, try again later');
const TOO_MANY_CONNECTIONS = () => reply(421, 'Too many connections from your address, try again later');
const LOCAL_ERROR = () => reply(451, 'Local error, try again later');

/** Local part of an address in our domain (domain compared case-insensitively), or undefined. */
export function localPartOf(address: string, domain: string): string | undefined {
  const at = address.lastIndexOf('@');
  if (at < 1 || address.slice(at + 1).toLowerCase() !== domain) return undefined;
  return address.slice(0, at);
}

type Verdict = 'ok' | 'too-big' | 'busy';

/** The incoming message: kept in memory while it fits and there is room for it. */
class Intake {
  private readonly limits: IngressLimits;
  private readonly slots: Slots;
  private chunks: Uint8Array[] = [];
  private size = 0;
  private holdsSlot = false;
  verdict: Verdict = 'ok';

  constructor(limits: IngressLimits, slots: Slots) {
    this.limits = limits;
    this.slots = slots;
  }

  push(chunk: Uint8Array): void {
    this.size += chunk.length;
    if (this.verdict !== 'ok') {
      chunk.fill(0); // the rest is read and discarded
      return;
    }
    if (this.size > this.limits.maxMessageBytes) return this.give('too-big');
    if (this.size > this.limits.largeMessageBytes && !this.holdsSlot) {
      if (!this.slots.tryAcquire()) return this.give('busy');
      this.holdsSlot = true;
    }
    this.chunks.push(chunk);
  }

  private give(verdict: Verdict): void {
    this.verdict = verdict;
    this.release();
  }

  /** The whole message; the received chunks are zeroed and dropped from here (the caller zeroes the message). */
  take(): Buffer {
    const message = Buffer.concat(this.chunks);
    this.wipe();
    return message;
  }

  /** Zeroes and drops the received chunks: no copy of the plaintext is left for the garbage collector to free. */
  private wipe(): void {
    for (const chunk of this.chunks) chunk.fill(0);
    this.chunks = [];
  }

  /** Drops the received data and the slot, if held. Safe to call more than once. */
  release(): void {
    this.wipe();
    if (!this.holdsSlot) return;
    this.holdsSlot = false;
    this.slots.release();
  }
}

type RcptCallback = (error?: Error | null) => void;
type DataCallback = (error?: Error | null, message?: string) => void;

const REJECTIONS: Record<Exclude<Verdict, 'ok'>, () => SmtpReply> = { 'too-big': TOO_BIG, busy: BUSY };

/** A recipient's mailbox and the X-Wing key its mail is sealed to. */
type Recipient = { addrKey: Uint8Array; kemKey: Uint8Array };

function* sealedFor(boxes: Recipient[], message: Uint8Array): Generator<Delivery> {
  for (const { addrKey, kemKey } of boxes) yield { addrKey, envelope: sealMailboxV2(addrKey, kemKey, message), origin: 'smtp' };
}

/** `RCPT TO` and `DATA` handlers (kept apart from the server so they can be mounted anywhere). */
export class Ingress {
  readonly limits: IngressLimits;
  private readonly deps: IngressDeps;
  private readonly now: () => number;
  private readonly unknownRecipients: RateLimiter;
  private readonly slots: Slots;
  private readonly directoryHealthy: () => boolean;
  private readonly bytesPerBox: RateLimiter;
  private readonly bytesGlobal: GlobalCap;
  /** Open connections per IP, and the sessions counted in it (an IP leaves the map with its last connection). */
  private readonly perIp = new Map<string, number>();
  private readonly counted = new Set<string>();
  /** When the unknown-recipient limiter was last swept of expired IPs (they are kept no longer than their window). */
  private sweptAt = Number.NEGATIVE_INFINITY;

  constructor(deps: IngressDeps) {
    this.limits = { ...DEFAULT_INGRESS_LIMITS, ...deps.limits };
    if (this.limits.maxMessageBytes > MAX_PLAINTEXT_LENGTH_V2) throw new RangeError('maxMessageBytes: larger than a mailbox envelope can hold');
    this.deps = deps;
    this.now = deps.now ?? Date.now;
    this.directoryHealthy = deps.directoryHealthy ?? (() => true);
    this.unknownRecipients = new RateLimiter(this.limits.unknownRecipients);
    this.slots = new Slots(this.limits.largeMessageSlots);
    this.bytesPerBox = new RateLimiter(this.limits.bytesPerBox);
    this.bytesGlobal = new GlobalCap('smtp-bytes', this.limits.bytesGlobal, deps.log);
  }

  /** A new connection: refused (421) if its IP already holds `maxClientsPerIp`. */
  onConnect(session: SMTPServerSession, callback: (error?: Error | null) => void): void {
    const ip = session.remoteAddress;
    const open = this.perIp.get(ip) ?? 0;
    if (open >= this.limits.maxClientsPerIp) return callback(TOO_MANY_CONNECTIONS());
    this.perIp.set(ip, open + 1);
    this.counted.add(session.id);
    callback();
  }

  onClose(session: SMTPServerSession): void {
    if (!this.counted.delete(session.id)) return;
    const ip = session.remoteAddress;
    const left = (this.perIp.get(ip) ?? 1) - 1;
    if (left <= 0) this.perIp.delete(ip);
    else this.perIp.set(ip, left);
  }

  private recipientOf(address: string): DirectoryEntry | undefined {
    const localPart = localPartOf(address, this.deps.domain);
    return localPart === undefined ? undefined : this.deps.directory.recipient(localPart);
  }

  /** Mailboxes of the accepted recipients, deduplicated (two spellings of the same address), with their keys. */
  private boxesOf(session: SMTPServerSession): Recipient[] | undefined {
    const boxes = new Map<string, Recipient>();
    for (const { address } of session.envelope.rcptTo) {
      const box = this.recipientOf(address);
      const kemKey = box && this.deps.kemKeys.keyOf(box);
      if (!kemKey) return undefined; // both were there at RCPT TO, and neither ever goes
      boxes.set(Buffer.from(box.addrKey).toString('hex'), { addrKey: box.addrKey, kemKey });
    }
    return [...boxes.values()];
  }

  /**
   * Seals and stores the message for all its recipients that have room, all of them or none. A recipient without room
   * is dropped from the delivery and the message is still accepted, as if stored (a full box must not be told apart from one that stored it).
   * Zeroes the plaintext when done.
   */
  private deliver(message: Buffer, session: SMTPServerSession): SmtpReply | null {
    const { store, log } = this.deps;
    try {
      const all = this.boxesOf(session);
      if (!all) return LOCAL_ERROR();
      const length = envelopeLengthForV2(message.length);
      const time = this.now();
      const hex = (box: Recipient) => Buffer.from(box.addrKey).toString('hex');
      const boxes = all.filter((box) => store.hasRoomFor(box.addrKey, length) && this.bytesPerBox.allows(hex(box), time, length));
      if (boxes.length < all.length) log.debug(`smtp: ${all.length - boxes.length} mailbox(es) full or over their hourly bytes, dropped`);
      if (boxes.length > 0) {
        // From everyone: a temporary refusal, so a real sender tries again later and the disk cannot grow without bound.
        if (!this.bytesGlobal.hit(time, length * boxes.length)) return BUSY();
        try {
          store.deliver(sealedFor(boxes, message), Math.floor(time / 1000));
        } catch (error) {
          this.bytesGlobal.refund(time, length * boxes.length);
          throw error;
        }
        for (const box of boxes) this.bytesPerBox.hit(hex(box), time, length);
      }
      // Debug only: the log timestamp would give the exact second of `received_at`, which is kept to the minute.
      log.debug(`smtp: message stored in ${boxes.length} mailbox(es)`);
      return null;
    } catch (error) {
      // Room was checked just before: only a delivery racing for the same box gets here. Try again later.
      if (error instanceof QuotaExceeded) return LOCAL_ERROR();
      log.warn(`smtp: delivery failed (${errorKind(error)})`);
      return LOCAL_ERROR();
    } finally {
      message.fill(0);
    }
  }

  onRcptTo(address: SMTPServerAddress, session: SMTPServerSession, callback: RcptCallback): void {
    const ip = session.remoteAddress;
    const time = this.now();
    if (time - this.sweptAt >= this.limits.unknownRecipients.windowMs) {
      this.unknownRecipients.sweep(time);
      this.sweptAt = time;
    }
    if (!this.unknownRecipients.allows(ip, time)) return callback(TOO_MANY_UNKNOWN());
    const box = this.recipientOf(address.address);
    if (!box) {
      this.unknownRecipients.hit(ip, time);
      return callback(this.directoryHealthy() ? NO_SUCH_MAILBOX() : DIRECTORY_STALE());
    }
    if (!this.deps.kemKeys.keyOf(box)) {
      this.deps.log.debug('smtp: recipient without its encryption key yet, deferred');
      return callback(NO_KEY_YET());
    }
    callback();
  }

  onData(stream: SMTPServerDataStream, session: SMTPServerSession, callback: DataCallback): void {
    const intake = new Intake(this.limits, this.slots);
    stream.on('data', (chunk: Uint8Array) => intake.push(chunk));
    stream.once('end', () => {
      const rejection = intake.verdict === 'ok' ? this.deliver(intake.take(), session) : REJECTIONS[intake.verdict]();
      intake.release();
      if (rejection) callback(rejection);
      else callback(null, 'Message accepted');
    });
    // The connection dropped mid-message (or it already ended, leaving nothing to release).
    stream.once('error', () => intake.release());
    stream.once('close', () => intake.release());
  }
}

/** STARTTLS from NIGHTMAIL_SMTP_TLS_CERT_FILE and NIGHTMAIL_SMTP_TLS_KEY_FILE (both or neither), read now. */
export function loadSmtpTls(env: Record<string, string | undefined>, read: (file: string) => Buffer = readFileSync): SmtpTls | undefined {
  const certFile = env['NIGHTMAIL_SMTP_TLS_CERT_FILE'];
  const keyFile = env['NIGHTMAIL_SMTP_TLS_KEY_FILE'];
  if (certFile === undefined && keyFile === undefined) return undefined;
  if (!certFile || !keyFile) throw new Error('NIGHTMAIL_SMTP_TLS_CERT_FILE and NIGHTMAIL_SMTP_TLS_KEY_FILE go together');
  return { cert: read(certFile), key: read(keyFile) };
}

/** SMTP server with the ingress mounted; the caller runs `listen(port, '127.0.0.1')`. */
export function createSmtpServer(deps: IngressDeps): SMTPServer {
  const ingress = new Ingress(deps);
  const tls = deps.tls;
  if (!tls) deps.log.info('smtp: no STARTTLS (no certificate): never publish this port to the internet');
  const server = new SMTPServer({
    name: deps.domain,
    banner: 'NightMail',
    // No AUTH (receive-only); STARTTLS only with a certificate; VRFY and EXPN tell nothing anyway (252 and 502), but a
    // receive-only server has no use for them.
    disabledCommands: ['AUTH', 'VRFY', 'EXPN', ...(tls ? [] : ['STARTTLS'])],
    ...(tls && { key: tls.key, cert: tls.cert, minVersion: 'TLSv1.2' as const }),
    disableReverseLookup: true,
    // Enhanced status codes (RFC 2034): the library prepends them to each reply based on its code.
    hideENHANCEDSTATUSCODES: false,
    logger: false,
    size: ingress.limits.maxMessageBytes,
    rejectOversized: true,
    maxClients: ingress.limits.maxClients,
    maxRecipients: ingress.limits.maxRecipients,
    socketTimeout: ingress.limits.socketTimeoutMs,
    onConnect: (session, callback) => ingress.onConnect(session, callback),
    onClose: (session) => ingress.onClose(session),
    onRcptTo: (address, session, callback) => ingress.onRcptTo(address, session, callback),
    onData: (stream, session, callback) => ingress.onData(stream, session, callback),
  });
  // Without this handler a socket error would crash the process. Name only: the message may contain the IP.
  server.on('error', (error) => deps.log.debug(`smtp: connection error (${error.name})`));
  // The overall deadline of a connection, however active: the idle timeout alone lets a sender keep a slot for ever.
  server.server.on('connection', (socket: Socket) => {
    const deadline = setTimeout(() => socket.destroy(), ingress.limits.sessionTimeoutMs);
    deadline.unref();
    socket.once('close', () => clearTimeout(deadline));
  });
  return server;
}
