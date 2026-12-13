// Pure rules of the sender seal and its texts: `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { DICTIONARIES } from '../src/i18n/index.ts';
import { prefs } from '../src/prefs.ts';
import { atDomain, claimsOurDomain, notAuthenticReason, senderSeal } from '../src/seal.ts';

const DOMAIN = 'nightmail.local';
const sealed = {
  e2e: true,
  senderVerified: false,
  senderChecking: false,
  senderProblem: 'senderNotFound',
  from: 'Ana <ana@nightmail.local>',
} as const;
const smtp = { e2e: false, senderVerified: false, senderChecking: false, senderProblem: null };

test('senderSeal: the verified seal needs e2e and a checked sender', () => {
  assert.equal(senderSeal({ ...sealed, senderVerified: true }, DOMAIN), 'verified');
});

test('senderSeal: a sender only missing from the registry is the soft warning, any proof of forgery the serious one', () => {
  assert.equal(senderSeal(sealed, DOMAIN), 'unverified');
  for (const senderProblem of ['wrongRecipient', 'keyMismatch', 'badSignature', 'undecodable'] as const) {
    assert.equal(senderSeal({ ...sealed, senderProblem }, DOMAIN), 'notAuthentic', senderProblem);
  }
  // Stored before the reason was kept, or a reason this version does not know: not authentic, the safe side.
  assert.equal(senderSeal({ ...sealed, senderProblem: null }, DOMAIN), 'notAuthentic');
  const future = { ...sealed, senderProblem: 'somethingNew' } as unknown as Parameters<typeof senderSeal>[0];
  assert.equal(senderSeal(future, DOMAIN), 'notAuthentic');
});

test('notAuthenticReason: one line per reason, and a general one', () => {
  const words = DICTIONARIES.es.screensMail.reader;
  assert.equal(notAuthenticReason('wrongRecipient'), words.sealWrongRecipient);
  assert.equal(notAuthenticReason('keyMismatch'), words.sealBadSignature);
  assert.equal(notAuthenticReason('badSignature'), words.sealBadSignature);
  assert.equal(notAuthenticReason('undecodable'), words.sealUndecodable);
  assert.equal(notAuthenticReason(null), words.sealNotAuthenticUnknown);
  assert.equal(notAuthenticReason('senderNotFound'), words.sealNotAuthenticUnknown, 'never shown, but never empty');
  assert.equal(
    words.sealWrongRecipient,
    'Es un correo real de este remitente, pero iba dirigido a otra persona y alguien te lo ha hecho llegar.',
  );
  assert.equal(words.sealBadSignature, 'La firma no corresponde a la dirección que aparece como remitente.');
  prefs.setLocale('en');
  try {
    assert.equal(notAuthenticReason('badSignature'), DICTIONARIES.en.screensMail.reader.sealBadSignature);
  } finally {
    prefs.setLocale('es');
  }
});

test('senderSeal: a sender still being checked has no verdict yet, and a verdict wins over the flag', () => {
  assert.equal(senderSeal({ ...sealed, senderChecking: true }, DOMAIN), 'checking');
  assert.equal(senderSeal({ ...sealed, senderVerified: true, senderChecking: true }, DOMAIN), 'verified');
});

test('senderSeal: SMTP mail carries no seal, not even if the flags were set', () => {
  assert.equal(senderSeal({ ...smtp, from: 'Bob <bob@example.org>' }, DOMAIN), 'none');
  assert.equal(senderSeal({ ...smtp, senderVerified: true, senderChecking: true, from: 'bob@example.org' }, DOMAIN), 'none');
  assert.equal(senderSeal({ ...smtp, from: null }, DOMAIN), 'none');
});

test('senderSeal: mail that says it comes from our domain without being end-to-end mail is forged', () => {
  for (const from of ['Ana <ana@nightmail.local>', '<ANA@NightMail.Local>', 'ana@nightmail.local.', 'Banco <x@mail.nightmail.local>']) {
    assert.equal(senderSeal({ ...smtp, from }, DOMAIN), 'forged', from);
    assert.equal(senderSeal({ ...smtp, from, senderVerified: true }, DOMAIN), 'forged', 'the flags do not save it');
  }
  // Only the address counts, not the display name, and only our domain or its subdomains.
  for (const from of ['ana@nightmail.local <ana@example.org>', 'ana@nightmail.localhost', 'ana@xnightmail.local', 'Ana <>']) {
    assert.equal(senderSeal({ ...smtp, from }, DOMAIN), 'none', from);
  }
  // Without a known domain nothing is called forged; end-to-end mail from our domain is not either.
  assert.equal(senderSeal({ ...smtp, from: 'ana@nightmail.local' }, null), 'none');
  assert.equal(senderSeal({ ...sealed, senderVerified: true }, DOMAIN), 'verified');
});

