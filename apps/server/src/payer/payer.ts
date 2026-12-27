// The payer: the only thing that spends the operator's DUST. Its operations, through one serial queue:
//   relay         pays for a transaction a client proved (balances DUST only): a plain call, a sealed purchase
//                 (buyBono) or a test-token mint, each against its own hourly DUST cap
//   issue         issues a `bono` leaf (issueBono), idempotent per id
// No network or SDK here: wallet and chain come in through `PayerPorts` (ports.ts wires the real ones,
// tests use doubles). Results never carry SDK messages, only fixed codes; details go to the operator log.
//
// Early relay answer (`earlyRelayAnswer`, ON by default, NIGHTMAIL_PAYER_EARLY_RELAY_ANSWER=0 turns it off): a client
// transaction whose calls all run in the guaranteed part is answered as soon as it is in a block, without waiting
// ~13 s more for finality and the indexer. "In a block" is almost always "applied" (the node checks the guaranteed
// part again when building the block), but a block can still be dropped before finality. So the app does not take
// the answer as final: it checks each address created this way again once the chain is final, and undoes it if it
// never landed (desktop orchestrator/confirm.rs). test-devnet/inblock.devnet.ts checks the claim against a node. The
// queue job itself still runs to the final result, so the next DUST spend only starts once the wallet has settled
// this one (as before), and the accounting (cap, lost fees) uses the final result; an answer the final result
// contradicts is counted (`earlyAnswersWrong`, `earlyAnswersUnconfirmed`). Operator transactions (issue, NIGHT
// registration) always answer only when final.
import { fromHex, Plan } from '@nightmail/midnight';
import { EXPIRY_MARGIN_MS } from '../chain/deploy.ts';
import { nodeRejectionCode, type OnInBlock, type Outcome, type Prepared, type SentTx } from '../chain/midnight.ts';
import type { RelayProblem, Screened, SponsorKind, TxStage } from '../chain/relayable.ts';
import { DailyCap, type DailySpends, dustText, HourlyCap, LostFees, type LostFeesSnapshot } from './accounting.ts';
import type { InFlightIssue, IssueJournal, IssuePlan } from './journal.ts';
import { QueueFullError, QueueStoppedError, SerialQueue } from './queue.ts';

/** The bytes are not a proved, unbalanced transaction of the current protocol version. */
export class InvalidTransactionError extends Error {}

/** The operator's circuits the payer proves itself. */
export type OperatorCircuit = 'issueBono' | 'advancePeriod';

export type RegistryPort = {
  /** NightMailRegistry contract address (hex). */
  address: string;
  /** Builds and proves an operator call. Throws if the circuit fails locally or cannot be proved. */
  prepare(circuit: OperatorCircuit, args: unknown[]): Promise<Prepared>;
  /** The registry's current period (`advancePeriod`), from the same indexer state as `hasBonos`. */
  period(): Promise<number>;
  /**
   * For each id and plan, whether its leaf is already in the `bonos` tree, whatever its expiry: a leaf carries the
   * period it was issued in, which the caller does not know (all checked against the same state).
   */
  hasBonos(bonos: { id: Uint8Array; plan: Plan }[]): Promise<boolean[]>;
  /** Time of the last block the indexer has processed (the state `hasBonos` reads from). */
  indexedTime(): Promise<Date>;
};

export type PayerPorts = {
  /** Latest known wallet state, without waiting. */
  status(): { synced: boolean; dustCoins: number; dustBalance: bigint };
  /**
   * What a client transaction is paid for as (relayable.ts `screenSponsored`: a plain call, a purchase or a mint, and
   * whether it came sealed), or why it won't be. Throws InvalidTransactionError if the bytes are not a proved
   * transaction of the current version, sealed or not.
   */
  screen(tx: Uint8Array): Screened | RelayProblem;
  /**
   * Whether all its calls run in the guaranteed part (relayable.ts `guaranteedOnly`), so it can be answered once in
   * a block. Called only after `screen` accepted it.
   */
  guaranteedOnly(tx: Uint8Array): boolean;
  /** Estimated DUST fee to pay for the transaction, read at `stage`. Throws InvalidTransactionError on invalid bytes. */
  estimateFee(tx: Uint8Array, stage?: TxStage): Promise<bigint>;
  /**
   * Balances DUST only, signs, submits and waits for the final result (sendPrepared). Calls back right before
   * submitting and, if `onInBlock` is given, when the transaction enters a block (before the final result).
   */
  send(tx: Prepared, beforeSubmit: (sent: SentTx) => void | Promise<void>, onInBlock?: OnInBlock): Promise<Outcome>;
  /** null if no contracts are deployed on this network yet (only relay works). */
  registry: RegistryPort | null;
};

