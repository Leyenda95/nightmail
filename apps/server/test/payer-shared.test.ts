import { test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { loadOperatorPaths } from '../src/config.ts';
import { publishContracts } from '../src/payer/shared.ts';
import { tempDir } from './temp-dir.ts';

test('the shared and issuer folders default to the operator folder and must be absolute', () => {
  const config = { dataDir: '/app/.data/operator/preprod' };
  assert.deepEqual(loadOperatorPaths(config, {}), { sharedDir: config.dataDir, issuerDir: config.dataDir });
  assert.deepEqual(loadOperatorPaths(config, { NIGHTMAIL_PAYER_SHARED_DIR: '/run/nightmail-payer/', NIGHTMAIL_ISSUER_DIR: '/app/.data/server/preprod/issuer' }),
    { sharedDir: '/run/nightmail-payer/', issuerDir: '/app/.data/server/preprod/issuer' });
  assert.throws(() => loadOperatorPaths(config, { NIGHTMAIL_ISSUER_DIR: 'issuer' }), /absolute/);
});

test('the payer copies contracts.json to the shared folder, 0640, and only when it is another folder', (t) => {
  const root = tempDir(t);
  const operator = path.join(root, 'operator');
  const shared = path.join(root, 'shared');
  mkdirSync(operator);
  mkdirSync(shared);
  assert.equal(publishContracts(operator, shared), false, 'no contracts.json yet');
  writeFileSync(path.join(operator, 'contracts.json'), '{"network":"preprod"}\n');
  writeFileSync(path.join(operator, 'seed'), 'secret');
  assert.equal(publishContracts(operator, operator), false);
  assert.equal(publishContracts(operator, shared), true);
  assert.equal(readFileSync(path.join(shared, 'contracts.json'), 'utf8'), '{"network":"preprod"}\n');
  assert.equal(statSync(path.join(shared, 'contracts.json')).mode & 0o777, 0o640);
  assert.equal(existsSync(path.join(shared, 'seed')), false, 'nothing else is copied');
  writeFileSync(path.join(operator, 'contracts.json'), '{"network":');
  assert.throws(() => publishContracts(operator, shared), SyntaxError);
  assert.equal(readFileSync(path.join(shared, 'contracts.json'), 'utf8'), '{"network":"preprod"}\n', 'a damaged file never replaces the copy');
});
