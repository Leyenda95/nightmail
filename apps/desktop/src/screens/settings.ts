// The options of the Settings page: the text of each. Kept apart from `Settings.tsx` so it can be tested with
// `node --test` that no option of `prefs.ts` is missing (oxlint: `only-export-components`).
// They are functions and not constants: texts come from the language of that moment (no `t()` at load).
import type { PrivacyMode } from '../bindings/PrivacyMode.ts';
import type { UploadStatus } from '../bindings/UploadStatus.ts';
import { isWindows } from '../dibujos.ts';
import { formatPercent } from '../format.ts';
import { t } from '../i18n/index.ts';
import { LOCALES, SIZES, type Background, type FixedSize, type Layout, type Locale, type Size, type Theme } from '../prefs.ts';

export interface Choice<T extends string> {
  value: T;
  title: string;
  /** Only where the title is not enough to decide (the privacy modes). */
  text?: string;
  /** Language of the title if it is not the interface's (each language is written in its own), for the screen reader. */
  lang?: Locale;
}

/** One language for each of `LOCALES`, with its name written in that language (whatever the interface's). */
export function languageChoices(): readonly Choice<Locale>[] {
  const names = t().settings.languageNames;
  return LOCALES.map((locale) => ({ value: locale, title: names[locale], lang: locale }));
}

export function layoutChoices(): readonly Choice<Layout>[] {
  const s = t().settings.layout;
  return [
    { value: 'tres', title: s.three },
    { value: 'dos', title: s.two },
  ];
}

export function themeChoices(): readonly Choice<Theme>[] {
  const s = t().settings.theme;
  return [
    { value: 'sistema', title: s.system },
    { value: 'claro', title: s.light },
    { value: 'oscuro', title: s.dark },
  ];
}

/** What is behind the sidebar: the landscape, or nothing. */
export function backgroundChoices(): readonly Choice<Background>[] {
  const s = t().settings.background;
  return [
    { value: 'con', title: s.with },
    { value: 'sin', title: s.without },
  ];
}

/** `glass`: this window lets what is behind it show through (`data-nm-ventana="propia"` on `<html>`); without it, "Sin
 *  fondo" is a plain colour, and the text says so. */
export const backgroundHelp = (glass: boolean): string => (glass ? t().settings.background.glass : t().settings.background.plain);

/** One option per size of `SIZES`: changing the list there is enough. "Automático" says how much it is now (`applied`). */
export function sizeChoices(applied: FixedSize): readonly Choice<Size>[] {
  return SIZES.map((size) => ({
    value: size,
    title: size === 'auto' ? t().settings.size.automatic(formatPercent(Number(applied))) : formatPercent(Number(size)),
  }));
}

/** The open profile's privacy mode (`get_privacy_mode`): «Privado» first (the default and the recommended one). */
export function privacyChoices(): readonly Choice<PrivacyMode>[] {
  const s = t().settings.privacy;
  return [
    { value: 'private', ...s.private },
    { value: 'maximum', ...s.maximum },
  ];
}

/** How the last «Subir todo ahora» seen on the page ended: `null` while none ended under its eyes. */
export type UploadEnd = 'done' | 'partial' | 'wait' | null;

/** How a run ended, from its own turns (not from what waits now): the server asked to wait, some address's turn left
 *  something behind, or everything went up. */
export const uploadEnd = (status: UploadStatus): UploadEnd =>
  status.serverWait ? 'wait' : status.left > 0 ? 'partial' : 'done';

/** Whether «Subir todo ahora» can be pressed: something waits and no run is under way (the core refuses it while the
 *  profile is locked, and starts nothing new while one runs). */
export const canUploadAll = (status: UploadStatus | null): boolean =>
  status !== null && !status.running && status.sent + status.changes > 0;

/** The «Subir todo ahora» line of the section «Privacidad» (`upload_status`): the address being uploaded while it runs,
 *  how the run seen on the page ended, or else what is still waiting. */
export function uploadLine(status: UploadStatus, ended: UploadEnd): string {
  const s = t().settings.privacy.upload;
  const waiting = status.sent + status.changes > 0;
  const total = Math.max(status.total, 1);
  if (status.running) return status.preparing ? s.preparing : s.progress(Math.min(status.done + 1, total), total);
  if (!waiting) return ended === 'done' ? s.done : s.nothing;
  if (ended === 'wait') return s.wait;
  return ended === 'partial' ? s.partial(status.left) : s.waiting(status.sent, status.changes, status.addresses);
}

/** Whether the taskbar number setting is offered: only on Windows, where `set_taskbar_badge` does something (it is a no-op
 *  elsewhere). The webview there (WebView2) always says "Windows" in its user agent; WebKitGTK says "Linux". */
export const offersTaskbarBadge = (userAgent: string): boolean => isWindows(userAgent);
