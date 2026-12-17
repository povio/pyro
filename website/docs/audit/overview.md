# Site & App Audit (`pyro audit`)

`@povio/pyro/audit` and `pyro audit` crawl a web application across routes, viewports, and interactive states in one fast pass — combining smoke health, responsive layout checks, WCAG accessibility (`axe-core` + native AX tree + keyboard), ARIA & non-ARIA clickable probing, Lighthouse-lite diagnostics, and a self-contained `report.html`.

## What it checks

- **Smoke & runtime health:** Flags HTTP `>= 400` responses, failed network requests, `console.error`, uncaught exceptions, unhandled promise rejections, unsettled pages, and unexpected redirects.
- **Responsive layout & contact sheets:** Measures every route across viewport widths (default `375`, `1024`, `1440` px) to catch clipped/unscrollable tables, truncated headings/labels/buttons/Selects with pixel-delta hints, dialog overflow, horizontal page scroll (identifying the culprit element), and missing `<h1>` headings — and stitches side-by-side PNG contact sheets.
- **Accessibility (WCAG + Screen Reader + Keyboard):**
  - Runs bundled `axe-core` (`wcag2a`, `wcag2aa`, `wcag21a`, `wcag21aa`) with zero app setup.
  - Walks Pyro's native CDP accessibility tree (`Accessibility.getFullAXTree`) to flag missing `<main>` landmarks, duplicate unlabeled landmarks, skipped heading levels, multiple `<h1>`s, and unnamed interactive controls, and produces a reading-order **screen-reader transcript**.
  - Tab-walks the page to detect keyboard traps and controls missing visible `:focus-visible` outlines/shadows, and monitors `aria-live` / `role="status"` / `role="alert"` announcements.
- **Interactive explorer (ARIA & non-ARIA):** Discovers clickable controls across native/ARIA roles, `cursor: pointer`, native `addEventListener` tracking, and framework-delegated handlers (React, Vue, Solid) — catching `<div onClick>` controls and non-ARIA `position: fixed`/`absolute` overlays that static scanners miss, flagging `clickable-non-semantic`, `clickable-missing-cursor`, `dead-clickable`, and `overlay-missing-semantics`, and auditing revealed overlays before unwinding.
- **Lighthouse-lite & native coverage:** Audits SEO (`<title>`, meta description, `<html lang>`, viewport meta, `robots`, generic link text, `< 24x24` mobile tap targets), Best Practices (`<!doctype>`, mixed content, image `alt` and aspect distortion), and Performance budgets (DOM nodes/depth, render-blocking `<head>` scripts, oversized/unsized images, request count, and native JSC/CSS rule coverage).
- **Reports:** Emits an interactive, filterable `report.html`, `report.md`, `report.json`, and multi-viewport PNG contact sheets.

## Pyro Audit vs. Lighthouse vs. Standalone `axe-core`

| | `pyro audit` | Google Lighthouse (Chrome) | Standalone `axe-core` |
| --- | --- | --- | --- |
| **Multi-route crawl & fork isolation** | ✅ BFS + `--fork` per route | ❌ Single URL per run | ❌ Single DOM snapshot |
| **Signed-in apps & MFA profiles** | ✅ Built-in `Profile` setup | Manual DevTools / scripts | Manual browser setup |
| **WCAG 2.1 A/AA rules** | ✅ Bundled `axe-core` | ✅ Uses `axe-core` | ✅ |
| **Screen-reader transcript & keyboard trap walk** | ✅ Native AX tree + `Tab` walk | ❌ | ❌ |
| **Table/text clipping & horizontal overflow** | ✅ Exact pixel geometry + PNG sheets | ❌ | ❌ |
| **Non-ARIA `<div onClick>` & dynamic overlays** | ✅ Probes & audits revealed UI | ❌ | ❌ |
| **Core Web Vitals (LCP, TBT, Speed Index)** | ❌ Diagnostics & coverage only | ✅ Real Blink/V8 traces | ❌ |

Use `pyro audit` as a fast CI/local gate across every route and viewport, and run real Chromium Lighthouse when you need Blink/V8 Core Web Vitals and byte-level transfer waterfalls.

## Quick example

From the CLI:

```sh
bunx pyro audit http://127.0.0.1:3000 --out .pyro-audit
```

From TypeScript (`@povio/pyro/audit`):

```ts
import { formatTerminalReport, runAudit } from '@povio/pyro/audit';

const report = await runAudit({
  baseUrl: 'http://127.0.0.1:3000',
  widths: [375, 1024, 1440],
  outDir: '.pyro-audit',
});

console.log(formatTerminalReport(report));
```

## Known limits

- **No Blink/V8 Core Web Vitals:** Pyro runs on JavaScriptCore + CPU rendering, so it reports DOM/request/coverage diagnostics rather than Chrome LCP, INP, CLS, or Speed Index scores.
- **Automated a11y floor:** Automated rules, AX-tree checks, and keyboard walks do not replace manual testing with OS screen readers (VoiceOver, NVDA, JAWS).

## Next steps

- [CLI (`pyro audit`)](/audit/cli) — flags, exit codes, artifacts, and CI gate examples
- [SDK (`@povio/pyro/audit`)](/audit/sdk) — signed-in `profile` setup, parameterized route resolution, and composable helpers
