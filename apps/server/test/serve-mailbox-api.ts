// The real Mailbox API on 127.0.0.1, for the desktop core's end-to-end send test (`mail::send` in
// apps/desktop/src-tauri): an in-memory mailbox store and an address index holding only the boxes given, with no
// chain and no SMTP. Not a test itself (`npm test` runs `*.test.ts` only).
//
//   node apps/server/test/serve-mailbox-api.ts '[{"addrKey":"<hex>","encPk":"<hex>","authPk":"<hex>"}]'
//
// Prints its base URL on the first line of stdout and serves until stdin closes.
import { randomBytes } from 'node:crypto';
import net from 'node:net';
import type { AddressInfo } from 'node:net';
import { canonicalHost, MemoryNonceStore } from '@nightmail/core-ts';
import { Kind, type RegistryAddress, ResolutionIndex } from '@nightmail/midnight';
import { Boxes } from '../src/api/boxes.ts';
import { createApiServer } from '../src/api/mailbox-api.ts';
import { Lists } from '../src/api/lists.ts';
import { Packs } from '../src/api/packs.ts';
import { ListStore } from '../src/boxes/lists.ts';
import { PackStore } from '../src/boxes/packs.ts';
import { BoxStore } from '../src/boxes/store.ts';
import { POW_OFF, PowService } from '../src/pow.ts';
import { silentLogger } from '../src/log.ts';
import { MailboxStore } from '../src/mailbox/store.ts';
import { Drawer, startDrawer } from '../src/mailbox/drawer.ts';
import { HeldMailboxes, startRounds } from '../src/mailbox/rounds.ts';
import { Sink } from '../src/api/sink.ts';
import { AddressDirectory } from '../src/registry/directory.ts';
import { MEMORY, openDatabase } from '../src/storage/db.ts';

type Box = { addrKey: string; encPk: string; authPk: string };

/** A free port on the loopback (the signed host must be known before the server starts). */
async function freePort(): Promise<number> {
  const probe = net.createServer();
  await new Promise<void>((resolve) => probe.listen(0, '127.0.0.1', resolve));
  const { port } = probe.address() as AddressInfo;
  await new Promise<void>((resolve) => probe.close(() => resolve()));
  return port;
}

const boxes = JSON.parse(process.argv[2] ?? '[]') as Box[];
const entries: RegistryAddress[] = boxes.map((box) => ({
  ...box, kind: Kind.mailbox, nameCipher: '00'.repeat(104), slotNul: randomBytes(32).toString('hex'),
}));
const index = new ResolutionIndex();
index.addBlock(1, entries);

const port = await freePort();
const base = `http://127.0.0.1:${port}`;
const db = openDatabase(MEMORY);
// NIGHTMAIL_BOXES=on: with the private boxes too, as the mail server wires them.
const withBoxes = process.env['NIGHTMAIL_BOXES'] === 'on';
// NIGHTMAIL_ROUNDS=on: rounds of NIGHTMAIL_ROUND_S seconds (10 by default here) and the sink.
const withRounds = process.env['NIGHTMAIL_ROUNDS'] === 'on';
// NIGHTMAIL_DRAWER=on: the drawer, with mail going to it at once instead of a week later.
const withDrawer = process.env['NIGHTMAIL_DRAWER'] === 'on';
const mailboxes = new MailboxStore(db, { drawer: withDrawer });
const drawer = withDrawer ? new Drawer(db) : undefined;
const held = withRounds ? new HeldMailboxes(db, mailboxes) : undefined;
const boxStore = withBoxes ? new BoxStore(db, { held: withRounds }) : undefined;
const stopRounds = held
  ? startRounds(Number(process.env['NIGHTMAIL_ROUND_S'] ?? 10), (s) => {
    held.flush(s);
    boxStore?.publish(s);
  }, Date.now, silentLogger)
  : () => {};
const directory = new AddressDirectory(index);
const stopDrawer = drawer
  ? startDrawer({
    drawer, encPkOf: (addrKey) => directory.box(Buffer.from(addrKey).toString('hex'))?.encPk,
    now: () => Date.now() + 8 * 86_400_000, log: silentLogger, everyMs: 50,
  })
  : () => {};
const server = createApiServer({
  hosts: () => [canonicalHost(base)],
  directory,
  store: held ?? mailboxes,
  ...(boxStore && { boxes: new Boxes({ store: boxStore, log: silentLogger, now: Date.now, pow: new PowService('mail', POW_OFF, silentLogger) }) }),
  ...(withBoxes && { packs: new Packs({ store: new PackStore(db), log: silentLogger, now: Date.now, pow: new PowService('mail', POW_OFF, silentLogger) }) }),
  ...(withBoxes && { lists: new Lists({ store: new ListStore(db), log: silentLogger, now: Date.now, pow: new PowService('mail', POW_OFF, silentLogger) }) }),
  ...(drawer && { drawer }),
  ...(withRounds && { sink: new Sink(silentLogger) }),
  // Started an hour back: a real server refuses signed requests in its first minute (their nonces may have been seen
  // before a restart), but this one has never run before, so the test does not have to wait.
  nonceStore: new MemoryNonceStore(Math.floor(Date.now() / 1000) - 3600),
  log: silentLogger,
});
await new Promise<void>((resolve) => server.listen(port, '127.0.0.1', resolve));
process.stdout.write(`${base}\n`);

process.stdin.resume();
process.stdin.on('end', () => {
  stopRounds();
  stopDrawer();
  server.closeAllConnections();
  server.close(() => process.exit(0));
});