export type PayerLimits = {
  /** Hard hourly DUST caps (base units), one for relay (plain calls) and one for issue. */
  relayDustPerHour: bigint;
  issueDustPerHour: bigint;
  /**
   * Hard hourly DUST caps for sponsored purchases (buyBono) and test-token mints, apart from plain calls.
   * Absent: 0, nothing of that kind is paid for (config.ts sets the real defaults).
   */
  purchaseDustPerHour?: bigint;
  mintDustPerHour?: bigint;
  /**
   * Most DUST one transaction of that kind may cost (base units), checked on the estimate and again on the real fee
   * once balanced (then its DUST is released). Absent: DEFAULT_MAX_FEE.
   */
  maxFeePerTx?: Partial<Record<SponsorKind, bigint>>;
  /**
   * Hard DUST cap over the last 24 hours for every kind together (base units), kept on disk so that a restart does not
   * start a fresh day (payer/spend-log.ts). Absent: no daily cap (config.ts sets the real default).
   */
  dustPerDay?: bigint;
  /** Running plus waiting operations the queue accepts. */
  maxQueue: number;
  /** Answer guaranteed-only relays once in a block (see the top of this file). Off when absent. */
  earlyRelayAnswer?: boolean;
};

export type PayerLog = { info(message: string): void; warn(message: string): void };

/**
 * Why an operation was not served. `fee-over-cap`: the estimated fee alone exceeds the hourly cap (it
 * will never be paid under that cap), or the estimated or real fee exceeds its kind's per-transaction cap. `indexer-behind`: the indexer lags too far to tell whether the leaf
 * is in the tree. `stopping`: the process is shutting down.
 */
export type PayerError =
  | { error: 'invalid-tx' | 'no-contract' | 'id-conflict' | 'queue-full' | 'fee-over-cap' | 'stopping' | 'internal' }
  | { error: 'not-relayable'; reason: RelayProblem }
  | { error: 'dust-cap' | 'indexer-behind' | 'node-unavailable'; retryAfterS: number }
  | { error: 'dust-unavailable'; transient: boolean; retryAfterS: number };

/** `status`: the block status (SucceedEntirely, FailFallible...), or 'unknown' if sent with no known outcome. */
export type RelayResult = { status: string; txHash: string } | Unknown | Rejected;
/** Sent with no known outcome: it may still land in a block until `validUntil` (Unix ms). */
type Unknown = { status: 'unknown'; txHash: string; validUntil: number };
/** The node rejected it before any block: no fee, no effects. `code`: the node's "Custom error" code, if given. */
type Rejected = { status: 'rejected'; code: number | null };
type Failed = { status: 'failed'; reason: 'not-prepared' | 'rejected' } | { status: 'failed'; reason: 'fee-lost'; txHash: string };
export type IssueResult =
  | { status: 'issued'; txHash: string }
  | { status: 'already-issued' }
  | { status: 'pending'; txHash: string; retryAfterS: number }
  | Failed;

/**
 * `advanced`: the registry is now at `period`. `already-advanced`: it was already past `from`. `mismatch`: it is at
 * `period`, which is not `from` (nothing sent). `unknown`: sent with no known outcome; ask again with the same
 * `from` later (if it landed the answer is `already-advanced`).
 */
export type AdvanceResult =
  | { status: 'advanced'; period: number; txHash: string }
  | { status: 'already-advanced' | 'mismatch'; period: number }
  | { status: 'unknown'; txHash: string }
  | Failed;

export type Health = {
  ready: boolean;
  dustCoins: number;
  dustBalance: bigint;
  queueLength: number;
  lostFees: LostFeesSnapshot;
  dustSpentLastHour: Record<Kind, bigint>;
  dustCapPerHour: Record<Kind, bigint>;
  /** DUST spent in the last 24 hours (every kind) and the daily cap; absent without a daily cap. */
  dustSpentLastDay?: bigint;
  dustCapPerDay?: bigint;
  issuesInFlight: number;
  /** Relays answered as included (in a block) whose final result says otherwise: each one is a wrong answer. */
  earlyAnswersWrong: number;
  /** Relays answered as included whose final result never came (timeout, connection lost): unconfirmed, not wrong. */
  earlyAnswersUnconfirmed: number;
  contract: string | null;
};

