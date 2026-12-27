import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import http from 'node:http';
import net from 'node:net';
import type { AddressInfo } from 'node:net';
import {
  encodeAuthHeaders, envelopeLengthForV2, type MailboxRequest, MemoryNonceStore, signRequest,
} from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { type ApiDeps, type ApiLimits, createApiServer, DEFAULT_API_LIMITS, parseRoute } from '../src/api/mailbox-api.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';
import { alias, LOW_ORDER_AUTH_PK, mailbox, openedBy, sealTo, type TestAddress } from './mail-fixtures.ts';
import { capturingLogger } from './smtp-helpers.ts';

/** Host of the configured base URL: different from the one the client connects to (127.0.0.1:port). */
const HOST = 'mail.nightmail.test';
const T0 = 1_794_873_600; // seconds

type Api = {
  port: number; store: MailboxStore; index: ResolutionIndex; logs: string[]; clock: { ms: number }; nonces: MemoryNonceStore;
  /** Address key → times the server looked it up in the directory (a waiting request looks again on every poll). */
  lookups: Map<string, number>;
  close(): Promise<void>;
};
/** A short wait for new addresses, so unknown ones still go through it without slowing the tests. */
const TEST_NEW_ADDRESS_WAIT: Partial<ApiLimits> = { newAddressWaitMs: 30, newAddressPollMs: 5 };
type Answer = { status: number; headers: http.IncomingHttpHeaders; body: Buffer; json(): any };

const open: Api[] = [];
afterEach(async () => {
  for (const api of open.splice(0)) await api.close();
});

async function apiWith(addresses: TestAddress[], options: { limits?: Partial<ApiLimits>; startedAt?: number; override?: (deps: ApiDeps) => ApiDeps } = {}): Promise<Api> {
  const store = new MailboxStore(openDatabase(MEMORY));
  const index = new ResolutionIndex();
  index.addBlock(1, addresses.map((a) => a.entry));
  const logs: string[] = [];
  const clock = { ms: T0 * 1000 + 500 };
  const nonces = new MemoryNonceStore(options.startedAt ?? T0 - 10_000);
  const directory = new AddressDirectory(index);
  const lookups = new Map<string, number>();
  const counted = { box: (addrKey: string) => { lookups.set(addrKey, (lookups.get(addrKey) ?? 0) + 1); return directory.box(addrKey); } };
  const deps: ApiDeps = {
    hosts: () => [HOST], directory: counted, store, nonceStore: nonces, log: capturingLogger(logs), now: () => clock.ms,
    limits: { ...TEST_NEW_ADDRESS_WAIT, ...options.limits },
  };
  const server = createApiServer(options.override ? options.override(deps) : deps);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const api: Api = {
    port: (server.address() as AddressInfo).port, store, index, logs, clock, nonces, lookups,
    close: () => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }),
  };
  open.push(api);
  return api;
}

function call(api: Api, path: string, headers: Record<string, string | string[]> = {}, method = 'GET'): Promise<Answer> {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port: api.port, path, method, headers, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => {
        const body = Buffer.concat(chunks);
        resolve({ status: res.statusCode!, headers: res.headers, body, json: () => JSON.parse(body.toString('utf8')) });
      });
      // A response the server cuts halfway has no 'end' (nor an 'error' without a listener): fail, never hang.
      res.on('error', reject);
      res.on('close', () => { if (!res.complete) reject(new Error(`the response to ${path} was cut before its end`)); });
    });
    req.on('error', reject);
    req.end();
  });
}

/**
 * Only the status of the answer, read from its headers; the body is not waited for. For the slot checks with a short
 * response deadline: a large envelope may not finish in time on a loaded machine, and that is not what they test.
 */
function statusOf(api: Api, path: string, headers: Record<string, string>): Promise<number> {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port: api.port, path, headers, agent: false }, (res) => {
      resolve(res.statusCode!);
      res.destroy();
    });
    req.on('error', reject);
    req.end();
  });
}

/**
 * Resolves once a request for `address`, which the server does not know, is waiting for it: looked up again after the
 * first lookup. Waits on that, not on a fixed time, so a loaded machine cannot reorder the requests.
 */
async function waitingFor(api: Api, address: TestAddress): Promise<void> {
  while ((api.lookups.get(address.entry.addrKey) ?? 0) < 2) await new Promise((resolve) => setTimeout(resolve, 1));
}

type Signing = Partial<MailboxRequest> & { secretKey?: Uint8Array };

/** Headers of a request signed by the holder of `address` (with any `overrides` applied). */
function signed(address: TestAddress, path: string, overrides: Signing = {}): Record<string, string> {
  const { secretKey = address.authSecretKey, ...fields } = overrides;
  const request: MailboxRequest = {
    host: HOST, version: 1, method: 'GET', path, addrKey: address.addrKey, timestamp: T0, nonce: new Uint8Array(randomBytes(16)), ...fields,
  };
  return encodeAuthHeaders({ timestamp: request.timestamp, nonce: request.nonce, signature: signRequest(secretKey, request) });
}

const listPath = (address: TestAddress, query = '') => `/v1/box/${address.entry.addrKey}/messages${query}`;
const messagePath = (address: TestAddress, id: string) => `/v1/box/${address.entry.addrKey}/messages/${id}`;

function deliver(api: Api, address: TestAddress, text: string): void {
  api.store.deliver([{ addrKey: address.addrKey, envelope: sealTo(address, text) }], T0);
}

const UNAUTHORIZED_BODY = '{"error":"unauthorized"}';

function assertUnauthorized(answer: Answer, why: string): void {
  assert.equal(answer.status, 401, why);
  assert.equal(answer.body.toString(), UNAUTHORIZED_BODY, why);
  assert.equal(answer.headers['cache-control'], 'no-store', why);
  assert.equal(answer.headers['www-authenticate'], 'NightMail-Signature', why);
  assert.ok(!Number.isNaN(Date.parse(answer.headers.date!)), `${why}: has Date`);
}

