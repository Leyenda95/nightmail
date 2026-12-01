// CLI logic, kept apart from cli.ts so it can be tested.
import { parseArgs } from "node:util";
import { buildMessage } from "./message.ts";
import { ConnectError, sendMail, SmtpError } from "./smtp-client.ts";
import { DEFAULT_ROTATION, TEMPLATES } from "./templates.ts";

const USAGE = `Usage: node tools/demo-mailer/src/cli.ts --to <address[=template]> [--to ...] [options]

  --to <address>       Recipient (repeatable, required). With "address=template"
                       only that template is sent to it.
  --count <N>          Emails per recipient (default 1)
  --template <name>    ${Object.keys(TEMPLATES).join(", ")} (default: rotates through the normal ones)
  --name <name>        Name for the greetings (default: neutral greeting)
  --size-kb <N>        Size of the "long" template (default 256)
  --host <host>        SMTP server (default 127.0.0.1)
  --port <port>        SMTP port (default 2525)
  --retry-for <s>      Keep retrying a temporary refusal (4xx) for up to this many
                       seconds, as a mail server would (default 120, 0 = never)
  --help               Show this help`;

/** First wait before retrying a temporary refusal; doubles each time up to `RETRY_MAX_MS`. */
const RETRY_FIRST_MS = 2_000;
const RETRY_MAX_MS = 30_000;

export type Sleep = (ms: number) => Promise<void>;

const realSleep: Sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export interface Recipient {
  address: string;
  template: string | undefined;
}

export interface Settings {
  recipients: Recipient[];
  count: number;
  template: string | undefined;
  name: string | undefined;
  sizeKb: number;
  host: string;
  port: number;
  /** Seconds to keep retrying a temporary refusal. */
  retryFor: number;
}

function nonNegativeInt(value: string, name: string): number {
  if (!/^(0|[1-9]\d*)$/.test(value)) throw new Error(`--${name} must be a non-negative integer`);
  return Number(value);
}

function positiveInt(value: string, name: string): number {
  if (!/^[1-9]\d*$/.test(value)) throw new Error(`--${name} must be a positive integer`);
  return Number(value);
}

function checkTemplate(name: string): string {
  if (!Object.hasOwn(TEMPLATES, name)) throw new Error(`unknown template: ${name}`);
  return name;
}

function parsePort(value: string): number {
  const port = positiveInt(value, "port");
  if (port > 65535) throw new Error("--port must be between 1 and 65535");
  return port;
}

/** `address` or `address=template`; the address may not contain spaces, CR/LF, `<>` or non-ASCII. */
export function parseRecipient(value: string): Recipient {
  const eq = value.lastIndexOf("=");
  const address = eq > 0 ? value.slice(0, eq) : value;
  if (!/^[\x21-\x7e]+$/.test(address) || /[<>]/.test(address)) throw new Error(`invalid address: ${JSON.stringify(address)}`);
  return { address, template: eq > 0 ? checkTemplate(value.slice(eq + 1)) : undefined };
}

export function parseSettings(argv: string[]): Settings | "help" {
  const { values } = parseArgs({
    args: argv,
    options: {
      to: { type: "string", multiple: true },
      count: { type: "string", default: "1" },
      template: { type: "string" },
      name: { type: "string" },
      "size-kb": { type: "string", default: "256" },
      host: { type: "string", default: "127.0.0.1" },
      port: { type: "string", default: "2525" },
      "retry-for": { type: "string", default: "120" },
      help: { type: "boolean", default: false },
    },
  });
  if (values.help) return "help";
  if (!values.to?.length) throw new Error("missing --to");
  return {
    recipients: values.to.map(parseRecipient),
    count: positiveInt(values.count, "count"),
    template: values.template === undefined ? undefined : checkTemplate(values.template),
    name: values.name,
    sizeKb: positiveInt(values["size-kb"], "size-kb"),
    host: values.host,
    port: parsePort(values.port),
    retryFor: nonNegativeInt(values["retry-for"], "retry-for"),
  };
}

