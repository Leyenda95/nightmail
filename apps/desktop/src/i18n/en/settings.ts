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
  // "Cover writes": experimental, off by default. The figures are the ones
  // `what_the_cover_costs_in_data` measures (mail::cover).
  coverWrites: {
    legend: 'Cover writes (experimental)',
    text:
      'What you write to a box does not go out at once: it waits for its turn, about one every 20 seconds. With cover writes, the turns in which you have nothing to write send a fake box, ' +
      'which the server drops.',
    off: {
      title: 'Off',
      text:
        'A box goes out only when there is something to write. Whoever watches your connection can see when that ' +
        'happens, some 20 seconds late, and how many boxes it takes. They do not see who you write to, or what.',
    },
    on: {
      title: 'On',
      text:
        'A box goes out about every 20 seconds, whether you write or not: whoever watches your connection cannot tell the real ones. ' +
        'Long mail can be told, by its size, whether it goes to a mailbox or apart in pieces. ' +
        'It uses about 37 MB of upload a day per device (measured, and about 41 MB over Tor), while the app is open.',
    },
    note:
      'A feature under test. It only changes this profile on this computer. ' +
      'The server does tell cover writes apart: against it, what protects is the turn and that boxes carry no sender. ' +
      'If the server takes no cover writes, they stop until you open the app again.',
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
    none: 'No other device has been seen yet.',
    unnamed: 'Unnamed device',
    seen: (when: string): string => `Last seen: ${when}`,
    thisDevice: 'This device',
    signOut: 'Sign out',
    signOutLabel: (name: string): string => `Sign out ${name}`,
    signOutTitle: (name: string): string => `Sign out ${name}?`,
    signOutText: 'That device will remove the profile and its mail when it connects, but if it is in someone else’s hands this does not protect it.',
    signOutOthers: 'Sign out all other devices',
    signOutOthersTitle: 'Sign out all other devices?',
    signOutOthersText: 'Those devices will remove the profile and its mail when they connect, but if one is in someone else’s hands this does not protect it.',
    signOutBusy: 'Signing out…',
    signOutOthersYes: 'Sign out all',
    cancel: 'Cancel',
    loadFailed: "Couldn't read the state of your devices. Open Settings again.",
    pair: {
      title: 'Pass your history to a new device',
      text:
        'Press the button on the new device, with the profile already restored. The code will show up on the other one, ' +
        'which must have the profile open. It replaces the copy you have on the server.',
      isNew: 'This is the new device',
      waitingNew: 'Waiting for the other device. The code will show up there by itself, at once if Settings is open there.',
      compare: 'Check that both devices show the same code.',
      codeLabel: 'Code to compare',
      same: 'They match',
      different: "They don't match",
      differentNote: "If they don't match, someone else may have your 24 words.",
      waitingConfirm: 'Waiting for the confirmation on the other device.',
      waitingUpload: 'Waiting for your history. The other device is uploading it.',
      fetching: 'Bringing your history…',
      uploading: 'Uploading your history…',
      uploadedWaiting: 'Your history is on the server. Waiting for the confirmation on the other device.',
      uploadedArrival: 'Your history is on the server. The other device still has to receive it.',
      keepOpen: "Don't lock either device until it ends.",
      doneNew: 'This device now has your history.',
      doneOld: 'The other device now has your history.',
      cancelled: 'The other device cancelled.',
      failed: "Couldn't finish. Start again from the new device.",
      cancel: 'Cancel',
      close: 'Close',
      dismiss: 'Close this notice',
      dialogTitle: 'Pass your history to another device',
      dialogText: 'Another device with your profile wants to receive your history. Press They match only if it is in front of you and shows the same code.',
    },
  },
  copies: {
    title: 'Copy of your history',
    text:
      'The 24 words do not recover your history: keep a copy in case you lose this device. It opens with those words, ' +
      'so do not keep it next to them.',
    never: "You haven't made a copy yet.",
    today: 'Last copy: today.',
    daysAgo: (days: number): string => `Last copy: ${days === 1 ? '1 day' : `${days} days`} ago.`,
    remindNever: 'You have mail on this device and no copy of your history.',
    remindOld: "You haven't made a copy of your history for more than 30 days.",
    remindOpen: 'Make a copy',
    remindDismiss: 'Close this notice',
    fileTitle: 'In a file',
    fileText: 'Keep it outside this device, for example on a USB stick. It does not expire.',
    export: 'Create a backup',
    import: 'Restore a backup',
    serverTitle: 'On the server',
    serverText:
      'It is deleted by itself after 7 days. It is for moving to another device, not for keeping. The server cannot ' +
      'read it, but it sees that you upload or download it and its approximate size.',
    upload: 'Upload a copy',
    asking: 'Asking the server…',
    serverNone: 'There is no copy on the server.',
    serverSince: (when: string): string => `There is a copy since ${when}.`,
    serverUntil: (size: string, until: string): string => `It takes ${size}. It will delete itself on ${until}.`,
    serverFailed: "Couldn't ask the server whether there is a copy.",
    download: 'Restore this copy',
    offer: (when: string): string => `There is a copy of your history on the server, since ${when}.`,
    offerBring: 'Restore it',
    offerDismiss: 'Not now',
    delete: 'Delete the copy',
    deleteTitle: 'Delete the copy on the server?',
    deleteText: 'The mail on this device stays as it is.',
    unfinished: 'There is an unfinished upload.',
    goOn: 'Go on with the upload',
    discard: 'Discard it',
    makeFile: 'Create a backup in a file',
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
      export: 'Creating the backup…',
      import: 'Restoring the backup…',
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
    joinedMade: (when: string): string => `The copy was made on ${when}.`,
    noAddress: (count: number): string =>
      `${count === 1 ? '1 message was' : `${count} messages were`} left out, from addresses this device does not have yet. ` +
      'When they show up in “Addresses”, bring your history again.',
    loadFailed: "Couldn't read the state of the copies. Open Settings again.",
  },
  privacy: {
    legend: 'Privacy',
    text:
      'NightMail uploads an encrypted copy of your sent messages to the server, for your other devices, and tells it ' +
      'which emails you have deleted. What all your devices already have is deleted from the server. Here you choose ' +
      'how long it waits before uploading.',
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
        'You can upload everything still waiting now, without the usual waits, so that it reaches your other devices ' +
        'sooner. It takes about a minute. It is not for moving to another computer: for that, use a copy or Pass your history.',
      button: 'Upload everything now',
      nothing: 'Everything is on the server.',
      waiting: (sent: number, changes: number, addresses: number): string => {
        const parts = [
          sent > 0 ? (sent === 1 ? '1 sent message' : `${sent} sent messages`) : '',
          changes > 0 ? (changes === 1 ? '1 delete notice' : `${changes} delete notices`) : '',
        ].filter(Boolean);
        const where = addresses === 1 ? '1 address' : `${addresses} addresses`;
        return `${parts.join(' and ')} from ${where} still to upload.`;
      },
      preparing: 'Getting ready to upload…',
      progress: (current: number, total: number): string => `Uploading. Address ${current} of ${total}.`,
      done: 'Done. What was pending is now on the server. The 24 words do not bring the history: for that, use a copy or Pass your history.',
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
    legend: 'Screenshots',
    text:
      'NightMail can keep its window out of screenshots, screen recordings and Windows Recall, so that your mail and ' +
      'your 24 words do not end up saved outside the app.',
    off: {
      title: 'Off',
      text:
        'Other programs can save images of your mail and your 24 words. Use it only when you need to, for example ' +
        'for remote help.',
    },
    on: {
      title: 'On',
      text: 'The window does not show up in screenshots or recordings. This is the recommended choice.',
    },
    note: 'It applies to this whole computer, in all its profiles.',
    failed: "Couldn't change this setting. Try again.",
    loadFailed: "Couldn't read this setting. Open Settings again.",
  },
  version: 'NightMail version',
} satisfies Messages['settings'];
