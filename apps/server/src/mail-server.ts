// Wires the receiving server: RegistrySync + SMTP ingress + MailboxStore + Mailbox API in one process.
// It holds no operator wallet: the payer is a separate process.
//
// Startup order: open the database, load the saved index, start syncing and wait until every address
// currently on chain is known. Only then are the ports opened: an SMTP server with a stale index would
// reject existing addresses with a permanent `550`. Once running, if the sync becomes unhealthy, SMTP
// answers `451` for unknown addresses instead (and the API's delivery route `503`).
//
// The database is compacted once a day (`compact`) so the file no longer records the arrival order across mailboxes of
// what was received up to then (nobody is served meanwhile: some 100 s with the private boxes at their cap). Right
// after each compaction a consistent copy of the whole database is written to `snapshots/` next to it
// (`snapshotFile`), in turns, while the server goes on serving (`snapshotInTurns`): that copy is what the daily backup
// takes.
//
// Send stamps (stamp/stamps.ts): unless NIGHTMAIL_STAMP=off, the Rust verifier is started as a child
// process before the ports open and the `bonos` roots are read. In `required` mode a verifier that does not start
// stops the startup; in `optional` mode the server starts anyway, ignores stamps (deliveries ask the proof of work as
// before) and keeps trying to start it.
import type { AddressInfo } from 'node:net';
import path from 'node:path';
import { canonicalHost, MemoryNonceStore } from '@nightmail/core-ts';
import { ctx, fetchRegistry, type RegistryAt, toHex } from '@nightmail/midnight';
import type { StampConfig } from './config.ts';
import type { DeliverLimits } from './api/deliver.ts';
import { type BoxLimits, Boxes } from './api/boxes.ts';
import { type ApiLimits, createApiServer } from './api/mailbox-api.ts';
import { Kem, type KemLimits } from './api/kem.ts';
import { Lists } from './api/lists.ts';
import { Packs } from './api/packs.ts';
import { type ParcelLimits, Parcels } from './api/parcels.ts';
import { ListStore } from './boxes/lists.ts';
import { PackStore } from './boxes/packs.ts';
import { ParcelStore, type ParcelStoreOptions } from './boxes/parcels.ts';
import { BoxNews, type BoxNewsOptions, maxTagsFor, padForRound } from './boxes/news.ts';
import { BoxStore, type BoxStoreOptions } from './boxes/store.ts';
import { loadPowLevels, type PowLevels, PowService } from './pow.ts';
import { errorKind, type Logger } from './log.ts';
import { OnionHost } from './onion-host.ts';
import { Bulletin } from './mailbox/bulletin.ts';
import { detourFile, DetourNotice } from './mailbox/detour.ts';
import { Drawer, type DrawerOptions, startDrawer } from './mailbox/drawer.ts';
import { DEFAULT_ROUND_S, HeldMailboxes, startRounds } from './mailbox/rounds.ts';
import { MailboxStore } from './mailbox/store.ts';
import { Sink, type SinkLimits, WriteTimes } from './api/sink.ts';
import { AddressDirectory } from './registry/directory.ts';
import { KemKeys } from './registry/kem-keys.ts';
import { contractActionSource, httpGraphQL } from './registry/indexer.ts';
import { RegistryStore } from './registry/store.ts';
import { type ActionSource, RegistrySync, waitForHead } from './registry/sync.ts';
import type { RetryPolicy } from './retry.ts';
import { createSmtpServer, type IngressLimits, type SmtpTls } from './smtp/ingress.ts';
import { compact, type Database, MEMORY, openDatabase, snapshotFile, snapshotInTurns } from './storage/db.ts';
import { StampNullifiers } from './stamp/nullifiers.ts';
import { BonoRoots, indexerStampRegistry, type StampRegistry } from './stamp/roots.ts';
import { serverIdOf, StampService } from './stamp/stamps.ts';
import { ProcessStampVerifier, type StampVerifier } from './stamp/verifier.ts';

