// End to end without a devnet: the whole server (sync against a fake chain, real SMTP, on-disk mailboxes
// and the real API), demo-mailer as the client and an "app" that signs and decrypts.
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { generateKeyPairSync, randomBytes, sign } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { simpleParser } from 'mailparser';
import { canonicalHost, encodeAuthHeaders, type MailboxRequest, signRequest } from '@nightmail/core-ts';
import type { RegistryAddress, RegistryAt } from '@nightmail/midnight';
import { run } from '../../../tools/demo-mailer/src/run.ts';
import { makeKey, order } from '../../../tools/detour.ts';
import { BOX_RECORD_BYTES } from '../src/boxes/format.ts';
import { boxNewsTag, NEWS_ENTRY_BYTES, NEWS_HEADER_BYTES } from '../src/boxes/news.ts';
import { DEFAULT_STAMP_VERIFIER, STAMP_DEPLOY_FILE } from '../src/config.ts';
import { pieceName } from '../src/boxes/parcels.ts';
import { PACK_OP_WINDOW_S, packOpMessage } from '../src/boxes/packs.ts';
import { type ChainAccess, packFile, parcelFile, type RunningMailServer, startMailServer } from '../src/mail-server.ts';
import { detourFile, NOTICE_BYTES } from '../src/mailbox/detour.ts';
import type { ActionNotice } from '../src/registry/sync.ts';
import { RegistryStore, WrongContract } from '../src/registry/store.ts';
import { DatabaseInUse, openDatabase, snapshotFile } from '../src/storage/db.ts';
import { alias, blockHashOf as hashOf, mailbox, openedBy, registryAt, sealTo, type TestAddress } from './mail-fixtures.ts';
import { capturingLogger } from './smtp-helpers.ts';

const REGISTRY = '0a'.repeat(32);
const API_URL = 'https://mail.nightmail.test';
const DOMAIN = 'nightmail.local';

/** A fake chain that accepts new blocks with addresses while the server runs. */
function fakeChain() {
  const blocks = new Map<number, RegistryAddress[]>();
  const notices: ActionNotice[] = [];
  const waiting = new Set<() => void>();
  let head = 10;
  const stateAt = (height: number): RegistryAt =>
    registryAt(height, [...blocks].filter(([h]) => h <= height).flatMap(([, entries]) => entries));
  const chain: ChainAccess = {
    fetchAt: async (height) => stateAt(height ?? head),
    source: async function* (fromHeight, signal) {
      let sent = 0;
      while (!signal.aborted) {
        for (; sent < notices.length; sent++) if (notices[sent]!.height >= fromHeight) yield notices[sent]!;
        await new Promise<void>((resolve) => {
          waiting.add(resolve);
          signal.addEventListener('abort', () => resolve(), { once: true });
        });
      }
    },
  };
  return {
    chain,
    /** A new block containing those addresses (via the `entryPoint` action). */
    addBlock(entries: TestAddress[], entryPoint = 'createAlias'): number {
      head += 1;
      blocks.set(head, entries.map((e) => e.entry));
      notices.push({ height: head, hash: hashOf(head), entryPoint });
      for (const wake of waiting) wake();
      waiting.clear();
      return head;
    },
  };
}

const dir = mkdtempSync(path.join(tmpdir(), 'nightmail-e2e-'));
const databaseFile = path.join(dir, 'server', `${REGISTRY}.sqlite`);
const juan = mailbox('juan.perez');
const nube = alias();
const net = fakeChain();
const logs: string[] = [];
let server: RunningMailServer;

const options = () => ({
  registryAddress: REGISTRY, mailDomain: DOMAIN, listenHost: '127.0.0.1', smtpPort: 0, apiPort: 0, apiBaseUrl: API_URL,
  databaseFile, chain: net.chain, log: capturingLogger(logs), syncBackoff: { initialMs: 5, maxMs: 20, giveUpMs: 3_600_000 },
});

/** What the owner's app does after creating the address. */
async function uploadKey(to: RunningMailServer, address: TestAddress): Promise<void> {
  const answer = await fetch(`http://127.0.0.1:${to.apiPort}/v1/kem/${address.entry.addrKey}`, {
    method: 'POST', headers: { 'content-type': 'application/octet-stream' }, body: new Uint8Array(address.kemKey),
  });
  assert.deepEqual([answer.status, await answer.json()], [200, { status: 'stored' }]);
}

before(async () => {
  net.addBlock([juan], 'registerMailbox');
  net.addBlock([nube]);
  server = await startMailServer(options());
  await uploadKey(server, juan);
  await uploadKey(server, nube);
});
after(async () => {
  await server?.close();
  rmSync(dir, { recursive: true, force: true });
});

const mail = (...args: string[]) => {
  const out: string[] = [];
  return run(['--port', String(server.smtpPort), ...args], (line) => out.push(line)).then((code) => ({ code, out }));
};

