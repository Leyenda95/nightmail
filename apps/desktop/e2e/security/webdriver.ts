// A minimal W3C WebDriver client over fetch, enough for the security tests: no dependencies. It talks to tauri-driver
// (tools/dev/e2e-security.ps1 starts it), which starts the app through msedgedriver.

export const DRIVER = process.env.NIGHTMAIL_E2E_DRIVER ?? 'http://127.0.0.1:4444';

async function call(method: string, path: string, body?: unknown): Promise<unknown> {
  const res = await fetch(DRIVER + path, {
    method,
    headers: { 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const json = (await res.json()) as { value: unknown };
  if (!res.ok) throw new Error(`${method} ${path}: ${JSON.stringify(json.value).slice(0, 300)}`);
  return json.value;
}

export interface Session {
  url(): Promise<string>;
  title(): Promise<string>;
  windowCount(): Promise<number>;
  /** Runs `script` (a function body) in the page and returns what it returns. */
  run<T>(script: string, ...args: unknown[]): Promise<T>;
  /** Runs `script` (a function body) in the page; it ends by calling `done(value)` (the last argument). */
  runAsync<T>(script: string, ...args: unknown[]): Promise<T>;
  /** The first element matching a CSS selector, in the current frame (a WebDriver element reference). */
  find(css: string): Promise<Element>;
  click(element: Element): Promise<void>;
  /** Moves into `frame` (an iframe element), or back to the parent frame with `null`. */
  frame(frame: Element | null): Promise<void>;
  /** A PNG of the window. */
  screenshot(): Promise<Buffer>;
  close(): Promise<void>;
}

export type Element = Record<string, string>;

/** Starts the app at `application` (with `args` on its command line) and opens a session on its window. */
export async function startApp(application: string, args: string[] = []): Promise<Session> {
  const created = (await call('POST', '/session', {
    capabilities: { alwaysMatch: { 'tauri:options': { application, args } } },
  })) as { sessionId: string };
  const s = (p: string) => `/session/${created.sessionId}${p}`;
  return {
    url: async () => (await call('GET', s('/url'))) as string,
    title: async () => (await call('GET', s('/title'))) as string,
    windowCount: async () => ((await call('GET', s('/window/handles'))) as string[]).length,
    run: async <T>(script: string, ...a: unknown[]) => (await call('POST', s('/execute/sync'), { script, args: a })) as T,
    runAsync: async <T>(script: string, ...a: unknown[]) =>
      (await call('POST', s('/execute/async'), { script: `const done = arguments[arguments.length - 1];\n${script}`, args: a })) as T,
    find: async (css: string) => (await call('POST', s('/element'), { using: 'css selector', value: css })) as Element,
    click: async (element: Element) => {
      await call('POST', s(`/element/${Object.values(element)[0]}/click`), {});
    },
    frame: async (frame: Element | null) => {
      await (frame === null ? call('POST', s('/frame/parent'), {}) : call('POST', s('/frame'), { id: frame }));
    },
    screenshot: async () => Buffer.from((await call('GET', s('/screenshot'))) as string, 'base64'),
    close: async () => {
      await call('DELETE', s(''));
    },
  };
}

export type InvokeResult = { ok: true; value: unknown } | { ok: false; error: string };

/** Calls a core command through the page's IPC, as the UI does. */
export function invoke(session: Session, command: string, args: Record<string, unknown> = {}): Promise<InvokeResult> {
  return session.runAsync<InvokeResult>(
    `window.__TAURI_INTERNALS__.invoke(arguments[0], arguments[1])
       .then((value) => done({ ok: true, value: value ?? null }), (e) => done({ ok: false, error: typeof e === 'string' ? e : JSON.stringify(e) }));`,
    command,
    args,
  );
}

export const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** Waits until `check` is true, or fails after `ms`. */
export async function waitFor(what: string, check: () => Promise<boolean>, ms = 15_000): Promise<void> {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await check()) return;
    await sleep(250);
  }
  throw new Error(`timed out waiting for ${what}`);
}
