# Screenshots and snapshots

`toHaveScreenshot`, `toMatchSnapshot`, and `page.screenshot()` use Playwright's API and snapshot paths, rendered by Pyro's CPU renderer—re-baseline Chromium images once on migration.

```ts
await expect(page).toHaveScreenshot('home.png');
await expect(page).toHaveScreenshot('home-full.png', { fullPage: true });
await expect(page.getByRole('navigation')).toHaveScreenshot('nav.png', { maxDiffPixels: 20 });
```

## `toHaveScreenshot`

| Option | Default | Notes |
| --- | --- | --- |
| `threshold` | `0` | Per-channel color tolerance (`0`–`1`; Playwright's is `0.2` perceptual). |
| `maxDiffPixels` | `0` | Allowed differing pixels. |
| `maxDiffPixelRatio` | none | Allowed differing fraction (`maxDiffPixels` stricter limit wins). |
| `clip` | none | `{ x, y, width, height }` in CSS pixels. |
| `fullPage` | `false` | Capture full document instead of viewport. |
| `omitBackground` | `false` | Transparent default background. |
| `timeout` | `expect` timeout | Wait/retry budget. |

Configure defaults via `expect: { toHaveScreenshot: { maxDiffPixelRatio: 0.01 } }`. Unsupported options (`animations`, `caret`, `mask`, `maskColor`, `scale`, `stylePath`) fail in the browser (`unknown field ...`); `.not.toHaveScreenshot()` is unsupported. Images render at the context's `deviceScaleFactor` (HiDPI descriptors produce 2× baselines).

### Names and paths

Names must end in `.png` (arrays like `['nav', 'open.png']` create subdirectories; omitted names use title path + counter). Default path template:

```text
{snapshotDir}/{testFileDir}/{testFileName}-snapshots/{arg}{-projectName}{-snapshotSuffix}{ext}
```

Override with `snapshotPathTemplate` or `expect.toHaveScreenshot.pathTemplate` (supports all Playwright tokens relative to config dir; `testInfo.snapshotSuffix = ''` drops the OS suffix). Each `.png` gets a sibling `.json` holding the display-list hash—commit both so matching renders pass without rasterizing.

### Failures

Mismatches write `<name>-actual.png`, `<name>-expected.png`, and `<name>-diff.png` to `testInfo.outputDir` (`test-results/<test>/`). Missing baselines write the actual image and fail without retrying.

## Update modes

Set via `-u, --update-snapshots [mode]`, `updateSnapshots` config, or `$PYRO_UPDATE_SNAPSHOTS` (applies to `toHaveScreenshot`, `toMatchSnapshot`, and `toMatchAriaSnapshot`):

| Mode | Missing baseline | Mismatch |
| --- | --- | --- |
| `missing` (default without `-u`) | Written; test fails | Fails |
| `changed` (default with `-u` / plain `bun test -u`) | Written; passes | Rewritten; passes |
| `all` | Written; passes | Rewritten (including matches); passes |
| `none` | Fails | Fails |

## Re-baselining on migration

1. Generate baselines on your CI OS (`bunx pyro run -u all`)—OS fonts differ, so macOS and Linux need separate `-darwin`/`-linux` files.
2. Visually inspect the generated images, then commit both `.png` and `.json` files.
3. Run CI with `-u none` (or omit `-u`) so missing baselines fail.
4. During side-by-side migration, isolate baselines via `snapshotPathTemplate: '{testDir}/{testFilePath}-snapshots/{arg}-pyro-{platform}{ext}'`. For Chromium-style wrapping on hyphen-digit boundaries, pass `use: { pyro: { args: ['--hyphen-digit-breaks', 'on'] } }`.

## `toMatchSnapshot`

```ts
expect(await page.getByTestId('csv').textContent()).toMatchSnapshot('report.csv');
expect(await page.screenshot()).toMatchSnapshot('report.png', { maxDiffPixels: 10 });
```

Synchronous file comparison at `testInfo.snapshotPath(name, { kind: 'snapshot' | 'screenshot' | 'aria' })`. PNGs use pixel diffing (`threshold: 0.2` perceptual); other files compare byte-for-byte with line diffs for text. Auto-extensions: `.txt`, `.png`, `.jpg`, or `.dat`. Writes `-actual` / `-expected` on mismatch; defaults live in `expect.toMatchSnapshot`; `.not` passes only if an existing file differs.

## `page.screenshot` and `locator.screenshot`

```ts
const png = await page.screenshot({ fullPage: true });
await page.locator('#chart').screenshot({ path: 'out/chart.png' });
```

Supports `path` (creates parent dirs), `fullPage`, `clip`, `type` (`'png'`/`'jpeg'`), `quality`, and `omitBackground` (PNG only) in device pixels; `mask`, `animations`, `scale`, `caret`, and `style` are ignored. `locator.screenshot()` clips to the element's bounding box (`path`, `type`, `quality`, `omitBackground`). For automatic failure captures and video, see [runner options](/playwright/runner#screenshots-of-failed-tests).

### Raw frames

```ts
const frame = await page.screenshot({ raw: { format: 'rgba' } });
await page.screenshot({ raw: { format: 'yuv420p', path: '/tmp/frames.yuv' } });
```

`raw` returns unencoded pixels (`'rgba'`, `'rgb24'`, or `'yuv420p'`) or appends frames directly to an absolute `raw.path` (including a FIFO for `ffmpeg`; see [Screenshots and PDFs](/scraping/pdf#raw-frames)).

## `page.pdf`

Forwards options directly to CDP `Page.printToPDF` (`paperWidth`, `paperHeight`, `marginTop`/`Bottom`/`Left`/`Right` in inches, `landscape`, `scale`, `printBackground`, `pageRanges`, `path`). Playwright's `format` and CSS-unit `margin` are ignored.

## Next

- [Triage the first red run](/recipes/playwright-triage-first-failures)
- [Sharding in CI](/recipes/playwright-ci-without-sharding#screenshot-baselines-in-ci)
- [Rendering](/guide/rendering)
