# FAQ

Short answers to common questions about Pyro's architecture, compatibility, and licensing.

## Is it Chrome or V8?

No. Pyro is a Rust browser running **JavaScriptCore** (patched on Apple silicon, Linux, and Windows; system JSC on Intel Mac — V8 is forbidden). It speaks CDP and advertises `Chrome/124.0.6367.29` in `/json/version`, while its DOM, network stack, Blitz layout, and event loop are its own ([How it works](/guide/how-it-works)).

## What User-Agent do pages see?

`Mozilla/5.0 (compatible; pyro/<version>)`. Override via Playwright's `userAgent` option, profile `userAgent`, or `Emulation.setUserAgentOverride` (needed for Google Fonts variable WOFF2 subsets; see [Fonts](/guide/rendering#fonts)).

## Do I need Playwright installed? Can I use stock Playwright or Puppeteer?

- **`@povio/pyro/wright`** reimplements Playwright's API and runner with zero Playwright dependency ([Migrating a suite](/playwright/migration)).
- **Stock Playwright** (`chromium.connectOverCDP`) works against `pyro serve`, though slower due to per-step CDP polling (34 ms vs 2.75 ms native on TOS).
- **Puppeteer** (`puppeteer-core` 25) works for basic flows (`connect`, `goto`, `$eval`, `click`), is not tested in CI, and receives explicit errors on unsupported CDP commands ([Puppeteer and raw CDP](/scraping/cdp)).

## Does it work on Windows and in CI?

- **Windows:** Final releases (`0.0.50`+) bundle a native `win32-x64` browser with thread-mode fork emulation; or connect remotely to macOS/Linux/WSL 2 via `Pyro.connect()` / `PYRO_WS` ([Windows](/guide/platforms#windows)).
- **CI:** GitHub-hosted `ubuntu-24.04`, `ubuntu-24.04-arm`, `macos-15`, and `macos-15-intel` work out of the box; containers need glibc 2.39+ and fonts ([Installation CI](/guide/installation#ci), [CI recipes](/e2e/ci)).

## Is there headed mode, video, trace viewer, HTML report, or sharding?

No headed mode or GPU. `@povio/pyro/wright` records WebM video (requires `ffmpeg`) and failure PNGs ([Video](/playwright/runner#video)); `trace` is a no-op and there is no Playwright HTML report (`pyro run` uses `list`/`line`/`dot`; `pyro e2e` writes `--junit` and throws `RunError` with failing step + requests; [Debugging failures](/e2e/debugging)). Both `pyro run --shard i/n` and `pyro e2e --shard i/n` (`--timings`) support sharding.

## Why did my spinner test fail, and do tests differ from Chrome?

Actions [settle](/guide/settling) until requests complete, so transient spinners finish before the next step — hold the request with `mock` and `release` ([Transient states](/guide/settling#transient-states)). You no longer need `waitForTimeout`, `waitForResponse` (`check.request` replaces it), or retry loops. Differences from Chrome stem from missing Web APIs ([Web platform support](/reference/web-platform)), layout differences, or settling ([Behaviour differences](/playwright/differences)).

## Can screenshots match Chromium baselines, and can it generate PDFs?

- **Screenshots:** No — Pyro renders via Blitz + Vello on the CPU, so record separate Pyro baselines ([Rendering](/guide/rendering)).
- **PDFs:** Yes, via `Page.printToPDF` / `page.pdf()` with extractable text, clickable links, and tag trees, but no `@page` rules or header/footer templates ([PDF](/guide/rendering#pdf)).

## How much memory does it use, and why is fork mode unavailable on Intel Mac?

A small HTTP workload peaked at 15,904 KiB (~16 MB) resident; a 20-test loop on a 2 MB app plateaued at 275 MB. Profiles trade RAM (`pool` × `connections`) for speed, while fork mode shares memory copy-on-write ([Profiles memory](/guide/profiles#memory)). Fork mode requires the patched JSC bundled for Apple silicon and Linux, not Intel Mac's system JSC (`bunx pyro version` shows `fork: true` or `false`; [Platform availability](/guide/fork-mode#platform-availability)).

## How is it related to Lightpanda, and what does AGPL-3.0 mean?

Pyro is a Rust rewrite of [Lightpanda](https://github.com/lightpanda-io/browser) (credited in `NOTICE`), built by Povio with JavaScriptCore, native test runner, profiles, fork mode, and Blitz rendering. All packages are **AGPL-3.0-only** (network users of a modified version must be offered source per AGPL §13; not legal advice), and patched JavaScriptCore is **LGPL** with source on GitHub releases. Pin exact `0.0.x` versions (`latest` for stable, `next` for RCs; [Versions](/reference/versions)).

## Can AI agents write tests or drive the browser?

Yes: point coding agents at `node_modules/@povio/pyro/LLM.md` ([Writing tests with AI agents](/e2e/ai-agents)), or drive pages via the native agent CLI (`pyro open`, `pyro snapshot -i`, `pyro click @e2`, `SKILL.md`), `pyro mcp`, or `@povio/pyro/agent` ([AI agents](/scraping/agents)).
