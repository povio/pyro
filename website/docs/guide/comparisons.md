# How Pyro compares

Pyro sits at the intersection of two categories: **headless browsers** (for E2E tests, scraping, and AI agents) and **HTML-to-PDF engines** (for invoices, reports, and print layouts). Here is how it compares to the tools teams most often evaluate alongside it.

## Headless browsers: Pyro vs Chrome vs Lightpanda

| Capability | Pyro (`0.0.50`) | Chrome / Chromium | Lightpanda |
| --- | --- | --- | --- |
| **JS engine** | JavaScriptCore (patched, Rust host) | V8 | V8 (Zig host) |
| **WPT compatibility** | [Live WPT score vs Chrome 157 →](/status/wpt.html) | Reference browser | Subset (DOM + Fetch/XHR, no CSS layout) |
| **CSS layout & painting** | Full CPU engine (Stylo + Blitz/Taffy + Vello) | Blink + Skia | None (DOM/JS only) |
| **Screenshots & visual diffs** | Yes (PNG/JPEG, DPR scaling, in-browser diff) | Yes | No |
| **PDF generation (`@media print`)** | Yes (vector + tagged text, `@page`) | Yes | No |
| **Playwright compatibility** | Drop-in `@povio/pyro/wright` (zero Playwright dep) | Via Playwright | Via Playwright CDP (subset) |
| **Native E2E speed** | **~3 ms/test** (`Pyro.run`), **~20 ms** fork mode | ~34–44 ms+ per test | Fast DOM/JS, no visual assertions |
| **AI agent CLI & MCP** | Native `pyro open / snapshot -i / click @e1` + `pyro mcp` | External wrappers (`agent-browser`, Playwright MCP) | CDP only |
| **Install & footprint** | One `@povio/pyro` npm package (macOS, Linux, Windows x64) | Separate 300 MB+ browser download | Single binary (Linux/macOS) |

### Pyro vs Chrome / Chromium

Chrome is the reference web browser, and for interactive debugging in a GUI window or testing Chromium-specific internals (DevTools Profiler, WebGL/WebGPU shaders, Chrome extensions), Chrome is still the right tool.

Pyro is built for **headless automation at scale** — CI test suites, scraping workers, AI agent sessions, and server-side PDF/screenshot generation — where Chromium's multi-process memory overhead, cold starts, and per-step IPC round trips dominate wall-clock time:

- **One round trip per test:** With `@povio/pyro/e2e`, an entire scenario (`click`, `fill`, `check`, `check.request`) runs inside the browser in one `Pyro.run` command (~3 ms/test on a pre-booted page vs ~34 ms in Playwright).
- **Copy-on-write fork mode:** Boot your app once, sign in once, and fork a clean isolated page per test in ~20 ms — no repeated app boot or login tax.
- **Drop-in Playwright migration:** Swap `playwright` / `@playwright/test` imports to `@povio/pyro/wright` and keep your existing suite without downloading Chromium (~14.7 ms vs ~41–44 ms on the same benchmark).
- **Real WPT coverage:** Pyro tracks all 7 automatable Web Platform Tests suites (testharness including workers and ShadowRealms, reftests, print reftests, crashtests, wdspec, aamtest, and test262) directly against Chrome 157 in CI — see the [live WPT status dashboard](/status/wpt.html).

### Pyro vs Lightpanda

Lightpanda and Pyro share the goal of replacing heavy headless Chromium with a fast, low-memory browser written in a systems language. The key architectural difference is **full visual rendering and web platform breadth**:

- **Layout, paint, screenshots, and PDFs:** Lightpanda focuses on DOM + JS execution without a CSS layout/paint engine, so it cannot compute real bounding boxes, test visibility/layout, take screenshots, run visual regression baselines, or render PDFs. Pyro embeds Stylo, Blitz/Taffy, and Vello to render pages on the CPU — giving you real `getBoundingClientRect()`, visibility checks, pixel screenshots, and `@media print` PDFs.
- **Web platform depth:** Modern SPAs and test suites rely heavily on CSS layout, Shadow DOM, Web Components, Canvas, SVG, Fetch/Streams, WebCrypto, Workers, Navigation API, and ARIA trees. Pyro's [WPT status page](/status/wpt.html) publishes exact pass counts across the entire WPT suite.
- **Built-in agent & test ergonomics:** Pyro ships `@povio/pyro/wright`, `@povio/pyro/e2e`, copy-on-write fork mode, stored signed-in profiles, `pyro mcp`, and a native stateful CLI (`pyro open`, `pyro snapshot -i`, `pyro click @e1`).

