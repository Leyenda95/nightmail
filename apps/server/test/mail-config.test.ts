import { after, test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import {
  DEFAULT_STAMP_VERIFIER, loadMailServerConfig, loadStampConfig, readOnionHostname, readRegistryAddress, readTokenContract, REPO_ROOT,
  STAMP_DEPLOY_FILE, TEST_NETWORKS,
} from '../src/config.ts';
import { createLogger, silentLogger } from '../src/log.ts';

const root = mkdtempSync(path.join(tmpdir(), 'nightmail-config-'));
after(() => rmSync(root, { recursive: true, force: true }));

const REGISTRY = '0a'.repeat(32);

function operatorDir(network: string, contracts?: unknown): { network: 'undeployed'; dataDir: string } {
  const dataDir = path.join(mkdtempSync(path.join(root, 'd-')), '.data', 'operator', network);
  mkdirSync(dataDir, { recursive: true });
  if (contracts !== undefined) writeFileSync(path.join(dataDir, 'contracts.json'), typeof contracts === 'string' ? contracts : JSON.stringify(contracts));
  return { network: network as 'undeployed', dataDir };
}

const deployed = () => operatorDir('undeployed', { network: 'undeployed', registry: { address: REGISTRY } });

test('defaults: nightmail.local, SMTP 2525 and API 8787 on 127.0.0.1, one database per contract', () => {
  const config = deployed();
  const mail = loadMailServerConfig(config, {});
  assert.deepEqual(mail, {
    registryAddress: REGISTRY,
    mailDomain: 'nightmail.local',
    listenHost: '127.0.0.1',
    smtpPort: 2525,
    apiPort: 8787,
    apiBaseUrl: 'http://127.0.0.1:8787',
    databaseFile: path.join(path.dirname(path.dirname(config.dataDir)), 'server', 'undeployed', `${REGISTRY}.sqlite`),
    debug: false,
    powLevels: { minLevel: 0, maxLevel: 4 },
    stamp: { mode: 'optional', verifierBinary: DEFAULT_STAMP_VERIFIER, groupCloseMs: 3_600_000, deployFile: STAMP_DEPLOY_FILE },
    boxes: true,
    parcels: true,
    parcelsMb: 8192,
    rounds: true,
    roundS: 30,
    drawer: false,
  });
  assert.ok(mail.databaseFile.endsWith(path.join('.data', 'server', 'undeployed', `${REGISTRY}.sqlite`)));
});

test('rounds and sink: on in rounds of 30 s unless NIGHTMAIL_ROUNDS=off; NIGHTMAIL_ROUND_S within 10 s to an hour', () => {
  assert.deepEqual([loadMailServerConfig(deployed(), {}).rounds, loadMailServerConfig(deployed(), {}).roundS], [true, 30]);
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_ROUNDS: 'off' }).rounds, false);
  const on = loadMailServerConfig(deployed(), { NIGHTMAIL_ROUNDS: 'on', NIGHTMAIL_ROUND_S: '60' });
  assert.deepEqual([on.rounds, on.roundS], [true, 60]);
  for (const bad of ['', '1', 'On']) assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_ROUNDS: bad }), /NIGHTMAIL_ROUNDS: expected off, on/);
  for (const bad of ['9', '3601', 'x', '']) assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_ROUND_S: bad }), /NIGHTMAIL_ROUND_S/);
});

test('the parcels of long mail: on with the boxes unless NIGHTMAIL_PARCELS=off; NIGHTMAIL_PARCELS_MB within 64 MiB to a tebibyte', () => {
  assert.deepEqual([loadMailServerConfig(deployed(), {}).parcels, loadMailServerConfig(deployed(), {}).parcelsMb], [true, 8192]);
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_PARCELS: 'off' }).parcels, false);
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_BOXES: 'off' }).parcels, false, 'nothing without the boxes');
  const on = loadMailServerConfig(deployed(), { NIGHTMAIL_PARCELS: 'on', NIGHTMAIL_PARCELS_MB: '500' });
  assert.deepEqual([on.parcels, on.parcelsMb], [true, 500]);
  for (const bad of ['', '1', 'On']) assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_PARCELS: bad }), /NIGHTMAIL_PARCELS: expected off, on/);
  for (const bad of ['63', '1048577', 'x', '']) assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_PARCELS_MB: bad }), /NIGHTMAIL_PARCELS_MB/);
});

