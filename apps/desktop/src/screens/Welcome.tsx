// Front screen (no session): welcome, create a profile (first its name and password, then its new seed phrase),
// restore (both also with a passkey on the phone or on a security key) and unlock. On the left, the fixed night panel (also in the light theme; with the night's primitive
// colours, no nested theme) with the animated drawing of each step; on the right, the form of each step and, in the
// top corner, the language (Settings only shows after unlocking). Under the logo, the rotating slogans. From here too,
// the other accounts on this device (the back arrow of the unlock step, `Accounts.tsx`).
import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from 'react';
import { accessMethods, onlyOption, passkeyDevices, passkeyOff, phoneOff, type AccessMethod } from '../accessMethod.ts';
import { accountNameEmpty, accountNameTooLong, asksNetwork, hasOtherAccounts, MAX_ACCOUNT_NAME } from '../accounts.ts';
import { api, nextOp } from '../api.ts';
import type { AccountView } from '../bindings/AccountView.ts';
import type { AppStatus } from '../bindings/AppStatus.ts';
import type { RecoveryReport } from '../bindings/RecoveryReport.ts';
import type { SeedDraft } from '../bindings/SeedDraft.ts';
import { Campo } from '../components/Campo.tsx';
import { Casilla } from '../components/Casilla.tsx';
import { CopyButton } from '../components/Copiable.tsx';
import { Icon } from '../components/Icon.tsx';
import { Languages } from '../components/Languages.tsx';
import { Logo } from '../components/Logo.tsx';
import { Escena } from '../components/dibujos/Escena.tsx';
import { Noche } from '../components/Noche.tsx';
import { Progreso } from '../components/Progreso.tsx';
import { canSaveAgain } from '../createProfile.ts';
import { frontDrawing, type DrawingId } from '../dibujos.ts';
import { describeError } from '../errors.ts';
import { seedWordCount, seedWords } from '../format.ts';
import { t } from '../i18n/index.ts';
import { NightOpening, useOpeningShown } from '../nightOpening.ts';
import { usePasskeyAvailability } from '../passkey.ts';
import type { PasskeyDevice } from '../bindings/PasskeyDevice.ts';
import type { PasskeyDevices } from '../bindings/PasskeyDevices.ts';
import { usePasswordCheck } from '../passwordCheck.ts';
import { errorCode } from '../pending.ts';
import { useQuietEntry, useSwitchedIn, type NextStep } from '../profileSwitch.ts';
import { progressParts } from '../progress.ts';
import { phraseProblem } from '../seedCheck.ts';
import { leaveSignedOut } from '../signedOut.ts';
import { domSloganClock, rotateSlogans, sloganMemory } from '../slogans.ts';
import type { CoreEvents } from '../useCoreEvents.ts';
import { AccountChooser, NewProfile } from './Accounts.tsx';
import { ErrorAviso } from './common.tsx';
import { onSubmitWith } from './forms.ts';
import { mismatchText, pairMismatch, pairReady, weakText, weakTexts, wrongPasswordShake } from './password.ts';
import { PasskeyCode } from './PasskeyCode.tsx';
import { RecoveryResult, RecoveryRetry } from './Recovery.tsx';
import { useAction } from './useAction.ts';

interface Props {
  status: AppStatus;
  events: CoreEvents;
  /** Asks for `app_status` again (the session is already open after creating or restoring). */
  onDone: () => void;
  /** The account list is in front (the back arrow of the unlock step, or "Cerrar sesión" in the sidebar). */
  chooser: boolean;
  onChooser: (open: boolean) => void;
  /** Why deleting the open profile failed (it opened again), shown on the account list. */
  notice?: unknown;
  /** The account list, already read before switching to this profile, for the create or restore menu's first paint
   *  (`undefined`: not read, the menu reads it). */
  menuAccounts?: AccountView[] | null;
  /** The account list, already read before the list is shown, so it paints with its rows at once. */
  chooserAccounts?: AccountView[];
  /** Creating or restoring goes on straight away (instead of the menu): its network step reopened the profile. */
  next?: NextStep | null;
}

const PRIMARY = 'button button-large button-solid-norm nm-btn w-full';
const SECONDARY = 'button button-large button-outline-weak nm-btn w-full';

/** The slogans under the logo (`slogans.ts`). All sit in the same cell and only one is visible: so the height is that of the
 *  longest and the night below does not jump when it changes; the fade is in app.css. For the screen reader the rotating ones
 *  are `aria-hidden` (not announced and not changing under the cursor) and in their place there is a single fixed slogan, the first, with no live region. They always rotate, like the front screen's night: see `slogans.ts`. */
