# Behaviour differences

Pyro is not Chromium and executes each awaited call in one browser round trip, causing the differences below—most commonly, actions settle before returning so transient UI states must be asserted via final state or network responses.

```ts
// Transient spinners disappear before click() returns; verify the response + final state:
const saved = page.waitForResponse('**/api/save');
await page.getByRole('button', { name: 'Save' }).click();
expect((await saved).status()).toBe(200);
await expect(page.getByText('Saved')).toBeVisible();
```

## Actions settle before they return

`click()` and other actions (`focus()`/`blur()` excepted) return only once the page is quiet: no queued task, no action-started request running, no timer due within 50 ms, and no pending animation frame or navigation ([Settling](/guide/settling)). Open WebSockets, paused fake-clock timers, and `>50 ms` timers do not block settling.

- Transient states ("Saving...", spinners) are gone when `click()` returns; delay responses with `page.route()` if testing the spinner itself.
- `waitForLoadState('networkidle')` / `waitForTimeout()` after actions are usually redundant; `waitForResponse` started before the action still resolves.

## Dialogs

With `page.on('dialog')` registered **before** the action, dialogs wait for your handler; without one, dialogs auto-dismiss (`confirm()` → `false`, `prompt()` → `null`, `alert()` immediate). Answering after dismissal warns once.

## The browser is not Chromium

- **UA & projects**: `navigator.userAgent` is `Mozilla/5.0 (compatible; pyro/<version>)`. Every project runs on Pyro regardless of `browserName`.
- **Engine & APIs**: Runs JavaScriptCore (V8 stack-trace parsers see JSC format) with partial [web platform support](/reference/web-platform).
- **Rendering & layout**: Pyro's CPU renderer + OS fonts produce different pixels from Chromium and across OSes ([Snapshots](/playwright/snapshots)); `boundingBox`/`toBeInViewport`/scroll metrics can differ slightly.
- **Shadow DOM**: `getByText` pierces open shadow roots; CSS selectors, `getByRole`, `getByLabel`, and `getByPlaceholder` do not.

## Context options

| Option | Difference |
| --- | --- |
| `forcedColors`, `strictSelectors` | Accepted no-ops. |
| `proxy` | HTTP only (SOCKS/HTTPS error); auth sent on first request; `request` fixture bypasses it. |
| `timezoneId` | Errors on Intel macOS; each timezone opens its own CDP connection. |
| `locale` | Sets document `navigator.language(s)`/`Intl`/`Accept-Language`, not worker `Intl`. |
| `bypassCSP` | Pyro doesn't enforce CSP directives; option only stops header-driven `nonce` hiding. |
| `serviceWorkers: 'block'` | `register()` logs Playwright's warning and resolves `undefined`. |
| `isMobile` | `<meta name="viewport">` layout (`980px` default); no pinch zoom; `tap()` is a click. |
| `recordVideo` | Requires `ffmpeg` ([Video](/playwright/runner#video)); `showActions`/`video.show` ignored; CSS animations show end state. |

Options that alter page loading disable [booted pages](/playwright/boot-pools).

## Removed and deprecated APIs

Selector-first `Page`/`Frame` methods (`page.click(sel)`, `fill`, `check`, `hover`, `press`, `textContent`, `getAttribute`, `isVisible`, `dispatchEvent`, `dragAndDrop`, `selectOption`, ...) and deprecated APIs (`locator.type`, `elementHandle.type`, `noWaitAfter`, `page.accessibility`, `page.waitForNavigation`, `FrameLocator.first/last/nth`) are omitted (type errors and runtime `TypeError`). Use locators ([API coverage](/playwright/api-coverage)).

## Test runner and timeouts

- **Plain `bun test`**: reports runtime `test.skip()` as passed (`↳ skipped: <title>`).
- **Timeouts**: Action/navigation timeouts cap at **30 s** by default (max **600,000 ms**; Playwright defaults to `0`). On test timeout, the active command is cancelled within 2 s (otherwise pages close) while pages remain open for `screenshot`, `afterEach`, and teardown.
- **Screenshots on pass**: `use.screenshot` captures open pages right after the test body, not contexts closed mid-test.
- **Parallel & retries**: `parallel` tests run sequentially inside one worker unless `PYRO_CONCURRENT=1`; retries stay in the same worker; `serial` groups retry only the failed test.
- **CLI & output**: `test.step()` is omitted from logs; `reporter` and `use.trace` are ignored; unsupported CLI flags exit `2`.

## Network

- `page.request` / `context.request` keep their own cookie jar (unshared with browser context) and run in the test process alongside `route.fetch()`.
- `page.goto()` / `reload()` return the document `Response` (register a `request`/`response` listener to include `set-cookie`/`authorization` headers); `goBack()`, `goForward()`, and [booted-page](/playwright/boot-pools) `goto()` return `null`.
- `response.body()` is unavailable on redirects or route-fulfilled responses and is retained only briefly.
- `request.frame()` is always main frame; `request.timing()` fields are `-1`.
- `context.storageState()` captures `localStorage` only for origins with open pages; seeding adds a `__pyroStorageState` marker key.
- `page.routeWebSocket()` is not implemented.

## Assertions, locators, and DOM markers

- `toHaveRole` reads explicit `role` attributes only (not implicit HTML roles).
- `toHaveAccessibleDescription` reads `aria-description` / `title`; `toHaveAccessibleName` with RegExp or `ignoreCase` reads `aria-label` / text content.
- `toHaveScreenshot` `threshold` is per-channel (`0` default vs `0.2` perceptual), renders at `deviceScaleFactor`, and rejects `animations`/`caret`/`mask`/`maskColor`/`scale`/`stylePath`.
- Strict mode errors format as `strict mode violation: {"name":"Buy","role":"button"} matched 2 elements: ...`.
- `getByTestId`, `getByAltText`, `getByTitle` accept strings only; `clickCount` supports `1`/`2`; `delay` is ignored; `selectors.setTestIdAttribute()` is a no-op (use `use.testIdAttribute`).
- DOM marker attributes `data-pyro-frame` (on listed `<iframe>`s) and `data-pyro-handle` (during `ElementHandle` actions) may appear in DOM snapshots.

## Other API details

`ConsoleMessage.args()` returns `[]` (`text()` joins args); `page.pdf()` takes raw CDP `Page.printToPDF` options (inches, not `format`/`margin`); `page.screenshot()` ignores `mask`/`animations`/`scale`/`caret`/`style` and adds `raw`; `page.pause()`, `page.bringToFront()`, `locator.highlight()`, `download.cancel()`, and `context.tracing` are no-ops; `page.opener()` is `null`; `page.video()` is `null` without `recordVideo`; `browser.version()` returns `'pyro'`; `devices` ignores `defaultBrowserType`.

## Next

- [Triage the first red run](/recipes/playwright-triage-first-failures)
- [Run the same suite on Chromium and Pyro](/recipes/playwright-side-by-side)
- [API coverage](/playwright/api-coverage)
