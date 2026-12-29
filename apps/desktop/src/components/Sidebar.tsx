// Sidebar of the main view, in two panes over the same background (styles/glass.css). The rail, a narrow column of
// icons: the sections of the app (mail, "Direcciones", "Plan y cartera") and, at its foot, "Estado del servicio",
// "Ajustes" and "Bloquear". And the menu of the mail: "Nuevo mensaje", the open profile's name, the
// inbox, the archive, "Enviados", your addresses as an inbox filter and, at the foot, the quota. It is only there
// in the mail (`isMail`); it stays mounted, so what it has read is there on returning. In Settings its place is taken by
// the menu of its sections; the other pages have none.
import { useEffect, useId, useState } from 'react';
// The app version is that of its Tauri package: a single place.
import { version } from '../../src-tauri/tauri.conf.json';
import { profileName } from '../accounts.ts';
import { copyAddressLabel, pendingTag, type PendingCount } from '../addresses.ts';
import { api } from '../api.ts';
import type { AccountView } from '../bindings/AccountView.ts';
import type { AddressView } from '../bindings/AddressView.ts';
import { NEW_MESSAGE_ID } from '../compose.ts';
import type { PlanView } from '../bindings/PlanView.ts';
import type { TorView } from '../bindings/TorView.ts';
import { t } from '../i18n/index.ts';
import type { Unread } from '../inbox.ts';
import { isMail, SECTIONS, type Nav, type NavAction, type Section, type View } from '../nav.ts';
import { BADGE_JUMP, badgeJumps } from '../newMail.ts';
import { classes } from '../pieces.ts';
import { ServiceStatus } from '../screens/ServiceStatus.tsx';
import { planName, quotaPercent, sideAddress, unreadBadge, type StatusLineView } from '../sidebar.ts';
import { CopyIconButton } from './Copiable.tsx';
import { Icon, type IconName } from './Icon.tsx';
import { LogoSymbol } from './Logo.tsx';
import { Luz } from './Luz.tsx';
import { Tag } from './Tag.tsx';

interface Props {
  nav: Pick<Nav, 'view' | 'addrKey' | 'section'>;
  addresses: AddressView[];
  /** Unread in the inbox: the number on "Bandeja de entrada" and, on each address, its light and number. */
  unread: Unread;
  /** Changes when the quota must be re-read (plan bought, address created, sync). */
  planKey: number;
  /** Changes when the open profile's name must be re-read (renamed in Settings). */
  profileKey: number;
  onNav: (action: NavAction) => void;
  /** The rail's mail: the inbox or the message being written (`Main`). */
  onMail: () => void;
  /** "Nuevo mensaje": opens the form (or the one already being written). */
  onCompose: () => void;
  /** "Bloquear": lock and show the account list. */
  onLock: () => void;
  locking: boolean;
  /** Half-done addresses: the "N en proceso" or "N detenidas" label under the addresses, and the dot of "Direcciones". */
  pending: PendingCount;
  /** The same sync as the list's "Sincronizar ahora" (`useMessages`). */
  syncing: boolean;
  /** Its icon turns together with the list's (`useSpin` in `Main.tsx`). */
  spinning: boolean;
  onSync: () => void;
  /** The inbox badge jumps once with each arrival of new mail (`badgeBump`, `newMail.ts`); `null`: nothing arrived yet. */
  bump: number | null;
  /** The NightMail server line with its deadline (`useServerLine`): the same one that decides the mail notice. */
  serverNow: StatusLineView;
  /** Where Tor is, for the open profile (`useCoreEvents`): the status panel shows it. */
  tor: TorView | null;
  /** Tor has gone `TOR_SLOW_MS` without connecting (`useTorNotice`): the summary says so, like the notice. */
  torSlow: boolean;
}

/** `aria-current` of the menu: only on what is in view (with an address chosen, it carries the mark). */
const current = (on: boolean) => (on ? ('page' as const) : undefined);

/** How many are unread (nothing if none). The number is visible; "sin leer" only for the screen reader. */
function UnreadNum({ n }: { n: number }) {
  if (n <= 0) return null;
  return (
    <span className="nm-nav__num">
      {n}
      <span className="sr-only">{t().screensMail.sidebar.unreadAfter}</span>
    </span>
  );
}

/** "Bandeja de entrada": the navigation button, "Actualizar" and the badge with the unread count. They are two
 *  sibling buttons (never one inside the other); "Actualizar" and the badge sit over the right end of the
 *  row. The badge is not announced: its data goes in the button's name (`sr-only`). While syncing it is not disabled
 *  (focus would be lost): `aria-busy` and the `syncNow` guard. With each arrival of new mail (`bump` changes) the
 *  badge mounts anew and jumps once (app.css, "MOTION"); when its animation ends that arrival counts as played
 *  (`badgeJumps`), so the badge coming back later does not jump again. */