/** What the app does: ask the server for the time, then sign with it and the address key. */
async function api(address: TestAddress, path: string, baseUrl = API_URL): Promise<Response> {
  const base = `http://127.0.0.1:${server.apiPort}`;
  const { time } = (await (await fetch(`${base}/v1/time`)).json()) as { time: number };
  const request: MailboxRequest = {
    host: canonicalHost(baseUrl), version: 1, method: 'GET', path, addrKey: address.addrKey, timestamp: time,
    nonce: new Uint8Array(randomBytes(16)),
  };
  const signature = signRequest(address.authSecretKey, request);
  return fetch(`${base}${path}`, { headers: encodeAuthHeaders({ timestamp: time, nonce: request.nonce, signature }) });
}

async function download(address: TestAddress, since = 0): Promise<{ raw: Buffer; size: number }[]> {
  const list = await api(address, `/v1/box/${address.entry.addrKey}/messages?since=${since}`);
  assert.equal(list.status, 200);
  const { messages } = (await list.json()) as { messages: { id: string; size: number }[] };
  const out: { raw: Buffer; size: number }[] = [];
  for (const { id, size } of messages) {
    const response = await api(address, `/v1/box/${address.entry.addrKey}/messages/${id}`);
    assert.equal(response.status, 200);
    const envelope = new Uint8Array(await response.arrayBuffer());
    assert.equal(envelope.length, size + 62, 'the announced size is the envelope bucket');
    out.push({ raw: openedBy(address, envelope), size });
  }
  return out;
}

test('the server starts once it knows the addresses on chain', () => {
  assert.deepEqual(server.sync.status, { cursor: 12, fetched: 12, addresses: 2, healthy: true });
  assert.ok(logs.some((l) => /SMTP on 127\.0\.0\.1:\d+ for @nightmail\.local; mailbox API on 127\.0\.0\.1:\d+ \(signed hosts mail\.nightmail\.test\)/.test(l)));
});

test('the demo-mailer delivers the normal templates to a mailbox and the app downloads, decrypts and parses them', async () => {
  const { code, out } = await mail('--to', `juan.perez@${DOMAIN}`, '--count', '5', '--name', 'Juan');
  assert.equal(code, 0, out.join('\n'));
  assert.equal(out.filter((line) => line.startsWith('ACCEPTED')).length, 5);
  const stored = server.mailboxes.list(juan.addrKey, 0, 100).messages;
  assert.equal(stored.length, 5);
  const parsed = await Promise.all(stored.map(async (m) =>
    simpleParser(openedBy(juan, server.mailboxes.get(juan.addrKey, m.id)!))));
  assert.deepEqual(parsed.map((p) => p.subject), [
    '¡Bienvenido a Tienda Luna, Juan!',
    'Factura F-2026-48201 de Suministros Aurora',
    'El Faro Digital · Lo más leído de la semana',
    '¡Cena el sábado! 🎉 ¿Te apuntas?',
    'Tu pedido #48204 está en camino 📦',
  ]);
  for (const p of parsed) assert.equal(p.to && !Array.isArray(p.to) ? p.to.value[0]!.address : '', `juan.perez@${DOMAIN}`);
  assert.equal(parsed[0]!.from!.value[0]!.address, 'pedidos@tiendaluna.example');
  assert.match(parsed[0]!.text!, /usa el código LUNA10 y tendrás un 10 % de descuento/);
  assert.match(parsed[1]!.text!, /Tóner negro\s+1\s+58,90 €/);
  assert.match(parsed[3]!.text!, /Habrá paella 🥘, tortilla de patatas/);
  const [attachment] = parsed[4]!.attachments;
  assert.equal(attachment!.filename, 'resumen-pedido.csv');
  assert.match(attachment!.content.toString('utf8'), /T-220,Tóner negro,1,58\.90/);
});

