# Sidebar landscapes

What is seen, blurred, behind the app's sidebar with the setting "With background": `sierra.svg` in the dark theme and
`alba.svg` in the light one. They are original drawings, released under the same licence as the rest of the project.

The app uses the pictures `apps/desktop/src/assets/paisaje-*.webp`, not these files. After changing a drawing:

```sh
node design/landscapes/tools/render.mjs <path to a Chromium>
```

The veils that lie over them and the colours of the text are brand tokens (`--nm-velo-*`, `--nm-cristal-*` in
`design/brand/tools/identity.py`). `apps/desktop/test/glass.test.ts` checks that the text still reads over every colour
of the drawings.
