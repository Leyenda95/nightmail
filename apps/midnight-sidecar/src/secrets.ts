// The Blockfrost project key (preprod) and keeping it out of everything the sidecar writes.
//
// The key travels inside the indexer and node URLs (`?project_id=`), because the SDK clients only accept URLs, and
// errors from fetch, WebSocket or midnight-js often quote the full URL. So every boundary where text leaves the
// process goes through `redact`: stdout replies (rpc.ts) and stderr (installed by stdio.ts before any dependency
// loads, so it also covers what dependencies print). The core redacts again on its side.

/** A Blockfrost project id: 16 to 64 ASCII letters and digits, nothing else (the core checks the same). */
export const PROJECT_KEY = /^[A-Za-z0-9]{16,64}$/;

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

type Write = (chunk: unknown, encoding?: unknown, cb?: unknown) => boolean;

/**
 * Every write to stderr goes through `redact`: console.*, dependencies writing to process.stderr directly, and the
 * stdout writes stdio.ts diverts here. A chunk with nothing to hide is written untouched.
 */
export function redactStderr(): void {
  const realWrite = process.stderr.write.bind(process.stderr) as Write;
  process.stderr.write = ((chunk: unknown, encoding?: unknown, cb?: unknown) => {
    const text = typeof chunk === 'string'
      ? (typeof encoding === 'string' && !/^utf-?8$/i.test(encoding) ? Buffer.from(chunk, encoding as BufferEncoding).toString('utf8') : chunk)
      : chunk instanceof Uint8Array ? Buffer.from(chunk).toString('utf8') : String(chunk);
    const clean = redact(text);
    if (clean === text && (typeof chunk === 'string' || chunk instanceof Uint8Array)) return realWrite(chunk, encoding, cb);
    return typeof encoding === 'function' ? realWrite(clean, encoding) : realWrite(clean, 'utf8', cb);
  }) as typeof process.stderr.write;
}
