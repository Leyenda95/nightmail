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
import { copyChoice, copyEndLines, copyReminder, copyRunLine, lastCopyLine, pairingGoes, pairingLine, spacedCode } from '../src/screens/devices.ts';

const DAY = 86_400;
const NOW = 1_900_000_000;
const MB = 1024 * 1024;
const copies: CopiesView = { running: null, last: null, lastCopy: null, hasHistory: true, remind: false, unfinished: false };
const end = (task: CopyTask, more: Partial<CopyEnd> = {}): CopyEnd => ({ task, error: null, added: 0, known: 0, noAddress: 0, ...more });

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
  assert.equal(copyEndLines(end('export'))?.tone, 'exito');
  assert.deepEqual(copyEndLines(end('import', { added: 12 })), { tone: 'exito', lines: ['Se han añadido 12 mensajes.'] });
  assert.deepEqual(copyEndLines(end('import', { known: 4 }))?.lines, ['Este equipo ya tenía todo el correo de la copia.']);
  const out = copyEndLines(end('download', { added: 1, noAddress: 2 }));
  assert.equal(out?.tone, 'atencion');
  assert.match(out?.lines[1] ?? '', /fuera 2 mensajes/);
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
  for (const locale of LOCALES) {
    try {
      prefs.setLocale(locale);
      for (const phase of phases) {
        for (const role of ['new', 'old'] as const) assert.ok(pairingLine({ role, phase, code: null }, false).trim(), `${locale} ${phase} ${role}`);
      }
      assert.ok(t().settings.devices.forgetWarning.trim());
    } finally {
      prefs.setLocale('es');
    }
  }
  assert.deepEqual(phases.filter((phase) => pairingGoes({ role: 'new', phase, code: null })), ['waiting', 'compare', 'copying']);
  assert.equal(pairingGoes(null), false);
  const copying = { role: 'old', phase: 'copying', code: null } as const;
  assert.notEqual(pairingLine(copying, true), pairingLine(copying, false), 'sent, and not yet there');
  // Each side is told the button of the other.
  assert.match(pairingLine({ role: 'new', phase: 'waiting', code: null }, false), new RegExp(t().settings.devices.pair.isOld));
  assert.match(pairingLine({ role: 'old', phase: 'waiting', code: null }, false), new RegExp(t().settings.devices.pair.isNew));
  assert.equal(spacedCode('004913'), '004 913');
});

test('making a profile says that the 24 words do not bring the history back', () => {
  assert.match(t().onboarding.welcome.showPhrase.history, /no tu historial/);
});
