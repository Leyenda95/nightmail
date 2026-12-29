// What the «Tus equipos» and «Copia del historial» cards say (screens/devices.ts), in both languages.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { CopiesView } from '../src/bindings/CopiesView.ts';
import type { CopyEnd } from '../src/bindings/CopyEnd.ts';
import type { CopyTask } from '../src/bindings/CopyTask.ts';
import type { PairPhase } from '../src/bindings/PairPhase.ts';
import { t } from '../src/i18n/index.ts';
import { LOCALES, prefs } from '../src/prefs.ts';
import { readFileSync } from 'node:fs';
import { afterLeaving, leaveSignedOut, takeSignedOutNotice } from '../src/signedOut.ts';
import { copyChoice, copyEndLines, copyReminder, copyRunLine, lastCopyLine, offersPairing, pairingGoes, pairingLine, spacedCode } from '../src/screens/devices.ts';

const DAY = 86_400;
const NOW = 1_900_000_000;
const MB = 1024 * 1024;
const copies: CopiesView = { running: null, last: null, lastCopy: null, hasHistory: true, remind: false, unfinished: false };
const end = (task: CopyTask, more: Partial<CopyEnd> = {}): CopyEnd => ({ task, error: null, added: 0, known: 0, noAddress: 0, madeAt: null, ...more });

test('the last copy, in whole days, and never a negative number if the clock was moved', () => {
  const line = (ago: number) => lastCopyLine({ at: NOW - ago, kind: 'file' }, NOW);
  assert.equal(lastCopyLine(null, NOW), 'Todavía no has hecho ninguna copia.');
  assert.equal(line(0), 'Última copia: hoy.');
  assert.equal(line(-5 * DAY), 'Última copia: hoy.');
  assert.equal(line(DAY), 'Última copia: hace 1 día.');
  assert.equal(line(3 * DAY + 5), 'Última copia: hace 3 días.');
});

test('the reminder comes from the core, and says whether there never was a copy', () => {
  assert.equal(copyReminder(null), null);
  assert.equal(copyReminder(copies), null);
  assert.match(copyReminder({ ...copies, remind: true }) ?? '', /ninguna copia/);
  assert.match(copyReminder({ ...copies, remind: true, lastCopy: { at: 1, kind: 'file' } }) ?? '', /más de 30 días/);
});

test('a job says what it is doing, and its percentage only while something travels', () => {
  assert.equal(copyRunLine({ task: 'upload', done: 0, total: 0 }), 'Preparando la copia…');
  assert.equal(copyRunLine({ task: 'upload', done: 1, total: 3 }), 'Subiendo: 33 %');
  assert.equal(copyRunLine({ task: 'pairSend', done: 3, total: 3 }), 'Subiendo: 100 %');
  assert.equal(copyRunLine({ task: 'download', done: 1, total: 2 }), 'Bajando: 50 %');
  assert.equal(copyRunLine({ task: 'pairFetch', done: 2, total: 2 }), 'Añadiendo el correo a este equipo…');
});

test('how a job ended: what came, what stayed out, and nothing for one that was stopped', () => {
  assert.equal(copyEndLines(null), null);
  assert.equal(copyEndLines(end('import', { error: { code: 'copyStopped' } })), null);
  assert.equal(copyEndLines(end('pairSend')), null, 'the pairing says it');
  assert.equal(copyEndLines(end('pairFetch', { added: 10 })), null, 'what came from the other device is not counted as a copy');
  assert.equal(copyEndLines(end('pairFetch', { error: { code: 'copyTooLarge', maxBytes: MB } })), null, 'nor its failure');
  assert.equal(copyEndLines(end('export'))?.tone, 'exito');
  assert.deepEqual(copyEndLines(end('import', { added: 12 })), { tone: 'exito', lines: ['Se han añadido 12 mensajes.'] });
  assert.deepEqual(copyEndLines(end('import', { known: 4 }))?.lines, ['Este equipo ya tenía todo el correo de la copia.']);
  const out = copyEndLines(end('download', { added: 1, noAddress: 2 }));
  assert.equal(out?.tone, 'atencion');
  assert.match(out?.lines[1] ?? '', /fuera 2 mensajes/);
  // The date sealed in the copy is said, and an older copy than the last one uploaded is refused.
  const dated = copyEndLines(end('download', { added: 1, madeAt: 1_797_000_000 }));
  assert.equal(dated?.lines.length, 2);
  assert.match(dated?.lines[1] ?? '', /^La copia se hizo el /);
  assert.match(copyEndLines(end('download', { error: { code: 'copyOlder' } }))?.lines[0] ?? '', /más antigua que la última que subiste/);
  // A copy in the format of an earlier version says so, in one sentence (it used to say «más nueva»).
  assert.deepEqual(copyEndLines(end('import', { error: { code: 'copyOutdated' } }))?.lines, ['Esa copia se hizo con una versión anterior de NightMail y ya no se puede abrir.']);
  const failed = copyEndLines(end('upload', { error: { code: 'copyTooLarge', maxBytes: 256 * MB } }));
  assert.equal(failed?.tone, 'error');
  assert.match(failed?.lines[0] ?? '', /tamaño máximo/);
});

