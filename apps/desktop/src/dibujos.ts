// The animated drawings (components/dibujos/, styles/dibujos.css): which one goes where, and the rules around them.
// Pure, so it can be tested with `node --test`. Always night (also in the light theme),
// one drawing per front-screen step in the night panel, and inside the unlocked mailbox a setting can turn the big
// drawings off (`Prefs.drawings`: then the empty states show them still and nothing appears on sending).
import type { AfterSend } from './compose.ts';
import type { EmptyState } from './inbox.ts';
import type { Drawings } from './prefs.ts';

/** Every drawing of the app. */
export const DRAWINGS = ['arranque', 'elegir', 'frase', 'restaurar', 'clave', 'nombre', 'recuperando', 'primera', 'enviado', 'vacia'] as const;
export type DrawingId = (typeof DRAWINGS)[number];

/** The drawing of each front-screen step (`paso` of `Portada`, Welcome.tsx). The step that waits for its content
 *  ("menu-espera") already carries the drawing of the step it becomes, so it does not change under the box. Choosing the
 *  method ("metodo") and where the passkey is kept ("dispositivo") keep the menu's, and asking for the passkey ("codigo"), the password's. Steps not listed (the profile list, "Nuevo perfil", the recovery result) keep the night of the brand (`Noche`). */
export const FRONT_DRAWINGS: Readonly<Record<string, DrawingId>> = {
  // Create or restore: one new light, one that comes back.
  menu: 'elegir',
  'menu-espera': 'elegir',
  metodo: 'elegir',
  'metodo-espera': 'elegir',
  dispositivo: 'elegir',
  // The 24 words just made.
  frase: 'frase',
  // The single step where the profile name and the password are chosen.
  clave: 'nombre',
  codigo: 'nombre',
  // Typing the 24 words to restore.
  restaurar: 'restaurar',
  // Before restoring with a passkey.
  'aviso-passkey': 'restaurar',
  // "Desbloquea NightMail": yours, sheltered in the grass.
  desbloquear: 'clave',
  // "Recuperando tus direcciones": your addresses come back one by one.
  progreso: 'recuperando',
};

/** The drawing of a front-screen step, or `null` for the brand's night. */
export function frontDrawing(step: string | undefined): DrawingId | null {
  return step !== undefined && Object.hasOwn(FRONT_DRAWINGS, step) ? FRONT_DRAWINGS[step] : null;
}

/** The empty inbox's drawing: with no address yet ("Crea tu primera dirección"), one that leaves yours; otherwise the
 *  calm night (the brand's illustration, now moving). */
export function emptyDrawing(kind: EmptyState['kind']): 'primera' | 'vacia' {
  return kind === 'primer-uso' ? 'primera' : 'vacia';
}

/** Is the default of the drawings setting on? On Windows yes (WebView2 paints with the GPU); elsewhere (WebKitGTK on
 *  Linux paints every frame on the CPU) off. The webview on Windows always says "Windows" in its user agent. */
export const isWindows = (userAgent: string): boolean => /\bWindows\b/.test(userAgent);

/** How long the startup drawing ("Abriendo NightMail...") stays at least: its whole entrance (the lantern lights up,
 *  the wings open, the far points appear), also when everything is read at once. Then its lantern flies on. */
export const STARTUP_DRAWING_MS = 700;

/** How long the "sent" drawing stays: its flight (arriving at 2.9 s) and the ring of the window that receives it. */
export const SENT_DRAWING_MS = 5000;

/** After sending: the drawing shows when the message went out (`list`) or was accepted and waits for its turn (`turn`,
 *  now the usual case) and the drawings are on. Not when it failed to leave (`sent`: it opens in Enviados with the reason). */
export function showSentDrawing(drawings: Drawings, outcome: AfterSend): boolean {
  return drawings === 'on' && (outcome === 'list' || outcome === 'turn');
}

/** The "sent" drawing's countdown: it runs from `start` (ms) while the window is in view and stops while it is hidden
 *  (`data-oculta`, like the drawing itself and its fade), so nothing of it is spent unseen. */
export interface Countdown {
  /** What is left at `now`: never negative, never more than `ms` (a clock that goes back gives nothing). */
  left(now: number): number;
  /** The window went still: what ran until `now` counts, the rest waits. */
  pause(now: number): void;
  /** In front again: it runs from `now`. */
  resume(now: number): void;
}

export function sentCountdown(start: number, ms: number = SENT_DRAWING_MS): Countdown {
  let used = 0;
  let since: number | null = start;
  const ran = (now: number) => (since === null ? 0 : Math.max(0, now - since));
  return {
    left: (now) => Math.max(0, ms - used - ran(now)),
    pause(now) {
      used += ran(now);
      since = null;
    },
    resume(now) {
      since ??= now;
    },
  };
}