test('parseRoute: only the three routes, written exactly like this', () => {
  const key = 'ab'.repeat(32);
  const id = 'cd'.repeat(16);
  assert.deepEqual(parseRoute('/v1/time'), { kind: 'time' });
  assert.deepEqual(parseRoute(`/v1/box/${key}/messages`), { kind: 'list', addrKey: key, since: 0 });
  assert.deepEqual(parseRoute(`/v1/box/${key}/messages?since=0`), { kind: 'list', addrKey: key, since: 0 });
  assert.deepEqual(parseRoute(`/v1/box/${key}/messages?since=120`), { kind: 'list', addrKey: key, since: 120 });
  assert.deepEqual(parseRoute(`/v1/box/${key}/messages?since=${'9'.repeat(15)}`), { kind: 'list', addrKey: key, since: 999_999_999_999_999 });
  assert.deepEqual(parseRoute(`/v1/box/${key}/messages/${id}`), { kind: 'message', addrKey: key, id });
  const notRoutes = [
    undefined, '', '/', '/v1/time/', '/v1/time?x=1', '/V1/time', '/v2/time', 'http://host/v1/time', '//v1/time',
    `/v1/box/${key}`, `/v1/box/${key}/`, `/v1/box/${key}/messages/`, `/v1/box/${key}/messages?`,
    `/v1/box/${key}/messages?since=`, `/v1/box/${key}/messages?since=01`, `/v1/box/${key}/messages?since=-1`,
    `/v1/box/${key}/messages?since=1.5`, `/v1/box/${key}/messages?since=${'9'.repeat(16)}`,
    `/v1/box/${key}/messages?since=1&x=2`, `/v1/box/${key}/messages?x=2`, `/v1/box/${key}/messages#f`,
    `/v1/box/${key.toUpperCase()}/messages`, `/v1/box/${key.slice(2)}/messages`, `/v1/box/${key}00/messages`,
    `/v1/box/${key}/./messages`, `/v1/box/x/../${key}/messages`, `/v1/box/${key}/messages%2f${id}`,
    `/v1/box/${key}/messages/${id.toUpperCase()}`, `/v1/box/${key}/messages/${id}0`, `/v1/box/${key}/messages/${id}/`,
    `/v1/box/${key}/messages/${id}?since=0`, `x/v1/box/${key}/messages`, `/v1/box/${key}/messages\n`,
  ];
  for (const url of notRoutes) assert.equal(parseRoute(url), undefined, String(url));
});

test('GET /v1/time: the server time in seconds, unsigned and uncached', async () => {
  const api = await apiWith([]);
  const answer = await call(api, '/v1/time');
  assert.equal(answer.status, 200);
  assert.deepEqual(answer.json(), { time: T0 });
  assert.equal(answer.headers['cache-control'], 'no-store');
  assert.equal(answer.headers['content-type'], 'application/json');
  api.clock.ms = (T0 + 1) * 1000 - 1;
  assert.deepEqual((await call(api, '/v1/time')).json(), { time: T0 }, 'rounded down, never up to the next second');
  api.clock.ms += 1;
  assert.deepEqual((await call(api, '/v1/time')).json(), { time: T0 + 1 });
});

test('a request signed by the owner lists its messages and downloads the encrypted envelope', async () => {
  const juan = mailbox('juan.perez');
  const nube = alias();
  const api = await apiWith([juan, nube]);
  deliver(api, juan, 'primero');
  deliver(api, juan, 'x'.repeat(5000));
  deliver(api, nube, 'para el alias');

  const list = await call(api, listPath(juan, '?since=0'), signed(juan, listPath(juan, '?since=0')));
  assert.equal(list.status, 200);
  assert.equal(list.headers['cache-control'], 'no-store');
  assert.equal(list.headers['content-type'], 'application/json');
  const { messages, next } = list.json();
  assert.equal(next, 2);
  assert.deepEqual(messages.map((m: any) => [m.size, m.receivedAt]), [[4096, T0], [8192, T0]]);
  assert.deepEqual(Object.keys(messages[0]).sort(), ['id', 'receivedAt', 'size']);

  const path = messagePath(juan, messages[0].id);
  const download = await call(api, path, signed(juan, path));
  assert.equal(download.status, 200);
  assert.equal(download.headers['content-type'], 'application/octet-stream');
  assert.equal(download.headers['cache-control'], 'no-store');
  assert.equal(download.headers['x-content-type-options'], 'nosniff');
  assert.equal(download.body.length, envelopeLengthForV2(7));
  assert.equal(Number(download.headers['content-length']), envelopeLengthForV2(7));
  assert.equal(openedBy(juan, download.body).toString(), 'primero');

  const forAlias = await call(api, listPath(nube), signed(nube, listPath(nube)));
  assert.equal(forAlias.json().messages.length, 1, 'an alias is a box like any other');
});

test('since pages by cursor and the page has a maximum size', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { limits: { pageSize: 2 } });
  for (let i = 0; i < 5; i++) deliver(api, juan, `mensaje ${i}`);
  const seen: string[] = [];
  let since = 0;
  for (let page = 0; page < 4; page++) {
    const path = listPath(juan, `?since=${since}`);
    const { messages, next } = (await call(api, path, signed(juan, path))).json();
    assert.ok(messages.length <= 2);
    seen.push(...messages.map((m: any) => m.id));
    since = next;
  }
  assert.equal(new Set(seen).size, 5);
  assert.equal(since, 5);
  assert.equal(DEFAULT_API_LIMITS.pageSize, 500);
});

