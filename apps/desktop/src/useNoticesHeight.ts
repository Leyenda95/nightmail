// The strip of notices of the main view goes under the top row of the view in front, whose content starts below it.
import { useEffect, useRef } from 'react';

/** Keeps the strip's height in the main column as `--nm-avisos`, which the views use (app.css). Set by hand: a notice
 *  appearing, wrapping or leaving repaints nothing else. Returns the refs of both. */
export function useNoticesHeight() {
  const main = useRef<HTMLElement>(null);
  const notices = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const strip = notices.current;
    if (!strip) return undefined;
    // It reports before the next paint, also the first time; without notices the strip is not shown and measures 0.
    const observer = new ResizeObserver(() => main.current?.style.setProperty('--nm-avisos', `${strip.offsetHeight}px`));
    observer.observe(strip);
    return () => observer.disconnect();
  }, []);
  return { main, notices };
}