/** What a spend is counted against: plain client calls ('relay'), purchases, mints, or our own bono issues. */
type Kind = 'relay' | 'purchase' | 'mint' | 'issue';
const KIND_OF: Record<SponsorKind, Kind> = { call: 'relay', purchase: 'purchase', mint: 'mint' };
/** Client transactions: their hashes never go in the normal log line (see log.ts). */
const CLIENT_KINDS: ReadonlySet<Kind> = new Set(['relay', 'purchase', 'mint']);
const DUST = 10n ** 15n;
/**
 * Default per-transaction fee caps (config.ts reads overrides from the environment). A purchase cost the payer 0.53
 * and 0.81 DUST on the devnet (it depends on where the bono lands in the tree), estimated up to 1.05; a mint 0.33; a
 * plain call 0.31 to 0.4 in the 4.0 rehearsal, and up to 0.716 (createAlias; registerMailbox 0.341) in the end-to-end
 * run (the fee depends on the bytes written, so on where the key lands in the tries). The caps of a purchase (1.5 DUST)
 * and a mint (0.6) are about 1.4 to 1.8 times the worst case seen. On preprod a plain call is estimated at about 0.9
 * and, for 5 to 8 in 100 addresses, at 0.38 more: their keys split a node of a trie. An address always lands in the
 * same place, so a cap under that would refuse it for good. Hence 2 DUST for a call, with room for a split in each of
 * the two tries it writes. A client choosing an inflated gas budget can
 * then make a transaction cost the operator at most that, instead of five times a real one.
 * The fee follows the transcript gas the client declares (a budget it chooses, up to the block limit: about 22 DUST),
 * so every kind needs one. The hourly and daily caps count each transaction by its real fee, not as one.
 */
export const DEFAULT_MAX_FEE: Record<SponsorKind, bigint> = { call: 2n * DUST, purchase: 3n * DUST / 2n, mint: 6n * DUST / 10n };
/** Outcome of a transaction the wallet got as far as signing. */
type Paid = { status: string; sent: SentTx };

/** A send with unknown outcome may keep DUST coins reserved until it expires (30 min). */
const UNKNOWN_HOLD_MS = 30 * 60_000;
const RETRY_AFTER_S = 60;
const DAY_MS = 24 * 60 * 60_000;
/** Texts the server watch (infra/preprod/watch/watch.ps1) looks for in the payer log. */
export const DAILY_CAP_ALARM = 'daily DUST cap reached';
export const DAILY_HALF_ALARM = 'half of the daily DUST cap spent';
/**
 * If the indexer's last block is older than this, don't issue: its view of the tree is stale (blocks,
 * empty ones included, are produced every few seconds).
 */
const MAX_INDEXER_LAG_MS = 120_000;
const INDEXER_RETRY_AFTER_S = 30;
/**
 * Deadline for a queue job. A normal one takes ~20 s. sendPrepared has its own timeouts (10 min to submit,
 * 10 to the block), but proving, estimating or reading the tree do not, and a hung job would block the queue forever.
 */
const JOB_DEADLINE_MS = 30 * 60_000;
const PLAN_OF: Record<IssuePlan, Plan> = { free: Plan.free, paid: Plan.paid };
const OTHER_PLAN: Record<IssuePlan, IssuePlan> = { free: 'paid', paid: 'free' };

/** Maps something that never reached a block to an operator-operation failure. */
const failedOf = (unpaid: Rejected | Failed | PayerError): Failed | PayerError =>
  ('code' in unpaid ? { status: 'failed', reason: 'rejected' } : unpaid);
/** Sent with no known outcome; the caller treats it as live until `validUntil`. */
const unknownOf = (sent: SentTx): Unknown => ({ status: 'unknown', txHash: sent.txHash, validUntil: sent.validUntil.getTime() });
const sentResult = ({ status, sent }: Paid): RelayResult => (status === 'unknown' ? unknownOf(sent) : { status, txHash: sent.txHash });
const seconds = (ms: number) => Math.ceil(ms / 1000);

export class Payer {
  private readonly ports: PayerPorts;
  private readonly journal: IssueJournal;
  private readonly limits: PayerLimits;
  private readonly now: () => number;
  private readonly log: PayerLog;
  private readonly queue: SerialQueue;
  private readonly caps: Record<Kind, HourlyCap>;
  /** Every kind together over the last 24 hours, on disk (null: no daily cap). */
  private readonly daily: DailyCap | null;
  /** The start of the day window in which half of the daily cap was last reported spent (one warning per window). */
  private dailyHalfWarnedAt = Number.NEGATIVE_INFINITY;
  private readonly maxFee: Partial<Record<Kind, bigint>>;
  private readonly lostFees = new LostFees();
  private readonly jobDeadlineMs: number;
  private readonly onStuck: () => void;
  private lastUnknownAt = Number.NEGATIVE_INFINITY;
  private earlyAnswersWrong = 0;
  private earlyAnswersUnconfirmed = 0;

