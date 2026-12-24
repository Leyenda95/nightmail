// Send stamps on the delivery route: NightMail-Stamp on POST /v1/box/<addrKey>/deliver, with a fake
// verifier (the real one is tested in stamp-verifier.test.ts and in Rust).
import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { once } from 'node:events';
import http from 'node:http';
import net from 'node:net';
import type { AddressInfo } from 'node:net';
import { MemoryNonceStore, stampKeyOfEnvelopeV2, toHex } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { type ApiDeps, createApiServer } from '../src/api/mailbox-api.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';
import { StampNullifiers } from '../src/stamp/nullifiers.ts';
import type { RootCheck } from '../src/stamp/roots.ts';
import { DAY_MS, serverIdOf, type StampMode, StampService } from '../src/stamp/stamps.ts';
import { type StampAnswer, type StampVerifier, VerifierBusy } from '../src/stamp/verifier.ts';
import { mailbox, sealTo, type TestAddress } from './mail-fixtures.ts';
import type { DeliverLimits } from '../src/api/deliver.ts';
import { WriteTimes } from '../src/api/sink.ts';
import { cheapPow, powHeader } from './pow-helpers.ts';
import { capturingLogger } from './smtp-helpers.ts';
import { intakeOf } from './rounds-helpers.ts';

const HOST = 'mail.nightmail.test';
const DAY = 20_774;
const CTX = 'c1'.repeat(32);
const ROOT = 'a0'.repeat(32);
const HOUR_MS = 3_600_000;
const SERVER = serverIdOf('nightmail.test');
const PERIOD = 3;

/** A stamp the fake verifier knows: its header and the values it gives. */
type FakeStamp = { header: string; inspect: StampAnswer; verify: StampAnswer; pinned: boolean };

/**
 * A stamp made for the envelope it is first delivered with (the `deliver` helper binds it), unless `overrides`
 * gives its `eph`.
 */
function stamp(
  header: string, overrides: Partial<{ ctx: string; root: string; day: number; nul: string; period: number; eph: string; server: string }> = {}, verify?: StampAnswer,
): FakeStamp {
  const values = {
    ctx: CTX, root: ROOT, day: DAY, nul: header.charCodeAt(0).toString(16).padStart(2, '0').repeat(32), period: PERIOD, eph: '00'.repeat(32), server: SERVER,
    ...overrides,
  };
  const inspect: StampAnswer = { ok: true, ...values };
  return { header, inspect, verify: verify ?? inspect, pinned: overrides.eph !== undefined };
}

class FakeVerifier implements StampVerifier {
  up = true;
  calls: string[] = [];
  /** Held until released: each verify waits on it (races). */
  gate: Promise<void> = Promise.resolve();
  busy = false;
  private readonly stamps: FakeStamp[];
  constructor(stamps: FakeStamp[]) {
    this.stamps = stamps;
  }
  available() {
    return this.up;
  }
  private find(tx: string) {
    return this.stamps.find((s) => s.header === tx) ?? { inspect: { ok: false, reason: 'deserialize' } as StampAnswer, verify: { ok: false, reason: 'deserialize' } as StampAnswer };
  }
  async inspect(tx: string) {
    this.calls.push(`inspect ${tx}`);
    if (this.busy) throw new VerifierBusy('busy');
    return this.find(tx).inspect;
  }
  async verify(tx: string) {
    this.calls.push(`verify ${tx}`);
    await this.gate;
    return this.find(tx).verify;
  }
  async close() {}
  /** The stamp of `header`, if not bound yet, is for the envelope of ephemeral key `eph`. */
  bind(header: string, eph: string) {
    const found = this.stamps.find((s) => s.header === header);
    if (!found || found.pinned) return;
    found.pinned = true;
    for (const answer of new Set([found.inspect, found.verify])) if (answer.ok) answer.eph = eph;
  }
}

