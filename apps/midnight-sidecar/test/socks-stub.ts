// A SOCKS5 server standing in for the core's Tor bridge in tests: username/password authentication (RFC 1929) and
// CONNECT, like the bridge. It records what each connection asked for (user name, address type, host, port) and
// sends it on to a place on this machine chosen by the test, or answers 1 (as the bridge does while Tor is not ready).
import net, { type Socket } from 'node:net';

export type SocksHit = { user: string; atyp: number; host: string; port: number };

export type SocksStub = {
  port: number;
  hits: SocksHit[];
  /** While false, every CONNECT is answered 1 ("general failure"), as the bridge does while Tor is not ready. */
  ready: boolean;
  close: () => Promise<void>;
};

/** Reads exactly `n` bytes from the socket (paused mode). */
function reader(socket: Socket) {
  let buffered = Buffer.alloc(0);
  const waiting: { n: number; resolve: (b: Buffer) => void; reject: (e: Error) => void }[] = [];
  const pump = () => {
    while (waiting.length > 0 && buffered.length >= waiting[0].n) {
      const { n, resolve } = waiting.shift()!;
      resolve(buffered.subarray(0, n));
      buffered = buffered.subarray(n);
    }
  };
  const onData = (chunk: Buffer) => {
    buffered = Buffer.concat([buffered, chunk]);
    pump();
  };
  socket.on('data', onData);
  socket.on('close', () => waiting.splice(0).forEach((w) => w.reject(new Error('closed'))));
  return {
    read: (n: number) => new Promise<Buffer>((resolve, reject) => {
      waiting.push({ n, resolve, reject });
      pump();
    }),
    /** Stops reading and returns what arrived beyond the handshake. */
    release: () => {
      socket.off('data', onData);
      return buffered;
    },
  };
}

/**
 * Starts the stub on 127.0.0.1. `password`: the only one accepted. `target`: where a CONNECT to `host:port` really
 * goes (on this machine), or null to answer 4 ("host unreachable").
 */
export async function socksStub(password: string, target: (host: string, port: number) => { host: string; port: number } | null): Promise<SocksStub> {
  const hits: SocksHit[] = [];
  const open = new Set<Socket>();
  const stub: SocksStub = { port: 0, hits, ready: true, close: async () => {} };
  const server = net.createServer(async (client) => {
    open.add(client);
    client.on('close', () => open.delete(client));
    client.on('error', () => {});
    const { read, release } = reader(client);
    try {
      const [, methods] = await read(2);
      await read(methods);
      client.write(Buffer.from([5, 2]));
      const [, userLength] = await read(2);
      const user = (await read(userLength)).toString('utf8');
      const [passwordLength] = await read(1);
      const given = (await read(passwordLength)).toString('utf8');
      if (given !== password) {
        client.end(Buffer.from([1, 1]));
        return;
      }
      client.write(Buffer.from([1, 0]));
      const [, , , atyp] = await read(4);
      let host: string;
      if (atyp === 3) host = (await read((await read(1))[0])).toString('utf8');
      else if (atyp === 1) host = [...await read(4)].join('.');
      else host = (await read(16)).toString('hex');
      const port = (await read(2)).readUInt16BE(0);
      hits.push({ user, atyp, host, port });
      const failure = (code: number) => client.end(Buffer.from([5, code, 0, 1, 0, 0, 0, 0, 0, 0]));
      if (!stub.ready) return failure(1);
      const to = target(host, port);
      if (to === null) return failure(4);
      const upstream = net.connect(to);
      open.add(upstream);
      upstream.on('close', () => open.delete(upstream));
      upstream.once('error', () => failure(5));
      upstream.once('connect', () => {
        client.write(Buffer.from([5, 0, 0, 1, 0, 0, 0, 0, 0, 0]));
        const early = release();
        if (early.length > 0) upstream.write(early);
        client.pipe(upstream).pipe(client);
        upstream.on('error', () => client.destroy());
        client.on('close', () => upstream.destroy());
      });
    } catch {
      client.destroy();
    }
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  stub.port = (server.address() as net.AddressInfo).port;
  stub.close = () => new Promise((resolve) => {
    for (const socket of open) socket.destroy();
    server.close(() => resolve());
  });
  return stub;
}
