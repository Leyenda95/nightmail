// The way out (egress.ts), in this process, against a SOCKS5 stub standing in for the core's Tor bridge and a server on
// this machine standing in for the indexer and the node (reached by names that only the "Tor" side resolves). The
// socket audit (socket-audit.ts, installed before egress.ts) records every connection really opened and every DNS
// lookup: none may go off this machine, whatever the code path (the global fetch and WebSocket the wallet SDK uses,
// net.fetch, http.get, net.connect).
import { audit, escaped } from './socket-audit.ts';
import { after, before, beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import dns from 'node:dns';
import http from 'node:http';
import https from 'node:https';
import tcp from 'node:net';
import {
  CONNECT_TIMEOUT_MS, isLoopbackHost, refusedConnections, refusedDnsLookups, routeFor, setRoute, setWithoutTor, trustRootForTests,
  INDEXER_CIRCUIT_MAX_AGE_MS, INDEXER_CIRCUIT_MAX_IDLE_MS, indexerCircuits, isolationKey,
} from '../src/egress.ts';
import { net } from '../src/net.ts';
import { CERT, KEY } from './fixtures/indexer-tls.ts';
import { socksStub, type SocksStub } from './socks-stub.ts';

const PASSWORD = 'b'.repeat(32);
const CIRCUITS = { wallet: 'user-wallet', indexer: 'user-indexer', node: 'user-node', health: 'user-health' };
const INDEXER = 'indexer.nightmail.invalid';

let server: http.Server;
let serverPort = 0;
let tlsServer: https.Server;
let tlsPort = 0;
/** What the far end saw: the Host header, the path, and over TLS the name the client sent (SNI). */
let requests: { host: string | undefined; url: string | undefined; sni?: string | false }[] = [];
let stub: SocksStub;

/** The far end: answers every request with what it saw, and opens WebSockets that say "hello". */
function farEnd<S extends http.Server>(s: S): S {
  const seen = (req: http.IncomingMessage) => {
    const sni = (req.socket as { servername?: string | false }).servername;
    requests.push({ host: req.headers.host, url: req.url, ...(sni === undefined ? {} : { sni }) });
  };
  s.on('request', (req: http.IncomingMessage, res: http.ServerResponse) => {
    seen(req);
    req.resume();
    // No keep-alive: every request opens its own connection, so each one shows how it went out.
    res.setHeader('Connection', 'close');
    req.on('end', () => res.end(JSON.stringify({ host: req.headers.host, url: req.url })));
  });
  s.on('upgrade', (req: http.IncomingMessage, socket: tcp.Socket) => {
    seen(req);
    const accept = createHash('sha1').update(`${req.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
    socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
    socket.write(Buffer.from([0x81, 5, ...Buffer.from('hello')]));
    socket.on('error', () => {});
  });
  return s;
}

const serverSockets = new Set<tcp.Socket>();

/** Listens on this machine; a test that does it clears the audit after (listen looks up its address). */
async function listen(s: http.Server): Promise<number> {
  s.on('connection', (socket: tcp.Socket) => {
    serverSockets.add(socket);
    socket.on('close', () => serverSockets.delete(socket));
  });
  await new Promise<void>((resolve) => s.listen(0, '127.0.0.1', resolve));
  return (s.address() as tcp.AddressInfo).port;
}

before(async () => {
  server = farEnd(http.createServer());
  serverPort = await listen(server);
  // The same far end over TLS, with a certificate for INDEXER that only the TLS test trusts.
  tlsServer = farEnd(https.createServer({ cert: CERT, key: KEY }));
  tlsServer.on('tlsClientError', () => {});
  tlsPort = await listen(tlsServer);
  // "Tor": every name it is asked for is this machine's far end (port 443: the TLS one).
  stub = await socksStub(PASSWORD, (_host, port) => ({ host: '127.0.0.1', port: port === 443 ? tlsPort : serverPort }));
});

after(async () => {
  setRoute(null, false);
  await stub.close();
  // Upgraded (WebSocket) and TLS sockets are not the HTTP server's to close.
  for (const socket of serverSockets) socket.destroy();
  for (const s of [server, tlsServer]) {
    s.closeAllConnections();
    await new Promise((resolve) => s.close(resolve));
  }
});

beforeEach(() => {
  requests = [];
  stub.hits.length = 0;
  stub.ready = true;
  audit.connects.length = 0;
  audit.lookups.length = 0;
  setRoute({ port: stub.port, password: PASSWORD, circuits: CIRCUITS }, false);
});

/** Nothing went off this machine and nothing was looked up in this machine's DNS. */
function nothingEscaped() {
  assert.deepEqual(escaped(), [], 'no connection off this machine');
  assert.deepEqual(audit.lookups, [], 'no name looked up in this machine\'s DNS');
}

const fails = (p: Promise<unknown>) => p.then(() => assert.fail('it should not get out'), (e: Error) => e);

/** A WebSocket through the global WebSocket (the wallet SDK's): resolves with its first message. */
function firstMessage(url: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    ws.onmessage = (event) => {
      resolve(String(event.data));
      ws.close();
    };
    ws.onerror = () => reject(new Error('websocket failed'));
  });
}

test('this machine is a literal 127.0.0.0/8 or ::1 address, never a name', () => {
  for (const host of ['127.0.0.1', '127.1.2.3', '::1', '[::1]', '0:0:0:0:0:0:0:1']) assert.ok(isLoopbackHost(host), host);
  for (const host of ['localhost', 'localhost.', '128.0.0.1', '10.0.0.1', '::ffff:127.0.0.1', '::2', 'indexer.invalid', '']) {
    assert.ok(!isLoopbackHost(host), host);
  }
  assert.ok(CONNECT_TIMEOUT_MS >= 60_000, 'a first circuit to an onion service can take ~20 s');
});

test('the wallet SDK\'s global fetch and WebSocket go through Tor on the wallet\'s circuit, by name', async () => {
  const res = await fetch(`http://${INDEXER}/api/v4/graphql`, { method: 'POST', body: '{}' });
  assert.deepEqual(await res.json(), { host: INDEXER, url: '/api/v4/graphql' });
  assert.equal(await firstMessage(`ws://${INDEXER}/api/v4/graphql/ws`), 'hello');
  assert.ok(stub.hits.length >= 2);
  for (const hit of stub.hits) assert.deepEqual(hit, { user: CIRCUITS.wallet, atyp: 3, host: INDEXER, port: 80 });
  nothingEscaped();
});

test('the reads of the registry do not share one circuit: one per proof or checkpoint, and the rest replaced often', async () => {
  const users = async (run: () => Promise<unknown>) => {
    stub.hits.length = 0;
    await run();
    return stub.hits.map((h) => h.user);
  };
  const read = async (circuit: Parameters<typeof net.fetch>[3]) => (await net.fetch('indexer', `http://${INDEXER}/q`, {}, circuit)).text();
  // One operation's own circuit: under the profile's indexer key, never the same twice.
  const [one, two] = [indexerCircuits.once('prove'), indexerCircuits.once('prove')];
  const seen = await users(async () => { await read(one); await read(one); await read(two); });
  assert.equal(seen[0], seen[1], 'the requests of one operation share its circuit');
  assert.notEqual(seen[0], seen[2], 'another operation, another circuit');
  for (const user of seen) assert.match(user, new RegExp(`^${CIRCUITS.indexer}\\.prove-[0-9a-f]{24}$`));
  one.close();
  two.close();
  // The shared circuit of a use: kept while young and in use, apart from the other uses and from the plain key.
  const t0 = 1_000_000;
  const registry = indexerCircuits.shared('registry', t0);
  assert.equal(indexerCircuits.shared('registry', t0 + INDEXER_CIRCUIT_MAX_IDLE_MS), registry);
  assert.notEqual(indexerCircuits.shared('bonos', t0).own, registry.own);
  assert.notEqual(isolationKey(CIRCUITS.indexer, registry.own), CIRCUITS.indexer);
  // Replaced after a pause, when old (however busy), and when a proof of an address starts or ends.
  const lastUse = t0 + INDEXER_CIRCUIT_MAX_IDLE_MS;
  const afterPause = indexerCircuits.shared('registry', lastUse + INDEXER_CIRCUIT_MAX_IDLE_MS + 1);
  assert.notEqual(afterPause.own, registry.own);
  let [held, now] = [afterPause, lastUse + INDEXER_CIRCUIT_MAX_IDLE_MS + 1];
  const born = now;
  while (now + 60_000 - born <= INDEXER_CIRCUIT_MAX_AGE_MS) {
    now += 60_000;
    assert.equal(indexerCircuits.shared('registry', now), held, 'in use and young: kept');
  }
  held = indexerCircuits.shared('registry', now + 60_000);
  assert.notEqual(held.own, afterPause.own, 'too old');
  indexerCircuits.retire();
  assert.notEqual(indexerCircuits.shared('registry', now + 60_000).own, held.own, 'retired');
  indexerCircuits.retire();
  nothingEscaped();
});

test('net.fetch takes the circuit of each kind of traffic; the proof server is reached directly and only here', async () => {
  await (await net.fetch('indexer', `http://${INDEXER}/a`)).text();
  await (await net.fetch('node', 'http://node.nightmail.invalid:9944/')).text();
  await (await net.fetch('indexer', `http://${INDEXER}/ping`, {}, 'health')).text();
  assert.deepEqual(stub.hits.map((h) => [h.user, h.host, h.port]), [
    [CIRCUITS.indexer, INDEXER, 80], [CIRCUITS.node, 'node.nightmail.invalid', 9944], [CIRCUITS.health, INDEXER, 80],
  ]);
  // The proof server: straight to this machine, never through the bridge.
  stub.hits.length = 0;
  assert.equal((await net.fetch('prover', `http://127.0.0.1:${serverPort}/version`)).status, 200);
  assert.deepEqual(stub.hits, [], 'the prover never goes through Tor');
  // A prover address off this machine never leaves (initialize already refuses it; this is the dispatcher itself).
  await fails(net.fetch('prover', `http://${INDEXER}/prove`));
  assert.deepEqual(stub.hits, []);
  nothingEscaped();
});

test('this machine is reached directly, Tor or not (the local test network)', async () => {
  setRoute(null, false);
  const res = await net.fetch('indexer', `http://127.0.0.1:${serverPort}/local`);
  assert.equal(res.status, 200);
  await res.text();
  assert.deepEqual(stub.hits, []);
  nothingEscaped();
});

test('while Tor is not ready, nothing gets out: the bridge refuses and there is no direct fallback', async () => {
  stub.ready = false;
  const before = requests.length;
  await fails(fetch(`http://${INDEXER}/x`));
  await fails(net.fetch('node', 'http://node.nightmail.invalid/'));
  assert.equal(requests.length, before, 'the far end heard nothing');
  assert.equal(stub.hits.length, 2, 'both asked the bridge, nothing else');
  nothingEscaped();
});

test('without the bridge (Tor could not start) nothing gets out', async () => {
  setRoute(null, false);
  assert.equal(routeFor(INDEXER), 'none');
  await fails(fetch(`http://${INDEXER}/x`));
  await fails(net.fetch('indexer', `http://localhost:${serverPort}/x`));
  assert.equal(stub.hits.length, 0);
  assert.equal(requests.length, 0);
  nothingEscaped();
});

test('a library opening its own sockets (http.get, net.connect) is refused off this machine and logged', async () => {
  const refused = refusedConnections();
  const error = await new Promise<Error>((resolve) => http.get(`http://${INDEXER}/legacy`, () => resolve(new Error('answered'))).on('error', resolve));
  assert.equal(error.message, 'Direct connection refused');
  const raw = await new Promise<Error>((resolve) => tcp.connect(443, 'example.invalid').on('error', resolve).on('connect', () => resolve(new Error('connected'))));
  assert.equal(raw.message, 'Direct connection refused');
  // `localhost` is a name (hosts file, DNS): it does not count as this machine either.
  const local = await new Promise<Error>((resolve) => tcp.connect(serverPort, 'localhost').on('error', resolve).on('connect', () => resolve(new Error('connected'))));
  assert.equal(local.message, 'Direct connection refused');
  assert.equal(refusedConnections(), refused + 3);
  assert.equal(stub.hits.length, 0);
  nothingEscaped();
});

test('the user\'s choice to go without Tor goes straight out, and once Tor is back nothing stays on a direct connection', async () => {
  setWithoutTor(true);
  assert.equal(routeFor('localhost'), 'direct');
  // `localhost` stands for a server off this machine: by the user's choice it is reached directly (the OS resolves it).
  const url = `http://localhost:${serverPort}/direct`;
  await (await net.fetch('indexer', url)).text();
  const ws = new WebSocket(`ws://localhost:${serverPort}/ws`);
  const closed = new Promise<void>((resolve) => { ws.onclose = () => resolve(); });
  await new Promise<void>((resolve) => { ws.onmessage = () => resolve(); });
  assert.equal(stub.hits.length, 0, 'not through the bridge');
  assert.ok(audit.connects.some((c) => c.host === 'localhost'), 'went out directly');
  // Tor is ready: the open WebSocket (direct) is closed, and the same requests go through Tor.
  setWithoutTor(false);
  await closed;
  await (await net.fetch('indexer', url)).text();
  assert.deepEqual(stub.hits.map((h) => [h.user, h.host]), [[CIRCUITS.indexer, 'localhost']]);
});

test('a wrong password at the bridge gets nothing out', async () => {
  setRoute({ port: stub.port, password: 'c'.repeat(32), circuits: CIRCUITS }, false);
  const before = requests.length;
  await fails(fetch(`http://${INDEXER}/x`));
  assert.equal(requests.length, before);
  nothingEscaped();
});

test('a bridge that answers the password step in another protocol version gets nothing out', async () => {
  // Accepts any method and "accepts" the password with version 5 instead of 1 (RFC 1929): not a bridge to trust.
  const odd = tcp.createServer((client) => {
    let step = 0;
    client.on('error', () => {});
    client.on('data', () => client.write(Buffer.from(step++ === 0 ? [5, 2] : [5, 0])));
  });
  const port = await listen(odd as unknown as http.Server);
  audit.lookups.length = 0;
  try {
    setRoute({ port, password: PASSWORD, circuits: CIRCUITS }, false);
    const error = await fails(net.fetch('indexer', `http://${INDEXER}/x`));
    assert.match(String((error as Error & { cause?: Error }).cause?.message ?? error.message), /refused the password/);
    assert.equal(requests.length, 0);
    nothingEscaped();
  } finally {
    await new Promise((resolve) => odd.close(resolve));
  }
});

test('TLS goes end to end through the bridge: the real host\'s name (SNI) and certificate, HTTPS and WSS', async () => {
  trustRootForTests(CERT);
  try {
    assert.deepEqual(await (await fetch(`https://${INDEXER}/tls`)).json(), { host: INDEXER, url: '/tls' });
    assert.equal(await firstMessage(`wss://${INDEXER}/tls/ws`), 'hello');
    await (await net.fetch('indexer', `https://${INDEXER}/tls/indexer`)).text();
    assert.deepEqual(requests.map((r) => [r.url, r.sni]), [['/tls', INDEXER], ['/tls/ws', INDEXER], ['/tls/indexer', INDEXER]]);
    assert.deepEqual(stub.hits.map((h) => [h.user, h.atyp, h.host, h.port]), [
      [CIRCUITS.wallet, 3, INDEXER, 443], [CIRCUITS.wallet, 3, INDEXER, 443], [CIRCUITS.indexer, 3, INDEXER, 443],
    ]);
    // A certificate for another name: refused, the far end hears no request.
    const wrongName = await fails(net.fetch('node', 'https://node.nightmail.invalid/')) as Error & { cause?: { code?: string } };
    assert.equal(wrongName.cause?.code, 'ERR_TLS_CERT_ALTNAME_INVALID');
    await fails(firstMessage('wss://node.nightmail.invalid/ws'));
  } finally {
    trustRootForTests(null);
  }
  // A certificate no trusted root signed: refused too.
  const untrusted = await fails(fetch(`https://${INDEXER}/untrusted`)) as Error & { cause?: { code?: string } };
  assert.equal(untrusted.cause?.code, 'DEPTH_ZERO_SELF_SIGNED_CERT');
  await fails(firstMessage(`wss://${INDEXER}/untrusted/ws`));
  assert.equal(requests.length, 3, 'no request got past a bad certificate');
  nothingEscaped();
});

/** The error a callback-style DNS call ends with. */
const callbackError = (call: (done: (e: NodeJS.ErrnoException | null) => void) => void) =>
  new Promise<NodeJS.ErrnoException | null>((resolve) => call((e) => resolve(e)));

test('this machine\'s DNS is not asked while Tor is the way: lookup, resolve*, reverse, any Resolver', async () => {
  const refused = refusedDnsLookups();
  const errors = [
    await callbackError((done) => dns.lookup('example.invalid', done)),
    await callbackError((done) => dns.resolveMx('example.invalid', done)),
    await callbackError((done) => dns.reverse('192.0.2.1', done)),
    await callbackError((done) => new dns.Resolver().resolve4('example.invalid', done)),
    await dns.promises.lookup('example.invalid').then(() => null, (e: NodeJS.ErrnoException) => e),
    await dns.promises.resolveTxt('example.invalid').then(() => null, (e: NodeJS.ErrnoException) => e),
    await new dns.promises.Resolver().resolve6('example.invalid').then(() => null, (e: NodeJS.ErrnoException) => e),
  ];
  for (const error of errors) assert.equal(error?.code, 'EREFUSED');
  // Without the bridge too.
  setRoute(null, false);
  assert.equal((await callbackError((done) => dns.lookup('localhost', done)))?.code, 'EREFUSED');
  assert.equal(refusedDnsLookups(), refused + errors.length + 1);
  // An address literal asks nobody: allowed (net.connect to 127.0.0.1 goes through lookup).
  assert.equal((await dns.promises.lookup('127.0.0.1')).address, '127.0.0.1');
  assert.deepEqual(audit.lookups, ['127.0.0.1'], 'only the literal reached the resolver');
  assert.deepEqual(escaped(), []);
});

test('by the user\'s choice to go without Tor, this machine\'s DNS answers again', async () => {
  setWithoutTor(true);
  assert.ok((await dns.promises.lookup('localhost')).address);
  assert.deepEqual(audit.lookups, ['localhost']);
  setWithoutTor(false);
  assert.equal((await dns.promises.lookup('localhost').then(() => null, (e: NodeJS.ErrnoException) => e))?.code, 'EREFUSED');
});