type Api = {
  port: number; store: MailboxStore; nullifiers: StampNullifiers; verifier: FakeVerifier; rootChecks: string[]; clock: { ms: number }; logs: string[];
  close(): Promise<void>;
};
type Answer = { status: number; headers: http.IncomingHttpHeaders; body: string };

type Options = {
  mode?: StampMode; stamps?: FakeStamp[]; powMinLevel?: number; quotaBytes?: number; roots?: (root: string, period: number) => RootCheck; at?: number;
  deliverLimits?: Partial<DeliverLimits>; writeTimes?: WriteTimes;
};

const open: Api[] = [];
afterEach(async () => {
  for (const api of open.splice(0)) await api.close();
});

async function apiWith(addresses: TestAddress[], options: Options = {}): Promise<Api> {
  const db = openDatabase(MEMORY);
  const store = new MailboxStore(db, options.quotaBytes === undefined ? {} : { quotaBytes: options.quotaBytes });
  const nullifiers = new StampNullifiers(db);
  const index = new ResolutionIndex();
  index.addBlock(1, addresses.map((a) => a.entry));
  const logs: string[] = [];
  const log = capturingLogger(logs);
  // Two hours into the day by default: yesterday's stamps are no longer accepted.
  const clock = { ms: options.at ?? DAY * DAY_MS + 2 * HOUR_MS };
  const { intake, view } = intakeOf(db, store, () => clock.ms);
  const verifier = new FakeVerifier(options.stamps ?? []);
  const rootChecks: string[] = [];
  const roots = {
    check: async (root: string, period: number) => {
      rootChecks.push(root);
      if (options.roots) return options.roots(root, period);
      return root !== ROOT ? 'unknown' as const : period === PERIOD ? 'known' as const : 'stale' as const;
    },
  };
  const stamps = new StampService({ mode: options.mode ?? 'optional', verifier, roots, nullifiers, ctx: CTX, server: SERVER, log });
  const deps: ApiDeps = {
    hosts: () => [HOST], directory: new AddressDirectory(index), store: intake, nonceStore: new MemoryNonceStore(0), log, now: () => clock.ms,
    pow: cheapPow('mail', { minLevel: options.powMinLevel ?? 1, maxLevel: 4 }, log), stamps,
    ...(options.deliverLimits && { deliverLimits: options.deliverLimits }), ...(options.writeTimes && { writeTimes: options.writeTimes }),
  };
  const server = createApiServer(deps);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const api: Api = {
    port: (server.address() as AddressInfo).port, store: view, nullifiers, verifier, rootChecks, clock, logs,
    close: () => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }),
  };
  open.push(api);
  return api;
}

/** The envelope of `text` for `address`: the same one each time, as an app sends again the envelope its stamp is for. */
const sealed = new Map<string, Buffer>();
function envelopeFor(address: TestAddress, text: string): Buffer {
  const key = `${address.entry.addrKey} ${text}`;
  const envelope = sealed.get(key) ?? sealTo(address, text);
  sealed.set(key, envelope);
  return envelope;
}

function deliver(api: Api, address: TestAddress, body: Uint8Array, stampHeader?: string, pow?: string): Promise<Answer> {
  const key = stampKeyOfEnvelopeV2(body);
  if (stampHeader !== undefined && key) api.verifier.bind(stampHeader, toHex(key));
  return new Promise((resolve, reject) => {
    const headers = {
      'content-type': 'application/octet-stream', 'content-length': String(body.length), ...(stampHeader !== undefined && { 'NightMail-Stamp': stampHeader }),
      ...(pow !== undefined && { 'NightMail-PoW': pow }),
    };
    const req = http.request({ host: '127.0.0.1', port: api.port, path: `/v1/box/${address.entry.addrKey}/deliver`, method: 'POST', headers, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => resolve({ status: res.statusCode!, headers: res.headers, body: Buffer.concat(chunks).toString('utf8') }));
    });
    req.on('error', reject);
    req.end(body);
  });
}

