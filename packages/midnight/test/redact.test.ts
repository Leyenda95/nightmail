// Secret redaction against the shared vectors (packages/test-vectors/redact/redact.json), which the Rust core
// (apps/desktop/src-tauri/src/redact.rs) replays too.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { redact, registerSecret } from '../src/redact.ts';

type Vectors = { secrets: string[]; cases: { name: string; input: string; expected: string }[] };
const v: Vectors = JSON.parse(readFileSync(new URL('../../test-vectors/redact/redact.json', import.meta.url), 'utf8'));

test('redact: every shared vector gives the expected text, and redacting again changes nothing', () => {
  assert.ok(v.cases.length > 0);
  for (const secret of v.secrets) registerSecret(secret);
  for (const c of v.cases) {
    assert.equal(redact(c.input), c.expected, c.name);
    assert.equal(redact(c.expected), c.expected, `idempotent: ${c.name}`);
  }
});

test('registerSecret ignores an empty secret', () => {
  registerSecret('');
  assert.equal(redact('a b'), 'a b');
});
