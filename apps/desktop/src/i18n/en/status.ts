// English texts of the `status` namespace: states and pending items.
// Same shape as `es/status.ts`: `tsc -b` fails if a key is missing or extra.
//
// Each text says the same as the Spanish one, no more and no less: no deadlines or promises that are not there (why each
// sentence is true: the comments in the `src/` modules). Screen and button names as in the glossary
// ("Addresses", "In progress", "Resume", "Plan & wallet").
import type { ProgressText } from '../../progress.ts';
import type { Messages } from '../index.ts';
import { PAID_PLAN, TOKEN_NAME_PLURAL, tokenAmount } from '../brand.ts';
import { plural } from '../locale.ts';

/** A voucher title inside a sentence: "free voucher", "Night Plus voucher" (the plan keeps its capitals). */
const bonoInSentence = (title: string): string => (title.startsWith(PAID_PLAN) ? title : title.toLowerCase());

/** As in `es/status.ts`: a `null` note is not stored. */
const stage = (title: string, note: string | null): ProgressText => (note === null ? { stage: title } : { stage: title, note });

/** An address inside a sentence: "Unnamed alias" (`mail.unnamedAddress`, which stands alone in the sidebar and the row)
 *  goes lowercase mid-sentence ("See mail for unnamed alias"). A real address does not start like that (it has no
 *  spaces). */
const inSentence = (address: string): string => `${address}`.replace(/^Unnamed (mailbox|alias)$/, 'unnamed $1');

const RETRY = 'Retry';
const RESUME = 'Resume';
const RETRY_NOW = 'Retry now';

