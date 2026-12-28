// Creating a profile: the choice of method and what a failed save leads to.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { ACCESS_METHODS, accessMethods, onlyOption, passkeyDevices, passkeyOff, phoneOff } from '../src/accessMethod.ts';
import { canSaveAgain } from '../src/createProfile.ts';
import { DICTIONARIES } from '../src/i18n/index.ts';

test('the method step is skipped only when there is a single method', () => {
  assert.equal(onlyOption(['phrase']), 'phrase');
  assert.equal(onlyOption(['phrase', 'passkey']), null, 'more than one: the user chooses');
  assert.equal(onlyOption([]), null);
  // The passkey is offered, although it may not be ready, except where it can never work.
  for (const phone of ['ready', 'bluetoothOff', 'noBluetooth'] as const) assert.deepEqual(accessMethods({ phone, key: false }), ['phrase', 'passkey'], phone);
  assert.deepEqual(accessMethods({ phone: 'unsupported', key: true }), ['phrase', 'passkey']);
  assert.deepEqual(accessMethods({ phone: 'unsupported', key: false }), ['phrase']);
});

test('where the passkey is kept: Bluetooth only stops the phone, and the passkey only when there is no key either', () => {
  for (const phone of ['bluetoothOff', 'noBluetooth'] as const) {
    assert.deepEqual(passkeyDevices({ phone, key: true }), ['phone', 'key']);
    assert.equal(phoneOff({ phone, key: true }), phone);
    assert.equal(passkeyOff({ phone, key: true }), null);
    assert.equal(passkeyOff({ phone, key: false }), phone);
  }
  assert.equal(phoneOff({ phone: 'ready', key: false }), null);
  // Only one place: its step is skipped.
  assert.equal(onlyOption(passkeyDevices({ phone: 'ready', key: false })), 'phone');
  assert.equal(onlyOption(passkeyDevices({ phone: 'unsupported', key: true })), 'key');
  assert.equal(onlyOption(passkeyDevices({ phone: 'ready', key: true })), null);
});

test('every method has its texts in both languages, and only the methods on offer', () => {
  for (const locale of ['es', 'en'] as const) {
    const { methods } = DICTIONARIES[locale].onboarding.welcome.method;
    assert.deepEqual(Object.keys(methods), [...ACCESS_METHODS], locale);
    for (const m of ACCESS_METHODS) assert.ok(methods[m].title !== '' && methods[m].text !== '', `${locale} ${m}`);
  }
});

test('the method goes between the menu and the first step of creating or restoring', () => {
  const welcome = readFileSync(new URL('../src/screens/Welcome.tsx', import.meta.url), 'utf8');
  const step = welcome.slice(welcome.indexOf('function WelcomeStep'));
  const method = step.indexOf('<MethodStep step={mode} passkey={passkey} onPick={pick} onBack={toMenu} />');
  const device = step.indexOf('<DeviceStep step={mode} passkey={passkey} onPick={setDevice} onBack={back} />');
  assert.ok(method > step.indexOf('<NetworkStep') && method < step.indexOf('<Create ') && method < step.indexOf('<Restore ') && method < device && device < step.indexOf('<WithPasskey '));
  assert.match(step, /if \(mode !== 'menu' && method === null\) \{/);
});

test('a failed save is retried with the same words, unless the words or the password no longer serve', () => {
  for (const code of ['storage', 'insecureFiles', 'outOfMemory', 'sessionBusy', 'internal', null]) {
    assert.equal(canSaveAgain(code), true, String(code));
  }
  for (const code of ['notFound', 'seedExists', 'emptyPassword', 'weakPassword']) assert.equal(canSaveAgain(code), false, code);
});
