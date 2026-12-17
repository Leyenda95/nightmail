// The addresses' X-Wing public keys: the store (registry/kem-keys.ts) and its routes (api/kem.ts).
import { afterEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import http from 'node:http';
import net from 'node:net';
import type { AddressInfo } from 'node:net';
import { fromHex, kemKeyHash, MemoryNonceStore, toHex } from '@nightmail/core-ts';
import { ResolutionIndex } from '@nightmail/midnight';
import { DEFAULT_KEM_LIMITS, Kem, type KemLimits, parseKemRoute } from '../src/api/kem.ts';
import { createApiServer } from '../src/api/mailbox-api.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { GROUP_ENTRY_BYTES, GROUP_HEADER_BYTES, KemKeys, MAX_GROUP, MIN_GROUP, prefixOf } from '../src/registry/kem-keys.ts';
import { type Database, MEMORY, openDatabase } from '../src/storage/db.ts';
import { alias, kemKeysOf, mailbox, type TestAddress } from './mail-fixtures.ts';
import { capturingLogger } from './smtp-helpers.ts';

type Api = { port: number; db: Database; keys: KemKeys; index: ResolutionIndex; logs: string[]; clock: { ms: number }; close(): Promise<void> };
type Answer = { status: number; headers: http.IncomingHttpHeaders; body: Buffer };

const open: Api[] = [];
afterEach(async () => {
  for (const api of open.splice(0)) await api.close();
});

async function apiWith(addresses: TestAddress[], options: { withKey?: TestAddress[]; limits?: Partial<KemLimits>; kem?: boolean } = {}): Promise<Api> {
  const db = openDatabase(MEMORY);
  const index = new ResolutionIndex();
  index.addBlock(1, addresses.map((a) => a.entry));
  const directory = new AddressDirectory(index);
  const logs: string[] = [];
  const log = capturingLogger(logs);
  const clock = { ms: 1_794_873_600_000 };
  const now = () => clock.ms;
  const keys = kemKeysOf(db, options.withKey ?? []);
  const server = createApiServer({
    hosts: () => ['mail.nightmail.test'], directory, store: new MailboxStore(db), nonceStore: new MemoryNonceStore(0), log, now,
    ...(options.kem !== false && { kem: new Kem({ keys, directory, log, now, ...(options.limits && { limits: options.limits }) }) }),
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const api: Api = {
    port: (server.address() as AddressInfo).port, db, keys, index, logs, clock,
    close: () => new Promise<void>((resolve) => { server.closeAllConnections(); server.close(() => resolve()); }),
  };
  open.push(api);
  return api;
}

function ask(api: Api, method: string, path: string, body?: Uint8Array, headers: Record<string, string> = {}): Promise<Answer> {
  return new Promise((resolve, reject) => {
    const all = { ...(body && { 'content-type': 'application/octet-stream', 'content-length': String(body.length) }), ...headers };
    const req = http.request({ host: '127.0.0.1', port: api.port, path, method, headers: all, agent: false }, (res) => {
      const chunks: Buffer[] = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => resolve({ status: res.statusCode!, headers: res.headers, body: Buffer.concat(chunks) }));
    });
    req.on('error', reject);
    req.end(body);
  });
}

const upload = (api: Api, address: TestAddress, key: Uint8Array = address.kemKey) => ask(api, 'POST', `/v1/kem/${address.entry.addrKey}`, key);
const saying = (answer: Answer) => [answer.status, JSON.parse(answer.body.toString())];
const group = (api: Api, bits: number, prefix: string) => ask(api, 'GET', `/v1/kem?bits=${bits}&prefix=${prefix}`);
const stored = (api: Api) => (api.db.prepare('SELECT count(*) AS n FROM kem_key').get() as { n: number }).n;

/** What the app does with an answer: address → key. */
function parse(body: Buffer): Map<string, string> {
  assert.equal(body.subarray(0, 4).toString('latin1'), 'NMK1');
  const count = body.readUInt32BE(4);
  assert.equal(body.length, 8 + count * (32 + 1216));
  const out = new Map<string, string>();
  for (let i = 0; i < count; i++) {
    const at = 8 + i * 1248;
    out.set(body.subarray(at, at + 32).toString('hex'), body.subarray(at + 32, at + 1248).toString('hex'));
  }
  assert.equal(out.size, count);
  assert.deepEqual([...out.keys()], [...out.keys()].sort(), 'by address');
  return out;
}

const keysOf = (addresses: TestAddress[]) => new Map([...addresses].sort((a, b) => (a.entry.addrKey < b.entry.addrKey ? -1 : 1)).map((a) => [a.entry.addrKey, toHex(a.kemKey)]));

/** An address whose addrKey starts with those bits ('0' and '1'). */
function under(bits: string): TestAddress {
  const key = new Uint8Array(randomBytes(32));
  [...bits].forEach((bit, i) => {
    const mask = 0x80 >> (i % 8);
    key[i >> 3] = bit === '1' ? key[i >> 3]! | mask : key[i >> 3]! & ~mask;
  });
  return alias(key);
}
/** Those bits as the route wants them. */
function prefixHex(bits: string): string {
  const padded = bits.padEnd(Math.ceil(bits.length / 8) * 8, '0');
  return (padded.match(/.{8}/g) ?? []).map((byte) => parseInt(byte, 2).toString(16).padStart(2, '0')).join('');
}
const bitsOf = (address: TestAddress) => [...address.addrKey].map((byte) => byte.toString(2).padStart(8, '0')).join('');

/** The app's rule: the longest prefix of the address with at least 50 addresses of the registry. */
function rightPrefix(target: TestAddress, registry: TestAddress[]): string {
  const all = registry.map(bitsOf);
  let bits = bitsOf(target);
  while (bits.length > 0 && all.filter((other) => other.startsWith(bits)).length < MIN_GROUP) bits = bits.slice(0, -1);
  return bits;
}

/** Puts rows straight in the table: only their number and place matter. */
function fill(db: Database, prefixes: string[]): void {
  const insert = db.prepare('INSERT INTO kem_key (addr_key, public_key) VALUES (?, ?)');
  for (const bits of prefixes) insert.run(under(bits).addrKey, randomBytes(1216));
}

test('upload: the key whose hash the registry holds is kept; again, the same answer and nothing written', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan]);
  const first = await upload(api, juan);
  assert.deepEqual(saying(first), [200, { status: 'stored' }]);
  assert.equal(first.headers['cache-control'], 'no-store');
  const changes = () => (api.db.prepare('SELECT total_changes() AS n').get() as { n: number }).n;
  const before = changes();
  assert.deepEqual(saying(await upload(api, juan)), [200, { status: 'stored' }]);
  assert.equal(changes(), before);
  assert.deepEqual(parse((await group(api, 0, '')).body), keysOf([juan]));
});

