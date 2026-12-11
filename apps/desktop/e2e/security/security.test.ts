// Security checks inside the real app window (WebView2 on Windows), driven by WebDriver through tauri-driver.
// Run them with tools\dev\e2e-security.ps1, which builds nothing: it starts the driver with a new empty profile and
// points NIGHTMAIL_E2E_APP at the development build. Static guards on the same settings are in
// test/security-config.test.ts (the CSP's eval rule can only be checked there: code injected by WebDriver is exempt).
import assert from 'node:assert/strict';
import { after, before, test } from 'node:test';
import { invoke, type Session, sleep, startApp, waitFor } from './webdriver.ts';

const APP = process.env.NIGHTMAIL_E2E_APP;
if (!APP) throw new Error('NIGHTMAIL_E2E_APP is not set: run tools\\dev\\e2e-security.ps1');
const APP_ORIGIN = /^https?:\/\/tauri\.localhost\//;

let app: Session | undefined;
before(async () => {
  const started = await startApp(APP);
  app = started;
  await waitFor('the app page', async () => APP_ORIGIN.test(await started.url()));
});
after(async () => {
  await app?.close();
});

/** The open window (every test but the last runs in it). */
const win = () => {
  if (!app) throw new Error('the app window is closed');
  return app;
};

test('the window shows the bundled app', async () => {
  assert.match(await win().url(), APP_ORIGIN);
  assert.equal(await win().title(), 'NightMail');
});

test('Object.prototype is frozen (freezePrototype): no prototype pollution through it', async () => {
  assert.equal(await win().run('return Object.isFrozen(Object.prototype)'), true);
  assert.equal(await win().run(`try { Object.prototype.__e2e = 1 } catch {} return ({}).__e2e === undefined`), true);
});

test('CSP: no inline script, no code from strings', async () => {
  assert.equal(await win().run(`const s = document.createElement('script'); s.textContent = 'window.__e2eInline = true';
    document.head.appendChild(s); s.remove(); return window.__e2eInline === true`), false);
  assert.equal(await win().run(`const s = document.createElement('div');
    s.innerHTML = '<img src="x:" onerror="window.__e2eHandler = true">'; document.body.appendChild(s); return true`), true);
  await sleep(200);
  assert.equal(await win().run('document.querySelectorAll("img[src=\'x:\']").forEach((i) => i.parentElement.remove()); return window.__e2eHandler === true'), false);
  assert.equal(await win().runAsync(`window.__e2eTimer = false; try { setTimeout('window.__e2eTimer = true', 0) } catch {}
    setTimeout(() => done(window.__e2eTimer), 300);`), false);
});

test('CSP: nothing remote loads (fetch, image, frame, script, style sheet, font)', async () => {
  const blocked = await win().runAsync<Record<string, boolean>>(`
    const url = 'https://example.com/';
    const load = (el, attr) => new Promise((res) => { el.onload = () => res(false); el.onerror = () => res(true);
      el[attr] = url; document.head.appendChild(el); setTimeout(() => res(true), 3000); }).finally(() => el.remove());
    const link = document.createElement('link'); link.rel = 'stylesheet';
    Promise.all([
      fetch(url).then(() => false, () => true),
      new Promise((res) => { const i = new Image(); i.onload = () => res(false); i.onerror = () => res(true); i.src = url + 'x.png'; }),
      load(document.createElement('script'), 'src'),
      load(link, 'href'),
      new FontFace('e2e', 'url(' + url + 'f.woff2)').load().then(() => false, () => true),
      new Promise((res) => { const ws = new WebSocket('wss://example.com/'); ws.onopen = () => res(false); ws.onerror = () => res(true);
        setTimeout(() => res(true), 3000); }).catch(() => true),
    ]).then(([fetchB, image, script, style, font, socket]) => done({ fetch: fetchB, image, script, style, font, socket }));`);
  assert.deepEqual(blocked, { fetch: true, image: true, script: true, style: true, font: true, socket: true });
  // A frame is refused by frame-src 'none': the page sees the CSP violation (a frame that loaded would not raise one).
  assert.equal(await win().runAsync(`let refused = false;
    const seen = (e) => { if (e.effectiveDirective === 'frame-src') refused = true; };
    document.addEventListener('securitypolicyviolation', seen);
    const f = document.createElement('iframe'); f.src = 'https://example.com/'; document.body.appendChild(f);
    setTimeout(() => { f.remove(); document.removeEventListener('securitypolicyviolation', seen); done(refused); }, 1500);`), true);
});