function Slogans() {
  const list = t().slogans.list;
  const count = list.length;
  const [index, setIndex] = useState(() => sloganMemory.current(count));
  const [first] = useState(() => sloganMemory.first());
  useEffect(
    () =>
      rotateSlogans(sloganMemory.current(count), count, domSloganClock(), (i) => {
        sloganMemory.remember(i);
        setIndex(i);
      }),
    [count],
  );
  return (
    <div className="nm-portada__lemas">
      <p className="nm-portada__titular">{t().slogans.headline}</p>
      <p className="nm-portada__lema">
        <span className="sr-only">{list[first]}</span>
        <span className="nm-lemas" aria-hidden="true">
          {list.map((slogan, i) => (
            <span key={i} className={i === index ? 'nm-lema nm-lema--visible' : 'nm-lema'}>
              {slogan}
            </span>
          ))}
        </span>
      </p>
    </div>
  );
}

/** A step's drawing in the night panel. It enters by itself, so it uses up the opening's night entrance
 *  (`useOpeningShown`): a night shown later in this opening appears without entering late. Its lantern is the same
 *  one as the picture before: it flies in from there (`glide`, lanternGlide.ts). */
function StepDrawing({ id, quiet }: { id: DrawingId; quiet: boolean }) {
  useOpeningShown();
  return <Escena id={id} quiet={quiet} glide />;
}

/** Frame of the whole front screen: the night panel and, on the right, the box with the current step. `paso` tells apart the
 *  steps that share a component (Restaurar: phrase, progress, result) so the box re-enters with its
 *  fade; between different components it already mounts anew. The first box after switching profile appears without
 *  the fade (`useQuietEntry`): a switch shows no transition.
 *  At the bottom of the night panel, the drawing of the step (`frontDrawing`, dibujos.ts), in the place of the brand's
 *  night, which stays for the steps without one. Always moving: the drawings setting is only for inside the mailbox. */
function Portada({ paso, children }: { paso?: string; children: ReactNode }) {
  const quiet = useQuietEntry(paso);
  const drawing = frontDrawing(paso);
  return (
    <div className="nm-raiz">
      <div className="nm-portada">
        <div className="nm-portada__noche">
          <div className="nm-portada__marca">
            <Logo dark />
          </div>
          <Slogans />
          {drawing === null ? <Noche /> : <StepDrawing id={drawing} quiet={quiet} />}
        </div>
        <div className="nm-portada__panel">
          <div key={paso} className={quiet ? 'nm-portada__caja nm-portada__caja--quieta' : 'nm-portada__caja'}>
            {children}
          </div>
          <Languages />
        </div>
      </div>
    </div>
  );
}

/** "Volver" to the menu (or, with `label`, to the profile list); disabled while something is running (going back would
 *  lose what arrives). `label`: an accessible name that says where it goes, starting with the visible "Volver". */
function Back({ onBack, disabled, label }: { onBack: () => void; disabled: boolean; label?: string }) {
  return (
    <button
      type="button"
      className="button button-small button-ghost-weak nm-btn nm-volver"
      disabled={disabled}
      title={label}
      aria-label={label}
      onClick={onBack}
    >
      <Icon name="arrow-left" className="nm-ic" />
      {t().onboarding.welcome.back}
    </button>
  );
}

function Unlock({ onDone, onAccounts }: { onDone: () => void; onAccounts: () => void }) {
  const [password, setPassword] = useState('');
  const { busy, error, code, failures, run } = useAction();
  const ready = !busy && password !== '';
  async function submit() {
    const ok = await run(async () => {
      await api.unlock(password);
      return true;
    });
    setPassword('');
    if (ok) onDone();
  }
  // Signed out from another device while locked: the mailbox never shows, the profile goes (`signedOut.ts`) and the
  // next screen says why.
  const leaving = code === 'signedOut';
  useEffect(() => {
    if (leaving) void leaveSignedOut();
  }, [leaving]);
  // A wrong password belongs to the field; any other error (store, files) goes apart and does not mark the field.
  const fieldError = code === 'wrongPassword' ? error : null;
  const s = t().onboarding.welcome.unlock;
  return (
    <Portada paso="desbloquear">
      {/* To the profile list ("Elige un perfil"), the same arrow as on the other steps. */}
      <Back onBack={onAccounts} disabled={busy} label={t().onboarding.accounts.backToAccounts} />
      <h1 className="nm-portada__titulo">{s.title}</h1>
      <p>{s.text}</p>
      <form className="nm-pila nm-pila--l" onSubmit={onSubmitWith(() => ready && void submit())}>
        <Campo label={s.password} type="password" value={password} onChange={setPassword} error={fieldError} shake={wrongPasswordShake(code, failures)} autoFocus />
        <button type="submit" className={PRIMARY} disabled={!ready || leaving}>
          {busy || leaving ? s.busy : s.submit}
        </button>
      </form>
      <ErrorAviso message={fieldError || leaving ? null : error} />
    </Portada>
  );
}