test('upload: a key that is not the registry\'s is 409, before and after the right one, which stays', async () => {
  const juan = mailbox('juan.perez');
  const ana = mailbox('ana.garcia');
  const api = await apiWith([juan, ana], { limits: { mismatches: { limit: 2, windowMs: 60_000 } } });
  const touched = Uint8Array.from(juan.kemKey);
  touched[1215]! ^= 1;
  assert.deepEqual(saying(await upload(api, juan, ana.kemKey)), [409, { error: 'key_mismatch' }]);
  assert.equal(stored(api), 0);
  assert.equal((await upload(api, juan)).status, 200);
  assert.equal((await upload(api, juan, touched)).status, 409);
  // Past the alarm's cap nothing is refused: made-up keys cannot keep the right ones out.
  assert.equal((await upload(api, juan, touched)).status, 409);
  assert.equal((await upload(api, ana)).status, 200);
  assert.deepEqual(parse((await group(api, 0, '')).body), keysOf([juan, ana]));
  assert.deepEqual(api.logs, ['warn limits: global cap reached, kem-mismatches (2 per minute)']);
});

test('upload: an address the server does not know yet is 404 unknown_address with Retry-After, told apart from a missing route, and good once it is known', async () => {
  const nueva = mailbox('recien.creada');
  const api = await apiWith([]);
  const answer = await upload(api, nueva);
  assert.deepEqual([...saying(answer), answer.headers['retry-after']], [404, { error: 'unknown_address' }, '15']);
  assert.equal(stored(api), 0);
  api.index.addBlock(2, [nueva.entry]);
  assert.equal((await upload(api, nueva)).status, 200);
  const without = await apiWith([nueva], { kem: false });
  assert.deepEqual(saying(await upload(without, nueva)), [404, { error: 'not_found' }]);
});

