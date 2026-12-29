// Typed wrappers around `invoke`. Argument names are camelCase, as Tauri expects.
import { invoke } from '@tauri-apps/api/core';
import type { AccountView } from './bindings/AccountView.ts';
import type { AddressView } from './bindings/AddressView.ts';
import type { AppStatus } from './bindings/AppStatus.ts';
import type { BonoInfo } from './bindings/BonoInfo.ts';
import type { BridgesView } from './bindings/BridgesView.ts';
import type { CopiesView } from './bindings/CopiesView.ts';
import type { CopySize } from './bindings/CopySize.ts';
import type { DeleteOutcome } from './bindings/DeleteOutcome.ts';
import type { DevicesView } from './bindings/DevicesView.ts';
import type { FlagsInput } from './bindings/FlagsInput.ts';
import type { LinkInfo } from './bindings/LinkInfo.ts';
import type { KeyAlarmView } from './bindings/KeyAlarmView.ts';
import type { LostAddressView } from './bindings/LostAddressView.ts';
import type { MessageDetail } from './bindings/MessageDetail.ts';
import type { MessageQuery } from './bindings/MessageQuery.ts';
import type { MessageView } from './bindings/MessageView.ts';
import type { MidnightHealth } from './bindings/MidnightHealth.ts';
import type { NameCheck } from './bindings/NameCheck.ts';
import type { PairRole } from './bindings/PairRole.ts';
import type { PendingSlot } from './bindings/PendingSlot.ts';
import type { PlanView } from './bindings/PlanView.ts';
import type { PrivacyMode } from './bindings/PrivacyMode.ts';
import type { ProfileRestore } from './bindings/ProfileRestore.ts';
import type { RecoveryReport } from './bindings/RecoveryReport.ts';
import type { SeedDraft } from './bindings/SeedDraft.ts';
import type { SeedPhrase } from './bindings/SeedPhrase.ts';
import type { SentDetail } from './bindings/SentDetail.ts';
import type { SentQuery } from './bindings/SentQuery.ts';
import type { SentView } from './bindings/SentView.ts';
import type { ServerCopyView } from './bindings/ServerCopyView.ts';
import type { ServerHealth } from './bindings/ServerHealth.ts';
import type { SidecarStatus } from './bindings/SidecarStatus.ts';
import type { SlotId } from './bindings/SlotId.ts';
import type { SwitchOutcome } from './bindings/SwitchOutcome.ts';
import type { ThreadView } from './bindings/ThreadView.ts';
import type { TorView } from './bindings/TorView.ts';
import type { UploadStatus } from './bindings/UploadStatus.ts';
import type { WalletView } from './bindings/WalletView.ts';
import { currentLocale } from './i18n/locale.ts';
import type { PasskeyDevice } from './bindings/PasskeyDevice.ts';
import type { PasskeyDevices } from './bindings/PasskeyDevices.ts';

let opCounter = 0;
/** Increasing id of a long-running operation (picked by the UI; progress events carry it). */
export const nextOp = (): number => ++opCounter;

