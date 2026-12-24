// The flag that ignores blinks: shows after 400 ms, stays at least 2 s. `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { mock, test } from 'node:test';
import { createDebouncedFlag, NOTICE_DEBOUNCE } from '../src/debouncedFlag.ts';

function setup() {
  mock.timers.enable({ apis: ['setTimeout', 'Date'] });
  const log: boolean[] = [];
  const flag = createDebouncedFlag((v) => log.push(v), NOTICE_DEBOUNCE);
  return { log, flag };
}

test('defaults: 400 ms and 2000 ms', () => {
  assert.deepEqual(NOTICE_DEBOUNCE, { showAfter: 400, minVisible: 2000 });
});

test('a state shorter than 400 ms is never shown', () => {
  const { log, flag } = setup();
  try {
    flag.update(true);
    mock.timers.tick(399);
    flag.update(false);
    mock.timers.tick(5000);
    assert.deepEqual(log, []);
  } finally {
    mock.timers.reset();
  }
});

test('a state that lasts shows at 400 ms and, ending at once, stays until 2000 ms after showing', () => {
  const { log, flag } = setup();
  try {
    flag.update(true);
    mock.timers.tick(400);
    assert.deepEqual(log, [true]);
    mock.timers.tick(100);
    flag.update(false);
    mock.timers.tick(1899);
    assert.deepEqual(log, [true]);
    mock.timers.tick(1);
    assert.deepEqual(log, [true, false]);
  } finally {
    mock.timers.reset();
  }
});

test('ending after more than 2 s of being visible hides at once', () => {
  const { log, flag } = setup();
  try {
    flag.update(true);
    mock.timers.tick(400);
    mock.timers.tick(2500);
    flag.update(false);
    assert.deepEqual(log, [true, false]);
  } finally {
    mock.timers.reset();
  }
});

test('coming back while still visible keeps it on, with no flicker', () => {
  const { log, flag } = setup();
  try {
    flag.update(true);
    mock.timers.tick(400);
    flag.update(false);
    mock.timers.tick(500);
    flag.update(true);
    mock.timers.tick(10000);
    assert.deepEqual(log, [true]);
  } finally {
    mock.timers.reset();
  }
});

test('stop cancels what is pending', () => {
  const { log, flag } = setup();
  try {
    flag.update(true);
    flag.stop();
    mock.timers.tick(5000);
    assert.deepEqual(log, []);
  } finally {
    mock.timers.reset();
  }
});

test('after stop (a remount, StrictMode too) the same value arms it again', () => {
  const { log, flag } = setup();
  try {
    flag.update(true);
    flag.stop();
    flag.update(true);
    mock.timers.tick(400);
    assert.deepEqual(log, [true]);
  } finally {
    mock.timers.reset();
  }
});
