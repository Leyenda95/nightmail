// The pieces of the Settings page: a group (a card) of rows, each with its name and one short line of help on the left
// and its control on the right: a switch, a small segmented control or a button. What does not fit in a line goes
// behind the "i" next to it. Where the control does not fit beside the text it goes under it, by itself (app.css).
// They only draw: what each setting does is in `Settings.tsx`.
import { useId, type ReactNode } from 'react';
import { InfoTip } from '../components/InfoTip.tsx';
import { t } from '../i18n/index.ts';
import type { Choice } from './settings.ts';

/** A line of help with, if there is more to say, the "i" that opens it. `name`: what it is about. `live`: it changes by
 *  itself, and the screen reader hears it. */
function Help({ id, name, text, more, live }: { id?: string; name: string; text: string; more?: string; live?: boolean }) {
  return (
    <p className="nm-renglon__ayuda">
      <span id={id} role={live ? 'status' : undefined}>
        {text}
      </span>
      {more && (
        <>
          {' '}
          <InfoTip label={t().settings.more(name)} text={more} />
        </>
      )}
    </p>
  );
}

export const Group = ({ children }: { children: ReactNode }) => <section className="nm-tarjeta nm-ajustes__grupo">{children}</section>;

/** The top of a group with a title of its own. `children`: what it has to say now (a notice, a job going on). */
export function GroupHead({ title, helpId, text, more, children }: { title: string; helpId?: string; text: string; more?: string; children?: ReactNode }) {
  return (
    <header className="nm-ajustes__cab">
      <h2 className="nm-tarjeta__titulo">{title}</h2>
      <Help id={helpId} name={title} text={text} more={more} />
      {children}
    </header>
  );
}

interface RowProps {
  name: string;
  text?: string;
  more?: string;
  /** The help says how it is now, and changes by itself. */
  live?: boolean;
  /** How the name is written: a label or a heading. */
  title: ReactNode;
  helpId?: string;
  /** How it is now (a line of its own under the help). */
  state?: ReactNode;
  control: ReactNode;
  /** Under the whole row: its notices and errors. */
  children?: ReactNode;
}

function Row({ name, text, more, live, title, helpId, state, control, children }: RowProps) {
  return (
    <div className="nm-renglon">
      <div className="nm-renglon__txt">
        {title}
        {text && <Help id={helpId} name={name} text={text} more={more} live={live} />}
        {state}
      </div>
      <div className="nm-renglon__control">{control}</div>
      <div className="nm-renglon__abajo">{children}</div>
    </div>
  );
}

/** Something to do, not a setting: its name is a heading. `level`: 3 inside a group with a title of its own. */
export function ActionRow({ name, level = 2, ...rest }: Omit<RowProps, 'title' | 'helpId'> & { level?: 2 | 3 }) {
  const Name = level === 2 ? 'h2' : 'h3';
  return <Row {...rest} name={name} title={<Name className="nm-renglon__nombre">{name}</Name>} />;
}

/** A setting that is on or off. `on` is `null` until it is read: no switch yet. While `busy` it does not answer, and it
 *  is not disabled, which would take the focus away. */
export function SwitchRow({ name, text, more, on, busy = false, onChange, children }: Pick<RowProps, 'name' | 'more' | 'children'> & { text: string; on: boolean | null; busy?: boolean; onChange: (on: boolean) => void }) {
  const id = useId();
  const helpId = useId();
  const control = on !== null && (
    <input
      id={id}
      type="checkbox"
      role="switch"
      className="nm-conmutador"
      aria-describedby={helpId}
      aria-busy={busy || undefined}
      checked={on}
      onChange={(e) => {
        if (!busy) onChange(e.target.checked);
      }}
    />
  );
  const title = (
    <label className="nm-renglon__nombre" htmlFor={id}>
      {name}
    </label>
  );
  return (
    <Row name={name} text={text} more={more} title={title} helpId={helpId} control={control}>
      {children}
    </Row>
  );
}

/** One of a few options: native radios (arrows and Tab for free) drawn as a single control. */
export function SegmentRow<T extends string>({ name, text, field, choices, value, onChange }: { name: string; text?: string; field: string; choices: readonly Choice<T>[]; value: T; onChange: (value: T) => void }) {
  const id = useId();
  const helpId = useId();
  const control = (
    <div role="radiogroup" className="nm-segmentos" aria-labelledby={id} aria-describedby={text ? helpId : undefined}>
      {choices.map((c) => (
        <label key={c.value} className="nm-segmento" lang={c.lang}>
          <input type="radio" name={field} checked={c.value === value} onChange={() => onChange(c.value)} />
          <span className="nm-segmento__txt">{c.title}</span>
        </label>
      ))}
    </div>
  );
  const title = (
    <p id={id} className="nm-renglon__nombre">
      {name}
    </p>
  );
  return <Row name={name} text={text} title={title} helpId={helpId} control={control} />;
}

/** Options whose text matters to choose: one under another, each with its title and a line. `busy`: as in `SwitchRow`. */
export function RadioRows<T extends string>({ name, field, choices, value, busy, onChange }: { name: string; field: string; choices: readonly Choice<T>[]; value: T; busy: boolean; onChange: (value: T) => void }) {
  return (
    <div role="radiogroup" className="nm-renglon nm-renglon--radios" aria-label={name} aria-busy={busy || undefined}>
      {choices.map((c) => (
        <label key={c.value} className="nm-eleccion nm-eleccion--fila">
          <input
            type="radio"
            name={field}
            checked={c.value === value}
            onChange={() => {
              if (!busy) onChange(c.value);
            }}
          />
          <span className="nm-eleccion__cuerpo">
            <span className="nm-eleccion__titulo">{c.title}</span>
            <span className="nm-eleccion__texto">{c.text}</span>
          </span>
        </label>
      ))}
    </div>
  );
}
