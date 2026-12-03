# HTML & CSS to PDF

Pyro renders real HTML, CSS, SVG, Canvas, and web fonts directly to vector PDFs on the CPU — using Stylo, Taffy, Blitz, Parley, and a native Rust PDF writer. No Chromium download, no GPU, no Xvfb, and no custom layout DSL.

## Why Pyro for PDFs

- **Real web layout:** CSS Grid, Flexbox, Tailwind, tables, SVG charts, `<canvas>`, and `@media print` work as written. Use the exact same React, Vue, Svelte, or HTML templates your web app already renders.
- **Real vector output:** Text is selectable and searchable, hyperlinks are clickable, and the document is tagged for accessibility.
- **Single binary, container-ready:** Runs on plain Linux (`x64`/`arm64`) and macOS (`arm64`/`x64`) with zero browser installation, zero sandbox flags (`--no-sandbox`), and tiny memory overhead.
- **Scripted & dynamic:** JavaScript runs on JavaScriptCore before capture, so client-rendered charts, tables, and SPAs settle cleanly before `Page.printToPDF`.

## Quick comparison

| | Pyro | Headless Chrome / Puppeteer | PDFKit / React-PDF |
| --- | --- | --- | --- |
| **Layout engine** | Stylo + Blitz + Taffy + Parley (real HTML & CSS) | Blink + Skia (real HTML & CSS) | Custom imperative API / layout DSL |
| **Tailwind / Grid / SVG** | Yes | Yes | Manual or limited subset |
| **Runtime footprint** | Single native binary (~16–50 MB RAM) | 300 MB+ browser + multi-process sandbox | Small JS library |
| **Linux container setup** | Zero system browser deps | Shared libs, fonts, `--no-sandbox` | Zero browser deps |
| **Selectable text & links** | Yes (tagged vector PDF) | Yes | Yes |

## Quick example

From the CLI:

```sh
pyro open https://example.com/invoice/42
pyro pdf invoice-42.pdf
pyro close
```

From TypeScript (`@povio/pyro/wright`):

```ts
import { chromium } from '@povio/pyro/wright';

const browser = await chromium.launch();
const page = await browser.newPage();
await page.goto('http://127.0.0.1:4500/invoice/42');
await page.emulateMedia({ media: 'print' });
await page.pdf({
  path: 'invoice-42.pdf',
  paperWidth: 8.27, // A4 in inches
  paperHeight: 11.69,
  marginTop: 0.4,
  marginBottom: 0.4,
  marginLeft: 0.4,
  marginRight: 0.4,
  printBackground: true,
});
await browser.close();
```

## Known limits

- `@page` rules and CDP `headerTemplate` / `footerTemplate` are not supported yet; use normal CSS layout and fixed/flow headers inside your HTML.
- Font rendering uses system fonts + web fonts loaded via `@font-face` / `<link>`. For Google Fonts variable WOFF2 subsets, set a Chrome User-Agent if needed; see [Rendering: screenshots and PDF](/guide/rendering#fonts).

## Next steps

- [CLI & agent PDF capture](/pdf/cli) — one-liners, batch stdin, and MCP (`browser_pdf_save`)
- [SDK & print options](/pdf/sdk) — `page.pdf()`, `Page.printToPDF` parameters, paper sizes, and `@media print`
- [Batch & production scale](/pdf/batch) — high-throughput pipelines, `--static`, and fork mode