/** Focus goes to the title of a step with no field to type in: what was clicked to get here is gone. */
function useTitleFocus() {
  const title = useRef<HTMLHeadingElement>(null);
  useEffect(() => title.current?.focus(), []);
  return title;
}

interface ShowPhraseProps {
  phrase: string;
  busy: boolean;
  error: string | null;
  onBack: () => void;
  onCreate: () => void;
}

/** The new words, the last step of creating (nothing is saved yet). "Crear perfil" saves them, once the box says they
 *  are kept somewhere; "Volver" drops them. */
function ShowPhrase({ phrase, busy, error, onBack, onCreate }: ShowPhraseProps) {
  const [saved, setSaved] = useState(false);
  const title = useTitleFocus();
  const ready = saved && !busy;
  const s = t().onboarding.welcome.showPhrase;
  return (
    <Portada paso="frase">
      <Back onBack={onBack} disabled={busy} />
      <h1 ref={title} tabIndex={-1} className="nm-portada__titulo nm-portada__titulo--s">
        {s.title}
      </h1>
      <p>{s.text}</p>
      {/* The words come from the BIP-39 list in English, in both languages: a screen reader reads them in English. */}
      <ol className="nm-semilla nm-semilla--3" lang="en">
        {seedWords(phrase).map((word, i) => (
          <li key={i}>{word}</li>
        ))}
      </ol>
      <CopyButton text={seedWords(phrase).join(' ')} label={s.copy} secret />
      <form className="nm-pila nm-pila--l" onSubmit={onSubmitWith(() => ready && onCreate())}>
        <Casilla state={saved ? 'all' : 'none'} label={s.saved} onChange={() => setSaved(!saved)}>
          {s.saved}
        </Casilla>
        <button type="submit" className={PRIMARY} disabled={!ready}>
          {busy ? s.busy : s.submit}
        </button>
      </form>
      <ErrorAviso message={error} />
    </Portada>
  );
}

interface PairProps {
  /** What goes before the passwords in the same form (the phrase, when restoring). */
  before?: ReactNode;
  /** The profile name typed so far. */
  name: string;
  /** Label of the first password. */
  label: string;
  /** Something else missing before it can be sent (the empty phrase). */
  blocked?: boolean;
  busy: boolean;
  submitLabel: string;
  /** Label while busy, if it takes long enough to be read. */
  busyLabel?: string;
  onSubmit: (password: string) => void | Promise<void>;
}

/** A password and its repetition; the button only activates if they match. While the core refuses
 *  the password its field says so, and the button stays off. It is asked once more on submit (the answer may not have
 *  come yet): refused, both stay typed to add to them. Accepted, it empties them. */
function PasswordPair({ before, name, label, blocked = false, busy, submitLabel, busyLabel = submitLabel, onSubmit }: PairProps) {
  const [one, setOne] = useState('');
  const [two, setTwo] = useState('');
  const id = useId();
  const { weak, accepts } = usePasswordCheck(one, name);
  const mismatch = pairMismatch(one, two);
  const ready = !busy && !blocked && !weak && pairReady(one, two);
  async function submit() {
    const p = one;
    if (!(await accepts(p, name))) {
      document.getElementById(id)?.focus();
      return;
    }
    setOne('');
    setTwo('');
    await onSubmit(p);
  }
  return (
    <form className="nm-pila nm-pila--l" onSubmit={onSubmitWith(() => ready && void submit())}>
      {before}
      <Campo
        id={id}
        label={label}
        type="password"
        value={one}
        onChange={setOne}
        autoFocus={before === undefined}
        error={weak ? weakText(weak) : null}
        errorRoom={weakTexts()}
      />
      <Campo
        label={t().onboarding.welcome.confirmPassword}
        type="password"
        value={two}
        onChange={setTwo}
        error={mismatch ? mismatchText() : null}
      />
      <button type="submit" className={PRIMARY} disabled={!ready}>
        {busy ? busyLabel : submitLabel}
      </button>
    </form>
  );
}