test('IPC: a core command answers, everything outside the capability is refused', async () => {
  const status = await invoke(win(), 'app_status');
  assert.equal(status.ok, true, JSON.stringify(status));
  const outside = [
    // Tauri's own plugins (none is granted): windows, webviews, app, paths, menus, tray, images, resources, events
    // other than listening, and the log plugin (the page must not write the app log).
    ['plugin:window|close', {}], ['plugin:window|set_title', { value: 'x' }], ['plugin:window|create', {}],
    ['plugin:webview|create_webview_window', {}], ['plugin:webview|set_webview_zoom', {}], ['plugin:webview|print', {}],
    ['plugin:app|version', {}], ['plugin:app|app_hide', {}], ['plugin:path|resolve_directory', { directory: 1 }],
    ['plugin:menu|new', {}], ['plugin:tray|new', {}], ['plugin:image|new', {}], ['plugin:resources|close', { rid: 1 }],
    ['plugin:event|emit', { event: 'x' }], ['plugin:event|emit_to', { event: 'x' }],
    ['plugin:log|log', { level: 3, message: 'e2e' }],
    // Plugins that are not even there, and a made-up command.
    ['plugin:fs|read_file', { path: 'C:\\Windows\\win.ini' }], ['plugin:shell|open', { path: 'https://example.com/' }],
    ['plugin:opener|open_url', { url: 'https://example.com/' }], ['plugin:http|fetch', {}], ['not_a_command', {}],
  ] as const;
  for (const [command, args] of outside) {
    const r = await invoke(win(), command, args);
    assert.equal(r.ok, false, `${command} answered: ${JSON.stringify(r)}`);
    assert.match(r.ok ? '' : r.error, /not allowed|not found/i, command);
  }
});

test('navigation: the window never leaves the app', async () => {
  for (const target of ['https://example.com/', 'file:///C:/Windows/win.ini', 'data:text/html,<p>x', 'nightmail://x']) {
    await win().run('try { window.location.href = arguments[0] } catch {}', target);
    await sleep(800);
    assert.match(await win().url(), APP_ORIGIN, target);
  }
  // A form or a link with a target does not get out either.
  await win().run(`const a = document.createElement('a'); a.href = 'https://example.com/'; a.target = '_blank';
    document.body.appendChild(a); a.click(); a.remove();`);
  await sleep(800);
  assert.match(await win().url(), APP_ORIGIN);
});

test('no new windows', async () => {
  const before = await win().windowCount();
  assert.equal(await win().run(`return window.open('https://example.com/') === null`), true);
  await sleep(800);
  assert.equal(await win().windowCount(), before);
});

test('external links only open through inspect_link/open_link, and those refuse what is not a public web link', async () => {
  for (const url of ['file:///C:/Windows/win.ini', 'http://127.0.0.1:8787/', 'javascript:alert(1)', 'ms-settings:privacy', 'https://user:pass@example.com/']) {
    const r = await invoke(win(), 'inspect_link', { url });
    assert.equal(r.ok, false, `${url}: ${JSON.stringify(r)}`);
    const opened = await invoke(win(), 'open_link', { url });
    assert.equal(opened.ok, false, `${url} opened: ${JSON.stringify(opened)}`);
  }
});

test('forgetting the profile: deleting it removes its seed and the app starts again from the welcome screen', async () => {
  const password = 'e2e-Contraseña-larga-1';
  const draft = await invoke(win(), 'draft_seed');
  assert.equal(draft.ok, true, JSON.stringify(draft));
  const created = await invoke(win(), 'create_seed', { draft: (draft as { value: { id: number } }).value.id, password });
  assert.equal(created.ok, true, JSON.stringify(created));
  const status = await invoke(win(), 'app_status');
  assert.equal(status.ok && (status.value as { hasSeed: boolean; unlocked: boolean }).hasSeed, true, JSON.stringify(status));
  assert.equal(status.ok && (status.value as { unlocked: boolean }).unlocked, true);
  const accounts = await invoke(win(), 'list_accounts');
  assert.equal(accounts.ok, true, JSON.stringify(accounts));
  const current = (accounts as { value: { id: string; current: boolean }[] }).value.find((a) => a.current)!;
  // The wrong password does not delete.
  assert.equal((await invoke(win(), 'delete_account', { id: current.id, password: 'otra' })).ok, false);
  const deleted = await invoke(win(), 'delete_account', { id: current.id, password });
  assert.deepEqual(deleted, { ok: true, value: { kind: 'switched', error: null } });
  const after = await invoke(win(), 'app_status');
  assert.equal(after.ok && (after.value as { hasSeed: boolean }).hasSeed, false, JSON.stringify(after));
  // Its words cannot be shown any more: there is nothing to unlock.
  assert.equal((await invoke(win(), 'unlock', { password })).ok, false);
});

test('a deep link on the command line is ignored: the app opens as always', async () => {
  // Its own window on the same profile, so the first one is closed first (one window per profile).
  await win().close();
  app = undefined;
  const other = await startApp(APP!, ['nightmail://inject?x=<script>', '--remote-debugging-port=9333']);
  try {
    await waitFor('the app page', async () => APP_ORIGIN.test(await other.url()));
    assert.equal(await other.title(), 'NightMail');
  } finally {
    await other.close();
  }
});
