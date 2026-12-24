// "i" icon with a short explanation that appears on hover or when reached by keyboard. The button can be focused
// and the explanation is its accessible description (`aria-describedby`): a screen reader reads it without opening anything.
// Escape hides it without removing focus from the button, also if the mouse opened it (useTip.ts).
// `inline`: the explanation opens under the text, inside the same block, instead of floating above it. For a notice in
// the strip at the top (it would float out of the window, and the strip scrolls, so it would be clipped).
import { classes } from '../pieces.ts';
import { Icon } from './Icon.tsx';
import { useTip } from './useTip.ts';

interface Props {
  /** Accessible text of the button, e.g. "Qué es un bono". */
  label: string;
  /** The explanation. */
  text: string;
  /** The explanation opens in the flow, under the text (see above). */
  inline?: boolean;
}

export function InfoTip({ label, text, inline = false }: Props) {
  const tip = useTip();
  return (
    <span {...tip.wrapper} className={classes(tip.wrapper.className, inline && 'nm-info--en-linea')}>
      {/* A click focuses the button also where the webview does not (WebKit): the explanation stays open after it. */}
      <button type="button" className="nm-info__boton" aria-label={label} onClick={(e) => e.currentTarget.focus()} {...tip.target}>
        <Icon name="info-circle" className="nm-ic" />
      </button>
      <span role="tooltip" id={tip.id} className="nm-info__texto">
        {text}
      </span>
    </span>
  );
}