test('what does not fit on the server cannot be chosen, and it says what to do instead', () => {
  const size = { whole: 300 * MB, withoutAttachments: 20 * MB };
  assert.deepEqual(copyChoice(size, null), { whole: true, short: true, note: null }, 'a file has no maximum');
  assert.deepEqual(copyChoice(size, 300 * MB), { whole: true, short: true, note: null });
  const without = copyChoice(size, 256 * MB);
  assert.deepEqual([without.whole, without.short], [false, true]);
  assert.match(without.note ?? '', /256\.0 MB.*archivo/);
  const neither = copyChoice(size, 10 * MB);
  assert.deepEqual([neither.whole, neither.short], [false, false]);
  assert.match(neither.note ?? '', /incluso sin/);
});

test('every step of a pairing has its sentence for each of the two devices, in both languages', () => {
  const phases: PairPhase[] = ['waiting', 'compare', 'copying', 'done', 'cancelled', 'failed'];
  const view = (role: 'new' | 'old', phase: PairPhase, peerConfirmed = false, uploaded = false) => ({ role, phase, code: null, peerConfirmed, uploaded });
  for (const locale of LOCALES) {
    try {
      prefs.setLocale(locale);
      for (const phase of phases) {
        for (const role of ['new', 'old'] as const) assert.ok(pairingLine(view(role, phase)).trim(), `${locale} ${phase} ${role}`);
      }
      for (const text of [t().settings.devices.thisDevice, t().settings.devices.signOut, t().settings.devices.signOutTitle('Portátil'), t().settings.devices.signOutText, t().settings.devices.signOutOthers, t().settings.devices.signOutOthersTitle, t().settings.devices.signOutOthersText, t().settings.devices.signOutOthersYes]) assert.ok(text.trim(), locale);
    } finally {
      prefs.setLocale('es');
    }
  }
  assert.deepEqual(phases.filter((phase) => pairingGoes(view('new', phase))), ['waiting', 'compare', 'copying']);
  assert.equal(pairingGoes(null), false);
  const s = t().settings.devices.pair;
  // After «Coinciden»: the other one first, then the history, and on the server only once it is there.
  assert.equal(pairingLine(view('new', 'copying')), s.waitingConfirm);
  assert.equal(pairingLine(view('new', 'copying', true)), s.waitingUpload);
  assert.equal(pairingLine(view('new', 'copying', true, true)), s.fetching);
  assert.equal(pairingLine(view('old', 'copying')), s.uploading);
  assert.equal(pairingLine(view('old', 'copying', true)), s.uploading);
  assert.equal(pairingLine(view('old', 'copying', false, true)), s.uploadedWaiting);
  assert.equal(pairingLine(view('old', 'copying', true, true)), s.uploadedArrival);
  assert.match(s.waitingConfirm, /Esperando la confirmación en el otro equipo/);
  assert.equal(spacedCode('004913'), '004 913');
});

