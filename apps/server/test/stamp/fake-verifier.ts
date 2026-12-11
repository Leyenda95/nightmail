// A stand-in for the stamp-verifier binary in the wrapper's tests: same line protocol, behaviour chosen by argv[2].
//   normal       ready; answers ok for any tx except "bad" (proof)
//   slow-verify  ready; never answers `verify` (inspect is answered)
//   die          ready; exits on the first request
//   never-ready  writes nothing
//   garbage      ready; answers with a line that is not an answer
import { createInterface } from 'node:readline';

const mode = process.argv[2] ?? 'normal';
const HEX = (c: string) => c.repeat(64);
if (mode !== 'never-ready') process.stdout.write('{"ready":true}\n');
if (mode === 'never-ready') setInterval(() => {}, 1000);
createInterface({ input: process.stdin }).on('line', (line) => {
  const { id, op, tx } = JSON.parse(line) as { id: number; op: string; tx: string };
  if (mode === 'die') process.exit(3);
  if (mode === 'garbage') return void process.stdout.write('{"id":"x"}\n');
  if (mode === 'slow-verify' && op === 'verify') return;
  const answer = tx === 'bad' && op === 'verify'
    ? { id, ok: false, reason: 'proof' }
    : { id, ok: true, ctx: HEX('c'), root: HEX('a'), day: 20798, nul: HEX(tx === 'bad' ? 'b' : 'd') };
  process.stdout.write(`${JSON.stringify(answer)}\n`);
});