/**
 * Chain state source: the contract actions, its state at a given height (or the latest) and, for send stamps, every
 * root its `bonos` tree has had (absent: stamps cannot be accepted, as their roots cannot be checked).
 */
export type ChainAccess = {
  source: ActionSource;
  fetchAt: (height?: number) => Promise<RegistryAt | null>;
  stampRegistry?: () => Promise<StampRegistry>;
};

/** How often the database is compacted. Provisional default. */
export const DEFAULT_COMPACT_EVERY_MS = 24 * 60 * 60 * 1000;

/**
 * The chain through the Midnight indexer (HTTP and WebSocket). Aborting `signal` cancels in-flight
 * queries (the subscription is cancelled by RegistrySync's own signal).
 */
export function indexerChain(indexer: string, indexerWS: string, registryAddress: string, signal?: AbortSignal): ChainAccess {
  const gql = httpGraphQL(indexer, signal ? { signal } : {});
  return {
    source: contractActionSource(indexerWS, registryAddress),
    fetchAt: (height) => fetchRegistry(gql, registryAddress, height),
    stampRegistry: indexerStampRegistry(gql, registryAddress),
  };
}

export type MailServerOptions = {
  registryAddress: string;
  mailDomain: string;
  listenHost: string;
  /** 0 picks any free port (tests). */
  smtpPort: number;
  apiPort: number;
  apiBaseUrl: string;
  /** Other base URLs of the API whose host signed requests may also carry. */
  apiExtraBaseUrls?: readonly string[];
  /** tor's `hostname` file of the API's onion service, read while the server runs (onion-host.ts). */
  onionHostnameFile?: string;
  /** How often that file is read again (one minute by default). */
  onionRefreshMs?: number;
  /** How often the operator's notice (mailbox/detour.ts, beside the database) is read again (10 s by default). */
  detourRefreshMs?: number;
  databaseFile: string;
  chain: ChainAccess;
  log: Logger;
  ingressLimits?: Partial<IngressLimits>;
  /** STARTTLS certificate and key for SMTP (absent: not offered; smtp/ingress.ts). */
  smtpTls?: SmtpTls;
  apiLimits?: Partial<ApiLimits>;
  /** Limits of the anonymous delivery route of the API. */
  deliverLimits?: Partial<DeliverLimits>;
  /** Limits of the routes of the addresses' X-Wing keys. */
  kemLimits?: Partial<KemLimits>;
  /** The operator's proof-of-work levels (NIGHTMAIL_POW_*; default 0 and 4). */
  powLevels?: PowLevels;
  /** Tests only: a proof-of-work service of their own (cheap efforts), instead of one from `powLevels`. */
  pow?: PowService;
  /** Tests only: the one of the reads past their caps (default: one of their own, with the levels and efforts of `pow`). */
  readPow?: PowService;
  /** Send stamps (NIGHTMAIL_STAMP*; loadStampConfig). Absent: off. */
  stamp?: StampConfig;
  /** Tests only: a verifier of their own instead of the process of `stamp.verifierBinary`. */
  stampVerifier?: StampVerifier;
  /** Private boxes (NIGHTMAIL_BOXES, on unless `off`). Absent or false: none of them exists. */
  boxes?: boolean;
  boxLimits?: Partial<BoxLimits>;
  boxStore?: BoxStoreOptions;
  /** The news of the boxes (boxes/news.ts): they exist with `boxes` and `rounds` both on. */
  boxNews?: BoxNewsOptions;
  /**
   * The parcels of long mail (NIGHTMAIL_PARCELS, on with the boxes; boxes/parcels.ts), only with `boxes`. Absent or
   * false: nothing of them exists, and the long mail of the conversations waits in the apps.
   */
  parcels?: boolean;
  /** Megabytes of pieces held at most (NIGHTMAIL_PARCELS_MB; default 8192). */
  parcelsMb?: number;
  parcelStore?: ParcelStoreOptions;
  parcelLimits?: Partial<ParcelLimits>;
  /**
   * Rounds and the sink of cover traffic (NIGHTMAIL_ROUNDS). The configuration turns them on by
   * default (config.ts); absent or false here: off, received mail is published at once and nothing of them exists.
   */
  rounds?: boolean;
  /** Length of a round in seconds (NIGHTMAIL_ROUND_S; default 30). */
  roundS?: number;
  sinkLimits?: Partial<SinkLimits>;
  /**
   * Mail nobody has downloaded in a week waits in a sealed drawer per mailbox (NIGHTMAIL_DRAWER=on; mailbox/drawer.ts),
   * and all mail, downloaded or not, is deleted 60 days after it arrived. Absent or false: off, it stays as before.
   */
  drawer?: boolean;
  drawerOptions?: DrawerOptions;
  quotaBytes?: number;
  /** Retries of the registry sync (retry.ts). */
  syncBackoff?: RetryPolicy;
  /**
   * Called if the sync gives up once the server is running (GaveUpError: no answer from the indexer for the give-up
   * time): the process should stop. During startup `startMailServer` rejects with that error instead.
   */
  onSyncGaveUp?: (error: unknown) => void;
  /** If the sync shows no sign of life for this long, SMTP answers 451 for unknown addresses. */
  syncStaleAfterMs?: number;
  /**
   * While it says so (shortly after a relayed inclusion, registry/settling.ts), an unknown address gets a temporary
   * error (SMTP 451, delivery 503) instead of a permanent one: the index may not hold a just-created address yet.
   * Only given while the payer's early relay answer is on (bin/mail-server.ts). Absent, nothing changes.
   */
  settling?: () => boolean;
  compactEveryMs?: number;
  /** Current time in milliseconds (tests). */
  now?: () => number;
};

