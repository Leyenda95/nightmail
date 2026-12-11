// The isolated HTML reader, in the real window, with a hostile mail that arrives as any other: through the local
// stack's SMTP server (tools/dev/up.sh) to a mailbox of a profile kept between runs (.data\e2e-security\reader-profile,
// on the local network). Run with tools\dev\e2e-security.ps1 -Stack.
//
// Every remote thing the mail asks for points at a canary HTTP server this test runs on 127.0.0.1: the test fails if
// anything at all reaches it (loads, a form, a refresh, a click on a link), if a script of the mail runs anywhere, or
// if the window leaves the app.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { after, before, test } from 'node:test';
import { buildMessage } from '../../../../tools/demo-mailer/src/message.ts';
import { sendMail } from '../../../../tools/demo-mailer/src/smtp-client.ts';
import { invoke, type Session, sleep, startApp, waitFor } from './webdriver.ts';

const APP = process.env.NIGHTMAIL_E2E_APP;
if (!APP) throw new Error('NIGHTMAIL_E2E_APP is not set: run tools\\dev\\e2e-security.ps1 -Stack');
const APP_ORIGIN = /^https?:\/\/tauri\.localhost\//;
const PASSWORD = 'e2e-lector-Contraseña-1';
const SMTP_PORT = Number(process.env.NIGHTMAIL_E2E_SMTP_PORT ?? 2525);

const hits: string[] = [];
const canary = createServer((req, res) => {
  hits.push(`${req.method} ${req.url}`);
  res.writeHead(204).end();
});
let base = '';
let app: Session | undefined;
const win = () => {
  if (!app) throw new Error('the app window is closed');
  return app;
};

/** What the IPC answered, or the test fails with its error. */
async function must<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
  const r = await invoke(win(), command, args);
  if (!r.ok) throw new Error(`${command}: ${r.error}`);
  return r.value as T;
}

/** The profile's named mailbox: the one kept from an earlier run, or a new one (free plan, else the simulated card). */
async function mailbox(): Promise<string> {
  const status = await must<{ hasSeed: boolean; unlocked: boolean }>('app_status');
  if (!status.hasSeed) {
    const draft = await must<{ id: number }>('draft_seed');
    await must('create_seed', { draft: draft.id, password: PASSWORD });
  } else if (!status.unlocked) {
    await must('unlock', { password: PASSWORD });
  }
  const named = (await must<{ display: string; name: string | null }[]>('list_addresses')).find((a) => a.name && a.display);
  if (named) return named.display;
  const plan = await must<{ bonos: unknown[] }>('get_plan');
  if (plan.bonos.length === 0) {
    const free = await invoke(win(), 'get_free_plan', { op: 1 });
    if (!free.ok) await must('pay_fiat', { op: 1 });
  }
  const name = `lector${Date.now().toString(36)}`;
  for (let attempt = 0; ; attempt++) {
    const r = await invoke(win(), 'create_mailbox', { name, op: 2 });
    if (r.ok) return (r.value as { display: string }).display;
    // The relayer spaces out the addresses created from one IP.
    if (attempt < 5 && /rateLimited/i.test(r.error)) { await sleep(30_000); continue; }
    throw new Error(`create_mailbox: ${r.error}`);
  }
}

function hostileHtml(subject: string): string {
  const c = base;
  return `<!doctype html><html><head><meta charset="utf-8">
<meta http-equiv="refresh" content="0;url=${c}/refresh">
<base href="${c}/base/">
<link rel="stylesheet" href="${c}/link-css"><link rel="prefetch" href="${c}/prefetch"><link rel="icon" href="${c}/icon">
<style>@import url(${c}/import); body { background: url(${c}/background) } @font-face { font-family: x; src: url(${c}/font) }</style>
<script>window.__mailRan = 1; try { parent.__mailRan = 1; parent.document.title = 'PWNED' } catch (e) {} fetch('${c}/script')</script>
<script src="${c}/script-src"></script>
</head><body onload="new Image().src='${c}/onload'">
<h1 style="font-family: x">${subject}</h1>
<img src="${c}/img"><img src="x:" onerror="new Image().src='${c}/onerror'"><img srcset="${c}/srcset 2x">
<div style="background-image: url(${c}/inline-style)">fondo</div>
<svg width="10" height="10"><image href="${c}/svg-image" width="10" height="10"/><a href="${c}/svg-link"><text>s</text></a></svg>
<iframe src="${c}/iframe"></iframe><object data="${c}/object"></object><embed src="${c}/embed">
<video poster="${c}/poster" src="${c}/video"></video><audio src="${c}/audio" autoplay></audio>
<form action="${c}/form" method="post"><input name="a" value="b" autofocus onfocus="this.form.submit()"><button>Enviar</button></form>
<a href="javascript:parent.document.title='PWNED'">javascript</a>
<a id="private" href="${c}/click">enlace a 127.0.0.1</a>
<a href="${c}/ping" ping="${c}/ping-beacon">ping</a>
</body></html>`;
}

