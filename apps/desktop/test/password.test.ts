// Password rules (creating and changing) and where each error goes when changing it.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { describeError } from '../src/errors.ts';
import {
  changeErrorPlace,
  changeProblem,
  longEnough,
  MIN_PASSWORD_CHARS,
  mismatchText,
  notChangedText,
  pairMismatch,
  pairReady,
  shortText,
  strengthHint,
} from '../src/screens/password.ts';

test('the pair: long enough and typed the same twice, the mismatch notice only once the repetition is typed', () => {
  assert.equal(pairReady('', ''), false);
  assert.equal(pairReady('a', ''), false);
  assert.equal(pairReady('a', 'b'), false);
  assert.equal(pairReady('a', 'a'), false, 'too short');
  assert.equal(pairReady('123456789', '123456789'), false, '9 characters');
  assert.equal(pairReady('caballo verde', 'caballo verde'), true);
  assert.equal(pairReady('ñandú🦤ñandú', 'ñandú🦤ñandú'), true, 'characters, not UTF-16 units: 11');
  assert.equal(longEnough('🦤🦤🦤🦤🦤🦤🦤🦤🦤'), false, 'nine characters even if 18 UTF-16 units');
  assert.equal(shortText(''), null, 'nothing typed yet: no notice');
  assert.equal(shortText('corta'), 'Usa al menos 10 caracteres.');
  assert.equal(shortText('suficientemente larga'), null);
  assert.equal(MIN_PASSWORD_CHARS, 10);
  assert.match(strengthHint(), /^Al menos 10 caracteres\./);
  assert.equal(pairMismatch('abc', ''), false);
  assert.equal(pairMismatch('abc', 'ab'), true);
  assert.equal(pairMismatch('abc', 'abc'), false);
});

test('change: what is missing is flagged on its field, in order', () => {
  const ok = { current: 'vieja', next: 'la nueva y larga', repeat: 'la nueva y larga' };
  assert.equal(changeProblem(ok), null);
  assert.deepEqual(changeProblem({ ...ok, current: '' }), { field: 'current', message: 'Escribe tu contraseña actual.' });
  assert.deepEqual(changeProblem({ ...ok, next: '', repeat: '' }), { field: 'next', message: 'Escribe la contraseña nueva.' });
  assert.deepEqual(changeProblem({ ...ok, repeat: '' }), { field: 'repeat', message: 'Repite la contraseña nueva.' });
  assert.deepEqual(changeProblem({ ...ok, repeat: 'nuev' }), { field: 'repeat', message: mismatchText() });
  assert.deepEqual(changeProblem({ ...ok, next: 'corta', repeat: 'corta' }), { field: 'next', message: 'Usa al menos 10 caracteres.' });
  assert.deepEqual(changeProblem({ current: 'igual igual', next: 'igual igual', repeat: 'igual igual' }), {
    field: 'next',
    message: 'La contraseña nueva es igual a la actual.',
  });
});

test('change: a wrong current password goes to its field with the usual text', () => {
  const e = { code: 'wrongPassword' };
  assert.deepEqual(changeErrorPlace('wrongPassword', describeError(e)), {
    field: 'current',
    message: 'Contraseña incorrecta. Vuelve a intentarlo.',
  });
  assert.equal(changeErrorPlace('emptyPassword', describeError({ code: 'emptyPassword' })).field, 'next');
  assert.equal(changeErrorPlace('weakPassword', describeError({ code: 'weakPassword' })).field, 'next');
});

test('change: any other error goes apart and starts by saying the password has not changed', () => {
  for (const code of ['storage', 'insecureFiles', 'outOfMemory', 'notUnlocked', 'internal', 'tooManyAttempts']) {
    const placed = changeErrorPlace(code, describeError({ code, waitSecs: 30 }));
    assert.equal(placed.field, null, code);
    assert.ok(placed.message.startsWith(`${notChangedText()} `), code);
    assert.ok(placed.message.length > notChangedText().length + 10, code);
  }
});

test('the usual Spanish: no match and not changed', () => {
  assert.equal(mismatchText(), 'Las contraseñas no coinciden.');
  assert.equal(notChangedText(), 'No se ha cambiado la contraseña.');
});
