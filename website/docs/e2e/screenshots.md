# Visual tests

`matchScreenshot` renders the page on CPU (Blitz renderer) in-browser and compares pixels against a baseline PNG, short-circuiting without rasterization when the display-list `sceneHash` matches. Bundled `@povio/pyro` binaries enable rendering; custom builds require the `render` feature ([Rendering](/guide/rendering)).

```ts
import { css, label, matchScreenshot, screenshotMatchers } from '@povio/pyro';

await page.run([
  label('New todo').fill('Buy milk'),
  matchScreenshot('home-filled'),                    // viewport
  css('form').matchScreenshot('todo-form'),          // element box
  matchScreenshot('home-full', { fullPage: true }),  // full document
]);

const result = await page.matchScreenshot('dashboard', { maxDiffPixels: 20 });
expect.extend(screenshotMatchers);
await expect(page).toMatchScreenshot('home');
```

Names allow letters, digits, `.`, `-`, `_`, `@`, `/` (no `..`).

## Options

| Option | Default | Description |
| --- | --- | --- |
| `threshold` | `0` | Per-channel tolerance (`0`–`1`) |
| `maxDiffPixels` / `maxDiffPixelRatio` | `0` / — | Allowed differing pixel count or fraction (`0`–`1`) |
| `clip` | — | Document CSS-px rect `{ x, y, width, height }` (exclusive with `fullPage`/element) |
| `fullPage` | `false` | Capture full document height (exclusive with `clip`/element) |
| `dir` | `__screenshots__` beside test file | Baseline directory (resolved from call stack) |
| `timeout` | step default | Render timeout in ms |

## Baselines, updates & mismatches

| Artifact | Purpose |
| --- | --- |
| `<dir>/<name>.png` & `<name>.json` | Baseline PNG and `{ sceneHash, width, height }`; commit both |
| `<dir>/<name>.actual.png` & `<name>.diff.png` | Written on mismatch (red diff); auto-removed on pass (gitignore `*.actual.png` / `*.diff.png`) |

- **Missing baseline:** Writes the first missing PNG/JSON and **fails** the test (`the baseline did not exist; wrote ...`).
- **Update mode:** Rewrites all reached baselines via `PYRO_UPDATE_SNAPSHOTS=1` (`true`\|`all`\|`changed`), `bun test -u` (`--update-snapshots`), or `pyro e2e -u`.
- **Mismatch error:** Throws `ScreenshotMismatchError` with `e.result` (`ScreenshotResult`: `name`, `pass`, `hashHit`, `recorded`, `diffPixels`, `sceneHash`, `width`, `height`, `ms`, `files: { baseline, actual, diff }`; also in `r.screenshots[name]`).

## Capture scope & OS baselines

- **Captured:** Live DOM + stylesheets, form input/textarea/select state, window scroll, viewport/DSF, loaded images/web fonts (mocks apply).
- **Not captured:** `<canvas>`/`<video>` pixels, `<iframe>` contents, non-window element scroll offsets, `:hover`/`:focus` styles, text caret, running animations. Pixels come from Blitz, not Chromium.
- **OS font differences:** System fonts differ across macOS and Linux. Load web fonts or store per-OS baselines (record Linux baselines on CI's OS image; see [CI recipes](/e2e/ci#screenshot-baselines) and [Visual regression in CI](/recipes/e2e-visual-regression-ci)):

```ts
const dir = join(import.meta.dir, '__screenshots__', process.platform);
await page.run([matchScreenshot('home', { dir })]);
```

Pass `args: ['--hyphen-digit-breaks', 'on']` on `pyro serve` if you need Chrome-compatible line breaks between hyphens and digits. For Playwright's `toHaveScreenshot()`, see [Screenshots and snapshots](/playwright/snapshots).
