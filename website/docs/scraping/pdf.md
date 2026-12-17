# Screenshots and PDFs

Pyro renders PDFs, PNG/JPEG screenshots, and raw pixel frames on the CPU (Stylo, Taffy/Blitz, Parley, Vello)—no GPU, Chrome, or display server required.

```ts
await page.emulateMedia({ media: 'print' });
await page.pdf({ path: 'out/report.pdf', paperWidth: 8.27, paperHeight: 11.69, printBackground: true });
```

Layout and pixels follow Pyro's own engine and may differ slightly from Chromium. See [Rendering](/guide/rendering).

## PDFs

- **Playwright (`@povio/pyro/wright`)**: `page.pdf()` passes options directly to CDP `Page.printToPDF`—**use CDP parameter names in inches** (Playwright's `format`, `width`, `height`, and `margin` are ignored).
- **Puppeteer**: translates `format: 'A4'` and `margin` to inches automatically.
- **Native SDK**: call `const { data } = await page.send('Page.printToPDF', { paperWidth: 8.27, paperHeight: 11.69 })` and decode base64.

### Parameters

| Parameter | Default | Description |
| --- | --- | --- |
| `paperWidth`, `paperHeight` | `8.5`, `11` (US Letter) | Paper size in inches (`A4`: `8.27 × 11.69`, `A3`: `11.69 × 16.54`, `A5`: `5.83 × 8.27`, `Legal`: `8.5 × 14`). |
| `marginTop`, `marginBottom`, `marginLeft`, `marginRight` | `0.4` | Margins in inches. |
| `landscape` / `scale` | `false` / `1` | Swap width/height; scale `0.1–2`. |
| `printBackground` | `false` | Include CSS backgrounds and images. |
| `pageRanges` | all | e.g. `"1-3, 5, 7-"` (throws `Page range syntax error` or `Page range exceeds page count`). |
| `generateTaggedPDF` | `true` | Emit accessible PDF structure tree. |
| `preferCSSPageSize` | `false` | Use `.pz-page` box dimensions (Paprize paged-media convention) instead of `paperWidth`/`paperHeight`. |
| `transferMode` | `ReturnAsBase64` | `ReturnAsStream` returns an `IO` stream handle for `IO.read`. |
| `displayHeaderFooter`, `headerTemplate`, `footerTemplate`, `generateDocumentOutline` | — | Accepted and ignored (no headers, footers, or outline emitted). |

### Print media, page breaks, fonts, and hyphens

- **Print media**: default media is `screen`; call `await page.emulateMedia({ media: 'print' })` (CDP `Emulation.setEmulatedMedia`) to apply `@media print`.
- **Page breaks**: supports `break-before`/`break-after: page` (and `page-break-*`), `break-inside: avoid`, and 2 orphans/widows. Unsupported: `@page`, repeated table headers, CSS fragmentation, and `position: fixed` on every page. Use `.pz-page` boxes with `preferCSSPageSize: true` for custom page boxes.
- **Fonts & images**: waits up to 10 s for web fonts and images. On minimal Linux containers, install fonts (e.g. `fonts-dejavu-core`, `fonts-liberation`) and prefer `@font-face` for reproducible output. Pass `--render-prewarm on` to scan system fonts at startup (~3 MB idle; on by default with `--prepare`).
- **Hyphen-digit line breaks**: pass `--hyphen-digit-breaks on` (`PYRO_HYPHEN_DIGIT_BREAKS=on`) to wrap identifiers like `REG-123` between hyphen and digit like Chrome instead of strict Unicode.

### PDFs from your own HTML

```ts
await page.setContent(html); // use absolute/data: URLs or <base href>, or `serve --static`
await page.pdf({ path: 'out/invoice.pdf', paperWidth: 8.27, paperHeight: 11.69, printBackground: true });
```

PDFs embed searchable Unicode text (including ligatures) and clickable `<a href>` / `#id` links; `overflow: hidden` text is omitted and list bullets are drawn as shapes. Extract text with `pdftotext -layout` (preserving hyphenated identifiers) or `pdfjs-dist`. See [PDF batch recipe](/recipes/scraping-pdf-batch).

## Screenshots

```ts
await page.screenshot({ path: 'out/page.png' });
await page.screenshot({ path: 'out/full.png', fullPage: true });
await page.screenshot({ path: 'out/top.jpg', type: 'jpeg', quality: 70, clip: { x: 0, y: 0, width: 400, height: 200 } });
await page.locator('h1').screenshot({ path: 'out/heading.png' });
```

- Playwright passes `path`, `type` (`png` or `jpeg`; `webp` is refused), `quality`, `clip` (CSS px), `fullPage`, and `omitBackground` (PNG only). `scale`, `animations`, `mask`, and `caret` are ignored.
- Set `deviceScaleFactor` on `newContext()` (or `Emulation.setDeviceMetricsOverride`) for 2x/3x device-pixel captures.
- Raw CDP `Page.captureScreenshot` returns `data` plus `pyro: { width, height, bytes, sceneHash, ms, cpu }`; `Emulation.setDefaultBackgroundColorOverride` sets background behind transparent pages. JPEGs use 4:2:0 chroma.
- Captures >= 4M device pixels parallelize across `min(cores - 1, 8)` threads; set `PYRO_RASTER_THREADS=0` to keep rendering single-threaded under high concurrency.

### Raw frames

Skip PNG/JPEG encoding for video pipelines (`rgba`, `rgb24`, or `yuv420p` in device pixels):

| Option | Description |
| --- | --- |
| `format` | `'rgba'` (default), `'rgb24'`, or `'yuv420p'` (I420 BT.601 limited range). |
| `path` | Absolute file or FIFO path on the browser host; `data` returns empty. |
| `clip` | `{ x, y, width, height, scale? }` in document CSS pixels (default: viewport). |

Stream directly into `ffmpeg` via `FrameFifo` (start reader before `fifo.open()`; 30 s reader timeout; works on macOS/Linux; parallelizes across `--fork` pages):

```ts
import { spawn } from 'node:child_process';
import { FrameFifo, evaluate } from '@povio/pyro';

const fifo = new FrameFifo('/tmp/frames.fifo');
const ffmpeg = spawn('ffmpeg', ['-f', 'rawvideo', '-pix_fmt', 'yuv420p', '-s', '3840x2160', '-r', '30', '-i', fifo.path, 'out.mp4']);
await fifo.open();
for (let f = 0; f < 300; f++) {
  await page.run([evaluate(`frame(${f / 30})`)]);
  await page.captureFrame({ format: 'yuv420p', path: fifo.path });
}
await fifo.close();
```

Also available via `page.screenshot({ raw: { format, path } })` and CDP `Page.captureScreenshot`. For passive recording, use `recordVideo` or `Page.startScreencast`. See [CDP coverage](/reference/cdp) and [serve options](/reference/serve).
