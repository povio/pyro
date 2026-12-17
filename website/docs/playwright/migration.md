# Migrating a suite

Install `@povio/pyro`, rewrite Playwright imports to `@povio/pyro/wright`, run `pyro run`, and re-baseline screenshots. Most suites need no test rewrites beyond the [behaviour differences](/playwright/differences).

```sh
bun add --dev @povio/pyro          # or: npm install --save-dev @povio/pyro
bunx pyro run                      # requires Bun on PATH
```

## 1. Install

`@povio/pyro` bundles the browser for macOS 14+ (Apple silicon & Intel) and Linux x64/arm64 (glibc 2.39+, e.g. Ubuntu 24.04)—no `playwright install` step. `pyro run` executes tests via `bun test`, so `bun` must be on `PATH`. Keep `@playwright/test` installed temporarily if running [both browsers side by side](/recipes/playwright-side-by-side).

::: info Before the first `@povio/pyro` release
Until `@povio/pyro` is on npm, install from a checkout and set `PYRO_BIN`, or use `@povio/lightning-panda` 0.0.33 ([Before the first release](/guide/installation#binary-resolution-order)).
:::

## 2. Rewrite imports

Replace `@playwright/test`, `playwright`, `playwright/test`, and `playwright-core` (including `import type`) across tests, fixtures, page objects, config, and shared helpers:

```sh
grep -rlE "['\"](@playwright/test|playwright/test|playwright-core|playwright)['\"]" \
    e2e playwright.config.ts \
  | xargs perl -pi -e 's{(["\x27])(?:\@playwright/test|playwright/test|playwright-core|playwright)\1}{$1\@povio/pyro/wright$1}g'
```

Review `git diff` and search the whole repo (`grep -rn "@playwright/test\|from 'playwright'" --include='*.ts' .`) so no shared helper loads Playwright. Subpath imports like `@playwright/test/reporter` are left untouched—remove custom reporter files from the test directory.

## 3. Config and projects

`pyro run` resolves config in order: `-c`/`--config` or `$PYRO_CONFIG` (`$PLAYWRIGHT_CONFIG`) → `pyro.config.{ts,mts,mjs,js}` → `playwright.config.{ts,mts,mjs,js}`. Existing configs work after updating imports:

| Item | Behaviour in Pyro |
| --- | --- |
| Browser projects | All projects run on Pyro. Remove `firefox`/`webkit` projects or filter with `--project` to avoid duplicate runs. |
| `devices` | Playwright 1.59.1 descriptors work (`viewport`, `userAgent`, `deviceScaleFactor`, `isMobile`, `hasTouch`); setting `userAgent` disables [booted pages](/playwright/boot-pools). |
| `dependencies` / `teardown` / `globalSetup` | Supported; `globalSetup` receives resolved `FullConfig`. |
| `reporter` / `use.trace` | `reporter` is ignored (use `--reporter list\|line\|dot`); `use.trace` is a no-op. |
| `use.screenshot` / `use.video` | Supported; video requires `ffmpeg` ([Video](/playwright/runner#video)). |

See [Config and the test runner](/playwright/runner) for all honoured fields.

## 4. Run, scripts, and cleanup

```json
{
  "scripts": {
    "e2e": "pyro run",
    "e2e:update": "pyro run -u",
    "e2e:one": "PYRO_CONFIG=playwright.config.ts bun test"
  }
}
```

Plain `bun test` runs a single file in one process without workers, project dependencies, or `pyro run`'s reporter, and counts runtime `test.skip()` as passed.

Once migrated, remove Playwright packages, `playwright install` steps, `show-report`/`codegen`/`--ui`/`--trace` scripts, and `@playwright/test` from `tsconfig.json` `types`:

```sh
bun remove @playwright/test playwright playwright-core
```

## 5. CI and re-baselining

```yaml
jobs:
  e2e:
    runs-on: ubuntu-24.04          # glibc 2.39
    steps:
      - uses: actions/checkout@v4
      - uses: oven-sh/setup-bun@v2
      - run: bun install --frozen-lockfile
      - run: bunx pyro run --reporter dot
```

- Remove `playwright install --with-deps`, browser caches, report/trace uploads, and `merge-reports` jobs; keep `--shard i/n` if needed ([Sharding in CI](/recipes/playwright-ci-without-sharding)).
- `test-results/` still receives failure screenshots/videos; exit status is `1` on failure.
- Re-baseline Chromium screenshots once on your target OS and commit both `.png` and `.json` display-list hash files ([Screenshots and snapshots](/playwright/snapshots)):

```sh
bunx pyro run -u all
```

## Side-by-side migration

Two ways to migrate incrementally:

1. **Split configs**: `pyro run` prefers `pyro.config.ts` (`testMatch`) while `playwright test` reads `playwright.config.ts` (`testIgnore`).
2. **Switch a shared fixtures module** with an env flag:

```ts
import * as pyro from '@povio/pyro/wright';
const stock = process.env.PW_STOCK ? await import('@playwright/test') : undefined;
export const test: typeof pyro.test = stock ? (stock.test as any) : pyro.test;
export const expect: typeof pyro.expect = stock ? (stock.expect as any) : pyro.expect;
```

See [Run the same suite on Chromium and Pyro](/recipes/playwright-side-by-side) for a full setup with separate snapshot paths and diffing.

## Typical first failures

| Symptom | Cause | Fix |
| --- | --- | --- |
| `page.click is not a function` (`fill`, `textContent`, `isVisible`, ...) | Selector-first page methods are not implemented. | Use locators: `page.locator(selector).click()`. |
| Every `toHaveScreenshot` fails | Baselines came from Chromium. | Re-baseline with `bunx pyro run -u all`. |
| `unknown field 'animations'` (`mask`, `caret`, `scale`) | Unsupported `toHaveScreenshot` options. | Remove them; only `threshold`, `maxDiffPixels`, `maxDiffPixelRatio`, `clip`, `fullPage`, `omitBackground`, `timeout` are accepted. |
| Spinner / `"Saving..."` assertion times out | Actions settle before returning; transient state already passed. | Assert the final state or `waitForResponse` ([Settling](/playwright/differences#actions-settle-before-they-return)). |
| `confirm()` acts as Cancel | Unlistened dialogs are auto-dismissed. | Register `page.on('dialog', ...)` before the action. |
| `toHaveRole('button')` fails on `<button>` | `toHaveRole` checks explicit `role` attribute only. | Use `getByRole('button')` or drop the assertion. |
| Element inside open shadow root not found | CSS and `getByRole` don't pierce shadow roots. | Use `getByText` or test via host element API. |
| Every test runs 3 times | All projects run on Pyro. | Remove Firefox/WebKit projects or pass `--project`. |
| `await page.goto(url)` returns `null` | [Booted pages](/playwright/boot-pools) convert `goto` to a route change. | Check status with `waitForResponse`, or exclude route from `boot`. |
| `recordVideo encodes videos with ffmpeg, and there is none` | Video enabled without `ffmpeg`. | Install `ffmpeg` or set `PYRO_FFMPEG` ([Video](/playwright/runner#video)). |
| `getByTestId(/regex/)` or `click({ clickCount: 3 })` throws | Not supported yet. | Use string test ID; use `dblclick()` or `evaluate`. |
| `ENOENT: .../.auth/user.json` under plain `bun test` | Plain `bun test` skips project `dependencies`. | Use `pyro run`, or run the setup file first. |
| `Missing bundled browser: .../native/<platform>/pyro` | Installed from checkout without bundled binary. | Set `PYRO_BIN` ([Try today](/guide/installation#binary-resolution-order)). |
| App reports unsupported browser / undefined web API | Pyro UA and partial web API surface. | Check [Web platform support](/reference/web-platform). |

## Next

- [Triage the first red run](/recipes/playwright-triage-first-failures)
- [Behaviour differences](/playwright/differences)
- [Config and the test runner](/playwright/runner)