function InboxRow({ unread, on, syncing, spinning, bump, onGo, onSync }: { unread: number; on: boolean; syncing: boolean; spinning: boolean; bump: number | null; onGo: () => void; onSync: () => void }) {
  const [played, setPlayed] = useState<number | null>(null);
  const jumps = badgeJumps(bump, played);
  return (
    <li className={classes('nm-fila', unread > 0 && 'nm-fila--num')}>
      <button type="button" className="nm-nav__item nm-fila__ir" aria-current={current(on)} onClick={onGo}>
        <Icon name="inbox" className="nm-ic" />
        <span className="nm-fila__txt">{t().mail.inbox.title}</span>
        {unread > 0 && <span className="sr-only">{t().screensMail.sidebar.unreadSr(unread)}</span>}
      </button>
      <span className="nm-fila__fin">
        <button
          type="button"
          className="nm-fila__act"
          title={t().screensMail.sidebar.refreshInbox}
          aria-label={t().screensMail.sidebar.refreshInbox}
          aria-busy={syncing || undefined}
          onClick={onSync}
        >
          <Icon name="arrows-rotate" className={classes('nm-ic', spinning && 'nm-fila__gira')} />
        </button>
        {unread > 0 && (
          <span
            key={bump ?? 'quieto'}
            className={classes('nm-fila__num', jumps && 'nm-fila__num--llega')}
            aria-hidden="true"
            onAnimationEnd={(e) => {
              if (e.animationName === BADGE_JUMP) setPlayed(bump);
            }}
          >
            {unreadBadge(unread)}
          </span>
        )}
      </span>
    </li>
  );
}

function MenuItem({ icon, label, on, onClick }: { icon: IconName; label: string; on: boolean; onClick: () => void }) {
  return (
    <li>
      <button type="button" className="nm-nav__item" aria-current={current(on)} onClick={onClick}>
        <Icon name={icon} className="nm-ic" />
        <span className="nm-nav__txt">{label}</span>
      </button>
    </li>
  );
}

function Folders({ nav, unread, go, syncing, spinning, bump, onSync }: { nav: Props['nav']; unread: number; go: (view: View) => void; syncing: boolean; spinning: boolean; bump: number | null; onSync: () => void }) {
  return (
    <ul className="nm-nav">
      <InboxRow unread={unread} on={nav.view === 'bandeja' && nav.addrKey === null} syncing={syncing} spinning={spinning} bump={bump} onGo={() => go('bandeja')} onSync={onSync} />
      {/* The archive: no counter; it is not filtered by address. */}
      <MenuItem icon="archive-box" label={t().mail.inbox.archiveTitle} on={nav.view === 'archivo'} onClick={() => go('archivo')} />
      {/* What was sent from this device: no counter, not filtered by address. */}
      <MenuItem icon="arrow-right" label={t().screensMail.sidebar.sent} on={nav.view === 'enviados'} onClick={() => go('enviados')} />
    </ul>
  );
}

function Addresses({ nav, addresses, unread, pending, onNav }: Pick<Props, 'nav' | 'addresses' | 'unread' | 'pending' | 'onNav'>) {
  const tag = pendingTag(pending);
  return (
    <>
      <div className="nm-side__cabecera">
        <h2 className="nm-side__titulo">{t().screensMail.sidebar.yourAddresses}</h2>
        {/* Creating an address lives here and on the "Direcciones" page: focus goes to the mailbox name. */}
        <button type="button" className="nm-side__mas" title={t().screensMail.sidebar.newAddress} aria-label={t().screensMail.sidebar.newAddress} onClick={() => onNav({ type: 'new' })}>
          <Icon name="plus" className="nm-ic" />
        </button>
      </div>
      {addresses.length > 0 && (
        <ul className="nm-nav">
          {addresses.map((a, i) => {
            const shown = sideAddress(a);
            const fresh = unread.byAddr[a.addrKey] ?? 0;
            const on = nav.view === 'bandeja' && nav.addrKey === a.addrKey;
            return (
              <li key={a.addrKey} className="nm-dir-fila">
                <button
                  type="button"
                  className={classes('nm-dir', !shown.named && 'nm-dir--sin-nombre')}
                  aria-current={on ? 'true' : undefined}
                  title={shown.title || undefined}
                  onClick={() => onNav({ type: 'filter', addrKey: a.addrKey })}
                >
                  {/* Light on = new mail; each address beats at its own rhythm. */}
                  <Luz mode={fresh > 0 ? 'late' : 'apagada'} rhythm={i} />
                  <span className="nm-dir__txt">{shown.text}</span>
                  <UnreadNum n={fresh} />
                </button>
                {/* Its copy icon: a sibling of the row's button (never inside it), so copying does not filter the inbox.
                    It shows while the mouse is over the row or focus is inside it (app.css, `nm-dir-fila`). */}
                {shown.named && (
                  <span className="nm-fila__fin">
                    <CopyIconButton text={a.display} label={copyAddressLabel(a.display)} className="nm-fila__act" />
                  </span>
                )}
              </li>
            );
          })}
        </ul>
      )}
      {/* "N en proceso" or "N detenidas": the half-done ones are on the "Direcciones" page. */}
      {tag && (
        <button type="button" className="nm-side__pendientes" onClick={() => onNav({ type: 'go', view: 'direcciones' })}>
          <Tag tone="atencion">{tag}</Tag>
        </button>
      )}
      {addresses.length === 0 && <p className="nm-side__nota">{t().mail.noAddresses}</p>}
    </>
  );
}

