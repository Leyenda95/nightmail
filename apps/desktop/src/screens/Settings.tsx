// Settings page. Its sections (`SECTIONS`, nav.ts) are chosen in the menu next to the rail (Sidebar.tsx), and only one is
// in view; the others stay mounted, hidden, so what goes on or is half written in them (a pairing, a copy, an upload,
// the bridges, the profile's name) is there on returning.
//
// General and Aspecto apply instantly and are stored on this device (`localStorage`); there is no save button nor
// anything that can fail. The rest talk to the core: the profile's name, password (`PasswordChange`), recovery phrase
// (`SeedReveal`) and deletion (`DeleteProfile.tsx`), in dialogs; its privacy mode, kept in its encrypted store, with
// «Subir todo ahora», and the cover writes; the screen capture and the Tor bridges, of the whole app; and the devices
// and copies (`DevicesCard.tsx`). How a row looks: `SettingsRows.tsx`.
import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { accountRows, type AccountRow } from '../accounts.ts';
import { api } from '../api.ts';
import type { PrivacyMode } from '../bindings/PrivacyMode.ts';
import type { UploadStatus } from '../bindings/UploadStatus.ts';
import { Aviso } from '../components/Aviso.tsx';
import { t } from '../i18n/index.ts';
import { SECTIONS, type Section } from '../nav.ts';
import { prefs, useAppliedSize, useEffectiveLayout, usePrefs } from '../prefs.ts';
import { ErrorAviso } from './common.tsx';
import { DeleteProfileDialog } from './DeleteProfile.tsx';
import { DevicesCards } from './DevicesCard.tsx';
import { PasswordChange } from './PasswordChange.tsx';
// The profile name row talks to the core too (`set_account_name`): it lives in its own file.
import { ProfileNameCard } from './ProfileNameCard.tsx';
import { BridgesCard } from './SecurityCards.tsx';
import { SeedReveal } from './SeedReveal.tsx';
import { ActionRow, Group, GroupHead, RadioRows, SegmentRow, SwitchRow } from './SettingsRows.tsx';
import {
  backgroundChoices,
  backgroundHelp,
  canUploadAll,
  languageChoices,
  layoutChoices,
  offersTaskbarBadge,
  privacyChoices,
  sizeChoices,
  themeChoices,
  uploadEnd,
  uploadLine,
  type UploadEnd,
} from './settings.ts';

const BUTTON = 'button button-medium button-outline-weak nm-btn';

/** The open profile's privacy mode (`get_privacy_mode`, `set_privacy_mode`), kept in its encrypted store and not among
 *  this device's preferences. Applied on choosing it; if the core refuses, the previous choice comes back with a
 *  notice. */
function PrivacyGroup() {
  const [mode, setMode] = useState<PrivacyMode | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let cancelled = false;
    api.getPrivacyMode().then(
      (current) => !cancelled && setMode(current),
      () => !cancelled && setLoadFailed(true),
    );
    return () => {
      cancelled = true;
    };
  }, []);
  const s = t().settings.privacy;
  // One change at a time: the options do not answer until the core does (`busy`).
  function choose(next: PrivacyMode) {
    const before = mode;
    setMode(next);
    setFailed(false);
    setBusy(true);
    api
      .setPrivacyMode(next)
      .catch(() => {
        setMode(before);
        setFailed(true);
      })
      .finally(() => setBusy(false));
  }
  return (
    <Group>
      <GroupHead title={s.legend} text={s.text} more={s.more}>
        <ErrorAviso message={failed ? s.failed : loadFailed ? s.loadFailed : null} />
      </GroupHead>
      {mode !== null && (
        <>
          <RadioRows name={s.legend} field="privacidad" choices={privacyChoices()} value={mode} busy={busy} onChange={choose} />
          <UploadAll />
        </>
      )}
    </Group>
  );
}

/** The words of a setting of the core that is on or off. */
type SwitchWords = { legend: string; text: string; more: string; failed: string; loadFailed: string };

/** A setting of the core that is on or off (read when the page is mounted). Applied on pressing it; if the core refuses,
 *  the previous state comes back with a notice. */
function CoreSwitch({ words: s, read, write }: { words: SwitchWords; read: () => Promise<boolean>; write: (on: boolean) => Promise<void> }) {
  const [on, setOn] = useState<boolean | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let cancelled = false;
    read().then(
      (current) => !cancelled && setOn(current),
      () => !cancelled && setLoadFailed(true),
    );
    return () => {
      cancelled = true;
    };
  }, [read]);
  function choose(next: boolean) {
    setOn(next);
    setFailed(false);
    setBusy(true);
    write(next)
      .catch(() => {
        setOn(!next);
        setFailed(true);
      })
      .finally(() => setBusy(false));
  }
  return (
    <SwitchRow name={s.legend} text={s.text} more={s.more} on={on} busy={busy} onChange={choose}>
      <ErrorAviso message={failed ? s.failed : loadFailed ? s.loadFailed : null} />
    </SwitchRow>
  );
}

