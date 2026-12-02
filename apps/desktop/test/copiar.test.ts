// "Copiar": `copyText` and the `Copiable` notice. `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';
import { prefs } from '../src/prefs.ts';
import { clearClipboard, copyStatus, copyText, SECRET_CLEAR_SECONDS, secretCopy, secretWipe, type WipeEnv } from '../src/pieces.ts';

const never = () => {
  throw new Error('should not have been called');
};

test('copyText: uses the clipboard and does not touch plan B', async () => {
  const written: string[] = [];
  const ok = await copyText('abc', { writeText: async (t) => void written.push(t), selectAndCopy: never });
  assert.equal(ok, true);
  assert.deepEqual(written, ['abc']);
});

test('copyText: if the clipboard fails or does not exist, tries select and copy', async () => {
  const denied = async () => Promise.reject(new Error('denegado'));
  assert.equal(await copyText('abc', { writeText: denied, selectAndCopy: () => true }), true);
  assert.equal(await copyText('abc', { selectAndCopy: () => true }), true);
});

test('copyText: if nothing works it returns false and does not throw', async () => {
  assert.equal(await copyText('abc', { selectAndCopy: () => false }), false);
  assert.equal(
    await copyText('abc', {
      selectAndCopy: () => {
        throw new Error('x');
      },
    }),
    false,
  );
});

test('copyStatus: "Copiada", the manual way out if it fails and nothing at rest', () => {
  assert.equal(copyStatus('idle'), '');
  assert.equal(copyStatus('ok'), 'Copiada');
  assert.match(copyStatus('fail'), /Ctrl\+C/);
});

test('copyStatus: the recovery phrase says it will be wiped from the clipboard', () => {
  assert.equal(SECRET_CLEAR_SECONDS, 30);
  assert.equal(copyStatus('ok', true), 'Copiada. Se borrará del portapapeles en 30 segundos.');
  assert.equal(copyStatus('ok', false), 'Copiada');
  assert.equal(copyStatus('idle', true), '');
  prefs.setLocale('en');
  try {
    assert.equal(copyStatus('ok', true), 'Copied. It will be cleared from the clipboard in 30 seconds.');
  } finally {
    prefs.setLocale('es');
  }
});

test('clearClipboard: writes an empty text, plan B if that fails, false if nothing works', async () => {
  const written: string[] = [];
  assert.equal(await clearClipboard({ writeText: async (t) => void written.push(t), copyEmpty: never }), true);
  assert.deepEqual(written, ['']);
  const denied = async () => {
    throw new Error('Document is not focused');
  };
  assert.equal(await clearClipboard({ writeText: denied, copyEmpty: () => true }), true);
  assert.equal(await clearClipboard({ writeText: denied, copyEmpty: () => false }), false);
  assert.equal(
    await clearClipboard({
      copyEmpty: () => {
        throw new Error('no');
      },
    }),
    false,
  );
});

/** A fake window: the timer, the clicks or key presses and the copy events are fired by hand. `gesture`: the person is
 *  acting on the window now. `focused`: the window has focus (without it the webview refuses to write). A write without
 *  a gesture is what makes WebView2 ask for permission to see the clipboard: it is recorded in `asked`, never allowed. */
function fakeWindow() {
  const w = {
    focused: true,
    gesture: false,
    written: [] as string[],
    asked: 0,
    timers: new Map<number, () => void>(),
    gestureWaiters: new Set<() => void>(),
    copyListeners: new Set<() => void>(),
    next: 1,
  };
  const env: WipeEnv = {
    writeText: async (t) => {
      if (!w.gesture) {
        w.asked++;
        throw new Error('NotAllowedError');
      }
      if (!w.focused) throw new Error('Document is not focused');
      w.written.push(t);
    },
    copyEmpty: () => false,
    setTimer: (fn, ms) => {
      assert.equal(ms, SECRET_CLEAR_SECONDS * 1000);
      const id = w.next++;
      w.timers.set(id, fn);
      return id;
    },
    clearTimer: (id) => void w.timers.delete(id),
    hasGesture: () => w.gesture,
    onNextGesture: (fn) => {
      w.gestureWaiters.add(fn);
      return () => void w.gestureWaiters.delete(fn);
    },
    onCopy: (fn) => {
      w.copyListeners.add(fn);
      return () => void w.copyListeners.delete(fn);
    },
  };
  const tick = () => new Promise((r) => setTimeout(r, 0));
  async function fireTimers() {
    const fns = [...w.timers.values()];
    w.timers.clear();
    for (const fn of fns) fn();
    await tick();
  }
  /** A click or key press in the window: the gesture lasts while the waiters run, then ends. */
  async function press() {
    const fns = [...w.gestureWaiters];
    w.gestureWaiters.clear();
    w.gesture = true;
    for (const fn of fns) fn();
    await tick();
    w.gesture = false;
  }
  function copy() {
    for (const fn of [...w.copyListeners]) fn();
  }
  return { w, env, fireTimers, press, copy };
}

