# How Pyro compares

Pyro replaces headless Chromium for E2E tests, scraping, AI agents, and HTML-to-PDF generation with a single low-memory Rust + JavaScriptCore binary.

```sh
pyro open http://localhost:3000/invoices/1042 && pyro pdf invoice-1042.pdf && pyro close
```

## Headless browsers: Pyro vs Chrome vs Lightpanda

| Capability | Pyro (`0.0.50`) | Chrome / Chromium | Lightpanda |
| --- | --- | --- | --- |
| **JS engine** | JavaScriptCore (patched, Rust host) | V8 | V8 (Zig host) |
| **WPT compatibility** | [Live WPT score vs Chrome 157 →](/status/wpt.html) | Reference browser | Subset (DOM + Fetch/XHR, no CSS layout) |
| **CSS layout & painting** | Full CPU engine (Stylo + Blitz/Taffy + Vello) | Blink + Skia | None (DOM/JS only) |
| **Screenshots & visual diffs** | Yes (PNG/JPEG, DPR scaling, in-browser diff) | Yes | No |
| **PDF generation (`@media print`)** | Yes (vector + tagged text) | Yes | No |
| **Playwright compatibility** | Drop-in `@povio/pyro/wright` (zero Playwright dep) | Via Playwright | Via Playwright CDP (subset) |
| **Native E2E speed** | **~3 ms/test** (`Pyro.run`), **~20 ms** fork mode | ~34–44 ms+ per test | Fast DOM/JS, no visual assertions |
| **AI agent CLI & MCP** | Native `pyro open / snapshot -i / click @e1` + `pyro mcp` | External wrappers (`agent-browser`, Playwright MCP) | CDP only |
| **Install & footprint** | One `@povio/pyro` npm package (macOS, Linux, Windows x64) | Separate 300 MB+ binary download | Single binary (Linux/macOS) |

- **vs Chrome / Chromium:** Removes multi-process RAM overhead, cold starts, and per-step IPC round trips (`~14.7 ms` vs `~41–44 ms` on Playwright code; `~3 ms` vs `~34 ms` with `Pyro.run` + pre-booted/forked pages). Tracks all 7 automatable WPT suites against Chrome 157 ([WPT status](/status/wpt.html)).
- **vs Lightpanda:** Adds full CSS layout/paint (real `getBoundingClientRect()`, visibility, screenshots, PDFs), broader web APIs (Shadow DOM, Canvas, SVG, WebCrypto, Workers, ARIA trees), `@povio/pyro/wright`, `@povio/pyro/e2e`, fork mode, profiles, and `pyro mcp` / agent CLI.

## PDF generation: Pyro vs Chrome vs PDFKit vs React-PDF

| Capability | Pyro | Chrome (`printToPDF`) | PDFKit | React-PDF |
| --- | --- | --- | --- | --- |
| **Authoring model** | Standard HTML + full CSS | Standard HTML + full CSS | Imperative `(x, y)` drawing | Custom `<Document>`, `<View>`, `<Text>` |
| **CSS Grid, Flexbox, Tailwind** | Yes (Stylo + Taffy) | Yes | No (manual math) | Flexbox subset only; no Grid/Tailwind |
| **Reuse existing web templates** | Yes (React, Vue, Svelte, HTML) | Yes | No | No (separate components) |
| **SVG, Canvas, Web Fonts** | Yes | Yes | Manual paths / fonts | Limited SVG subset |
| **Pagination** | `.pz-page`, `break-*`, content-width cuts | `@page`, `break-*` | Manual page tracking | `break` / `wrap` props |
| **Server deployment** | Single npm package, CPU-only, no sandbox flags | 300 MB+ Chromium, `--no-sandbox`, high RAM | Pure JS, tiny | Pure JS, small |
| **Batch throughput** | Warm persistent server / fork mode | Heavy process/tab overhead | Very fast | Fast for simple docs |

- **vs PDFKit / React-PDF:** Render the same HTML/React/Tailwind templates your users see instead of hand-calculating `(x, y)` coordinates or maintaining parallel `<View>`/`<Text>` components.
- **vs Headless Chrome (`printToPDF`):** Keep HTML + CSS fidelity without shipping Chromium, `--no-sandbox` / `/dev/shm` flags, or per-worker memory bloat.

```ts
import { Pyro } from '@povio/pyro';

const browser = await Pyro.launch();
const page = await browser.newPage();
await page.setContent(`<h1>Invoice #1042</h1><p>Pro Plan: <strong>$99.00</strong></p>`);
const pdf = await page.pdf({ format: 'A4', printBackground: true });
await browser.close();
```

See [Screenshots and PDFs](/scraping/pdf) and [Batch URLs to PDF](/recipes/scraping-pdf-batch).

## When another tool fits better

| Tool | Choose it when you need |
| --- | --- |
| **Chrome / Chromium** | A visible GUI window, DevTools Profiler, WebGL/WebGPU shaders, or Chrome extensions. |
| **Lightpanda** | Minimal Linux DOM/JS scraping with zero need for CSS layout, bounding boxes, screenshots, or PDFs. |
| **PDFKit** | Low-level PDF operator primitives (barcodes, CAD vectors) without HTML/CSS. |
| **React-PDF** | Client-side in-browser PDF generation with no server component. |
