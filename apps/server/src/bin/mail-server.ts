// NightMail operator server: `npm run mail-server -w apps/server`.
// Network from NIGHTMAIL_NETWORK (undeployed | preprod); the contract comes from contracts.json in the payer's shared
// folder (NIGHTMAIL_PAYER_SHARED_DIR, by default .data/operator/<network>). The server never needs the operator keys.
// Starts the receiving server (SMTP + Mailbox API) and, once it is in sync with the chain, the `bono` issuer and the
// public relayer. Those two pay through the payer, a separate process
// (`npm run operator-wallet`); without it they still start and retry. Anything that cannot be fixed without a config
// change (an invalid value, a payer for another registry) is checked before the mail server opens.
import { loadConfig, loadMailServerConfig, loadOperatorPaths, readTokenContract, redactUrl } from '../config.ts';
import { createLogger, errorKind } from '../log.ts';
import { GaveUpError, loadRetryPolicy } from '../retry.ts';
import { indexerChain, startMailServer } from '../mail-server.ts';
import { closeTogether, prepareOperatorServices, startOperatorServices } from '../operator-services.ts';
import { installOutputRedaction } from '../redact.ts';
import { adaptPayer } from '../issuer/payer-client.ts';
import { fillerIssue, GroupCloser } from '../stamp/groups.ts';
import { loadEarlyRelayAnswer } from '../payer/config.ts';
import { settlingWindow } from '../registry/settling.ts';

const config = loadConfig();
installOutputRedaction(config.secrets);
const mail = loadMailServerConfig(config);
const paths = loadOperatorPaths(config);
const log = createLogger(mail.debug);
log.info(`network ${config.network}, registry ${mail.registryAddress}, indexer ${redactUrl(config.indexer)}`);

const stopChain = new AbortController(); // cancels in-flight indexer queries on shutdown
/** What must be closed among the things already started (in parallel: mail does not wait for an in-flight issuance). */
const closers: (() => unknown)[] = [() => stopChain.abort()];
const closeAll = () => closeTogether(closers, log);

// Installed first: a signal during startup closes whatever has finished starting. Anything half-started is not closed
// gracefully, which is acceptable: the mail database survives it, and the issuer's pending issuances are on disk.
let closing = false;
for (const signal of ['SIGINT', 'SIGTERM'] as const) {
  process.on(signal, () => {
    if (closing) return;
    closing = true;
    log.info(`${signal}: closing`);
    void closeAll().then(() => process.exit(0));
  });
}

const EX_GAVE_UP = 69; // as the payer (bin/operator-wallet.ts)
// The registry sync stopped. GaveUpError: the indexer has not answered for the give-up time (retry.ts), exit 69.
// Nothing restarts it (preprod services have `restart: "no"`): the operator starts it again by hand. Anything else is
// unexpected: exit 1 with its message (stdout/stderr are redacted, see installOutputRedaction).
const gaveUp = (error: unknown) => {
  if (closing) return;
  closing = true;
  const gave = error instanceof GaveUpError;
  log.warn(gave ? error.message : `the registry sync stopped, stopping: ${error instanceof Error ? `${error.name}: ${error.message}` : errorKind(error)}`);
  void closeAll().then(() => process.exit(gave ? EX_GAVE_UP : 1));
};

const syncBackoff = loadRetryPolicy();
const setup = await prepareOperatorServices({ dataDir: paths.sharedDir, registry: mail.registryAddress, log, env: process.env });
// With the payer's early answer on, the relayer tells the mail server when an address may have just been created
// (registry/settling.ts). With it off there is no window: unknown recipients are answered as before.
const inclusions = settlingWindow(loadEarlyRelayAnswer());
const chain = indexerChain(config.indexer, config.indexerWS, mail.registryAddress, stopChain.signal);
try {
  const server = await startMailServer({
    ...mail,
    chain,
    log,
    syncBackoff,
    onSyncGaveUp: gaveUp,
    ...(inclusions && { settling: () => inclusions.settling() }),
  });
  closers.push(() => server.close());
  const services = await startOperatorServices({
    dataDir: paths.sharedDir, issuerDir: paths.issuerDir, registry: mail.registryAddress,
    token: readTokenContract({ network: config.network, dataDir: paths.sharedDir }), log, setup, host: mail.listenHost,
    ...(inclusions && { onRelayIncluded: () => inclusions.note() }),
  });
  closers.push(() => services.close());
  // With send stamps on, a group of bonos left open is filled by time so that a new bono can stamp (stamp/groups.ts).
  const { stampRegistry } = chain;
  if (mail.stamp.mode !== 'off' && mail.stamp.groupCloseMs > 0 && stampRegistry) {
    const closer = new GroupCloser({
      leaves: async () => (await stampRegistry()).leaves, issue: fillerIssue(adaptPayer(setup.payer, log)), log, closeAfterMs: mail.stamp.groupCloseMs,
    }).start();
    closers.push(() => closer.stop());
    log.info(`stamps: a group of bonos open for ${mail.stamp.groupCloseMs / 60_000} min is filled with filler leaves`);
  }
} catch (error) {
  if (error instanceof GaveUpError) {
    gaveUp(error);
  } else {
    await closeAll();
    throw error;
  }
}
