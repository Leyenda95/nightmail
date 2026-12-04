// Keeping the Blockfrost project key out of everything the server and the sidecar write.
//
// The key travels inside the indexer and node URLs (`?project_id=`), because the SDK clients only accept URLs, and
// errors from fetch, WebSocket or midnight-js often quote the full URL (an error holding a `URL` object prints it
// inside `URLSearchParams { 'project_id' => '…' }`). So every boundary where text leaves the process goes through
// `redact`. The desktop app's Rust core has the same rule (`apps/desktop/src-tauri/src/redact.rs`); both replay
// `packages/test-vectors/redact/redact.json`.
//
// This module imports nothing: the sidecar installs it before any dependency loads (its stdio.ts), so it is imported
// as `@nightmail/midnight/redact`, never through the package index.

/** `project_id=<value>` (also with `=` percent-encoded, any case): the value runs while it looks like a URL value. */
const PROJECT_ID_PARAM = /(project_id(?:=|%3D))[A-Za-z0-9%._~*-]*/gi;
const MASK = '***';

const secrets = new Set<string>();

/** From now on `redact` removes `secret` wherever it appears. */
export function registerSecret(secret: string): void {
  if (secret) secrets.add(secret);
}

/** `text` without any registered secret nor any `project_id` value. */
export function redact(text: string): string {
  let out = text;
  if (/project_id/i.test(out)) out = out.replace(PROJECT_ID_PARAM, `$1${MASK}`);
  // In any case: a library may upper- or lower-case a URL or a header.
  for (const secret of secrets) out = maskIgnoringCase(out, secret);
  return out;
}

/** `text` with every occurrence of `secret`, in any (ASCII) case, masked. */
function maskIgnoringCase(text: string, secret: string): string {
  const lower = text.replace(/[A-Z]/g, (c) => c.toLowerCase()); // same offsets as `text`
  const needle = secret.replace(/[A-Z]/g, (c) => c.toLowerCase());
  let at = lower.indexOf(needle);
  if (at < 0) return text;
  let out = '';
  let copied = 0;
  for (; at >= 0; at = lower.indexOf(needle, copied)) {
    out += text.slice(copied, at) + MASK;
    copied = at + needle.length;
  }
  return out + text.slice(copied);
}
