# What is Pyro?

Pyro is a Rust headless browser built on JavaScriptCore (never V8) and driven over CDP for fast, low-memory E2E tests, scraping, AI agents, and HTML-to-PDF rendering.

```sh
bun add --dev @povio/pyro && bunx pyro version
```

One `@povio/pyro` npm package ships the native browser binaries (macOS, Linux, Windows x64 on final releases), the `pyro` CLI, typed SDK, Playwright-compatible runner, MCP server, and suite runner — no Rust toolchain, Chrome, or Playwright required.

::: info Formerly Lightningpanda
Versions up to `0.0.33` were published as `@povio/lightning-panda` (`lightningpanda` CLI). Every symbol was renamed to `Pyro` / `PYRO_*` / `Pyro.*` / `@povio/pyro/wright` / `pyro run`; see [Versions](/reference/versions#renamed-from-lightningpanda).
:::

## Three ways to use it

| Path | Entry point | Best for | Guide |
| --- | --- | --- | --- |
| Playwright drop-in | `@povio/pyro/wright`, `pyro run` | Existing Playwright suites (swap imports only) | [Coming from Playwright](/playwright/overview) |
| Native fast E2E | `@povio/pyro`, `page.run([...steps])` | New suites needing single-round-trip speed | [Fastest E2E tests](/e2e/overview) |
| Scraping & agents | `pyro fetch`, `pyro open`, Puppeteer, raw CDP | Data extraction, PDFs, screenshots, AI agents | [Scraping](/scraping/overview), [Agents](/agents/overview) |

All three paths share one browser and can be mixed in the same project ([Choosing an API](/guide/choosing-an-api)).

## Why it is fast

- **In-browser waiting & settling:** Steps retry on DOM changes without polling; actions wait until the page is quiet ([Settling](/guide/settling)).
- **One round trip per test:** Locators, actionability checks, and assertions run in Rust inside the browser (`Pyro.run`).
- **Pre-booted profiles & fork mode:** [Profiles](/guide/profiles) keep signed-in pages warm; [Fork mode](/guide/fork-mode) clones a booted template via `fork()` in ~20 ms. See [Performance](/guide/performance).

## Scope and limitations

- **Not Chrome / no V8:** Speaks CDP with a Chrome-like version string, but uses its own Rust DOM, network stack, Blitz layout, and JavaScriptCore (V8-specific stack trace formatting or internals differ).
- **Partial Web APIs:** Covers DOM, fetch/XHR, Web Storage, IndexedDB, workers, WebSocket, Canvas 2D, custom elements, shadow DOM, and observers; lacks WebGL, WebGPU, WebRTC, and `SharedWorker` ([Web platform support](/reference/web-platform)).
- **Own pixel renderer:** Uses Blitz + CPU rasterization (not Chromium pixels), so visual baselines must come from Pyro ([Rendering](/guide/rendering)).
- **No headed mode, trace viewer, or Playwright HTML report:** `pyro run` records video and failure screenshots ([Runner video](/playwright/runner#video)).
- **Windows x64 (final releases):** Supports thread mode and fork emulation, not POSIX `fork()` ([Platforms](/guide/platforms)).

## Status and license

Pyro is `0.0.x` (release candidates on npm `next`; CI gates every PR against Web Platform Tests). Check [Behaviour differences](/playwright/differences) and [Troubleshooting](/guide/troubleshooting) if a test diverges from Chrome.

Pyro is a Rust rewrite of [Lightpanda](https://github.com/lightpanda-io/browser) built by [Povio](https://github.com/povio/pyro), licensed under **AGPL-3.0-only**. Its patched JavaScriptCore is **LGPL**, with source published on each GitHub release.
