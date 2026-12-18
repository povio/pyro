# Coming from Playwright

`@povio/pyro/wright` (aliased as `@povio/pyro/test`) implements Playwright's test runner, `expect`, and library API directly on Pyro—replace the imports and run `pyro run` without installing Playwright.

```ts
// Before: import { test, expect, type Page } from '@playwright/test';
import { test, expect, type Page } from '@povio/pyro/wright';
```

```sh
npx pyro run    # or: bunx pyro run (requires Bun on PATH)
```

## Feature map

| Area | Included | Details |
| --- | --- | --- |
| Test runner & fixtures | `test`, `describe` modes, hooks, `extend`, `use`, `step`, `info()`, retries | [Fixtures, hooks and steps](/playwright/fixtures) |
| Config & CLI | `pyro`/`playwright.config.*`, `projects`, `webServer`, `--shard`, `-u` | [Config and the test runner](/playwright/runner) |
| Assertions | Web-first `expect`, `.not`, `.soft`, `.poll`, `.configure`, `toPass` | [Assertions](/playwright/assertions) |
| Library & locators | `chromium`, `Browser`, `Context`, `Page`, `Frame`, `Locator`, `devices` | [Locators](/playwright/locators), [API coverage](/playwright/api-coverage) |
| Network & HAR | `route()`, `routeFromHAR`, `recordHar`, `waitForRequest`/`Response`, WS | [Network, routes and HAR](/playwright/network) |
| Visual & media | `toHaveScreenshot`, `toMatchSnapshot`, `toMatchAriaSnapshot`, `video` | [Screenshots and snapshots](/playwright/snapshots) |
| Advanced APIs | `clock`, `coverage`, `ariaSnapshot`, `aria-ref=`, CDP, dialogs, downloads | [Clock, coverage, ARIA](/playwright/advanced) |

## Key changes

- **Pyro browser, not Chromium**: Every project runs on Pyro (`Mozilla/5.0 (compatible; pyro/<version>)`) with broad but partial [web platform support](/reference/web-platform).
- **Actions settle before returning**: `click()` and similar actions wait for tasks, started requests, and timers due within 50 ms; assertions on transient spinners/labels may miss them ([Behaviour differences](/playwright/differences)).
- **CPU-rendered screenshots**: Chromium baselines fail pixel checks; re-baseline once per platform ([Screenshots and snapshots](/playwright/snapshots)).
- **Runs on `bun test`**: `pyro run` requires [Bun](https://bun.sh) on `PATH`; the library API (`chromium.launch()`) also runs on Node.js 22+.
- **Single-round-trip commands**: Locating, actionability checks, execution, and settling run inside the browser in one command instead of multiple CDP calls.
- **No selector-first or deprecated APIs**: `page.click(selector)` and deprecated Playwright APIs are omitted; use locators ([API coverage](/playwright/api-coverage)).

## Speed

Measured on TOS's "close a position" flow (`packages/pyro/test/wright/tos-flow.ts`—seed over HTTP, open context, navigate, click through dialog, wait for two responses):

| Runner | Median per test | Notes |
| --- | --- | --- |
| `@povio/pyro/wright` on Pyro | 14.7 ms (fresh page, median of 40) | One browser command per awaited call |
| Stock Playwright on Pyro (CDP) | 41–44 ms | Multiple CDP round trips per action |
| Native driver (`page.run([...])`) | 8.6 ms fresh / 2.7 ms (4 conns) | `bench/results/pyro-tos-e501cef` vs 34.2 ms stock Playwright; see [Why a native driver](/e2e/overview) |

Pre-booting pages with `use.pyro.boot` turns a test's first `goto` into an in-app route change ([Booting pages ahead](/playwright/boot-pools)). Measure your own suite with [Run the same suite on Chromium and Pyro](/recipes/playwright-side-by-side).

## What is not there

| Playwright feature | Status |
| --- | --- |
| HTML / JUnit / JSON / blob reporters, `merge-reports` | Unavailable (`list`/`line`/`dot` only; `reporter` ignored; exit `1` on fail). |
| Trace viewer, `trace` option | Not available. `use.trace` and `context.tracing` methods are no-ops. |
| UI mode, `--headed`, `--debug` | Print a warning and have no effect; Pyro is headless. |
| Codegen, inspector, `page.pause()` | Not available; `page.pause()` returns immediately. |
| Firefox and WebKit | All projects run on Pyro; a 3-browser matrix runs every test 3 times on Pyro. |
| Custom selector engines (`selectors.register`) | Throws. |
| Component testing | Not available. |

If you still need any of these during migration, run Pyro and Playwright side by side ([Run the same suite on Chromium and Pyro](/recipes/playwright-side-by-side)).

## Next

- [Migrating a suite](/playwright/migration) — step-by-step setup and import rewrite
- [Triage the first red run](/recipes/playwright-triage-first-failures) — common first errors and fixes
- [API coverage](/playwright/api-coverage) — method-by-method support matrix