  /**
   * `onStuck`: a queue job exceeded `jobDeadlineMs` (it can't be cancelled, it may be mid-submit). The
   * process should exit so systemd restarts it; the journal covers in-flight issues.
   */
  constructor(deps: {
    ports: PayerPorts; journal: IssueJournal; limits: PayerLimits; log: PayerLog; now?: () => number;
    jobDeadlineMs?: number; onStuck?: () => void;
    /** The spends of the last 24 hours saved by an earlier run, and where to save them after each spend (spend-log.ts). */
    dailySpends?: DailySpends; saveDailySpends?: (spends: DailySpends) => void;
  }) {
    this.ports = deps.ports;
    this.journal = deps.journal;
    this.limits = deps.limits;
    this.log = deps.log;
    this.now = deps.now ?? Date.now;
    this.jobDeadlineMs = deps.jobDeadlineMs ?? JOB_DEADLINE_MS;
    this.onStuck = deps.onStuck ?? (() => {});
    this.queue = new SerialQueue(deps.limits.maxQueue);
    const l = deps.limits;
    this.caps = {
      relay: new HourlyCap(l.relayDustPerHour), purchase: new HourlyCap(l.purchaseDustPerHour ?? 0n),
      mint: new HourlyCap(l.mintDustPerHour ?? 0n), issue: new HourlyCap(l.issueDustPerHour),
    };
    const save = deps.saveDailySpends;
    this.daily = l.dustPerDay === undefined ? null : new DailyCap(l.dustPerDay, deps.dailySpends, save && ((spends) => {
      // Not saved means a restart would forget it, not that it was not spent: warn and go on.
      try {
        save(spends);
      } catch (e) {
        this.log.warn(`could not save the daily DUST spending: ${describe(e)}`);
      }
    }));
    const perTx = { ...DEFAULT_MAX_FEE, ...l.maxFeePerTx };
    this.maxFee = Object.fromEntries(Object.entries(perTx).map(([k, v]) => [KIND_OF[k as SponsorKind], v]));
  }

  health(): Health {
    const wallet = this.ports.status();
    const now = this.now();
    return {
      ready: wallet.synced && wallet.dustCoins > 0,
      dustCoins: wallet.dustCoins,
      dustBalance: wallet.dustBalance,
      queueLength: this.queue.length,
      lostFees: this.lostFees.snapshot(),
      dustSpentLastHour: {
        relay: this.caps.relay.spent(now), purchase: this.caps.purchase.spent(now), mint: this.caps.mint.spent(now), issue: this.caps.issue.spent(now),
      },
      dustCapPerHour: { relay: this.caps.relay.cap, purchase: this.caps.purchase.cap, mint: this.caps.mint.cap, issue: this.caps.issue.cap },
      ...(this.daily && { dustSpentLastDay: this.daily.spent(now), dustCapPerDay: this.daily.cap }),
      issuesInFlight: this.journal.size,
      earlyAnswersWrong: this.earlyAnswersWrong,
      earlyAnswersUnconfirmed: this.earlyAnswersUnconfirmed,
      contract: this.ports.registry?.address ?? null,
    };
  }

  /** Runs another wallet-spending job (NIGHT registration) through the same queue. */
  exclusive<T>(job: () => Promise<T>): Promise<T> {
    return this.queue.run(job);
  }

  /**
   * Stops on shutdown: queued and new operations get `stopping` without spending. Resolves when the
   * running operation finishes, so the wallet is closed after it and not in the middle.
   */
  stop(): Promise<void> {
    return this.queue.stop();
  }