/** Whether a profile can be created or restored with this name. */
const nameServes = (name: string): boolean => !accountNameEmpty(name) && !accountNameTooLong(name);

/** The profile name, before the passwords when creating or restoring. */
function ProfileNameField({ value, onChange, autoFocus = false }: { value: string; onChange: (v: string) => void; autoFocus?: boolean }) {
  const s = t().onboarding.profileName;
  return (
    <Campo
      label={s.label}
      value={value}
      onChange={onChange}
      error={value !== '' && accountNameEmpty(value) ? s.empty : accountNameTooLong(value) ? s.tooLong(MAX_ACCOUNT_NAME) : null}
      autoFocus={autoFocus}
    />
  );
}

/** Saves the name of the profile just created or restored (its session is open now). Best effort: if
 *  it fails, the list shows the automatic name ("Perfil 4"), and creating or restoring must not stop for that. */
async function saveProfileName(name: string): Promise<void> {
  try {
    await api.setAccountName(name);
  } catch {
    // The default name, computed when shown, stays.
  }
}

/** Creating a profile: first the name and the password, checked by the core (`PasswordPair`), then the new
 *  words (the core keeps them only in memory, `draftSeed`), and "Crear perfil" saves them (`createSeed`). Nothing is
 *  written to disk before that. The password is kept only while the words are in view: it goes once they are saved, if
 *  saving can no longer work, or on leaving them. "Volver" on the words, or leaving this screen in any other way, also
 *  drops them (`discardSeedDraft`), so the next ones are new. */
function Create({ onBack, onDone }: { onBack: () => void; onDone: () => void }) {
  const [name, setName] = useState('');
  const [draft, setDraft] = useState<SeedDraft | null>(null);
  // Empty with the words still in view: they are saved, and `onDone` is about to leave this screen.
  const [password, setPassword] = useState('');
  const { busy, error, run, setError } = useAction();
  const draftId = useRef<number | null>(null);
  const mounted = useRef(false);
  const dropDraft = useCallback(() => {
    if (draftId.current !== null) void api.discardSeedDraft(draftId.current).catch(() => undefined);
    draftId.current = null;
  }, []);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      dropDraft();
    };
  }, [dropDraft]);
  function backToPassword() {
    dropDraft();
    setPassword('');
    setDraft(null);
  }
  async function goOn(chosen: string) {
    const made = await run(() => api.draftSeed());
    if (!made) return;
    draftId.current = made.id;
    // This screen is gone (the core locked by itself): nobody will see these words.
    if (!mounted.current) return dropDraft();
    setPassword(chosen);
    setDraft(made);
  }
  async function create(id: number) {
    const save = async () => {
      try {
        await api.createSeed(id, password, name);
      } catch (e) {
        if (!canSaveAgain(errorCode(e))) backToPassword();
        throw e;
      }
      draftId.current = null;
      setPassword('');
      await saveProfileName(name);
      return true;
    };
    const ok = await run(save, (failed) => (failed === 'notFound' ? t().onboarding.welcome.showPhrase.lost : null));
    if (ok) onDone();
  }
  if (draft !== null) {
    return (
      <ShowPhrase
        phrase={draft.phrase}
        busy={busy || password === ''}
        error={error}
        onBack={() => {
          setError(null);
          backToPassword();
        }}
        onCreate={() => void create(draft.id)}
      />
    );
  }
  const s = t().onboarding.welcome.create;
  return (
    <Portada paso="clave">
      <Back onBack={onBack} disabled={busy} />
      <h1 className="nm-portada__titulo nm-portada__titulo--s">{s.title}</h1>
      <p>{s.text}</p>
      <PasswordPair
        before={<ProfileNameField value={name} onChange={setName} autoFocus />}
        name={name}
        label={s.password}
        blocked={!nameServes(name)}
        busy={busy}
        submitLabel={s.submit}
        onSubmit={goOn}
      />
      <ErrorAviso message={error} />
    </Portada>
  );
}

type RecoveryState = { step: 'running'; op: number } | { step: 'report'; report: RecoveryReport } | { step: 'failed' };

/** What follows saving the words of a restored profile, whatever they came from: `recover`. `state` is `null` before it
 *  starts. */
