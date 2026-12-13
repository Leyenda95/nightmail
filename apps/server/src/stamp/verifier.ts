// The send stamp verifier as a long-lived child process: apps/server/stamp-verifier, a Rust program
// built on the Midnight ledger crates WITH proof verification. The npm package @midnightntwrk/ledger-v9 cannot do
// this: it is built without `proof-verifying` and its `wellFormed` accepts corrupted contract proofs.
//
// One JSON line per request on its stdin, one JSON line per answer on its stdout, in order (see its src/main.rs).
// Requests wait in a bounded queue (past it: VerifierBusy) and each has a deadline: one that is not answered in time
// kills the process, every pending request fails with VerifierUnavailable and the process is started again, after a
// pause that grows while it keeps failing. While it is not running (or never started) nothing is sent to it:
// `available()` says so and the requests fail at once with VerifierUnavailable.
//
// The process says it is ready only after checking itself (a real stamp verifies, tampered ones do not), and its
// ready line names the deployment it is built for: one that is not the server's (stamp/deployment.ts) is never
// used, and the operator is told loudly.
import { type ChildProcessWithoutNullStreams, spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import type { Logger } from '../log.ts';
import { STAMP_ADDRESS, STAMP_STATE_SHA256 } from './deployment.ts';

/**
 * The stamp's public values. ctx, nul, root, eph and server as 64 hex digits (root: the field element, most
 * significant first); `period`: the registry period it was proved for; `eph`: the ephemeral key of the one envelope
 * it is for; `server`: the identity of the one mail server it is for.
 */
export type StampPublic = { ctx: string; root: string; day: number; nul: string; period: number; eph: string; server: string };
/** The verifier's answer. `reason` is a short fixed code (debug log only). */
export type StampAnswer = ({ ok: true } & StampPublic) | { ok: false; reason: string };

/** The verifier is not running (or was restarted while the request waited). */
export class VerifierUnavailable extends Error {}
/** Too many requests are already waiting. */
export class VerifierBusy extends Error {}

export type StampVerifier = {
  /** Whether requests can be sent now. */
  available(): boolean;
  /** Every check but the proof (cheap). `tx`: the stamp, base64url without padding. */
  inspect(tx: string): Promise<StampAnswer>;
  /** Every check, the proof included (~5 ms). */
  verify(tx: string): Promise<StampAnswer>;
  close(): Promise<void>;
};

export type ProcessVerifierOptions = {
  /** The stamp-verifier binary. */
  binary: string;
  /** Its arguments: the fixed deployment file (packages/midnight/stamp/deploy.json). */
  args: readonly string[];
  log: Pick<Logger, 'info' | 'warn'>;
  /** Deadline of one request, from when it is sent. */
  requestTimeoutMs?: number;
  /** Deadline for the process to say it is ready. */
  startTimeoutMs?: number;
  /** Requests sent and not yet answered, at most. */
  maxPending?: number;
  /** First pause before starting it again; it doubles on each failure up to `maxRestartDelayMs`. */
  restartDelayMs?: number;
  maxRestartDelayMs?: number;
};

const HEX64 = /^[0-9a-f]{64}$/;
const REASON = /^[a-z]{1,16}$/;

/** The answer line, checked; undefined if it is not one. */
function parseAnswer(line: string): { id: number; answer: StampAnswer } | undefined {
  let value: unknown;
  try {
    value = JSON.parse(line);
  } catch {
    return undefined;
  }
  const v = value as Record<string, unknown> | null;
  if (typeof v !== 'object' || v === null || !Number.isSafeInteger(v['id'])) return undefined;
  const id = v['id'] as number;
  if (v['ok'] === false && typeof v['reason'] === 'string' && REASON.test(v['reason'])) return { id, answer: { ok: false, reason: v['reason'] } };
  const { ctx, root, day, nul, period, eph, server } = v;
  if (v['ok'] !== true) return undefined;
  for (const hex of [ctx, root, nul, eph, server]) if (typeof hex !== 'string' || !HEX64.test(hex)) return undefined;
  for (const n of [day, period]) if (!Number.isSafeInteger(n) || (n as number) < 0 || (n as number) > 0xffff_ffff) return undefined;
  return {
    id,
    answer: { ok: true, ctx: ctx as string, root: root as string, day: day as number, nul: nul as string, period: period as number, eph: eph as string, server: server as string },
  };
}

/** The ready line: `ready` if it is for the server's deployment, `other` if for another one, else undefined. */
function parseReady(line: string): 'ready' | 'other' | undefined {
  let value: unknown;
  try {
    value = JSON.parse(line);
  } catch {
    return undefined;
  }
  const v = value as Record<string, unknown> | null;
  if (typeof v !== 'object' || v === null || v['ready'] !== true) return undefined;
  return v['address'] === STAMP_ADDRESS && v['state'] === STAMP_STATE_SHA256 ? 'ready' : 'other';
}

type Pending = { resolve: (answer: StampAnswer) => void; reject: (error: Error) => void; timer: NodeJS.Timeout };

export class ProcessStampVerifier implements StampVerifier {
  private readonly options: Required<ProcessVerifierOptions>;
  private child: ChildProcessWithoutNullStreams | undefined;
  private ready = false;
  private closing = false;
  private nextId = 1;
  private readonly pending = new Map<number, Pending>();
  private restartTimer: NodeJS.Timeout | undefined;
  private restartDelay: number;
  private exited: Promise<void> = Promise.resolve();

  constructor(options: ProcessVerifierOptions) {
    this.options = {
      requestTimeoutMs: 2000, startTimeoutMs: 15_000, maxPending: 64, restartDelayMs: 1000, maxRestartDelayMs: 60_000, ...options,
    };
    this.restartDelay = this.options.restartDelayMs;
  }

  available(): boolean {
    return this.ready && !this.closing;
  }

  /**
   * Starts the process and waits until it is ready; rejects if it exits or is not ready in time (it is then started
   * again in the background, so `available()` may turn true later).
   */
  start(): Promise<void> {
    return this.launch();
  }

  private launch(): Promise<void> {
    if (this.closing) return Promise.reject(new VerifierUnavailable('stamp verifier: closing'));
    const { binary, args, log, startTimeoutMs } = this.options;
    // An empty environment: it needs none, and inherits nothing of the server's.
    const child = spawn(binary, args, { stdio: ['pipe', 'pipe', 'pipe'], env: {} });
    this.child = child;
    let readyNow: () => void = () => {};
    let failed: (error: Error) => void = () => {};
    const started = new Promise<void>((resolve, reject) => {
      readyNow = resolve;
      failed = reject;
    });
    const startDeadline = setTimeout(() => {
      failed(new VerifierUnavailable('stamp verifier: not ready in time'));
      child.kill('SIGKILL');
    }, startTimeoutMs);
    startDeadline.unref();
    this.exited = new Promise<void>((resolve) => {
      child.once('close', (code, signal) => {
        clearTimeout(startDeadline);
        const wasReady = this.ready && this.child === child;
        if (this.child === child) {
          this.child = undefined;
          this.ready = false;
        }
        this.failAll();
        failed(new VerifierUnavailable(`stamp verifier: exited (${signal ?? code})`));
        if (!this.closing) {
          log.warn(`stamp verifier: exited (${signal ?? `code ${code}`})${wasReady ? '' : ' before it was ready'}, starting it again in ${this.restartDelay / 1000} s`);
          this.scheduleRestart();
        }
        resolve();
      });
    });
    child.once('error', (error: NodeJS.ErrnoException) => {
      // spawn failure (e.g. ENOENT): 'close' follows.
      log.warn(`stamp verifier: cannot run ${binary} (${error.code ?? 'error'})`);
    });
    child.stdin.on('error', () => {}); // EPIPE when it died: 'close' handles it
    createInterface({ input: child.stderr }).on('line', (line) => log.warn(`stamp verifier: ${line.slice(0, 200)}`));
    createInterface({ input: child.stdout }).on('line', (line) => {
      if (!this.ready) {
        const ready = parseReady(line);
        if (ready === 'ready') {
          clearTimeout(startDeadline);
          this.ready = true;
          this.restartDelay = this.options.restartDelayMs;
          log.info(`stamp verifier: ready, checked itself (SendStamp ${STAMP_ADDRESS.slice(0, 16)}…)`);
          readyNow();
        } else if (ready === 'other') {
          log.warn('STAMP VERIFIER NOT USED: it is built for another SendStamp deployment than this server (rebuild apps/server/stamp-verifier from the same commit)');
          failed(new VerifierUnavailable('stamp verifier: built for another SendStamp deployment'));
          child.kill('SIGKILL');
        }
        return;
      }
      const parsed = parseAnswer(line);
      const waiting = parsed && this.pending.get(parsed.id);
      if (!parsed || !waiting) {
        log.warn('stamp verifier: unexpected answer, restarting it');
        child.kill('SIGKILL');
        return;
      }
      this.pending.delete(parsed.id);
      clearTimeout(waiting.timer);
      waiting.resolve(parsed.answer);
    });
    return started;
  }

  private scheduleRestart(): void {
    const delay = this.restartDelay;
    this.restartDelay = Math.min(this.options.maxRestartDelayMs, this.restartDelay * 2);
    this.restartTimer = setTimeout(() => {
      this.restartTimer = undefined;
      this.launch().catch(() => {}); // a failure schedules the next attempt itself
    }, delay);
    this.restartTimer.unref();
  }

  private failAll(): void {
    for (const [id, waiting] of this.pending) {
      clearTimeout(waiting.timer);
      waiting.reject(new VerifierUnavailable('stamp verifier: restarted'));
      this.pending.delete(id);
    }
  }

  inspect(tx: string): Promise<StampAnswer> {
    return this.request('inspect', tx);
  }

  verify(tx: string): Promise<StampAnswer> {
    return this.request('verify', tx);
  }

  private request(op: 'inspect' | 'verify', tx: string): Promise<StampAnswer> {
    const child = this.child;
    if (!this.available() || !child) return Promise.reject(new VerifierUnavailable('stamp verifier: not running'));
    if (this.pending.size >= this.options.maxPending) return Promise.reject(new VerifierBusy('stamp verifier: busy'));
    const id = this.nextId++;
    return new Promise<StampAnswer>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.options.log.warn('stamp verifier: a request timed out, restarting it');
        child.kill('SIGKILL'); // 'close' fails every pending request, this one included
      }, this.options.requestTimeoutMs);
      timer.unref();
      this.pending.set(id, { resolve, reject, timer });
      child.stdin.write(`${JSON.stringify({ id, op, tx })}\n`);
    });
  }

  /** Stops it for good: pending requests fail, no restart. */
  async close(): Promise<void> {
    this.closing = true;
    if (this.restartTimer) clearTimeout(this.restartTimer);
    this.failAll();
    const child = this.child;
    if (!child) return;
    child.stdin.end(); // it exits when stdin closes
    const kill = setTimeout(() => child.kill('SIGKILL'), 1000);
    kill.unref();
    await this.exited;
    clearTimeout(kill);
  }
}