test('the long template (8-bit, without BODY=8BITMIME) reaches an alias intact, a nonexistent recipient gets 550', async () => {
  const { code, out } = await mail(
    '--to', `${nube.localPart}@${DOMAIN}=long`, '--to', `no.existe@${DOMAIN}`, '--to', `${nube.localPart.toUpperCase()}@${DOMAIN}=personal`,
    '--size-kb', '300',
  );
  assert.equal(code, 1, 'there was a rejection');
  assert.match(out[0]!, /^ACCEPTED {2}\[long\] /);
  assert.match(out[1]!, /^REJECTED {2}\[\w+\] no\.existe@nightmail\.local: 550 5\.1\.1 No such mailbox here$/);
  assert.match(out[2]!, /^ACCEPTED {2}\[personal\] /);
  assert.equal(out[3], '1 failed send(s).');

  const stored = server.mailboxes.list(nube.addrKey, 0, 10).messages;
  assert.deepEqual(stored.map((m) => m.size), [524_288, 4096], 'buckets: 512 KiB for ~300 KiB and 4 KiB');
  const long = openedBy(nube, server.mailboxes.get(nube.addrKey, stored[0]!.id)!);
  const parsed = await simpleParser(long);
  assert.equal(parsed.subject, 'Informe largo de prueba (300 KiB)');
  const lines = parsed.text!.trimEnd().split('\n');
  assert.ok(long.length >= 300 * 1024 && long.length < 310 * 1024, `${long.length} bytes`);
  assert.ok(lines.length > 1000);
  lines.forEach((line, i) => {
    const n = i + 1;
    assert.ok(line.startsWith(`${n % 25 === 0 ? '.' : ''}Línea ${n}. Este párrafo de relleno`), `line ${n}: ${line.slice(0, 40)}`);
    assert.ok(line.endsWith('¿qué tal? o ¡hasta pronto! para comprobar que la codificación se mantiene íntegra de principio a fin.'));
  });
  assert.match(long.toString('latin1'), /Content-Transfer-Encoding: 8bit/i);
});

test('an address created while the server runs receives as soon as its block and its key arrive; mail that comes between the two waits at its sender', async () => {
  const nueva = mailbox('recien.llegada');
  const before = await mail('--to', `recien.llegada@${DOMAIN}`, '--template', 'welcome');
  assert.equal(before.code, 1);
  net.addBlock([nueva], 'registerMailbox');
  for (let i = 0; i < 100 && server.sync.status.addresses < 3; i++) await new Promise((resolve) => setTimeout(resolve, 10));
  const refused = await mail('--to', `recien.llegada@${DOMAIN}`, '--template', 'welcome', '--retry-for', '0');
  assert.equal(refused.code, 1);
  assert.match(refused.out[0]!, /: 451 4\.3\.0 Mailbox not ready yet, try again later$/);
  // A sender that keeps trying, as mail servers do: accepted once the app has uploaded the key.
  const waiting = mail('--to', `recien.llegada@${DOMAIN}`, '--template', 'welcome');
  await new Promise((resolve) => setTimeout(resolve, 200));
  assert.equal(server.mailboxes.list(nueva.addrKey, 0, 10).messages.length, 0);
  await uploadKey(server, nueva);
  const afterwards = await waiting;
  assert.equal(afterwards.code, 0, afterwards.out.join('\n'));
  assert.equal(server.mailboxes.list(nueva.addrKey, 0, 10).messages.length, 1);
});

test('right after start, the API rejects signed requests (it does not remember earlier nonces)', async () => {
  const response = await api(juan, `/v1/box/${juan.entry.addrKey}/messages?since=0`);
  assert.equal(response.status, 401);
  assert.ok(response.headers.get('date'));
});

test('after restart: keeps boxes and index, does not reread the chain from the start and the app downloads with signed requests', async () => {
  await server.close();
  const fetched: (number | undefined)[] = [];
  const subscribedFrom: number[] = [];
  let clock = Date.now();
  server = await startMailServer({
    ...options(),
    now: () => clock,
    chain: {
      fetchAt: async (height) => {
        fetched.push(height);
        return net.chain.fetchAt(height);
      },
      source: (fromHeight, signal, alive) => { subscribedFrom.push(fromHeight); return net.chain.source(fromHeight, signal, alive); },
    },
  });
  assert.deepEqual(fetched, [undefined], 'only the current state, to check it is up to date');
  assert.deepEqual(subscribedFrom, [13], 'resumes from the last processed block');
  assert.equal(server.sync.status.addresses, 3);

  clock += 61_000; // outside the nonce startup window
  const forJuan = await download(juan);
  assert.equal(forJuan.length, 5);
  assert.equal((await simpleParser(forJuan[0]!.raw)).subject, '¡Bienvenido a Tienda Luna, Juan!');
  const forAlias = await download(nube);
  assert.deepEqual(forAlias.map((m) => m.size), [524_288, 4096]);
  assert.equal((await simpleParser(forAlias[1]!.raw)).subject, '¡Cena el sábado! 🎉 ¿Te apuntas?');
  assert.equal((await download(juan, 3)).length, 2, 'since = cursor: only what comes after');

  // Another address's key does not open this mailbox, and its signature cannot request it either.
  const stolen = await api({ ...nube, addrKey: juan.addrKey, entry: juan.entry }, `/v1/box/${juan.entry.addrKey}/messages?since=0`);
  assert.equal(stolen.status, 401);
});

test('one contract database is not opened with another, a base URL that cannot be signed does not start', async () => {
  await server.close();
  await assert.rejects(startMailServer({ ...options(), registryAddress: '0b'.repeat(32) }), WrongContract);
  await assert.rejects(startMailServer({ ...options(), apiBaseUrl: 'http://mail_server:8080' }), /host/);
  await assert.rejects(startMailServer({ ...options(), apiExtraBaseUrls: ['http://mail_server.onion'] }), /host/);
  const db = openDatabase(databaseFile); // the failed attempts closed the database without damaging it
  assert.equal(new RegistryStore(db, REGISTRY).load().index.size, 3);
  db.close();
  server = await startMailServer(options());
});