test('every authentication rejection is the same 401, with Date', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const badAuth = mailbox('firma.mala', { authPk: LOW_ORDER_AUTH_PK });
  const stranger = mailbox('no.registrado');
  const api = await apiWith([juan, ana, badAuth]);
  deliver(api, juan, 'secreto');
  const { messages } = (await call(api, listPath(juan), signed(juan, listPath(juan)))).json();
  const path = listPath(juan);
  const good = signed(juan, path);

  const cases: [string, string, Record<string, string | string[]>][] = [
    ['no headers', path, {}],
    ['no signature', path, { ...good, 'nightmail-signature': '' }],
    ['timestamp with leading zeros', path, { ...good, 'nightmail-timestamp': `0${T0}` }],
    ['uppercase nonce', path, { ...good, 'nightmail-nonce': good['nightmail-nonce']!.toUpperCase() }],
    ['repeated header', path, { ...good, 'nightmail-nonce': [good['nightmail-nonce']!, good['nightmail-nonce']!] }],
    ['tampered signature', path, { ...good, 'nightmail-signature': good['nightmail-signature']!.replace(/^../, (b) => (b === '00' ? '01' : '00')) }],
    ['signed with another key', path, signed(juan, path, { secretKey: ana.authSecretKey })],
    ['signed for another address', path, signed(ana, path)],
    ['signed by the owner of another address for her own', path, signed(juan, path, { addrKey: ana.addrKey, secretKey: ana.authSecretKey })],
    ['signed for another server', path, signed(juan, path, { host: 'otro.servidor.test' })],
    ['signed for the connection host instead of the configured one', path, signed(juan, path, { host: `127.0.0.1:${api.port}` })],
    ['signed for another method', path, signed(juan, path, { method: 'POST' })],
    ['signed for another version', path, signed(juan, path, { version: 2 })],
    ['signed for another route (another query)', listPath(juan, '?since=1'), signed(juan, listPath(juan, '?since=0'))],
    ['the signed list is not valid for a message', messagePath(juan, messages[0].id), signed(juan, path)],
    ['61 s in the past', path, signed(juan, path, { timestamp: T0 - 61 })],
    ['61 s in the future', path, signed(juan, path, { timestamp: T0 + 61 })],
    ['unregistered address', listPath(stranger), signed(stranger, listPath(stranger))],
    ['address with a low-order signing key', listPath(badAuth), signed(badAuth, listPath(badAuth))],
    ['message of an unregistered address', messagePath(stranger, messages[0].id), signed(stranger, messagePath(stranger, messages[0].id))],
  ];
  const answers: Answer[] = [];
  for (const [why, target, headers] of cases) {
    const answer = await call(api, target, headers);
    assertUnauthorized(answer, why);
    answers.push(answer);
  }
  const shape = (a: Answer) => JSON.stringify(Object.keys(a.headers).sort());
  assert.equal(new Set(answers.map(shape)).size, 1, 'same headers in all of them');
  assert.deepEqual([...new Set(api.logs)].sort(), [
    'debug api: unauthorized (bad-headers)', 'debug api: unauthorized (bad-signature)', 'debug api: unauthorized (stale)',
    'debug api: unauthorized (unknown-address)',
  ], 'the reason only goes to the debug log');
});

test('a just-created address: the request waits until the index learns it, then is authenticated as usual', async () => {
  const juan = mailbox('juan.perez');
  const nueva = mailbox('recien.creada');
  const api = await apiWith([juan], { limits: { newAddressWaitMs: 5000, newAddressPollMs: 5 } });
  const path = listPath(nueva);
  const asked = call(api, path, signed(nueva, path));
  const forged = call(api, path, signed(nueva, path, { secretKey: juan.authSecretKey }));
  await new Promise((resolve) => setTimeout(resolve, 50));
  api.clock.ms += 20_000; // the time the request arrived is what counts for its signature
  api.index.addBlock(2, [nueva.entry]); // the registry sync, from the finalized chain
  const answer = await asked;
  assert.equal(answer.status, 200);
  assert.deepEqual(answer.json(), { messages: [], next: 0 });
  assertUnauthorized(await forged, 'learning the address does not let a wrong signature in');
});

test('an address the index never learns: 401 after the wait; with too many waiting, 401 at once', async () => {
  const stranger = mailbox('no.registrado');
  const path = listPath(stranger);
  const waits = await apiWith([], { limits: { newAddressWaitMs: 300, newAddressPollMs: 5 } });
  let started = performance.now();
  assertUnauthorized(await call(waits, path, signed(stranger, path)), 'unknown');
  assert.ok(performance.now() - started >= 290, 'it waited');

  const busy = await apiWith([], { limits: { newAddressWaitMs: 2000, newAddressPollMs: 5, newAddressWaiters: 1 } });
  const first = call(busy, path, signed(stranger, path));
  await waitingFor(busy, stranger);
  started = performance.now();
  assertUnauthorized(await call(busy, path, signed(stranger, path)), 'no place to wait');
  assert.ok(performance.now() - started < 1000, 'answered without waiting');
  assertUnauthorized(await first, 'the waiting one still ends in 401');
  assert.deepEqual(busy.logs.filter((line) => line.startsWith('warn ')), ['warn limits: global cap reached, new-address-waiters (1 at once)'], 'the operator is told');

  const perAddress = await apiWith([], { limits: { newAddressWaitMs: 1000, newAddressPollMs: 5, newAddressWaitersPerAddress: 1 } });
  const other = mailbox('otro.no.registrado');
  const otherPath = listPath(other);
  const holding = call(perAddress, path, signed(stranger, path));
  await waitingFor(perAddress, stranger);
  started = performance.now();
  assertUnauthorized(await call(perAddress, path, signed(stranger, path)), 'this address already holds its place');
  assert.ok(performance.now() - started < 800, 'answered without waiting, though places are left for other addresses');
  const otherWaits = call(perAddress, otherPath, signed(other, otherPath));
  await waitingFor(perAddress, other);
  assertUnauthorized(await holding, 'the holder still ends in 401');
  started = performance.now();
  assertUnauthorized(await call(perAddress, path, signed(stranger, path)), 'its place is back once the wait ended');
  assert.ok(performance.now() - started >= 950, 'it waited again');
  assertUnauthorized(await otherWaits, 'another address waited at the same time');

  const off = await apiWith([], { limits: { newAddressWaitMs: 0 } });
  started = performance.now();
  assertUnauthorized(await call(off, path, signed(stranger, path)), 'wait off');
  assert.ok(performance.now() - started < 1000);
  assertUnauthorized(await call(off, path, {}), 'no headers: never waits');
});

test('the time window is ±60 s, bounds included', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  const path = listPath(juan);
  for (const timestamp of [T0 - 60, T0 + 60]) {
    assert.equal((await call(api, path, signed(juan, path, { timestamp }))).status, 200, String(timestamp));
  }
});