/** The answer to a request head alone (no body byte sent): what is decided before reading the body. */
async function headOnly(api: Api, address: TestAddress, length: number, extra: Record<string, string>): Promise<Answer> {
  const socket = net.connect({ port: api.port, host: '127.0.0.1' });
  socket.on('error', () => {});
  const chunks: Buffer[] = [];
  socket.on('data', (chunk) => chunks.push(chunk));
  const closed = once(socket, 'close');
  await once(socket, 'connect');
  const lines = [`POST /v1/box/${address.entry.addrKey}/deliver HTTP/1.1`, 'Host: 127.0.0.1', 'Content-Type: application/octet-stream',
    `Content-Length: ${length}`, ...Object.entries(extra).map(([k, v]) => `${k}: ${v}`), '', ''];
  socket.write(lines.join('\r\n'));
  await closed;
  const text = Buffer.concat(chunks).toString('latin1');
  const end = text.indexOf('\r\n\r\n');
  const [status, ...rest] = text.slice(0, end).split('\r\n');
  const headers: http.IncomingHttpHeaders = {};
  for (const line of rest) headers[line.slice(0, line.indexOf(':')).toLowerCase()] = line.slice(line.indexOf(':') + 1).trim();
  return { status: Number(status!.split(' ')[1]), headers, body: text.slice(end + 4) };
}

const error = (answer: Answer) => (JSON.parse(answer.body) as { error?: string }).error;
const stored = (api: Api, address: TestAddress) => api.store.list(Buffer.from(address.entry.addrKey, 'hex'), 0, 100).messages.length;

test('a valid stamp with a new nullifier is stored without the proof of work; its nullifier is kept', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  const api = await apiWith([juan], { stamps: [good] });
  const envelope = envelopeFor(juan, 'hola');
  assert.equal(error(await deliver(api, juan, envelope)), 'pow_required', 'without a stamp the proof of work is asked');
  const answer = await deliver(api, juan, envelope, good.header);
  assert.equal(answer.status, 200);
  assert.deepEqual(JSON.parse(answer.body), { status: 'delivered' });
  assert.equal(stored(api, juan), 1);
  assert.ok(api.nullifiers.has((good.inspect as { nul: string }).nul));
  assert.deepEqual(api.verifier.calls, ['inspect AAAA', 'verify AAAA'], 'cheap checks first, then the proof');
  assert.ok(!api.logs.some((l) => l.includes('AAAA')), 'the stamp never reaches the log');
});

test('the same stamp again is 409 stamp_used, only once its proof is checked; nothing more is stored', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  // The same nullifier as AAAA with a proof that does not hold: whoever does not hold the stamp learns nothing.
  const forged = stamp('ABBB', { nul: (good.inspect as { nul: string }).nul }, { ok: false, reason: 'proof' });
  const api = await apiWith([juan], { stamps: [good, forged] });
  assert.equal((await deliver(api, juan, envelopeFor(juan, 'uno'), good.header)).status, 200);
  api.verifier.calls.length = 0;
  const again = await deliver(api, juan, envelopeFor(juan, 'dos'), good.header);
  assert.equal(again.status, 409);
  assert.equal(error(again), 'stamp_used');
  assert.deepEqual(api.verifier.calls, ['inspect AAAA', 'verify AAAA']);
  assert.equal(error(await deliver(api, juan, envelopeFor(juan, 'tres'), forged.header)), 'stamp_invalid', 'not stamp_used');
  assert.equal(stored(api, juan), 1);
});

test('two deliveries racing with the same stamp: one is stored, the other gets 409', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  const api = await apiWith([juan], { stamps: [good] });
  let release = () => {};
  api.verifier.gate = new Promise<void>((resolve) => { release = resolve; });
  const both = Promise.all([deliver(api, juan, envelopeFor(juan, 'uno'), good.header), deliver(api, juan, envelopeFor(juan, 'uno'), good.header)]);
  while (api.verifier.calls.filter((c) => c.startsWith('verify')).length < 2) await new Promise((resolve) => setTimeout(resolve, 5));
  release();
  const statuses = (await both).map((a) => a.status).sort();
  assert.deepEqual(statuses, [200, 409]);
  assert.equal(stored(api, juan), 1);
  assert.equal(api.nullifiers.count(), 1);
});

