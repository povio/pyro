---
layout: home

hero:
  name: Pyro
  text: The Rust headless browser for tests, agents & PDFs
  tagline: Built on JavaScriptCore, Stylo, Blitz and Vello. Run Playwright suites unchanged in milliseconds, drive AI agents from the native agent-browser CLI or MCP, or render pixel-accurate screenshots and PDFs — without Chromium.
  image:
    src: /logo.svg
    alt: Pyro
  actions:
    - theme: brand
      text: AI Agents (CLI & MCP)
      link: /scraping/agents
    - theme: alt
      text: Get started
      link: /guide/quick-start
    - theme: alt
      text: How Pyro compares
      link: /guide/comparisons
    - theme: alt
      text: Live WPT score vs Chrome
      link: /status/wpt.html

features:
  - icon: 🤖
    title: Native AI agent CLI & MCP
    details: Drop-in compatible with agent-browser (pyro open, snapshot -i, click @e1, diff snapshot, batch) backed by an auto-starting Rust daemon — plus pyro mcp, locked origin policies and stored identities.
    link: /scraping/agents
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

Pyro runs the entire Web Platform Tests suite (testharness, reftests, and crashtests) against Chrome 157 on every release. [Explore the live WPT status dashboard →](/status/wpt.html)

## How Pyro compares at a glance

| | Pyro `0.0.50` | Chrome / Chromium | Lightpanda | PDFKit / React-PDF |
| --- | --- | --- | --- | --- |
| **Full HTML + CSS layout & paint** | Yes (Stylo + Blitz + Vello) | Yes (Blink + Skia) | No (DOM/JS only) | No (custom primitives / manual coords) |
| **Screenshots & visual diffs** | Yes (CPU, in-browser diff) | Yes | No | No |
| **HTML/CSS → PDF (`@page`, Grid, Tailwind)** | Yes (single binary) | Yes (300 MB+ browser) | No | Custom layout DSL / imperative API |
| **Playwright & E2E speed** | **~3 ms** (`Pyro.run`) / **14.7 ms** (wright) | ~34–44 ms+ | CDP subset | — |
| **AI agent CLI & MCP** | Native CLI (`open`/`snapshot -i`/`click @e1`) + `pyro mcp` | External wrappers | CDP only | — |

[Full comparison: Pyro vs Chrome, Lightpanda, PDFKit and React-PDF →](/guide/comparisons)

## Measured on a real app suite

| Test style | Per test | Against |
|---|---|---|
| Native `page.run([...])` on a pre-booted page | **~3 ms** | ~34 ms in Playwright |
| Playwright code through `@povio/pyro/wright` | **14.7 ms** | 41–44 ms for stock Playwright on the same browser |
| A fresh fork-mode connection with the app already booted | **~20 ms** | however long your app takes to boot |

Numbers come from the TOS "close a position" flow in this repository's benchmarks (median of 40 runs, fresh page per test). See [Performance](/guide/performance) for the method and for what makes your own suite faster.

```sh
bun add --dev @povio/pyro          # or: npm install --save-dev @povio/pyro
bunx pyro open https://example.com # stateful CLI for AI agents & quick captures
bunx pyro serve --port 9222        # a CDP server any client can connect to
```