test('signing a device out names it and says that it deletes the profile and its mail there, and «Este equipo» is named', () => {
  const s = t().settings.devices;
  assert.equal(s.signOut, 'Cerrar sesión');
  assert.equal(s.signOutTitle('Portátil'), '¿Cerrar la sesión de Portátil?');
  // One sentence that promises no more than it does.
  assert.equal(s.signOutText, 'Ese equipo borrará el perfil y su correo cuando se conecte, pero si está en otras manos esto no lo protege.');
  assert.equal(s.signOutOthers, 'Cerrar las demás sesiones');
  assert.equal(s.signOutOthersTitle, '¿Cerrar todas las demás sesiones?');
  assert.equal(s.signOutOthersText, 'Esos equipos borrarán el perfil y su correo cuando se conecten, pero si alguno está en otras manos esto no lo protege.');
  assert.equal(s.signOutOthersYes, 'Cerrar sesiones');
  assert.equal(s.thisDevice, 'Este equipo');
  try {
    prefs.setLocale('en');
    assert.equal(t().settings.devices.signOutTitle('Laptop'), 'Sign out Laptop?');
    assert.match(t().settings.devices.signOutText, /when it connects, but .* does not protect it\.$/);
    assert.equal(t().settings.devices.signOut, 'Sign out');
  } finally {
    prefs.setLocale('es');
  }
});

test('signed out from another device: the UI starts again only once the core removed the profile, and asks once', async () => {
  assert.deepEqual(afterLeaving({ kind: 'switched', error: null }), { opened: true, error: null });
  assert.deepEqual(afterLeaving(null), { opened: false, error: null });
  assert.deepEqual(afterLeaving({ kind: 'deleted' }), { opened: false, error: null });
  let asked = 0;
  const opened: unknown[] = [];
  const leave = () => {
    asked += 1;
    return Promise.resolve({ kind: 'switched', error: null } as const);
  };
  await Promise.all([leaveSignedOut(leave, (e) => opened.push(e)), leaveSignedOut(leave, (e) => opened.push(e))]);
  assert.equal(asked, 1, 'the event twice asks once');
  assert.deepEqual(opened, [null]);
  // Refused by the core (it did not hear it): nothing starts again.
  await leaveSignedOut(() => Promise.reject(new Error('invalidInput')), (e) => opened.push(e));
  assert.deepEqual(opened, [null]);
});

test('signed out from another device: the next screens say it once, and only once the profile is gone', async () => {
  takeSignedOutNotice();
  await leaveSignedOut(() => Promise.resolve({ kind: 'switched', error: { code: 'storage' } } as const), () => undefined);
  assert.equal(takeSignedOutNotice(), false, 'the deletion failed: the same profile opens again');
  await leaveSignedOut(() => Promise.resolve({ kind: 'switched', error: null } as const), () => undefined);
  assert.equal(takeSignedOutNotice(), true);
  assert.equal(takeSignedOutNotice(), false, 'once');
  assert.equal(t().onboarding.accounts.signedOut, 'Tu sesión se ha cerrado desde otro dispositivo.');
  prefs.setLocale('en');
  assert.equal(t().onboarding.accounts.signedOut, 'Your session was closed from another device.');
  prefs.setLocale('es');
  const app = readFileSync(new URL('../src/App.tsx', import.meta.url), 'utf8');
  assert.match(app, /takeSignedOutNotice\(\)/);
  assert.match(app, /<Dialogo\s+title=\{t\(\)\.onboarding\.accounts\.signedOut\}/, 'a dialog: a strip went unseen');
  assert.doesNotMatch(app, /signedOut[^\n]*name/, 'no profile name');
  const unlock = readFileSync(new URL('../src/screens/Welcome.tsx', import.meta.url), 'utf8');
  assert.match(unlock, /code === 'signedOut'/, 'an unlock refused for it leaves at once, without the mailbox');
});

test('passing the history is offered only to a device with another one listed and no history of its own', () => {
  const other = { id: 'ab', name: 'Portátil', lastSeen: 1 };
  assert.equal(offersPairing({ others: [other], ownHistory: false }), true);
  assert.equal(offersPairing({ others: [other], ownHistory: true }), false, 'evidently not the new one');
  assert.equal(offersPairing({ others: [], ownHistory: false }), false, 'nobody to pass it from');
  assert.equal(offersPairing({ others: [], ownHistory: true }), false);
  const card = readFileSync(new URL('../src/screens/DevicesCard.tsx', import.meta.url), 'utf8');
  assert.match(card, /pairing === null && !offersPairing\(state\.devices\)\) return null/, 'nothing in its place');
});