export const api = {
  sidecarStatus: () => invoke<SidecarStatus>('sidecar_status'),
  sidecarPing: () => invoke<MidnightHealth>('sidecar_ping'),
  serverPing: () => invoke<ServerHealth>('server_ping'),
  appStatus: () => invoke<AppStatus>('app_status'),
  // Where Tor is (changes also arrive as the `tor` event).
  torStatus: () => invoke<TorView>('tor_status'),
  // "Conectar sin Tor esta vez", after its warning: the open profile only, until Tor is ready (`false`: Tor got ready
  // meanwhile, nothing changes). The new state arrives as the `tor` event.
  // The core asks once more with a system dialog outside the window (`native_confirm.rs`), in the UI's language.
  connectWithoutTor: () => invoke<boolean>('connect_without_tor', { lang: currentLocale() }),
  // Tor bridges for the whole app (Settings): the saved lines, and saving a pasted text (all or nothing).
  getTorBridges: () => invoke<BridgesView>('get_tor_bridges'),
  setTorBridges: (text: string) => invoke<BridgesView>('set_tor_bridges', { text }),
  // "Reintentar ahora" while Tor's last attempt failed: the next one starts now (`false`: Tor is not failed any more,
  // nothing changes). The new state arrives as the `tor` event.
  torRetry: () => invoke<boolean>('tor_retry'),
  // Creating a profile: the password is checked first (also while it is typed, `passwordCheck.ts`), then the words are made (kept only in the core's memory), and
  // saving them takes that password.
  checkNewPassword: (password: string, name?: string) => invoke<void>('check_new_password', { password, name }),
  draftSeed: () => invoke<SeedDraft>('draft_seed'),
  createSeed: (draft: number, password: string, name: string) => invoke<void>('create_seed', { draft, password, name }),
  // The profile whose words come from a passkey on the phone or on a security key: asking for it leaves a draft, saved
  // like the words of a new profile (`createSeed`) or as a restore (`restoreDraft`). They end when the device does.
  passkeyAvailable: () => invoke<PasskeyDevices>('passkey_available'),
  passkeyCreate: (name: string, device: PasskeyDevice) => invoke<number>('passkey_create', { name, device }),
  passkeyRead: (device: PasskeyDevice) => invoke<number>('passkey_read', { device }),
  passkeyCancel: () => invoke<void>('passkey_cancel'),
  restoreDraft: (draft: number, password: string, name: string) => invoke<void>('restore_draft', { draft, password, name }),
  discardSeedDraft: (draft: number) => invoke<void>('discard_seed_draft', { draft }),
  unlock: (password: string) => invoke<void>('unlock', { password }),
  lock: () => invoke<void>('lock'),
  restoreSeed: (phrase: string, password: string, name: string) => invoke<void>('restore_seed', { phrase, password, name }),
  recover: (op: number) => invoke<RecoveryReport>('recover', { op }),
  revealSeed: (password: string) => invoke<SeedPhrase>('reveal_seed', { password }),
  changePassword: (current: string, next: string) => invoke<void>('change_password', { current, new: next }),
  getPlan: () => invoke<PlanView>('get_plan'),
  getFreePlan: (op: number) => invoke<BonoInfo>('get_free_plan', { op }),
  payFiat: (op: number) => invoke<BonoInfo>('pay_fiat', { op }),
  getPrice: () => invoke<string>('get_price'),
  payShielded: (amount: string, op: number) => invoke<BonoInfo>('pay_shielded', { amount, op }),
  walletInfo: (op: number) => invoke<WalletView>('wallet_info', { op }),
  faucet: (op: number) => invoke<void>('faucet', { op }),
  listAddresses: () => invoke<AddressView[]>('list_addresses'),
  checkName: (name: string) => invoke<NameCheck>('check_name', { name }),
  createMailbox: (name: string, op: number) => invoke<AddressView>('create_mailbox', { name, op }),
  createAlias: (op: number) => invoke<AddressView>('create_alias', { op }),
  provideName: (slot: SlotId, name: string, op: number) => invoke<AddressView>('provide_name', { slot, name, op }),
  // Irreversible local mark (no chain involved): the address stops being listed and its mail is hidden. `addrKey` in hex.
  abandonAddress: (addrKey: string) => invoke<void>('abandon_address', { addrKey, lang: currentLocale() }),
  listMessages: (query: MessageQuery) => invoke<MessageView[]>('list_messages', { query }),
  getMessage: (id: number) => invoke<MessageDetail>('get_message', { id }),
  setFlags: (id: number, flags: FlagsInput) => invoke<void>('set_flags', { id, flags }),
  // The same flags on several messages, all or none (list selection; the core caps it at one whole list).
  setFlagsMany: (ids: number[], flags: FlagsInput) => invoke<void>('set_flags_many', { ids, flags }),
  syncNow: () => invoke<void>('sync_now'),
  // Sending to NightMail addresses and "Enviados". `send_mail` fails (`SendError`) only when nothing was stored or sent;
  // once stored, a refused delivery is the message's state (`failed`), to retry with `retrySent`.
  // `to`: 1-10 addresses in the order written; a refusal about one of them is a `RecipientError` (which and why).
  sendMail: (fromAddrKey: string, to: string[], subject: string, body: string, replyTo: number | null, op: number) =>
    invoke<SentView>('send_mail', { fromAddrKey, to, subject, body, replyTo, op }),
  retrySent: (id: number) => invoke<SentView>('retry_sent', { id }),
  listSent: (query: SentQuery) => invoke<SentView[]>('list_sent', { query }),
  getSent: (id: number) => invoke<SentDetail>('get_sent', { id }),
  // The conversation of a received message: its received messages (not deleted) and the ones we sent in it.
  getThread: (id: number) => invoke<ThreadView>('get_thread', { id }),
  deleteSent: (id: number) => invoke<void>('delete_sent', { id }),
  // From one of our addresses (`addrKey` in hex) or, with `null`, from all.
  countSent: (addrKey: string | null) => invoke<number>('count_sent', { addrKey }),
  // The open profile's privacy mode («Privado» or «Máxima privacidad»), kept in its store. Switching draws what waits
  // to go up again under the new numbers; nothing is sent because of the switch.
  getPrivacyMode: () => invoke<PrivacyMode>('get_privacy_mode'),
  setPrivacyMode: (mode: PrivacyMode) => invoke<void>('set_privacy_mode', { mode }),
  // Experimental, off unless turned on: the fake writes of the cover traffic.
  getCoverWrites: () => invoke<boolean>('get_cover_writes'),
  setCoverWrites: (on: boolean) => invoke<void>('set_cover_writes', { on }),
  // Copies of the history. The jobs run in the core, one at a time: these only start them, and
  // `getCopies` says how they go. `exportCopy` and `importCopy` open the system's own file dialog: `false` if the user
  // closed it, and the path never comes here.
  getCopies: () => invoke<CopiesView>('get_copies'),
  dismissCopyReminder: () => invoke<void>('dismiss_copy_reminder'),
  // Reads the whole history: only when a copy is about to be made.
  copySize: () => invoke<CopySize>('copy_size'),
  exportCopy: (attachments: boolean) => invoke<boolean>('export_copy', { attachments, lang: currentLocale() }),
  importCopy: () => invoke<boolean>('import_copy', { lang: currentLocale() }),
  // Asks the server, so only when the user does.
  getServerCopy: () => invoke<ServerCopyView>('get_server_copy'),
  uploadCopy: (attachments: boolean) => invoke<void>('upload_copy', { attachments }),
  forgetCopyUpload: () => invoke<void>('forget_copy_upload'),
  downloadCopy: () => invoke<void>('download_copy'),
  // Asked once more by the system's own dialog (`declined` if the user says no there).
  deleteServerCopy: (upload: string) => invoke<void>('delete_server_copy', { upload, lang: currentLocale() }),
  cancelCopy: () => invoke<void>('cancel_copy'),
  // The profile's devices and the pairing of two of them.
  getDevices: () => invoke<DevicesView>('get_devices'),
  setDeviceName: (name: string) => invoke<void>('set_device_name', { name }),
  // «Cerrar sesión» of another device, or of all the others: each removes the profile from its computer on hearing it.
  // Signing other devices out asks for this profile's password (checked as unlocking does) and then once more with
  // the system's own dialog (`declined` if the user says no there).
  forgetDevice: (id: string, password: string) => invoke<void>('forget_device', { id, password, lang: currentLocale() }),
  forgetOtherDevices: (password: string) => invoke<void>('forget_other_devices', { password, lang: currentLocale() }),
  startPairing: (role: PairRole) => invoke<void>('start_pairing', { role }),
  // Asked once more by the system's own dialog; what is confirmed is the code shown when it was asked.
  confirmPairing: () => invoke<void>('confirm_pairing', { lang: currentLocale() }),
  cancelPairing: () => invoke<void>('cancel_pairing'),
  // «Subir todo ahora»: each address uploads what it has waiting at its own moment of the next minute (refused while
  // locked, nothing new while one runs). Both answer what is still waiting and the run under way.
  uploadAll: () => invoke<UploadStatus>('upload_all'),
  uploadStatus: () => invoke<UploadStatus>('upload_status'),
  // Whether the open profile was restored with its 24 words (its sent mail from other devices is not here), and whether
  // its mailboxes are still being fetched for the first time after it.
  profileRestored: () => invoke<ProfileRestore>('profile_restored'),
  // Actions after an error.
  retryStale: () => invoke<void>('retry_stale'),
  listPendingSlots: () => invoke<PendingSlot[]>('list_pending_slots'),
  // Sent messages that failed while they waited for their turn, until the notice is seen or closed (`QueueFailedNotice`).
  listQueueFailures: () => invoke<number[]>('list_queue_failures'),
  // Whether the operator sends the mail to the recipients' mailboxes for now (`DetourNotice`).
  mailDetoured: () => invoke<boolean>('mail_detoured'),
  dismissQueueFailures: (ids: number[]) => invoke<void>('dismiss_queue_failures', { ids }),
  listLostAddresses: () => invoke<LostAddressView[]>('list_lost_addresses'),
  dismissLostAddresses: (ids: number[]) => invoke<void>('dismiss_lost_addresses', { ids }),
  listKeyAlarms: () => invoke<KeyAlarmView[]>('list_key_alarms'),
  dismissKeyAlarms: (ids: number[]) => invoke<void>('dismiss_key_alarms', { ids }),
  resumePausedSlot: (slot: SlotId, op: number) => invoke<AddressView>('resume_paused_slot', { slot, op }),
  abandonSlot: (slot: SlotId) => invoke<void>('abandon_slot', { slot }),
  forgetPendingBono: (n: number, k: number) => invoke<void>('forget_pending_bono', { n, k }),
  resumeNow: () => invoke<void>('resume_now'),
  inspectLink: (url: string) => invoke<LinkInfo>('inspect_link', { url }),
  openLink: (url: string) => invoke<void>('open_link', { url }),
  // Windows taskbar badge (`badge.ts`). No effect outside Windows. Returns whether the padlock was kept
  // (with no session in the core it sets it itself, whatever the UI asks for).
  setTaskbarBadge: (unread: number, locked: boolean, showCount: boolean) =>
    invoke<boolean>('set_taskbar_badge', { unread, locked, showCount }),
  // New-mail sound played by the system, outside the webview (`chime.ts`). `false` outside Windows.
  playChime: () => invoke<boolean>('play_chime'),
  // Windows: the system copies the recovery phrase, out of the clipboard history (Win+V) and the cloud clipboard, and
  // wipes it 30 seconds later or when the app closes, only if it is still there (`pieces.ts` `secretCopy`). Whether it
  // was copied. Outside Windows the UI copies and wipes it. Any other copy cancels the wipe.
  copySecret: (text: string) => invoke<boolean>('copy_secret', { text }),
  // Keeping the window out of screenshots (Settings, on by default): the value in force.
  getCaptureProtection: () => invoke<boolean>('get_capture_protection'),
  setCaptureProtection: (on: boolean) => invoke<boolean>('set_capture_protection', { on }),
  cancelClipboardWipe: () => invoke<void>('cancel_clipboard_wipe'),
  // Accounts on this device (`accounts.ts`). They answer without a core too (account open in another window).
  // Switching or creating opens that account in this same window, only with the session locked.
  listAccounts: () => invoke<AccountView[]>('list_accounts'),
  switchAccount: (id: string) => invoke<SwitchOutcome>('switch_account', { id }),
  /** `network`: the one chosen on "Nuevo perfil", saved with the new profile for good. */
  newAccount: (network: NonNullable<AccountView['network']>) => invoke<SwitchOutcome>('new_account', { network }),
  // The open account's name, when creating or restoring it or from Settings (session open). Empty: the automatic name,
  // keeping its number. Answers the account as listed now.
  setAccountName: (name: string) => invoke<AccountView>('set_account_name', { name }),
  // Deletes a profile's files on this computer (nothing on the chain), after checking its password as unlocking does.
  // `switched`: it was the open one and another one is open now (the profile list in front, or the welcome screen if
  // none is left), or, with an `error`, it could not be deleted after closing it and it is open again.
  deleteAccount: (id: string, password: string) => invoke<DeleteOutcome>('delete_account', { id, password }),
  // Another device signed this one out (`signedOut`): the open profile is removed from this computer, as above,
  // without its password. Refused unless the core heard it.
  leaveSignedOut: () => invoke<DeleteOutcome>('leave_signed_out'),
  // Once, when a profile opens: the open profile was just deleted and the profile list goes in front.
  takeShowAccounts: () => invoke<boolean>('take_show_accounts'),
  /** The networks a profile can work on here ("Nuevo perfil" shows the others off). */
  availableNetworks: () => invoke<NonNullable<AccountView['network']>[]>('available_networks'),
  /** Close now, during the wallet operation that postponed the exit (`exitDeferred`, `screens/ExitDialog.tsx`). */
  confirmExit: () => invoke<void>('confirm_exit'),
  /** «Enviar ahora y cerrar»: sends now what has not gone out yet (`exitDeferred` with `sending`) and the app closes
   *  once it has gone. */
  sendNowAndExit: () => invoke<void>('send_now_and_exit'),
  // Windows: the window's own bar (`WindowBar.tsx`). `closeWindow` asks to close, as the system's button would: the
  // exit may still be postponed or asked about (`exitDeferred`).
  minimizeWindow: () => invoke<void>('minimize_window'),
  toggleMaximizeWindow: () => invoke<void>('toggle_maximize_window'),
  closeWindow: () => invoke<void>('close_window'),
  dragWindow: () => invoke<void>('drag_window'),
  windowMaximized: () => invoke<boolean>('window_maximized'),
};