function QuotaBar({ label, q }: { label: string; q: { used: number; limit: number } }) {
  return (
    <span className="nm-cupo__dato">
      <span className="nm-cupo__etiqueta">
        {label}{' '}
        <b>
          {q.used}/{q.limit}
        </b>
      </span>
      <span className="meter-bar">
        <span className="meter-bar-thumb" style={{ inlineSize: `${quotaPercent(q)}%` }} />
      </span>
    </span>
  );
}

/** The quota leads to "Plan y cartera". While it has not arrived (or if it fails) it is not shown: the plan page explains it. */
function Quota({ planKey, onClick }: { planKey: number; onClick: () => void }) {
  const [plan, setPlan] = useState<PlanView | null>(null);
  useEffect(() => {
    let cancelled = false;
    api.getPlan().then(
      (p) => !cancelled && setPlan(p),
      () => !cancelled && setPlan(null),
    );
    return () => {
      cancelled = true;
    };
  }, [planKey]);
  if (!plan) return null;
  const name = planName(plan);
  return (
    <button type="button" className="nm-cupo" onClick={onClick}>
      <span className="nm-cupo__plan">
        {name ?? t().screensMail.sidebar.noPlan}
        <Icon name="chevron-right" className="nm-ic" />
      </span>
      {name === null ? (
        <span className="nm-cupo__dato nm-cupo__dato--ancho">{t().screensMail.sidebar.choosePlan}</span>
      ) : (
        <>
          <QuotaBar label={t().screensMail.sidebar.mailboxes} q={plan.mailboxes} />
          <QuotaBar label={t().screensMail.sidebar.aliases} q={plan.aliases} />
        </>
      )}
    </button>
  );
}

/** The open profile's account, as the core lists it (`null` until it is read or if it cannot be). */
function useOwnAccount(profileKey: number): AccountView | null {
  const [own, setOwn] = useState<AccountView | null>(null);
  useEffect(() => {
    let cancelled = false;
    api.listAccounts().then(
      (list) => !cancelled && setOwn(list.find((a) => a.current) ?? null),
      () => {},
    );
    return () => {
      cancelled = true;
    };
  }, [profileKey]);
  return own;
}

/** The open profile's name. Without one to show (the list could not be read), the app's own. */
function Profile({ profileKey }: { profileKey: number }) {
  const own = useOwnAccount(profileKey);
  const name = own === null ? 'NightMail' : profileName(own);
  return (
    <p className="nm-perfil" title={name}>
      <span className="nm-nav__txt">
        <span className="sr-only">{t().screensMail.sidebar.profile}</span>
        {name}
      </span>
    </p>
  );
}

interface RailButtonProps {
  icon: IconName;
  /** Its name: what the screen reader says and what is shown on hover, with any state it carries. */
  label: string;
  /** The section in view. */
  on?: boolean;
  /** Its page is marked in the menu beside it (the mail): it is the section, not the page. */
  hasMenu?: boolean;
  /** A dot on the corner of the icon: unread mail. */
  unread?: boolean;
  /** The same, in the warning colour: something waits for the user. */
  attention?: boolean;
  busy?: boolean;
  onClick: () => void;
}

/** A button of the rail: only its icon is seen. What its dot says is always in its name too. */
function RailButton({ icon, label, on, hasMenu, unread, attention, busy, onClick }: RailButtonProps) {
  return (
    <li>
      <button
        type="button"
        className="nm-carril__boton"
        title={label}
        aria-label={label}
        aria-current={on ? (hasMenu ? 'true' : 'page') : undefined}
        aria-busy={busy || undefined}
        onClick={onClick}
      >
        <Icon name={icon} size={20} className="nm-ic nm-ic--lg" />
        {(unread || attention) && <span className={classes('nm-carril__punto', attention && 'nm-carril__punto--atencion')} aria-hidden="true" />}
      </button>
    </li>
  );
}