function useRecovery() {
  const [state, setState] = useState<RecoveryState | null>(null);
  const { what, run } = useAction();
  async function start() {
    const op = nextOp();
    setState({ step: 'running', op });
    const report = await run(() => api.recover(op));
    // On failure the seed is already stored and the session open: the recovery stays pending.
    setState(report ? { step: 'report', report } : { step: 'failed' });
  }
  return { state, what, start, setReport: (report: RecoveryReport) => setState({ step: 'report', report }) };
}

interface RecoveringProps {
  state: RecoveryState;
  what: string | null;
  events: CoreEvents;
  onReport: (report: RecoveryReport) => void;
  onDone: () => void;
}

function Recovering({ state, what, events, onReport, onDone }: RecoveringProps) {
  const s = t().onboarding.welcome.restore;
  if (state.step === 'report') {
    return (
      <Portada paso="informe">
        <RecoveryResult report={state.report} onDone={onDone} />
      </Portada>
    );
  }
  if (state.step === 'failed') {
    return (
      <Portada paso="reintento">
        <h1 className="nm-portada__titulo nm-portada__titulo--s">{s.notFinished}</h1>
        <RecoveryRetry message={what} onReport={onReport} />
      </Portada>
    );
  }
  // `recover` running: the stage is the one the core sends; until the first, the search one (it is what it does).
  const parts = progressParts(events.progress[state.op] ?? { stage: 'recovering', n: 0 });
  return (
    <Portada paso="progreso">
      <h1 className="nm-portada__titulo nm-portada__titulo--s">{s.recoveringTitle}</h1>
      <p>{s.recoveringText}</p>
      <Progreso stage={parts.stage} note={parts.note ?? undefined} />
    </Portada>
  );
}

function Restore({ events, onBack, onDone }: { events: CoreEvents; onBack: () => void; onDone: () => void }) {
  const [phrase, setPhrase] = useState('');
  const [name, setName] = useState('');
  const { busy, error, code, run } = useAction();
  const recovery = useRecovery();

  async function submit(password: string) {
    const ok = await run(async () => {
      await api.restoreSeed(phrase, password, name);
      return true;
    });
    // If it fails (a typo in the phrase) what was typed is kept to correct it; on leaving the screen it is discarded.
    // If it succeeds, out of React as soon as possible (PasswordPair clears the passwords), BEFORE `recover`.
    if (!ok) return;
    setPhrase('');
    await saveProfileName(name);
    await recovery.start();
  }

  const s = t().onboarding.welcome.restore;
  if (recovery.state !== null) {
    return <Recovering state={recovery.state} what={recovery.what} events={events} onReport={recovery.setReport} onDone={onDone} />;
  }
  // An invalid phrase belongs to the phrase field; the rest goes apart. If some word does not exist, which one is said (from
  // what is typed now); otherwise the whole phrase fails (order, word count) and the general notice applies.
  const phraseError = code === 'invalidPhrase' ? (phraseProblem(phrase) ?? error) : null;
  const phraseField = (
    <>
      <Campo label={s.phrase} multiline value={phrase} onChange={setPhrase} help={seedWordCount(phrase)} error={phraseError} autoFocus />
      <ProfileNameField value={name} onChange={setName} />
    </>
  );
  return (
    <Portada paso="restaurar">
      <Back
        onBack={() => {
          setPhrase('');
          onBack();
        }}
        disabled={busy}
      />
      <h1 className="nm-portada__titulo nm-portada__titulo--s">{s.title}</h1>
      <p>{s.text}</p>
      <PasswordPair
        before={phraseField}
        name={name}
        label={s.password}
        blocked={phrase.trim() === '' || !nameServes(name)}
        busy={busy}
        submitLabel={s.submit}
        busyLabel={s.busy}
        onSubmit={submit}
      />
      <ErrorAviso message={phraseError ? null : error} />
    </Portada>
  );
}

interface WithPasskeyProps {
  step: NextStep;
  device: PasskeyDevice;
  events: CoreEvents;
  onBack: () => void;
  onDone: () => void;
}

/** Creating or restoring with a passkey: the name and the password first, and then the phone or the security key, which
 *  ends it. Nothing is written to disk before it answers. The password is kept while it is asked, to try again without
 *  typing it; the core only leaves here the number of its draft (`passkey.ts`). */