test('an invalid stamp is 400 stamp_invalid: bad proof, shape, unknown root, another ctx; nothing stored or spent', async () => {
  const juan = mailbox('juan.perez');
  const badProof = stamp('BBBB', {}, { ok: false, reason: 'proof' });
  const badShape: FakeStamp = { header: 'CCCC', inspect: { ok: false, reason: 'shape' }, verify: { ok: false, reason: 'shape' }, pinned: true };
  const unknownRoot = stamp('DDDD', { root: 'ee'.repeat(32) });
  const otherCtx = stamp('EEEE', { ctx: 'dd'.repeat(32) });
  const api = await apiWith([juan], { stamps: [badProof, badShape, unknownRoot, otherCtx] });
  for (const bad of [badProof, badShape, unknownRoot, otherCtx]) {
    const answer = await deliver(api, juan, envelopeFor(juan, 'hola'), bad.header);
    assert.equal(answer.status, 400, bad.header);
    assert.equal(error(answer), 'stamp_invalid', bad.header);
  }
  assert.ok(api.rootChecks.includes('ee'.repeat(32)), 'the unknown root was looked up (roots.ts reads them again)');
  assert.ok(!api.verifier.calls.includes('verify DDDD') && !api.verifier.calls.includes('verify EEEE'), 'no proof checked for those');
  assert.equal(stored(api, juan), 0);
  assert.equal(api.nullifiers.count(), 0);
  assert.ok(api.logs.includes('debug api: delivery rejected (stamp-invalid root)'));
});

test('stamp day: today, or yesterday only during the first hour of today (UTC); any other day is 400', async () => {
  const juan = mailbox('juan.perez');
  const yesterday = stamp('AAAA', { day: DAY - 1 });
  const tomorrow = stamp('BBBB', { day: DAY + 1 });
  const twoDaysAgo = stamp('CCCC', { day: DAY - 2 });
  const late = await apiWith([juan], { stamps: [yesterday, tomorrow, twoDaysAgo], at: DAY * DAY_MS + HOUR_MS });
  for (const s of [yesterday, tomorrow, twoDaysAgo]) assert.equal(error(await deliver(late, juan, envelopeFor(juan, 'x'), s.header)), 'stamp_invalid');
  const early = await apiWith([juan], { stamps: [yesterday, twoDaysAgo], at: DAY * DAY_MS + HOUR_MS - 1000 });
  assert.equal((await deliver(early, juan, envelopeFor(juan, 'x'), yesterday.header)).status, 200);
  assert.equal(error(await deliver(early, juan, envelopeFor(juan, 'x'), twoDaysAgo.header)), 'stamp_invalid');
});

test('a malformed stamp header is 400 stamp_invalid at once, before the body and the verifier', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  for (const bad of ['A', 'AAAA=', 'AA+A', 'AA/A', 'A'.repeat(16_385)]) {
    const answer = await headOnly(api, juan, 4158, { 'NightMail-Stamp': bad });
    assert.equal(answer.status, 400, bad.slice(0, 8));
    assert.equal(error(answer), 'stamp_invalid');
  }
  assert.deepEqual(api.verifier.calls, []);
});

test('a real-sized stamp header (about 7.9 KB) fits in the request head', async () => {
  const juan = mailbox('juan.perez');
  const big = stamp('A'.repeat(7868));
  const api = await apiWith([juan], { stamps: [big] });
  assert.equal((await deliver(api, juan, envelopeFor(juan, 'hola'), big.header)).status, 200);
});

test('required mode: without a stamp 429 stamp_required at once, Retry-After until the next UTC day', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  const api = await apiWith([juan], { mode: 'required', stamps: [good], powMinLevel: 0 });
  const answer = await headOnly(api, juan, 4158, {});
  assert.equal(answer.status, 429);
  assert.equal(error(answer), 'stamp_required');
  assert.equal(answer.headers['retry-after'], String(22 * 3600), 'two hours into the day');
  assert.equal((await deliver(api, juan, envelopeFor(juan, 'hola'), good.header)).status, 200);
});

