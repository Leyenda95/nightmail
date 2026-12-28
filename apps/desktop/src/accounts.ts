// The accounts on this device, as the "Elige un perfil" list shows them (the screens call them "perfiles"). Pure functions: the screen is
// `screens/Accounts.tsx` and the core keeps the list (`list_accounts`). Nothing personal is shown: no name, no address,
// only "Perfil N", its creation day, its network when it is not the local one and which one is open.
// Exception: the name the user wrote for the profile (`AccountView.name`) replaces "Perfil N" (see `profileName`).
import type { AccountView } from './bindings/AccountView.ts';
import type { AppStatus } from './bindings/AppStatus.ts';
import { describeError } from './errors.ts';
import { formatDay } from './format.ts';
import { t } from './i18n/index.ts';
import { errorCode } from './pending.ts';

/** One row of the list. */
export interface AccountRow {
  id: string;
  /** "Perfil 2". */
  name: string;
  /** "Creado el 18 nov 2026", or `null` if the device does not know the day. */
  created: string | null;
  /** The account this window opened. */
  current: boolean;
  /** The account entered most recently (unlocked, created or restored): marked "Usado recientemente". Merely choosing
   *  or opening an account does not move it. */
  recent: boolean;
  /** The profile's network ("Preprod"), or `null` for the local one: the list looks as before for those. */
  network: string | null;
  /** Its saved network cannot be read (the core says `null`, never for a missing file): it never opens, and the list
   *  says so ("No se puede abrir") instead of looking like a local profile. */
  unreadable: boolean;
}

export function accountRows(list: readonly AccountView[]): AccountRow[] {
  const s = t().onboarding.accounts;
  return list.map((a) => ({
    id: a.id,
    name: profileName(a),
    created: a.createdAt === null ? null : s.created(formatDay(a.createdAt)),
    current: a.current,
    recent: a.recent,
    network: networkTag(a.network),
    unreadable: a.network === null,
  }));
}

/** The tag a profile's network gets in the list: none for the local one (it looks as before) nor for one the core
 *  cannot read (that one gets "No se puede abrir" instead, `AccountRow.unreadable`). Exhaustive: a new network in the
 *  core does not compile until it is decided here. */
function networkTag(network: AccountView['network']): string | null {
  switch (network) {
    case 'undeployed':
      return null;
    case 'preprod':
      return t().onboarding.accounts.networks.preprod.title;
    case null:
      return null;
    default: {
      // Unreachable while every network has its case: a new one makes this assignment fail to compile.
      const unknown: never = network;
      return unknown;
    }
  }
}

/** The name shown for a profile: the one the user wrote, always as written, or else the automatic one with its fixed
 *  number in the language of the moment ("Perfil 4", "Profile 4"). The core keeps that number (`account-number`), so
 *  it does not change when another profile is removed. */
export function profileName(a: Pick<AccountView, 'name' | 'autoNumber'>): string {
  return a.name ?? t().onboarding.accounts.name(a.autoNumber);
}

/** What the name field in Settings shows: what the user typed (`null`: nothing yet) or else the name shown now, so an
 *  untouched automatic name follows the language. Saving it as it is keeps it automatic: the core reads "Perfil N" and
 *  "Profile N" as the automatic name with that number. */
export function profileNameDraft(own: Pick<AccountView, 'name' | 'autoNumber'>, typed: string | null): string {
  return typed ?? profileName(own);
}

/** Whether there is any account to go back to apart from the open one ("Volver a mis perfiles" on the front screen of a
 *  new account). */
export function hasOtherAccounts(list: readonly AccountView[] | null): boolean {
  return list !== null && list.some((a) => !a.current);
}

/** Whether creating or restoring starts by asking the network (the "Nuevo perfil" step): only on account 1 of a first
 *  run, still empty and with no network saved, so creating a profile always asks for it. A profile with a seed, or
 *  with its network already saved, never does. */
export function asksNetwork(status: Pick<AppStatus, 'hasSeed' | 'networkChosen'>): boolean {
  return !status.hasSeed && !status.networkChosen;
}

/** The networks offered on "Nuevo perfil". The chosen one is sent to the core (`new_account`), which saves it with the
 *  profile for good. Mainnet is shown but cannot be chosen yet ("Pronto"): the core does not know it. */
export type Network = 'local' | 'preprod' | 'mainnet';