test('the drawer of mail nobody downloaded: off unless NIGHTMAIL_DRAWER=on', () => {
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_DRAWER: 'on' }).drawer, true);
  for (const bad of ['', '1', 'On']) assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_DRAWER: bad }), /NIGHTMAIL_DRAWER: expected off, on/);
});

test('private boxes: on unless NIGHTMAIL_BOXES=off', () => {
  assert.equal(loadMailServerConfig(deployed(), {}).boxes, true);
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_BOXES: 'off' }).boxes, false);
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_BOXES: 'on' }).boxes, true);
  for (const bad of ['', '1', 'true', 'On']) assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_BOXES: bad }), /NIGHTMAIL_BOXES: expected off, on/);
});

test('send stamps: optional by default, NIGHTMAIL_STAMP and NIGHTMAIL_STAMP_VERIFIER checked', () => {
  assert.equal(DEFAULT_STAMP_VERIFIER, path.join(REPO_ROOT, 'apps/server/stamp-verifier/target/release/stamp-verifier'));
  assert.equal(STAMP_DEPLOY_FILE, path.join(REPO_ROOT, 'packages/midnight/stamp/deploy.json'));
  for (const mode of ['off', 'optional', 'required'] as const) assert.equal(loadStampConfig({ NIGHTMAIL_STAMP: mode }).mode, mode);
  for (const bad of ['', 'on', 'Required', '1']) assert.throws(() => loadStampConfig({ NIGHTMAIL_STAMP: bad }), /NIGHTMAIL_STAMP: expected off, optional, required/);
  assert.equal(loadStampConfig({ NIGHTMAIL_STAMP_VERIFIER: '/usr/local/bin/stamp-verifier' }).verifierBinary, '/usr/local/bin/stamp-verifier');
  assert.throws(() => loadStampConfig({ NIGHTMAIL_STAMP_VERIFIER: 'stamp-verifier' }), /absolute path/);
  assert.equal(loadStampConfig({ NIGHTMAIL_STAMP_GROUP_CLOSE_MIN: '0' }).groupCloseMs, 0, 'never');
  assert.equal(loadStampConfig({ NIGHTMAIL_STAMP_GROUP_CLOSE_MIN: '30' }).groupCloseMs, 1_800_000);
  for (const bad of ['', '-1', '1.5', 'x']) assert.throws(() => loadStampConfig({ NIGHTMAIL_STAMP_GROUP_CLOSE_MIN: bad }), /NIGHTMAIL_STAMP_GROUP_CLOSE_MIN/);
  assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_STAMP: 'yes' }), /NIGHTMAIL_STAMP/);
});

test('environment variables change domain, ports, base URL and debug', () => {
  const mail = loadMailServerConfig(deployed(), {
    NIGHTMAIL_MAIL_DOMAIN: 'Correo.Ejemplo.TEST', NIGHTMAIL_SMTP_PORT: '2600', NIGHTMAIL_API_PORT: '9000',
    NIGHTMAIL_API_URL: 'https://api.ejemplo.test', NIGHTMAIL_DEBUG: '1',
  });
  assert.equal(mail.mailDomain, 'correo.ejemplo.test');
  assert.equal(mail.smtpPort, 2600);
  assert.equal(mail.apiPort, 9000);
  assert.equal(mail.apiBaseUrl, 'https://api.ejemplo.test');
  assert.equal(mail.debug, true);
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_API_PORT: '9000' }).apiBaseUrl, 'http://127.0.0.1:9000');
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_DEBUG: 'true' }).debug, false, 'only "1" turns debug on');
});

test('NIGHTMAIL_API_ONION_HOSTNAME_FILE: passed on as is, never read or required at load time', () => {
  const missing = path.join(root, 'no-such-dir', 'correo');
  const mail = loadMailServerConfig(deployed(), { NIGHTMAIL_API_URL: 'https://correo.ejemplo.test', NIGHTMAIL_API_ONION_HOSTNAME_FILE: missing });
  assert.equal(mail.apiBaseUrl, 'https://correo.ejemplo.test', 'the clearnet name stays the main one');
  assert.equal(mail.onionHostnameFile, missing);
  assert.equal('onionHostnameFile' in loadMailServerConfig(deployed(), { NIGHTMAIL_API_ONION_HOSTNAME_FILE: '' }), false, 'empty = not set');
});

