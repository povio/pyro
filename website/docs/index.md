---
layout: home

hero:
  name: Pyro
  text: Headless browser for Agents, E2E & PDFs
  tagline: A single Rust binary with no Chromium.
  image:
    src: /logo.svg
    alt: Pyro
  actions:
    - theme: brand
      text: Agents
      link: /agents/overview
    - theme: alt
      text: E2E Testing
      link: /playwright/overview
    - theme: alt
      text: HTML to PDF
      link: /pdf/overview
    - theme: alt
      text: Get started
      link: /guide/quick-start

features:
  - icon: 🤖
    title: Native AI agent CLI & MCP
    details: Drop-in compatible with agent-browser (pyro open, snapshot -i, click @e1, diff snapshot, batch) backed by an auto-starting Rust daemon — plus pyro mcp, locked origin policies and stored identities.
    link: /agents/overview
    linkText: AI agents & parity
  - icon: 🔁
    title: Playwright, unchanged
    details: Swap playwright or @playwright/test imports for @povio/pyro/wright. Your tests, config, fixtures and expect calls keep working — with zero Playwright or Chromium download.
    link: /playwright/migration
    linkText: Migrate a suite
  - icon: ⚡
    title: Millisecond E2E & fork mode
    details: Send a whole scenario in one Pyro.run round trip (~3 ms/test), or fork a pre-booted signed-in page with copy-on-write in ~20 ms.
    link: /e2e/overview
    linkText: Fastest E2E tests
  - icon: 📄
    title: HTML & CSS to PDF — no Chromium
    details: Render real HTML, CSS Grid, Flexbox, Tailwind, SVG, Canvas and @page print layouts to vector PDFs and screenshots on the CPU — replacing headless Chrome, PDFKit and React-PDF.
    link: /guide/comparisons#pdf-generation-pyro-vs-chrome-vs-pdfkit-vs-react-pdf
    linkText: Compare PDF engines
  - icon: 🎬
    title: Scripted walkthrough videos
    details: Render narrated, captioned FHD MP4s from repo-tracked script.json files with 6K source shots, parallel raw yuv420p streaming, and local Kokoro or Edge-TTS narration — plus a ready-to-install agent skill.
    link: /video/overview
    linkText: Video & feature-video skill
  - icon: 🔍
    title: Site & app auditing (smoke, a11y, layout)
    details: Crawl routes and interactive states (ARIA and non-ARIA clickables) across viewports — checking layout clipping, bundled axe-core WCAG, screen-reader AX transcripts, keyboard focus, SEO, and coverage with an interactive HTML report.
    link: /audit/overview
    linkText: Audit & Accessibility
  - icon: 🗂️
    title: Stored profiles for scrapers & agents
    details: Save signed-in cookies and localStorage per identity, give each its own proxy and user agent, and reuse them across runs and processes.
    link: /scraping/profiles
    linkText: Stored profiles
  - icon: 📦
    title: One npm package, 3 platforms
    details: "@povio/pyro ships native binaries for macOS (arm64, x64), Linux (x64, arm64) and Windows (x64) with the CLI, MCP server and typed SDKs."
    link: /guide/installation
    linkText: Install
---

## 0.0.50: Full Web Platform compatibility, measured against Chrome 157

Pyro runs all automatable Web Platform Tests suites (testharness including workers and ShadowRealms, reftests, print reftests, crashtests, wdspec, aamtest, and test262) against Chrome 157 on every release. [Explore the live WPT status dashboard →](/status/wpt.html)

## How Pyro compares at a glance

| | Pyro | Chrome / Chromium | Lightpanda | PDFKit / React-PDF |
| --- | --- | --- | --- | --- |
| **Single binary (no Chromium)** | ✅ | ❌ | ✅ | ✅ |
| **Native AI Agent CLI & MCP** | ✅ | ❌ | ❌ | ❌ |
| **Full HTML + CSS layout & paint** | ✅ | ✅ | ❌ | ❌ |
| **Screenshots & visual diffs** | ✅ | ✅ | ❌ | ❌ |
| **HTML & CSS → PDF** | ✅ | ✅ | ❌ | ❌ |
| **Drop-in Playwright E2E** | ✅ | ✅ | ❌ | ❌ |
| **Copy-on-write fork mode** | ✅ | ❌ | ❌ | ❌ |

[Full comparison: Pyro vs Chrome, Lightpanda, PDFKit and React-PDF →](/guide/comparisons)

## Measured on a real app suite

| Test style | Pyro | Playwright |
| --- | --- | --- |
| **Native `Pyro.run` (pre-booted page)** | **1×** (~3 ms) | **11.3× slower** (~34 ms) |
| **Playwright code unchanged (`@povio/pyro/wright`)** | **1×** (14.7 ms) | **2.9× slower** (41–44 ms) |
| **Fresh signed-in connection (`--fork`)** | **~20 ms** | Full app boot per test |

Numbers come from the TOS "close a position" flow in this repository's benchmarks (median of 40 runs, fresh page per test). Explore the [interactive Benchmarks dashboard](/benchmarks/overview) or see [Performance](/guide/performance) for the method and for what makes your own suite faster.

```sh
bun add --dev @povio/pyro          # or: npm install --save-dev @povio/pyro
bunx pyro open https://example.com # stateful CLI for AI agents & quick captures
bunx pyro serve --port 9222        # a CDP server any client can connect to
```