/** A network as the core names it (`protocol::Network`). */
export type CoreNetwork = NonNullable<AccountView['network']>;

/** The network as the core names it, or `null` if the core does not know it yet (Mainnet). */
export function coreNetwork(network: Network): CoreNetwork | null {
  switch (network) {
    case 'local':
      return 'undeployed';
    case 'preprod':
      return 'preprod';
    case 'mainnet':
      return null;
  }
}

export interface NetworkChoice {
  value: Network;
  title: string;
  text: string;
  /** `false`: shown disabled, with `unavailable` as its tag. */
  available: boolean;
  /** Why it cannot be chosen, as its tag: "Pronto" (the core does not know it yet) or "No instalada" (it cannot work
   *  on this computer, `available_networks`). `null` when it can be chosen. */
  unavailable: string | null;
}

/** The networks offered on "Nuevo perfil", in order. `here`: those the core says can work on this computer
 *  (`available_networks`), or `null` while it has not answered (then every network it knows counts). */
export function networkChoices(here: readonly CoreNetwork[] | null = null): NetworkChoice[] {
  const s = t().onboarding.accounts;
  return (['local', 'preprod', 'mainnet'] as const).map((value) => {
    const core = coreNetwork(value);
    const unavailable = core === null ? s.soon : here !== null && !here.includes(core) ? s.notInstalled : null;
    return { value, ...s.networks[value], available: unavailable === null, unavailable };
  });
}

/** The network checked on "Nuevo perfil": `picked` if it can be chosen, or else the first one that can (Local on a
 *  computer with its local network, Preprod on one without). */
export function checkedNetwork(choices: readonly NetworkChoice[], picked: Network | null): Network {
  const available = choices.filter((c) => c.available);
  return available.find((c) => c.value === picked)?.value ?? available[0]?.value ?? 'local';
}

/** Longest name, in characters, the same as the core's (`MAX_NAME_CHARS` in `accounts.rs`). */
export const MAX_ACCOUNT_NAME = 40;

/** Characters that show nothing or reorder the text (zero-width ones, direction marks, soft hyphen, BOM), as the core's
 *  `is_invisible`. */
const INVISIBLE = /[\u00AD\u061C\u180E\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/g;
/** Control characters: they become a space, as in the core. */
const CONTROL = /\p{Cc}/gu;

/** The name as the core will store it (`clean_name` in `accounts.rs`): invisible characters removed, control characters
 *  and runs of spaces made one space, ends trimmed. Empty: the default name. */
export function cleanAccountName(text: string): string {
  return text.replace(INVISIBLE, '').replace(CONTROL, ' ').split(/\s+/u).filter(Boolean).join(' ');
}

/** Accessible name of the trash can in a profile's box ("Eliminar Perfil 2 de este ordenador"). */
export function deleteProfileLabel(name: string): string {
  return t().onboarding.deleteProfile.trashLabel(name);
}

/** Own text for the errors of deleting a profile (`useAction`'s `explain`), or `null`: the general one. A wrong password
 *  goes to the field (`deleteFieldError`). */
export function deleteProfileError(code: string | null): string | null {
  const s = t().onboarding.deleteProfile;
  switch (code) {
    case 'profileInUse':
      return s.inUse;
    case 'sessionBusy':
      return s.sessionBusy;
    case 'notFound':
      return s.notFound;
    default:
      return null;
  }
}

/** Why deleting the open profile failed after closing it (it opened again): its own text, or the general one. */
export function deleteFailureText(e: unknown): string {
  return deleteProfileError(errorCode(e)) ?? describeError(e);
}

/** The password field's error: empty when sending, or the core said it is wrong. Anything else goes apart. */
export function deleteFieldError(empty: boolean, code: string | null, error: string | null): string | null {
  if (empty) return t().onboarding.deleteProfile.empty;
  return code === 'wrongPassword' ? error : null;
}

/** Nothing left of the name once cleaned (empty, or only spaces): a profile needs one. */
export function accountNameEmpty(text: string): boolean {
  return cleanAccountName(text) === '';
}

/** Whether the name is too long to be accepted (counted in characters, as the core does, not UTF-16 units). */
export function accountNameTooLong(text: string): boolean {
  return [...cleanAccountName(text)].length > MAX_ACCOUNT_NAME;
}
