// Pure rules of the reader and guards on how mail is painted: `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';
import { t } from '../src/i18n/index.ts';
import { bodyKind, canToggle, focusTarget, usableText } from '../src/reader.ts';

const base = { unreadable: false, hasHtml: false, hasText: false, asText: false };

test('bodyKind: HTML on the paper, without HTML the text, with nothing the empty notice', () => {
  assert.equal(bodyKind({ ...base, hasHtml: true, hasText: true }), 'papel');
  assert.equal(bodyKind({ ...base, hasHtml: true }), 'papel');
  assert.equal(bodyKind({ ...base, hasText: true }), 'texto');
  assert.equal(bodyKind(base), 'vacio');
});

test('bodyKind: "Ver como texto" only changes something if there is text to show', () => {
  assert.equal(bodyKind({ ...base, hasHtml: true, hasText: true, asText: true }), 'texto');
  assert.equal(bodyKind({ ...base, hasHtml: true, asText: true }), 'papel');
  assert.equal(bodyKind({ ...base, hasText: true, asText: true }), 'texto');
  assert.equal(bodyKind({ ...base, asText: true }), 'vacio');
});

test('bodyKind: an unreadable message shows no body, whatever it carries', () => {
  assert.equal(bodyKind({ ...base, unreadable: true }), 'ilegible');
  assert.equal(bodyKind({ unreadable: true, hasHtml: true, hasText: true, asText: true }), 'ilegible');
});

test('canToggle: the toggle button only exists with both versions and a readable message', () => {
  assert.equal(canToggle({ ...base, hasHtml: true, hasText: true }), true);
  assert.equal(canToggle({ ...base, hasHtml: true, hasText: true, asText: true }), true);
  assert.equal(canToggle({ ...base, hasHtml: true }), false);
  assert.equal(canToggle({ ...base, hasText: true }), false);
  assert.equal(canToggle(base), false);
  assert.equal(canToggle({ unreadable: true, hasHtml: true, hasText: true, asText: false }), false);
});

test('usableText: the text as is, or nothing if missing or blank', () => {
  assert.equal(usableText('  hola\n'), '  hola\n');
  assert.equal(usableText(''), null);
  assert.equal(usableText(' \n\t '), null);
  assert.equal(usableText(null), null);
});

test('focusTarget: with mail in view focus goes to the body (Page Down scrolls it), otherwise it stays on the reader', () => {
  assert.equal(focusTarget('papel'), 'cuerpo');
  assert.equal(focusTarget('texto'), 'cuerpo');
  assert.equal(focusTarget('ilegible'), 'lector');
  assert.equal(focusTarget('vacio'), 'lector');
  assert.equal(focusTarget(null), 'lector');
});

// ---- Guards: a mail's HTML can only reach the screen through the reader's sandbox iframe.

/** All the sources in `src/` (without the generated types), with their relative path. */
function sources(dir = new URL('../src/', import.meta.url), prefix = ''): [name: string, text: string][] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    if (entry.isDirectory()) return entry.name === 'bindings' ? [] : sources(new URL(`${entry.name}/`, dir), `${prefix}${entry.name}/`);
    return /\.tsx?$/.test(entry.name) ? [[prefix + entry.name, readFileSync(new URL(entry.name, dir), 'utf8')] as [string, string]] : [];
  });
}

test("there is only one iframe in the app: the reader's, with an empty sandbox, no permissions and only srcDoc", () => {
  const frames = sources().flatMap(([name, text]) => (text.match(/<iframe\b[^>]*>/g) ?? []).map((tag) => ({ name, tag })));
  assert.equal(frames.length, 1, JSON.stringify(frames));
  const [{ name, tag }] = frames as [{ name: string; tag: string }];
  assert.equal(name, 'screens/Reader.tsx');
  // `sandbox=""`: no scripts, no same origin, no forms, no new windows and no navigating the window.
  assert.match(tag, /\ssandbox=""/);
  assert.doesNotMatch(tag, /allow/i);
  assert.doesNotMatch(tag, /\ssrc=/);
  assert.match(tag, /\ssrcDoc=\{srcDoc\}/);
});

