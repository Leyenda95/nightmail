// English texts of the `onboarding` namespace: front screen, recovery phrase, password, App.tsx and the front screen's language selector.
// Same shape as `es/onboarding.ts`: `tsc -b` fails if a key is missing or extra.
import type { Messages } from '../index.ts';

const PASSWORD = 'Password';
const CANCEL = 'Cancel';
const RETRYING = 'Retrying…';
const COPY_PHRASE = 'Copy';

export default {
  startup: {
    opening: 'Opening NightMail…',
    badConfigTitle: 'Configuration incomplete',
    badConfigText:
      'Some core settings are missing (for example, the server address). Check the configuration and open the app again.',
    profileInUseTitle: 'NightMail is already open',
    profileInUseText: 'This profile is already open in another NightMail window. Use that window or choose another profile.',
    profileUnreadableTitle: "This profile can't be opened",
    profileUnreadableText: "This profile's network couldn't be read. Your other profiles are not affected.",
    chooseOther: 'Choose another profile',
    failedTitle: "Couldn't open NightMail",
    retry: 'Retry',
  },
  welcome: {
    back: 'Back',
    menu: {
      title: 'Start your journey without signing up.',
      text: 'Access the most private experience on the internet.',
      create: 'Create a new profile',
      restore: 'I already have a profile',
    },
    method: {
      createTitle: 'Secure your profile',
      restoreTitle: 'Choose your access method',
      methods: {
        phrase: { title: 'Mnemonic', text: 'Recovery phrase (24 words)' },
        passkey: { title: 'Passkey', text: 'Use a password manager' },
      },
      passkeyOff: {
        bluetoothOff: 'Enable Bluetooth on this computer to use it.',
        noBluetooth: 'This computer has no compatible Bluetooth.',
      },
    },
    device: {
      createTitle: 'Where will you keep it?',
      restoreTitle: 'Where is your passkey?',
      devices: {
        phone: { title: 'iPhone, iPad, or Android device', text: 'Scan a QR code' },
        key: { title: 'Security key', text: 'Connect it to this computer' },
      },
      phoneOff: {
        bluetoothOff: 'Enable Bluetooth on this computer to use it.',
        noBluetooth: 'This computer has no compatible Bluetooth.',
      },
    },
    unlock: {
      title: 'Unlock NightMail',
      text: 'Enter your password to open NightMail on this device.',
      password: PASSWORD,
      submit: 'Unlock',
      busy: 'Unlocking…',
    },
    create: {
      title: 'Choose a password',
      text: 'If you forget it, you can only get back in with the recovery phrase from the next step.',
      password: 'Create password',
      submit: 'Continue',
    },
    passkey: {
      introTitle: 'Authentication required',
      introText: {
        phone: 'Scan the code with your device and confirm with your fingerprint, face or PIN.',
        key: 'Have your key and its PIN at hand.',
      },
      continue: 'Continue',
      passwordText: 'If you forget it, you can only get back in with your passkey.',
      restoreSubmit: 'Create profile',
      title: 'Continue on your iPhone, iPad, or Android',
      failedTitle: "Couldn't continue",
      text: "Turn on the device's Bluetooth and scan the code with its camera.",
      qrAlt: 'QR code to scan with your device',
      status: {
        opening: 'Preparing the code…',
        scan: 'Waiting for your device…',
        again: 'One more step. Scan this code too.',
        connecting: 'Device detected. Connecting…',
        confirm: 'Confirm on your iPhone, iPad, or Android.',
      },
      notices: {
        nothingHeard: 'This computer is not picking up any Bluetooth signal. Check that it is enabled.',
        phoneNotHeard: "Your device hasn't been detected. Bring it closer and enable its Bluetooth.",
        otherCode: 'Your device scanned another code. Scan this one.',
      },
      key: {
        title: 'Continue in the Windows window',
        opening: 'Opening the Windows window…',
        waiting: 'Waiting for your key…',
        step: (step: number, steps: number) => `Step ${step} of ${steps}`,
        closeWindow: 'Close the Windows window too.',
      },
      cancel: CANCEL,
      retry: 'Try again',
    },
    showPhrase: {
      title: 'Your recovery phrase',
      text: 'Never disclose your secret phrase. Anyone can take over your profile with it.',
      copy: COPY_PHRASE,
      saved: "I've saved my recovery phrase",
      submit: 'Create profile',
      busy: 'Creating your profile…',
      lost: "That recovery phrase can't be used any more. Choose the password again to create another one.",
    },
    restore: {
      title: 'Restore your profile',
      text: 'Paste or type your 24 words in order, separated by spaces.',
      phrase: 'Recovery phrase',
      password: 'Password for this device',
      submit: 'Restore',
      busy: 'Restoring…',
      notFinished: "The restore hasn't finished",
      recoveringTitle: 'Recovering your addresses',
      recoveringText:
        "We're searching Midnight for the vouchers and addresses that come from your recovery phrase. It can take a " +
        "while, so don't close the app.",
    },
    confirmPassword: 'Confirm password',
  },
  accounts: {
    // Another device of the profile signed this one out: the profile is gone from here (`signedOut.ts`).
    signedOut: 'Your session was closed from another device.',
    signedOutOk: 'Got it',
    title: 'Choose a profile',
    text: 'These are the profiles saved on this device. Each one opens with its own password.',
    name: (n: number): string => `Profile ${n}`,
    // `day`: "Nov 18, 2026" (`formatDay`).
    created: (day: string): string => `Created on ${day}`,
    recentlyUsed: 'Recently used',
    unreadable: "Can't be opened",
    // The "+" button of the list and the title of the screen it opens.
    newProfile: 'New profile',
    newProfileText: 'Choose the network this profile will use.',
    network: 'Network',
    networks: {
      local: { title: 'Local', text: 'A test network on this computer.' },
      preprod: { title: 'Preprod', text: "Midnight's test network." },
      mainnet: { title: 'Mainnet', text: "Midnight's main network." },
    },
    soon: 'Soon',
    // The local network cannot work on this computer (it is not set up here).
    notInstalled: 'Not installed',
    continue: 'Continue',
    backToAccounts: 'Back to my profiles',
    failed: "Couldn't switch profiles. Try again.",
    loadFailed: "Couldn't read the list of profiles.",
    retry: 'Try again',
  },
  seedReveal: {
    askTitle: 'See your recovery phrase',
    askText: 'Enter your password. First, make sure no one else can see the screen.',
    password: PASSWORD,
    empty: 'Enter your password.',
    cancel: CANCEL,
    show: 'Show',
    busy: 'Checking…',
    title: 'Your recovery phrase',
    hint:
      "Write it down on paper and keep it somewhere safe and offline. Don't share it with anyone: whoever has these 24 " +
      'words controls your profile.',
    copy: COPY_PHRASE,
    close: 'Close',
  },
  recovery: {
    intro: "This is what we've recovered from Midnight:",
    missingName: (what: string): string => `Missing ${what} name`,
    missingNameText: (what: string): string =>
      `We couldn't read the ${what}'s name. Enter it exactly as you chose it and we'll check that it matches.`,
    nameLabel: (what: string): string => `${what}`.replace(/^./, (c) => c.toUpperCase()) + ' name',
    later: 'You can also add the name later, in “Addresses”.',
    doneTitle: 'Restore complete',
    sentNote:
      'Profile restored. New mail will keep arriving. Your earlier history can be brought from a copy or from ' +
      'another device, in Settings.',
    continue: 'Continue',
    retry: 'Retry the restore',
    retrying: RETRYING,
    notCompleted: "The restore wasn't completed.",
    safe:
      "Your recovery phrase is already saved and encrypted on this device. Until the restore finishes, you can't use " +
      'the plan or the addresses.',
  },
  resume: {
    retrying: RETRYING,
    meanwhile: 'Meanwhile, you can keep using the app.',
  },
  password: {
    title: 'Change password',
    text: 'After that, unlock NightMail with the new password.',
    current: 'Current password',
    next: 'New password',
    repeat: 'Repeat the new password',
    cancel: CANCEL,
    submit: 'Change password',
    busy: 'Changing…',
    mismatch: "The passwords don't match.",
    typeCurrent: 'Enter your current password.',
    typeNext: 'Enter the new password.',
    repeatNext: 'Repeat the new password.',
    same: 'The new password is the same as the current one.',
    notChanged: "The password hasn't been changed.",
  },
  profileName: {
    label: 'Profile name',
    empty: 'Enter a name.',
    tooLong: (max: number): string => `Use ${max} characters at most.`,
  },
  deleteProfile: {
    trashLabel: (name: string): string => `Delete ${name} from this computer`,
    title: 'Delete profile from this computer',
    which: (name: string): string => `Profile: ${name}`,
    words: 'If you have neither the 24 words nor your passkey, you will lose this profile and all its information for good.',
    password: "This profile's password",
    empty: "Enter this profile's password.",
    cancel: CANCEL,
    submit: 'Delete profile',
    busy: 'Deleting…',
    inUse: 'This profile is open in another NightMail window. Close that window and try again.',
    sessionBusy:
      "The profile can't be deleted right now because an operation is in progress. Wait for it to finish and try again.",
    notFound: 'This profile is no longer on this computer.',
    deleted: (name: string): string => `Profile deleted: ${name}.`,
    cardTitle: 'Delete profile',
    cardText: 'Erases this profile from this computer. Before doing so, check that you have its 24 words or your passkey.',
    cardButton: 'Delete profile from this computer',
  },
} satisfies Messages['onboarding'];