test('a repeated request is rejected even while still inside the window, a new nonce is valid', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  const path = listPath(juan);
  const headers = signed(juan, path, { timestamp: T0 + 60 });
  assert.equal((await call(api, path, headers)).status, 200);
  assertUnauthorized(await call(api, path, headers), 'immediate replay');
  api.clock.ms += 119_000; // T0 + 119: the request (T0 + 60) is still inside the window, so its nonce is remembered
  assertUnauthorized(await call(api, path, headers), 'late replay');
  assert.ok(api.logs.includes('debug api: unauthorized (replay)'));
  assert.equal((await call(api, path, signed(juan, path, { timestamp: T0 + 100 }))).status, 200);
});

test('order window → signature → nonce: a badly signed request does not consume any nonce', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const api = await apiWith([juan, ana]);
  const path = listPath(juan);
  const nonce = new Uint8Array(randomBytes(16));
  assertUnauthorized(await call(api, path, signed(juan, path, { nonce, secretKey: ana.authSecretKey })), 'signature from another key');
  assertUnauthorized(await call(api, path, signed(juan, path, { nonce, timestamp: T0 - 61 })), 'old, correctly signed');
  assert.equal(api.nonces.size, 0, 'nothing stored yet');
  assert.equal((await call(api, path, signed(juan, path, { nonce }))).status, 200, 'the same nonce, now with the right signature');
  assert.equal(api.nonces.size, 1);
});

test('after a start, anything that could have been seen before is rejected (timestamp ≤ start + 60)', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { startedAt: T0 - 30 });
  const path = listPath(juan);
  assertUnauthorized(await call(api, path, signed(juan, path, { timestamp: T0 + 30 })), 'right at the limit');
  assert.equal((await call(api, path, signed(juan, path, { timestamp: T0 + 31 }))).status, 200);
});

test('the signed host is the configured one: the Host header plays no part', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  const path = listPath(juan);
  for (const hostHeader of ['evil.example', HOST, `127.0.0.1:${api.port}`]) {
    assert.equal((await call(api, path, { ...signed(juan, path), Host: hostHeader })).status, 200, hostHeader);
  }
  assertUnauthorized(await call(api, path, { ...signed(juan, path, { host: 'evil.example' }), Host: 'evil.example' }), 'signed for the Host header');
});

const ONION = `${'a2'.repeat(28)}.onion`;
const withOnion = (deps: ApiDeps): ApiDeps => ({ ...deps, hosts: () => [HOST, ONION] });

test('with an onion address: a request signed for either host is accepted, any other host is not', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { override: withOnion });
  const path = listPath(juan);
  assert.equal((await call(api, path, signed(juan, path))).status, 200, 'clearnet host');
  assert.equal((await call(api, path, { ...signed(juan, path, { host: ONION }), Host: ONION })).status, 200, 'onion host');
  assert.equal((await call(api, path, { ...signed(juan, path, { host: ONION }), Host: HOST })).status, 200, 'the Host header plays no part');
  assertUnauthorized(await call(api, path, signed(juan, path, { host: `${'b3'.repeat(28)}.onion` })), 'another onion');
  assertUnauthorized(await call(api, path, signed(juan, path, { host: `${ONION}:80` })), 'onion with a port: not the canonical host');
  assertUnauthorized(await call(api, path, signed(juan, path, { host: ONION, secretKey: mailbox('otra').authSecretKey })), 'wrong key');
});

test('with an onion address: a nonce is used once whatever host it was signed for, and stale stays stale', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { override: withOnion });
  const path = listPath(juan);
  const nonce = new Uint8Array(randomBytes(16));
  assert.equal((await call(api, path, signed(juan, path, { host: ONION, nonce }))).status, 200);
  assertUnauthorized(await call(api, path, signed(juan, path, { host: ONION, nonce })), 'replayed on the onion host');
  assertUnauthorized(await call(api, path, signed(juan, path, { host: HOST, nonce })), 'same nonce, clearnet host');
  assertUnauthorized(await call(api, path, signed(juan, path, { host: ONION, timestamp: T0 - 120 })), 'stale');
  assert.ok(api.logs.some((line) => line.includes('unauthorized (replay)')), 'replay reported as such');
  assert.ok(api.logs.some((line) => line.includes('unauthorized (stale)')), 'stale reported as such');
});

test('no configured host: every signed request is refused', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { override: (deps) => ({ ...deps, hosts: () => [] }) });
  const path = listPath(juan);
  assertUnauthorized(await call(api, path, signed(juan, path)), 'no host');
});

test('a route that is not exactly one of the three is 404, signed or not, another method is 405', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  const variants = [
    `/v1/box/${juan.entry.addrKey}/./messages`, `/v1/box/${juan.entry.addrKey}/messages?since=0&x=1`,
    `/v1/box/${juan.entry.addrKey.toUpperCase()}/messages`, `/v1/box/${juan.entry.addrKey}/messages/`, '/v1/nada', '/',
  ];
  for (const path of variants) {
    for (const headers of [{}, signed(juan, listPath(juan))]) {
      const answer = await call(api, path, headers);
      assert.equal(answer.status, 404, path);
      assert.equal(answer.body.toString(), '{"error":"not_found"}');
      assert.equal(answer.headers['cache-control'], 'no-store');
    }
  }
  for (const [path, headers] of [['/v1/time', {}], [listPath(juan), signed(juan, listPath(juan), { method: 'POST' })]] as const) {
    for (const method of ['POST', 'PUT', 'DELETE', 'HEAD']) {
      const answer = await call(api, path, headers, method);
      assert.equal(answer.status, 405, `${method} ${path}`);
      assert.equal(answer.headers.allow, 'GET');
      assert.equal(answer.headers['cache-control'], 'no-store');
      if (method !== 'HEAD') assert.equal(answer.body.toString(), '{"error":"method_not_allowed"}');
    }
  }
});

test('a message that does not exist, or belongs to another box, is 404 only for an authenticated caller', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const api = await apiWith([juan, ana]);
  deliver(api, ana, 'de ana');
  const anaPath = listPath(ana);
  const [{ id }] = (await call(api, anaPath, signed(ana, anaPath))).json().messages;
  const foreign = messagePath(juan, id);
  const unknown = messagePath(juan, 'ab'.repeat(16));
  for (const path of [foreign, unknown]) {
    const answer = await call(api, path, signed(juan, path));
    assert.equal(answer.status, 404, path);
    assert.equal(answer.body.toString(), '{"error":"not_found"}');
    assertUnauthorized(await call(api, path), 'without authentication it does not tell whether it exists');
  }
  assert.equal((await call(api, messagePath(ana, id), signed(ana, messagePath(ana, id)))).status, 200);
});