export default {
  // progress.ts
  progress: {
    stages: {
      queued: stage('Queued', 'Another address operation is under way. This one starts when it finishes.'),
      requestingBono: stage('Requesting the voucher', null),
      waitingIssuer: stage('Waiting for the voucher to be issued', null),
      waitingInclusion: stage('Waiting for the voucher to be added to the chain', "Once it's added, the voucher will be confirmed."),
      walletSyncing: stage('Syncing the wallet', 'The first time can take a while.'),
      paying: stage(
        'Paying',
        'The payment is prepared on this device, and it can take a while. Meanwhile, you can keep reading your mail.',
      ),
      proving: stage(
        'Generating the proof',
        "It's computed on this device, with data just read from Midnight. It's a heavy computation, which is why it " +
          'takes a while.',
      ),
      relaying: stage('Sending to Midnight', 'Waiting for Midnight to confirm the operation.'),
      retrying: stage('Retrying', "A service couldn't handle the request. It'll be tried again after a pause."),
      serverUnreachable: stage("The NightMail server can't be reached", "It'll be tried again after a pause."),
      walletStateDiscarded: stage(
        'Recovering the wallet data',
        "Some of the wallet's saved data couldn't be used. It may take longer than usual.",
      ),
      addressReady: stage('Address ready', null),
      checkingRecipient: stage('Checking recipient', null),
      recovering: stage('Looking for your vouchers on Midnight', 'Your recovery phrase is already saved and encrypted on this device.'),
    },
    bonoReady: stage('Voucher confirmed', null),
    /** `walletSyncing` with its percentage, already written (`formatPercent`): "Syncing the wallet (42%)". */
    walletSyncingAt: (percent: string): string => `Syncing the wallet (${percent})`,
    /** The note of the wallet sync started on its own when the profile opens (not by a button). */
    backgroundSyncNote:
      'It syncs in the background from the moment the profile opens, so the wallet is ready when you pay. The first time can take a while.',
    unknown: stage('Under way', null),
  },

  // pending.ts
  pending: {
    stage: { mailbox: 'creating the mailbox', alias: 'creating the alias' },
    button: { resume: RESUME, retry: RETRY },
    inProcess: 'in progress',
    stopped: 'stopped',
    stoppedWith: (reason: string): string => `stopped: ${reason}`,
    stopGeneric: "couldn't be completed",
    stopReason: {
      needsName: 'name missing',
      attemptsExhausted: 'after several unsuccessful attempts',
      nameTaken: 'name taken',
      nameRejected: 'name not valid',
      aliasSuffixTaken: 'alias ending taken',
      relayerRefused: 'refused by the sending service',
      callRejected: 'rejected by Midnight',
      staleState: 'Midnight data out of date',
      registryChanged: 'the Midnight data contradicts what was seen before',
      clock: "the device time doesn't match",
      contractMismatch: 'a new version of the app is needed',
      contractUntrusted: 'the service changed without notice',
      sidecarTooOld: 'the app needs to be reinstalled',
    },
    stopCall: {
      notABono: "Midnight doesn't recognize the voucher",
      noSlotsLeft: 'no slots left in the plan',
    },
    mailboxNamed: (name: string): string => `mailbox ${name}`,
    actions: {
      resume: (what: string): string => `${RESUME} the ${what}`,
      retry: (what: string): string => `${RETRY} the ${what}`,
      abandon: (what: string): string => `Cancel creating the ${what}`,
    },
    finishOne: (button: string): string => `the ${button} button`,
    finishEither: `the ${RETRY} button (or with the ${RESUME} button, if it stopped after several attempts)`,
    stillPendingSlot: (button: string): string =>
      `It can't be canceled: its last attempt has already reached Midnight or is about to. Finish it with ${button}.`,
    stillPendingBono:
      "It can't be canceled yet: the request can still complete. It can be canceled once its deadline passes.",
  },

  // payment.ts
  payment: {
    unreadable: "The price or the balance couldn't be read.",
    insufficient: (token: string, price: string, canRequest: boolean): string =>
      `Insufficient balance: you have ${tokenAmount(token)} and the plan costs ${tokenAmount(price)}.` +
      (canRequest ? ` Request ${TOKEN_NAME_PLURAL} in the payment wallet and try again.` : ''),
    offerNone: 'Choose a plan',
    offerFree: `Switch to ${PAID_PLAN}`,
    bonoTitle: (paid: boolean): string => `${paid ? PAID_PLAN : 'Free'} voucher`,
    confirmed: 'Confirmed.',
    pending: 'pending',
    expired: 'expired',
    renewal: {
      title: (paid: boolean): string => `Your ${paid ? PAID_PLAN : 'free'} plan has expired.`,
      note: "Your addresses are still yours and you still receive mail. What changes is sending: until you renew the plan, the server may limit or reject the mail you send.",
      howFree: 'Renewing it is free: press “Renew the free plan”.',
      howPaid: `To renew it, pay for ${PAID_PLAN} again below.`,
      open: 'Renew',
      offer: (paid: boolean): string => `Renew the ${paid ? PAID_PLAN : 'free'} plan`,
      free: 'Renew the free plan',
    },
    cancel: 'Cancel',
    cancelPaid: {
      label: (title: string): string => `Cancel the pending payment for the ${bonoInSentence(title)}`,
      title: 'Cancel this pending payment?',
      note: "If it's already been paid and can still complete, it can't be canceled.",
      yes: 'Yes, cancel the payment',
    },
    cancelFree: {
      label: (title: string): string => `Cancel the pending request for the ${bonoInSentence(title)}`,
      title: 'Cancel this pending request?',
      note: "If the request has already been accepted and can still complete, it can't be canceled.",
      yes: 'Yes, cancel the request',
    },
  },

  // addresses.ts
  addresses: {
    noPlan: "You don't have a plan yet: choose one to be able to create addresses.",
    quotaFull: (paid: boolean, mailboxes: number, aliases: number): string =>
      `You have no free slots left in your ${paid ? `${PAID_PLAN} plan` : 'free plan'} (${mailboxes} ` +
      `${plural(mailboxes, { one: 'mailbox', other: 'mailboxes' }, 'en')} and ${aliases} ` +
      `${plural(aliases, { one: 'alias', other: 'aliases' }, 'en')}).`,
    stoppedTag: (n: number): string => `${n} stopped`,
    inProcessTag: (n: number): string => `${n} in progress`,
    abandon: {
      title: 'Abandon this address?',
      body: [
        "This operation can't be undone.",
        "The slot in your plan isn't freed, and no one will be able to register this address again, not even you.",
      ],
      yes: 'Abandon address',
      no: 'Cancel',
    },
    abandonButton: 'Abandon',
    copyAddress: (address: string): string => `Copy ${inSentence(address)}`,
    abandonAddress: (address: string): string => `Abandon ${inSentence(address)}`,
    abandoned: 'Address abandoned.',
    abandonNote: "When you abandon an address, the slot in your plan isn't freed.",
    abandonedCount: (n: number): string => `(${n} abandoned)`,
  },

  // notices.ts
  notices: {
    title: "The pending operations couldn't be finished.",
    busy: 'Retrying.',
    retryNow: RETRY_NOW,
    serverDown: `The NightMail server isn't responding. When it responds again, press the ${RETRY_NOW} button to finish.`,
    serverBack: `The NightMail server is responding now. Press the ${RETRY_NOW} button.`,
    failedLabel: (kind: 'mailbox' | 'alias', count: number): string =>
      kind === 'mailbox'
        ? plural(count, { one: 'One mailbox', other: `${count} mailboxes` }, 'en')
        : plural(count, { one: 'One alias', other: `${count} aliases` }, 'en'),
    unfinished: 'not finished.',
    unfinishedWith: (text: string): string => `not finished: ${text}`,
    bonosLabel: 'Pending vouchers',
    unchecked: 'not checked.',
    uncheckedWith: (text: string): string => `not checked: ${text}`,
    keyAlarm: {
      title: "Security notice: the keys of an address don't add up.",
      registry:
        'The NightMail registry data this app received contradicts what it had already seen. In the registry the keys ' +
        'of an address never change and no address ever disappears, so someone between this app and Midnight may be ' +
        "trying to impersonate somebody or read their mail.",
      registrySafe:
        "The app hasn't used that data: it encrypted no mail with the new keys and accepted no sender with them. " +
        'It will carry on by itself once the data matches what it saw the first time.',
      changed: 'These arrived with other keys:',
      missing: 'These are no longer listed:',
      serverSeal:
        "The mail server stored mail in your mailbox encrypted with a key that isn't that mailbox's, so it can't be " +
        'opened. It may be damaged mail, or the server may hold another key for your address and somebody else ' +
        'could read what reaches you from outside NightMail.',
      serverSealOf: 'Mailboxes with mail encrypted with another key:',
      serverAuth:
        'The mail server has been refusing the signature of one of your mailboxes for over half an hour. If the ' +
        "address was already created and this computer's time is right, the server holds another key for that " +
        'address (or none), and whoever has that key may be reading its mail.',
      serverAuthOf: 'Mailboxes the server refuses:',
      own: 'yours',
      others: (count: number): string =>
        plural(count, { one: 'Another address of the registry', other: `${count} other addresses of the registry` }, 'en'),
      next: "If it happens again, don't write anything sensitive to those addresses and tell whoever runs the service.",
      dismiss: 'Dismiss notice',
    },
    lost: {
      title: (count: number): string =>
        plural(count, { one: "One address wasn't created.", other: `${count} addresses weren't created.` }, 'en'),
      cause: (count: number): string =>
        plural(
          count,
          {
            one: "Midnight didn't confirm it, so it was removed from your addresses.",
            other: "Midnight didn't confirm them, so they were removed from your addresses.",
          },
          'en',
        ),
      retrying: (count: number): string =>
        plural(
          count,
          {
            one: "NightMail is trying again on its own, and you'll see it in “In progress”. Don't share it until it appears again.",
            other:
              "NightMail is trying again on its own, and you'll see them in “In progress”. Don't share them until they " +
              'appear again.',
          },
          'en',
        ),
      spent: (count: number): string =>
        plural(
          count,
          {
            one: "Its slot in your plan can't be used anymore. If you have slots left, create another address.",
            other: "Their slots in your plan can't be used anymore. If you have slots left, create other addresses.",
          },
          'en',
        ),
      dismiss: 'Dismiss notice',
    },
  },

  // health.ts
  health: {
    noNetwork:
      "There's no connection to the Midnight network (the indexer isn't responding). Until it's back, you can't sync " +
      "the wallet, pay, or create addresses. If you use a local network, start it. If not, wait a few minutes and try " +
      'again.',
    noProofServer:
      "The proof server on this computer isn't responding. It's needed to create addresses, pay, and request " +
      `${TOKEN_NAME_PLURAL}. Start it and try again.`,
    waiting:
      "Midnight isn't responding right now (the indexer isn't answering). The operation is still waiting. If you use " +
      'a local network, start it.',
  },

  pow: {
    solving:
      'The server is very busy and asks for a calculation before serving. Your computer is doing it, which may take a ' +
      "little while. You don't need to do anything.",
  },

  // tor.ts
  tor: {
    title: 'Tor',
    connecting: (percent: string): string => `Connecting to Tor… (${percent})`,
    connectingAnnounce: 'Connecting to Tor…',
    slowTitle: 'Tor is taking a while to connect.',
    slowText: 'NightMail keeps trying. Until then, this profile connects to no server, so that it never does so without Tor.',
    failedTitle: 'Cannot connect to Tor.',
    failedText:
      'NightMail tries again on its own. Until then, this profile connects to no server, so that it never does so without ' +
      'Tor.',
    unavailableTitle: 'Tor cannot start.',
    unavailableText:
      'Close and reopen NightMail to try again. Until then, this profile connects to no server, so that it never does ' +
      'so without Tor.',
    stoppedTitle: 'Tor is not running.',
    stoppedText: 'This profile connects to no server, so that it never does so without Tor.',
    localText: 'On the local test network, the servers are on this computer and do not need Tor.',
    withoutTorTitle: 'This profile is connected without Tor this time.',
    withoutTorText:
      'The server sees where you connect from and that all the addresses of this profile belong to the same person. ' +
      'Once Tor connects, this profile goes back to it on its own.',
    withoutTorUntilReopenText:
      'The server sees where this profile connects from and that all its addresses belong to the same person. The ' +
      'next time NightMail is opened, it will try Tor again.',
    backOnTor: 'Tor is connected. This profile uses it again.',
    dismiss: 'Dismiss notice',
    button: 'Connect without Tor this time',
    retryButton: 'Try again now',
    confirm: {
      title: 'Connect without Tor this time?',
      body: [
        'Without Tor, the NightMail server will see all the addresses of this profile connect from the same place: it ' +
          'will know they belong to the same person, and where you connect from. This cannot be undone.',
        "If Tor doesn't connect on this network, try Tor bridges first (Settings).",
        'It only affects this profile, and only until Tor connects. It then goes back to Tor on its own, although ' +
          'whatever is under way at that moment may finish without Tor.',
      ],
      bodyUntilReopen: [
        'Without Tor, the NightMail server will see all the addresses of this profile connect from the same place: it ' +
          'will know they belong to the same person, and where you connect from. This cannot be undone.',
        'It only affects this profile, and until NightMail is closed. The next time it is opened, it will try Tor again.',
      ],
      yes: 'Connect without Tor',
      no: 'Cancel',
    },
    rows: { connection: 'Tor connection', profile: 'This profile' },
    words: {
      connected: 'connected',
      noInternet: 'no internet',
      connecting: (percent: string): string => `connecting (${percent})`,
      failed: 'not connecting',
      slow: 'taking too long',
      unavailable: 'cannot start',
      stopped: 'stopped',
      throughTor: 'through Tor',
      withoutTor: 'without Tor this time',
      local: 'local network, no Tor',
      held: 'on hold',
      disconnected: 'not connected',
    },
  },
} satisfies Messages['status'];