test('readOnionHostname: one v3 onion address as tor writes it, anything else throws', () => {
  const dir = mkdtempSync(path.join(root, 'onion-'));
  const onion = `${'k5'.repeat(28)}.onion`;
  const file = path.join(dir, 'correo');
  writeFileSync(file, `${onion}\n`);
  assert.equal(readOnionHostname(file), onion);
  assert.throws(() => readOnionHostname(path.join(dir, 'none')), /cannot read .*ENOENT/);
  const bad = [
    '', 'k5'.repeat(28), `${'k5'.repeat(27)}.onion`, `${'K5'.repeat(28)}.onion`, `${'k1'.repeat(28)}.onion`,
    `${'k5'.repeat(28)}.onion:80`, `${'k5'.repeat(28)}.onion\n${'k5'.repeat(28)}.onion`, 'correo.ejemplo.test',
  ];
  for (const text of bad) {
    writeFileSync(file, text);
    assert.throws(() => readOnionHostname(file), /does not hold a v3 onion address/, JSON.stringify(text));
  }
});

test('NIGHTMAIL_API_TRUSTED_PROXY is no longer read: the server never looks at client addresses', () => {
  assert.equal('trustedProxy' in loadMailServerConfig(deployed(), { NIGHTMAIL_API_TRUSTED_PROXY: '1' }), false);
  assert.doesNotThrow(() => loadMailServerConfig(deployed(), { NIGHTMAIL_API_TRUSTED_PROXY: 'whatever' }));
});

test('rejects malformed ports and domains', () => {
  for (const port of ['0', '65536', '80a', '-1', '', '08080', '1.5']) {
    assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_SMTP_PORT: port }), /NIGHTMAIL_SMTP_PORT/, port);
    assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_API_PORT: port }), /NIGHTMAIL_API_PORT/, port);
  }
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_SMTP_PORT: '65535' }).smtpPort, 65535);
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_SMTP_PORT: '1' }).smtpPort, 1);
  for (const domain of ['', 'con espacio.test', '-raro.test', 'raro-.', 'a@b.test', 'ñ.test']) {
    assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_MAIL_DOMAIN: domain }), /NIGHTMAIL_MAIL_DOMAIN/, domain);
  }
});

test('the contract comes from contracts.json of that network, if missing or from another network it does not start', () => {
  assert.equal(readRegistryAddress(deployed()), REGISTRY);
  assert.throws(() => readRegistryAddress(operatorDir('undeployed')), /deploy-contracts/);
  const wrong = [
    { network: 'preprod', registry: { address: REGISTRY } },
    { network: 'undeployed' },
    { network: 'undeployed', registry: {} },
    { network: 'undeployed', registry: { address: REGISTRY.toUpperCase() } },
    { network: 'undeployed', registry: { address: REGISTRY.slice(2) } },
    { network: 'undeployed', registry: { address: `${REGISTRY}00` } },
    { network: 'undeployed', registry: { address: 7 } },
  ];
  for (const contracts of wrong) {
    assert.throws(() => readRegistryAddress(operatorDir('undeployed', contracts)), /does not describe a registry/, JSON.stringify(contracts));
  }
  assert.throws(() => readRegistryAddress(operatorDir('undeployed', '{roto')), SyntaxError);
});