test('per-address limit: counts only authenticated requests, so nobody else can exhaust it', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const api = await apiWith([juan, ana], { limits: { perAddress: { limit: 3, windowMs: 60_000 } } });
  const path = listPath(juan);
  for (let i = 0; i < 20; i++) assertUnauthorized(await call(api, path), 'a stranger insisting');
  for (let i = 0; i < 3; i++) assert.equal((await call(api, path, signed(juan, path))).status, 200, 'the owner still gets in');
  const limited = await call(api, path, signed(juan, path));
  assert.equal(limited.status, 429);
  assert.equal(limited.body.toString(), '{"error":"rate_limited"}');
  assert.equal(limited.headers['retry-after'], '60');
  assert.equal(limited.headers['cache-control'], 'no-store');
  assert.equal((await call(api, listPath(ana), signed(ana, listPath(ana)))).status, 200, 'each address has its own limit');
  api.clock.ms += 60_000;
  assert.equal((await call(api, path, signed(juan, path, { timestamp: T0 + 60 }))).status, 200, 'after the window, it gets in again');
});

test('global request cap: counts only requests whose signature holds, the same for every client; cheap requests are free; one alarm', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const api = await apiWith([juan, ana], { limits: { global: { limit: 3, windowMs: 30_000 } } });
  const path = listPath(juan);
  for (let i = 0; i < 20; i++) {
    assert.equal((await call(api, '/v1/time')).status, 200, '/v1/time is not counted');
    assert.equal((await call(api, '/v1/nada', { 'X-Forwarded-For': '203.0.113.9' })).status, 404, 'unknown paths are not counted');
    assertUnauthorized(await call(api, path), 'no signature headers: not counted');
    assertUnauthorized(await call(api, path, signed(ana, path)), 'a signature that does not match: not counted');
  }
  assert.equal((await call(api, path, signed(juan, path))).status, 200);
  assert.equal((await call(api, listPath(ana), signed(ana, listPath(ana)))).status, 200);
  assert.equal((await call(api, path, signed(juan, path))).status, 200);
  const limited = await call(api, path, signed(juan, path));
  assert.equal(limited.status, 429, 'fourth authenticated request of the window');
  assert.equal(limited.headers['retry-after'], '30');
  assert.equal((await call(api, '/v1/time')).status, 200, 'cheap requests still served');
  assert.deepEqual(api.logs.filter((line) => line.startsWith('warn ')), ['warn limits: global cap reached, api-requests (3 per 30 s)'], 'one alarm per window');
  api.clock.ms += 30_000;
  assert.equal((await call(api, path, signed(juan, path, { timestamp: T0 + 30 }))).status, 200, 'the next window lets requests in again');
});

test('regression: forged signatures cannot shut out the mailboxes; they only raise the operator alarm', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const api = await apiWith([juan, ana], { limits: { global: { limit: 5, windowMs: 60_000 }, authFailures: { limit: 10, windowMs: 60_000 } } });
  const path = listPath(ana);
  const junk = () => ({
    'NightMail-Timestamp': String(T0), 'NightMail-Nonce': randomBytes(16).toString('hex'), 'NightMail-Signature': randomBytes(64).toString('hex'),
  });
  for (let i = 0; i < 60; i++) assertUnauthorized(await call(api, path, junk()), 'a forged signature');
  assert.equal((await call(api, listPath(juan), signed(juan, listPath(juan)))).status, 200, 'another mailbox is served');
  assert.equal((await call(api, path, signed(ana, path))).status, 200, 'the attacked mailbox too');
  assert.deepEqual(api.logs.filter((line) => line.startsWith('warn ')), ['warn limits: global cap reached, api-auth-failures (10 per minute)']);
});

test('global request cap: 6000 a minute by default; one waiting place per address twice, 32 in all', () => {
  assert.deepEqual(DEFAULT_API_LIMITS.global, { limit: 6000, windowMs: 60_000, paid: 3000 });
  assert.deepEqual(DEFAULT_API_LIMITS.authFailures, { limit: 600, windowMs: 60_000 });
  assert.equal(DEFAULT_API_LIMITS.newAddressWaitersPerAddress, 2);
  assert.equal(DEFAULT_API_LIMITS.newAddressWaiters, 32);
  assert.equal('perIp' in DEFAULT_API_LIMITS, false);
});

test('an internal failure answers 500 with a fixed body, the detail does not leak', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], {
    override: (deps) => ({
      ...deps,
      store: {
        list: () => { throw new Error('disk on fire: /secreto'); }, get: () => undefined, envelopeSize: () => undefined,
        deliver: () => {}, hasRoomFor: () => true, setRead: () => 0, delete: () => 0,
      },
    }),
  });
  const path = listPath(juan);
  const answer = await call(api, path, signed(juan, path));
  assert.equal(answer.status, 500);
  assert.equal(answer.body.toString(), '{"error":"internal"}');
  assert.equal(answer.headers['cache-control'], 'no-store');
  assert.deepEqual(api.logs, ['warn api: internal error (Error)']);
  assert.equal((await call(api, '/v1/time')).status, 200, 'the server is still up');
});

test('the logs carry no addresses, signatures or nonces', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  const path = listPath(juan);
  const headers = signed(juan, path);
  await call(api, path, headers);
  await call(api, path, headers);
  await call(api, path, { ...headers, 'nightmail-signature': 'ab'.repeat(64) });
  const logs = api.logs.join('\n');
  for (const secret of [juan.entry.addrKey, headers['nightmail-nonce']!, headers['nightmail-signature']!, 'ab'.repeat(64)]) {
    assert.equal(logs.includes(secret), false);
  }
  assert.ok(api.logs.length >= 2);
});

test('a request body is ignored', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });
  const once = () => new Promise<number>((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port: api.port, path: '/v1/time', method: 'GET', agent, headers: { 'content-length': 5 } }, (res) => {
      res.resume();
      res.on('end', () => resolve(res.statusCode!));
    });
    req.on('error', reject);
    req.end('hola!');
  });
  assert.deepEqual([await once(), await once()], [200, 200]);
  agent.destroy();
});

