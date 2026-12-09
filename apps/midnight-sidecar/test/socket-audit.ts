// Socket audit: records every TCP connection the process really opens (`net.Socket.prototype.connect`, which every
// TCP client of Node goes through: undici, http/https agents, `ws`, `net.connect`, `tls.connect`) and every name it
// looks up in this machine's DNS (`dns.lookup`, which `connect` uses for names, and `dns.resolve*`). Must be installed before egress.ts, so
// egress.ts's gate wraps it: what the gate refuses never reaches here, the audit only sees what really went out.
//
// In process: `import { audit } from './socket-audit.ts'` before importing the sidecar's modules. As a preload of the
// real sidecar process (test-devnet/tor.devnet.ts): `--import <this file>` with NIGHTMAIL_SOCKET_AUDIT_OUT=<file>, and
// the records are written there as JSON when the process exits.
import dns from 'node:dns';
import { writeFileSync } from 'node:fs';
import net from 'node:net';
import { syncBuiltinESMExports } from 'node:module';

export type Audit = { connects: { host: string; port: string }[]; lookups: string[] };

export const audit: Audit = { connects: [], lookups: [] };

const realConnect = net.Socket.prototype.connect;
net.Socket.prototype.connect = function connect(this: net.Socket, ...args: unknown[]) {
  const first = Array.isArray(args[0]) ? args[0][0] : args[0];
  if (typeof first === 'object' && first !== null) {
    const { host, port, path } = first as { host?: string; port?: unknown; path?: string };
    if (path === undefined) audit.connects.push({ host: host ?? 'localhost', port: String(port) });
  } else if (typeof first === 'number' || /^\d+$/.test(String(first))) {
    audit.connects.push({ host: typeof args[1] === 'string' ? args[1] : 'localhost', port: String(first) });
  }
  return (realConnect as (...a: unknown[]) => net.Socket).apply(this, args);
} as typeof realConnect;

// Every way to ask this machine's DNS: `lookup`, `lookupService`, `reverse` and the `resolve*` family, callback and
// promise forms, the module's and any `Resolver`'s.
const ASKS = [
  'lookup', 'lookupService', 'reverse', 'resolve', 'resolve4', 'resolve6', 'resolveAny', 'resolveCaa', 'resolveCname',
  'resolveMx', 'resolveNaptr', 'resolveNs', 'resolvePtr', 'resolveSoa', 'resolveSrv', 'resolveTlsa', 'resolveTxt',
];
for (const target of [dns, dns.promises, dns.Resolver.prototype, dns.promises.Resolver.prototype] as unknown as Record<string, unknown>[]) {
  for (const name of ASKS) {
    const real = target[name];
    if (typeof real !== 'function') continue;
    target[name] = function asked(this: unknown, ...args: unknown[]) {
      audit.lookups.push(String(args[0]));
      return real.apply(this, args);
    };
  }
}
syncBuiltinESMExports();

/** Literal 127.0.0.0/8 or ::1, the only addresses that never leave this machine. */
export const isLoopback = (host: string) => /^127\.\d+\.\d+\.\d+$/.test(host) || host === '::1' || host === '[::1]';

/** The connections to somewhere off this machine. */
export const escaped = (records: Audit = audit) => records.connects.filter((c) => !isLoopback(c.host));

const out = process.env.NIGHTMAIL_SOCKET_AUDIT_OUT;
if (out) process.on('exit', () => writeFileSync(out, JSON.stringify(audit)));