function WithPasskey({ step, device, events, onBack, onDone }: WithPasskeyProps) {
  const creating = step === 'create';
  const [told, setTold] = useState(creating);
  const [name, setName] = useState('');
  // `null`: the passkey is not being asked for.
  const [password, setPassword] = useState<string | null>(null);
  const [refused, setRefused] = useState<unknown>(null);
  // Cancelled here with the window of Windows open: it may stay.
  const [windowLeft, setWindowLeft] = useState(false);
  const recovery = useRecovery();
  const s = t().onboarding.welcome;
  if (!told) return <PasskeyIntro device={device} onBack={onBack} onNext={() => setTold(true)} />;
  if (recovery.state !== null) {
    return <Recovering state={recovery.state} what={recovery.what} events={events} onReport={recovery.setReport} onDone={onDone} />;
  }
  if (password !== null) {
    const save = async (draft: number) => {
      await (creating ? api.createSeed(draft, password, name) : api.restoreDraft(draft, password, name));
      setPassword('');
      await saveProfileName(name);
    };
    return (
      <Portada paso="codigo">
        <PasskeyCode
          device={device}
          ask={() => (creating ? api.passkeyCreate(name, device) : api.passkeyRead(device))}
          save={save}
          saving={creating ? s.showPhrase.busy : s.restore.busy}
          done={() => (creating ? onDone() : void recovery.start())}
          back={(error) => {
            setPassword(null);
            setRefused(error);
          }}
          onCancel={(asked) => {
            setPassword(null);
            setWindowLeft(asked && device === 'key');
          }}
        />
      </Portada>
    );
  }
  return (
    <Portada paso="clave">
      <Back onBack={creating ? onBack : () => setTold(false)} disabled={false} />
      <h1 className="nm-portada__titulo nm-portada__titulo--s">{s.create.title}</h1>
      <p>{s.passkey.passwordText}</p>
      <PasswordPair
        before={<ProfileNameField value={name} onChange={setName} autoFocus />}
        name={name}
        label={s.create.password}
        blocked={!nameServes(name)}
        busy={false}
        submitLabel={creating ? s.create.submit : s.passkey.restoreSubmit}
        onSubmit={(chosen) => {
          setRefused(null);
          setWindowLeft(false);
          setPassword(chosen);
        }}
      />
      <ErrorAviso message={refused === null ? null : describeError(refused)} />
      <ErrorAviso tone="atencion" message={windowLeft ? s.passkey.key.closeWindow : null} />
    </Portada>
  );
}

/** Before restoring with a passkey: what the phone or the security key will ask for. */
function PasskeyIntro({ device, onBack, onNext }: { device: PasskeyDevice; onBack: () => void; onNext: () => void }) {
  const title = useTitleFocus();
  const s = t().onboarding.welcome.passkey;
  return (
    <Portada paso="aviso-passkey">
      <Back onBack={onBack} disabled={false} />
      <h1 ref={title} tabIndex={-1} className="nm-portada__titulo nm-portada__titulo--s">
        {s.introTitle}
      </h1>
      <p>{s.introText[device]}</p>
      <button type="button" className={PRIMARY} onClick={onNext}>
        {s.continue}
      </button>
    </Portada>
  );
}

interface MenuProps {
  onCreate: () => void;
  onRestore: () => void;
  onAccounts: () => void;
  /** The list read before switching to this profile, so the box paints with it at once. It is read again anyway. */
  initial?: AccountView[] | null;
}

function Menu({ onCreate, onRestore, onAccounts, initial }: MenuProps) {
  // In a new account ("Nuevo perfil"), the arrow back to the others. Not on a first install. `undefined`: the list
  // has not answered yet (`null`: it failed, no arrow).
  const [accounts, setAccounts] = useState<AccountView[] | null | undefined>(initial);
  useEffect(() => {
    let cancelled = false;
    api.listAccounts().then(
      (list) => !cancelled && setAccounts(list),
      // A failed read keeps a list already known.
      () => !cancelled && setAccounts((known) => known ?? null),
    );
    return () => {
      cancelled = true;
    };
  }, []);
  const s = t().onboarding.welcome.menu;
  // The box stays empty until it is known whether the arrow goes: then it enters with its fade, so the title does not
  // jump down when the arrow arrives (the list is local and answers at once).
  if (accounts === undefined) return <Portada paso="menu-espera">{null}</Portada>;
  return (
    <Portada paso="menu">
      {hasOtherAccounts(accounts) && <Back onBack={onAccounts} disabled={false} label={t().onboarding.accounts.backToAccounts} />}
      <h1 className="nm-portada__titulo">{s.title}</h1>
      <p>{s.text}</p>
      <div className="nm-pila nm-pila--s">
        <button type="button" className={PRIMARY} onClick={onCreate}>
          {s.create}
        </button>
        <button type="button" className={SECONDARY} onClick={onRestore}>
          {s.restore}
        </button>
      </div>
    </Portada>
  );
}

