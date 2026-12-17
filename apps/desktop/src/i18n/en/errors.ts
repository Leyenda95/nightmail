// English texts of the `errors` namespace.
// Same shape as `es/errors.ts`: `tsc -b` fails if a key is missing or extra.
//
// The "safe" sentences (`safe`) say exactly the same as in Spanish, no more and no less, and are missing in the
// same places. Why each one is true: the comments in `es/errors.ts`.
import type { ErrorText } from '../../errors.ts';
import { PAID_PLAN, TOKEN_NAME_PLURAL } from '../brand.ts';
import { REFRESH } from './screensPlan.ts';
import type { Messages } from '../index.ts';

/** As in `es/errors.ts`: a `null` part is not stored. */
const parts = (what: string, safe: string | null, action: string | null): ErrorText => ({
  what,
  ...(safe === null ? {} : { safe }),
  ...(action === null ? {} : { action }),
});

const NOT_PAID = 'Nothing has been paid.';

const RETRY = 'Try again.';
const RETRY_SOON = 'Try again in a moment.';
const OTHER_NAME = 'Choose another name.';

const GENERIC = parts('An unexpected error occurred.', null, RETRY);

const STORAGE = parts(
  "The app's data on this device couldn't be read or saved.",
  null,
  'Close and reopen the app.',
);

