// Prints the payer's /health (JSON) from its socket. Read-only: GET /health only, never a paying route.
// watch.ps1 pipes this file into the running payer container (`docker exec -i nightmail-preprod-payer node -`), so the
// image needs no change. NIGHTMAIL_PAYER_SOCKET overrides the socket path (tests only).
const http = require('node:http');

const network = process.env.NIGHTMAIL_NETWORK || 'undeployed';
// The shared folder of the payer container when it has one, else the operator folder.
const dir = process.env.NIGHTMAIL_PAYER_SHARED_DIR || `/app/.data/operator/${network}`;
const socketPath = process.env.NIGHTMAIL_PAYER_SOCKET || `${dir}/payer.sock`;
const req = http.get({ socketPath, path: '/health', timeout: 4000 }, (res) => {
  let body = '';
  res.setEncoding('utf8');
  res.on('data', (chunk) => { body += chunk; });
  res.on('end', () => {
    process.stdout.write(body);
    process.exit(res.statusCode === 200 ? 0 : 1);
  });
});
req.on('timeout', () => req.destroy(new Error('timeout')));
req.on('error', (e) => {
  process.stderr.write(String(e.code || e.message));
  process.exit(1);
});