test('with an onion address: the app signs for the clearnet name or the onion address, both download', async () => {
  const onionHost = `${'q7'.repeat(28)}.onion`;
  const onion = `http://${onionHost}`;
  const onionFile = path.join(dir, 'onion-correo');
  writeFileSync(onionFile, `${onionHost}\n`);
  await server.close();
  let clock = Date.now();
  server = await startMailServer({ ...options(), onionHostnameFile: onionFile, now: () => clock });
  assert.ok(logs.some((l) => l.includes(`(signed hosts mail.nightmail.test, ${onionHost})`)), 'both hosts in the start line');
  clock += 61_000; // outside the nonce startup window
  const box = `/v1/box/${juan.entry.addrKey}/messages?since=0`;
  assert.equal((await api(juan, box, onion)).status, 200, 'onion');
  assert.equal((await api(juan, box)).status, 200, 'clearnet');
  assert.equal((await api(juan, box, `http://${'r6'.repeat(28)}.onion`)).status, 401, 'another onion');
  await server.close();
  server = await startMailServer(options());
});

test('without the onion address file the server starts on its clearnet name and takes the address once it appears', async () => {
  const onionHost = `${'s5'.repeat(28)}.onion`;
  const onionFile = path.join(dir, 'onion-later');
  await server.close();
  let clock = Date.now();
  server = await startMailServer({ ...options(), onionHostnameFile: onionFile, onionRefreshMs: 10, now: () => clock });
  assert.ok(logs.some((l) => l.startsWith('warn ') && l.includes('running without the onion address')), 'warned');
  assert.ok(logs.some((l) => l.includes('(signed hosts mail.nightmail.test)')), 'started with the clearnet name only');
  clock += 61_000;
  const box = `/v1/box/${juan.entry.addrKey}/messages?since=0`;
  assert.equal((await api(juan, box)).status, 200, 'clearnet works');
  assert.equal((await api(juan, box, `http://${onionHost}`)).status, 401, 'onion not accepted yet');
  writeFileSync(onionFile, `${onionHost}\n`); // tor has started
  await new Promise((resolve) => setTimeout(resolve, 60));
  assert.equal((await api(juan, box, `http://${onionHost}`)).status, 200, 'onion accepted without a restart');
  await server.close();
  server = await startMailServer(options());
});

test('the operator\'s notice, left beside the database while the server runs, goes in everybody\'s bulletin', async () => {
  await server.close();
  server = await startMailServer({ ...options(), detourRefreshMs: 10 });
  const bulletin = async () => Buffer.from(await (await fetch(`http://127.0.0.1:${server.apiPort}/v1/bulletin`)).arrayBuffer());
  const without = await bulletin();
  const keys = path.join(dir, 'operator');
  makeKey(keys, 'nightmail.test');
  const made = readFileSync(order(keys, 6).file);
  writeFileSync(detourFile(databaseFile), made);
  await new Promise((resolve) => setTimeout(resolve, 60));
  const [one, other] = [await bulletin(), await bulletin()];
  assert.equal(one.length, without.length + NOTICE_BYTES);
  assert.deepEqual([one.subarray(-NOTICE_BYTES), other.subarray(-NOTICE_BYTES)], [made, made]);
  rmSync(detourFile(databaseFile));
  await server.close();
  server = await startMailServer(options());
});

test('assembly: a second server does not open the same database, the database is compacted at start and periodically, and without a healthy sync unknown recipients get 451', async () => {
  await assert.rejects(startMailServer(options()), DatabaseInUse);
  await server.close();
  const compactions = () => logs.filter((l) => /^info storage: database compacted \(\d+ ms\)$/.test(l)).length;
  const before = compactions();
  server = await startMailServer({ ...options(), compactEveryMs: 20, syncStaleAfterMs: 0 });
  const atStart = compactions();
  assert.equal(atStart, before + 1, 'at start, before opening the ports');
  for (let i = 0; i < 200 && compactions() === atStart; i++) await new Promise((resolve) => setTimeout(resolve, 10));
  assert.ok(compactions() > atStart, 'and afterwards, every compactEveryMs');
  // The snapshots are written in turns, while the server serves.
  for (let i = 0; i < 200 && logs.filter((l) => l.startsWith('info storage: snapshot written')).length < 2; i++) await new Promise((resolve) => setTimeout(resolve, 10));
  const snapshotLine = new RegExp(`^info storage: snapshot written to ${snapshotFile(databaseFile).replace(/[.*+?^${}()|[\]\\]/g, '\\$&')} \\(\\d+ bytes\\)$`);
  assert.ok(logs.filter((l) => snapshotLine.test(l)).length >= 2, 'each compaction also writes the snapshot');
  assert.equal(snapshotFile(databaseFile), path.join(path.dirname(databaseFile), 'snapshots', `${REGISTRY}.sqlite`));
  await new Promise((resolve) => setTimeout(resolve, 5)); // with a 0 ms margin it is no longer healthy
  // --retry-for 0: the server's first answer, not the mailer retrying a 4xx like a mail server would.
  const { code, out } = await mail('--to', `no.existe@${DOMAIN}`, '--to', `juan.perez@${DOMAIN}`, '--template', 'welcome', '--retry-for', '0');
  assert.equal(code, 1);
  assert.match(out[0]!, /: 451 4\.3\.0 Recipient not verifiable now, try again later$/);
  assert.match(out[1]!, /^ACCEPTED /);
  await server.close();
  server = await startMailServer(options());
});

