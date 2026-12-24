// Event notices hide themselves after 5 s, paused by pointer or focus. `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { mock, test } from 'node:test';
import { createElement } from 'react';
import { NOTICE_HIDE_MS, noticeHideMs, textOf, NOTICE_LEAVE_ANIMATION, NOTICE_LEAVE_MS, startAutoHide, startLeave } from '../src/autoHide.ts';

test('hides after 5 seconds, once', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    let hidden = 0;
    startAutoHide(() => hidden++);
    assert.equal(NOTICE_HIDE_MS, 5000);
    mock.timers.tick(4999);
    assert.equal(hidden, 0);
    mock.timers.tick(1);
    assert.equal(hidden, 1);
    mock.timers.tick(20000);
    assert.equal(hidden, 1);
  } finally {
    mock.timers.reset();
  }
});

test('pointer or focus pause it; on leaving it counts the 5 seconds again from zero', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    let hidden = 0;
    const h = startAutoHide(() => hidden++);
    mock.timers.tick(3000);
    h.setPointer(true);
    mock.timers.tick(60000);
    assert.equal(hidden, 0);
    h.setFocus(true);
    h.setPointer(false);
    mock.timers.tick(60000);
    assert.equal(hidden, 0, 'focus alone keeps it');
    h.setFocus(false);
    mock.timers.tick(4999);
    assert.equal(hidden, 0);
    mock.timers.tick(1);
    assert.equal(hidden, 1);
  } finally {
    mock.timers.reset();
  }
});

test('stop (unmount or replaced notice) cancels it; a new one starts its own count', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    let a = 0;
    let b = 0;
    const first = startAutoHide(() => a++);
    mock.timers.tick(4000);
    first.stop();
    startAutoHide(() => b++);
    mock.timers.tick(4999);
    assert.deepEqual([a, b], [0, 0]);
    mock.timers.tick(1);
    assert.deepEqual([a, b], [0, 1]);
    first.setPointer(false);
    mock.timers.tick(10000);
    assert.equal(a, 0, 'a stopped notice stays stopped');
  } finally {
    mock.timers.reset();
  }
});

test('which notices hide themselves: the event ones; errors and those with an action stay', () => {
  const read = (f: string) => readFileSync(new URL(f, import.meta.url), 'utf8');
  for (const f of ['../src/screens/Main.tsx', '../src/screens/Settings.tsx', '../src/screens/ProfileNameCard.tsx', '../src/screens/AddressesSection.tsx', '../src/screens/Sent.tsx']) {
    assert.match(read(f), /autoHide=/, f);
  }
  assert.match(read('../src/components/Aviso.tsx'), /useAutoHide\(autoHide, undefined, noticeHideMs\(textOf\(children\)\)\)/);
  assert.match(read('../src/newMail.ts'), /AUTO_HIDE_MS = NOTICE_HIDE_MS/);
  // Errors and notices with an action to press do not carry it.
  const main = read('../src/screens/Main.tsx');
  assert.doesNotMatch(main, /<Aviso tone="error" strip autoHide/);
  assert.doesNotMatch(read('../src/screens/Recovery.tsx'), /autoHide/);
  assert.doesNotMatch(read('../src/screens/ResumeNotices.tsx'), /autoHide/);
});

test('the fade-out: the notice goes when its animation ends, once, and never stays half gone', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    let gone = 0;
    const leave = startLeave(() => gone++);
    mock.timers.tick(100);
    assert.equal(gone, 0);
    leave.ended();
    assert.equal(gone, 1, 'on the end of the animation');
    leave.ended();
    mock.timers.tick(10000);
    assert.equal(gone, 1, 'once');
    // No animation end (the notice is not painted): it goes anyway, a little after the fade's time.
    let late = 0;
    startLeave(() => late++);
    mock.timers.tick(NOTICE_LEAVE_MS);
    assert.equal(late, 0, 'not before the fade could end');
    mock.timers.tick(1000);
    assert.equal(late, 1, 'the fallback');
    // Unmounted during the fade: nothing runs.
    let stopped = 0;
    const s = startLeave(() => stopped++);
    s.stop();
    s.ended();
    mock.timers.tick(10000);
    assert.equal(stopped, 0);
  } finally {
    mock.timers.reset();
  }
});

test('the fade-out is the one in app.css, with the same time, and only event notices carry it', () => {
  const read = (f: string) => readFileSync(new URL(f, import.meta.url), 'utf8');
  const css = read('../src/styles/app.css');
  assert.match(css, new RegExp(`\\.nm-aviso--sale \\{ animation: ${NOTICE_LEAVE_ANIMATION} ${NOTICE_LEAVE_MS}ms `));
  const aviso = read('../src/components/Aviso.tsx');
  assert.match(aviso, /event && 'nm-aviso--evento', leaving && 'nm-aviso--sale'/);
  assert.match(aviso, /const event = autoHide !== undefined;/);
  // The hook calls `onHide` from the fade's end (or its fallback), not straight from the countdown.
  const hook = read('../src/autoHide.ts');
  assert.match(hook, /leave\.current = startLeave\(\(\) => latest\.current\?\.\(\)\);/);
  assert.match(hook, /e\.target === e\.currentTarget && e\.animationName === NOTICE_LEAVE_ANIMATION\) leave\.current\?\.ended\(\)/);
});

test('a notice whose auto-hide goes and comes back starts a new countdown, not already faded', () => {
  const hook = readFileSync(new URL('../src/autoHide.ts', import.meta.url), 'utf8');
  assert.match(hook, /if \(wasEnabled !== enabled\) \{\s*setWasEnabled\(enabled\);\s*setLeft\(null\);\s*\}/);
  assert.match(hook, /const leaving = enabled && wasEnabled && left !== null && Object\.is\(left\.key, restartKey\);/);
});

test('window still: the countdown does not run; in front again it counts in full', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    let hidden = 0;
    const h = startAutoHide(() => hidden++);
    mock.timers.tick(4000);
    h.setStill(true);
    mock.timers.tick(60000);
    assert.equal(hidden, 0);
    h.setStill(false);
    mock.timers.tick(4999);
    assert.equal(hidden, 0);
    mock.timers.tick(1);
    assert.equal(hidden, 1);
    let born = 0;
    startAutoHide(() => born++, 5000, true);
    mock.timers.tick(60000);
    assert.equal(born, 0, 'born still: it waits');
  } finally {
    mock.timers.reset();
  }
});

test('long phrases stay 8 s, short ones 5 s; the text is read from the notice content', () => {
  assert.equal(noticeHideMs('1 mensaje nuevo'), 5000);
  assert.equal(noticeHideMs('x'.repeat(41)), 8000);
  assert.equal(textOf(['a', createElement('p', null, 'b ', createElement('b', null, 'c'))]), 'a b  c');
});
