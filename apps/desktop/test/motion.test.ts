// Motion polish: the first appearance of the lists, the inbox arrivals, the wrong-password shake and the balances that
// count. `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { mock, test } from 'node:test';
import { canCount, COUNT_MS, countBetween, easeOut } from '../src/countTo.ts';
import {
  ARRIVAL_ANIMATION, ARRIVAL_DOT_ANIMATION, ARRIVAL_FALLBACK_MS, arrivalEnds, arrivalMark, claimStagger, isArrival, lastStaggered,
  nextArrivals, NO_ARRIVALS, onceOrAfter, READER_ENTRY, resetStagger, SHAKE_ANIMATION, STAGGER_ANIMATION, STAGGER_FALLBACK_MS,
  STAGGER_ROWS, staggerEnds, staggerStyle,
} from '../src/motion.ts';
import { wrongPasswordShake } from '../src/screens/password.ts';

const read = (f: string) => readFileSync(new URL(`../src/${f}`, import.meta.url), 'utf8');
const css = read('styles/app.css').replace(/\/\*[\s\S]*?\*\//g, '');

test('first appearance: once per list and per run of the app (the views stay mounted)', () => {
  resetStagger();
  assert.equal(claimStagger('bandeja'), true);
  assert.equal(claimStagger('bandeja'), false, 'shown again: no second entrance');
  assert.equal(claimStagger('direcciones'), true, 'each list its own');
  assert.equal(claimStagger('direcciones'), false);
  resetStagger();
});

test('first appearance: the first ten rows wait their place, the rest enter with the tenth', () => {
  assert.equal(STAGGER_ROWS, 10);
  assert.equal(staggerStyle(false, 0), undefined);
  assert.deepEqual(staggerStyle(true, 0), { '--nm-i': 0 });
  assert.deepEqual(staggerStyle(true, 9), { '--nm-i': 9 });
  assert.deepEqual(staggerStyle(true, 25), { '--nm-i': 9 });
  assert.equal(lastStaggered(3), 2);
  assert.equal(lastStaggered(40), 9);
  // It ends with the entry of the last row that waits, not with another animation or another row's.
  const rows = Array.from({ length: 12 }, () => ({}));
  const list = { children: rows } as unknown as Element;
  assert.equal(staggerEnds({ animationName: STAGGER_ANIMATION, target: rows[9] as EventTarget, currentTarget: list }, 12), true);
  assert.equal(staggerEnds({ animationName: STAGGER_ANIMATION, target: rows[8] as EventTarget, currentTarget: list }, 12), false);
  assert.equal(staggerEnds({ animationName: 'nm-brota', target: rows[9] as EventTarget, currentTarget: list }, 12), false);
  assert.equal(staggerEnds({ animationName: STAGGER_ANIMATION, target: {} as EventTarget, currentTarget: list }, 12), false, 'something inside a row');
  // The animation named is the one the CSS gives the rows, with the brand's step.
  assert.match(css, new RegExp(`\\.nm-escalona > li \\{ animation: ${STAGGER_ANIMATION} [^;]*calc\\(var\\(--nm-i, 0\\) \\* var\\(--nm-escalon\\)\\)`));
  // Only the inbox (not the archive) and the address list.
  assert.match(read('screens/Main.tsx'), /stagger="bandeja"/);
  assert.match(read('screens/Inbox.tsx'), /useStagger\(staggerList \?\? 'bandeja', staggerList !== undefined && list\.length > 0\)/);
  assert.doesNotMatch(read('screens/Archive.tsx'), /stagger=/);
  assert.match(read('screens/AddressesSection.tsx'), /useStagger\('direcciones', addresses\.length > 0\)/);
});

test('arrivals: only mail with an id above the mark taken when the inbox was first shown, once each', () => {
  assert.equal(arrivalMark(null, null), null, 'nothing read yet');
  assert.equal(arrivalMark([{ id: 4 }, { id: 9 }], null), 9);
  assert.equal(arrivalMark([{ id: 4 }], [{ id: 12 }]), 12, 'the archive counts: taking one out of it is not an arrival');
  assert.equal(arrivalMark([], null), 0);
  const played = new Set<number>();
  assert.equal(isArrival(10, null, played), false, 'before the inbox is first shown, nothing arrives');
  assert.equal(isArrival(9, 9, played), false, 'what was there');
  assert.equal(isArrival(10, 9, played), true);
  played.add(10);
  assert.equal(isArrival(10, 9, played), false, 'it does not play twice');
  // The last animation ends it: the dot's flash when unread (it lasts longer), otherwise the drop.
  assert.equal(arrivalEnds(ARRIVAL_DOT_ANIMATION, true), true);
  assert.equal(arrivalEnds(ARRIVAL_ANIMATION, true), false);
  assert.equal(arrivalEnds(ARRIVAL_ANIMATION, false), true);
  assert.match(css, new RegExp(`\\.nm-msgs__fila--llega \\{ animation: ${ARRIVAL_ANIMATION} `));
  assert.match(css, new RegExp(`\\.nm-msgs__fila--llega > \\.nm-msg--nuevo::before \\{ animation: ${ARRIVAL_DOT_ANIMATION} `));
  // The mark is taken in the inbox view (Main), never for the archive.
  const main = read('screens/Main.tsx');
  assert.match(main, /const next = nextArrivals\(state, inbox, archived, arrived, !hidden\);\s*if \(next !== state\) setState\(next\);/);
  assert.match(main, /arrives=\{arrives\}/);
});

test('the reader enters with the view entrance, on its panel', () => {
  assert.equal(READER_ENTRY, 'nm-vista-entra');
  assert.match(css, /\.nm-lector--entra \{ animation: nm-vista-entra /);
  for (const f of ['screens/Reader.tsx', 'screens/Sent.tsx']) {
    assert.match(read(f), /className=\{classes\('nm-lector', entrance\.entering && 'nm-lector--entra'\)\}/, f);
  }
  assert.doesNotMatch(css, /iframe[^{]*\{[^}]*animation/, 'never the iframe');
});

test('wrong password: every place that says it in the field shakes, again on each new failure', () => {
  assert.equal(wrongPasswordShake('wrongPassword', 3), 3);
  assert.equal(wrongPasswordShake('storage', 3), undefined, 'another error does not shake');
  assert.equal(wrongPasswordShake(null, 3), undefined);
  assert.match(css, new RegExp(`\\.nm-campo--sacude \\{ animation: ${SHAKE_ANIMATION} `));
  for (const f of ['screens/Welcome.tsx', 'screens/SeedReveal.tsx', 'screens/PasswordChange.tsx', 'screens/DeleteProfile.tsx']) {
    assert.match(read(f), /shake=\{wrongPasswordShake\(code, failures\)\}/, f);
  }
  // Each failure is counted, also one with the same text as the previous.
  assert.match(read('screens/useAction.ts'), /setFailures\(\(n\) => n \+ 1\);/);
});

test('copy: the check springs in and the status fades in, again on each copy', () => {
  const c = read('components/Copiable.tsx');
  assert.match(c, /<Icon key=\{copies\} name="checkmark" className="nm-ic nm-copiar__hecho" \/>/);
  assert.match(c, /<span key=\{copies\} className=\{classes\(state !== 'idle' && 'nm-copiar__dice'\)\}>/);
  assert.match(c, /setCopies\(\(n\) => n \+ 1\);/);
});

test('balances count with a braking curve, exact and with BigInt', () => {
  assert.equal(COUNT_MS, 600);
  assert.equal(easeOut(0), 0);
  assert.equal(easeOut(1), 1);
  assert.equal(easeOut(2), 1);
  assert.ok(easeOut(0.5) > 0.5, 'brakes: more than half the way at half the time');
  assert.equal(countBetween('100', '200', 0), '100');
  assert.equal(countBetween('100', '200', 1), '200');
  assert.equal(countBetween('100', '200', 0.5), '150');
  assert.equal(countBetween('200', '100', 0.25), '175', 'downwards too');
  // Beyond a number's precision (DUST in Specks).
  const big = '123456789012345678901234567890';
  assert.equal(countBetween('0', big, 0.5), '61728394506172839450617283945');
  assert.equal(canCount('1', '2'), true);
  assert.equal(canCount('1', '1'), false, 'no change');
  assert.equal(canCount('1', 'x'), false, 'not an amount: shown as is');
  // The wallet's balances and the token balance before paying use it; the final value for the screen reader.
  const wallet = read('screens/WalletSection.tsx');
  assert.match(wallet, /<Cifra value=\{wallet\.night\} format=\{formatNight\} still=\{hidden\} \/>/);
  assert.match(wallet, /<Cifra value=\{wallet\.dust\} format=\{formatDust\} still=\{hidden\} \/>/);
  assert.match(read('screens/PlanSection.tsx'), /<Cifra value=\{quote\.wallet\.token\}/);
  const cifra = read('components/Cifra.tsx');
  assert.match(cifra, /<span aria-hidden="true">\{text\}<\/span>\s*<span className="sr-only">\{format\(value\)\}<\/span>/);
});

test('onceOrAfter: the end of an animation or, if it never comes, the timer; once either way', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    let done = 0;
    const a = onceOrAfter(() => done++, 1000);
    a.now();
    a.now();
    mock.timers.tick(5000);
    assert.equal(done, 1);
    let late = 0;
    onceOrAfter(() => late++, 1000);
    mock.timers.tick(999);
    assert.equal(late, 0);
    mock.timers.tick(1);
    assert.equal(late, 1, 'the end never came: the timer ends it');
    let stopped = 0;
    const s = onceOrAfter(() => stopped++, 1000);
    s.stop();
    s.now();
    mock.timers.tick(5000);
    assert.equal(stopped, 0, 'unmounted');
  } finally {
    mock.timers.reset();
  }
});

test('arrival end: decided by the dot as it was on mounting, and never stuck if the row is opened during the flash', () => {
  // Unread on mounting: it waits for the flash, not the drop (which ends first).
  assert.equal(arrivalEnds(ARRIVAL_ANIMATION, true), false);
  // Opened during the flash: the dot goes, the flash is cut and no end arrives. The timer covers the longest arrival.
  assert.ok(ARRIVAL_FALLBACK_MS > 700, 'longer than the flash (the drop, 260 ms, runs at the same time)');
  const inbox = read('screens/Inbox.tsx');
  assert.match(inbox, /const \[flashes\] = useState\(fresh\);/);
  assert.match(inbox, /if \(arrivalEnds\(e\.animationName, flashes\)\) ending\.current\?\.now\(\);/);
  assert.match(inbox, /onceOrAfter\(\(\) => setArriving\(false\), ARRIVAL_FALLBACK_MS\)/);
  // Counted as shown on mounting: a row mounted again (another filter) does not drop in twice.
  assert.match(inbox, /if \(!arriving\) return undefined;\s*onArrived\?\.\(id\);/);
});

test('arrivals follow the core count of new mail: a first sync, a restore or a flag change never drops rows in', () => {
  const a = [{ id: 1 }, { id: 2 }];
  // Hidden or unread: no mark yet.
  assert.equal(nextArrivals(NO_ARRIVALS, null, null, 0, true), NO_ARRIVALS);
  assert.equal(nextArrivals(NO_ARRIVALS, a, null, 0, false), NO_ARRIVALS);
  const first = nextArrivals(NO_ARRIVALS, a, null, 0, true);
  assert.deepEqual(first, { mark: 2, counted: 0, seen: a });
  assert.equal(nextArrivals(first, a, null, 0, true), first, 'the same read: nothing changes');
  // The first sync after unlocking (or a restore) brings 40 old messages: the core counts none as new.
  const backlog = Array.from({ length: 42 }, (_, i) => ({ id: i + 1 }));
  const afterBacklog = nextArrivals(first, backlog, null, 0, true);
  assert.equal(afterBacklog.mark, 42, 'the mark moves up: none of them drops in');
  assert.equal(isArrival(30, afterBacklog.mark, new Set()), false);
  // New mail: the count grows; the read that holds it keeps the mark, so it drops in.
  const withNew = [...backlog, { id: 43 }];
  const arrived = nextArrivals(afterBacklog, withNew, null, 1, true);
  assert.deepEqual(arrived, { mark: 42, counted: 1, seen: withNew });
  assert.equal(isArrival(43, arrived.mark, new Set()), true);
  // A later read without new mail moves the mark past it (the row already mounted keeps its entrance).
  const later = [...withNew];
  assert.equal(nextArrivals(arrived, later, null, 1, true).mark, 43);
  // The count grew but this read does not hold the new mail yet (an older read answering late): it waits for the one that does.
  const stale = [...backlog];
  const waiting = nextArrivals(afterBacklog, stale, null, 1, true);
  assert.deepEqual(waiting, { mark: 42, counted: 0, seen: stale });
  assert.equal(nextArrivals(waiting, withNew, null, 1, true).mark, 42, 'then the new one drops in');
  // Main gives it the same count as the badge and the notice.
  assert.match(read('screens/Main.tsx'), /arrived=\{events\.mailArrived\}/);
});

test('the first appearance can never get stuck: from the first row that starts, a timer ends it', () => {
  // The last row waits 9 steps of 40 ms and enters in 200 ms (app.css); the fallback leaves a margin over that.
  assert.ok(STAGGER_FALLBACK_MS > (STAGGER_ROWS - 1) * 40 + 200);
  assert.match(read('motion.ts'), /fallback\.current \?\?= onceOrAfter\(end, STAGGER_FALLBACK_MS\);/);
  for (const f of ['screens/Inbox.tsx', 'screens/AddressesSection.tsx']) {
    assert.match(read(f), /if \(e\.animationName === STAGGER_ANIMATION\) stagger\.started\(\);/, f);
  }
});
