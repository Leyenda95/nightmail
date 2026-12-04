// Masks secrets in the process output.
//
// The SDK's RPC library prints the full URL (with the Blockfrost project_id) in its messages, and an error holding a
// `URL` object prints it inside `URLSearchParams { 'project_id' => '…' }`. Everything written to stdout and stderr
// goes through `redact` (shared with the sidecar, packages/midnight/src/redact.ts): every registered secret in any
// letter case, and any `project_id` value, are masked.
import { redact, registerSecret } from '@nightmail/midnight/redact';

type Writable = { write: (...args: never[]) => boolean };

/** Registers `secrets` and wraps `write` on stdout and stderr to mask them. */
export function installOutputRedaction(secrets: string[], streams: Writable[] = [process.stdout, process.stderr]): void {
  for (const secret of secrets) registerSecret(secret);
  for (const stream of streams) {
    const original = (stream.write as (...args: unknown[]) => boolean).bind(stream);
    (stream as { write: unknown }).write = (chunk: unknown, ...rest: unknown[]) => {
      if (typeof chunk === 'string') return original(redact(chunk), ...rest);
      if (chunk instanceof Uint8Array) return original(redact(Buffer.from(chunk).toString('utf8')), ...rest);
      return original(chunk, ...rest);
    };
  }
}