export default {
  generic: GENERIC,
  retry: RETRY,
  retrySoon: RETRY_SOON,
  otherName: OTHER_NAME,

  copyTooLarge: {
    what: "The copy is over the server's size limit.",
    action: 'Upload it without attachments or save it to a file.',
  },
  simple: {
    // --- Seed phrase and session
    noSeed: parts(
      "There's no recovery phrase on this device yet.",
      null,
      'Create one or restore yours with its 24 words.',
    ),
    seedExists: parts("There's already a recovery phrase on this device.", null, 'Unlock with your password.'),
    wrongPassword: parts('Wrong password.', null, RETRY),
    invalidPhrase: parts(
      "The recovery phrase isn't valid.",
      null,
      'Check that all 24 words are there, in order and without typos.',
    ),
    emptyPassword: parts("The password can't be empty.", null, 'Enter a password.'),
    weakPassword: parts(
      'That password is too easy to guess.',
      null,
      'Use at least 10 characters that are not a known word or sequence. Better, a phrase of four or more words.',
    ),
    declined: parts('Nothing was done.', null, null),
    neverWithoutTor: parts(
      'In Maximum privacy, NightMail never connects without Tor.',
      null,
      "If Tor doesn't connect on this network, add Tor bridges in Settings.",
    ),
    insecureFiles: parts(
      "NightMail's files on this device aren't private, so the app won't open them.",
      null,
      'Make sure only your user can read and change them, then open the app again.',
    ),
    outOfMemory: parts(
      "This device doesn't have enough free memory to work with the recovery phrase.",
      null,
      'Close other apps and try again.',
    ),
    notUnlocked: parts('NightMail is locked.', null, 'Unlock it with your password.'),
    alreadyUnlocked: parts('NightMail is already unlocked.', null, null),
    badConfig: parts(
      'Some app settings are missing or invalid.',
      null,
      'Check the configuration and open the app again.',
    ),
    profileInUse: parts(
      'This profile is already open in another NightMail window.',
      null,
      'Use that window, or close it and open the app again.',
    ),
    profileUnreadable: parts(
      "This profile's network couldn't be read.",
      'Your other profiles are not affected.',
      'Choose another profile.',
    ),
    storage: STORAGE,
    notFound: parts("That message couldn't be found.", null, 'Go back to the inbox.'),
    invalidInput: parts("That value isn't valid or is too long.", null, 'Fix it and try again.'),
    sessionBusy: parts(
      "This can't be done right now because the profile is still open or has an operation under way.",
      null,
      'Try again in a few seconds.',
    ),
    profileChanged: parts('Another profile was opened in the meantime.', null, 'Try again from the profile list.'),
    recoveryPending: parts(
      "The restore hasn't finished.",
      'Your recovery phrase is already saved and encrypted on this device.',
      'Finish the restore. After that you can use the plan and the addresses.',
    ),
    noTestToken: parts(`${TOKEN_NAME_PLURAL} can't be requested on this network.`, null, null),
    internal: GENERIC,
    // --- Copies of the history
    copyOffline: parts('The connection to the server was cut.', null, 'Try again when it is back.'),
    copyRefused: parts('The server is not taking copies right now.', null, 'Try again later or save the copy to a file.'),
    copyServerFull: parts('The server has no room for more copies.', null, 'Try again later or save the copy to a file.'),
    copyMissing: parts('That copy is no longer on the server.', null, 'Upload another one from the device that has the mail.'),
    copyNotOne: parts('That file is not a NightMail copy.', null, 'Choose another file.'),
    copyNewer: parts('That copy was made with a newer version of NightMail.', null, 'Update the app and try again.'),
    copyOtherProfile: parts(
      'That copy belongs to another profile or was made to pass your history to another device.',
      null,
      'Choose a copy of this profile.',
    ),
    copyDamaged: parts('The copy is incomplete or damaged.', null, 'Make another copy. The mail that could be read is already on this device.'),
    copyDisk: parts("The file couldn't be read or written.", null, 'Check that there is free space and that the USB stick is still connected.'),
    copyStorage: STORAGE,
    copyStopped: parts('The copy stopped before it was finished.', null, null),
    // --- Connection to Midnight
    midnightUnavailable: parts("There's no connection to Midnight right now.", null, RETRY_SOON),
    midnightRestarting: parts('Midnight is restarting.', null, 'Try again in a few seconds.'),
    midnightTimeout: parts("Midnight didn't respond in time.", null, RETRY),
    sidecarTooOld: parts(
      'The part of NightMail that connects to Midnight is older than this app.',
      'Nothing has been paid or sent this time.',
      'Reinstall NightMail.',
    ),
    contractMismatch: parts(
      "This version of NightMail doesn't match the service on Midnight.",
      null,
      "Check whether there's a new version of NightMail.",
    ),
    // The contract runs something this version was never told about. Not "update and carry on" only:
    // if there is no new version, the change was not announced and the service must not be used. No "nothing was
    // paid": it can also arrive while waiting for a payment already sent.
    contractUntrusted: parts(
      "The NightMail service on Midnight has changed in a way this version doesn't recognise.",
      null,
      "NightMail has stopped using it for your safety. Check whether there's a new version of NightMail. If there isn't one, don't use the service until NightMail explains the change.",
    ),
    clock: parts(
      "This device's time doesn't match Midnight's.",
      null,
      'Set the correct time on the device and try again.',
    ),
    staleState: parts(
      "The data coming from Midnight is out of date or doesn't add up.",
      null,
      'Sync again and repeat the operation.',
    ),
    // The registry read contradicts what this device saw before: never "try again and it will work".
    registryChanged: parts(
      'The data coming from Midnight contradicts what this app had already seen: the keys of some address have changed, or an address has disappeared.',
      "That can't happen in the NightMail registry, so the app doesn't use that data: it encrypts no mail with it and accepts no sender from it.",
      "See the security notice for the addresses affected. There is nothing for you to accept: the app will carry on by itself once the data adds up again.",
    ),
    // --- Plan and bonos
    alreadyHasPlan: parts(
      "You already have the free plan. There's only one per recovery phrase.",
      null,
      `If you need more addresses, take a look at the ${PAID_PLAN} plan.`,
    ),
    busy: parts('Another plan or wallet operation is under way.', null, 'Wait for it to finish and try again.'),
    serviceUnavailable: parts("The service isn't available right now.", null, 'Try again in a few minutes.'),
    serverUnreachable: parts("The NightMail server isn't responding.", null, 'Try again in a few minutes.'),
    captchaFailed: parts('The verification failed.', 'No voucher has been issued with this attempt.', RETRY),
    paymentFailed: parts(
      "The card payment wasn't accepted.",
      "This attempt hasn't charged anything.",
      'Try again, or cancel the pending payment to pay another way.',
    ),
    paymentUnavailable: parts(
      "Card payment isn't available right now.",
      "This attempt hasn't charged anything.",
      'Try again later, or cancel the pending payment to pay another way.',
    ),
    issueFailed: parts("The service couldn't issue the voucher.", null, 'Request it again.'),
    badReceipt: parts(
      "The service gave a receipt that can't be verified. We don't know whether your request was recorded.",
      null,
      'Try again later.',
    ),
    stillPending: parts(
      "There's a pending operation that doesn't show as finished on Midnight yet.",
      "It's still saved. Repeating it won't pay twice or spend twice.",
      "Wait a few minutes and try again. If it's a payment and you want to make it another way, cancel the pending " +
        'payment first.',
    ),
    priceChanged: parts('The price has changed.', NOT_PAID, 'Check the new price and pay again.'),
    store: STORAGE,
    // --- Addresses
    nameTaken: parts('That name is already in use.', null, OTHER_NAME),
    noFreeSlot: parts(
      "You don't have any free slots to create addresses.",
      null,
      'To create more, see the options in “Plan & wallet”.',
    ),
    bonoNotReady: parts(
      'The address is reserved and will be created by itself in a while.',
      'So that nobody can relate the address to the moment you got your plan, the app waits until more plans from other people come in after yours. It can take from a few minutes to a little over an hour.',
      "You don't need to do anything: leave the app open and you'll see it under “In progress” until it is created.",
    ),
    attemptsExhausted: parts(
      'The address has stopped after several attempts.',
      null,
      'To try again, press Resume in “Addresses”.',
    ),
    slotBurned: parts(
      "That slot can't be used anymore: it was spent without producing an address.",
      null,
      'If you have slots left, create the address again.',
    ),
    needsName: parts(
      'A mailbox name is missing.',
      null,
      "Enter it exactly as you chose it and we'll check that it matches.",
    ),
    wrongName: parts("That name isn't the name of this mailbox.", null, 'Enter it exactly as you chose it.'),
    aliasSuffixTaken: parts("The alias couldn't be created: another alias already uses its ending.", null, null),
    relayerRefused: parts(
      'The service that sends operations to Midnight has refused this one.',
      'The address is left unfinished, saved on this device.',
      'Try again later from “In progress”.',
    ),
    // --- Links: the text already says it does not open.
    linkTooLong: parts("This link won't open because it's too long.", null, null),
    linkHiddenChars: parts("This link won't open because it has spaces or hidden characters.", null, null),
    linkMalformed: parts("This link won't open because it isn't a valid web address.", null, null),
    linkScheme: parts("This link won't open. Only web addresses (https or http) can be opened.", null, null),
    linkCredentials: parts("This link won't open because it hides a username or a password.", null, null),
    linkLocal: parts(
      "This link points to your own computer or to a private network and can't be opened from here.",
      null,
      null,
    ),
    browserFailed: parts("The browser couldn't be opened.", null, null),
    // --- Sending mail
    senderUnavailable: parts("The address chosen in “From” can't send mail right now.", null, 'Choose another address.'),
    senderOutdated: parts(
      'The address chosen in “From” was created with the previous encryption and no longer works.',
      'No one could reply to it. Your stored messages are still there.',
      'Choose another address or create a new one.',
    ),
    subjectInvalid: parts(
      "The subject is too long or has hidden characters that can't be sent.",
      null,
      'Shorten it or, if you pasted it from somewhere else, type it again.',
    ),
    bodyInvalid: parts(
      "The message has hidden characters that can't be sent.",
      null,
      'If you pasted the text from somewhere else, type it again.',
    ),
    messageTooLarge: parts('The message is too large to send.', null, 'Shorten it and try again.'),
    recipientInvalid: parts("That address isn't valid.", null, 'Check that it is spelled correctly.'),
    recipientForeignDomain: parts(
      'For now, mail can only be sent to NightMail addresses.',
      null,
      'Check the part after the at sign (@).',
    ),
    recipientNotFound: parts("That address wasn't found in NightMail.", null, 'Check that it is spelled correctly.'),
    recipientUnusable: parts("That address exists, but it can't receive mail right now.", null, null),
    registryUnavailable: parts(
      "The recipient's address couldn't be checked.",
      null,
      'Try again in a few minutes.',
    ),
    registryStale: parts(
      "The recipient's address couldn't be checked because the Midnight data isn't up to date.",
      null,
      RETRY_SOON,
    ),
    registryClock: parts(
      "This computer's date and time don't match those of Midnight.",
      null,
      'Correct them and try again.',
    ),
    serverTimeUnavailable: parts(
      "The NightMail server's time couldn't be read.",
      null,
      'Try again in a few minutes.',
    ),
    tooManyRecipients: parts('A mail can go to 10 addresses at most.', null, 'Remove some or send another mail.'),
    recipientRepeated: parts('That address is there twice.', null, 'Leave it only once.'),
  },

  wait: {
    moment: 'a moment',
    seconds: (n: number) => `${n} s`,
    minutes: (n: number) => `${n} min`,
  },

  tooManyAttempts: {
    what: 'Too many attempts.',
    action: (wait: string) => `Wait ${wait} and try again.`,
  },

  nameRejected: {
    what: (problem: string) => `That name ${problem}.`,
    problem: {
      invalid: "isn't valid",
      'alias-form': 'looks like an alias',
      reserved: 'is reserved',
    },
    unknown: "isn't allowed",
  },

  callRejected: {
    what: (problem: string) => `The operation can't be done: ${problem}.`,
    problem: {
      // Only this reason goes without yet or still, as in Spanish: waiting does not fix it.
      'not-a-bono': "Midnight doesn't recognize your voucher",
      'no-slots-left': 'there are no slots left in your plan',
      'slot-already-used': 'that slot had already been used',
      'address-taken': 'the name already belongs to another address',
      'checkpoint-pending': "your plan can't be used to create addresses yet",
      'wrong-token': "the token isn't the one required",
      'wrong-amount': "the amount isn't the current price",
      'old-price-expired': 'the price you accepted has already expired',
      other: "it didn't pass a check",
    },
  },

  rateLimited: {
    what: 'There are too many requests right now.',
    action: (wait: string) => `Try again in ${wait}.`,
  },

  insufficientFunds: {
    token: parts(
      "There isn't enough balance in the payment wallet.",
      NOT_PAID,
      `If you're on a test network, request ${TOKEN_NAME_PLURAL} from the wallet and try again.`,
    ),
    unknown: parts("The payment wallet doesn't have enough balance.", null, 'Check the wallet and try again.'),
  },

  wallet: {
    what: (problem: string) => `The payment wallet isn't available: ${problem}.`,
    problem: {
      'not-open': "it isn't open",
      'already-open': "it's already open",
      'in-use': 'another program is using it',
      'not-synced': "it's still syncing",
    },
    unknown: 'unknown reason',
    inUseAction: "If another NightMail window is open, close it. If there isn't one, wait a moment and try again. If it happens again, restart the computer.",
    notPaid: "This attempt hasn't paid anything.",
  },

  relayerRefusedPayment: {
    purchase: parts(
      'The service that sends operations to Midnight has refused the plan payment.',
      "Repeating it won't pay twice.",
      'Try again later.',
    ),
    tokens: parts(
      `The service that sends operations to Midnight has refused the ${TOKEN_NAME_PLURAL} request.`,
      null,
      `Press ${REFRESH} and, if they haven't arrived, request them again later.`,
    ),
  },

  midnightError: {
    what: 'Midnight returned an error.',
    withCode: (code: number) => `Midnight returned an error (code ${code}).`,
  },
} satisfies Messages['errors'];
