// A stand-in for the stamp-verifier binary in the wrapper's tests: same line protocol, behaviour chosen by argv[2].
//   normal       ready; answers ok for any tx except "bad" (proof)
//   slow-verify  ready; never answers `verify` (inspect is answered)
//   die          ready; exits on the first request
//   never-ready  writes nothing
//   garbage      ready; answers with a line that is not an answer
//   other        says it is ready for another SendStamp deployment than the server's
//   old          the ready line of a verifier from before the deployment was pinned
import { createInterface } from 'node:readline';

const mode = process.argv[2] ?? 'normal';
const HEX = (c: string) => c.repeat(64);
const ADDRESS = 'd474cf11f638bb0e6751e4bd0560772d33234b640a5de3b2049ca68bd5563049';
const STATE = '43247e0a718bfb67d3660d57603852079bd1fe949eb2ec1675e62654937f0d42';
if (mode === 'old') process.stdout.write('{"ready":true}\n');
else if (mode === 'other') process.stdout.write(`${JSON.stringify({ ready: true, address: HEX('1'), state: STATE })}\n`);
else if (mode !== 'never-ready') process.stdout.write(`${JSON.stringify({ ready: true, address: ADDRESS, state: STATE })}\n`);
if (mode === 'never-ready') setInterval(() => {}, 1000);
createInterface({ input: process.stdin }).on('line', (line) => {
  const { id, op, tx } = JSON.parse(line) as { id: number; op: string; tx: string };
  if (mode === 'die') process.exit(3);
  if (mode === 'garbage') return void process.stdout.write('{"id":"x"}\n');
  if (mode === 'slow-verify' && op === 'verify') return;
  const answer = tx === 'bad' && op === 'verify'
    ? { id, ok: false, reason: 'proof' }
    : { id, ok: true, ctx: HEX('c'), root: HEX('a'), day: 20798, nul: HEX(tx === 'bad' ? 'b' : 'd'), period: 2, eph: HEX('e'), server: HEX('5') };
  process.stdout.write(`${JSON.stringify(answer)}\n`);
});
