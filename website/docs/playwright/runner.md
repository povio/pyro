# Config and the test runner

`pyro run` mirrors `playwright test`: it reads your config, starts `webServer`s and `globalSetup` once, and runs project files in dependency order across `bun test` worker processes (one Pyro browser per worker).

```sh
pyro run [options] [test-filter...]
```

`test-filter` is a regex matched against the file's absolute or working-directory-relative path (`file.spec.ts:42` line filters are unsupported). Requires [Bun](https://bun.sh) on `PATH`.

## Flags

```sh
pyro run [options] [test-filter...]
  -c, --config <file>             config path (default: pyro.config.*, else playwright.config.*)
  --project <name>                run matching project(s) and dependencies (repeatable, *, case-insensitive)
  --no-deps                       skip dependencies of selected --project(s)
  -j, --workers <n|n%>            worker count or CPU percentage (default: config workers, else 50% CPUs)
  -g, --grep <regex>              include tests whose title path (file, describes, title, tags) matches
  --grep-invert <regex>           skip tests whose title path matches
  --retries <n>                   override retry count across config and projects
  --timeout <ms>                  override test timeout across config and projects
  -u, --update-snapshots [mode]   snapshot mode: changed (default with -u) | all | missing | none
  --fully-parallel                run every file's tests in parallel (fullyParallel: true)
  --shard <i/n>                   run shard i of n
  -x, --max-failures <n>          stop after 1 (-x) or n failures
  --reporter <name>               list (default) | line | dot
  --list                          list tests without running
  -q, --quiet                     suppress test console.log
  -h, --help                      print help
  --headed, --debug, --ui         warn and have no effect (Pyro is headless)
```

