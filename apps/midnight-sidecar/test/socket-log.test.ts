import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createServer as createHttpServer } from 'node:http';
import { createServer as createTcpServer, type Server } from 'node:net';
import { describeError, installSocketErrorLog, socketLogLine } from '../src/socketLog.ts';

const KEY = 'abcdefabcdefabcdef';

test('describeError gives name, message, code and the cause', () => {
  const cause = Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' });
  assert.equal(describeError(new TypeError('fetch failed', { cause })), 'TypeError: fetch failed, cause: connect ECONNREFUSED (ECONNREFUSED)');
  assert.equal(describeError(Object.assign(new Error('getaddrinfo ENOTFOUND x'), { code: 'ENOTFOUND' })), 'Error: getaddrinfo ENOTFOUND x (ENOTFOUND)');
  assert.equal(describeError(new TypeError()), 'TypeError');
});

test('describeError never lets the Blockfrost key through and survives odd values', () => {
  assert.ok(!describeError(new Error(`failed wss://x/api?project_id=${KEY}`)).includes(KEY));
  assert.equal(describeError(null), 'no details');
  assert.equal(describeError({ get message(): string { throw new Error('getter'); } }), 'Error');
  assert.equal(describeError({ name: 'X', message: { nested: true } }), 'X');
});

test('socketLogLine: only WebSocket handshakes, failed or not answered with 101, and abnormal closes', () => {
  const ws = { upgrade: 'websocket', path: `/?project_id=${KEY}` };
  assert.equal(socketLogLine('undici:request:error', { request: ws, error: new Error('other side closed') }),
    'websocket could not connect: Error: other side closed');
  assert.equal(socketLogLine('undici:request:error', { request: { upgrade: null }, error: new Error('x') }), null);
  assert.equal(socketLogLine('undici:request:headers', { request: ws, response: { statusCode: 403 } }), 'websocket refused by the server: HTTP 403');
  assert.equal(socketLogLine('undici:request:headers', { request: ws, response: { statusCode: 101 } }), null);
  assert.equal(socketLogLine('undici:request:headers', { request: {}, response: { statusCode: 500 } }), null);
  assert.equal(socketLogLine('undici:websocket:socket_error', Object.assign(new Error('read ECONNRESET'), { code: 'ECONNRESET' })),
    'websocket connection error: Error: read ECONNRESET (ECONNRESET)');
  assert.equal(socketLogLine('undici:websocket:close', { code: 1006, reason: '' }), 'websocket closed: code 1006');
  assert.equal(socketLogLine('undici:websocket:close', { code: 4403, reason: 'Forbidden' }), 'websocket closed: code 4403, reason: Forbidden');
  assert.equal(socketLogLine('undici:websocket:close', { code: 1000, reason: '' }), null);
  assert.equal(socketLogLine('undici:other', {}), null);
});

async function listen(server: Server | ReturnType<typeof createHttpServer>): Promise<number> {
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  return (server.address() as { port: number }).port;
}

async function connectAndLog(port: number): Promise<string[]> {
  const lines: string[] = [];
  const stop = installSocketErrorLog((line) => lines.push(line));
  try {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/?project_id=${KEY}`);
    await new Promise<void>((resolve) => ws.addEventListener('close', () => resolve()));
    await new Promise((resolve) => setImmediate(resolve));
  } finally {
    stop();
  }
  assert.ok(lines.every((l) => !l.includes(KEY)), lines.join('\n'));
  return lines;
}

test('a real handshake the server refuses logs its HTTP status and the close', async () => {
  const server = createHttpServer((_req, res) => { res.statusCode = 403; res.end(); });
  try {
    const lines = await connectAndLog(await listen(server));
    assert.ok(lines.includes('[sidecar] websocket refused by the server: HTTP 403'), lines.join('\n'));
    assert.ok(lines.includes('[sidecar] websocket closed: code 1006'), lines.join('\n'));
  } finally {
    server.close();
  }
});

test('a real connection the server drops logs the cause', async () => {
  const server = createTcpServer((socket) => socket.destroy());
  try {
    const lines = await connectAndLog(await listen(server));
    assert.ok(lines.some((l) => l.startsWith('[sidecar] websocket could not connect: ')), lines.join('\n'));
  } finally {
    server.close();
  }
});