/** A client that requests an envelope and never reads the response (paused socket: the server keeps writing). */
async function stalledDownload(api: Api, path: string, headers: Record<string, string>): Promise<net.Socket> {
  const socket = net.connect(api.port, '127.0.0.1');
  socket.pause();
  socket.on('error', () => {});
  await once(socket, 'connect');
  socket.write([`GET ${path} HTTP/1.1`, 'Host: 127.0.0.1', ...Object.entries(headers).map(([k, v]) => `${k}: ${v}`), '', ''].join('\r\n'));
  await new Promise((resolve) => setTimeout(resolve, 150));
  return socket;
}

test('each response closes the connection: two addresses cannot share one', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  const path = listPath(juan);
  for (const answer of [await call(api, '/v1/time'), await call(api, path, signed(juan, path)), await call(api, '/v1/nada')]) {
    assert.equal(answer.headers.connection, 'close');
  }
});

test('a large envelope takes a slot while it is sent: with no slot 429, small ones do not need one, on a cut it is released', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { limits: { largeDownloadBytes: envelopeLengthForV2(0), largeDownloadSlots: 1 } }); // the small one is exactly at the threshold
  deliver(api, juan, 'g'.repeat(20 * 1024 * 1024));
  deliver(api, juan, 'pequeño');
  const [big, small] = api.store.list(juan.addrKey, 0, 10).messages;
  const bigPath = messagePath(juan, big!.id);
  const stalled = await stalledDownload(api, bigPath, signed(juan, bigPath));

  const busy = await call(api, bigPath, signed(juan, bigPath));
  assert.equal(busy.status, 429);
  assert.equal(busy.body.toString(), '{"error":"busy"}');
  assert.equal(busy.headers['retry-after'], '1');
  const smallPath = messagePath(juan, small!.id);
  assert.equal((await call(api, smallPath, signed(juan, smallPath))).status, 200, 'a small one does not need a slot');

  stalled.destroy();
  await new Promise((resolve) => setTimeout(resolve, 100));
  const answer = await call(api, bigPath, signed(juan, bigPath));
  assert.equal(answer.status, 200);
  assert.equal(answer.body.length, envelopeLengthForV2(20 * 1024 * 1024));
  assert.equal((await call(api, bigPath, signed(juan, bigPath))).status, 200, 'and after a complete download it is free too');
});

test('a response that does not finish sending in time is cut and releases the slot', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { limits: { largeDownloadBytes: 1024 * 1024, largeDownloadSlots: 1, responseTimeoutMs: 400 } });
  deliver(api, juan, 'g'.repeat(20 * 1024 * 1024));
  const [big] = api.store.list(juan.addrKey, 0, 10).messages;
  const bigPath = messagePath(juan, big!.id);
  const stalled = await stalledDownload(api, bigPath, signed(juan, bigPath));
  assert.equal((await call(api, bigPath, signed(juan, bigPath))).status, 429);
  await new Promise((resolve) => setTimeout(resolve, 600)); // the server cuts off the client that does not read
  assert.equal(await statusOf(api, bigPath, signed(juan, bigPath)), 200);
  stalled.destroy();
});

test('the default large download limit: 4 slots from 1 MiB, and 2 min to send', () => {
  assert.equal(DEFAULT_API_LIMITS.largeDownloadBytes, 1024 * 1024);
  assert.equal(DEFAULT_API_LIMITS.largeDownloadSlots, 4);
  assert.equal(DEFAULT_API_LIMITS.responseTimeoutMs, 120_000);
});

test('past maxConnections open connections, a new one is dropped at once; 512 by default', async () => {
  assert.equal(DEFAULT_API_LIMITS.maxConnections, 512);
  for (const maxConnections of [0, -1, 1.5]) {
    assert.throws(() => createApiServer({ ...({} as ApiDeps), limits: { maxConnections } }), RangeError, String(maxConnections));
  }
  const api = await apiWith([], { limits: { maxConnections: 2 } });
  const idle = async () => {
    const socket = net.connect(api.port, '127.0.0.1');
    socket.on('error', () => {});
    await once(socket, 'connect');
    return socket;
  };
  const held = [await idle(), await idle()];
  await new Promise((resolve) => setTimeout(resolve, 50));
  const third = await idle();
  await once(third, 'close'); // dropped by the server without an answer
  for (const socket of held) socket.destroy();
  await new Promise((resolve) => setTimeout(resolve, 50));
  assert.equal((await call(api, '/v1/time')).status, 200, 'room again once they close');
});

test('a request chained after another on the same connection (pipelining) is neither served nor holds a slot', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { limits: { largeDownloadBytes: 1024 * 1024, largeDownloadSlots: 1, responseTimeoutMs: 200 } });
  deliver(api, juan, 'g'.repeat(2 * 1024 * 1024));
  const [big] = api.store.list(juan.addrKey, 0, 10).messages;
  const bigPath = messagePath(juan, big!.id);
  for (let i = 0; i < 3; i++) {
    const socket = net.connect(api.port, '127.0.0.1');
    socket.on('error', () => {});
    await once(socket, 'connect');
    const request = (path: string, headers: Record<string, string>) =>
      [`GET ${path} HTTP/1.1`, 'Host: 127.0.0.1', ...Object.entries(headers).map(([k, v]) => `${k}: ${v}`), '', ''].join('\r\n');
    const received: Buffer[] = [];
    socket.on('data', (chunk) => received.push(chunk));
    socket.write(request('/v1/time', {}) + request(bigPath, signed(juan, bigPath)));
    await once(socket, 'close');
    const text = Buffer.concat(received).toString('latin1');
    assert.equal(text.match(/^HTTP\/1\.1 /gm)?.length, 1, 'only the first one is answered');
  }
  await new Promise((resolve) => setTimeout(resolve, 300)); // past the deadline of any response
  assert.equal(await statusOf(api, bigPath, signed(juan, bigPath)), 200, 'the slot is still free');
});

const flagsPath = (address: TestAddress, query: string) => `/v1/box/${address.entry.addrKey}/flags?${query}`;

