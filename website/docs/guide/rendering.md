# Rendering: screenshots and PDF

Pyro renders screenshots and PDFs deterministically on the CPU using [Blitz](https://github.com/DioxusLabs/blitz) (Stylo, Taffy, Parley) and `vello_cpu` — the exact same layout used for `getBoundingClientRect()`, scrolling, and click hit-testing.

```ts
const { data } = await page.send('Page.printToPDF', { paperWidth: 8.27, paperHeight: 11.69, printBackground: true });
```

## Screenshots

| API | Purpose |
| --- | --- |
| `matchScreenshot('name')` / `page.matchScreenshot()` | In-browser diff vs `__screenshots__/<name>.png` (writes `.actual.png` / `.diff.png` on mismatch) |
| `expect(page).toHaveScreenshot()` / `page.screenshot()` | Playwright-module visual testing (`<name>-<platform>.png`) |
| `Page.captureScreenshot` | CDP (`png` / `jpeg`, `quality`, `clip`, `captureBeyondViewport`) |
| `page.captureFrame()` / `screenshot({ raw })` (`> 0.0.33`) | Unencoded `rgba` / `rgb24` / `yuv420p` frames ([Raw frames](/scraping/pdf#raw-frames)) |

Video (`recordVideo`, `Page.startScreencast`, `> 0.0.33`) uses the same pipeline ([Video](/playwright/runner#video)).

- **Pipeline:** Snapshots live DOM + form state + CSSOM + scroll (flattening shadow trees, dropping scripts) → render thread resolves fonts/images through the page's network stack (cookies/mocks apply) → hashes display list (matching scene hashes skip rasterizing) → CPU-rasters (multi-threaded above 4M device pixels via `PYRO_RASTER_THREADS`; incremental updates restyle only changes). On mismatch, `matchScreenshot` throws `ScreenshotMismatchError`.
- **Not captured / Blitz gaps:** Video & WebGL pixels (2D Canvas works), iframe contents, `:active` / caret / text selection (`:hover` & `:focus` work), running animations (snapshot at current value), synthetic bold/italic quirks, inline `padding`/`border-radius`, table column width differences, no text hinting. (`> 0.0.33` adds input `placeholder`, `text-overflow: ellipsis`, viewBox-less inline `<svg>`, DPR line-height rounding, and macOS font tracking.)
- **Determinism & Chrome:** CPU pixels are bit-exact per OS/font set, but differ 8–44% from Chromium. Generate baselines with Pyro on your CI OS/font set.

## PDF

`Page.printToPDF` (`page.pdf()` in Playwright/Puppeteer) waits up to 10 s for fonts and images without blocking other commands:

- **Pagination:** `.pz-page` boxes (e.g., Paprize templates) emit one PDF page per box. Everything else lays out at content width (`landscape`, `scale` `0.1`–`2`, margins default `0.4` in, `pageRanges`, `printBackground`) and splits between line boxes / `break-inside: avoid` / `break-before` / `break-after`. No CSS box fragmentation, `@page` rules, or repeated table headers.
- **Output:** Clickable links, `generateTaggedPDF` enabled by default, OpenType ligatures/features map to extractable source characters, overflow-clipped glyphs omitted, list bullets drawn as outlines, variable fonts embedded per used instance. `displayHeaderFooter`, `headerTemplate`/`footerTemplate`, `preferCSSPageSize`, and `generateDocumentOutline` are accepted as no-ops.

::: warning Print media
Pyro prints with the page's current emulated media (`screen` by default). Set `print` explicitly via `media({ media: 'print' })`, `page.emulateMedia({ media: 'print' })`, or `Emulation.setEmulatedMedia` if styles live under `@media print`.
:::

See [CDP coverage](/reference/cdp) and [Screenshots and PDFs](/scraping/pdf).

## Fonts

Fonts resolve from `@font-face` (`unicode-range` supported) and then system fonts (built-in fontconfig on Linux reads `/etc/fonts/fonts.conf` or falls back to standard directories + Liberation Sans).

Because Pyro's default User-Agent is `Mozilla/5.0 (compatible; pyro/<version>)`, Google Fonts serves static TrueType files without `unicode-range`; override the User-Agent to Chrome (`userAgent` option or `Emulation.setUserAgentOverride`) to receive Chrome's variable WOFF2 subsets.

## Line breaks and cost

Pass `--hyphen-digit-breaks on` (`PYRO_HYPHEN_DIGIT_BREAKS=on` or `Pyro.launch({ args: ['--hyphen-digit-breaks', 'on'] })`) to wrap after hyphens followed by digits like Chrome (`REG-` / `be08...`, keeping minus signs `-120` together).

First render scans system fonts unless `--render-prewarm on` is set (default with `--prepare`); pages that take no screenshots or PDFs pay zero render cost.
