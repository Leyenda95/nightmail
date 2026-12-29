// English texts of the `window` namespace: the buttons of the window's own bar (Windows), named as the system names them.
// Same shape as `es/window.ts`: `tsc -b` fails if a key is missing or extra.
import type { Messages } from '../index.ts';

export default {
  minimize: 'Minimize',
  maximize: 'Maximize',
  restore: 'Restore',
  close: 'Close',
} satisfies Messages['window'];
