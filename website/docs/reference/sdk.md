# SDK: Pyro and Page

TypeScript API for launching/connecting to Pyro, declaring profiles, opening pages, and executing batched [`Pyro.run`](/reference/pyro-run) steps on Bun or Node.js 22+. Builders are in [SDK: locators and steps](/reference/steps).

```ts
import { Pyro, button, check, dialog } from '@povio/pyro';

const pyro = await Pyro.launch();
await pyro.profile('employee', { url: 'http://localhost:5173/platform', localStorage: { token } });
await using page = await pyro.page({ as: 'employee', route: `/positions/${id}` });
const r = await page.run([
  button('Settings').click(),
  dialog().hasText('will be closed').button('Close Position').click(),
  check.request('POST', `/positions/${id}/close`).status(200),
  check(button('Reopen Position')).count(1),
]);
pyro.close();
```

## Entry points {#entry-points}

Bun loads TS sources directly via the `bun` export condition; Node 22+ loads `dist/*.js`.

| Import | Exports | Reference |
| --- | --- | --- |
| `@povio/pyro` | `Pyro`, `Page`, `RunError`, `ProfileSetupError`, `ScreenshotMismatchError`, `FrameFifo`, `Cdp`, `CdpError`, screenshot helpers, step/locator builders | This page, [steps](/reference/steps) |
| `@povio/pyro/e2e` | Spec-file API (`test`, `describe`, `browser`, `defer`, `Setup`, …) | [below](#e2e) |
| `@povio/pyro/wright` | Playwright-compatible API (`chromium`, `Browser`, `Page`, `Locator`, `expect`, `test`, …) | [Playwright overview](/playwright/overview) |
| `@povio/pyro/test` | `@playwright/test` replacement (`test`, `expect`, config helpers) | [Config & runner](/playwright/runner) |
| `@povio/pyro/agent` | (>0.0.33) `createBrowserTools`, `toAnthropicTools`, `toOpenAITools` | [AI agents](/scraping/agents) |

## Pyro {#pyro}

### Launch, connect, and properties {#launch}

<span id="connect"></span><span id="connect-options"></span><span id="properties"></span>

```ts
static Pyro.launch(opts?: ConnectOptions & { bin?: string; args?: string[] }): Promise<Pyro>
static Pyro.connect(wsUrl: string, opts?: ConnectOptions): Promise<Pyro>
type ConnectOptions = { connections?: number }; // default 1
```

- `launch()` spawns `pyro serve --host 127.0.0.1 --port <free> ...args` in a POSIX process group (stdout discarded, stderr inherited, `PYRO_PARENT_PID` set to current PID), polls `GET /json/version` every 5 ms up to 15 s (else throws `pyro serve did not start: ...` and kills group), and checks `Pyro.capabilities`.
- `connect()` attaches to a running server (`close()` closes connections only; servers without `Pyro.capabilities` are treated as non-fork).
- Multiple `connections` create separate browser threads/pools (`page()` picks fewest open pages); with `--fork`, every page opens its own connection anyway.

| Member | Type | Description |
| --- | --- | --- |
| `bin` (launch opt) | `string` | Binary path (default `$PYRO_BIN`, else bundled binary). |
| `args` (launch opt) | `string[]` | Extra [serve options](/reference/serve) (e.g. `['--fork', '--static', 'http://app.test=./dist']`). |
| `wsEndpoint` | `string` | Server CDP WebSocket URL (share across processes for `--fork`). |
| `cdp` | [`Cdp`](#cdp) | First connection for raw browser-level commands. |
| `stats` | `{ prepared, preparedBooting, fresh }` | Counts of pool hits, still-booting pool hits, and on-demand fresh pages. |

### Profiles {#profile}

<span id="profile-type"></span><span id="adopt"></span><span id="release-profile"></span><span id="warm"></span>

```ts
pyro.profile(name: string, profile: Profile): Promise<void>
pyro.adopt(name: string): Promise<void>
pyro.releaseProfile(name: string): Promise<void>
pyro.warm(name: string, timeoutMs = 5000): Promise<void>
```

| `Profile` field | Type | Default | Description |
| --- | --- | --- | --- |
| `url` | `string` | required | Boot URL for pages of this profile. |
| `localStorage` | `Record<string, string>` | — | Written via first init script (applies to every origin visited). |
| `initScripts` | `string[]` | — | Scripts run before document scripts in every frame/document. |
| `viewport` | `{ width, height }` | `1920×1080` | Viewport size in CSS px. |
| `pool` | `number` | `2` | Pre-booted pages per connection (1–8; ignored with `--fork`). |
| `prepare` | `boolean` | `true` | `false` disables pre-booting (fresh page on each `page({ as })`). |
| `setup` | [`StepLike[]`](/reference/steps) | — | `--fork` only: steps run once in template; pages fork from resulting state. |
| `base` | `string` | — | `--fork` only: fork from another profile's snapshot before running `setup`; inherits `userAgent`/proxy. |
| `userAgent` | `string` | Pyro's UA | (>0.0.33) Context `User-Agent` header + `navigator.userAgent` (including `setup` and layout fetches). |
| `proxyServer` | `string` | server `--proxy` | (>0.0.33) HTTP proxy `http://[user:pass@]host:port` or `direct://`. |
| `proxyBypassList` | `string` | — | (>0.0.33) Chrome `--proxy-bypass-list` syntax (requires `proxyServer`). |

- **Queueing & sharing:** `profile`, `adopt`, and `releaseProfile` serialize in call order (waiting for `--fork` `setup` runs outside the queue). Under `--fork`, names are server-wide: matching definitions adopt without rebooting; mismatched definitions (including `userAgent`/proxy) fail while held; `profile()` awaits `setup` and throws `ProfileSetupError` on failure (≤ 0.0.33 did not wait).
- **`adopt(name)`:** Holds another client's `--fork` profile without re-declaring (`page()`/`profile()` auto-adopt). Throws `no profile <name>: adopting a profile needs pyro serve --fork`, `no profile <name> on this server: ...`, or `ProfileSetupError`.
- **`releaseProfile(name)`:** Drops `--fork` hold (retires when no holders/dependents remain) or unregisters non-fork pool pages (ignoring aliases/unknowns).
- **`warm(name, timeoutMs)`:** Waits for pool readiness (or forked page readiness under `--fork`); throws `no booted page for <name> after <ms> ms` or `ProfileSetupError`.

#### ProfileSetupError {#profilesetuperror}

Thrown (>0.0.33) by `profile()`, `adopt()`, `warm()`, and `page({ as })` when a `--fork` `setup` or `base` fails (`name` is `'Error'`, check with `instanceof ProfileSetupError`). Properties: `profile: string`, `step: number | undefined` (0-based index in `setup`, `undefined` on page load timeout or `base` failure). Retrying `pyro.profile()` re-runs setup.

### Opening pages and closing {#page}

<span id="close"></span>

```ts
pyro.page(opts?: { as?: string; route?: string; url?: string; initScripts?: string[] }): Promise<Page>
pyro.close(): void
```

| `page()` option | Description |
| --- | --- |
| `as` | Profile name (takes pooled page, or boots fresh if none ready; throws if unknown or failed `ProfileSetupError`). Without `as`, opens blank page in new context. |
| `route` | Client-side [`route`](/reference/steps#route) step prepended to first `run()`. |
| `url` | Full [`goto`](/reference/steps#goto) step prepended to first `run()` (replaces fresh page's profile URL nav). |
| `initScripts` | Page-only init scripts (forces fresh boot instead of pooled page). |

Still-booting pool pages get [`loaded()`](/reference/steps#loaded) prepended. Under `--fork`, each page gets a `?profile=<id>` connection whose process exits on `page.close()`. `pyro.close()` closes all connections and sends `SIGTERM` to a launched server's process group.

## Page {#page-class}

<span id="run"></span><span id="match-screenshot"></span><span id="add-init-script"></span><span id="send"></span><span id="page-close"></span>

| Member / Method | Signature / Type | Description |
| --- | --- | --- |
| `sessionId`, `targetId`, `browserContextId` | `string` | CDP session, target/main-frame ID, and context ID. |
| `prefix` | `StepLike[]` | Pending opening steps (`route`/`url`/`loaded()`); cleared on first `run()`. |
| `run(steps, opts?)` | `(StepLike[], { timeout?: number }) => Promise<RunResult>` | Executes [`Pyro.run`](/reference/pyro-run) in one round trip (default step timeout `5000` ms, max `600000`). Throws [`RunError`](#run-error) or [`ScreenshotMismatchError`](#screenshot-mismatch-error). |
| `matchScreenshot(name, opts?)` | `(string, ScreenshotOptions?) => Promise<ScreenshotResult>` | Runs a single [`matchScreenshot`](/reference/steps#matchscreenshot) step. |
| `captureFrame(opts?)` | `({ format?, path?, clip? }) => Promise<Frame>` | (>0.0.33) Captures raw viewport/`clip` pixels ([Raw frames](/scraping/pdf#raw-frames)). |
| `addInitScript(source)` | `(string) => Promise<void>` | Runs `source` before scripts on future navigations (`Page.addScriptToEvaluateOnNewDocument`). |
| `send<T>(method, params?)` | `(string, object?) => Promise<T>` | Sends a raw CDP command on this page's session. |
| `close()` / `[Symbol.asyncDispose]()` | `() => void` / `() => Promise<void>` | Disposes target & context (or closes `--fork` connection). Supports `await using`. |

### RunResult and RunError {#run-result}

<span id="run-error"></span>

```ts
type RunResult = {
  values: Record<string, unknown>; // keyed by `as` (`read`, `evaluate`, `download`, `downloadCount`, `popup`)
  screenshots: Record<string, ScreenshotResult>;
  results: unknown[];              // one entry per passed step (excludes prefix steps)
  requests: { method: string; url: string; status: number | null; error: string | null; ms: number | null }[];
  ms: number;
};

class RunError extends Error { readonly step: number; } // negative if a prefix step failed
```

`RunError.message` starts with `step <n> (<what>):` or `opening the page (<step JSON>):` followed by the browser error.

### captureFrame() and FrameFifo {#capture-frame}

<span id="frame-fifo"></span>

```ts
type RawFormat = 'rgba' | 'rgb24' | 'yuv420p'; // yuv420p = I420 BT.601 limited range
type Frame = { width: number; height: number; bytes: number; data: Buffer; ms: Record<string, number> };

class FrameFifo {
  constructor(path: string); // mkfifo -m 600; path must be absolute and non-existent
  readonly path: string;
  open(): Promise<void>;     // start reader (e.g. ffmpeg) first; resolves once reader opens
  close(): Promise<void>;    // closes stream and unlinks FIFO
}
```

Passing `path` to `captureFrame({ format, path, clip })` appends raw frames directly to a file or `FrameFifo` on the browser's host (`data` is empty). `Frame.ms` includes `snapshot`, `layout`, `scene`, `raster`, `encode`, `write`, `total`, and `cpu`.

## Screenshots {#screenshots}

<span id="screenshot-options"></span><span id="screenshot-result"></span><span id="screenshot-mismatch-error"></span><span id="update-mode"></span><span id="screenshot-matchers"></span>

Baselines live at `<dir>/<name>.png` + `<name>.json` (`{ sceneHash, width, height }`; `dir` defaults to `__screenshots__` next to the test file). See [`matchScreenshot`](/reference/steps#matchscreenshot).

- **`ScreenshotResult`:** `{ name, pass, hashHit, recorded, diffPixels, sceneHash, width, height, ms, files?: { baseline?, actual?, diff? } }`. `hashHit: true` skipped rasterization and pixel diff.
- **`ScreenshotMismatchError`:** Thrown on mismatch (writes `.actual.png`/`.diff.png`) or missing baseline outside update mode (`wrote <path>`). Exposes `readonly result: ScreenshotResult`.
- **`updateMode(): boolean`:** `true` when `PYRO_UPDATE_SNAPSHOTS` is `1`/`true`/`all`/`changed`, or process flags include `--update-snapshots`/`-u`.
- **`screenshotMatchers`:** Register `expect.extend(screenshotMatchers)` in `bun:test` for `await expect(page).toMatchScreenshot(name, opts?)`.

## Cdp and CdpError {#cdp}

<span id="cdp-error"></span>

```ts
class Cdp {
  static open(url: string): Promise<Cdp>;
  send<T = any>(method: string, params?: object, sessionId?: string): Promise<T>;
  post(method: string, params?: object, sessionId?: string): void; // fire-and-forget
  on(method: string, fn: (params: any, sessionId?: string) => void): () => void;
  onClose(fn: (error: Error) => void): void;
  get isClosed(): boolean;
  close(): void;
}
class CdpError extends Error { readonly method: string; readonly code: number; readonly data?: unknown; }
```

## e2e module (`@povio/pyro/e2e`) {#e2e}

Spec-file API for [`pyro e2e`](/reference/cli#e2e) sharing one concurrency queue and one `--fork` browser ([guide](/e2e/runner)).

| Export | Behavior |
| --- | --- |
| `test(name, fn, timeout?)`, `it` | Register concurrent test (`number` or `{ timeout }`; no `fn` = todo; supports `done` callback). Variants: `.serial`, `.concurrent`, `.skip`, `.todo`, `.only`, `.if(cond)`, `.skipIf(cond)`. |
| `describe(name, fn)` | Synchronous group. Variants: `.serial` (sequential tests), `.skip`, `.todo`, `.only`, `.if(cond)`, `.skipIf(cond)`. |
| `beforeAll`, `afterAll`, `beforeEach`, `afterEach` | `(fn, timeout?)`. Outer `beforeEach` first, inner `afterEach` first. Top-level hooks in `--preload` apply to all specs. |
| `setDefaultTimeout(ms)` | Default test/hook timeout (default `30000` or `--timeout`). |
| `defer(fn)` | LIFO cleanup after current test (from test/each hooks) or describe (from `All` hooks / describe body). |
| `browser()` | `Promise<Pyro>`: lazily launches shared `pyro serve --fork`; auto-closes pages opened per test (even on `TimeoutError`). |
| `setupResult<T>()` | Returns `--setup` module's `setup()` result (throws without `--setup`). |
| `testInfo()` | Returns `{ file, name, titlePath } \| undefined` for running test. |
| `expect` | Re-export of `bun:test`'s `expect`. |

### Setup (`--setup <module>`) {#e2e-setup}

```ts
type Setup<T = unknown> = {
  setup?: () => T | Promise<T>;                                      // runs before specs load
  browser?: (result: T) => { args?: string[]; bin?: string } | Promise<{ args?: string[]; bin?: string }>;
  teardown?: (result: T) => unknown;                                 // runs after run (even on interrupt)
};
```