type RailProps = Pick<Props, 'nav' | 'unread' | 'pending' | 'onLock' | 'locking' | 'serverNow' | 'tor' | 'torSlow'> & { go: (view: View) => void; onMail: () => void };

function Rail({ nav, unread, pending, go, onMail, onLock, locking, serverNow, tor, torSlow }: RailProps) {
  const words = t().screensMail.sidebar;
  const screens = t().screensMail.screens;
  const tag = pendingTag(pending);
  return (
    <nav className="nm-carril" aria-label={words.sectionsLabel}>
      <div className="nm-carril__marca">
        <span className="nm-carril__ficha">
          <LogoSymbol size={25} light />
        </span>
      </div>
      <ul className="nm-carril__grupo nm-carril__grupo--arriba">
        <RailButton
          icon="inbox"
          label={unread.total > 0 ? words.mail + words.unreadSr(unread.total) : words.mail}
          on={isMail(nav.view)}
          hasMenu
          unread={unread.total > 0}
          onClick={onMail}
        />
        <RailButton icon="at" label={tag ? `${screens.addresses}, ${tag}` : screens.addresses} on={nav.view === 'direcciones'} attention={tag !== null} onClick={() => go('direcciones')} />
        <RailButton icon="wallet" label={screens.plan} on={nav.view === 'plan'} onClick={() => go('plan')} />
      </ul>
      <ul className="nm-carril__grupo">
        <li>
          <ServiceStatus serverNow={serverNow} tor={tor} torSlow={torSlow} />
        </li>
        <RailButton icon="cog-wheel" label={screens.settings} on={nav.view === 'ajustes'} hasMenu onClick={() => go('ajustes')} />
        <RailButton icon={locking ? 'espera' : 'lock'} label={locking ? words.locking : words.lock} busy={locking} onClick={onLock} />
      </ul>
    </nav>
  );
}

const SECTION_ICONS: Record<Section, IconName> = { general: 'sliders', aspecto: 'contrast', perfil: 'person', privacidad: 'shield', equipos: 'computer' };

/** The menu of Settings, in the place of the mail's: its sections and, at the foot, the version of the app. */
function SettingsMenu({ nav, onNav }: Pick<Props, 'nav' | 'onNav'>) {
  const titleId = useId();
  const s = t().settings;
  return (
    <nav className="nm-menu" aria-labelledby={titleId} hidden={nav.view !== 'ajustes'}>
      <div className="nm-menu__cab">
        <p id={titleId} className="nm-menu__titulo">
          {t().screensMail.screens.settings}
        </p>
      </div>
      <div className="nm-menu__resto">
        <div className="nm-side__centro">
          <ul className="nm-nav">
            {SECTIONS.map((section) => (
              <MenuItem
                key={section}
                icon={SECTION_ICONS[section]}
                label={s.sections[section]}
                on={nav.section === section}
                onClick={() => onNav({ type: 'go', view: 'ajustes', section })}
              />
            ))}
          </ul>
        </div>
        <p className="nm-menu__version">{s.version(version)}</p>
      </div>
    </nav>
  );
}

export function Sidebar({ nav, addresses, unread, planKey, profileKey, onNav, onMail, onCompose, onLock, locking, pending, syncing, spinning, onSync, bump, serverNow, tor, torSlow }: Props) {
  const go = (view: View) => onNav({ type: 'go', view });
  const inMail = isMail(nav.view);
  return (
    <div className="nm-side">
      <Rail nav={nav} unread={unread} pending={pending} go={go} onMail={onMail} onLock={onLock} locking={locking} serverNow={serverNow} tor={tor} torSlow={torSlow} />
      <nav className="nm-menu" aria-label={t().screensMail.sidebar.mail} hidden={!inMail}>
        <div className="nm-menu__cab">
          <button
            id={NEW_MESSAGE_ID}
            type="button"
            className="button button-medium button-solid-norm nm-btn w-full nm-menu__nuevo"
            aria-current={nav.view === 'redactar' ? 'page' : undefined}
            onClick={onCompose}
          >
            <Icon name="plus" className="nm-ic" />
            <span className="nm-nav__txt">{t().screensMail.sidebar.newMessage}</span>
          </button>
        </div>
        <div className="nm-menu__resto">
          <Profile profileKey={profileKey} />
          <div className="nm-side__centro">
            <Folders nav={nav} unread={unread.total} go={go} syncing={syncing} spinning={spinning} bump={bump} onSync={onSync} />
            <Addresses nav={nav} addresses={addresses} unread={unread} pending={pending} onNav={onNav} />
          </div>
          <Quota planKey={planKey} onClick={() => go('plan')} />
        </div>
      </nav>
      <SettingsMenu nav={nav} onNav={onNav} />
    </div>
  );
}