  /**
   * Pays for and submits a client-proved transaction: a plain call that moves no value (unsealed), a purchase (sealed)
   * or a test-token mint (relayable.ts `screenSponsored`). The wallet only adds DUST and never signs the client's part.
   * Each kind has its own hourly cap; purchases and mints also a per-transaction fee cap.
   * With `earlyRelayAnswer`, a guaranteed-only plain call is answered `SucceedEntirely` as soon as it is in a block; its
   * queue job goes on to the final result in the background (see the top of this file). A final result that
   * contradicts the answer is logged loudly and counted (`earlyAnswersWrong`); one that never came, too
   * (`earlyAnswersUnconfirmed`). Purchases and mints are answered only once final.
   */
  relay(tx: Uint8Array): Promise<RelayResult | PayerError> {
    const screened = this.screened(tx);
    if ('error' in screened) return Promise.resolve(screened);
    const kind = KIND_OF[screened.kind];
    let answerEarly: ((result: RelayResult) => void) | undefined;
    const early = new Promise<RelayResult>((resolve) => { answerEarly = resolve; });
    let answered: RelayResult | undefined;
    const onInBlock = kind === 'relay' && this.answersEarly(tx) ? (sent: SentTx, ms: number) => {
      answered = { status: 'SucceedEntirely', txHash: sent.txHash };
      this.log.info(`relay: in a block, ${Math.round(ms)} ms from submit, answered; waiting for finality in the background`);
      answerEarly!(answered);
    } : undefined;
    const final = this.enqueue(kind, async () => {
      const prepared: Prepared = { bytes: tx, proveMs: 0, kinds: ['dust'], foreign: true, stage: screened.stage };
      const paid = await this.pay(kind, prepared, () => {}, onInBlock);
      const result = 'sent' in paid ? sentResult(paid) : paid;
      if (answered && !('status' in result && result.status === 'SucceedEntirely')) this.wrongEarlyAnswer(answered, result);
      return result;
    });
    return Promise.race([final, early]);
  }

  /** Whether a relay may be answered once in a block: only if switched on, and if unsure (cannot inspect it), no. */
  private answersEarly(tx: Uint8Array): boolean {
    if (!this.limits.earlyRelayAnswer) return false;
    try {
      return this.ports.guaranteedOnly(tx);
    } catch (e) {
      this.log.warn(`relay: could not inspect the transaction for an early answer: ${describe(e)}`);
      return false;
    }
  }

  /**
   * The client was told it succeeded (in a block) and the final result says otherwise (e.g. a fork dropped the
   * block), or never came ('unknown': timeout or lost connection, counted apart since it may still be right).
   */
  private wrongEarlyAnswer(answered: RelayResult, final: RelayResult | PayerError): void {
    const what = 'error' in final ? `error ${final.error}` : final.status;
    const hash = 'txHash' in answered ? answered.txHash : '';
    if (what === 'unknown') {
      this.earlyAnswersUnconfirmed += 1;
      this.log.warn(`relay: ANSWERED AS INCLUDED BUT THE FINAL RESULT NEVER CAME (tx ${hash}): check that it is on chain`);
      return;
    }
    this.earlyAnswersWrong += 1;
    this.log.warn(`relay: ANSWERED AS INCLUDED BUT THE FINAL RESULT IS ${what} (tx ${hash}): the client was told it succeeded`);
  }

  private screened(tx: Uint8Array): Screened | PayerError {
    try {
      const screened = this.ports.screen(tx);
      return typeof screened === 'string' ? { error: 'not-relayable', reason: screened } : screened;
    } catch (e) {
      if (e instanceof InvalidTransactionError) return { error: 'invalid-tx' };
      this.log.warn(`relay: could not inspect the transaction: ${describe(e)}`);
      return { error: 'internal' };
    }
  }

  /** Issues the `bono` leaf for `id` (32-byte hex) with that plan. Idempotent per id. */
  issue(id: string, plan: IssuePlan): Promise<IssueResult | PayerError> {
    const registry = this.ports.registry;
    if (!registry) return Promise.resolve({ error: 'no-contract' });
    return this.enqueue('issue', () => this.issueNow(registry, id, plan));
  }

  /**
   * The operator starts the registry's next period (bonos issued two periods before stop being good),
   * only if it is at `from`: asking twice, or after someone else did, moves it once. Paid from the issue budget.
   */
  advancePeriod(from: number): Promise<AdvanceResult | PayerError> {
    const registry = this.ports.registry;
    if (!registry) return Promise.resolve({ error: 'no-contract' });
    return this.enqueue<AdvanceResult>('issue', async () => {
      const indexed = await this.indexedTime(registry);
      if (typeof indexed !== 'number') return indexed;
      const period = await registry.period();
      if (period === from + 1) return { status: 'already-advanced', period };
      if (period !== from) return { status: 'mismatch', period };
      const paid = await this.payCall('issue', registry, 'advancePeriod', []);
      if ('error' in paid) return paid;
      if (!('sent' in paid)) return paid.status === 'rejected' ? { status: 'failed', reason: 'rejected' } : paid;
      const { status, sent: { txHash } } = paid;
      if (status === 'unknown') return { status: 'unknown', txHash };
      if (status !== 'SucceedEntirely') return { status: 'failed', reason: 'fee-lost', txHash };
      this.log.info(`registry: period ${from + 1} started (tx ${txHash})`);
      return { status: 'advanced', period: from + 1, txHash };
    });
  }

