// Settings page: language, layout, theme, interface size, sound, the taskbar number and the drawings inside the
// mailbox. They apply instantly and are stored on this device (`localStorage`); there is no save button nor anything that can fail. At the end, the
// password: changing it goes in a dialog (`PasswordChange`). Then seeing the recovery phrase (`SeedReveal`, with the
// password) and deleting the open profile from this computer, also in dialogs (`DeleteProfile.tsx`). Those three, the
// profile name card, the privacy card (the profile's mode, kept in its encrypted store, and «Subir todo ahora») and
// the devices and copies cards (`DevicesCard.tsx`) are
// the only things on the page that talk to the core. Below everything, the NightMail version.
import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
// The app version is that of its Tauri package: a single place.
import { version } from '../../src-tauri/tauri.conf.json';
import { accountRows, type AccountRow } from '../accounts.ts';
import { api } from '../api.ts';
import type { PrivacyMode } from '../bindings/PrivacyMode.ts';
import type { UploadStatus } from '../bindings/UploadStatus.ts';
import { Aviso } from '../components/Aviso.tsx';
import { Icon } from '../components/Icon.tsx';
import { t } from '../i18n/index.ts';
import { classes } from '../pieces.ts';
import { prefs, useAppliedSize, useEffectiveLayout, usePrefs } from '../prefs.ts';
import { ErrorAviso } from './common.tsx';
import { DeleteProfileDialog } from './DeleteProfile.tsx';
import { DevicesCards } from './DevicesCard.tsx';
import { PasswordChange } from './PasswordChange.tsx';
// The profile name card talks to the core too (`set_account_name`): it lives in its own file.
import { ProfileNameCard } from './ProfileNameCard.tsx';
import { BridgesCard, CaptureCard } from './SecurityCards.tsx';
import { SeedReveal } from './SeedReveal.tsx';
import {
  badgeCountChoices,
  canUploadAll,
  drawingChoices,
  languageChoices,
  layoutChoices,
  offersTaskbarBadge,
  privacyChoices,
  switchChoices,
  sizeChoices,
  soundChoices,
  switchValue,
  themeChoices,
  uploadEnd,
  uploadLine,
  type Choice,
  type UploadEnd,
} from './settings.ts';

interface GroupProps<T extends string> {
  legend: string;
  name: string;
  choices: readonly Choice<T>[];
  value: T;
  onChange: (value: T) => void;
  columns?: 'tres';
  note?: string;
  /** A text under the title, before the options. */
  intro?: string;
  /** Below the note (a notice). */
  children?: ReactNode;
  /** The radios cannot be changed (a change in flight). */
  disabled?: boolean;
}

/** A group of native radios (arrows and Tab for free) with the drawing of each option. */
function Group<T extends string>({ legend, name, choices, value, onChange, columns, note, intro, children, disabled }: GroupProps<T>) {
  return (
    <section className="nm-tarjeta">
      <fieldset className="nm-ajuste" disabled={disabled} aria-busy={disabled || undefined}>
        <legend className="nm-tarjeta__titulo">{legend}</legend>
        {intro && <p className="nm-suave">{intro}</p>}
        <div className={classes('nm-elecciones', columns === 'tres' && 'nm-elecciones--tres')}>
          {choices.map((c) => (
            <label key={c.value} className={classes('nm-eleccion', c.value === value && 'nm-eleccion--activa')} lang={c.lang}>
              <input type="radio" name={name} checked={c.value === value} onChange={() => onChange(c.value)} />
              <span className="nm-eleccion__cuerpo">
                <span className="nm-eleccion__titulo">
                  {c.title}
                </span>
                {c.text && <span className="nm-eleccion__texto">{c.text}</span>}
              </span>
              {c.art && (
                <span className={c.art} aria-hidden="true">
                  {Array.from({ length: c.boxes }, (_, i) => (
                    <i key={i}></i>
                  ))}
                  {/* The scale goes through CSSOM (the `style` prop), which the CSP allows; no `style=` in the HTML. */}
                  {c.glyph !== undefined && (
                    <span style={c.scale === undefined ? undefined : { fontSize: `${1.25 * c.scale}rem` }}>{c.glyph}</span>
                  )}
                </span>
              )}
            </label>
          ))}
        </div>
        {note && <p className="nm-pista">{note}</p>}
        {children}
      </fieldset>
    </section>
  );
}

/** "Privacidad" card: the open profile's privacy mode (`get_privacy_mode`, `set_privacy_mode`), kept in its encrypted
 *  store and not among this device's preferences. Applied on choosing it; if the core refuses, the previous choice comes
 *  back with a notice. */