test('a mailbox full answers like a delivery and does not spend the stamp: the same stamp works once there is room', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  const first = envelopeFor(juan, 'uno');
  const api = await apiWith([juan], { stamps: [good], powMinLevel: 0, quotaBytes: first.length });
  assert.equal((await deliver(api, juan, first)).status, 200, 'fills the box (no proof of work asked at level 0)');
  const full = await deliver(api, juan, envelopeFor(juan, 'dos'), good.header);
  assert.equal(full.status, 200);
  assert.equal(api.nullifiers.count(), 0);
  assert.equal(api.store.list(Buffer.from(juan.entry.addrKey, 'hex'), 0, 10).messages.length, 1, 'dropped');
  const [message] = api.store.list(Buffer.from(juan.entry.addrKey, 'hex'), 0, 10).messages;
  api.store.delete(Buffer.from(juan.entry.addrKey, 'hex'), [message!.id]);
  assert.equal((await deliver(api, juan, envelopeFor(juan, 'dos'), good.header)).status, 200);
  assert.equal(api.nullifiers.count(), 1);
});

test('stamps off: the header is ignored and the proof of work asked as before', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  const api = await apiWith([juan], { mode: 'off', stamps: [good] });
  assert.equal(error(await deliver(api, juan, envelopeFor(juan, 'hola'), good.header)), 'pow_required');
  assert.equal(error(await deliver(api, juan, envelopeFor(juan, 'hola'), '!')), 'pow_required', 'not even its form is looked at');
  assert.deepEqual(api.verifier.calls, []);
});

test('verifier not running: optional ignores the stamp (proof of work), required answers 503', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  const optional = await apiWith([juan], { stamps: [good] });
  optional.verifier.up = false;
  assert.equal(error(await deliver(optional, juan, envelopeFor(juan, 'hola'), good.header)), 'pow_required');
  const required = await apiWith([juan], { mode: 'required', stamps: [good] });
  required.verifier.up = false;
  const answer = await deliver(required, juan, envelopeFor(juan, 'hola'), good.header);
  assert.equal(answer.status, 503);
  assert.equal(error(answer), 'unavailable');
});

test('roots cannot be read (indexer down): optional does not take the stamp (400, the app goes without), required is 503; a verifier full is 429 busy; none spends anything', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  const down = await apiWith([juan], { stamps: [good], roots: () => 'unavailable' });
  const notTaken = await deliver(down, juan, envelopeFor(juan, 'hola'), good.header);
  assert.equal(notTaken.status, 400);
  assert.equal(error(notTaken), 'stamp_invalid');
  const requiredDown = await apiWith([juan], { mode: 'required', stamps: [good], roots: () => 'unavailable' });
  assert.equal((await deliver(requiredDown, juan, envelopeFor(juan, 'hola'), good.header)).status, 503);
  assert.equal(requiredDown.nullifiers.count(), 0);
  const busy = await apiWith([juan], { stamps: [good] });
  busy.verifier.busy = true;
  const answer = await deliver(busy, juan, envelopeFor(juan, 'hola'), good.header);
  assert.equal(answer.status, 429);
  assert.equal(error(answer), 'busy');
  assert.equal(down.nullifiers.count() + busy.nullifiers.count(), 0);
});

/** The header that pays the challenge of a 428 answer. */
const paying = (answer: Answer) => powHeader((JSON.parse(answer.body) as { pow: Parameters<typeof powHeader>[0] }).pow);