type OptionIcon = 'word-list' | 'fingerprint' | 'qr' | 'security-key';

interface OptionRowProps {
  icon: OptionIcon;
  words: { title: string; text: string };
  /** Why it cannot be chosen now. */
  off: string | null;
  onPick: () => void;
}

/** What cannot be chosen now says why in place of its text, and stays reachable with the keyboard to be read. */
function OptionRow({ icon, words, off, onPick }: OptionRowProps) {
  return (
    <li className="nm-cuentas__fila">
      <button type="button" className="nm-cuenta" aria-disabled={off !== null || undefined} onClick={() => off === null && onPick()}>
        <Icon name={icon} size={20} className="nm-cuenta__icono" />
        <span className="nm-cuenta__txt">
          <span className="nm-cuenta__nombre">{words.title}</span>
          <span className="nm-cuenta__fecha">{off ?? words.text}</span>
        </span>
      </button>
    </li>
  );
}

interface OptionStepProps<T> {
  step: NextStep;
  passkey: PasskeyDevices;
  onPick: (option: T) => void;
  onBack: () => void;
}

const METHOD_ICON: Record<AccessMethod, OptionIcon> = { phrase: 'word-list', passkey: 'fingerprint' };

/** How to open the profile on any device, before creating or restoring it; skipped when there is only one method. */
function MethodStep({ step, passkey, onPick, onBack }: OptionStepProps<AccessMethod>) {
  const title = useTitleFocus();
  const s = t().onboarding.welcome.method;
  const why = passkeyOff(passkey);
  return (
    <Portada paso="metodo">
      <Back onBack={onBack} disabled={false} />
      <h1 ref={title} tabIndex={-1} className="nm-portada__titulo nm-portada__titulo--s">
        {step === 'create' ? s.createTitle : s.restoreTitle}
      </h1>
      <ul className="nm-cuentas">
        {accessMethods(passkey).map((method) => (
          <OptionRow
            key={method}
            icon={METHOD_ICON[method]}
            words={s.methods[method]}
            off={method === 'passkey' && why !== null ? s.passkeyOff[why] : null}
            onPick={() => onPick(method)}
          />
        ))}
      </ul>
    </Portada>
  );
}

const DEVICE_ICON: Record<PasskeyDevice, OptionIcon> = { phone: 'qr', key: 'security-key' };

/** Where the passkey is, or will be; skipped when there is only one place. */
function DeviceStep({ step, passkey, onPick, onBack }: OptionStepProps<PasskeyDevice>) {
  const title = useTitleFocus();
  const s = t().onboarding.welcome.device;
  const why = phoneOff(passkey);
  return (
    <Portada paso="dispositivo">
      <Back onBack={onBack} disabled={false} />
      <h1 ref={title} tabIndex={-1} className="nm-portada__titulo nm-portada__titulo--s">
        {step === 'create' ? s.createTitle : s.restoreTitle}
      </h1>
      <ul className="nm-cuentas">
        {passkeyDevices(passkey).map((device) => (
          <OptionRow
            key={device}
            icon={DEVICE_ICON[device]}
            words={s.devices[device]}
            off={device === 'phone' && why !== null ? s.phoneOff[why] : null}
            onPick={() => onPick(device)}
          />
        ))}
      </ul>
    </Portada>
  );
}

/** Account 1 of a first run (`asksNetwork`): the first step of creating or restoring is its network, the same step as
 *  "Nuevo perfil" (Local checked where it can work, so the local demo is one "Continuar" away). "Continuar" saves it:
 *  on the network it is open on the profile stays open and `onDone` goes on into `next`, on another network it opens
 *  again on it and its front screen goes straight into `next` (`continueWith`). "Volver": the front screen, with
 *  nothing saved. */
function NetworkStep({ next, onBack, onDone }: { next: NextStep; onBack: () => void; onDone: () => void }) {
  return (
    <Portada paso="perfil-nuevo">
      <NewProfile onBack={onBack} onDone={onDone} next={next} />
    </Portada>
  );
}

type Mode = 'menu' | 'create' | 'restore';

/** The account list on the front screen, and from its "+" the "Nuevo perfil" step. Also for `App` when the account is
 *  open in another window. */
