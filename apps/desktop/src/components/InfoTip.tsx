// "i" icon with a short explanation that appears on hover or when reached by keyboard. The button can be focused
// and the explanation is its accessible description (`aria-describedby`): a screen reader reads it without opening anything.
// Escape hides it without removing focus from the button, also if the mouse opened it (useTip.ts).
import { Icon } from './Icon.tsx';
import { useTip } from './useTip.ts';

interface Props {
  /** Accessible text of the button, e.g. "Qué es un bono". */
  label: string;
  /** The explanation. */
  text: string;
}

export function InfoTip({ label, text }: Props) {
  const tip = useTip();
  return (
    <span {...tip.wrapper}>
      <button type="button" className="nm-info__boton" aria-label={label} {...tip.target}>
        <Icon name="info-circle" className="nm-ic" />
      </button>
      <span role="tooltip" id={tip.id} className="nm-info__texto">
        {text}
      </span>
    </span>
  );
}