test('secretWipe: at 30 seconds, with the person acting on the window, the clipboard is emptied at once', async () => {
  const f = fakeWindow();
  const wipe = secretWipe(f.env);
  wipe.schedule();
  assert.equal(f.w.timers.size, 1);
  f.w.gesture = true;
  await f.fireTimers();
  assert.deepEqual(f.w.written, ['']);
  assert.equal(f.w.gestureWaiters.size, 0);
  assert.equal(f.w.copyListeners.size, 0);
});

test('secretWipe: never writes without a click or key press (WebView2 would ask to see the clipboard), wipes in the next one', async () => {
  const f = fakeWindow();
  secretWipe(f.env).schedule();
  await f.fireTimers();
  assert.equal(f.w.asked, 0);
  assert.deepEqual(f.w.written, []);
  assert.equal(f.w.gestureWaiters.size, 1);
  await f.press();
  assert.equal(f.w.asked, 0);
  assert.deepEqual(f.w.written, ['']);
  assert.equal(f.w.gestureWaiters.size, 0);
  assert.equal(f.w.copyListeners.size, 0);
});

test('secretWipe: another copy in the app (a copy button or Ctrl+C) cancels the wipe', async () => {
  // A copy button that is not secret: `useCopy` calls `cancel`.
  const f = fakeWindow();
  const wipe = secretWipe(f.env);
  wipe.schedule();
  wipe.cancel();
  f.w.gesture = true;
  await f.fireTimers();
  assert.deepEqual(f.w.written, []);
  // Ctrl+C in the window: the `copy` event.
  const g = fakeWindow();
  secretWipe(g.env).schedule();
  g.copy();
  assert.equal(g.w.timers.size, 0);
  await g.fireTimers();
  assert.deepEqual(g.w.written, []);
  // Copying the phrase again starts the count again: one timer only.
  const h = fakeWindow();
  const again = secretWipe(h.env);
  again.schedule();
  again.schedule();
  assert.equal(h.w.timers.size, 1);
  assert.equal(h.w.copyListeners.size, 1);
});

test('secretWipe: if the write fails even with a gesture it waits for the next one, until it works', async () => {
  const f = fakeWindow();
  secretWipe(f.env).schedule();
  await f.fireTimers();
  f.w.focused = false;
  await f.press();
  assert.deepEqual(f.w.written, []);
  assert.equal(f.w.gestureWaiters.size, 1);
  f.w.focused = true;
  await f.press();
  assert.deepEqual(f.w.written, ['']);
  assert.equal(f.w.gestureWaiters.size, 0);
  assert.equal(f.w.asked, 0);
  // A copy while it waits cancels it too.
  const g = fakeWindow();
  secretWipe(g.env).schedule();
  await g.fireTimers();
  g.copy();
  assert.equal(g.w.gestureWaiters.size, 0);
});

test('secretWipe: plan B of the wipe is itself a copy and does not cancel the wipe', async () => {
  const f = fakeWindow();
  let copies = 0;
  f.env.copyEmpty = () => {
    copies++;
    f.copy();
    return false;
  };
  secretWipe(f.env).schedule();
  await f.fireTimers();
  // Without a gesture only plan B is tried (it never asks).
  assert.equal(copies, 1);
  assert.equal(f.w.asked, 0);
  // It failed, so it still waits: the copy event of its own plan B did not cancel it.
  assert.equal(f.w.gestureWaiters.size, 1);
});

/** The core's copy and the UI's, recorded. `bySystem`: Windows. `answer`: what the core answers (`true`: copied). */
function fakeCopy(bySystem: boolean, answer: boolean | Error = true, here = true) {
  const log: string[] = [];
  let release: () => void = () => undefined;
  const answered = new Promise<void>((r) => (release = r));
  const phrase = secretCopy({
    bySystem,
    copy: async (text) => {
      log.push(`core copy ${text}`);
      await answered;
      if (answer instanceof Error) throw answer;
      return answer;
    },
    cancel: async () => void log.push('core cancel'),
    fallback: { schedule: () => void log.push('ui schedule'), cancel: () => void log.push('ui cancel') },
  });
  const copyHere = async () => {
    log.push('ui copy');
    await answered;
    return here;
  };
  return { log, phrase, copyHere, release };
}

test('secretCopy: on Windows the core copies the phrase (out of the history) and the webview neither copies nor wipes it', async () => {
  const f = fakeCopy(true);
  const done = f.phrase.copy('las palabras', f.copyHere);
  f.release();
  assert.equal(await done, true);
  assert.deepEqual(f.log, ['ui cancel', 'core copy las palabras']);
});