function PrivacyCard() {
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
  if (mode === null) {
    return (
      <section className="nm-tarjeta">
        <h2 className="nm-tarjeta__titulo">{s.legend}</h2>
        <p className="nm-suave">{s.text}</p>
        <ErrorAviso message={loadFailed ? s.loadFailed : null} />
      </section>
    );
  }
  const before = mode;
  // One change at a time: the radios stay disabled until the core answers.
  function choose(next: PrivacyMode) {
    if (busy) return;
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
    <Group legend={s.legend} intro={s.text} name="privacidad" choices={privacyChoices()} value={mode} onChange={choose} note={s.note} disabled={busy}>
      <ErrorAviso message={failed ? s.failed : null} />
      <UploadAll />
    </Group>
  );
}

/** The words of a card with a setting that is on or off. */
type SwitchWords = {
  legend: string;
  text: string;
  off: { title: string; text: string };
  on: { title: string; text: string };
  note: string;
  failed: string;
  loadFailed: string;
};

/** A card for an experimental setting of the open profile that is on or off, kept in its encrypted store. Off unless
 *  turned on here. Applied on choosing it; if the core refuses, the previous choice comes back with a notice. */
function SwitchCard(props: { name: string; words: SwitchWords; read: () => Promise<boolean>; write: (on: boolean) => Promise<void> }) {
  const { name, words: s, read, write } = props;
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
  if (on === null) {
    return (
      <section className="nm-tarjeta">
        <h2 className="nm-tarjeta__titulo">{s.legend}</h2>
        <p className="nm-suave">{s.text}</p>
        <ErrorAviso message={loadFailed ? s.loadFailed : null} />
      </section>
    );
  }
  const before = on;
  function choose(next: 'on' | 'off') {
    if (busy) return;
    setOn(next === 'on');
    setFailed(false);
    setBusy(true);
    write(next === 'on')
      .catch(() => {
        setOn(before);
        setFailed(true);
      })
      .finally(() => setBusy(false));
  }
  return (
    <Group legend={s.legend} intro={s.text} name={name} choices={switchChoices(s)} value={switchValue(on)} onChange={choose} note={s.note} disabled={busy}>
      <ErrorAviso message={failed ? s.failed : null} />
    </Group>
  );
}

/** "Casilleros privados" card (experimental): whether the open profile's conversations with other
 *  NightMail addresses go through private boxes (`get_private_boxes`, `set_private_boxes`). */
function PrivateBoxesCard() {
  return <SwitchCard name="casilleros" words={t().settings.privateBoxes} read={api.getPrivateBoxes} write={api.setPrivateBoxes} />;
}

/** "Relleno de escrituras" (experimental): fake box writes at a steady pace, with what
 *  they cost in data (`get_cover_writes`, `set_cover_writes`). */
function CoverWritesCard() {
  return <SwitchCard name="relleno-escrituras" words={t().settings.coverWrites} read={api.getCoverWrites} write={api.setCoverWrites} />;
}

/** "Marcas solo entre tus equipos" (experimental): read marks stop going to the server
 *  (`get_local_marks`, `set_local_marks`). */
function LocalMarksCard() {
  return <SwitchCard name="marcas-locales" words={t().settings.localMarks} read={api.getLocalMarks} write={api.setLocalMarks} />;
}

/** "Borrar del servidor lo que ya tienen tus equipos" (experimental; `get_delete_when_held`,
 *  `set_delete_when_held`). */
function DeleteWhenHeldCard() {
  return (
    <SwitchCard name="borrar-al-tenerlo" words={t().settings.deleteWhenHeld} read={api.getDeleteWhenHeld} write={api.setDeleteWhenHeld} />
  );
}

/** How often the card reads the state again while a «Subir todo ahora» runs (it lasts about a minute). */
const UPLOAD_POLL_MS = 2000;

