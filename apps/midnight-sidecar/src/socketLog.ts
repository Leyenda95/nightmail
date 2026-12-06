// Why a WebSocket of the wallet SDK (its indexer subscriptions) failed, in the log.
//
// The SDK turns the socket's error event into text with `String(event)` (indexer-client WsSubscriptionClient.js,
// `toClientOrServerError`), so the wallet's `Wallet.Sync` log only reads "[object ErrorEvent]". The event itself holds
// nothing better either: Node's WebSocket (undici) fires an ErrorEvent with an empty message and a bare TypeError.
// The cause is only published on Node's diagnostics channels for undici, so the log listens there: a connection that
// could not be made (DNS, TLS, refused), a handshake the server answered with something other than 101, an error on an
// open socket, and a close that was not normal. Only those fields are written (never the URL or the request, which
// carry the Blockfrost key), and through `redact` anyway. Nothing about the connections changes.
import { subscribe, unsubscribe } from 'node:diagnostics_channel';
import { redact } from '@nightmail/midnight/redact';

const MAX_TEXT = 300;

const text = (value: unknown): string | null => {
  if (typeof value === 'string') return value === '' ? null : value.slice(0, MAX_TEXT);
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return null;
};

/** Reads `key` of `o` without letting a throwing getter escape. */
const field = (o: unknown, key: string): unknown => {
  if (typeof o !== 'object' || o === null) return undefined;
  try {
    return (o as Record<string, unknown>)[key];
  } catch {
    return undefined;
  }
};

/** An error as `name: message (code)`, plus its cause (one level). Redacted. */
export function describeError(error: unknown): string {
  if (typeof error !== 'object' || error === null) return redact(text(error) ?? 'no details');
  const name = text(field(error, 'name')) ?? 'Error';
  const message = text(field(error, 'message'));
  const code = text(field(error, 'code'));
  const cause = field(error, 'cause');
  const causeCode = text(field(cause, 'code'));
  const causeMessage = text(field(cause, 'message'));
  let out = message ? `${name}: ${message}` : name;
  if (code) out += ` (${code})`;
  if (causeMessage || causeCode) out += `, cause: ${[causeMessage, causeCode && `(${causeCode})`].filter(Boolean).join(' ')}`;
  return redact(out);
}

const isWebSocketRequest = (message: unknown): boolean => field(field(message, 'request'), 'upgrade') === 'websocket';

/** The log line for a message of one of undici's diagnostics channels, or null if it is not worth one. */
export function socketLogLine(channel: string, message: unknown): string | null {
  switch (channel) {
    case 'undici:request:error':
      return isWebSocketRequest(message) ? `websocket could not connect: ${describeError(field(message, 'error'))}` : null;
    case 'undici:request:headers': {
      const status = field(field(message, 'response'), 'statusCode');
      return isWebSocketRequest(message) && status !== 101 ? `websocket refused by the server: HTTP ${text(status) ?? '?'}` : null;
    }
    case 'undici:websocket:socket_error':
      return `websocket connection error: ${describeError(message)}`;
    case 'undici:websocket:close': {
      const code = field(message, 'code');
      if (code === 1000) return null;
      const reason = text(field(message, 'reason'));
      return redact(`websocket closed: code ${text(code) ?? '?'}${reason ? `, reason: ${reason}` : ''}`);
    }
    default:
      return null;
  }
}

const CHANNELS = ['undici:request:error', 'undici:request:headers', 'undici:websocket:socket_error', 'undici:websocket:close'];

/** Starts logging why WebSockets fail (see the top of this file). Returns how to stop (tests). */
export function installSocketErrorLog(log: (line: string) => void = (line) => console.error(line)): () => void {
  const listeners = CHANNELS.map((channel) => {
    const listener = (message: unknown) => {
      const line = socketLogLine(channel, message);
      if (line !== null) log(`[sidecar] ${line}`);
    };
    subscribe(channel, listener);
    return () => unsubscribe(channel, listener);
  });
  return () => listeners.forEach((stop) => stop());
}