test('a snapshot that cannot be written is logged as a warning and the server starts and serves as usual', async () => {
  await server.close();
  const snapshots = path.dirname(snapshotFile(databaseFile));
  rmSync(snapshots, { recursive: true, force: true });
  writeFileSync(snapshots, 'a file where the snapshot folder should be');
  try {
    const before = logs.length;
    server = await startMailServer(options());
    const lines = logs.slice(before);
    assert.ok(lines.some((l) => l.startsWith('info storage: database compacted')), 'the compaction still runs');
    assert.ok(lines.some((l) => /^warn storage: snapshot to .+ failed \(Error\/(ENOTDIR|EEXIST)\)$/.test(l)), lines.join('\n'));
    const { code, out } = await mail('--to', `juan.perez@${DOMAIN}`, '--template', 'welcome', '--retry-for', '0');
    assert.equal(code, 0, out.join('\n'));
    await server.close();
  } finally {
    rmSync(snapshots, { force: true });
  }
  server = await startMailServer(options());
  for (let i = 0; i < 200 && !existsSync(snapshotFile(databaseFile)); i++) await new Promise((resolve) => setTimeout(resolve, 10));
  assert.ok(existsSync(snapshotFile(databaseFile)), 'once the folder can be created again, the snapshot is written');
});

test('an app delivers an envelope it sealed itself, the owner downloads and opens it, and the database keeps no trace of the sender', async () => {
  await server.close();
  let shift = 0;
  server = await startMailServer({ ...options(), now: () => Date.now() + shift });
  shift = 61_000; // outside the nonce startup window
  const base = `http://127.0.0.1:${server.apiPort}`;
  const message = 'Subject: Cifrado en origen\r\n\r\nEste correo lo cifró la app del remitente.\r\n';
  const envelope = new Uint8Array(sealTo(juan, message));
  const post = (addrKeyHex: string) => fetch(`${base}/v1/box/${addrKeyHex}/deliver`, {
    method: 'POST', headers: { 'content-type': 'application/octet-stream', 'user-agent': 'remitente-oculto/1.0' }, body: envelope,
  });
  const answer = await post(juan.entry.addrKey);
  assert.equal(answer.status, 200);
  assert.deepEqual(await answer.json(), { status: 'delivered' });
  const missing = await post('ab'.repeat(32));
  assert.equal(missing.status, 404);
  assert.deepEqual(await missing.json(), { error: 'not_found' });

  const received = await download(juan);
  const last = received.at(-1)!;
  assert.equal(last.size, 4096);
  assert.equal(last.raw.toString(), message);
  assert.equal((await simpleParser(last.raw)).subject, 'Cifrado en origen');

  for (const file of [databaseFile, `${databaseFile}-wal`]) {
    if (!existsSync(file)) continue;
    const bytes = readFileSync(file).toString('latin1');
    for (const trace of ['127.0.0.1', 'remitente-oculto']) assert.equal(bytes.includes(trace), false, `${path.basename(file)}: ${trace}`);
  }
});

test('shortly after a relayed inclusion (settling), unknown recipients get temporary errors, known ones are served as usual', async () => {
  await server.close();
  let settling = true;
  server = await startMailServer({ ...options(), settling: () => settling });
  const { code, out } = await mail('--to', `recien.creada@${DOMAIN}`, '--to', `juan.perez@${DOMAIN}`, '--template', 'welcome', '--retry-for', '0');
  assert.equal(code, 1);
  assert.match(out[0]!, /: 451 4\.3\.0 Recipient not verifiable now, try again later$/, 'SMTP: try later, not 550');
  assert.match(out[1]!, /^ACCEPTED /);
  const post = () => fetch(`http://127.0.0.1:${server.apiPort}/v1/box/${'ab'.repeat(32)}/deliver`, {
    method: 'POST', headers: { 'content-type': 'application/octet-stream' },
    body: new Uint8Array(sealTo(juan, 'hola')),
  });
  const pending = await post();
  assert.equal(pending.status, 503, 'delivery: unavailable (retry), not 404');
  assert.equal(pending.headers.get('retry-after'), '30');

  settling = false;
  const settled = await mail('--to', `recien.creada@${DOMAIN}`, '--template', 'welcome');
  assert.match(settled.out[0]!, /: 550 5\.1\.1 No such mailbox here$/, 'once settled, an unknown address does not exist');
  assert.equal((await post()).status, 404);
  await server.close();
  server = await startMailServer(options());
});