test('secretCopy: on Windows, if the core does not copy it, the copy fails and the webview does not copy it instead', async () => {
  for (const answer of [false, new Error('no core')]) {
    const f = fakeCopy(true, answer);
    const done = f.phrase.copy('las palabras', f.copyHere);
    f.release();
    assert.equal(await done, false, String(answer));
    assert.deepEqual(f.log, ['ui cancel', 'core copy las palabras'], String(answer));
  }
});

test('secretCopy: elsewhere the UI copies it and wipes it itself, without waiting for the core', async () => {
  const f = fakeCopy(false);
  const done = f.phrase.copy('las palabras', f.copyHere);
  assert.deepEqual(f.log, ['ui cancel', 'ui copy'], 'copied at once, inside the click');
  f.release();
  assert.equal(await done, true);
  assert.deepEqual(f.log, ['ui cancel', 'ui copy', 'ui schedule']);
  // A failed copy schedules no wipe.
  const g = fakeCopy(false, true, false);
  const failed = g.phrase.copy('las palabras', g.copyHere);
  g.release();
  assert.equal(await failed, false);
  assert.deepEqual(g.log, ['ui cancel', 'ui copy']);
});

test('secretCopy: another copy cancels both wipes, also while the phrase is still being copied', async () => {
  const f = fakeCopy(true);
  f.phrase.cancel();
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(f.log, ['ui cancel', 'core cancel']);
  // Outside Windows: the other copy comes before the phrase's copy finishes. The UI's wipe is not started after it.
  const g = fakeCopy(false);
  const done = g.phrase.copy('las palabras', g.copyHere);
  g.phrase.cancel();
  g.release();
  await done;
  assert.deepEqual(g.log, ['ui cancel', 'ui copy', 'ui cancel', 'core cancel']);
  // Copying the phrase twice quickly: only the last one counts.
  const h = fakeCopy(false);
  const first = h.phrase.copy('a', h.copyHere);
  const second = h.phrase.copy('b', h.copyHere);
  h.release();
  await Promise.all([first, second]);
  assert.equal(h.log.filter((l) => l === 'ui schedule').length, 1);
});

test('the phrase copy buttons are secret, the copy and wipe live outside the component and any other copy cancels it', () => {
  for (const f of ['../src/screens/Welcome.tsx', '../src/screens/SeedReveal.tsx']) {
    assert.match(readFileSync(new URL(f, import.meta.url), 'utf8'), /<CopyButton text=\{seedWords\(phrase\)\.join\(' '\)\} label=\{s\.copy\} secret \/>/, f);
  }
  const c = readFileSync(new URL('../src/components/Copiable.tsx', import.meta.url), 'utf8');
  assert.match(c, /^const uiWipe = secretWipe\(\{$/m);
  assert.match(
    c,
    /^const phrase = secretCopy\(\{\n  bySystem: isWindows\(navigator\.userAgent\),\n  copy: \(text\) => api\.copySecret\(text\),\n  cancel: \(\) => api\.cancelClipboardWipe\(\),\n  fallback: uiWipe,\n\}\);$/m,
  );
  assert.match(c, /const ok = secret \? await phrase\.copy\(text, copyHere\) : await copyHere\(\);\s*\/\/[^\n]*\n\s*if \(ok && !secret\) phrase\.cancel\(\);/);
  const a = readFileSync(new URL('../src/api.ts', import.meta.url), 'utf8');
  assert.match(a, /copySecret: \(text: string\) => invoke<boolean>\('copy_secret', \{ text \}\),/);
  assert.match(a, /cancelClipboardWipe: \(\) => invoke<void>\('cancel_clipboard_wipe'\),/);
  assert.match(c, /document\.addEventListener\('copy', fn\);/);
});

test('the app never reads the clipboard, and writes it only from a click, a key press or with one under way', () => {
  // Reading it makes WebView2 ask for permission to "see text and images copied to the clipboard".
  const files = readdirSync(new URL('../src/', import.meta.url), { recursive: true, encoding: 'utf8' }).filter((f) => /\.tsx?$/.test(f));
  assert.ok(files.length > 50);
  for (const f of files) {
    const src = readFileSync(new URL(`../src/${f.replaceAll('\\', '/')}`, import.meta.url), 'utf8');
    assert.doesNotMatch(src, /\breadText\b|clipboard\s*\??\.\s*read\b|execCommand\(\s*['"]paste['"]/, f);
  }
  // The 30-second wipe of the UI (outside Windows) uses `navigator.clipboard` only with a gesture under way, else in
  // the next one. On Windows the core copies and wipes the phrase (`secretCopy`).
  const c = readFileSync(new URL('../src/components/Copiable.tsx', import.meta.url), 'utf8');
  assert.match(c, /hasGesture: \(\) => navigator\.userActivation\?\.isActive \?\? false,/);
  assert.doesNotMatch(c, /addEventListener\('focus'/);
});
