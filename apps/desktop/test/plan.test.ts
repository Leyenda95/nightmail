// "Plan y cartera" page: which plan is shown and how each bono is labelled.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { BonoView } from '../src/bindings/BonoView.ts';
import { bonoParts, offerTitle, planKind, shownBonos } from '../src/payment.ts';

const bono = (paid: boolean, included: boolean, usableAt: number | null = null, n = 1): BonoView => ({ n, k: paid ? 1 : 0, paid, included, usableAt });

test('without confirmed bonos there is no plan, a pending payment does not change it yet', () => {
  assert.equal(planKind([]), 'none');
  assert.equal(planKind([bono(false, false)]), 'none');
  assert.equal(planKind([bono(true, false)]), 'none');
  assert.equal(planKind([bono(false, true)]), 'free');
  assert.equal(planKind([bono(false, true), bono(true, false)]), 'free');
  assert.equal(planKind([bono(false, true), bono(true, true)]), 'paid');
});

test('shownBonos: with a confirmed Night Plus bono the confirmed free one is not listed, pending ones always are', () => {
  const free = bono(false, true);
  const paid = bono(true, true);
  const paidPending = bono(true, false);
  const freePending = bono(false, false);
  assert.deepEqual(shownBonos([free]), [free]);
  assert.deepEqual(shownBonos([free, paidPending]), [free, paidPending]);
  assert.deepEqual(shownBonos([free, paid]), [paid]);
  assert.deepEqual(shownBonos([freePending, paid]), [freePending, paid]);
  assert.deepEqual(shownBonos([]), []);
});

test('shownBonos: several confirmed Night Plus bonos list only the latest one', () => {
  const p1 = bono(true, true, null, 1);
  const p2 = bono(true, true, null, 2);
  const p3 = bono(true, true, null, 3);
  const free = bono(false, true, null, 0);
  assert.deepEqual(shownBonos([p1, p2]), [p2]);
  assert.deepEqual(shownBonos([p2, p3, p1]), [p3]);
  assert.deepEqual(shownBonos([free, p1, p3, p2]), [p3]);
  const pending = bono(true, false, null, 4);
  assert.deepEqual(shownBonos([p1, p2, pending]), [p2, pending]);
  assert.deepEqual(shownBonos([pending, p1]), [pending, p1]);
});

test('the offer: choose without a plan, switch to paid with the free one and, with the paid one, folded (no title)', () => {
  assert.equal(offerTitle('none'), 'Elige un plan');
  assert.equal(offerTitle('free'), 'Pasar a Night Plus');
  assert.equal(offerTitle('paid'), null);
});

test('a confirmed bono: title without counters, no tag and nothing to abandon', () => {
  const p = bonoParts(bono(true, true));
  assert.equal(p.kind, 'de pago');
  assert.equal(p.title, 'Bono Night Plus');
  assert.equal(p.state, null);
  assert.equal(p.srOnly, 'Confirmado.');
  assert.equal(p.tone, 'exito');
  assert.equal(p.icon, 'checkmark-circle');
  assert.equal(p.abandon, null);
});

// The button says "Cancelar". The dialog says what is cancelled.
test('a pending bono: "pendiente", the "Cancelar" button and its dialog depending on payment or request', () => {
  const paid = bonoParts(bono(true, false));
  assert.equal(paid.state, 'pendiente');
  assert.equal(paid.tone, 'atencion');
  assert.equal(paid.icon, 'espera');
  assert.deepEqual(paid.abandon, {
    button: 'Cancelar',
    label: 'Cancelar el pago pendiente del bono Night Plus',
    title: '¿Cancelar este pago pendiente?',
    note: 'Si ya se pagó y aún puede completarse, no se podrá cancelar.',
    yes: 'Sí, cancelar el pago',
  });
  const free = bonoParts(bono(false, false));
  assert.equal(free.kind, 'gratis');
  assert.equal(free.title, 'Bono gratis');
  assert.deepEqual(free.abandon, {
    button: 'Cancelar',
    label: 'Cancelar la petición pendiente del bono gratis',
    title: '¿Cancelar esta petición pendiente?',
    note: 'Si la petición ya se aceptó y aún puede completarse, no se podrá cancelar.',
    yes: 'Sí, cancelar la petición',
  });
});

