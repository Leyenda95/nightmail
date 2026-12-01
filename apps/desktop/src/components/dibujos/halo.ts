// What the pieces of the drawings (`piezas.tsx`) share that is not a component, apart so oxlint's
// `only-export-components` holds: the id of the halo gradient of the drawing being painted (one per drawing, `useId`,
// like `Noche.tsx`) and the inline timing of a beat.
import { createContext, useContext, type CSSProperties } from 'react';

export const HaloId = createContext('');

/** The fill of a halo: the gradient of the drawing it is in. */
export function useHalo(): string {
  return `url(#${useContext(HaloId)})`;
}

/** A slow beat of `period` seconds that starts `delay` seconds in (negative: already under way). */
export type Beat = readonly [period: number, delay?: number];

/** The inline timing of a beat (the rest is `.dn-late`, styles/dibujos.css). */
export function beatStyle(beat: Beat | undefined): CSSProperties | undefined {
  return beat && { animationDuration: `${beat[0]}s`, animationDelay: `${beat[1] ?? 0}s` };
}