test('upload: a key the registry names but nothing can be sealed to is 400 key_unusable', async () => {
  const bad = new Uint8Array(randomBytes(1216));
  bad.fill(0xff, 0, 1184); // ML-KEM coefficients over q
  const weak = Uint8Array.from(mailbox('otra').kemKey);
  weak.fill(0, 1184); // low-order X25519 half
  for (const key of [bad, weak]) {
    const address = mailbox('clave.mala', { encPk: toHex(kemKeyHash(key)) });
    const api = await apiWith([address]);
    assert.deepEqual(saying(await upload(api, address, key)), [400, { error: 'key_unusable' }]);
    assert.equal(stored(api), 0);
  }
});

test('upload: any other length, type or framing is 400; a body that does not come is cut; only POST', async () => {
  const juan = mailbox('juan.perez');
  const api = await apiWith([juan], { limits: { bodyTimeoutMs: 100 } });
  const path = `/v1/kem/${juan.entry.addrKey}`;
  for (const body of [juan.kemKey.subarray(1), Buffer.concat([juan.kemKey, Buffer.of(0)]), new Uint8Array(0)]) {
    assert.deepEqual(saying(await ask(api, 'POST', path, body)), [400, { error: 'bad_request' }]);
  }
  assert.equal((await ask(api, 'POST', path, juan.kemKey, { 'content-type': 'text/plain' })).status, 400);
  const get = await ask(api, 'GET', path);
  assert.deepEqual([get.status, get.headers.allow], [405, 'POST'], 'one address\'s key is never read alone');
  const post = await ask(api, 'POST', '/v1/kem?bits=0&prefix=');
  assert.deepEqual([post.status, post.headers.allow], [405, 'GET']);
  const socket = net.connect(api.port, '127.0.0.1');
  socket.write(`POST ${path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/octet-stream\r\nContent-Length: 1216\r\n\r\nabc`);
  await new Promise<void>((resolve) => socket.on('error', () => {}).on('close', () => resolve()));
  assert.equal(stored(api), 0);
});

test('a stored key that is not the registry\'s (a damaged file) is never used to seal, and the right one takes its place', () => {
  const juan = mailbox('juan.perez');
  const keys = kemKeysOf(openDatabase(MEMORY), []);
  const entry = { addrKey: juan.addrKey, encPk: fromHex(juan.entry.encPk), authPk: fromHex(juan.entry.authPk) };
  assert.equal(keys.keyOf(entry), undefined);
  assert.equal(keys.put(entry, juan.kemKey), 'stored');
  assert.deepEqual(Buffer.from(keys.keyOf(entry)!), Buffer.from(juan.kemKey));
  const other = { ...entry, encPk: new Uint8Array(32) };
  assert.equal(keys.keyOf(other), undefined);
  const ana = mailbox('ana.garcia');
  assert.equal(keys.put({ ...entry, encPk: fromHex(ana.entry.encPk) }, ana.kemKey), 'stored');
  assert.equal(keys.keyOf(entry), undefined);
});

test('groups: the empty prefix gives them all, an exact one its own, down to one address; one with none an empty answer', async () => {
  const some = ['0', '00', '0101', '0101', '10110011 1', '10110011 0', '10110011 01', '11'].map((bits) => under(bits.replace(' ', '')));
  const missing = under('0101'); // registered, its key not uploaded: just absent
  const api = await apiWith([...some, missing], { withKey: some });
  const expect = async (bits: string) => {
    const answer = await group(api, bits.length, prefixHex(bits));
    assert.deepEqual([answer.status, answer.headers['content-type'], answer.headers['connection']], [200, 'application/octet-stream', 'close']);
    assert.deepEqual(parse(answer.body), keysOf(some.filter((a) => bitsOf(a).startsWith(bits))), `prefix ${bits}`);
    return parse(answer.body).size;
  };
  assert.equal(await expect(''), 8);
  for (const bits of ['0', '1', '01', '0101', '10110011', '101100111', '101100110', '1011001101']) await expect(bits);
  for (const address of some) assert.equal(await expect(bitsOf(address)), 1);
  assert.equal(await expect(bitsOf(missing)), 0);
  const empty = await group(api, 256, 'ff'.repeat(32));
  assert.deepEqual(empty.body, Buffer.from('4e4d4b3100000000', 'hex'));
  assert.deepEqual(api.logs, [], 'nothing of what was asked, not even in debug');
});