  private async issueNow(registry: RegistryPort, id: string, plan: IssuePlan): Promise<IssueResult | PayerError> {
    const idBytes = fromHex(id, 32, 'id');
    const indexed = await this.indexedTime(registry);
    if (typeof indexed !== 'number') return indexed;
    const known = await this.knownIssue(registry, { id, idBytes, plan, indexed });
    if (known) return known;
    const paid = await this.payCall('issue', registry, 'issueBono', [idBytes, PLAN_OF[plan]], (sent) => {
      this.journal.put(id, { plan, txHash: sent.txHash, validUntil: sent.validUntil.getTime() }, indexed - EXPIRY_MARGIN_MS);
    });
    if ('sent' in paid && paid.status === 'unknown') return this.pending(paid.sent.txHash, paid.sent.validUntil.getTime(), this.now());
    this.journal.delete(id); // known outcome (in a block, not sent, or rejected before a block): no longer in flight
    if (!('sent' in paid)) return failedOf(paid);
    const { status, sent: { txHash } } = paid;
    return status === 'SucceedEntirely' ? { status: 'issued', txHash } : { status: 'failed', reason: 'fee-lost', txHash };
  }

  /**
   * Time (ms) of the indexer's last block. This, not the local clock, decides whether an in-flight issue
   * can no longer land. If it lags too far, `indexer-behind`: its tree is stale.
   */
  private async indexedTime(registry: RegistryPort): Promise<number | PayerError> {
    const indexed = (await registry.indexedTime()).getTime();
    const lagMs = this.now() - indexed;
    if (lagMs <= MAX_INDEXER_LAG_MS) return indexed;
    this.log.warn(`issue: the indexer is ${seconds(lagMs)} s behind, not issuing`);
    return { error: 'indexer-behind', retryAfterS: INDEXER_RETRY_AFTER_S };
  }

  /**
   * What is already known about the id without sending anything: issued (leaf in the tree), conflicting
   * with the other plan, or with an earlier issue that may still land. undefined means issue now.
   * `indexed` is read before the tree: if an in-flight issue had already expired by then, the indexer had
   * processed every block that could include it, so the tree's answer is final.
   */
  private async knownIssue(
    registry: RegistryPort, { id, idBytes, plan, indexed }: { id: string; idBytes: Uint8Array; plan: IssuePlan; indexed: number },
  ): Promise<IssueResult | PayerError | undefined> {
    const bono = (p: IssuePlan) => ({ id: idBytes, plan: PLAN_OF[p] });
    // Check for the leaf before issuing or retrying: a blind retry would duplicate it.
    const [issued, issuedWithOtherPlan] = await registry.hasBonos([bono(plan), bono(OTHER_PLAN[plan])]);
    if (issued) {
      this.journal.delete(id);
      return { status: 'already-issued' };
    }
    if (issuedWithOtherPlan) return { error: 'id-conflict' };
    // An earlier issue with unknown outcome may still land in a block: don't send another.
    const flying = this.stillFlying(id, indexed);
    if (!flying) return undefined;
    return flying.plan === plan ? this.pending(flying.txHash, flying.validUntil, indexed) : { error: 'id-conflict' };
  }

  /** The in-flight issue for the id if, per the indexer, it can still land; an expired one is forgotten. */
  private stillFlying(id: string, indexed: number): InFlightIssue | undefined {
    const flying = this.journal.get(id);
    if (!flying || indexed <= flying.validUntil + EXPIRY_MARGIN_MS) return flying;
    this.journal.delete(id);
    return undefined;
  }

  /** Sent with unknown outcome: whether to reissue is only known after it expires (plus the margin). */
  private pending(txHash: string, validUntil: number, at: number): IssueResult {
    return { status: 'pending', txHash, retryAfterS: Math.max(1, seconds(validUntil + EXPIRY_MARGIN_MS - at)) };
  }

  private async payCall(
    kind: Kind, registry: RegistryPort, circuit: OperatorCircuit, args: unknown[],
    beforeSubmit: (sent: SentTx) => void = () => {},
  ): Promise<Paid | Rejected | Failed | PayerError> {
    let prepared: Prepared;
    try {
      prepared = await registry.prepare(circuit, args);
    } catch (e) {
      this.log.warn(`${kind}: could not build or prove ${circuit}: ${describe(e)}`);
      return { status: 'failed', reason: 'not-prepared' };
    }
    return this.pay(kind, prepared, beforeSubmit);
  }

