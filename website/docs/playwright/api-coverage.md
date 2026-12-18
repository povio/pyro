# API coverage

Class-by-class implementation status for `@povio/pyro/wright` (verified against `packages/pyro/src/wright/`). See [Fixtures](/playwright/fixtures), [Runner](/playwright/runner), and [Assertions](/playwright/assertions) for runner/matcher coverage.

```ts
import { chromium, test, expect, request, devices } from '@povio/pyro/wright';
```

**Legend**: **Supported** (matches Playwright), **Partial** (works with noted limits), **No-op** (exists, does nothing), **Not supported** (omitted/type error or throws).

## Module exports

| Export | Status | Notes |
| --- | --- | --- |
| `test`, `expect`, `defineConfig`, `request` | Supported | `request.newContext()` supported. |
| `chromium` | Partial | `launch`, `connectOverCDP`, `connect`, `name`. |
| `firefox`, `webkit`, `_android`, `_electron` | Not supported | Omitted. |
| `devices` | Supported | Playwright 1.59.1 descriptors (`defaultBrowserType` ignored). |
| `errors` | Partial | `errors.TimeoutError` only. |
| `selectors` | Partial | `setTestIdAttribute()` is a no-op; `register()` throws. |
| TypeScript types | Supported | `Page`, `Locator`, `BrowserContext`, `PlaywrightTestConfig`, etc. |

## BrowserType (`chromium`) & Browser

| API | Status | Notes |
| --- | --- | --- |
| `chromium.launch(opts)` | Partial | Takes `bin`, `args`, `boot`; standard launch opts ignored. |
| `chromium.connectOverCDP` / `connect` | Supported / Partial | Connects to `pyro serve`; `timeout`/`headers` ignored; no server protocol. |
| `chromium.name()` | Supported | Returns `'chromium'`. |
| `chromium` server & persistent APIs | Not supported | `launchPersistentContext`, `launchServer`, `executablePath`. |
| `browser` contexts & pages | Supported | `newContext()`, `newPage()`, `contexts()`, `isConnected()`, `close()`. |
| `browser.on/once/off('disconnected')` | Supported | Test `newContext()` inherits `use` options. |
| `browser.version()`, `browserType()` | Partial | Returns `'pyro'` and `{ name: () => 'chromium' }`. |
| `browser` CDP, tracing & listeners | Not supported | `newBrowserCDPSession()`, `startTracing()`, `stopTracing()`, `removeAllListeners()`. |

## BrowserContext

- **Pages & scripts (supported):** `newPage()`, `pages()`, `browser()`, `close()`, `addInitScript()`, `exposeFunction()`, `exposeBinding()` (`frame` is main frame).
- **Cookies & routing (supported):** `addCookies()`, `cookies()` (needs `url` or `domain`), `route()`, `unroute()`, `unrouteAll()` (`behavior` ignored), `routeFromHAR()` (replay & `update: true`).
- **Network, clock & permissions (supported):** `setExtraHTTPHeaders()`, `setDefaultTimeout()`, `setDefaultNavigationTimeout()`, `newCDPSession()`, `clock`, `waitForEvent()`, `grantPermissions()`, `clearPermissions()` (unknown permissions throw), `setGeolocation()` (`null` clears), `setOffline()`.

| Method | Status | Notes |
| --- | --- | --- |
| `clearCookies(opts)` | Partial | Clears all cookies (filter options ignored). |
| `storageState({ path })` | Partial | Open-page `localStorage` only; no `indexedDB`; creates parent dirs. |
| `request` | Partial | Separate cookie jar from browser context. |
| `on/once/off` | Partial | `page`, `close`, `console`, `request`, `response`, `requestfinished`, `requestfailed`. |
| `tracing` | No-op | `start`, `stop`, `startChunk`, `stopChunk`, `group`, `groupEnd`. |
| `routeWebSocket()`, `setHTTPCredentials()` | Not supported | Also omits `serviceWorkers()`, `backgroundPages()`, `removeAllListeners()`. |

`on/once/off` omits `dialog`, `weberror`, `serviceworker`, and `backgroundpage`.

### Context options