test('groups: a prefix not written the one way is refused', async () => {
  const api = await apiWith([]);
  for (const [bits, prefix] of [[1, ''], [0, '00'], [8, 'abc'], [8, 'abcd'], [9, 'ab'], [9, 'ab40'], [7, 'ab'], [257, 'ab'.repeat(32)], [12, 'abc']] as const) {
    assert.deepEqual(saying(await group(api, bits, prefix)), [400, { error: 'bad_request' }], `${bits} ${prefix}`);
  }
  assert.equal((await group(api, 9, 'ab80')).status, 200);
  for (const path of ['/v1/kem', '/v1/kem?bits=8&prefix=AB', '/v1/kem?bits=08&prefix=ab', '/v1/kem?prefix=ab&bits=8', '/v1/kem?bits=8&prefix=ab&x=1', `/v1/kem/${'A'.repeat(64)}`]) {
    assert.equal(parseKemRoute(path), undefined, path);
    assert.equal((await ask(api, 'GET', path)).status, 404);
  }
});

test('groups: one too wide is 413, and its halves are served', async () => {
  const api = await apiWith([]);
  fill(api.db, [...Array<string>(MAX_GROUP).fill('0'), ...Array<string>(MAX_GROUP).fill('1')]);
  const refused = await group(api, 0, '');
  assert.deepEqual(saying(refused), [413, { error: 'group_too_large' }]);
  for (const half of ['0', '1']) assert.equal(parse((await group(api, 1, prefixHex(half))).body).size, MAX_GROUP);
});

test('groups: the prefix the app works out is always served, in registries of any size and with addresses piled up on purpose', async () => {
  const sizes = [0, 1, MIN_GROUP - 1, MIN_GROUP, MIN_GROUP + 1, 600];
  for (const size of sizes) {
    const registry = Array.from({ length: size }, () => under(''));
    const api = await apiWith([], { withKey: registry, limits: { reads: { limit: 10_000, windowMs: 60_000 } } });
    for (const target of registry.filter((_, i) => i % 29 === 0)) {
      const bits = rightPrefix(target, registry);
      const answer = await group(api, bits.length, prefixHex(bits));
      assert.equal(answer.status, 200);
      const got = parse(answer.body);
      assert.equal(got.get(target.entry.addrKey), toHex(target.kemKey));
      assert.ok(got.size >= Math.min(size, MIN_GROUP), `${got.size} of ${size}`);
    }
  }
  // 1000 addresses registered under 0000000 leave 0000001 with 3: the right prefix of those three holds them all.
  const api = await apiWith([], { limits: { largeGroupSlots: 1 } });
  fill(api.db, [...Array<string>(1000).fill('0000000'), ...Array<string>(3).fill('0000001'), ...Array<string>(300).fill('1')]);
  assert.equal(parse((await group(api, 6, '00')).body).size, 1003);
  assert.equal((await group(api, 7, '00')).status, 413, 'inside the pile nobody needs it whole');
  assert.equal(parse((await group(api, 6, '00')).body).size, 1003, 'the slot of a large group is given back');
});

test('groups: a cap from everyone, with the operator\'s alarm', async () => {
  const api = await apiWith([], { limits: { reads: { limit: 2, windowMs: 60_000 } } });
  for (let i = 0; i < 2; i++) assert.equal((await group(api, 0, '')).status, 200);
  const over = await group(api, 0, '');
  assert.deepEqual([...saying(over), over.headers['retry-after']], [429, { error: 'rate_limited' }, '60']);
  assert.deepEqual(api.logs, ['warn limits: global cap reached, kem-reads (2 per minute)']);
  api.clock.ms += 60_000;
  assert.equal((await group(api, 0, '')).status, 200);
  assert.ok(MAX_GROUP * GROUP_ENTRY_BYTES + GROUP_HEADER_BYTES < 320 * 1024 && DEFAULT_KEM_LIMITS.largeGroupSlots > 0);
});

test('prefixOf: whole bytes, nothing in the bits left over', () => {
  assert.ok(prefixOf(0, new Uint8Array(0)) && prefixOf(256, new Uint8Array(32).fill(255)) && prefixOf(3, Uint8Array.of(0xe0)));
  for (const [bits, bytes] of [[-1, []], [1.5, [0]], [3, [0xf0]], [3, []], [257, Array(33).fill(0)]] as [number, number[]][]) assert.equal(prefixOf(bits, Uint8Array.from(bytes)), undefined);
});