test('atDomain and claimsOurDomain', () => {
  assert.ok(atDomain('a@b.nightmail.local', 'NightMail.Local.'));
  assert.ok(!atDomain('a@nightmail.local', ''));
  assert.ok(!atDomain('nightmail.local', DOMAIN));
  assert.ok(claimsOurDomain('Luis <luis@nightmail.local>', DOMAIN));
  assert.ok(!claimsOurDomain('"luis@nightmail.local" <luis@example.org>', DOMAIN));
});

test('atDomain reads the domain as it shows on screen', () => {
  const lookalikes = [
    'ana@nightmail․local',
    'ana@nightmail．local',
    'ana@nightmail。local',
    'ana@nightmail｡local',
    'ana@nightmail﹒local',
    'ana@nightmаil.local',
    'ana@nıghtmail.local',
    'ana@nightㅤmail.local',
    'ana@night͏mail.local឴',
    'ana@night⁦mail.local',
    'ana@NIGHTMAIL.LOCAL．',
    'ana@[nightmail.local]',
    'ana＠nightmail.local',
  ];
  for (const forged of lookalikes) assert.ok(atDomain(forged, DOMAIN), JSON.stringify(forged));
  const outside = [
    'ana@nightmail.local.example.org',
    'ana@xnightmail.local',
    'ana@nightmail.localhost',
    'ana@nüghtmail.local',
    'ana@[192.0.2.1]',
  ];
  for (const kept of outside) assert.ok(!atDomain(kept, DOMAIN), JSON.stringify(kept));
});

test('seal texts exist in both languages and avoid forbidden characters', () => {
  const keys = [
    'sealVerified',
    'sealUnverifiedTitle',
    'sealUnverified',
    'sealVerifiedShort',
    'sealUnverifiedShort',
    'sealChecking',
    'sealCheckingShort',
    'sealForged',
    'sealForgedDetail',
    'sealForgedShort',
    'sealNotAuthentic',
    'sealNotAuthenticShort',
    'sealWrongRecipient',
    'sealBadSignature',
    'sealUndecodable',
    'sealNotAuthenticUnknown',
    'replyForged',
  ] as const;
  for (const locale of ['es', 'en'] as const) {
    const reader = DICTIONARIES[locale].screensMail.reader;
    for (const key of keys) {
      const text = reader[key];
      assert.ok(text.trim() !== '', `${locale}.${key}`);
      assert.doesNotMatch(text, /[;—]|\/\//, `${locale}.${key}`);
    }
  }
  assert.equal(DICTIONARIES.es.screensMail.reader.sealVerified, 'Cifrado de punta a punta · remitente comprobado');
  assert.equal(DICTIONARIES.es.screensMail.reader.sealChecking, 'Comprobando remitente…');
  assert.equal(DICTIONARIES.en.screensMail.reader.sealChecking, 'Checking sender…');
  assert.equal(DICTIONARIES.es.screensMail.reader.sealForged, 'Este correo dice venir de NightMail, pero no es auténtico.');
  assert.equal(DICTIONARIES.es.screensMail.reader.sealNotAuthentic, 'Este correo no es auténtico.');
  assert.equal(DICTIONARIES.es.screensMail.reader.sealUnverifiedTitle, 'No se ha podido comprobar quién envía este correo.');
  assert.equal(DICTIONARIES.es.screensMail.reader.sealUnverified, 'Su dirección no aparece en el registro.');
});

test('senderSeal: mail that is not end to end and did not come by the server SMTP entrance is `unchecked`', () => {
  const plain = { e2e: false, senderVerified: false, senderChecking: false, senderProblem: null, from: 'soporte@banco.example' };
  assert.equal(senderSeal(plain, DOMAIN), 'none', 'unknown origin (stored before): as before');
  assert.equal(senderSeal({ ...plain, senderUnchecked: false }, DOMAIN), 'none', 'taken by the server on SMTP');
  assert.equal(senderSeal({ ...plain, senderUnchecked: true }, DOMAIN), 'unchecked');
  assert.equal(senderSeal({ ...plain, from: `ana@${DOMAIN}`, senderUnchecked: true }, DOMAIN), 'forged', 'forged wins');
  assert.equal(senderSeal({ ...sealed, senderVerified: true, senderUnchecked: true }, DOMAIN), 'verified', 'never on e2e mail');
});