test('a database from before the keys opens with its mail, and takes the keys from then on, also in its snapshot', async () => {
  const file = path.join(dir, 'before-keys', `${REGISTRY}.sqlite`);
  const start = () => startMailServer({ ...options(), databaseFile: file, drawer: true });
  const to = (running: RunningMailServer) => {
    const out: string[] = [];
    return run(['--port', String(running.smtpPort), '--to', `juan.perez@${DOMAIN}`, '--template', 'welcome', '--retry-for', '0'], (line) => out.push(line))
      .then((code) => ({ code, out: out.join('\n') }));
  };
  const first = await start();
  first.mailboxes.deliver([{ addrKey: juan.addrKey, envelope: sealTo(juan, 'de antes') }], Math.floor(Date.now() / 1000));
  const addresses = first.sync.status.addresses;
  await first.close();
  // `kem_key` is all that the schema gained: without it, the file is one of the previous version.
  const old = openDatabase(file);
  old.exec('DROP TABLE kem_key');
  const tables = () => (old.prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name").all() as { name: string }[]).map((t) => t.name);
  assert.ok(!tables().includes('kem_key') && tables().includes('message') && tables().includes('registry_meta'));
  old.close();

  const second = await start();
  try {
    assert.equal(second.sync.status.addresses, addresses, 'the saved registry is kept');
    const [kept] = second.mailboxes.list(juan.addrKey, 0, 10).messages;
    assert.equal(openedBy(juan, second.mailboxes.get(juan.addrKey, kept!.id)!).toString(), 'de antes');
    assert.match((await to(second)).out, /: 451 4\.3\.0 Mailbox not ready yet/);
    await uploadKey(second, juan);
    assert.equal((await to(second)).code, 0);
    assert.equal(second.mailboxes.list(juan.addrKey, 0, 10).messages.length, 2);
  } finally {
    await second.close();
  }
  const third = await start(); // compacts and writes the snapshot
  assert.equal((await to(third)).code, 0, 'the key is still there');
  await third.close();
  const snapshot = openDatabase(snapshotFile(file));
  assert.equal((snapshot.prepare('SELECT count(*) AS n FROM kem_key WHERE addr_key = ? AND public_key = ?').get(juan.addrKey, juan.kemKey) as { n: number }).n, 1);
  snapshot.close();
});

test('with NIGHTMAIL_DRAWER=on, mail nobody downloaded waits in the drawer after a week; off again, the log says it is there', async () => {
  const file = path.join(dir, 'drawer', `${REGISTRY}.sqlite`);
  const later = () => Date.now() + 9 * 86_400_000;
  const run = (extra: object) => startMailServer({ ...options(), databaseFile: file, ...extra });
  const first = await run({ drawer: true });
  await uploadKey(first, juan);
  first.mailboxes.deliver([{ addrKey: juan.addrKey, envelope: sealTo(juan, 'x') }], Math.floor(Date.now() / 1000));
  await first.close();
  const second = await run({ drawer: true, now: later });
  try {
    for (let n = 0; n < 200 && second.mailboxes.list(juan.addrKey, 0, 10).messages.length > 0; n++) await new Promise((resolve) => setTimeout(resolve, 5));
    assert.deepEqual([second.mailboxes.list(juan.addrKey, 0, 10).messages.length, second.mailboxes.drawersLeft()], [0, true]);
  } finally {
    await second.close();
  }
  const from = logs.length;
  await (await run({})).close();
  assert.ok(logs.slice(from).some((l) => /NIGHTMAIL_DRAWER is off and there is mail in drawers/.test(l)));
});

test('with NIGHTMAIL_BOXES=on and NIGHTMAIL_ROUNDS=on: the news of the boxes and the round in /v1/time; a box that waited is listed after a restart', async () => {
  const file = path.join(dir, 'news', `${REGISTRY}.sqlite`);
  // Without the proof of work, which every box write without a stamp now pays (tested in boxes.test.ts).
  const run = (extra: object) => startMailServer({ ...options(), databaseFile: file, powLevels: { minLevel: 0, maxLevel: 0 }, ...extra });
  const get = (running: RunningMailServer, target: string) => fetch(`http://127.0.0.1:${running.apiPort}${target}`);
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const id = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32);
  const unsigned = [randomBytes(64), randomBytes(BOX_RECORD_BYTES - 128)] as const;
  const record = Buffer.concat([unsigned[0], sign(null, Buffer.concat([Buffer.from('nightmail/box/v1'), id, ...unsigned]), privateKey), unsigned[1]]);
  const tag = boxNewsTag(id).toString('hex');
  const tagsOf = async (res: Response) => {
    const body = Buffer.from(await res.arrayBuffer());
    return Array.from({ length: body.readUInt32BE(44) }, (_, i) => body.subarray(NEWS_HEADER_BYTES + NEWS_ENTRY_BYTES * i, NEWS_HEADER_BYTES + NEWS_ENTRY_BYTES * i + 8).toString('hex'));
  };

  const first = await run({ boxes: true, rounds: true, roundS: 3600 });
  try {
    assert.equal(((await (await get(first, '/v1/time')).json()) as { round?: number }).round, 3600);
    const written = await fetch(`http://127.0.0.1:${first.apiPort}/v1/boxes/${id.toString('hex')}`, {
      method: 'POST', headers: { 'content-type': 'application/octet-stream' }, body: record,
    });
    assert.equal(written.status, 200);
    const before = await tagsOf(await get(first, '/v1/boxes/news'));
    assert.deepEqual([before.length, before.includes(tag)], [8, false], 'the round at start listed its padding; the box waits for the next');
  } finally {
    await first.close();
  }
  const second = await run({ boxes: true, rounds: true, roundS: 3600 });
  try {
    const after = await tagsOf(await get(second, '/v1/boxes/news'));
    assert.deepEqual([after.length, after.includes(tag)], [16, true], 'published and listed by the round at start');
    assert.equal((await get(second, `/v1/boxes/${id.toString('hex')}`)).status, 200);
  } finally {
    await second.close();
  }
  // Without rounds the boxes are there, the news are not, and /v1/time is the one of develop.
  const third = await run({ boxes: true });
  try {
    assert.equal((await get(third, '/v1/boxes/news')).status, 404);
    assert.deepEqual(Object.keys((await (await get(third, '/v1/time')).json()) as object), ['time']);
    assert.equal((await get(third, `/v1/boxes/${id.toString('hex')}`)).status, 200);
  } finally {
    await third.close();
  }
});