  /**
   * Pays for a proved transaction: hourly cap check (estimated fee), then balance, sign, submit and wait,
   * then accounting (actual fee). Returns the block status (or 'unknown'), the node's rejection code, or
   * why it was not sent. `onInBlock`: told when it enters a block, before the final result.
   */
  private async pay(
    kind: Kind, tx: Prepared, beforeSubmit: (sent: SentTx) => void = () => {}, onInBlock?: (sent: SentTx, ms: number) => void,
  ): Promise<Paid | Rejected | PayerError> {
    const cap = this.caps[kind];
    const maxFee = this.maxFee[kind];
    const refused = await this.refusal(kind, cap, tx, maxFee);
    if (refused) return refused;
    let sent: SentTx | undefined;
    let overFee: bigint | undefined;
    const outcome = await this.ports.send(tx, (s) => {
      // The real fee, once balanced: over the per-transaction cap it is not sent (sendPrepared releases its DUST).
      if (maxFee !== undefined && s.fee > maxFee) {
        overFee = s.fee;
        throw new Error('fee over the per-transaction cap');
      }
      beforeSubmit(s);
      sent = s;
    }, onInBlock && ((ms) => { if (sent) onInBlock(sent, ms); }));
    if (outcome.status === 'balance-error') return this.dustUnavailable(kind, outcome.error);
    if (overFee !== undefined) {
      this.log.warn(`${kind}: the fee (${dustText(overFee)} DUST) is over the per-transaction cap (${dustText(maxFee!)} DUST), not sent`);
      return { error: 'fee-over-cap' };
    }
    if (!sent) {
      // 'record-error': the signed transaction could not be recorded or read, so sendPrepared did not submit it.
      this.log.warn(`${kind}: not sent (${outcome.status}): ${outcome.error ?? ''}`);
      return { error: 'internal' };
    }
    // Relay hashes stay out of the normal line, which would otherwise trace every client transaction
    // (see log.ts); they only appear in lost-fee and unknown-outcome warnings. Issue and advance are operator txs.
    // The rejection code (a number the Midnight runtime defines, e.g. 104) and the fee are the operator's own data.
    const hash = CLIENT_KINDS.has(kind) ? '' : `, tx ${sent.txHash}`;
    const ms = `${Math.round(outcome.blockMs)} ms from submit to result`;
    if (outcome.status === 'rejected') {
      const code = nodeRejectionCode(outcome.error ?? '');
      this.log.info(`${kind}: rejected (code ${code ?? 'none'})${hash}, ${ms}`);
      return { status: 'rejected', code };
    }
    const fee = outcome.status === 'not-sent' ? '' : `, fee ${dustText(sent.fee)} DUST`;
    this.log.info(`${kind}: ${outcome.status}${hash}${fee}, ${ms}`);
    if (outcome.status === 'not-sent') return this.nodeUnavailable(kind, outcome.error);
    this.account(kind, cap, outcome, sent);
    return { status: outcome.status, sent };
  }

  /**
   * Why the transaction won't be paid (invalid, wallet can't pay, per-transaction or hourly cap); undefined if it will.
   * `maxFee`: the per-transaction cap of its kind, if it has one.
   */
  private async refusal(kind: Kind, cap: HourlyCap | undefined, tx: Prepared, maxFee?: bigint): Promise<PayerError | undefined> {
    let estimate: bigint;
    try {
      estimate = await this.ports.estimateFee(tx.bytes, tx.stage);
    } catch (e) {
      return e instanceof InvalidTransactionError ? { error: 'invalid-tx' } : this.dustUnavailable(kind, describe(e));
    }
    if (maxFee !== undefined && estimate > maxFee) {
      this.log.warn(`${kind}: the estimated fee (${dustText(estimate)} DUST) is over the per-transaction cap (${dustText(maxFee)} DUST), not paying`);
      return { error: 'fee-over-cap' };
    }
    return (cap && this.overCap(kind, cap, estimate)) ?? this.overDailyCap(kind, estimate);
  }

  /** The daily cap, like the hourly one: `dust-cap` until enough of the day's spending leaves the window. */
  private overDailyCap(kind: Kind, estimate: bigint): PayerError | undefined {
    const daily = this.daily;
    if (!daily || daily.allows(estimate, this.now())) return undefined;
    if (!daily.fits(estimate)) {
      this.log.warn(`${kind}: the estimated fee (${estimate}) is over the daily DUST cap (${daily.cap}), never paying it`);
      return { error: 'fee-over-cap' };
    }
    this.log.warn(`${kind}: ${DAILY_CAP_ALARM}, not paying`);
    return { error: 'dust-cap', retryAfterS: seconds(daily.retryAfterMs(this.now())) };
  }