interface AccountsScreenProps {
  onBack: () => void;
  notice?: unknown;
  /** The list already read, so the rows are there from the first frame (`undefined`: the list reads it). */
  initial?: AccountView[];
}

export function AccountsScreen({ onBack, notice = null, initial }: AccountsScreenProps) {
  const [adding, setAdding] = useState(false);
  // The last list known, so coming back from "Nuevo perfil" paints the rows at once too.
  const [known, setKnown] = useState(initial);
  // Back from "Nuevo perfil": the list puts focus on its "+" again.
  const [returned, setReturned] = useState(false);
  return (
    <Portada paso={adding ? 'perfil-nuevo' : 'cuentas'}>
      {adding ? (
        <NewProfile
          onBack={() => {
            setReturned(true);
            setAdding(false);
          }}
          onDone={onBack}
        />
      ) : (
        <AccountChooser
          onLeave={onBack}
          onNew={() => setAdding(true)}
          focusNew={returned}
          notice={notice}
          initial={known}
          onList={setKnown}
        />
      )}
    </Portada>
  );
}

/** The front screen. One opening of it (this mount): its night makes its entrance once (`nightOpening.ts`), whatever
 *  step shows first, except right after switching profile (no opening, `null`). */
export function Welcome(props: Props) {
  const switched = useSwitchedIn();
  const [opening] = useState(() => (switched ? null : {}));
  return (
    <NightOpening.Provider value={opening}>
      <WelcomeStep {...props} />
    </NightOpening.Provider>
  );
}

function WelcomeStep({ status, events, onDone, chooser, onChooser, notice = null, menuAccounts, chooserAccounts, next = null }: Props) {
  const [mode, setMode] = useState<Mode>(next ?? 'menu');
  // Creating or restoring was clicked on a profile with no network yet: its network goes first.
  const [asking, setAsking] = useState<NextStep | null>(null);
  const [picked, setPicked] = useState<AccessMethod | null>(null);
  const [device, setDevice] = useState<PasskeyDevice | null>(null);
  // Asked until everything is chosen.
  const choosing = picked === null || (picked === 'passkey' && device === null);
  const passkey = usePasskeyAvailability(!chooser && !status.hasSeed && choosing);
  const only = passkey === null ? null : onlyOption(accessMethods(passkey));
  const onlyDevice = passkey === null ? null : onlyOption(passkeyDevices(passkey));
  const method = picked ?? only;
  const toMenu = () => setMode('menu');
  // Back from the first step of a method: to choosing it, or to the menu if there was nothing to choose.
  const back = () => {
    setPicked(null);
    if (only !== null) toMenu();
  };
  const pick = (chosen: AccessMethod) => {
    setPicked(chosen);
    // The only place there is.
    setDevice(chosen === 'passkey' ? onlyDevice : null);
  };
  // Back from the first step with a passkey: to choosing its place, or the method if there was nothing to choose.
  const backToDevice = () => {
    setDevice(null);
    if (onlyDevice !== null) back();
  };
  const start = (step: NextStep) => (asksNetwork(status) ? setAsking(step) : setMode(step));
  if (chooser) return <AccountsScreen onBack={() => onChooser(false)} notice={notice} initial={chooserAccounts} />;
  if (status.hasSeed) return <Unlock onDone={onDone} onAccounts={() => onChooser(true)} />;
  if (asking !== null) {
    const chosen = () => {
      setAsking(null);
      setMode(asking);
      // The status again, now with its network saved.
      onDone();
    };
    return <NetworkStep next={asking} onBack={() => setAsking(null)} onDone={chosen} />;
  }
  if (mode !== 'menu' && method === null) {
    // Empty until it is known what to offer: the core answers at once.
    if (passkey === null) return <Portada paso="metodo-espera">{null}</Portada>;
    return <MethodStep step={mode} passkey={passkey} onPick={pick} onBack={toMenu} />;
  }
  if (mode !== 'menu' && method === 'passkey' && passkey !== null) {
    if (device === null) return <DeviceStep step={mode} passkey={passkey} onPick={setDevice} onBack={back} />;
    return <WithPasskey step={mode} device={device} events={events} onBack={backToDevice} onDone={onDone} />;
  }
  if (mode === 'create') return <Create onBack={back} onDone={onDone} />;
  if (mode === 'restore') return <Restore events={events} onBack={back} onDone={onDone} />;
  return (
    <Menu
      onCreate={() => start('create')}
      onRestore={() => start('restore')}
      onAccounts={() => onChooser(true)}
      initial={menuAccounts}
    />
  );
}