test('with NIGHTMAIL_PARCELS=on (and the boxes): pieces in a file of their own that outlive a restart; without either switch, nothing', async () => {
  const file = path.join(dir, 'parcels', `${REGISTRY}.sqlite`);
  const run = (extra: object) => startMailServer({ ...options(), databaseFile: file, powLevels: { minLevel: 0, maxLevel: 0 }, ...extra });
  const secret = randomBytes(32);
  const target = `/v1/parcels/${pieceName(secret).toString('hex')}`;
  const body = randomBytes(32_768);
  const post = (running: RunningMailServer, to: string, bytes: Buffer) =>
    fetch(`http://127.0.0.1:${running.apiPort}${to}`, { method: 'POST', headers: { 'content-type': 'application/octet-stream' }, body: new Uint8Array(bytes) });
  const get = (running: RunningMailServer, to: string) => fetch(`http://127.0.0.1:${running.apiPort}${to}`);

  const first = await run({ boxes: true, parcels: true });
  try {
    assert.deepEqual(await (await get(first, '/v1/parcels/pow')).json(), { pow: null });
    assert.equal((await post(first, target, body)).status, 200);
    assert.ok(existsSync(parcelFile(file)), 'beside the mail database');
  } finally {
    await first.close();
  }
  const second = await run({ boxes: true, parcels: true, parcelsMb: 64 });
  try {
    const read = await get(second, target);
    assert.ok(read.status === 200 && Buffer.from(await read.arrayBuffer()).equals(body));
    assert.equal((await post(second, `${target}/erase`, secret)).status, 200);
    assert.equal((await get(second, target)).status, 410);
  } finally {
    await second.close();
  }
  // Off (the default), or on without the boxes: the paths of an unknown route, and the boxes as they were.
  const from = logs.length;
  for (const extra of [{ boxes: true }, { parcels: true }]) {
    const off = await run(extra);
    try {
      assert.equal((await get(off, '/v1/parcels/pow')).status, 404);
      assert.equal((await get(off, target)).status, 404);
    } finally {
      await off.close();
    }
  }
  assert.ok(logs.slice(from).some((l) => /NIGHTMAIL_PARCELS is on without NIGHTMAIL_BOXES/.test(l)));
});