async function writeCapture(on: boolean): Promise<void> {
  await api.setCaptureProtection(on);
}

/** How often the row reads the state again while a «Subir todo ahora» runs (it lasts about a minute). */
const UPLOAD_POLL_MS = 2000;

/** «Subir todo ahora», at the end of the privacy mode's group (`upload_all`, `upload_status`): what is still waiting to go
 *  up, the address being uploaded while a run goes on (read again every 2 seconds), and how the run ended. The button
 *  is disabled while one runs or nothing waits; the core refuses it while the profile is locked. */
function UploadAll() {
  const [status, setStatus] = useState<UploadStatus | null>(null);
  const [ended, setEnded] = useState<UploadEnd>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [failed, setFailed] = useState(false);
  const [starting, setStarting] = useState(false);
  // Whether the last state read showed a run: the first read without one ends it.
  const wasRunning = useRef(false);
  const running = status?.running ?? false;
  const take = useCallback((next: UploadStatus) => {
    if (wasRunning.current && !next.running) setEnded(uploadEnd(next));
    wasRunning.current = next.running;
    setStatus(next);
  }, []);
  useEffect(() => {
    let cancelled = false;
    const read = () => {
      api.uploadStatus().then(
        (next) => {
          if (cancelled) return;
          take(next);
          setLoadFailed(false);
        },
        () => !cancelled && setLoadFailed(true),
      );
    };
    read();
    const timer = running ? window.setInterval(read, UPLOAD_POLL_MS) : undefined;
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearInterval(timer);
    };
  }, [running, take]);
  const s = t().settings.privacy.upload;
  function start() {
    if (starting || !canUploadAll(status)) return;
    setStarting(true);
    setFailed(false);
    setEnded(null);
    api
      .uploadAll()
      .then(take, () => setFailed(true))
      .finally(() => setStarting(false));
  }
  return (
    <ActionRow
      name={s.legend}
      level={3}
      text={status ? uploadLine(status, ended) : undefined}
      more={s.more}
      live
      control={
        <button type="button" className={BUTTON} disabled={starting || !canUploadAll(status)} aria-busy={starting || running || undefined} onClick={start}>
          {s.button}
        </button>
      }
    >
      <ErrorAviso message={failed ? s.failed : loadFailed ? s.loadFailed : null} />
    </ActionRow>
  );
}

/** The password: opens the dialog and, if it ends well, says so here (on closing, focus returns to the button). */
function PasswordRow() {
  const [open, setOpen] = useState(false);
  const [changed, setChanged] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  const done = useCallback(() => setChanged(true), []);
  const s = t().settings.password;
  function openDialog() {
    setChanged(false);
    setOpen(true);
  }
  return (
    <>
      <ActionRow
        name={s.title}
        text={s.text}
        more={s.more}
        control={
          <button type="button" className={BUTTON} aria-label={s.changeLabel} onClick={openDialog}>
            {s.change}
          </button>
        }
      >
        {changed && (
          <Aviso tone="exito" autoHide={() => setChanged(false)}>
            <p>
              <strong>{s.changed}</strong> {s.changedNext}
            </p>
          </Aviso>
        )}
      </ActionRow>
      {open && <PasswordChange onClose={close} onChanged={done} />}
    </>
  );
}

/** The recovery phrase: opens the dialog that asks for the password and shows the 24 words (`SeedReveal`). The phrase is
 *  discarded on closing (the dialog unmounts). */
function SeedRow() {
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  const s = t().settings.seed;
  return (
    <>
      <ActionRow
        name={s.title}
        text={s.text}
        control={
          <button type="button" className={BUTTON} aria-label={s.showLabel} onClick={() => setOpen(true)}>
            {s.show}
          </button>
        }
      />
      {open && <SeedReveal onClose={close} />}
    </>
  );
}

/** Deletes the open profile from this computer (`DeleteProfile.tsx`, with its password), and another one then opens in
 *  its place. In a group of its own, the last one. Only where there is a profile list (`list_accounts` answers and the
 *  open profile is in it). */