/**
 * Compacts the database and then writes its snapshot in turns, while the server goes on serving; a failure of either
 * is logged and does not stop the server. Returns when the snapshot is written.
 */
async function compactLogged(db: Database, snapshotTo: string | undefined, log: Logger): Promise<void> {
  try {
    const start = performance.now();
    compact(db);
    log.info(`storage: database compacted (${Math.round(performance.now() - start)} ms)`);
  } catch (error) {
    log.warn(`storage: compaction failed (${errorKind(error)})`);
  }
  if (snapshotTo === undefined) return;
  try {
    const size = await snapshotInTurns(db, snapshotTo);
    log.info(`storage: snapshot written to ${snapshotTo} (${size} bytes)`);
  } catch (error) {
    log.warn(`storage: snapshot to ${snapshotTo} failed (${errorKind(error)})`);
  }
}

/**
 * Compacts and snapshots at startup (the compaction before the ports open, so it blocks no one) and then every
 * `everyMs`, so a server restarted before that interval still does both and the snapshot is never older than
 * `everyMs` while the server runs. Returns a stop function, which waits for a snapshot under way (the connection must
 * stay open until it ends).
 */
function scheduleCompaction(db: Database, snapshotTo: string | undefined, everyMs: number, log: Logger): () => Promise<void> {
  let running = compactLogged(db, snapshotTo, log);
  const timer = setInterval(() => {
    running = running.then(() => compactLogged(db, snapshotTo, log));
  }, everyMs);
  timer.unref();
  return () => {
    clearInterval(timer);
    return running;
  };
}

export type RunningMailServer = {
  smtpPort: number;
  apiPort: number;
  sync: RegistrySync;
  directory: AddressDirectory;
  mailboxes: MailboxStore;
  close(): Promise<void>;
};

type Listener = { listen(port: number, host: string, done: () => void): unknown; once(event: 'error', listener: (error: Error) => void): unknown };

function listen(server: Listener, port: number, host: string): Promise<void> {
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, host, resolve);
  });
}

/** `{ [key]: value }`, or `{}` when unset (the options use `exactOptionalPropertyTypes`). */
/** Where the pieces of the parcels are kept: a file of its own beside the mail database (in memory if that one is). */
export function parcelFile(databaseFile: string): string {
  if (databaseFile === MEMORY) return MEMORY;
  const { dir, name, ext } = path.parse(databaseFile);
  return path.join(dir, `${name}.parcels${ext}`);
}

