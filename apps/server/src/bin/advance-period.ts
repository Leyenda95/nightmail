// Starts the registry's next period: `npm run advance-period -w apps/server -- <current period>`.
//
// A bono leaf is good until the period after the one it was issued in (NightMailRegistry `bonoPeriods`): each time
// the operator runs this (once a month, by hand), the bonos issued two periods ago stop being good for send stamps
// and addresses until their holders renew them, which is how a bono is revoked or a paid plan ends.
// It asks the running payer (`npm run operator-wallet`), which holds the operator key and pays the fee. The current
// period is given so that running it twice moves the registry once; the mail server logs it at startup
// (`stamps: … registry period N`). Exit codes: 0 advanced (or already was), 1 not advanced, 2 bad arguments.
import { loadConfig } from '../config.ts';
import { payerClient, payerSocketPath } from '../payer/client.ts';

const arg = process.argv[2];
if (process.argv.length !== 3 || arg === undefined || !/^(?:0|[1-9][0-9]{0,8})$/.test(arg)) {
  console.error('usage: npm run advance-period -w apps/server -- <current period>');
  process.exit(2);
}
const config = loadConfig();
try {
  const { status, body } = await payerClient(payerSocketPath(config.dataDir), 25 * 60_000).advancePeriod(Number(arg));
  const answer = body as Record<string, unknown>;
  if (status === 200 && (answer['status'] === 'advanced' || answer['status'] === 'already-advanced')) {
    console.log(`The registry is at period ${answer['period']}${answer['status'] === 'advanced' ? ` (tx ${answer['txHash']})` : ' (it already was)'}.`);
    process.exit(0);
  }
  if (status === 200 && answer['status'] === 'mismatch') console.error(`Nothing sent: the registry is at period ${answer['period']}, not ${arg}.`);
  else if (status === 200 && answer['status'] === 'unknown') console.error(`Sent with no known outcome (tx ${answer['txHash']}): run the same command again in half an hour.`);
  else console.error(`Not advanced: ${JSON.stringify(answer)}`);
  process.exit(1);
} catch (error) {
  console.error(`The payer did not answer (${error instanceof Error ? error.message : 'error'}): is "npm run operator-wallet" running?`);
  process.exit(1);
}
