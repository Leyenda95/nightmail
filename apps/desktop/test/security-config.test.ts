// The app's webview security settings in tauri.conf.json, pinned: loosening them must fail a test. The window checks
// in e2e/security prove they are in force; `eval` cannot be checked there (code injected by WebDriver is exempt from
// the CSP's eval rule), so this test is what keeps `unsafe-eval` out.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const conf = JSON.parse(readFileSync(new URL('../src-tauri/tauri.conf.json', import.meta.url), 'utf8'));
const security = conf.app.security;

const directives = (csp: string) =>
  new Map(csp.split(';').map((d) => d.trim()).filter(Boolean).map((d) => {
    const [name, ...sources] = d.split(/\s+/);
    return [name, sources] as const;
  }));

const EXPECTED: Record<string, string[]> = {
  'default-src': ["'self'"],
  'script-src': ["'self'"],
  'style-src': ["'self'", "'unsafe-inline'"],
  'img-src': ["'self'", 'data:'],
  'font-src': ["'self'"],
  'connect-src': ['ipc:', 'http://ipc.localhost'],
  'frame-src': ["'none'"],
  'object-src': ["'none'"],
  'worker-src': ["'none'"],
  'manifest-src': ["'none'"],
  'base-uri': ["'none'"],
  'form-action': ["'none'"],
};

test('the app CSP is exactly the expected one: no eval, nothing remote, no frames, forms or plugins', () => {
  assert.deepEqual(Object.fromEntries(directives(security.csp)), EXPECTED);
});

test('the dev CSP only adds the Vite socket to connect-src', () => {
  assert.deepEqual(Object.fromEntries(directives(security.devCsp)), {
    ...EXPECTED,
    'connect-src': [...EXPECTED['connect-src'], 'ws://localhost:5173'],
  });
});

test('the prototype is frozen and nothing else loosens the webview', () => {
  assert.equal(security.freezePrototype, true);
  // Keys that would weaken it (dangerous remote access, asset protocol, a pattern other than brownfield, CSP
  // modifications turned off) are not there at all.
  assert.deepEqual(Object.keys(security).sort(), ['csp', 'devCsp', 'freezePrototype']);
  assert.equal(conf.app.withGlobalTauri, undefined);
  for (const w of conf.app.windows) assert.equal(w.url, undefined, 'the window loads the bundled app, not a URL');
});

// The webview has no network of its own (everything goes through the core, by IPC). On Windows (WebView2)
// no name resolves but the app's own, no DNS prefetch, no WebRTC over UDP without a proxy (there is none), and no
// background traffic; Tauri's own default arguments stay. Kept out of screen capture from the first frame.
test('the window has no network of its own and starts out of screen capture', () => {
  const [w] = conf.app.windows;
  const args: string = w.additionalBrowserArgs;
  for (const arg of [
    '--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection',
    '--host-resolver-rules="MAP * ~NOTFOUND, EXCLUDE tauri.localhost, EXCLUDE ipc.localhost"',
    '--dns-prefetch-disable',
    '--force-webrtc-ip-handling-policy=disable_non_proxied_udp',
    '--disable-background-networking',
  ]) {
    assert.ok(args.includes(arg), arg);
  }
  assert.equal(w.contentProtected, true);
});