test('regression: made-up stamps never use up the delivery caps nor skip the proof of work for long', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const good = stamp('GOOD');
  // The production caps and proof-of-work levels (minimum 0), with cheap efforts so the test can solve one.
  const api = await apiWith([juan, ana], { stamps: [good], powMinLevel: 0 });
  const seen = new Map<number, number>();
  for (let i = 0; i < 1200; i++) {
    const { status } = await deliver(api, juan, envelopeFor(juan, 'x'), 'AAAA');
    seen.set(status, (seen.get(status) ?? 0) + 1);
  }
  assert.deepEqual(Object.fromEntries(seen), { 400: 300, 428: 900 }, 'past half of the failure cap, a stamp is looked at only with the proof of work');
  assert.ok(!api.logs.some((l) => l.includes('deliver-attempts')), 'the delivery cap was never reached');
  const honest = await deliver(api, ana, envelopeFor(ana, 'hola'));
  assert.equal(honest.status, 200, 'a sender without a stamp is not refused (nor asked for work: the delivery caps are empty)');
  const stamped = await deliver(api, ana, envelopeFor(ana, 'hola'), good.header);
  assert.equal(error(stamped), 'pow_required', 'a valid stamp pays the work too while failures pile up');
  assert.equal((await deliver(api, ana, envelopeFor(ana, 'hola'), good.header, paying(stamped))).status, 200);
  assert.equal(stored(api, ana), 2);
  assert.ok(api.logs.some((l) => l.startsWith('warn limits: proof of work raised, deliver-stamp')));
});

test('a stamp that fails costs a delivery cap nothing; failures have their own cap: once full, optional sends without a stamp and required is 429', async () => {
  const juan = mailbox('juan.perez');
  const valid = ['GAAA', 'HAAA', 'IAAA', 'JAAA', 'KAAA'].map((header) => stamp(header));
  const good = valid[0]!;
  const limits = { global: { limit: 20, windowMs: HOUR_MS }, stampFailures: { limit: 4, windowMs: HOUR_MS } };
  const optional = await apiWith([juan], { stamps: valid, powMinLevel: 0, deliverLimits: limits });
  for (const s of valid) assert.equal((await deliver(optional, juan, envelopeFor(juan, 'x'), s.header)).status, 200, 'valid stamps give their failure back');
  optional.clock.ms += HOUR_MS;
  assert.equal(error(await deliver(optional, juan, envelopeFor(juan, 'x'), 'BBBB')), 'stamp_invalid');
  assert.equal(error(await deliver(optional, juan, envelopeFor(juan, 'x'), 'BBBB')), 'stamp_invalid');
  const asked = await deliver(optional, juan, envelopeFor(juan, 'x'), 'BBBB');
  assert.equal(error(asked), 'pow_required', 'half of the failure cap: work asked');
  assert.equal(error(await deliver(optional, juan, envelopeFor(juan, 'x'), 'BBBB', paying(asked))), 'stamp_invalid');
  const again = await deliver(optional, juan, envelopeFor(juan, 'x'), 'BBBB');
  assert.equal(error(await deliver(optional, juan, envelopeFor(juan, 'x'), 'BBBB', paying(again))), 'stamp_invalid');
  const full = await deliver(optional, juan, envelopeFor(juan, 'x'), good.header);
  const paid = await deliver(optional, juan, envelopeFor(juan, 'x'), good.header, paying(full));
  assert.equal(error(paid), 'stamp_invalid', 'failure cap full: optional does not take stamps (the app goes without)');
  assert.ok(optional.logs.includes('warn limits: global cap reached, deliver-stamp-failures (4 per hour)'));
  for (let i = 0; i < 5; i++) assert.equal((await deliver(optional, juan, envelopeFor(juan, 'x'))).status, 200, 'the delivery caps are untouched');

  const required = await apiWith([juan], { mode: 'required', stamps: [good], powMinLevel: 0, deliverLimits: { stampFailures: { limit: 1, windowMs: HOUR_MS } } });
  assert.equal(error(await deliver(required, juan, envelopeFor(juan, 'x'), 'BBBB')), 'stamp_invalid');
  const asked2 = await deliver(required, juan, envelopeFor(juan, 'x'), good.header);
  const limited = await deliver(required, juan, envelopeFor(juan, 'x'), good.header, paying(asked2));
  assert.equal(limited.status, 429);
  assert.equal(error(limited), 'rate_limited');
});