test('readTokenContract: the test token of a test network (its mint is sponsored); none elsewhere or when absent', () => {
  const token = { address: '0b'.repeat(32), color: '0c'.repeat(32) };
  assert.deepEqual([...TEST_NETWORKS], ['undeployed', 'preprod']);
  assert.deepEqual(readTokenContract(operatorDir('undeployed', { network: 'undeployed', token, registry: { address: REGISTRY } })), token);
  assert.equal(readTokenContract(operatorDir('undeployed')), null, 'nothing deployed');
  assert.equal(readTokenContract(operatorDir('undeployed', { network: 'undeployed', registry: { address: REGISTRY } })), null, 'no token');
  assert.equal(readTokenContract(operatorDir('undeployed', { network: 'preprod', token })), null, 'another network');
  const mainnet = { ...operatorDir('mainnet', { network: 'mainnet', token }), network: 'mainnet' as never };
  assert.equal(readTokenContract(mainnet), null, 'not a test network: never a mint, whatever contracts.json says');
  for (const bad of [{ ...token, address: token.address.toUpperCase() }, { ...token, color: undefined }, { address: 7, color: token.color }]) {
    assert.throws(() => readTokenContract(operatorDir('undeployed', { network: 'undeployed', token: bad })), /malformed test token/, JSON.stringify(bad));
  }
});

test('createLogger: info and warnings always, debug only when asked', () => {
  const lines: string[] = [];
  const quiet = createLogger(false, (line) => lines.push(line));
  quiet.info('one');
  quiet.warn('two');
  quiet.debug('three');
  const verbose = createLogger(true, (line) => lines.push(line));
  verbose.debug('four');
  assert.deepEqual(lines, ['[mail] one', '[mail] WARN two', '[mail] debug four']);
  silentLogger.info('nothing');
  silentLogger.warn('nothing');
  silentLogger.debug('nothing');
});

test('NIGHTMAIL_LISTEN_HOST: 127.0.0.1 by default, 0.0.0.0 only inside a container, nothing else', () => {
  const container = () => true;
  const host = () => false;
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_LISTEN_HOST: '0.0.0.0' }, container).listenHost, '0.0.0.0');
  assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_LISTEN_HOST: '0.0.0.0' }, host), /only allowed inside a Docker container/);
  assert.equal(loadMailServerConfig(deployed(), { NIGHTMAIL_LISTEN_HOST: '127.0.0.1' }, host).listenHost, '127.0.0.1');
  assert.equal(loadMailServerConfig(deployed(), {}, container).listenHost, '127.0.0.1');
  for (const value of ['', 'localhost', '192.168.1.10', '::']) {
    assert.throws(() => loadMailServerConfig(deployed(), { NIGHTMAIL_LISTEN_HOST: value }, container), /NIGHTMAIL_LISTEN_HOST/, value);
  }
});

test('proof-of-work levels: NIGHTMAIL_POW_MIN_LEVEL and NIGHTMAIL_POW_MAX_LEVEL, 0 to 6, minimum not above maximum', () => {
  const levels = (env: Record<string, string>) => loadMailServerConfig(deployed(), env).powLevels;
  assert.deepEqual(levels({ NIGHTMAIL_POW_MIN_LEVEL: '3' }), { minLevel: 3, maxLevel: 4 });
  assert.deepEqual(levels({ NIGHTMAIL_POW_MAX_LEVEL: '0' }), { minLevel: 0, maxLevel: 0 });
  assert.deepEqual(levels({ NIGHTMAIL_POW_MIN_LEVEL: '', NIGHTMAIL_POW_MAX_LEVEL: '6' }), { minLevel: 0, maxLevel: 6 });
  for (const bad of ['7', '-1', '1.5', 'x', ' 2', '02']) {
    assert.throws(() => levels({ NIGHTMAIL_POW_MAX_LEVEL: bad }), /NIGHTMAIL_POW_MAX_LEVEL must be a level from 0 to 6/, bad);
  }
  assert.throws(() => levels({ NIGHTMAIL_POW_MIN_LEVEL: '5' }), /NIGHTMAIL_POW_MIN_LEVEL is above NIGHTMAIL_POW_MAX_LEVEL/);
});

test('with a shared folder the contract comes from the copy there, and the database stays where it was', () => {
  const keys = operatorDir('undeployed'); // the operator folder is not even readable by the server
  const shared = deployed();
  const mail = loadMailServerConfig(keys, { NIGHTMAIL_PAYER_SHARED_DIR: shared.dataDir });
  assert.equal(mail.registryAddress, REGISTRY);
  assert.equal(mail.databaseFile, path.join(path.dirname(path.dirname(keys.dataDir)), 'server', 'undeployed', `${REGISTRY}.sqlite`));
  assert.throws(() => loadMailServerConfig(keys, {}), /deploy-contracts/);
});
