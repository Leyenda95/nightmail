// El interruptor «usad los buzones por ahora» (solo para el operador; la clave privada nunca va al servidor).
//
// 1. Una vez, en tu PC:   node tools/detour.ts clave <carpeta> <dominio>      (la clave pública que escribe va en la app)
// 2. Para activarlo:      node tools/detour.ts activar <carpeta> <horas>      (24 como mucho; para alargarlo, repítelo)
// 3. Para terminarlo:     node tools/detour.ts terminar <carpeta>
// Tras 2 y 3, copia <carpeta>/detour-notice junto a la base de datos del servidor de correo: lo sirve sin reiniciarse.
//
// Only Node's own modules, so the file can be used alone on another computer. The format is described and checked in
// apps/desktop/src-tauri/src/mail/detour.rs; the server only passes it on (apps/server/src/mailbox/detour.ts).
import { createPrivateKey, createPublicKey, generateKeyPairSync, type KeyObject, sign } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import path from 'node:path';

const MAX_HOURS = 24;
const LABEL = Buffer.from('nightmail/detour/v1', 'utf8');

export type Order = { on: boolean; serial: number; from: number; until: number };

/** The signed notice, 90 bytes. */
export function notice(key: KeyObject, domain: string, order: Order): Buffer {
  const signed = Buffer.alloc(26);
  signed[0] = 1;
  signed[1] = order.on ? 1 : 0;
  [order.serial, order.from, order.until].forEach((n, i) => signed.writeBigUInt64BE(BigInt(n), 2 + i * 8));
  return Buffer.concat([signed, sign(null, Buffer.concat([LABEL, signed, Buffer.from(domain.toLowerCase(), 'utf8')]), key)]);
}

/** The public half as the app takes it: 32 bytes in hex. */
export const publicHex = (key: KeyObject): string =>
  createPublicKey(key).export({ format: 'der', type: 'spki' }).subarray(-32).toString('hex');

/** Written whole or not at all. */
function put(file: string, data: string | Buffer, mode: number): void {
  writeFileSync(`${file}.tmp`, data, { mode });
  renameSync(`${file}.tmp`, file);
}

export function makeKey(dir: string, domain: string): string {
  if (!/^[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?$/i.test(domain)) throw new Error('el dominio no es válido');
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  const file = path.join(dir, 'detour.key');
  if (existsSync(file)) throw new Error(`ya hay una clave en ${file}: no se toca`);
  const { privateKey } = generateKeyPairSync('ed25519');
  writeFileSync(file, privateKey.export({ format: 'pem', type: 'pkcs8' }), { mode: 0o600, flag: 'wx' });
  const pub = publicHex(privateKey);
  put(path.join(dir, 'detour.json'), `${JSON.stringify({ domain: domain.toLowerCase(), publicKey: pub, serial: 0 }, null, 2)}\n`, 0o600);
  return pub;
}

/** Signs the next notice (`hours`, or `undefined`: it is over) and leaves it in `<dir>/detour-notice`. */
export function order(dir: string, hours: number | undefined, nowMs: number = Date.now()): { file: string; order: Order } {
  if (hours !== undefined && !(hours > 0 && hours <= MAX_HOURS)) throw new Error(`las horas van de más de 0 a ${MAX_HOURS}`);
  const stateFile = path.join(dir, 'detour.json');
  const state = JSON.parse(readFileSync(stateFile, 'utf8')) as { domain: string; publicKey: string; serial: number };
  const key = createPrivateKey(readFileSync(path.join(dir, 'detour.key')));
  const from = Math.floor(nowMs / 1000);
  // Always above the last one, also if this computer's clock was put back.
  const next: Order = { on: hours !== undefined, serial: Math.max(state.serial + 1, from), from, until: from + Math.floor((hours ?? 0) * 3600) };
  put(stateFile, `${JSON.stringify({ ...state, serial: next.serial }, null, 2)}\n`, 0o600);
  const file = path.join(dir, 'detour-notice');
  put(file, notice(key, state.domain, next), 0o644);
  return { file, order: next };
}

function main([what, dir, value]: string[]): void {
  const say = (text: string) => process.stdout.write(`${text}\n`);
  if (what === 'clave' && dir && value) {
    say(`Clave pública (va en la app, detour_key): ${makeKey(dir, value)}`);
  } else if ((what === 'activar' && dir && value) || (what === 'terminar' && dir)) {
    const made = order(dir, what === 'activar' ? Number(value) : undefined);
    say(made.order.on ? `Firmado: buzones hasta ${new Date(made.order.until * 1000).toLocaleString('es-ES')}.` : 'Firmado: se acabó, todo vuelve a los casilleros.');
    say(`Copia ${made.file} junto a la base de datos del servidor de correo.`);
  } else {
    throw new Error('uso: clave <carpeta> <dominio> | activar <carpeta> <horas> | terminar <carpeta>');
  }
}

if (import.meta.main) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    process.stderr.write(`ERROR: ${error instanceof Error ? error.message : String(error)}\n`);
    process.exitCode = 1;
  }
}