  /**
   * Hourly cap: `dust-cap` if it will fit once earlier spends leave the window (retryAfterS >= 1, since it
   * fits an empty window there must be some spend); `fee-over-cap` if it doesn't fit even an empty window.
   */
  private overCap(kind: Kind, cap: HourlyCap, estimate: bigint): PayerError | undefined {
    if (cap.allows(estimate, this.now())) return undefined;
    if (!cap.fits(estimate)) {
      this.log.warn(`${kind}: the estimated fee (${estimate}) is over the hourly DUST cap (${cap.cap}), never paying it`);
      return { error: 'fee-over-cap' };
    }
    this.log.warn(`${kind}: hourly DUST cap reached, not paying`);
    return { error: 'dust-cap', retryAfterS: seconds(cap.retryAfterMs(this.now())) };
  }

  /** A sent transaction counts toward the cap; if it landed in a block without applying, the fee is lost. */
  private account(kind: Kind, cap: HourlyCap | undefined, outcome: Outcome, sent: SentTx): void {
    cap?.record(sent.fee, this.now());
    this.recordDaily(sent.fee);
    if (outcome.status === 'unknown') {
      this.lastUnknownAt = this.now();
      this.log.warn(`${kind}: sent but the result is unknown (tx ${sent.txHash}): ${outcome.error ?? ''}`);
    } else if (!outcome.ok) {
      const cause = `${kind}:${outcome.status}`;
      this.lostFees.add(cause, sent.fee);
      this.log.warn(`lost fee: ${cause}, ${sent.fee} DUST units, tx ${sent.txHash} (the node log has the reason)`);
    }
  }

  /**
   * Counts a fee in the daily cap. The first time in a day window that half of it is spent, a warning: the rate of
   * spending, not only the balance, tells the operator something is wrong (the watch alerts on it).
   */
  private recordDaily(fee: bigint): void {
    const daily = this.daily;
    if (!daily) return;
    const now = this.now();
    daily.record(fee, now);
    if (daily.spent(now) * 2n < daily.cap || now - this.dailyHalfWarnedAt < DAY_MS) return;
    this.dailyHalfWarnedAt = now;
    this.log.warn(`${DAILY_HALF_ALARM} (${dustText(daily.spent(now))} of ${dustText(daily.cap)} DUST in 24 h)`);
  }

  /** The node did not answer, so nothing was sent (no fee, nothing in flight): the caller may try again later. */
  private nodeUnavailable(kind: Kind, detail: string | undefined): PayerError {
    this.log.warn(`${kind}: not sent, the node is not answering: ${detail ?? ''}`);
    return { error: 'node-unavailable', retryAfterS: RETRY_AFTER_S };
  }

  private dustUnavailable(kind: Kind, detail: string | undefined): PayerError {
    const transient = this.now() - this.lastUnknownAt < UNKNOWN_HOLD_MS;
    this.log.warn(`${kind}: the wallet could not pay${transient ? ' (DUST may be reserved by a send of unknown result)' : ''}: ${detail ?? ''}`);
    return { error: 'dust-unavailable', transient, retryAfterS: RETRY_AFTER_S };
  }

  /** Runs through the serial queue. Failures never leak their message: 'internal' to the caller, details to the log. */
  private enqueue<T extends object>(kind: Kind, job: () => Promise<T | PayerError>): Promise<T | PayerError> {
    return this.queue.run(() => this.withDeadline(kind, job)).catch((e: unknown): PayerError => {
      if (e instanceof QueueFullError) return { error: 'queue-full' };
      if (e instanceof QueueStoppedError) return { error: 'stopping' };
      this.log.warn(`unexpected failure: ${describe(e)}`);
      return { error: 'internal' };
    });
  }

  /** Past the deadline, warns once (onStuck) without aborting the job: it may be mid-submit. */
  private async withDeadline<T>(kind: Kind, job: () => Promise<T>): Promise<T> {
    const timer = setTimeout(() => {
      this.log.warn(`${kind}: still running after ${Math.round(this.jobDeadlineMs / 1000)} s: stuck, the queue is blocked`);
      this.onStuck();
    }, this.jobDeadlineMs);
    timer.unref();
    try {
      return await job();
    } finally {
      clearTimeout(timer);
    }
  }
}

function describe(e: unknown): string {
  return e instanceof Error ? `${e.name}: ${e.message.slice(0, 300)}` : 'unknown error';
}