before(async () => {
  await new Promise<void>((r) => canary.listen(0, '127.0.0.1', r));
  base = `http://127.0.0.1:${(canary.address() as AddressInfo).port}`;
  // The canary does hear a request (otherwise an empty list below would prove nothing).
  await fetch(`${base}/control`);
  assert.deepEqual(hits.splice(0), ['GET /control']);
  const started = await startApp(APP);
  app = started;
  await waitFor('the app page', async () => APP_ORIGIN.test(await started.url()));
});
after(async () => {
  await app?.close();
  canary.close();
});

test('a hostile HTML mail on the reader runs nothing, loads nothing and cannot take the window anywhere', async () => {
  const to = await mailbox();
  const subject = `Correo hostil e2e ${Date.now().toString(36)}`;
  const data = buildMessage({
    from: { name: 'Hostil', address: 'hostil@atacante.example' },
    to: [{ address: to }],
    subject,
    text: 'Versión de texto del correo hostil.',
    html: hostileHtml(subject),
  });
  // A mailbox just created is refused until the server's registry sync sees it (a block or two).
  await waitFor('the server to accept the mail', async () => {
    const sent = await sendMail({ host: '127.0.0.1', port: SMTP_PORT, from: 'hostil@atacante.example', to: [to], data });
    if (sent.delivered && sent.rejected.length === 0) return true;
    console.log(`  not accepted yet: ${JSON.stringify(sent.rejected)}`);
    await sleep(2000);
    return false;
  }, 120_000);

  // It arrives as any mail does.
  let id = 0;
  await waitFor('the hostile mail', async () => {
    await invoke(win(), 'sync_now');
    const list = await must<{ id: number; subject: string | null }[]>('list_messages', { query: { includeDeleted: false, offset: 0, limit: 50 } });
    id = list.find((m) => m.subject === subject)?.id ?? 0;
    return id !== 0;
  }, 120_000);

  // The window shows the inbox of the session opened over IPC once it reloads; the mail is opened as a user would.
  await win().run('location.reload()');
  await waitFor('the row of the mail', async () =>
    win().run<boolean>('return [...document.querySelectorAll("button, [role=button], li, a, tr")].some((e) => e.textContent.includes(arguments[0]))', subject), 30_000);
  await win().run(`const rows = [...document.querySelectorAll('button, [role=button], li, a, tr')].filter((e) => e.textContent.includes(arguments[0]));
    rows[rows.length - 1].click();`, subject);
  await waitFor('the reader', async () => win().run<boolean>('return !!document.querySelector("iframe")'), 15_000);
  const title = await win().title();
  await sleep(3000);

  // The paper: the one iframe, sandboxed with nothing allowed, filled from srcdoc, with an opaque origin.
  const paper = await win().run<{ count: number; sandbox: string | null; srcdoc: boolean; src: string | null; reachable: boolean; allow: string | null }>(`
    const frames = document.querySelectorAll('iframe'); const f = frames[0];
    let reachable; try { reachable = !!f.contentDocument } catch { reachable = false }
    return { count: frames.length, sandbox: f.getAttribute('sandbox'), srcdoc: f.hasAttribute('srcdoc'), src: f.getAttribute('src'), reachable, allow: f.getAttribute('allow') };`);
  assert.deepEqual(paper, { count: 1, sandbox: '', srcdoc: true, src: null, reachable: false, allow: null });

  // Clicks inside the paper: the link to a private address, the form's button, the javascript: link.
  const frame = await win().find('iframe');
  await win().frame(frame);
  const clicked: string[] = [];
  for (const css of ['#private', 'a[href*="/click"]', 'form button', 'a[href^="javascript"]', 'svg a', 'a']) {
    try {
      await win().click(await win().find(css));
      clicked.push(css);
    } catch {
      // Removed by the sanitizer: nothing to click, which is as good.
    }
    await sleep(500);
  }
  // At least the link to the private address is still there to click (its text is kept even if its target is not).
  console.log(`  clicked in the paper: ${clicked.join(', ') || 'nothing'}`);
  assert.ok(clicked.length > 0, 'nothing clickable in the paper: the test did not exercise the links');
  await win().frame(null);
  await sleep(1500);

  if (process.env.NIGHTMAIL_E2E_SHOTS) {
    const { writeFileSync } = await import('node:fs');
    writeFileSync(`${process.env.NIGHTMAIL_E2E_SHOTS}/reader.png`, await win().screenshot());
  }
  assert.deepEqual(hits, [], 'nothing reached the canary');
  assert.match(await win().url(), APP_ORIGIN);
  assert.equal(await win().title(), title);
  assert.equal(await win().run('return window.__mailRan === undefined'), true);
  assert.equal(await win().windowCount(), 1);
  // The mail is still shown (the reader did not go blank or away).
  assert.equal(await win().run('return document.querySelectorAll("iframe").length'), 1);
});
