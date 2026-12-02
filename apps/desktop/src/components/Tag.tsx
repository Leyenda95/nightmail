// Small label: the kind of an address ("Buzón", "Alias") or the state of a bono ("confirmado", "pendiente").
// The tone only accompanies: the text says the state. With `tip`, an explanation appears on hover or with keyboard focus,
// like the "i" (InfoTip.tsx): the tag can then be focused and the explanation is its accessible description.
import type { ReactNode } from 'react';
import { classes, tagClass, type TagTone } from '../pieces.ts';
import { useTip } from './useTip.ts';

interface Props {
  tone?: TagTone;
  /** An extra class, e.g. the spring of a fresh address's tag (app.css, `nm-tag--brota`). */
  className?: string;
  /** Explanation shown on hover or focus, e.g. "Creado el 14 nov". */
  tip?: string;
  children: ReactNode;
}

export function Tag({ tone, className, tip, children }: Props) {
  const cls = classes(tagClass(tone), className);
  if (tip !== undefined) return <TipTag className={cls} tip={tip}>{children}</TipTag>;
  return <span className={cls}>{children}</span>;
}

function TipTag({ className, tip, children }: { className: string; tip: string; children: ReactNode }) {
  const shown = useTip();
  return (
    <span {...shown.wrapper}>
      {/* Focusable so the keyboard reaches the explanation too (WCAG 1.4.13), and a button for screen readers, like the
          "i" of InfoTip: a plain text with focus is not announced as something to reach. */}
      <span role="button" className={classes(className, 'nm-tag--tip')} tabIndex={0} {...shown.target}>
        {children}
      </span>
      <span role="tooltip" id={shown.id} className="nm-info__texto">
        {tip}
      </span>
    </span>
  );
}