function templateName(settings: Settings, recipient: Recipient, i: number): string {
  return recipient.template ?? settings.template ?? DEFAULT_ROTATION[i % DEFAULT_ROTATION.length] ?? "welcome";
}

interface Outcome {
  line: string;
  ok: boolean;
  /** No point in continuing (no server). */
  abort?: boolean;
  /** A temporary refusal (4xx): worth trying again later. */
  transient?: boolean;
}

const isTransient = (code: number | undefined): boolean => code !== undefined && code >= 400 && code < 500;

/** Sends one email (`i`: index for this recipient, `seq`: index in the whole batch). */
async function sendOne(settings: Settings, recipient: Recipient, i: number, seq: number): Promise<Outcome> {
  const name = templateName(settings, recipient, i);
  const spec = TEMPLATES[name]!({
    to: { address: recipient.address },
    ...(settings.name !== undefined && { name: settings.name }),
    index: seq,
    now: new Date(),
    sizeKb: settings.sizeKb,
  });
  const label = `[${name}] ${recipient.address}`;
  try {
    const result = await sendMail({
      host: settings.host,
      port: settings.port,
      from: spec.from.address,
      to: [recipient.address],
      data: buildMessage(spec),
    });
    const rejected = result.rejected[0];
    if (rejected) {
      return { line: `REJECTED  ${label}: ${rejected.code} ${rejected.text}`, ok: false, transient: isTransient(rejected.code) };
    }
    return { line: `ACCEPTED  ${label}`, ok: true };
  } catch (error) {
    if (error instanceof ConnectError) {
      const hint = `Is the server running at ${settings.host}:${settings.port}?`;
      return { line: `ERROR     ${label}: ${error.message}\n${hint}`, ok: false, abort: true };
    }
    if (!(error instanceof SmtpError)) throw error;
    const verdict = error.code === undefined ? "ERROR    " : "REJECTED ";
    return { line: `${verdict} ${label}: ${error.message}`, ok: false, transient: isTransient(error.code) };
  }
}

/**
 * Sends one email and, like a mail server, tries again after a temporary refusal (4xx: for instance a NightMail
 * address created a moment ago that the server does not see yet) until `retryFor` seconds of waiting are used up,
 * waiting 2 s, 4 s, 8 s… (at most 30 s) in between. Each retry is reported on its own line.
 */
async function sendRetrying(
  settings: Settings,
  recipient: Recipient,
  [i, seq]: [number, number],
  out: (line: string) => void,
  sleep: Sleep,
): Promise<Outcome> {
  let waited = 0;
  let wait = RETRY_FIRST_MS;
  for (;;) {
    const outcome = await sendOne(settings, recipient, i, seq);
    if (!outcome.transient || waited + wait > settings.retryFor * 1_000) return outcome;
    out(`${outcome.line.replace(/^REJECTED /, "RETRY    ")} (again in ${wait / 1_000} s)`);
    await sleep(wait);
    waited += wait;
    wait = Math.min(wait * 2, RETRY_MAX_MS);
  }
}

/** Runs the CLI and returns the exit code (0 if everything was accepted). `sleep` waits between retries. */
export async function run(argv: string[], out: (line: string) => void, sleep: Sleep = realSleep): Promise<number> {
  let settings: Settings | "help";
  try {
    settings = parseSettings(argv);
  } catch (error) {
    out(`${(error as Error).message}\n${USAGE}`);
    return 2;
  }
  if (settings === "help") {
    out(USAGE);
    return 0;
  }
  let failures = 0;
  let seq = 0;
  for (const recipient of settings.recipients) {
    for (let i = 0; i < settings.count; i++) {
      const { line, ok, abort } = await sendRetrying(settings, recipient, [i, seq++], out, sleep);
      out(line);
      if (abort) return 1;
      if (!ok) failures++;
    }
  }
  out(failures === 0 ? "All delivered." : `${failures} failed send(s).`);
  return failures === 0 ? 0 : 1;
}