test('«Cerrar las demás sesiones» sits in this device\'s row, not at the end of the list', () => {
  const card = readFileSync(new URL('../src/screens/DevicesCard.tsx', import.meta.url), 'utf8');
  const row = card.indexOf('{s.thisDevice}');
  const button = card.indexOf('{s.signOutOthers}');
  const list = card.indexOf('{others.map(');
  assert.ok(row > 0 && button > row && button < list, 'right after «Este equipo», before the other devices');
  assert.equal(card.split('{s.signOutOthers}').length, 2, 'only there');
});

// The pairing dialog appears by itself, so a stray Enter or Space must never press «Coinciden».
test('the pairing dialog opens with the focus on the harmless button, not on «Coinciden»', () => {
  const dialogo = readFileSync(new URL('../src/components/Dialogo.tsx', import.meta.url), 'utf8');
  // Right after opening: showModal() alone would focus the first control.
  assert.match(dialogo, /const close = openDialog\(dialog\);\s*focusInitial\(dialog\);/);
  assert.match(dialogo, /querySelector<HTMLElement>\('\[data-foco-inicial\]'\)\?\.focus\(\)/);
  const card = readFileSync(new URL('../src/screens/DevicesCard.tsx', import.meta.url), 'utf8');
  const state = card.slice(card.indexOf('export function PairingState('));
  const same = state.indexOf('{s.same}');
  const marked = state.indexOf('data-foco-inicial=');
  const harmless = state.indexOf('s.different : going ? s.cancel : s.close');
  assert.ok(same > 0 && marked > same && harmless > marked, 'the action stays on the left, the marked button is the second one');
  assert.equal(card.split('data-foco-inicial=').length, 2, 'only one button is marked');
  assert.doesNotMatch(state.slice(state.lastIndexOf('<button', same), same), /data-foco-inicial|ref=|autoFocus/, '«Coinciden» never asks for the focus');
  assert.match(state, /<button ref=\{harmless\} type="button" className=\{BUTTON\} data-foco-inicial=\{inCard \? undefined : ''\} onClick=\{close\}>/);
  // With the dialog already open, the code arriving moves the focus to it as well.
  assert.match(state, /useEffect\(\(\) => \{\s*if \(comparing && !inCard\) harmless\.current\?\.focus\(\);\s*\}, \[comparing, inCard\]\);/);
});

// The copy in a file opens with the profile's keys, which come from the 24 words or the passkey, and the text says so.
test('the copy says what opens it and that it must not be kept next to the words, in both languages', () => {
  try {
    prefs.setLocale('es');
    assert.match(t().settings.copies.text, /^Ni las 24 palabras ni tu passkey recuperan tu historial: /);
    assert.match(t().settings.copies.more, / Se abre con cualquiera de las dos, así que no la guardes junto a las palabras\.$/);
    prefs.setLocale('en');
    assert.match(t().settings.copies.text, /^Neither the 24 words nor your passkey recover your history: /);
    assert.match(t().settings.copies.more, / It opens with either of them, so do not keep it next to the words\.$/);
  } finally {
    prefs.setLocale('es');
  }
});

test('signing out asks for the password, and the dangerous commands carry the language of the system dialog', () => {
  const card = readFileSync(new URL('../src/screens/DevicesCard.tsx', import.meta.url), 'utf8');
  const dialog = card.slice(card.indexOf('function SignOutDialog'), card.indexOf('/** A destructive question'));
  assert.match(dialog, /type="password"/);
  assert.match(dialog, /api\.forgetOtherDevices\(typed\)/);
  assert.match(dialog, /api\.forgetDevice\(which\.id, typed\)/);
  assert.match(dialog, /setPassword\(''\);\s+const done = await run/, 'out of state before it is sent');
  // The action on the left, the harmless button after it.
  assert.ok(dialog.indexOf('type="submit"') < dialog.indexOf('{s.cancel}'));
  const api = readFileSync(new URL('../src/api.ts', import.meta.url), 'utf8');
  for (const command of ['forget_device', 'forget_other_devices', 'confirm_pairing', 'delete_server_copy']) {
    assert.match(api, new RegExp(`'${command}', \\{[^}]*lang: currentLocale\\(\\)`), command);
  }
  assert.match(api, /'forget_device', \{ id, password,/);
  assert.match(api, /'forget_other_devices', \{ password,/);
});
