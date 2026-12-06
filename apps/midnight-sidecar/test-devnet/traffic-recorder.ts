// Preload for the sidecar process in traffic.devnet.ts (`node --import ./test-devnet/traffic-recorder.ts`): records
// everything the process sends (test/traffic.ts) and writes it to $NIGHTMAIL_TRAFFIC_OUT/<pid>.json on exit. The
// secrets to look for in the payloads come from $NIGHTMAIL_TRAFFIC_SECRETS (a JSON file the test writes).
// Test only: the core launches the sidecar with a cleared environment, so this can never load in the app.
import { readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { recordTraffic, type Secret } from '../test/traffic.ts';

const out = process.env.NIGHTMAIL_TRAFFIC_OUT;
const secretsFile = process.env.NIGHTMAIL_TRAFFIC_SECRETS;
if (out && secretsFile) {
  const secrets: Secret[] = JSON.parse(readFileSync(secretsFile, 'utf8'));
  const recorder = recordTraffic(secrets);
  process.on('exit', () => {
    writeFileSync(path.join(out, `${process.pid}.json`), JSON.stringify({ argv: process.argv, hits: recorder.hits }));
  });
}