/** Where the backpacks are kept: a file of their own beside the mail database (boxes/packs.ts). */
export function packFile(databaseFile: string): string {
  if (databaseFile === MEMORY) return MEMORY;
  const { dir, name, ext } = path.parse(databaseFile);
  return path.join(dir, `${name}.packs${ext}`);
}

/**
 * A server started with the rounds off: what was held when they were last on is published now, once, as a round
 * would. Those deliveries and boxes were answered as stored and spent their stamps; nothing else would
 * ever read them. Boxes held while the boxes are now off stay where they are, and the operator is told.
 */
export function publishLeft(db: Database, mailboxes: MailboxStore, boxStore: BoxStore | undefined, nowSeconds: number, log: Logger): void {
  const exists = (table: string) => db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?").get(table) !== undefined;
  if (exists('held_envelope')) {
    const { published, dropped } = new HeldMailboxes(db, mailboxes).flush(nowSeconds);
    if (published + dropped > 0) log.info(`rounds: off (NIGHTMAIL_ROUNDS=off); ${published} envelopes held from before published now${dropped > 0 ? `, ${dropped} dropped for want of room` : ''}`);
  }
  if (boxStore) {
    const boxes = boxStore.publishLeft(nowSeconds);
    if (boxes > 0) log.info(`rounds: off; ${boxes} boxes held from before published now`);
  } else if (exists('held_box') && db.prepare('SELECT 1 FROM held_box LIMIT 1').get() !== undefined) {
    log.warn('rounds: off and NIGHTMAIL_BOXES is off, with boxes held from before: nobody can read them until the boxes are on again');
  }
}

/**
 * Folds the journal into the database file and empties it (after each round: what waited in it, in the order it
 * came, must not outlive the round; mailbox/rounds.ts). A failure only waits for the next round.
 */
export function foldJournal(db: Database, log: Logger): void {
  try {
    db.exec('PRAGMA wal_checkpoint(TRUNCATE)');
  } catch (error) {
    log.debug(`rounds: the journal could not be folded (${errorKind(error)})`);
  }
}

function given<K extends string, V>(key: K, value: V | undefined): { [P in K]?: V } {
  return (value === undefined ? {} : { [key]: value }) as { [P in K]?: V };
}

/**
 * The send stamp service, or undefined with stamps off. `started` receives the verifier as soon as it exists, so the
 * server's close stops it even if startup fails afterwards.
 */
async function startStamps(
  options: MailServerOptions, db: Database, now: () => number, started: (verifier: StampVerifier) => void,
): Promise<StampService | undefined> {
  const { log, stamp } = options;
  const mode = stamp?.mode ?? 'off';
  if (mode === 'off' || !stamp) {
    log.info('stamps: off (NIGHTMAIL_STAMP=off), deliveries ignore NightMail-Stamp');
    return undefined;
  }
  const load = options.chain.stampRegistry;
  if (!load) throw new Error('stamps: the chain access cannot read the registry\'s bonos');
  let verifier = options.stampVerifier;
  if (!verifier) {
    const process = new ProcessStampVerifier({ binary: stamp.verifierBinary, args: [stamp.deployFile], log });
    verifier = process;
    started(process);
    try {
      await process.start();
    } catch (error) {
      if (mode === 'required') throw new Error(`stamps: NIGHTMAIL_STAMP=required and the verifier ${stamp.verifierBinary} did not start (${(error as Error).message})`);
      log.warn(`STAMPS ARE NOT CHECKED: the verifier did not start or did not pass its own check (${(error as Error).message}); stamps are ignored until it runs`);
    }
  } else {
    started(verifier);
  }
  const roots = new BonoRoots(load, log);
  await roots.refresh(now());
  log.info(`stamps: ${mode}, for @${options.mailDomain}, ${roots.size} checkpoint roots accepted, registry period ${roots.currentPeriod ?? 'unknown'}`);
  return new StampService({
    mode, verifier, roots, nullifiers: new StampNullifiers(db), ctx: toHex(ctx(options.registryAddress)), server: serverIdOf(options.mailDomain), log,
  });
}

