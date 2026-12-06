// A balance that counts its way to a new value (`useCountTo`). While it counts, the moving digits are only for the eye
// and the screen reader reads the final value at once.
import { useCountTo } from '../countTo.ts';

interface Props {
  /** The amount in base units (a decimal string). */
  value: string;
  /** How it is written ("100 NightMail tokens"); also each frame of the count. */
  format: (units: string) => string;
  /** The view is hidden: no count, the new value at once. */
  still?: boolean;
}

export function Cifra({ value, format, still = false }: Props) {
  const { text, moving } = useCountTo(value, format, still);
  if (!moving) return <>{text}</>;
  return (
    <>
      <span aria-hidden="true">{text}</span>
      <span className="sr-only">{format(value)}</span>
    </>
  );
}
