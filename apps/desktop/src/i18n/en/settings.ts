// English texts of the `settings` namespace: Settings and the language names.
// Same shape as `es/settings.ts`: `tsc -b` fails if a key is missing or extra.
import type { Messages } from '../index.ts';

export default {
  // As in Spanish: each language with its own name.
  languageNames: { en: 'English', es: 'Español' },
  language: {
    legend: 'Language',
  },
  layout: {
    legend: 'Layout',
    three: { title: 'Three panels', text: 'The list and the message, side by side.' },
    two: { title: 'Two panels', text: 'The message opens in place of the list. Works better in narrow windows.' },
    forced: "Three panels don't fit in this window at this size, so two are shown. Make the window bigger or choose a smaller size.",
  },
  theme: {
    legend: 'Theme',
    system: { title: 'System', text: 'Follows your computer.' },
    light: { title: 'Light', text: 'Warm paper.' },
    dark: { title: 'Dark', text: 'For the night.' },
    note: 'HTML mail always shows on pale paper, with any theme.',
  },
  size: {
    legend: 'Interface size',
    automatic: (percent: string): string => `Automatic (${percent})`,
    automaticText: 'Matches your screen.',
    standard: 'Normal size.',
    larger: (percent: string): string => `${percent} larger.`,
    note: 'Makes the whole app bigger. For now HTML mail stays at its own size, but plain-text mail does grow.',
  },
  sound: {
    legend: 'Sound for new mail',
    on: { title: 'On', text: 'A short sound when mail arrives.' },
    off: { title: 'Off', text: 'Only the on-screen notice.' },
  },
  badgeCount: {
    legend: 'Show the number of unread emails on the taskbar icon',
    on: { title: 'On', text: 'The NightMail icon shows how many unread emails are in the inbox.' },
    off: { title: 'Off', text: 'The icon shows no number. The padlock still appears when NightMail is locked.' },
  },
  drawings: {
    legend: 'Animated drawings inside the mailbox',
    on: { title: 'On', text: 'They move in the empty inbox, and a short one appears when you send a message.' },
    off: { title: 'Off', text: 'They stay still, and none appears when you send.' },
    note: 'Only affects the large drawings inside the mailbox, not the unlock screen or the wait indicators.',
  },
  profileName: {
    title: 'Profile name',
    text: (max: number): string =>
      `Shown in the profile list before unlocking and stored unencrypted on this device. Up to ${max} characters. If you leave it empty, Profile and its number are shown.`,
    label: 'Name',
    save: 'Save name',
    saving: 'Saving…',
    saved: 'Profile name saved.',
    tooLong: (max: number): string => `Use ${max} characters at most.`,
    failed: "Couldn't save the profile name. Try again.",
    loadFailed: "Couldn't read the profile name. Open Settings again.",
  },
  // The "Private boxes" card: experimental, off by default.
  privateBoxes: {
    legend: 'Private boxes (experimental)',
    text:
      'After the first mail with another NightMail address, the next ones, starting with the answer, travel ' +
      'through boxes the server cannot link to any address or to each other: it no longer sees that the conversation goes on.',
    off: {
      title: 'Off',
      text:
        "Your mail goes to each address's mailbox, as always. Conversations that already used boxes are still read.",
    },
    on: {
      title: 'On',
      text:
        'Used only with those who have them on too. With everyone else, mail goes to their mailbox. What you send waits ' +
        'for its turn and goes out by itself: about a minute per recipient, and longer if other mail is ahead.',
    },
    note:
      'A feature under test. It only changes this profile on this computer. The server keeps an encrypted list of ' +
      'your conversations, without messages. With your 24 words you recover your addresses, those conversations and the mail still on the server, not your history. Whoever writes to you through boxes ' +
      "gets a confirmation when their mail reaches one of your devices, but doesn't know whether you read it.",
    failed: "Couldn't change this setting. Try again.",
    loadFailed: "Couldn't read this setting. Open Settings again.",
  },
  // "Cover writes": experimental, off by default. The figures are the ones
  // `what_the_cover_costs_in_data` measures (mail::cover).
  coverWrites: {
    legend: 'Cover writes (experimental)',
    text:
      'With “Private boxes (experimental)” on, what you write to a box does not go out at once: it waits for its ' +
      'turn, about one a minute. With cover writes, the turns in which you have nothing to write send a fake box, ' +
      'which the server drops.',
    off: {
      title: 'Off',
      text:
        'A box goes out only when there is something to write. Whoever watches your connection can see when that ' +
        'happens, about a minute late, and how many boxes it takes. They do not see who you write to, or what.',
    },
    on: {
      title: 'On',
      text:
        'A box goes out every minute, whether you write or not: whoever watches your connection cannot tell the real ones. ' +
        'Long mail can be told, by its size, whether it goes to a mailbox or apart in pieces. ' +
        'It uses about 13 MB of upload a day per device (measured, and about 14 MB over Tor), while the app is open.',
    },
    note:
      'A feature under test. It only changes this profile on this computer and does nothing without “Private boxes (experimental)”. ' +
      'The server does tell cover writes apart: against it, what protects is the turn and that boxes carry no sender. ' +
      'If the server takes no cover writes, they stop until you open the app again.',
    failed: "Couldn't change this setting. Try again.",
    loadFailed: "Couldn't read this setting. Open Settings again.",
  },
  // "Marks only between your devices" and "Delete from the server what your devices already have":
  // experimental, off by default.
  localMarks: {
    legend: 'Marks only between your devices (experimental)',
    text:
      'What you mark as read no longer goes to the server. Your devices tell each other, along with what you delete, ' +
      'star or archive, through the private boxes.',
    off: {
      title: 'Off',
      text: 'Read marks go to the server, as always.',
    },
    on: {
      title: 'On',
      text: 'The server no longer knows what you have read. It needs “Private boxes (experimental)” on in all your devices.',
    },
    note:
      'A feature under test. It only changes this profile on this computer. If you restore the profile with your 24 words, ' +
      'the mail still on the server will show as unread. A device without “Private boxes (experimental)” does not learn of the marks of the others.',
    failed: "Couldn't change this setting. Try again.",
    loadFailed: "Couldn't read this setting. Open Settings again.",
  },
  deleteWhenHeld: {
    legend: 'Delete from the server what your devices already have (experimental)',
    text:
      'Each device stores the mail, checks that it is stored well and tells the others. Once they all have it, it is ' +
      'deleted from the server. If one is missing, it is deleted 7 days after the first download. With a single device, ' +
      'it is deleted as soon as it is stored well.',
    off: {
      title: 'Off',
      text: 'Mail stays on the server until you delete it or its time is over.',
    },
    on: {
      title: 'On',
      text: 'Mail is deleted from the server by that rule. It only works with “Private boxes (experimental)” on.',
    },
    note:
      "A feature under test: don't use it without a copy of your history. A device left unopened for more than 7 days, " +
      'or without “Private boxes (experimental)”, may be left without the mail the others have already downloaded. Your 24 words do not ' +
      'recover the mail already deleted from the server, nor your history: that comes from another device, a recent copy or a ' +
      'file. If you use a single device and have just restored the profile, mail waits those 7 days.',
    failed: "Couldn't change this setting. Try again.",
    loadFailed: "Couldn't read this setting. Open Settings again.",
  },
  // "Your devices" and "Copy of your history".
  devices: {
    title: 'Your devices',
    text:
      'The devices where you have opened this profile with its 24 words. They tell each other what you read, delete, ' +
      'star, archive and send, and which mail each one has stored. They do not pass each other the history they already ' +
      'had: for that, use Pass your history to a new device or a copy.',
    name: 'Name of this device',
    nameHelp: "How your other devices see it. If you leave it empty, its system's name is used.",
    save: 'Save the device name',
    saved: 'Device name saved.',
    nameFailed: "Couldn't save the name. Try a shorter one.",
    needsBoxes:
      'To see your other devices, pass your history to them or leave a copy on the server, first activate ' +
      '“Private boxes (experimental)” on all of them.',
    none: 'No other device has been seen yet.',
    unnamed: 'Unnamed device',
    seen: (when: string): string => `Last seen: ${when}`,
    forget: 'Forget',
    forgetLabel: (name: string): string => `Forget ${name}`,
    forgetTitle: 'Forget this device?',
    forgetText: 'It leaves the list on all your devices. If someone uses it again, it will come back.',
    forgetWarning: "This doesn't keep a thief out. For that the keys have to be changed, which is something else and can't be done from here yet.",
    cancel: 'Cancel',
    loadFailed: "Couldn't read the state of your devices. Open Settings again.",
    pair: {
      title: 'Pass your history to a new device',
      text:
        'The new device must already have this profile, restored with its 24 words, which do not bring the history. Leave both unlocked and choose on ' +
        'each which one it is. Your history travels encrypted through the server and is deleted from there when it ' +
        'arrives. If you had another copy on the server, this one replaces it.',
      isNew: 'This is the new device',
      isOld: 'This one has the mail',
      waitingNew: 'Waiting for the other device. Open Settings there and press This one has the mail. It may take a minute.',
      waitingOld: 'Waiting for the other device. Open Settings there and press This is the new device. It may take a minute.',
      compare: 'Check that both devices show the same code.',
      codeLabel: 'Code to compare',
      same: 'They match',
      different: "They don't match",
      differentNote: "If they don't match, someone else may have your 24 words.",
      copyingNew: "Waiting for your history. It may take long if it is large. Don't lock either device.",
      copyingOld: "Sending your history. It may take long if it is large. Don't lock either device.",
      waitingArrival: 'Your history is on the server. The other device still has to receive it.',
      doneNew: 'This device now has your history.',
      doneOld: 'The other device now has your history.',
      cancelled: 'The other device cancelled. You can start again on both.',
      failed: "Couldn't finish. Start again on both devices.",
      cancel: 'Cancel',
      close: 'Close',
    },
  },
  copies: {
    title: 'Copy of your history',
    text:
      'The 24 words recover your addresses and the mail still on the server, not your history. Keep a copy so you do not lose it if this device ' +
      'breaks or goes missing. It is always encrypted and only opens with this profile.',
    never: "You haven't made a copy yet.",
    today: 'Last copy: today.',
    daysAgo: (days: number): string => `Last copy: ${days === 1 ? '1 day' : `${days} days`} ago.`,
    remindNever: 'You have mail on this device and no copy of your history.',
    remindOld: "You haven't made a copy of your history for more than 30 days.",
    remindOpen: 'Make a copy',
    remindDismiss: 'Close this notice',
    fileTitle: 'In a file',
    fileText: 'Keep it outside this device, for example on a USB stick. It does not expire.',
    export: 'Save to a file',
    import: 'Bring from a file',
    serverTitle: 'On the server',
    serverText:
      'It is deleted by itself after 7 days. It is for moving to another device, not for keeping. The server cannot ' +
      'read it, but it sees that you upload or download it and its approximate size.',
    upload: 'Upload a copy',
    check: 'See if there is a copy',
    checking: 'Asking the server…',
    noneThere: 'There is no copy of yours on the server.',
    there: (size: string, until: string): string => `There is a copy of ${size}. It will be deleted on ${until}.`,
    download: 'Bring the copy',
    delete: 'Delete the copy',
    deleteTitle: 'Delete the copy on the server?',
    deleteText: 'The mail on this device stays as it is.',
    unfinished: 'There is an unfinished upload.',
    goOn: 'Go on with the upload',
    discard: 'Discard it',
    makeFile: 'Save a copy to a file',
    makeServer: 'Upload a copy to the server',
    measuring: 'Working out the size…',
    whole: (size: string): string => `With attachments (${size})`,
    short: (size: string): string => `Without attachments (${size})`,
    shortNote: 'Without attachments it takes less room, but only the name of each file is kept.',
    choose: 'What to include',
    replaces: 'It will replace the copy you already have on the server.',
    tooLarge: (max: string): string => `With attachments it is over the server's limit (${max}). Upload it without them or save it to a file.`,
    tooLargeBoth: (max: string): string => `It is over the server's limit (${max}) even without attachments. Save it to a file.`,
    cancel: 'Cancel',
    stop: 'Stop',
    running: {
      export: 'Saving the copy…',
      import: 'Adding the copy to this device…',
      upload: 'Preparing the copy…',
      download: 'Bringing the copy…',
      pairSend: 'Preparing your history…',
      pairFetch: 'Bringing your history…',
    },
    uploading: (percent: string): string => `Uploading: ${percent}`,
    downloading: (percent: string): string => `Downloading: ${percent}`,
    joining: 'Adding the mail to this device…',
    exported: 'Copy saved. Keep it safe outside this device.',
    uploaded: 'The copy is on the server. It will be deleted in 7 days.',
    joined: (added: number): string =>
      added === 0 ? 'This device already had all the mail in the copy.' : added === 1 ? '1 message added.' : `${added} messages added.`,
    noAddress: (count: number): string =>
      `${count === 1 ? '1 message was' : `${count} messages were`} left out, from addresses this device does not have yet. ` +
      'When they show up in “Addresses”, bring your history again.',
    loadFailed: "Couldn't read the state of the copies. Open Settings again.",
  },
  privacy: {
    legend: 'Privacy',
    text:
      'NightMail keeps an encrypted copy of your sent messages on the server and tells it which emails you have ' +
      'read or deleted. That lets you restore your profile on another computer. Here you choose how long it waits ' +
      'before doing so.',
    private: {
      title: 'Private (recommended)',
      text: 'Uploads your changes within a few minutes, grouped together and never at the moment you act.',
    },
    maximum: {
      title: 'Maximum privacy',
      text:
        'Waits up to 6 hours, so it is harder to link your addresses and what you send. The latest changes take ' +
        'longer to reach the server.',
    },
    note: 'Only affects this profile. The change applies at once, also to what was still waiting.',
    failed: "Couldn't change the privacy mode. Try again.",
    loadFailed: "Couldn't read the privacy mode. Open Settings again.",
    upload: {
      text:
        'Before moving to another computer, you can upload everything still waiting now, without the usual waits. ' +
        'It takes about a minute.',
      button: 'Upload everything now',
      nothing: 'Everything is on the server.',
      waiting: (sent: number, changes: number, addresses: number): string => {
        const parts = [
          sent > 0 ? (sent === 1 ? '1 sent message' : `${sent} sent messages`) : '',
          changes > 0 ? (changes === 1 ? '1 read or delete notice' : `${changes} read or delete notices`) : '',
        ].filter(Boolean);
        const where = addresses === 1 ? '1 address' : `${addresses} addresses`;
        return `${parts.join(' and ')} from ${where} still to upload.`;
      },
      preparing: 'Getting ready to upload…',
      progress: (current: number, total: number): string => `Uploading. Address ${current} of ${total}.`,
      done: 'Full copy done. What was pending is now on the server. The 24 words do not bring the history: for that, use a copy or Pass your history.',
      partial: (addresses: number): string =>
        `Couldn't upload everything. ${addresses === 1 ? '1 address is' : `${addresses} addresses are`} still pending. ` +
        'Check the connection and try again.',
      wait: 'The server is busy. NightMail will upload the rest later.',
      failed: "Couldn't start the upload. Try again.",
      loadFailed: "Couldn't read what is still waiting to upload. Open Settings again.",
    },
  },
  password: {
    title: 'Password',
    text:
      'Protects your recovery phrase on this device. If you forget it, you can only get back in with the 24 words. ' +
      'If you change the password, an old backup of this device still opens with the old password.',
    changed: 'Password changed.',
    changedNext: 'Next time, unlock NightMail with the new one.',
    change: 'Change password',
  },
  seed: {
    title: 'Recovery phrase',
    text: 'Shows your 24 words after asking for your password.',
    show: 'See recovery phrase',
  },
  bridges: {
    title: 'Tor bridges',
    text:
      "If Tor doesn't connect on this network (a Wi-Fi, a country or a company that blocks it), paste bridges from " +
      'bridges.torproject.org or Tor Browser here, one per line. With bridges, NightMail connects to Tor only through ' +
      'them. They apply to every profile on this computer.',
    label: 'Bridge lines',
    save: 'Save bridges',
    saving: 'Saving…',
    rejected: (lines: string): string =>
      `These lines are not valid bridges: ${lines}. Fix or remove them and save again.`,
    missing: (transports: string): string =>
      `This version of NightMail doesn't include the program for ${transports}, so those bridges are not used. ` +
      'Bridges without a transport (address and fingerprint) always work.',
    savedNow: 'Bridges saved. Tor connects again through them.',
    savedNextStart: 'Bridges saved. Tor is already connected: they will be used the next time you open NightMail.',
    savedUnused: 'Bridges saved, but none of them can be used in this version.',
    cleared: 'Bridges removed. Tor will connect straight to the Tor network.',
  },
  capture: {
    title: 'Screenshots',
    text:
      'NightMail keeps its window out of screenshots, screen recordings and Windows Recall, so that your mail and your ' +
      '24 words do not end up saved outside the app. It applies to this whole computer.',
    label: 'Protect the window from screenshots',
    offWarning:
      'Without this protection, other programs can save images of your mail and your 24 words. Disable it only ' +
      'when you need to, for example for remote help.',
  },
  version: 'NightMail version',
} satisfies Messages['settings'];
