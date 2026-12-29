// The avatar of an address: always the same colour and initial, and the seven colours are all used.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { AVATAR_TONES, avatarInitial, avatarTone } from '../src/avatar.ts';

test('an address always has the same colour, however it is capitalised', () => {
  assert.equal(avatarTone('clara.vidal@nightmail.local'), avatarTone('  Clara.Vidal@NightMail.local '));
  for (const address of ['', 'a', 'ñandú@x.es', '😀@x.es']) {
    const tone = avatarTone(address);
    assert.ok(Number.isInteger(tone) && tone >= 1 && tone <= AVATAR_TONES, address);
  }
});

test('similar addresses spread over every colour', () => {
  const uses = new Map<number, number>();
  for (let i = 0; i < 700; i++) uses.set(avatarTone(`persona${i}@nightmail.local`), (uses.get(avatarTone(`persona${i}@nightmail.local`)) ?? 0) + 1);
  assert.equal(uses.size, AVATAR_TONES);
  for (const [tone, n] of uses) assert.ok(n > 50 && n < 160, `colour ${tone}: ${n} of 700`);
});

test('the initial is the first letter or figure of the address', () => {
  assert.equal(avatarInitial('clara.vidal@nightmail.local'), 'C');
  assert.equal(avatarInitial('"(sin dirección)"'), 'S');
  assert.equal(avatarInitial('_9b@x.es'), '9');
  assert.equal(avatarInitial('ñandú@x.es'), 'Ñ');
  assert.equal(avatarInitial(''), '');
  assert.equal(avatarInitial('…'), '');
});

test('every colour has its token and its rule', () => {
  const css = readFileSync(new URL('../src/styles/app.css', import.meta.url), 'utf8');
  const tokens = readFileSync(new URL('../../../design/brand/tokens.css', import.meta.url), 'utf8');
  for (let tone = 1; tone <= AVATAR_TONES; tone++) {
    assert.ok(css.includes(`.nm-avatar--${tone} { background: var(--nm-avatar-${tone}); }`), `${tone}`);
    assert.match(tokens, new RegExp(`--nm-avatar-${tone}: #`));
  }
});