/** «Subir todo ahora», at the end of the "Privacidad" card (`upload_all`, `upload_status`): what is still waiting to go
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
    <>
      <p className="nm-suave">{s.text}</p>
      {status && (
        <p className="nm-pista" role="status">
          {uploadLine(status, ended)}
        </p>
      )}
      <ErrorAviso message={failed ? s.failed : loadFailed ? s.loadFailed : null} />
      <div>
        <button
          type="button"
          className="button button-medium button-outline-weak nm-btn"
          disabled={starting || !canUploadAll(status)}
          aria-busy={starting || running || undefined}
          onClick={start}
        >
          {s.button}
        </button>
      </div>
    </>
  );
}

/** "Contraseña" card: opens the dialog and, if it ends well, says so here (on closing, focus returns to the button). */
function PasswordCard() {
  const [open, setOpen] = useState(false);
  const [changed, setChanged] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  const done = useCallback(() => setChanged(true), []);
  const s = t().settings.password;
  return (
    <section className="nm-tarjeta">
      <h2 className="nm-tarjeta__titulo">{s.title}</h2>
      <p className="nm-suave">{s.text}</p>
      {changed && (
        <Aviso tone="exito" autoHide={() => setChanged(false)}>
          <p>
            <strong>{s.changed}</strong> {s.changedNext}
          </p>
        </Aviso>
      )}
      <div>
        <button
          type="button"
          className="button button-medium button-outline-weak nm-btn"
          onClick={() => {
            setChanged(false);
            setOpen(true);
          }}
        >
          {s.change}
        </button>
      </div>
      {open && <PasswordChange onClose={close} onChanged={done} />}
    </section>
  );
}

/** "Frase semilla" card: opens the dialog that asks for the password and shows the 24 words (`SeedReveal`). The phrase is
 *  discarded on closing (the dialog unmounts). */
function SeedCard() {
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  const s = t().settings.seed;
  return (
    <section className="nm-tarjeta">
      <h2 className="nm-tarjeta__titulo">{s.title}</h2>
      <p className="nm-suave">{s.text}</p>
      <div>
        <button type="button" className="button button-medium button-outline-weak nm-btn" onClick={() => setOpen(true)}>
          <Icon name="key" className="nm-ic" />
          {s.show}
        </button>
      </div>
      {open && <SeedReveal onClose={close} />}
    </section>
  );
}

/** "Eliminar perfil" card: deletes the open profile from this computer (`DeleteProfile.tsx`, with its password),
 *  and another one then opens in its place. Only where there is a profile list (`list_accounts` answers and the open
 *  profile is in it). */
function DeleteProfileCard() {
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
  // Read again on opening: the name may have changed meanwhile (the name card above, or the language).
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
    <section className="nm-tarjeta">
      <h2 className="nm-tarjeta__titulo">{s.cardTitle}</h2>
      <p className="nm-suave">{s.cardText}</p>
      <div>
        <button type="button" className="button button-medium button-outline-weak nm-btn" onClick={openDialog}>
          <Icon name="trash" className="nm-ic" />
          {s.cardButton}
        </button>
      </div>
      {open && <DeleteProfileDialog id={own.id} name={own.name} onClose={close} onDeleted={close} />}
    </section>
  );
}

export function Settings() {
  const { layout, theme, size, locale, sound, badgeCount, drawings } = usePrefs();
  const forced = useEffectiveLayout() !== layout;
  const applied = useAppliedSize();
  const s = t().settings;
  return (
    <div className="nm-pagina__estrecha">
      {/* Language first: it changes the whole app instantly, without restarting (App subscribes to the language). */}
      <Group legend={s.language.legend} name="idioma" choices={languageChoices()} value={locale} onChange={prefs.setLocale} />
      <Group
        legend={s.layout.legend}
        name="disposicion"
        choices={layoutChoices()}
        value={layout}
        onChange={prefs.setLayout}
        note={forced ? s.layout.forced : undefined}
      />
      <Group
        legend={s.theme.legend}
        name="tema"
        choices={themeChoices()}
        value={theme}
        onChange={prefs.setTheme}
        columns="tres"
        note={s.theme.note}
      />
      <Group legend={s.size.legend} name="tamano" choices={sizeChoices(applied)} value={size} onChange={prefs.setSize} note={s.size.note} />
      <Group legend={s.sound.legend} name="sonido" choices={soundChoices()} value={sound} onChange={prefs.setSound} />
      {offersTaskbarBadge(navigator.userAgent) && (
        <Group
          legend={s.badgeCount.legend}
          name="insignia-numero"
          choices={badgeCountChoices()}
          value={badgeCount}
          onChange={prefs.setBadgeCount}
        />
      )}
      <Group
        legend={s.drawings.legend}
        name="dibujos"
        choices={drawingChoices()}
        value={drawings}
        onChange={prefs.setDrawings}
        note={s.drawings.note}
      />
      <ProfileNameCard />
      <PrivacyCard />
      <PrivateBoxesCard />
      <CoverWritesCard />
      <LocalMarksCard />
      <DeleteWhenHeldCard />
      <DevicesCards />
      <PasswordCard />
      <SeedCard />
      <DeleteProfileCard />
      <CaptureCard />
      <BridgesCard />
      <p className="nm-pista">
        {s.version} <span className="text-monospace">{version}</span>
      </p>
    </div>
  );
}
