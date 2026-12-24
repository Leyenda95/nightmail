// The operator's notice «use the mailboxes for now», as the bulletin of news carries it.
//
// Mail of a conversation in private boxes never goes to its recipient's mailbox because of what this server answers: it
// waits in the app. When the boxes are down for hours the operator tells every app at once with a notice signed by a
// key this server does not have (tools/detour.ts makes both). The server only passes its bytes on: it cannot make one,
// change it or make it last longer, and the app checks it all (`mail/detour.rs` in the desktop core has the format).
//
// The file is `detour-notice`, beside the mail database, read again every few seconds: leaving it there, replacing it
// or removing it needs no restart. Whatever is not a notice by its length and version is not served, and said once.
import { readFileSync } from 'node:fs';
import path from 'node:path';
import type { Logger } from '../log.ts';

export const NOTICE_BYTES = 90;
const NOTICE_VERSION = 1;
export const DEFAULT_DETOUR_REFRESH_MS = 10_000;

/** The notice's file for a server whose database is `databaseFile`. */
export const detourFile = (databaseFile: string): string => path.join(path.dirname(databaseFile), 'detour-notice');

export class DetourNotice {
  #said = '';
  readonly #file: string;
  readonly #log: Logger;
  readonly #changed: (notice: Buffer | undefined) => void;

  /** `changed` is told what is read each time. */
  constructor(file: string, log: Logger, changed: (notice: Buffer | undefined) => void) {
    this.#file = file;
    this.#log = log;
    this.#changed = changed;
  }

  #read(): { notice?: Buffer; what: string } {
    let raw: Buffer;
    try {
      raw = readFileSync(this.#file);
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code;
      return { what: code === 'ENOENT' ? '' : `its file cannot be read (${code ?? 'unknown'})` };
    }
    if (raw.length !== NOTICE_BYTES || raw[0] !== NOTICE_VERSION) return { what: 'its file is not a notice: nothing is served' };
    const time = (at: number) => new Date(Number(raw.readBigUInt64BE(at)) * 1000);
    const until = time(18);
    const when = Number.isNaN(until.getTime()) ? '?' : until.toISOString();
    return { notice: raw, what: `notice ${raw.readBigUInt64BE(2)} served, ${raw[1] === 1 ? `mailboxes until ${when}` : 'it is over'}` };
  }

  /** Reads the file again. Never throws. */
  refresh(): void {
    const { notice, what } = this.#read();
    this.#changed(notice);
    if (what === this.#said) return;
    this.#said = what;
    if (what === '') this.#log.info('detour: no notice');
    else if (notice) this.#log.info(`detour: ${what}`);
    else this.#log.warn(`detour: ${what}`);
  }

  /** Reads now and then every `refreshMs`; returns the function that stops it. The timer never keeps the process up. */
  start(refreshMs: number = DEFAULT_DETOUR_REFRESH_MS): () => void {
    this.refresh();
    const timer = setInterval(() => this.refresh(), refreshMs);
    timer.unref();
    return () => clearInterval(timer);
  }
}