---

## PDF generation: Pyro vs Chrome vs PDFKit vs React-PDF

| Capability | Pyro | Chrome (`printToPDF`) | PDFKit | React-PDF |
| --- | --- | --- | --- | --- |
| **Authoring model** | Standard HTML + full CSS | Standard HTML + full CSS | Imperative `(x, y)` drawing calls | Custom `<Document>`, `<View>`, `<Text>` subset |
| **CSS Grid, Flexbox, Tailwind** | Yes (full Stylo + Taffy) | Yes | No (manual math) | Flexbox subset only; no Grid/Tailwind |
| **Reuse existing web templates** | Yes (React, Vue, Svelte, plain HTML) | Yes | No (separate codebase) | No (separate React-PDF components) |
| **SVG, Canvas, Web Fonts** | Yes | Yes | Manual paths / font loading | Limited SVG subset |
| **Pagination (`@page`, page breaks)** | Yes | Yes | Manual page tracking | `break` / `wrap` props |
| **Server deployment** | Single npm package, CPU-only, no sandbox flags | 300 MB+ Chromium, `--no-sandbox`, high RAM | Pure JS, tiny | Pure JS, small |
| **Batch throughput** | Warm persistent server / fork mode | Heavy process/tab overhead | Very fast | Fast for simple docs |

### Why teams switch from PDFKit or React-PDF to Pyro

- **vs PDFKit:** PDFKit gives low-level control over PDF primitives, which is great for barcode labels or CAD-like vector diagrams — but building multi-page invoices, tables with wrapping text, headers/footers, or localized layouts by hand with `doc.text(str, x, y)` becomes brittle fast. With Pyro, you write normal HTML + CSS (tables, Flexbox, Grid, `@page`, Tailwind) and call `page.pdf()` or `pyro pdf out.pdf`.
- **vs React-PDF:** React-PDF requires rewriting your templates using its own `<View>` / `<Text>` / `<StyleSheet>` primitives (no CSS Grid, no Tailwind, no arbitrary HTML/SVG/chart libraries, and frequent layout quirks between web preview and PDF output). With Pyro, you render the **exact same HTML/React/Tailwind components** your users already see in the browser.
- **vs Headless Chrome (`printToPDF`):** You keep full HTML + CSS fidelity, without shipping a 300 MB+ Chromium binary, fighting Docker `--no-sandbox` / `/dev/shm` crashes, or paying Chromium's memory footprint per concurrent PDF worker.

### Side-by-side: generating an invoice PDF

With Pyro, use standard HTML + CSS directly from the CLI or SDK:

```sh
# From the stateful CLI
pyro open http://localhost:3000/invoices/1042
pyro pdf invoice-1042.pdf
pyro close
```

```ts
import { Pyro } from '@povio/pyro';

const browser = await Pyro.launch();
const page = await browser.newPage();
await page.setContent(`
  <style>
    @page { size: A4; margin: 20mm; }
    body { font-family: system-ui, sans-serif; }
    .grid { display: grid; grid-template-columns: 1fr auto; gap: 8px; }
  </style>
  <h1>Invoice #1042</h1>
  <div class="grid"><span>Pro Plan</span><strong>$99.00</strong></div>
`);
const pdf = await page.pdf({ format: 'A4', printBackground: true });
await browser.close();
```

See [Screenshots and PDFs](/scraping/pdf) and the [Batch URLs to PDF recipe](/recipes/scraping-pdf-batch) for high-throughput PDF generation.

---

## When another tool is still the better choice

- **Choose Chrome / Chromium** when you need a visible GUI browser for interactive DevTools debugging, WebGL/WebGPU 3D rendering, or testing Chrome-only extensions/APIs.
- **Choose Lightpanda** when you only need minimal DOM/JS scraping on Linux and never need CSS layout, bounding boxes, screenshots, or PDFs.
- **Choose PDFKit** when you are generating raw programmatic vector graphics or forms at the PDF operator level without HTML/CSS.
- **Choose React-PDF** when you need client-side in-browser PDF generation with zero server component.
