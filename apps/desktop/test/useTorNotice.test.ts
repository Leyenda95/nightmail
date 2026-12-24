// The Tor notice hook rendered for real (React + jsdom): connecting is behind the scenes, so no notice says so, the
// first time or after a fall back from ready; only a Tor that takes `TOR_SLOW_MS` is stuck. `node --test test/*.test.ts`.
import './idioma-es.ts';
import assert from 'node:assert/strict';
import { mock, test } from 'node:test';
import { JSDOM } from 'jsdom';
import { act, createElement } from 'react';
import { createRoot } from 'react-dom/client';
import type { TorView } from '../src/bindings/TorView.ts';
import { TOR_SLOW_MS } from '../src/tor.ts';
import { useTorNotice, type TorNoticeState } from '../src/useTorNotice.ts';

const dom = new JSDOM('<!doctype html><body></body>');
Object.assign(globalThis, { window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true });

const view = (status: TorView['status'], localDirect = false): TorView => ({ status, localDirect, withoutTor: false, noInternet: false });

for (const localDirect of [false, true]) {
  test(`"Conectando…" never shows${localDirect ? ' (local test network)' : ''}: not the first time, not in a relapse`, async () => {
    mock.timers.enable({ apis: ['setTimeout', 'Date'] });
    const seen: TorNoticeState[] = [];
    function Probe({ tor }: { tor: TorView }) {
      seen.push(useTorNotice(tor));
      return null;
    }
    const root = createRoot(document.createElement('div'));
    const show = (tor: TorView) => act(() => root.render(createElement(Probe, { tor })));
    try {
      await show(view({ state: 'connecting', percent: 10, problem: null }, localDirect));
      assert.equal(seen.at(-1)?.notice, null, 'the first start');
      await show(view({ state: 'ready' }, localDirect));
      await show(view({ state: 'connecting', percent: 80, problem: null }, localDirect));
      await act(async () => mock.timers.tick(20_000));
      assert.equal(seen.at(-1)?.notice, null, 'a relapse');
      await show(view({ state: 'ready' }, localDirect));
      assert.equal(seen.at(-1)?.notice, null);
      // Rendering again with the same state settles at once (no render loop).
      const before = seen.length;
      await show(view({ state: 'ready' }, localDirect));
      assert.ok(seen.length - before <= 2, `renders: ${seen.length - before}`);
    } finally {
      await act(async () => root.unmount());
      mock.timers.reset();
    }
  });
}

test('a Tor that takes TOR_SLOW_MS is stuck: that notice stays as it was', async () => {
  mock.timers.enable({ apis: ['setTimeout', 'Date'] });
  const seen: TorNoticeState[] = [];
  function Probe({ tor }: { tor: TorView }) {
    seen.push(useTorNotice(tor));
    return null;
  }
  const root = createRoot(document.createElement('div'));
  try {
    await act(() => root.render(createElement(Probe, { tor: view({ state: 'connecting', percent: 5, problem: null }) })));
    assert.equal(seen.at(-1)?.notice, null);
    await act(async () => mock.timers.tick(TOR_SLOW_MS));
    assert.deepEqual(seen.at(-1)?.notice, { kind: 'stuck', reason: 'slow', local: false });
    assert.equal(seen.at(-1)?.slow, true);
  } finally {
    await act(async () => root.unmount());
    mock.timers.reset();
  }
});