test('regression: a root not known yet while the roots were just read is not invalid: required asks to come back (503 root_unknown), optional sends without; nothing spent', async () => {
  const juan = mailbox('juan.perez');
  const fresh = stamp('AAAA', { root: 'ee'.repeat(32) });
  let readable = false;
  const roots = (root: string): RootCheck => (root === ROOT || readable ? 'known' : { readableInMs: 12_500 });
  const required = await apiWith([juan], { mode: 'required', stamps: [fresh], roots });
  const later = await deliver(required, juan, envelopeFor(juan, 'hola'), fresh.header);
  assert.equal(later.status, 503);
  assert.equal(error(later), 'root_unknown');
  assert.equal(later.headers['retry-after'], '13');
  assert.equal(required.nullifiers.count(), 0);
  assert.ok(!required.verifier.calls.includes('verify AAAA'), 'no proof checked before the root is known');
  const optional = await apiWith([juan], { stamps: [fresh], roots });
  assert.equal(error(await deliver(optional, juan, envelopeFor(juan, 'hola'), fresh.header)), 'stamp_invalid');
  readable = true;
  assert.equal((await deliver(required, juan, envelopeFor(juan, 'hola'), fresh.header)).status, 200, 'the same stamp, once the roots are read again');
  assert.equal(stored(required, juan), 1);
});

test('operator minimum level: deliveries without a stamp pay the work, a valid stamp still does not', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  const api = await apiWith([juan], { stamps: [good], powMinLevel: 2 });
  assert.equal(error(await deliver(api, juan, envelopeFor(juan, 'hola'))), 'pow_required');
  assert.equal((await deliver(api, juan, envelopeFor(juan, 'hola'), good.header)).status, 200);
});

test('a stamp is for one envelope: with another one it is 400 stamp_invalid, nothing is stored nor spent, and it counts as a failed stamp', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const good = stamp('AAAA');
  const limits = { stampFailures: { limit: 4, windowMs: HOUR_MS } };
  const api = await apiWith([juan, ana], { stamps: [good], deliverLimits: limits });
  const envelope = envelopeFor(juan, 'para juan');
  api.verifier.bind(good.header, toHex(stampKeyOfEnvelopeV2(envelope)!));
  // Whoever saw the stamp on its way puts it on an envelope of its own, to the same box or to another.
  for (const [box, other] of [[juan, envelopeFor(juan, 'otro sobre')], [ana, envelopeFor(ana, 'otro sobre')]] as const) {
    const answer = await deliver(api, box, other, good.header);
    assert.equal(answer.status, 400);
    assert.equal(error(answer), 'stamp_invalid');
  }
  assert.equal(stored(api, juan) + stored(api, ana), 0);
  assert.equal(api.nullifiers.count(), 0);
  assert.ok(api.logs.includes('debug api: delivery rejected (stamp-invalid envelope)'));
  // Those two were failed stamps: past half of the cap, a stamp is looked at only with the proof of work.
  const asked = await deliver(api, juan, envelope, good.header);
  assert.equal(asked.status, 428, 'a stamp that is never spent is not a free pass');
  // The envelope it was made for is stored, and the stamp spent.
  const paid = await deliver(api, juan, envelope, good.header, paying(asked));
  assert.equal(paid.status, 200);
  assert.equal(stored(api, juan), 1);
  assert.equal(api.nullifiers.count(), 1);
});

test('a stamp is compared with the X25519 key of the envelope (bytes 1090 to 1122), not with the place it had in version 1', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  const api = await apiWith([juan], { stamps: [good] });
  const envelope = envelopeFor(juan, 'hola');
  const key = envelope.subarray(1090, 1122).toString('hex');
  api.verifier.bind(good.header, key);
  const oldPlace = Buffer.from(envelopeFor(juan, 'otro'));
  oldPlace.set(Buffer.from(key, 'hex'), 2);
  assert.equal(error(await deliver(api, juan, oldPlace, good.header)), 'stamp_invalid');
  const old = Buffer.from(envelope);
  old[0] = 0x01;
  assert.equal(error(await deliver(api, juan, old, good.header)), 'bad_request', 'a version 1 header, whatever the stamp');
  assert.deepEqual([stored(api, juan), api.nullifiers.count()], [0, 0]);
  assert.equal((await deliver(api, juan, envelope, good.header)).status, 200);
  assert.deepEqual([stored(api, juan), api.nullifiers.count()], [1, 1]);
});