See [Snapshots](/playwright/snapshots#update-modes) for `-u` modes and [Sharding](#sharding) for `--shard`. Unknown flags (`--trace`, `--repeat-each`, `--last-failed`, `--forbid-only`, `--output`, ...) print `pyro run: unknown option <flag>` and exit `2`.

## Config fields

`defineConfig(config, ...overrides)` merges configs (`use` and `expect` merge key by key; a project's `expect` replaces top-level `expect`).

| Field | Scope | Notes |
| --- | --- | --- |
| `use` | config, project | Project `use` merges over config `use` ([`use` options](#use-options)). |
| `projects` | config | Per-project overrides, dependencies, and teardowns (fields below). |
| `testDir`, `testMatch`, `testIgnore` | config, project | Defaults: config dir and `**/*.@(spec\|test).?(c\|m)[jt]s?(x)`. |
| `timeout`, `retries` | config, project | Defaults: `30000` ms and `0`. |
| `expect.timeout` | config | Default `5000` ms for web-first assertions and `expect.poll`. |
| `expect.toHaveScreenshot`, `toMatchSnapshot`, `toMatchAriaSnapshot` | config, project | Snapshot defaults (`threshold`, `maxDiff*`, `pathTemplate`, `children`). |
| `outputDir` | config, project | Default `test-results` (per-test subdir by title path). |
| `snapshotDir`, `snapshotPathTemplate`, `updateSnapshots` | config, project | Snapshot location and update mode (`missing` when `-u` omitted). |
| `webServer`, `globalSetup`, `globalTeardown` | config | Single entry or array ([Workers, web servers, and hooks](#workers-web-servers-and-global-hooks)). |
| `workers`, `fullyParallel`, `shard`, `metadata` | config, project | `shard: { current, total }`; `metadata` feeds `testInfo.project.metadata`. |

- **Globs & RegExps**: Globs without `/` match the basename; RegExps match the absolute file path.
- **Project fields**: `name`, `use`, `testDir`, `testMatch`, `testIgnore`, `dependencies`, `teardown`, `fullyParallel`, `grep`, `grepInvert`, `outputDir`, `timeout`, `retries`, `snapshotDir`, `snapshotPathTemplate`, `expect`, `metadata`.
- **Snapshot defaults**: `toHaveScreenshot` / `toMatchSnapshot` / `toMatchAriaSnapshot` accept `threshold`, `maxDiffPixels`, `maxDiffPixelRatio`, `pathTemplate`, and `children`. (`--shard` overrides config `shard`.)

**Accepted and ignored**: `reporter`, `globalTimeout`, `maxFailures` (use `--max-failures`), `forbidOnly`, `reportSlowTests`, `quiet`, `preserveOutput`, `captureGitInfo`, `tsconfig`, `repeatEach`, and `webServer.{gracefulShutdown,name,ignoreHTTPSErrors}`.

## Projects

A file runs in every matching project (`testDir`, `testMatch`, `testIgnore`) with that project's `use` and optional `grep`/`grepInvert`.

### Dependencies and teardown

```ts
projects: [
  { name: 'setup', testMatch: /.*\.setup\.ts/, teardown: 'cleanup' },
  { name: 'cleanup', testMatch: /.*\.teardown\.ts/ },
  { name: 'app', dependencies: ['setup'], use: { storageState: '.auth/user.json' } },
]
```

- `dependencies` run in full before dependent projects start (unaffected by file filters, `--grep`, or `--shard`); `--no-deps` omits them.
- If a dependency fails, dependents are marked "did not run"; `teardown` projects always run after their dependents finish.
- Unknown, duplicate, circular, or teardown dependencies fail validation (e.g. `pyro: project 'app' has unknown dependency 'setup'`).
- Plain `bun test` skips dependencies and selects `$PYRO_PROJECT`, else the matching project, else the first project.

## Sharding

```sh
pyro run --shard 2/4
```

Tests from selected projects are balanced by test count into `n` parts (non-parallel tests in a file stay together; `fullyParallel` / `mode: 'parallel'` tests split individually). Dependencies run in full per shard. An empty shard prints `pyro run: shard 4 of 4 has no tests` and exits `0`.

## `use` options

All options are accepted on `use` and `browser.newContext()` (applied from first document, including popups):

| Option | Effect |
| --- | --- |
| `baseURL` | Base URL for `goto`, `waitForURL`, `toHaveURL`, routes, and `request`. |
| `viewport`, `screen` | Default `{ width: 1280, height: 720 }`; `null` uses browser size. |
| `deviceScaleFactor` | `devicePixelRatio` (screenshots render in device pixels). |
| `isMobile` | `<meta name="viewport">` mobile layout ([Mobile emulation](#mobile-emulation)). |
| `hasTouch` | Sets `maxTouchPoints` and coarse pointer media queries. |
| `storageState` | Preloads cookies and `localStorage` ([Network](/playwright/network#storagestate-and-cookies)). |
| `extraHTTPHeaders`, `userAgent` | Extra request headers and `User-Agent` override. |
| `colorScheme`, `reducedMotion` | Media emulation (`@media`, `matchMedia`). |
| `locale` | Document `navigator.language`, `Intl`, and `Accept-Language` (not workers). |
| `timezoneId` | Overrides `Date`, `Intl`, and `Temporal` (errors on Intel macOS). |
| `geolocation`, `permissions` | Geolocation mock and Permissions API (`geolocation` permission required). |
| `proxy` | HTTP proxy (`server`, `bypass`, `username`, `password`; no SOCKS/HTTPS). |
| `httpCredentials` | Basic auth (`origin`, `send: 'always'`). |
| `offline`, `ignoreHTTPSErrors` | Network offline mode and TLS certificate bypass. |
| `javaScriptEnabled` | Disables page scripts (`evaluate` still runs). |
| `bypassCSP`, `serviceWorkers` | Lifts CSP `nonce` hiding; `'block'` blocks SW registration. |
| `acceptDownloads` | `false` skips saving downloads. |
| `recordHar`, `recordVideo` | HAR and WebM recording. |
| `screenshot`, `video` | Runner failure screenshot and video capture. |
| `actionTimeout`, `navigationTimeout` | Default timeouts (unbounded defaults cap at 30 s in Pyro). |
| `testIdAttribute`, `contextOptions` | `getByTestId` attr (default `data-testid`) and base context options. |
| `pyro` | Browser connection, binary, args, and boot pools ([`use.pyro`](#use-pyro)). |

`request` bypasses context `proxy`. Accepted no-ops: `forcedColors`, `strictSelectors`, `channel`, `headless`, `launchOptions`, `connectOptions`, `trace`. `browserName` only sets the `browserName` fixture.

### Mobile emulation

`isMobile: true` (or `devices['iPhone 15']`, etc.) sizes the layout viewport from `<meta name="viewport">` (`width=device-width`, `initial-scale`, `minimum-scale`, `maximum-scale`, `user-scalable`, defaulting to `980px` if absent). Pinch zoom is unsupported, `tap()` clicks, and `isMobile`/`deviceScaleFactor` with `viewport: null` errors.

### Screenshots of failed tests

`use: { screenshot }` accepts `'off'` (default), `'on'`, `'only-on-failure'`, `'on-first-failure'`, or `{ mode, fullPage, omitBackground }`. Open pages (including on timeout) are captured right after the test before `afterEach` hooks into `testInfo.outputDir` (`test-failed-1.png` / `test-finished-1.png`) and attached to the failure report.

### Video

```ts
use: { video: 'retain-on-failure' }
```

- `recordVideo: { dir, size }` (context) and `use: { video }` (`'off'`, `'on'`, `'retain-on-failure'`, `'on-first-retry'`, or `{ mode, size }`) record VP8 WebM at up to 25 fps (scaled to 800×800 unless `size` is set). Runner files (`video.webm`, `video-1.webm`, ...) attach to failed tests; `page.video()` provides `path()`, `saveAs()`, `delete()`.
- **Requires `ffmpeg`**: uses `$PYRO_FFMPEG`, `ffmpeg` on `PATH`, or `bunx playwright install ffmpeg` (errors with `browser.newContext: recordVideo encodes videos with ffmpeg, and there is none` if missing).
- Frames render only on visual changes (CSS animations show end state). System `ffmpeg` encodes inline; Playwright's `ffmpeg` and `'retain-on-failure'` buffer JPEGs until close (passing tests under `'retain-on-failure'` are skipped). `showActions` / `video.show` are no-ops.

### use.pyro

| Field | Default | Meaning |
| --- | --- | --- |
| `wsEndpoint` | `$PYRO_WS` | Shared `pyro serve` WebSocket URL; omitted launches one browser per worker. |
| `bin` | `$PYRO_BIN`, else bundled binary | Pyro binary path. |
| `args` | none | Extra `pyro serve` flags (e.g. `['--static', 'http://app.test=./dist']`, `['--proxy', ...]`). |
| `boot` | none | Pre-booted pages ([Booting pages ahead](/playwright/boot-pools)). |

`pyro` is a worker option (`test.use({ pyro: ... })`); each distinct value gets its own browser.

## Environment variables

| Variable | Meaning |
| --- | --- |
| `PYRO_CONFIG` | Config path (`PLAYWRIGHT_CONFIG` fallback). |
| `PYRO_PROJECT` | Project name for plain `bun test`. |
| `PYRO_UPDATE_SNAPSHOTS` | Snapshot mode (`all`, `changed`, `missing`, `none`; `1`/`true` = `changed`). |
| `PYRO_RETRIES`, `PYRO_TIMEOUT` | Override retries or test timeout. |
| `PYRO_CONCURRENT` | `1` runs `mode: 'parallel'` tests concurrently inside a worker. |
| `PYRO_WS` | Shared `pyro serve` WebSocket URL. |
| `PYRO_BIN` | Pyro browser binary path. |
| `PYRO_FFMPEG` | `ffmpeg` executable path for video recording. |

See [Environment variables](/reference/env) for browser-level variables.

## Workers, web servers, and global hooks

- **Workers**: Files distribute largest-first round-robin; `fullyParallel` / `mode: 'parallel'` tests spread across workers (sequential inside each worker unless `PYRO_CONCURRENT=1`). `beforeAll`/`afterAll` run in every worker that executes part of that `describe`. Idle workers exit before starting a browser.
- **`webServer`**: Starts once before workers. Reuses an already-listening `url`/`port` unless `reuseExistingServer: false`. Polls `url` (`<404` or `405`) or TCP `port` every 100 ms up to `timeout` (default 60 s). `stdout: 'pipe'` prints output; `stderr: 'ignore'` hides it. Stopped on exit.
- **`globalSetup` / `globalTeardown`**: Run once in the `pyro run` process with resolved `FullConfig`; a function returned by `globalSetup` runs at teardown.

## Timeouts

A timed-out test cancels its active browser command (falling back to closing pages if unresponsive for 2 s), keeping pages intact for `screenshot`, `afterEach`, and fixture teardown (given their own `max(project.timeout, test.timeout)` budget).

## Reporting and plain `bun test`

- **Reporting**: `list` (and `line`) prints `[project] › file › title`; `dot` prints `·`/`±`/`°`/`F`. Worker `console.log` prefixes `[w0]`, `[w1]`, ... Failures, attachments, outside-test errors, flaky/skipped/"did not run" counts follow; exit status is `1` on any failure or worker crash.
- **Plain `bun test`**: `PYRO_CONFIG=playwright.config.ts bun test ./e2e/foo.spec.ts` runs in one process without workers, project dependencies, sharding, or runner reporting (runtime `test.skip()` counts as passed with `↳ skipped: <title>`).

## Next

- [Fixtures, hooks and steps](/playwright/fixtures)
- [Sharding in CI](/recipes/playwright-ci-without-sharding)
- [Sign in once (setup project)](/recipes/playwright-setup-project-auth)