See [Runner](/playwright/runner#use-options) and [Differences](/playwright/differences#context-options) for full semantics.

- **Supported:** `baseURL`, `viewport`, `screen`, `deviceScaleFactor`, `hasTouch`, `storageState`, `extraHTTPHeaders`, `userAgent`, `colorScheme`, `reducedMotion`, `geolocation`, `permissions`, `httpCredentials`, `ignoreHTTPSErrors`, `offline`, `javaScriptEnabled`, `acceptDownloads`, `recordHar`, `serviceWorkers`.
- **Partial:** `isMobile` (`<meta name="viewport">`, no zoom), `locale` (document-only), `timezoneId` (no Intel macOS), `proxy` (HTTP-only), `bypassCSP` (nonce-only), `recordVideo` (needs `ffmpeg`).
- **Accepted, no effect:** `forcedColors`, `strictSelectors`.

## Page

- **Navigation & viewport (supported):** `reload()` (returns document `Response`), `url()`, `title()`, `content()`, `setContent()`, `setViewportSize()`, `viewportSize()`, `addInitScript()`.
- **Locators (supported):** `locator()`, `getByRole()`, `getByText()`, `getByLabel()`, `getByPlaceholder()`, `getByAltText()`, `getByTitle()`, `getByTestId()`, `frameLocator()` (`getByAltText`/`getByTitle`/`getByTestId` accept strings only).
- **DOM & evaluation (supported):** `evaluate()`, `evaluateHandle()`, `$()`, `$$()`, `$eval()`, `$$eval()`, `ariaSnapshot()` (supports `mode: 'ai'`).
- **Waiting & events (supported):** `waitForSelector()`, `waitForLoadState()`, `waitForURL()`, `waitForTimeout()`, `waitForRequest()`, `waitForResponse()`, `waitForEvent()`, `on`/`once`/`off`/`addListener`/`removeListener`/`removeAllListeners`.
- **Network & bindings (supported):** `route()`, `unroute()`, `unrouteAll()`, `routeFromHAR()`, `exposeFunction()`, `exposeBinding()`, `setExtraHTTPHeaders()`.
- **Frames, input & lifecycle (supported):** `mainFrame()`, `frames()`, `frame()`, `context()`, `isClosed()`, `close()` (ignores `runBeforeUnload`), `keyboard`, `mouse`, `clock`, `coverage`, `workers()`, `setDefaultTimeout()`, `setDefaultNavigationTimeout()`, `video()` (`Video` or `null`).

| Method | Status | Notes |
| --- | --- | --- |
| `goto(url, opts)` | Partial | `waitUntil` (`commit` = `domcontentloaded`), `timeout`; `referer` ignored; `null` on [booted page](/playwright/boot-pools). |
| `goBack()`, `goForward()` | Partial | Return `null`. |
| `waitForFunction(fn, arg, opts)` | Partial | `polling` in ms (`'raf'` polls every 16 ms). |
| `addScriptTag()`, `addStyleTag()` | Partial | Return `null` instead of `ElementHandle`. |
| `emulateMedia()` | Partial | `forcedColors` ignored. |
| `screenshot()` | Partial | `path`, `fullPage`, `clip`, `type`, `quality`, `omitBackground` (PNG), `raw` ([Raw frames](/playwright/snapshots#raw-frames)). |
| `pdf()` | Partial | Raw CDP `Page.printToPDF` options in inches; creates parent dirs. |
| `request`, `opener()` | Partial | Separate cookies; `opener()` always `null`. |
| `bringToFront()`, `pause()` | No-op | — |
| `routeWebSocket()`, `touchscreen`, `accessibility` | Not supported | Also omits `waitForNavigation()`, `addLocatorHandler()`, `removeLocatorHandler()`, `requestGC()`. |

`goto()` returns the document `Response` and accepts `waitUntil` (`load`, `domcontentloaded`, `commit`, `networkidle`). `screenshot()` ignores `mask`, `animations`, `caret`, `scale`, and `style`. Also unsupported on `Page`: `consoleMessages()`, `pageErrors()`, `requests()`, and selector-first action/read methods (`click`, `fill`, `textContent`, ...)—use locators instead.

**Page events**: Supported: `close`, `console`, `dialog`, `domcontentloaded`, `download`, `filechooser`, `frameattached`, `framedetached`, `framenavigated`, `load`, `pageerror`, `popup`, `request`, `requestfailed`, `requestfinished`, `response`, `websocket`, `worker`. Not supported: `crash`.

## Frame

- **Supported:** `locator()`, `getBy*()`, `frameLocator()`, `url()`, `name()`, `page()`, `parentFrame()`, `childFrames()`, `isDetached()`, `frameElement()`, `waitForLoadState()`, `waitForURL()`, `waitForSelector()`, `waitForFunction()`, `waitForTimeout()`, `$()`, `$$()`, `$eval()`, `$$eval()`.
- **Partial:** `goto()`, `evaluate()`, `evaluateHandle()`, `content()`, `title()` — child `goto()` sets `location.href` and returns `null`; child frame eval/reads fail if cross-origin.
- **Not supported:** `addScriptTag()`, `addStyleTag()`, `setContent()`, `waitForNavigation()`, selector-first methods.

## Locator & FrameLocator

- **Chaining & filtering (supported):** `locator()`, `getBy*()`, `frameLocator()`, `contentFrame()`, `page()`, `filter()`, `and()`, `or()` (same frame required), `nth()`, `first()`, `last()`, `all()`, `count()`.
- **Actions & forms (supported):** `selectOption()`, `setInputFiles()`, `focus()`, `blur()`, `dispatchEvent()`, `scrollIntoViewIfNeeded()`, `selectText()`.
- **Reads & state (supported):** `textContent()`, `innerText()`, `innerHTML()`, `inputValue()`, `getAttribute()`, `allTextContents()`, `allInnerTexts()`, `boundingBox()`, `isVisible()`, `isHidden()`, `isEnabled()`, `isDisabled()`, `isChecked()`, `isEditable()`.
- **Handles, eval & waiting (supported):** `evaluate()`, `evaluateAll()`, `evaluateHandle()`, `elementHandle()`, `elementHandles()`, `waitFor()`, `ariaSnapshot()` (`mode: 'ai'`, `depth`).

| Method | Status | Notes |
| --- | --- | --- |
| `click()`, `dblclick()`, `tap()` | Partial | `clickCount` 1–2; `tap()` is a click; `delay`/`force` ignored. |
| `hover()`, `fill()`, `clear()`, `press()`, `pressSequentially()` | Partial | `delay`/`force` ignored. |
| `check()`, `uncheck()`, `setChecked()`, `dragTo()` | Partial | `force` and drag positions ignored. |
| `screenshot()` | Partial | Clips to bounding box. |
| `highlight()` | No-op | — |
| `describe()`, `type()`, `FrameLocator.{first,last,nth}` | Not supported | — |

## ElementHandle & JSHandle

- **`ElementHandle` (supported):** actions, state checks, `getAttribute()`, `textContent()`, `innerText()`, `innerHTML()`, `boundingBox()`, `ownerFrame()`, `contentFrame()`, `scrollIntoViewIfNeeded()`, `screenshot()` (sets `data-pyro-handle` during actions; same option limits as `Locator`).
- **`ElementHandle` (partial):** `waitForElementState()` (`stable` returns immediately), `$()`, `$$()`, `$eval()`, `$$eval()` (CSS selectors only).
- **`ElementHandle` (not supported):** `waitForSelector()`, `type()`.
- **`JSHandle` (supported):** `evaluate()`, `evaluateHandle()`, `jsonValue()`, `getProperty()`, `getProperties()`, `asElement()`, `dispose()`, `[Symbol.asyncDispose]`.

## Network, events, and helpers

- **`Request`:** Supported: `url`, `method`, `headers`, `allHeaders`, `headerValue`, `postData`, `postDataBuffer`, `postDataJSON`, `resourceType`, `isNavigationRequest`, `response`, `failure`, `redirectedFrom`, `redirectedTo`. Partial: `frame()` (main frame), `timing()` (`-1`). Not supported: `headersArray`, `sizes`, `serviceWorker`.
- **`Response`:** Supported: `url`, `status`, `statusText`, `ok`, `headers`, `allHeaders`, `headerValue`, `request`, `frame`, `finished`. Partial: `body`/`text`/`json` (not on redirects/fulfilled routes; brief retention). Not supported: `headersArray`, `headerValues`, `securityDetails`, `serverAddr`, `fromServiceWorker`.
- **`Route`:** Supported: `request`, `continue`, `abort`, `fallback`, `fulfill`. Partial: `fetch()` (test-process `fetch`; `timeout` ignored).
- **`Download`:** Supported: `page`, `url`, `suggestedFilename`, `path`, `saveAs`, `failure`, `createReadStream`, `delete`. Partial: `cancel()` is no-op; `acceptDownloads: false` fails file reads.
- **`Dialog`:** Supported: `type`, `message`, `defaultValue`, `page`, `accept`, `dismiss` (auto-dismissed without listener).
- **`ConsoleMessage`:** Supported: `type`, `text`, `location`, `page`. Partial: `args()` always `[]`.
- **`Worker`:** Supported: `url`, `evaluate`, `evaluateHandle`, `isClosed`, `on('close')`, `waitForEvent` (dedicated workers only).
- **`FileChooser`:** Supported: `page`, `element`, `isMultiple`, `setFiles`.
- **`WebSocket`:** Supported: `url`, `isClosed`, `waitForEvent`, `waitForFrameSent`, `waitForFrameReceived`, `on/once/off` (`framesent`, `framereceived`, `socketerror`, `close`).
- **`APIRequestContext` & `APIResponse`:** Supported: `dispose` and all `APIResponse` methods (`url`, `status`, `statusText`, `ok`, `headers`, `headersArray`, `body`, `text`, `json`, `dispose`). Partial: `get`/`post`/`put`/`patch`/`delete`/`head`/`fetch` (`maxRetries` ignored); `storageState` (cookies only).
- **`Keyboard` & `Mouse`:** Supported: `keyboard.down/up`; all `Mouse` (`click`, `dblclick`, `move`, `down`, `up`, `wheel`). Partial: `keyboard.press/type/insertText` (`delay` ignored). Not supported: `Touchscreen.tap()`.
- **`Clock` & `Coverage`:** Supported: all `Clock` methods; `startCSSCoverage`/`stopCSSCoverage` (URL sheets only). Partial: `startJSCoverage`/`stopJSCoverage` ([caveats](/playwright/advanced#coverage)).
- **`CDPSession`:** Supported: `send`, `on`, `once`, `off`, `addListener`, `removeListener`, `detach`. Partial: Pyro CDP domains ([CDP coverage](/reference/cdp)).

**Not present at all**: Tracing files, HTML/JSON/JUnit/blob reporters, trace viewer, codegen, inspector, UI mode, component testing, Android/Electron automation, Firefox/WebKit browsers.

## Next

- [Triage the first red run](/recipes/playwright-triage-first-failures)
- [Behaviour differences](/playwright/differences)
- [Migrating a suite](/playwright/migration)