test('a stamp made for another mail server is 400 stamp_invalid before its proof is checked', async () => {
  const juan = mailbox('juan.perez');
  const elsewhere = stamp('AAAA', { server: serverIdOf('otro.example') });
  const api = await apiWith([juan], { stamps: [elsewhere] });
  assert.equal(error(await deliver(api, juan, envelopeFor(juan, 'hola'), elsewhere.header)), 'stamp_invalid');
  assert.ok(api.logs.includes('debug api: delivery rejected (stamp-invalid server)'));
  assert.ok(!api.verifier.calls.includes('verify AAAA'));
  assert.equal(api.nullifiers.count(), 0);
  assert.notEqual(serverIdOf('otro.example'), SERVER);
});

test('a stamp of a checkpoint root or a period no longer accepted is 400 stamp_stale in both modes, without checking its proof; nothing spent', async () => {
  const juan = mailbox('juan.perez');
  for (const mode of ['optional', 'required'] as const) {
    const oldPeriod = stamp('AAAA', { period: PERIOD - 1 });
    const oldRoot = stamp('BBBB', { root: 'bb'.repeat(32) });
    const roots = (root: string, period: number): RootCheck => (root === ROOT && period === PERIOD ? 'known' : 'stale');
    const api = await apiWith([juan], { mode, stamps: [oldPeriod, oldRoot], roots });
    for (const old of [oldPeriod, oldRoot]) {
      const answer = await deliver(api, juan, envelopeFor(juan, 'hola'), old.header);
      assert.equal(answer.status, 400, mode);
      assert.equal(error(answer), 'stamp_stale', mode);
    }
    assert.ok(!api.verifier.calls.some((c) => c.startsWith('verify')), mode);
    assert.equal(api.nullifiers.count(), 0);
    assert.equal(stored(api, juan), 0);
  }
});

test('the time noted for the sink includes the check of the stamp, done with the body already in; without a stamp, only the store', async () => {
  const juan = mailbox('juan.perez');
  const good = stamp('AAAA');
  const writeTimes = new WriteTimes();
  const api = await apiWith([juan], { stamps: [good], powMinLevel: 0, writeTimes });
  api.verifier.gate = new Promise((resolve) => setTimeout(resolve, 300));
  assert.equal((await deliver(api, juan, envelopeFor(juan, 'hola'), good.header)).status, 200);
  assert.ok(writeTimes.pick('deliver', true) >= 200, `${writeTimes.pick('deliver', true)} ms noted`);
  // One whose body ends after the check: from its last byte, as before.
  const slow = stamp('BBBB');
  const other = envelopeFor(juan, 'adiós');
  const times = new WriteTimes();
  const next = await apiWith([juan], { stamps: [slow], writeTimes: times });
  next.verifier.bind(slow.header, toHex(stampKeyOfEnvelopeV2(other)!));
  const status = await new Promise<number>((resolve, reject) => {
    const req = http.request({
      host: '127.0.0.1', port: next.port, path: `/v1/box/${juan.entry.addrKey}/deliver`, method: 'POST', agent: false,
      headers: { 'content-type': 'application/octet-stream', 'content-length': String(other.length), 'NightMail-Stamp': slow.header },
    }, (res) => { res.resume(); resolve(res.statusCode!); });
    req.on('error', reject);
    req.write(other.subarray(0, 100));
    setTimeout(() => req.end(other.subarray(100)), 300);
  });
  assert.equal(status, 200);
  assert.ok(times.pick('deliver', true) < 200, 'the wait for the body is not the server\'s time');
});
