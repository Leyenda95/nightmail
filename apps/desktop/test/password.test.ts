// Password rules (creating and changing) and where each error goes when changing it.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { describeError } from '../src/errors.ts';
import {
  changeErrorPlace,
  changeProblem,
  mismatchText,
  notChangedText,
  pairMismatch,
  pairReady,
  refusesPassword,
  weakText,
  weakTexts,
} from '../src/screens/password.ts';

test('the pair: something typed and the same twice, the mismatch notice only once the repetition is typed', () => {
  assert.equal(pairReady('', ''), false);
  assert.equal(pairReady('a', ''), false);
  assert.equal(pairReady('a', 'b'), false);
  assert.equal(pairReady('caballo verde', 'caballo verde'), true);
  assert.equal(pairMismatch('abc', ''), false);
  assert.equal(pairMismatch('abc', 'ab'), true);
  assert.equal(pairMismatch('abc', 'abc'), false);
});

test('the notice under a weak password: why, and the same advice always', () => {
  const advice = ' Añade una o dos palabras más. Mejor si son poco comunes.';
  assert.equal(weakText('word'), `Una palabra sola es fácil de adivinar.${advice}`);
  assert.equal(weakText('similar'), `Se parece a una contraseña muy común.${advice}`);
  assert.equal(weakText('other'), `La contraseña no es lo bastante segura.${advice}`);
  // Room is kept for all of them, each one different.
  assert.equal(new Set(weakTexts()).size, 9);
  assert.ok(weakTexts().every((text) => text.endsWith(advice)));
  assert.ok(weakTexts().includes(weakText('sequence')));
});

test('change: what is missing is flagged on its field, in order', () => {
  const ok = { current: 'vieja', next: 'la nueva y larga', repeat: 'la nueva y larga' };
  assert.equal(changeProblem(ok, null), null);
  assert.deepEqual(changeProblem({ ...ok, current: '' }, null), { field: 'current', message: 'Escribe tu contraseña actual.' });
  assert.deepEqual(changeProblem({ ...ok, next: '', repeat: '' }, null), { field: 'next', message: 'Escribe la contraseña nueva.' });
  assert.deepEqual(changeProblem({ ...ok, repeat: '' }, null), { field: 'repeat', message: 'Repite la contraseña nueva.' });
  assert.deepEqual(changeProblem({ ...ok, repeat: 'nuev' }, null), { field: 'repeat', message: mismatchText() });
  assert.deepEqual(changeProblem({ ...ok, repeat: '' }, 'word'), { field: 'next', message: weakText('word') });
  assert.deepEqual(changeProblem({ current: 'igual igual', next: 'igual igual', repeat: 'igual igual' }, null), {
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
  for (const code of ['emptyPassword', 'weakPassword']) assert.equal(refusesPassword(code), true, code);
  for (const code of ['wrongPassword', 'storage', null]) assert.equal(refusesPassword(code), false, String(code));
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