test('the iframe srcDoc only comes from the sanitizer + buildSrcDoc', () => {
  const reader = sources().find(([name]) => name === 'screens/Reader.tsx')?.[1] ?? '';
  // A single `srcDoc` factory in the reader, and it receives what the sanitiser returns (`html: clean`).
  assert.equal(reader.match(/\bcleanToSrcDoc\(/g)?.length, 1);
  assert.equal(reader.match(/\bsanitizeHtml\(/g)?.length, 1);
  assert.match(reader, /\{ html: clean, [^}]*\} = sanitizeHtml\(/);
  assert.match(reader, /cleanToSrcDoc\(clean\)/);
});

test('no screen injects HTML on its own (no dangerouslySetInnerHTML nor innerHTML with outside content)', () => {
  const all = sources();
  assert.ok(all.length > 30, 'the sources were not read');
  const inner = all.filter(([, text]) => /dangerouslySetInnerHTML|\.innerHTML\s*=|\.outerHTML\s*=|insertAdjacentHTML|document\.write|createContextualFragment|\.srcdoc\s*=|createElement\(\s*['"`](?:iframe|frame|object|embed)['"`]/i.test(text)).map(([name]) => name);
  // The only exception: the icon markup, from the files of design/icons bundled with the app.
  assert.deepEqual(inner, ['components/Icon.tsx']);
});

// The date the sender signed against the arrival. More than 48 h apart, either way, the reader says so.
test('a signed date far from the arrival is noticed, a near one or none is not', async () => {
  const { signedFarFromArrival, SIGNED_DATE_GAP_SECS } = await import('../src/format.ts');
  const arrival = 1_800_000_000;
  assert.equal(signedFarFromArrival(null, arrival), false, 'SMTP mail, or a sender not checked');
  assert.equal(signedFarFromArrival(arrival - 60, arrival), false);
  assert.equal(signedFarFromArrival(arrival - SIGNED_DATE_GAP_SECS, arrival), false, 'exactly 48 h');
  assert.equal(signedFarFromArrival(arrival - SIGNED_DATE_GAP_SECS - 1, arrival), true, 'held back');
  assert.equal(signedFarFromArrival(arrival + SIGNED_DATE_GAP_SECS + 1, arrival), true, 'from the future');
});

test('a received mail shows one date: the one its sender signed, or the arrival without one', async () => {
  const { mailDate } = await import('../src/format.ts');
  assert.equal(mailDate({ signedAt: 100, receivedAt: 160 }), 100);
  assert.equal(mailDate({ signedAt: null, receivedAt: 160 }), 160);
  const reader = readFileSync(new URL('../src/screens/Reader.tsx', import.meta.url), 'utf8');
  assert.equal(reader.match(/nm-meta__fecha/g)?.length, 1);
});

// The reader's own marks sit in the header, never inside the sender's paper.
test('the reader frames the paper and keeps the seal in its own header, under the addresses', () => {
  const reader = readFileSync(new URL('../src/screens/Reader.tsx', import.meta.url), 'utf8');
  assert.match(reader, /<p className="nm-papel__cab" aria-hidden="true">/);
  const header = reader.slice(reader.indexOf('<header className="nm-lector__cab">'), reader.indexOf('</header>'));
  assert.match(header, /<\/dl>\s*<\/div>\s*<SenderMark live=\{live\} domain=\{domain\} \/>/);
  assert.equal(reader.match(/<SenderMark /g)?.length, 1, 'nowhere else');
  // Mail from outside NightMail: a short mark and an «i» with the explanation.
  assert.match(reader, /<span>\{words\.sealPlainShort\}<\/span>\s*<InfoTip label=\{words\.sealPlainInfo\} text=\{words\.sealPlain\} \/>/);
  // «Llegó sin cifrar» is always in sight, not only behind the «i», and the «i» cannot be read as end to end.
  const words = t().screensMail.reader;
  assert.equal(words.sealPlainShort, 'Remitente externo · Llegó sin cifrar');
  assert.match(words.sealPlain, /llegó sin cifrar: no va cifrado de extremo a extremo/);
  assert.doesNotMatch(words.sealPlain, /solo para ti|servidor/);
});