test('with NIGHTMAIL_BOXES=on: the backpacks in a file of their own, never in the database, whose old tables go', async () => {
  const file = path.join(dir, 'packs', `${REGISTRY}.sqlite`);
  // A database with the backpack tables of before, in the database itself.
  const before = openDatabase(file);
  before.exec('CREATE TABLE pack (id BLOB); CREATE TABLE pack_chunk (upload BLOB)');
  before.close();
  const running = await startMailServer({ ...options(), databaseFile: file, powLevels: { minLevel: 0, maxLevel: 0 }, boxes: true });
  try {
    const { publicKey, privateKey } = generateKeyPairSync('ed25519');
    const id = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32);
    const upload = randomBytes(16);
    const time = Buffer.alloc(8);
    time.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 1000 / PACK_OP_WINDOW_S) * PACK_OP_WINDOW_S));
    const signed = Buffer.concat([upload, Buffer.from([0, 0, 0, 1]), time]);
    const body = Buffer.concat([signed, sign(null, packOpMessage('begin', id, DOMAIN, signed), privateKey)]);
    const base = `http://127.0.0.1:${running.apiPort}/v1/packs/${id.toString('hex')}`;
    const octets = { 'content-type': 'application/octet-stream' };
    assert.equal((await fetch(`${base}/begin`, { method: 'POST', headers: octets, body })).status, 200);
    assert.equal((await fetch(`${base}/${upload.toString('hex')}/0`, { method: 'POST', headers: octets, body: randomBytes(262_144) })).status, 200);
    assert.ok(existsSync(packFile(file)), 'beside the mail database');
  } finally {
    await running.close();
  }
  const main = openDatabase(file);
  try {
    const tables = (main.prepare("SELECT name FROM sqlite_master WHERE name LIKE 'pack%'").all() as { name: string }[]).map((row) => row.name);
    assert.deepEqual(tables, []);
  } finally {
    main.close();
  }
});

test('if there is no registry at the configured address, it does not start (and leaves nothing open)', async () => {
  const empty = path.join(dir, 'server', 'sin-registro.sqlite');
  const chain: ChainAccess = { fetchAt: async () => null, source: async function* () { /* empty */ } };
  await assert.rejects(startMailServer({ ...options(), databaseFile: empty, chain }), /no registry contract/);
});

test('send stamps: required with a verifier that does not start stops the startup; optional starts and reads the roots', async () => {
  await server.close();
  const stamp = { mode: 'required' as const, verifierBinary: '/nonexistent/stamp-verifier', groupCloseMs: 0, deployFile: STAMP_DEPLOY_FILE };
  const chain: ChainAccess = { ...net.chain, stampRegistry: async () => ({ leaves: 20, period: 2, rootAt: () => '0a'.repeat(32) }) };
  await assert.rejects(startMailServer({ ...options(), chain, stamp }), /NIGHTMAIL_STAMP=required and the verifier \/nonexistent\/stamp-verifier did not start/);
  server = await startMailServer({ ...options(), chain, stamp: { ...stamp, mode: 'optional' } });
  assert.ok(logs.some((l) => l.startsWith('warn STAMPS ARE NOT CHECKED: the verifier did not start')));
  assert.ok(logs.some((l) => l.startsWith('info stamps: optional, for @') && l.endsWith(', 1 checkpoint roots accepted, registry period 2')));
  await server.close();
  if (existsSync(DEFAULT_STAMP_VERIFIER)) {
    server = await startMailServer({ ...options(), chain, stamp: { ...stamp, verifierBinary: DEFAULT_STAMP_VERIFIER } });
    assert.ok(logs.some((l) => l.startsWith('info stamp verifier: ready, checked itself')));
    await server.close();
  }
  server = await startMailServer(options());
});

test('neither the content nor the addresses appear in the server logs', () => {
  const all = logs.join('\n');
  for (const secret of ['juan', 'Tienda Luna', 'LUNA10', nube.localPart, 'recien', 'no.existe', juan.entry.addrKey]) {
    assert.equal(all.includes(secret), false, secret);
  }
  assert.ok(logs.some((l) => l === 'debug smtp: message stored in 1 mailbox(es)'));
});

test('each round ticks the clock of the pieces of parcels with that of the boxes, so both see a jump put right a moment later', async () => {
  await server.close();
  const file = path.join(dir, 'clocks', `${REGISTRY}.sqlite`);
  const [start, ahead] = [1_794_873_600_000, 100 * 86_400_000];
  let clock = start - 50; // a round in 50 ms
  server = await startMailServer({ ...options(), databaseFile: file, boxes: true, parcels: true, rounds: true, roundS: 10, now: () => clock });
  clock = start + ahead;
  await new Promise((resolve) => setTimeout(resolve, 200));
  await server.close();
  const shiftOf = (name: 'box' | 'parcel', from: string) => {
    const db = openDatabase(from);
    const rows = db.prepare(`SELECT hours FROM ${name}_shift`).all() as { hours: number }[];
    db.close();
    return rows.map((row) => row.hours);
  };
  assert.deepEqual(shiftOf('box', file), [2401]);
  assert.deepEqual(shiftOf('parcel', parcelFile(file)), [2401]);
  server = await startMailServer(options());
});
