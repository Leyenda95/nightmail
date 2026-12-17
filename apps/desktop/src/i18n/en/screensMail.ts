// English texts of the `screensMail` namespace: mail screens and components.
// Same shape as `es/screensMail.ts`: `tsc -b` fails if a key is missing or extra.
import type { Messages } from '../index.ts';
import { plural } from '../locale.ts';

export default {
  // Names of the screens (sidebar and page titles in Main.tsx).
  screens: {
    addresses: 'Addresses',
    plan: 'Plan & wallet',
    settings: 'Settings',
    addressesIntro: "Each address is a separate box on the server. Only you know they're yours.",
    planIntro: "A voucher gives you the right to have addresses. It's registered on Midnight without saying whose it is.",
    settingsIntro: 'These change how NightMail looks on this device.',
    pickMessage: 'Choose a message to read it.',
  },
  // screens/common.tsx
  common: {
    retryDoneApp: 'Done. The app will try again.',
    retryDoneRepeat: 'Done. Try the operation again.',
    syncing: 'Syncing…',
    syncAgain: 'Sync again',
    exitDeferred: 'A payment wallet operation is under way. The app will close on its own when it finishes.',
    // screens/ExitDialog.tsx: closing the window while the wallet is busy (`exitAsk.ts`).
    exitAsk: {
      title: 'Close NightMail?',
      sync: [
        'The wallet is syncing. If you close now, it will pick up where it left off the next time you open NightMail.',
        "If you'd rather wait, the app will close on its own when it finishes.",
      ],
      payment: [
        'A payment or a plan is under way. If you close now, it stays unfinished. When you open NightMail again it checks whether it went through, and if not, you will have to repeat it.',
        "It's safer to wait. The app will close on its own when it finishes.",
      ],
      stay: 'Keep waiting',
      close: 'Close',
      closeAnyway: 'Close anyway',
    },
    // components/Campo.tsx: the eye button of the password fields.
    showPassword: 'Show password',
    hidePassword: 'Hide password',
  },
  // screens/Inbox.tsx
  inbox: {
    listLabel: 'Messages',
    syncing: 'Syncing…',
    syncNow: 'Sync now',
    noSubject: '(no subject)',
    selectRow: (subject: string): string => `Select: ${subject}`,
    threadCount: (n: number): string => plural(n, { one: '1 message in the conversation', other: `${n} messages in the conversation` }, 'en'),
    selectedSr: 'Selected. ',
    unreadSr: 'Unread. ',
    resizeLabel: 'List width',
    resizeTitle: 'Drag to change the list width or double-click to reset it',
    selectAll: 'Select all',
    unarchive: 'Unarchive',
    archive: 'Archive',
    delete: 'Delete',
    cancelSelection: 'Cancel selection',
    emptyCappedTitle: 'No messages for this address among the most recent ones',
    emptyArchivedTitle: 'Nothing left in the inbox',
    emptyAddressTitle: 'Nothing has arrived at this address yet',
    emptyTitle: 'Nothing has arrived yet',
    emptyCapped: (note: string): string => `${note} There may be older mail for this address.`,
    emptyArchived: 'Archived messages are in Archive.',
    emptyText: 'When someone writes to you, the message will appear here.',
    restoringTitle: "The restore isn't finished yet",
    restoringText: "When it finishes, you'll see your addresses here, along with any mail that arrives from now on.",
    firstTitle: 'Create your first address',
    firstIntro: "You don't have any yet. It takes two steps:",
    firstStep1: "Choose a plan. There's a free one, with 1 mailbox and 2 aliases.",
    firstStep2: 'Create your mailbox with any name you like, or a random alias.',
    // Read before a step already done (its number is replaced by a check mark).
    stepDone: 'Done.',
    choosePlan: 'Choose a plan',
    createAddress: 'Create an address',
    copyAddress: 'Copy the address',
  },
  // screens/Archive.tsx
  archive: {
    listLabel: 'Archived messages',
  },
  // screens/MailDownNotice.tsx
  mailDown: {
    checking: 'Checking…',
    retry: 'Retry',
  },
  // screens/DeleteDialog.tsx
  deleteDialog: {
    cancel: 'Cancel',
  },
  // screens/Attachments.tsx
  attachments: {
    title: (n: number): string => `Attachments (${n})`,
    note: "This version shows attachments but doesn't save them yet.",
  },
  // screens/MessageLinks.tsx
  links: {
    title: (n: number): string => `Links in this message (${n})`,
    more: (n: number): string => `${n} more not shown.`,
    confirmTitle: 'Open this link in your browser?',
    goesTo: 'Goes to',
    mismatchStart: 'The link text says “',
    mismatchEnd: (host: string): string => `”, but it actually goes to “${host}”.`,
    notSecure: "This link doesn't use an encrypted connection (http).",
    openNote: 'It will open in your browser. The website will see your IP address and the time you open it.',
    cancel: 'Cancel',
    openInBrowser: 'Open in browser',
    open: 'Open…',
    quoteOpen: '“',
    quoteClose: '”',
    noText: '(no text)',
  },
  // screens/Reader.tsx
  reader: {
    noSubject: '(no subject)',
    from: 'From',
    to: 'To',
    /** The date the sender signed, on end-to-end mail. */
    written: 'Written',
    /** Signed date and arrival more than 48 h apart. */
    writtenLongBefore: (written: string, received: string): string =>
      `This mail was written on ${written} and arrived on ${received}. It may be an old mail someone held back or ` +
      'sent again: keep that in mind before acting on what it says.',
    received: 'Received',
    backToInbox: 'Back to Inbox',
    backToArchive: 'Back to Archive',
    backPrefix: (_archived: boolean): string => 'Back to ',
    unarchive: 'Unarchive',
    archive: 'Archive',
    delete: 'Delete',
    viewAsHtml: 'View as HTML',
    viewAsText: 'View as text',
    close: 'Close the message',
    devMode: 'Development mode: the window protection (CSP) is only active in the built version.',
    truncated: 'Incomplete message: only the headers or part of the content are shown.',
    contentTitle: 'Message content',
    unreadable: "This message couldn't be read.",
    noContent: 'This message has no content to show.',
    openMessage: 'Message',
    conversation: (n: number): string => plural(n, { one: 'Conversation · 1 message', other: `Conversation · ${n} messages` }, 'en'),
    conversationOpen: 'This message (open below)',
    conversationYou: 'You',
    conversationShow: (who: string): string => `Show the message from ${who}`,
    conversationUnread: 'unread',
    conversationHide: (who: string): string => `Hide the message from ${who}`,
    conversationLoading: 'Loading…',
    conversationEmpty: '(no text)',
    reply: 'Reply',
    replyAll: 'Reply all',
    replyExternal: 'You can only reply to NightMail addresses.',
    replyUnknown: "You can't reply because the sender's address is unknown.",
    replyForged: "You can't reply because this message is not authentic.",
    /** SMTP mail from outside NightMail: next to the sender, always. */
    sealPlain: 'Arrived unencrypted from outside NightMail: the server could read it.',
    sealUnchecked:
      "Sender not checked: it didn't arrive end-to-end encrypted and nobody has checked who sent it. Anyone can write that address as the sender.",
    sealUncheckedShort: 'Sender not checked',
    /** The app's strip above the sender's HTML. */
    paperLabel: "Sender's content",
    sealVerified: 'End-to-end encrypted · sender verified',
    sealUnverifiedTitle: 'It was not possible to check who sent this message.',
    sealUnverified: 'Its address is not in the registry.',
    sealVerifiedShort: 'End-to-end encrypted, sender verified',
    sealUnverifiedShort: 'End-to-end encrypted, sender not verified',
    sealChecking: 'Checking sender…',
    sealCheckingShort: 'End-to-end encrypted, checking sender',
    sealForged: 'This message claims to come from NightMail, but it is not authentic.',
    sealForgedDetail: 'NightMail always sends mail end-to-end encrypted and this one is not. Do not reply or open its links.',
    sealForgedShort: 'Claims to come from NightMail but is not authentic',
    sealNotAuthentic: 'This message is not authentic.',
    sealNotAuthenticShort: 'End-to-end encrypted, but not authentic',
    sealWrongRecipient:
      'It is a real message from this sender, but it was addressed to someone else and another person passed it on to you.',
    sealBadSignature: 'The signature does not match the address shown as the sender.',
    sealUndecodable: 'Its signature can no longer be read, so there is no way to know who sent it.',
    sealNotAuthenticUnknown: 'It cannot be confirmed that it was sent by the address shown as the sender.',
  },
  // screens/Compose.tsx
  compose: {
    newTitle: 'New message',
    replyTitle: 'Reply',
    from: 'From',
    to: 'To',
    subject: 'Subject',
    body: 'Message',
    toHelp: (domain: string): string =>
      `Type just the name: @${domain} is added to it. For several (up to 10), separate them with commas.`,
    toHelpPlain: 'A NightMail address, or several (up to 10) separated by commas.',
    toEmpty: "Enter the recipient's address.",
    aboutAddress: (text: string, address: string): string => `${address}: ${text}`,
    size: (used: string, limit: string): string => `Size: ${used} of ${limit}`,
    send: 'Send',
    sending: 'Sending…',
    checkingRecipient: 'Checking recipient…',
    discard: 'Discard',
    shortcut: 'Ctrl+Enter to send',
    noAddress: 'To send mail you need an address of your own.',
    noAddressOutdated: 'Your addresses were created with the previous encryption and no longer work. To send mail, create a new address.',
    goToAddresses: 'Go to Addresses',
    discardTitle: 'Discard this message?',
    discardText: "What you've written isn't saved.",
    replaceTitle: "Discard the message you're writing?",
    replaceText: "To reply, the unsent message you have open is closed. What you've written isn't saved.",
    keepWriting: 'Keep writing',
    discardYes: 'Discard',
    replaceYes: 'Discard and reply',
    sent: 'Message sent.',
    waitsTurn: 'Message queued. It will go out by itself in a few minutes: you can follow its status in Sent.',
    dismiss: 'Dismiss notice',
  },
  // screens/Sent.tsx
  sent: {
    title: 'Sent',
    listLabel: 'Sent messages',
    count: (n: number): string => plural(n, { one: '1 message', other: `${n} messages` }, 'en'),
    capped: (n: number): string => `Showing the ${n} most recent.`,
    empty: "You haven't sent any messages yet.",
    emptyRestoredTitle: 'There are no sent messages yet.',
    emptyRestored:
      'Sent messages still on the server come back little by little as the mail is fetched. The latest ones can take a little longer. ' +
      "If they don't show up, bring the history from another device or from a file, in Settings.",
    refresh: 'Refresh the list',
    toSr: 'To ',
    noSubject: '(no subject)',
    noBody: 'This message has no text.',
    status: {
      queued: 'Queued',
      sent: 'Sent',
      failed: 'Not sent',
      boxed: 'Delivered to the box',
      received: 'Received',
      undelivered: 'Not delivered',
      unconfirmed: 'Not confirmed',
    },
    statusNote: {
      boxed:
        'The message is encrypted on the server, in a box that only its recipient can open. ' +
        'There is no confirmation yet that it was received. It may take several days to arrive.',
      received: "The message is stored on one of its recipient's devices. This doesn't say whether it was read.",
      undelivered:
        "The time to collect it has ended and its recipient's confirmation hasn't arrived, so they may not have received it. " +
        "If the confirmation arrives later, this state changes. NightMail doesn't send it again on its own. If it's important, write to them again.",
      unconfirmed: "The time to collect it has ended and it can't be known whether its recipient received it.",
    },
    failure: {
      noRecipient: "The recipient's address doesn't exist in NightMail.",
      recipientKey: "The recipient's address can't receive mail.",
      mailboxFull: "The recipient's mailbox is full.",
      rateLimited: "You've sent many messages in a short time and the server asks you to wait.",
      tooLarge: "The NightMail server doesn't accept a message this large.",
      network: "The NightMail server didn't respond.",
      chainUnavailable: "The server can't handle this send right now: it couldn't check the recipient's address or store the message.",
      failed: "The NightMail server didn't accept the message.",
      dailyLimit: 'Daily sending limit reached.',
      keyUnavailable:
        "The recipient's address exists, but the NightMail server hasn't provided what is needed to encrypt the message for it. " +
        "A message never goes out unencrypted. Its owner may not have opened NightMail yet since creating the address.",
      keyMismatch:
        "The NightMail server has provided, to encrypt the message, data that doesn't belong to the recipient's address. " +
        "The message hasn't been sent.",
    },
    retryLater: 'You can try again with the Retry button.',
    retryAtTime: (time: string): string => `You can retry from ${time}.`,
    retryAtDate: (date: string): string => `You can retry from ${date}.`,
    queuedNote: "This message hasn't gone out yet. If it stays like this for a while, press Retry.",
    spreadNote: 'It goes to each recipient separately, within a minute of the first, so they do not leave together.',
    turnNote:
      'This message is waiting for its turn and will go out by itself. Mail goes out one at a time, about a minute apart, so that the ' +
      'moment does not tell when you write. If you close the app first, it will go out when you open it again.',
    retry: 'Retry',
    retrying: 'Retrying…',
    retried: 'Message sent.',
    delete: 'Delete',
    deleteTitle: 'Delete this sent message?',
    deleteText: "It's deleted from this device and from the server, and can't be recovered.",
    readerLabel: 'Sent message',
    from: 'From',
    to: 'To',
    date: 'Sent',
    state: 'Status',
    close: 'Close the message',
    backTo: 'Back to Sent',
  },
  // components/Sidebar.tsx
  sidebar: {
    navLabel: 'Main',
    newMessage: 'New message',
    unreadAfter: ' unread',
    unreadSr: (n: number): string => `, ${n} unread`,
    refreshInbox: 'Refresh the inbox',
    yourAddresses: 'Your addresses',
    newAddress: 'New address',
    noPlan: 'No plan yet',
    choosePlan: 'Choose one to create addresses.',
    mailboxes: 'Mailboxes',
    aliases: 'Aliases',
    sent: 'Sent',
    lock: 'Lock',
    locking: 'Locking…',
    logOut: 'Log out',
  },
  // screens/NewMailNotice.tsx
  queueFailed: {
    title: (n: number): string =>
      plural(n, { one: "A queued message couldn't be sent.", other: `${n} queued messages couldn't be sent.` }, 'en'),
    next: 'Sent shows why and what you can do.',
    open: 'View in Sent',
    dismiss: 'Dismiss notice',
  },
  newMail: {
    count: (n: number): string => plural(n, { one: '1 new message', other: `${n} new messages` }, 'en'),
    goToInbox: 'Go to inbox',
    dismiss: 'Dismiss notice',
  },
} satisfies Messages['screensMail'];