test('parseRoute: read marks, written exactly like this, at most 60 ids and none twice', () => {
  const key = 'ab'.repeat(32);
  const [a, b, c] = ['0a'.repeat(16), '0b'.repeat(16), '0c'.repeat(16)];
  const flags = (query: string) => parseRoute(`/v1/box/${key}/flags?${query}`);
  assert.deepEqual(flags(`read=${a}${b}`), { kind: 'flags', addrKey: key, read: [a, b], unread: [] });
  assert.deepEqual(flags(`unread=${c}`), { kind: 'flags', addrKey: key, read: [], unread: [c] });
  assert.deepEqual(flags(`read=${a}&unread=${b}${c}`), { kind: 'flags', addrKey: key, read: [a], unread: [b, c] });
  const sixty = Array.from({ length: 60 }, (_, i) => i.toString(16).padStart(32, '0'));
  assert.equal(flags(`read=${sixty.slice(0, 30).join('')}&unread=${sixty.slice(30).join('')}`)?.kind, 'flags');
  const notRoutes = [
    `/v1/box/${key}/flags`, `/v1/box/${key}/flags?`, `/v1/box/${key}/flags?read=`, `/v1/box/${key}/flags?read=${a}&unread=`,
    `/v1/box/${key}/flags?unread=${a}&read=${b}`, `/v1/box/${key}/flags?read=${a}&read=${b}`, `/v1/box/${key}/flags?read=${a}0`,
    `/v1/box/${key}/flags?read=${a.toUpperCase()}`, `/v1/box/${key}/flags?read=${a}&x=1`, `/v1/box/${key}/flags/?read=${a}`,
    `/v1/box/${key}/flags?read=${a}${a}`, `/v1/box/${key}/flags?read=${a}&unread=${a}`,
    `/v1/box/${key}/flags?read=${sixty.join('')}${'ff'.repeat(16)}`,
  ];
  for (const url of notRoutes) assert.equal(parseRoute(url), undefined, url);
});

test('POST flags: the owner marks its messages read or unread and the listing then says so; nobody else can', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const api = await apiWith([juan, ana]);
  deliver(api, juan, 'uno');
  deliver(api, juan, 'dos');
  deliver(api, ana, 'de ana');
  const [first, second] = api.store.list(juan.addrKey, 0, 10).messages.map((m) => m.id);
  const [anas] = api.store.list(ana.addrKey, 0, 10).messages.map((m) => m.id);
  const post = (address: TestAddress, path: string, signer = address) =>
    call(api, path, signed(signer, path, { method: 'POST' }), 'POST');

  const path = flagsPath(juan, `read=${first}${anas}&unread=${second}`);
  const saved = await post(juan, path);
  assert.equal(saved.status, 200);
  assert.deepEqual(saved.json(), { status: 'saved' });
  assert.equal(saved.headers['cache-control'], 'no-store');
  const list = (await call(api, listPath(juan), signed(juan, listPath(juan)))).json();
  assert.deepEqual(list.messages.map((m: any) => m.read), [true, false]);
  assert.equal(api.store.list(ana.addrKey, 0, 10).messages[0]!.read, undefined, 'an id of another box is ignored');

  const other = flagsPath(juan, `unread=${first}`);
  assertUnauthorized(await call(api, other, {}, 'POST'), 'unsigned');
  assertUnauthorized(await post(juan, other, ana), 'signed by another address');
  assertUnauthorized(await call(api, other, signed(juan, other), 'POST'), 'the signature names the method');
  assert.equal(api.store.list(juan.addrKey, 0, 10).messages[0]!.read, true, 'none of them changed anything');
  for (const method of ['GET', 'PUT', 'DELETE']) {
    const answer = await call(api, other, signed(juan, other, { method }), method);
    assert.equal(answer.status, 405, method);
    assert.equal(answer.headers.allow, 'POST');
  }
});

test('POST flags counts against the per-address limit', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { limits: { perAddress: { limit: 1, windowMs: 60_000 } } });
  deliver(api, juan, 'uno');
  const [id] = api.store.list(juan.addrKey, 0, 10).messages.map((m) => m.id);
  const path = flagsPath(juan, `read=${id}`);
  assert.equal((await call(api, path, signed(juan, path, { method: 'POST' }), 'POST')).status, 200);
  assert.equal((await call(api, path, signed(juan, path, { method: 'POST' }), 'POST')).status, 429);
});

const deletePath = (address: TestAddress, ids: string) => `/v1/box/${address.entry.addrKey}/delete?ids=${ids}`;

test('parseRoute: deletes, written exactly like this, 1 to 60 ids and none twice', () => {
  const key = 'ab'.repeat(32);
  const [a, b] = ['0a'.repeat(16), '0b'.repeat(16)];
  const remove = (query: string) => parseRoute(`/v1/box/${key}/delete?${query}`);
  assert.deepEqual(remove(`ids=${a}`), { kind: 'delete', addrKey: key, ids: [a] });
  assert.deepEqual(remove(`ids=${a}${b}`), { kind: 'delete', addrKey: key, ids: [a, b] });
  const sixty = Array.from({ length: 60 }, (_, i) => i.toString(16).padStart(32, '0'));
  assert.deepEqual(remove(`ids=${sixty.join('')}`), { kind: 'delete', addrKey: key, ids: sixty });
  assert.ok(`/v1/box/${key}/delete?ids=${sixty.join('')}`.length <= 2048, 'sixty fit in a signed path');
  const notRoutes = [
    `/v1/box/${key}/delete`, `/v1/box/${key}/delete?`, `/v1/box/${key}/delete?ids=`, `/v1/box/${key}/delete?ids=${a}0`,
    `/v1/box/${key}/delete?ids=${a.toUpperCase()}`, `/v1/box/${key}/delete?ids=${a}&ids=${b}`, `/v1/box/${key}/delete?ids=${a}&x=1`,
    `/v1/box/${key}/delete/?ids=${a}`, `/v1/box/${key}/delete?id=${a}`, `/v1/box/${key}/delete?ids=${a}${a}`,
    `/v1/box/${key}/delete?ids=${sixty.join('')}${'ff'.repeat(16)}`, `/v1/box/${key}/delete?read=${a}`,
    `/v1/box/${key}/flags?ids=${a}`, `/v1/box/${key}/messages/${a}/delete`,
  ];
  for (const url of notRoutes) assert.equal(parseRoute(url), undefined, url);
});

