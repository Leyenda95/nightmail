// Checkbox: the rows and the "choose all" of the mail lists, and the confirmation of the recovery phrase.
import { useEffect, useRef, type ReactNode } from 'react';
import { classes } from '../pieces.ts';
import type { AllState } from '../selection.ts';
import { Icon } from './Icon.tsx';

/** Hand-drawn checkbox (the base stylesheet leaves the native one transparent): the native one stays on top, for the click and the
 *  screen reader (checked or "half", `indeterminate`). `onChange` receives whether Shift was held (range). */
export function Casilla({ state, label, id, focusable = true, className, onChange, children }: {
  state: AllState;
  label: string;
  id?: string;
  focusable?: boolean;
  className?: string;
  onChange: (shift: boolean) => void;
  children?: ReactNode;
}) {
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (ref.current) ref.current.indeterminate = state === 'some';
  }, [state]);
  return (
    <label className={classes('nm-casilla', className)}>
      <span className={classes('nm-casilla__caja', state !== 'none' && 'nm-casilla__caja--si')}>
        <input
          ref={ref}
          id={id}
          type="checkbox"
          tabIndex={focusable ? undefined : -1}
          checked={state === 'all'}
          aria-label={label}
          onChange={(e) => onChange((e.nativeEvent as MouseEvent).shiftKey === true)}
        />
        {state !== 'none' && <Icon name={state === 'some' ? 'minus' : 'checkmark'} className="nm-ic" />}
      </span>
      {children}
    </label>
  );
}