function DeleteProfileGroup() {
  const [own, setOwn] = useState<AccountRow | null>(null);
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  useEffect(() => {
    let cancelled = false;
    api.listAccounts().then(
      (list) => !cancelled && setOwn(accountRows(list).find((row) => row.current) ?? null),
      () => !cancelled && setOwn(null),
    );
    return () => {
      cancelled = true;
    };
  }, []);
  if (own === null) return null;
  const s = t().onboarding.deleteProfile;
  // Read again on opening: the name may have changed meanwhile (the name row above, or the language).
  function openDialog() {
    api.listAccounts().then(
      (list) => {
        setOwn((before) => accountRows(list).find((row) => row.current) ?? before);
        setOpen(true);
      },
      () => setOpen(true),
    );
  }
  return (
    <Group>
      <ActionRow
        name={s.cardTitle}
        text={s.cardText}
        control={
          <button type="button" className={BUTTON} onClick={openDialog}>
            {s.submit}
          </button>
        }
      />
      {open && <DeleteProfileDialog id={own.id} name={own.name} onClose={close} onDeleted={close} />}
    </Group>
  );
}

function General() {
  const { locale, sound, badgeCount } = usePrefs();
  const s = t().settings;
  return (
    <Group>
      {/* Language first: it changes the whole app instantly, without restarting (App subscribes to the language). */}
      <SegmentRow name={s.language.legend} field="idioma" choices={languageChoices()} value={locale} onChange={prefs.setLocale} />
      <SwitchRow name={s.sound.legend} text={s.sound.text} on={sound === 'on'} onChange={(on) => prefs.setSound(on ? 'on' : 'off')} />
      {offersTaskbarBadge(navigator.userAgent) && (
        <SwitchRow name={s.badgeCount.legend} text={s.badgeCount.text} on={badgeCount === 'on'} onChange={(on) => prefs.setBadgeCount(on ? 'on' : 'off')} />
      )}
    </Group>
  );
}

function Appearance() {
  const { layout, theme, background, size, drawings } = usePrefs();
  const forced = useEffectiveLayout() !== layout;
  const applied = useAppliedSize();
  const s = t().settings;
  const glass = document.documentElement.dataset.nmVentana === 'propia';
  return (
    <Group>
      <SegmentRow name={s.theme.legend} text={s.theme.text} field="tema" choices={themeChoices()} value={theme} onChange={prefs.setTheme} />
      <SegmentRow name={s.background.legend} text={backgroundHelp(glass)} field="fondo" choices={backgroundChoices()} value={background} onChange={prefs.setBackground} />
      <SegmentRow name={s.size.legend} text={s.size.text} field="tamano" choices={sizeChoices(applied)} value={size} onChange={prefs.setSize} />
      <SegmentRow name={s.layout.legend} text={forced ? s.layout.forced : s.layout.text} field="disposicion" choices={layoutChoices()} value={layout} onChange={prefs.setLayout} />
      <SwitchRow name={s.drawings.legend} text={s.drawings.text} on={drawings === 'on'} onChange={(on) => prefs.setDrawings(on ? 'on' : 'off')} />
    </Group>
  );
}

/** `section`: the one in view. `onRenamed`: the open profile has a new name (the sidebar shows it). */
export function Settings({ section, onRenamed }: { section: Section; onRenamed: () => void }) {
  const box = useRef<HTMLDivElement>(null);
  // They share the page's scroll: each one opens from its top.
  useEffect(() => {
    box.current?.closest('.nm-pagina')?.scrollTo(0, 0);
  }, [section]);
  const s = t().settings;
  const sections: Record<Section, ReactNode> = {
    general: <General />,
    aspecto: <Appearance />,
    perfil: (
      <>
        <Group>
          <ProfileNameCard onSaved={onRenamed} />
          <PasswordRow />
          <SeedRow />
        </Group>
        <DeleteProfileGroup />
      </>
    ),
    privacidad: (
      <>
        <PrivacyGroup />
        <Group>
          {/* The window is kept out of screenshots, recordings and Windows Recall, on by default and for the whole app.
              Off is for remote help or a screen reader that reads the screen. */}
          <CoreSwitch words={s.capture} read={api.getCaptureProtection} write={writeCapture} />
          {/* Fake box writes at a steady pace, with what they cost in data. */}
          <CoreSwitch words={s.coverWrites} read={api.getCoverWrites} write={api.setCoverWrites} />
        </Group>
        <BridgesCard />
      </>
    ),
    equipos: <DevicesCards />,
  };
  return (
    <div ref={box} className="nm-ajustes">
      {SECTIONS.map((of) => (
        <div key={of} className="nm-ajustes__seccion" hidden={of !== section}>
          {sections[of]}
        </div>
      ))}
    </div>
  );
}