test('POST delete: the owner deletes its messages for good, ids of other boxes are ignored; nobody else can', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const api = await apiWith([juan, ana]);
  for (const text of ['uno', 'dos', 'tres']) deliver(api, juan, text);
  deliver(api, ana, 'de ana');
  const [first, second, third] = api.store.list(juan.addrKey, 0, 10).messages.map((m) => m.id);
  const [anas] = api.store.list(ana.addrKey, 0, 10).messages.map((m) => m.id);
  const post = (path: string, signer = juan) => call(api, path, signed(signer, path, { method: 'POST' }), 'POST');

  const path = deletePath(juan, `${third}${anas}${'ff'.repeat(16)}`);
  const deleted = await post(path);
  assert.equal(deleted.status, 200);
  assert.deepEqual(deleted.json(), { status: 'deleted' });
  assert.equal(deleted.headers['cache-control'], 'no-store');
  const list = (await call(api, listPath(juan), signed(juan, listPath(juan)))).json();
  assert.deepEqual(list.messages.map((m: any) => m.id), [first, second]);
  assert.equal(list.next, 2);
  assert.equal(api.store.list(ana.addrKey, 0, 10).messages.length, 1, 'an id of another box is ignored');
  assert.equal((await call(api, messagePath(juan, third!), signed(juan, messagePath(juan, third!)))).status, 404);
  assert.equal((await post(path)).status, 200, 'a repeat after a lost answer is harmless');
  assert.deepEqual(api.store.list(juan.addrKey, 0, 10).messages.map((m) => m.id), [first, second], 'and changes nothing');
  assert.equal(api.store.list(ana.addrKey, 0, 10).messages.length, 1);

  const unknown = mailbox('nadie.conocido');
  const unknownPath = deletePath(unknown, first!);
  assertUnauthorized(await post(unknownPath, unknown), 'a box the index does not know');
  assert.equal(api.store.list(juan.addrKey, 0, 10).messages.length, 2);

  deliver(api, juan, 'cuatro');
  const after = (await call(api, listPath(juan, '?since=3'), signed(juan, listPath(juan, '?since=3')))).json();
  assert.equal(after.messages.length, 1, 'a cursor past the deleted one still lists the next delivery');
  assert.equal(after.next, 4);

  const other = deletePath(juan, first!);
  assertUnauthorized(await call(api, other, {}, 'POST'), 'unsigned');
  assertUnauthorized(await post(other, ana), 'signed by another address');
  assertUnauthorized(await call(api, other, signed(juan, other), 'POST'), 'the signature names the method');
  assert.equal(api.store.list(juan.addrKey, 0, 10).messages.length, 3, 'none of them deleted anything');
  for (const method of ['GET', 'PUT', 'DELETE']) {
    const answer = await call(api, other, signed(juan, other, { method }), method);
    assert.equal(answer.status, 405, method);
    assert.equal(answer.headers.allow, 'POST');
  }
  for (const bad of [deletePath(juan, ''), deletePath(juan, `${first}${first}`), deletePath(juan, 'ff'.repeat(16 * 61))]) {
    assert.equal((await post(bad)).status, 404, 'any other shape is 404');
  }
  assert.equal(api.store.list(juan.addrKey, 0, 10).messages.length, 3);
});

test('POST delete counts against the per-address limit', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { limits: { perAddress: { limit: 1, windowMs: 60_000 } } });
  deliver(api, juan, 'uno');
  deliver(api, juan, 'dos');
  const [a, b] = api.store.list(juan.addrKey, 0, 10).messages.map((m) => m.id);
  const ok = deletePath(juan, a!);
  assert.equal((await call(api, ok, signed(juan, ok, { method: 'POST' }), 'POST')).status, 200);
  const limited = deletePath(juan, b!);
  const answer = await call(api, limited, signed(juan, limited, { method: 'POST' }), 'POST');
  assert.equal(answer.status, 429);
  assert.equal(answer.headers['retry-after'], '60');
  assert.equal(api.store.list(juan.addrKey, 0, 10).messages.length, 1, 'the limited request deleted nothing');
});

/** Sends the head of a request with a body of `length` bytes and its first ones; the rest is up to the test. */
async function halfSent(port: number, length: number): Promise<{ socket: net.Socket; text: () => string; errors: string[]; ended: Promise<number> }> {
  const socket = net.connect({ port, host: '127.0.0.1', allowHalfOpen: true });
  const errors: string[] = [];
  let text = '';
  socket.on('data', (d) => { text += d.toString('latin1'); }).on('error', (e: NodeJS.ErrnoException) => errors.push(e.code ?? e.message));
  const started = Date.now();
  const ended = new Promise<number>((resolve) => { for (const e of ['end', 'close']) socket.once(e, () => resolve(Date.now() - started)); });
  await once(socket, 'connect');
  socket.write(`POST /nowhere HTTP/1.1\r\nHost: ${HOST}\r\nContent-Length: ${length}\r\n\r\n`);
  socket.write(Buffer.alloc(1024));
  await once(socket, 'data');
  return { socket, text: () => text, errors, ended };
}

test('a request refused before its body is all in gets its answer, not a cut connection', async () => {
  const api = await apiWith([]);
  const client = await halfSent(api.port, 4 * 1024);
  for (let i = 0; i < 3; i++) {
    await new Promise((resolve) => setTimeout(resolve, 50));
    client.socket.write(Buffer.alloc(1024));
  }
  await client.ended;
  client.socket.end();
  await once(client.socket, 'close');
  assert.match(client.text(), /^HTTP\/1\.1 404 .*\{"error":"not_found"\}$/s);
  assert.deepEqual(client.errors, []);
});

test('a refused request that never sends the rest of its body does not hold the connection', async () => {
  const api = await apiWith([]);
  const client = await halfSent(api.port, 4 * 1024);
  const took = await client.ended;
  client.socket.destroy();
  assert.ok(took >= 900 && took < 5000, `closed after ${took} ms`);
});