export async function startMailServer(options: MailServerOptions): Promise<RunningMailServer> {
  const { log, chain } = options;
  const now = options.now ?? Date.now;
  // Fails at startup if a base URL cannot be signed. The first host is the main one (the clearnet name).
  const signedHosts = [...new Set([options.apiBaseUrl, ...(options.apiExtraBaseUrls ?? [])].map(canonicalHost))];
  // The onion address joins them when (and while) tor's file holds one; its absence never stops the server.
  const onion = options.onionHostnameFile === undefined ? undefined : new OnionHost(options.onionHostnameFile, log);
  const hosts = () => (onion?.host === undefined || signedHosts.includes(onion.host) ? signedHosts : [...signedHosts, onion.host]);
  const db = openDatabase(options.databaseFile);
  const stop = new AbortController();
  let syncing: Promise<void> = Promise.resolve();
  const servers: { close(done: () => void): unknown }[] = [];
  let stopCompaction = (): Promise<void> => Promise.resolve();
  let stopOnion = () => {};
  let stopDetour = () => {};
  let stopRounds = () => {};
  let stopDrawer = () => {};
  let stopBoxes = () => {};
  let stopParcels = () => {};
  let stampVerifier: StampVerifier | undefined;
  let parcelDb: Database | undefined;
  let packDb: Database | undefined;
  let flushing: Promise<void> | undefined;
  const close = async () => {
    stop.abort();
    const compacting = stopCompaction();
    stopOnion();
    stopDetour();
    stopRounds();
    stopDrawer();
    stopBoxes();
    stopParcels();
    await Promise.all(servers.map((server) => new Promise<void>((resolve) => server.close(() => resolve()))));
    await flushing;
    await stampVerifier?.close();
    await syncing;
    await compacting;
    parcelDb?.close();
    packDb?.close();
    db.close();
  };

  try {
    const registry = new RegistryStore(db, options.registryAddress); // throws if the database belongs to another contract
    const snapshotTo = options.databaseFile === MEMORY ? undefined : snapshotFile(options.databaseFile);
    stopCompaction = scheduleCompaction(db, snapshotTo, options.compactEveryMs ?? DEFAULT_COMPACT_EVERY_MS, log);
    const loaded = registry.load();
    if (loaded.problem) log.warn(`registry sync: ${loaded.problem}, syncing again from the first block`);
    // The bulletin of news hears of every stored envelope, from SMTP and from the API alike. It reads the mail
    // already stored, so the store (which creates the table) is opened first.
    let bulletin: Bulletin | undefined;
    const mailboxes = new MailboxStore(db, {
      ...given('quotaBytes', options.quotaBytes), ...given('drawer', options.drawer),
      onDelivered: (addrKey, receivedAt) => bulletin?.delivered(addrKey, receivedAt),
    });
    const news = new Bulletin(db, Math.floor(now() / 1000));
    bulletin = news;
    // The operator's notice for the apps, passed on in the bulletin. An in-memory server has nowhere to find one.
    if (options.databaseFile !== MEMORY) {
      stopDetour = new DetourNotice(detourFile(options.databaseFile), log, (notice) => news.carry(notice)).start(options.detourRefreshMs);
    }
    const drawer = options.drawer ? new Drawer(db, options.drawerOptions) : undefined;
    if (!drawer && mailboxes.drawersLeft()) log.warn('drawer: NIGHTMAIL_DRAWER is off and there is mail in drawers: its owners cannot get it until it is on again');
    const directory = new AddressDirectory(loaded.index);
    const kemKeys = new KemKeys(db);
    const sync = new RegistrySync({
      ...loaded, store: registry, source: chain.source, fetchAt: chain.fetchAt, log, now,
      ...given('backoff', options.syncBackoff), ...given('staleAfterMs', options.syncStaleAfterMs),
    });
    // `run` only rejects when it gives up. Before the ports are open that ends the wait for the head and startup fails;
    // afterwards the caller is told.
    let started = false;
    let gaveUp: { error: unknown } | undefined;
    syncing = sync.run(stop.signal).catch((error: unknown) => {
      gaveUp = { error };
      stop.abort();
      if (started) options.onSyncGaveUp?.(error);
    });
    const head = () => chain.fetchAt();
    await waitForHead(loaded.index, head, { signal: stop.signal, log, progress: () => JSON.stringify(sync.status) });
    if (gaveUp) throw gaveUp.error;
    started = true;

    const stamps = await startStamps(options, db, now, (verifier) => {
      stampVerifier = verifier;
    });

    const settling = options.settling ?? (() => false);
    const directoryHealthy = () => sync.healthy() && !settling();
    // Rounds: what is received waits for the next round; reads see only what was published.
    const held = options.rounds ? new HeldMailboxes(db, mailboxes) : undefined;
    const intake = held ?? mailboxes;
    const smtp = createSmtpServer({
      domain: options.mailDomain, directory, kemKeys, store: intake, log, now, directoryHealthy,
      ...given('limits', options.ingressLimits),
      ...given('tls', options.smtpTls),
    });
    const pow = options.pow ?? new PowService('mail', options.powLevels ?? loadPowLevels({}), log);
    // The reads past their caps (api/admission.ts `FreeFirstAdmission`) remember their solutions apart: a flood of paid
    // reads cannot fill the memory the deliveries' proofs of work need.
    const readPow = options.readPow ?? new PowService('mail', pow.levels, log, { efforts: pow.efforts });
    // Private boxes: their table and routes exist only with the switch on.
    const boxStore = options.boxes ? new BoxStore(db, { ...options.boxStore, ...(options.rounds && { held: true }) }) : undefined;
    if (!options.rounds) publishLeft(db, mailboxes, boxStore, Math.floor(now() / 1000), log);
    const roundS = options.roundS ?? DEFAULT_ROUND_S;
    // The news of the boxes are told round by round: without rounds there are none, and the apps ask box by box.
    const boxNews = boxStore && options.rounds
      ? new BoxNews(db, boxStore, Math.floor(now() / 1000), {
        roundS, padTo: padForRound(roundS), maxTags: maxTagsFor(roundS, boxStore.maxBoxes, boxStore.retentionS), ...options.boxNews,
      })
      : undefined;
    if (boxNews) log.info(`boxes: news on, ${boxNews.size} tags listed`);
    // What real writes take, for the sink to answer as late (api/sink.ts): only with the sink, that is with rounds.
    const writeTimes = options.rounds ? new WriteTimes() : undefined;
    const boxes = boxStore && new Boxes({
      store: boxStore, log, now, pow, readPow, ...given('news', boxNews), ...given('stamps', stamps), ...given('limits', options.boxLimits),
      ...given('times', writeTimes),
    });
    const lists = options.boxes ? new Lists({ store: new ListStore(db), log, now, pow, readPow }) : undefined;
    // The backpacks: a file of their own beside the database, as the parcels (boxes/packs.ts says why). Their tables
    // in the database itself, from before, go: what they held is a copy their apps upload again.
    db.exec('DROP TABLE IF EXISTS pack_chunk; DROP TABLE IF EXISTS pack;');
    if (options.boxes) packDb = openDatabase(packFile(options.databaseFile));
    const packs = packDb ? new Packs({ store: new PackStore(packDb), server: options.mailDomain, log, now, pow, readPow }) : undefined;
    if (boxes) stopBoxes = boxes.startPruning();
    if (boxStore) log.info(`boxes: on (NIGHTMAIL_BOXES=on), private boxes kept ${boxStore.retentionS / 3600} hours`);
    // The parcels of long mail: a file of their own beside the database (boxes/parcels.ts says why), only with the boxes.
    let parcels: Parcels | undefined;
    let parcelStore: ParcelStore | undefined;
    if (options.parcels && !options.boxes) log.warn('parcels: NIGHTMAIL_PARCELS is on without NIGHTMAIL_BOXES: there are no parcels');
    if (options.parcels && options.boxes) {
      parcelDb = openDatabase(parcelFile(options.databaseFile));
      parcelStore = new ParcelStore(parcelDb, { ...(options.parcelsMb !== undefined && { maxBytes: options.parcelsMb * 1_048_576 }), ...options.parcelStore });
      parcels = new Parcels({ store: parcelStore, log, now, pow, readPow, ...given('limits', options.parcelLimits) });
      stopParcels = parcels.startPruning();
      log.info(`parcels: on (NIGHTMAIL_PARCELS=on), ${Math.round(parcelStore.bytes() / 1_048_576)} of ${Math.round(parcelStore.maxBytes / 1_048_576)} MiB held, pieces kept ${parcelStore.retentionS / 3600} hours`);
    }
    const sink = options.rounds ? new Sink(log, options.sinkLimits, writeTimes) : undefined;
    if (held) {
      stopRounds = startRounds(roundS, (seconds) => {
        // The envelopes go a few per turn (mailbox/rounds.ts); a round that comes while the last is still at it leaves
        // what waits for the next one. The journal is folded once both are done.
        if (!flushing) {
          flushing = held.flushInTurns(() => Math.floor(now() / 1000))
            .then(() => undefined, (error: unknown) => log.warn(`rounds: a round could not be published (${errorKind(error)}); what waits goes at the next one`))
            .finally(() => {
              flushing = undefined;
              if (!stop.signal.aborted) foldJournal(db, log);
            });
        }
        if (boxNews) boxNews.publish(seconds);
        else boxStore?.publish(seconds);
        // The clock of the pieces ticks with the boxes', so that a jump between two prunes is seen by both.
        parcelStore?.tick(seconds);
      }, now, log);
      log.info(`rounds: on (NIGHTMAIL_ROUNDS=on), received mail${boxStore ? ' and boxes' : ''} published every ${roundS} s; cover traffic dropped`);
    }
    const api = createApiServer({
      hosts, directory, store: intake, log, now, directoryHealthy, bulletin,
      // In memory: it records its start time, so the API rejects requests that could predate it (replays).
      nonceStore: new MemoryNonceStore(Math.floor(now() / 1000)),
      ...given('limits', options.apiLimits), ...given('deliverLimits', options.deliverLimits),
      pow, readPow, ...(held && { roundS }), ...given('writeTimes', writeTimes),
      kem: new Kem({ keys: kemKeys, directory, log, now, readPow, ...given('limits', options.kemLimits) }),
      ...given('stamps', stamps), ...given('boxes', boxes), ...given('lists', lists), ...given('packs', packs), ...given('parcels', parcels), ...given('sink', sink), ...given('drawer', drawer),
    });
    servers.push(smtp, { close: (done) => { api.closeAllConnections(); api.close(done); } });
    await listen(smtp, options.smtpPort, options.listenHost);
    await listen(api, options.apiPort, options.listenHost);
    const smtpPort = (smtp.server.address() as AddressInfo).port;
    const apiPort = (api.address() as AddressInfo).port;
    if (drawer) {
      const kemKeyOf = (addrKey: Uint8Array) => {
        const box = directory.box(Buffer.from(addrKey).toString('hex'));
        return box && kemKeys.keyOf(box);
      };
      stopDrawer = startDrawer({ drawer, kemKeyOf, now, log });
      log.info(`drawer: on (NIGHTMAIL_DRAWER=on), mail not downloaded in ${drawer.waitS / 86_400} days waits sealed; all mail, downloaded or not, is kept ${drawer.retentionS / 86_400} days`);
    }
    if (onion) stopOnion = onion.start(options.onionRefreshMs);
    log.info(`SMTP on ${options.listenHost}:${smtpPort} for @${options.mailDomain}; mailbox API on ${options.listenHost}:${apiPort} (signed hosts ${hosts().join(', ')})`);
    return { smtpPort, apiPort, sync, directory, mailboxes, close };
  } catch (error) {
    await close();
    throw error;
  }
}
