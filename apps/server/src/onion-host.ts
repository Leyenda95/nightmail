// The mailbox API's onion address, read from the `hostname` file tor writes (NIGHTMAIL_API_ONION_HOSTNAME_FILE,
// infra/preprod/tor). The server never depends on it: without the file it starts and serves its clearnet name, and
// it reads the file again every `refreshMs` (one minute) until the address appears. A valid address replaces the
// current one (restored keys, a new address); a missing or broken file keeps the last valid one (tor rewrites the
// file at every start). Every change is logged once, never on every read.
import { readOnionHostname } from './config.ts';
import type { Logger } from './log.ts';

export const DEFAULT_ONION_REFRESH_MS = 60_000;

export class OnionHost {
  #host: string | undefined;
  #problem: string | undefined;
  readonly #file: string;
  readonly #log: Logger;

  constructor(file: string, log: Logger) {
    this.#file = file;
    this.#log = log;
  }

  /** The onion address accepted now (`<56 letters>.onion`), or undefined while none has been read. */
  get host(): string | undefined {
    return this.#host;
  }

  /** Reads the file again. Never throws. */
  refresh(): void {
    let name: string;
    try {
      name = readOnionHostname(this.#file);
    } catch (error) {
      const problem = error instanceof Error ? error.message : String(error);
      if (problem !== this.#problem) {
        this.#problem = problem;
        const now = this.#host ? `still accepting ${this.#host}` : 'running without the onion address';
        this.#log.warn(`${problem}: ${now}, read again every minute`);
      }
      return;
    }
    this.#problem = undefined;
    if (name !== this.#host) {
      this.#log.info(`onion address ${name}: requests signed for it are accepted`);
      this.#host = name;
    }
  }

  /** Reads now and then every `refreshMs`; returns the function that stops it. The timer never keeps the process up. */
  start(refreshMs: number = DEFAULT_ONION_REFRESH_MS): () => void {
    this.refresh();
    const timer = setInterval(() => this.refresh(), refreshMs);
    timer.unref();
    return () => clearInterval(timer);
  }
}
