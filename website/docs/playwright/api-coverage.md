# API coverage

Class-by-class implementation status for `@povio/pyro/wright` (verified against `packages/pyro/src/wright/`). See [Fixtures](/playwright/fixtures), [Runner](/playwright/runner), and [Assertions](/playwright/assertions) for runner/matcher coverage.

```ts
import { chromium, test, expect, request, devices } from '@povio/pyro/wright';
```

**Legend**: **Supported** (matches Playwright), **Partial** (works with noted limits), **No-op** (exists, does nothing), **Not supported** (omitted/type error or throws).

## Module exports

| Export | Status | Notes |
| --- | --- | --- |
| `test`, `expect`, `defineConfig`, `request` | Supported | `request.newContext()`. |
| `chromium` | Partial | `launch`, `connectOverCDP`, `connect`, `name`. |
| `firefox`, `webkit`, `_android`, `_electron` | Not supported | |
| `devices` | Supported | Playwright 1.59.1 descriptors (`defaultBrowserType` ignored: all run on Pyro). |
| `errors`, `selectors` | Partial | `errors.TimeoutError` only; `selectors.setTestIdAttribute()` is a no-op (`use.testIdAttribute` works), `register()` throws. |
| Types (`Page`, `Locator`, `BrowserContext`, `PlaywrightTestConfig`, ...) | Supported | Playwright type shapes. |

## BrowserType (`chromium`) & Browser

| Class / Method | Status | Notes |
| --- | --- | --- |
| `chromium.launch(opts)` | Partial | Takes `bin`, `args`, `boot`; Playwright launch options (`headless`, `executablePath`, `proxy`, ...) ignored. |
| `chromium.connectOverCDP(ep)` / `connect(ws)` | Supported / Partial | Connects to `pyro serve` (`ws://` or `http://host:port`); `timeout`/`headers` ignored; no Playwright server protocol. |
| `chromium.name()` | Supported | `'chromium'`. |
| `chromium.launchPersistentContext`, `launchServer`, `executablePath` | Not supported | |
| `browser.newContext()`, `newPage()`, `contexts()`, `isConnected()`, `close()`, `on/once/off('disconnected')` | Supported | Test `newContext()` inherits `use` options. |
| `browser.version()`, `browserType()` | Partial | Returns `'pyro'` and `{ name: () => 'chromium' }`. |
| `browser.newBrowserCDPSession()`, `startTracing()`, `stopTracing()`, `removeAllListeners()` | Not supported | |

## BrowserContext

| Method | Status | Notes |
| --- | --- | --- |
| `newPage()`, `pages()`, `browser()`, `close()` | Supported | |
| `addInitScript()`, `addCookies()`, `cookies()` | Supported | Cookie needs `url` or `domain`. |
| `clearCookies(opts)` | Partial | Clears all cookies (filter options ignored). |
| `storageState({ path })` | Partial | `localStorage` of open-page origins only; no `indexedDB`; creates parent dirs. |
| `route()`, `unroute()`, `unrouteAll()`, `routeFromHAR()` | Supported | `unrouteAll` `behavior` ignored; HAR replay & `update: true`. |
| `routeWebSocket()` | Not supported | |
| `exposeFunction()`, `exposeBinding()`, `setExtraHTTPHeaders()`, `setDefaultTimeout()`, `setDefaultNavigationTimeout()`, `newCDPSession()`, `clock`, `waitForEvent()`, `grantPermissions()`, `clearPermissions()`, `setGeolocation()`, `setOffline()` | Supported | `exposeBinding` `frame` is main frame; unknown permissions throw; `setGeolocation(null)` clears. |
| `request` | Partial | Separate cookie jar from browser context. |
| `tracing` | No-op | `start`, `stop`, `startChunk`, `stopChunk`, `group`, `groupEnd`. |
| `on/once/off` | Partial | `page`, `close`, `console`, `request`, `response`, `requestfinished`, `requestfailed` (no `dialog`, `weberror`, `serviceworker`, `backgroundpage`). |
| `setHTTPCredentials()`, `serviceWorkers()`, `backgroundPages()`, `removeAllListeners()` | Not supported | |

### Context options

See [Runner](/playwright/runner#use-options) and [Differences](/playwright/differences#context-options) for full semantics.

| Option | Status |
| --- | --- |
| `baseURL`, `viewport`, `screen`, `deviceScaleFactor`, `hasTouch`, `storageState`, `extraHTTPHeaders`, `userAgent`, `colorScheme`, `reducedMotion`, `geolocation`, `permissions`, `httpCredentials`, `ignoreHTTPSErrors`, `offline`, `javaScriptEnabled`, `acceptDownloads`, `recordHar`, `serviceWorkers` | Supported |
| `isMobile`, `locale`, `timezoneId`, `proxy`, `bypassCSP`, `recordVideo` | Partial (`<meta name="viewport">` / no zoom; doc-only locale; no Intel macOS timezone; HTTP-only proxy; nonce-only CSP; needs `ffmpeg`) |
| `forcedColors`, `strictSelectors` | Accepted, no effect |

## Page

| Method | Status | Notes |
| --- | --- | --- |
| `goto(url, opts)` | Partial | `waitUntil` (`load`, `domcontentloaded`, `commit` as `domcontentloaded`, `networkidle`), `timeout`; returns document `Response` (`null` on [booted page](/playwright/boot-pools)); `referer` ignored. |
| `reload()`, `url()`, `title()`, `content()`, `setContent()` | Supported | `reload()` returns document `Response`. |
| `goBack()`, `goForward()` | Partial | Return `null`. |
| `locator()`, `getByRole()`, `getByText()`, `getByLabel()`, `getByPlaceholder()`, `getByAltText()`, `getByTitle()`, `getByTestId()`, `frameLocator()` | Supported | `getByAltText`, `getByTitle`, `getByTestId` accept strings only. |
| `evaluate()`, `evaluateHandle()`, `$()`, `$$()`, `$eval()`, `$$eval()`, `waitForSelector()`, `waitForLoadState()`, `waitForURL()`, `waitForTimeout()`, `waitForRequest()`, `waitForResponse()`, `waitForEvent()`, `route()`, `unroute()`, `unrouteAll()`, `routeFromHAR()`, `on/once/off/addListener/removeListener/removeAllListeners`, `mainFrame()`, `frames()`, `frame()`, `context()`, `isClosed()`, `close()`, `keyboard`, `mouse`, `clock`, `coverage`, `addInitScript()`, `exposeFunction()`, `exposeBinding()`, `setExtraHTTPHeaders()`, `setViewportSize()`, `viewportSize()`, `ariaSnapshot()`, `workers()`, `setDefaultTimeout()`, `setDefaultNavigationTimeout()`, `video()` | Supported | `close()` ignores `runBeforeUnload`; `ariaSnapshot()` includes `mode: 'ai'`; `video()` returns `Video` or `null`. |
| `waitForFunction(fn, arg, opts)` | Partial | `polling` in ms (`'raf'` polls every 16 ms). |
| `addScriptTag()`, `addStyleTag()` | Partial | Return `null` instead of `ElementHandle`. |
| `emulateMedia()` | Partial | `forcedColors` ignored. |
| `screenshot()` | Partial | `path`, `fullPage`, `clip`, `type`, `quality`, `omitBackground` (PNG), `raw` ([Raw frames](/playwright/snapshots#raw-frames)); `mask`/`animations`/`caret`/`scale`/`style` ignored. |
| `pdf()` | Partial | Raw CDP `Page.printToPDF` options in inches; creates parent dirs. |
| `request`, `opener()` | Partial | Separate cookies; `opener()` always `null`. |
| `bringToFront()`, `pause()` | No-op | |
| `routeWebSocket()`, `touchscreen`, `waitForNavigation()`, `accessibility`, `addLocatorHandler()`, `removeLocatorHandler()`, `requestGC()`, `consoleMessages()`, `pageErrors()`, `requests()`, selector-first action/read methods (`click`, `fill`, `textContent`, ...) | Not supported | Use locators instead of selector-first methods. |

**Page events**: Supported: `close`, `console`, `dialog`, `domcontentloaded`, `download`, `filechooser`, `frameattached`, `framedetached`, `framenavigated`, `load`, `pageerror`, `popup`, `request`, `requestfailed`, `requestfinished`, `response`, `websocket`, `worker`. Not supported: `crash`.

## Frame

| Method | Status | Notes |
| --- | --- | --- |
| `locator()`, `getBy*()`, `frameLocator()`, `url()`, `name()`, `page()`, `parentFrame()`, `childFrames()`, `isDetached()`, `frameElement()`, `waitForLoadState()`, `waitForURL()`, `waitForSelector()`, `waitForFunction()`, `waitForTimeout()`, `$()`, `$$()`, `$eval()`, `$$eval()` | Supported | |
| `goto()`, `evaluate()`, `evaluateHandle()`, `content()`, `title()` | Partial | Child `goto()` sets `location.href` and returns `null`; child frame eval/reads fail if cross-origin. |
| `addScriptTag()`, `addStyleTag()`, `setContent()`, `waitForNavigation()`, selector-first methods | Not supported | |

## Locator & FrameLocator

| Method | Status | Notes |
| --- | --- | --- |
| `locator()`, `getBy*()`, `frameLocator()`, `contentFrame()`, `page()`, `filter()`, `and()`, `or()`, `nth()`, `first()`, `last()`, `all()`, `count()`, `selectOption()`, `setInputFiles()`, `focus()`, `blur()`, `dispatchEvent()`, `scrollIntoViewIfNeeded()`, `selectText()`, `textContent()`, `innerText()`, `innerHTML()`, `inputValue()`, `getAttribute()`, `allTextContents()`, `allInnerTexts()`, `boundingBox()`, `isVisible()`, `isHidden()`, `isEnabled()`, `isDisabled()`, `isChecked()`, `isEditable()`, `evaluate()`, `evaluateAll()`, `evaluateHandle()`, `elementHandle()`, `elementHandles()`, `waitFor()`, `ariaSnapshot()` | Supported | `and`/`or` require same frame; `ariaSnapshot` supports `mode: 'ai'`, `depth`. |
| `click()`, `dblclick()`, `tap()`, `hover()`, `fill()`, `clear()`, `press()`, `pressSequentially()`, `check()`, `uncheck()`, `setChecked()`, `dragTo()`, `screenshot()` | Partial | `clickCount` 1–2; `tap()` is a click; `delay`/`force`/drag positions ignored; `screenshot()` clips to bounding box. |
| `highlight()` | No-op | |
| `describe()`, `type()`, `FrameLocator.{first,last,nth}` | Not supported | |

## ElementHandle & JSHandle

| Method | Status | Notes |
| --- | --- | --- |
| `ElementHandle`: actions, state checks, `getAttribute()`, `textContent()`, `innerText()`, `innerHTML()`, `boundingBox()`, `ownerFrame()`, `contentFrame()`, `scrollIntoViewIfNeeded()`, `screenshot()` | Supported | Sets `data-pyro-handle` during actions; same option limits as `Locator`. |
| `ElementHandle`: `waitForElementState()`, `$()`, `$$()`, `$eval()`, `$$eval()` | Partial | `stable` returns immediately; CSS selectors only. |
| `ElementHandle`: `waitForSelector()`, `type()` | Not supported | |
| `JSHandle`: `evaluate()`, `evaluateHandle()`, `jsonValue()`, `getProperty()`, `getProperties()`, `asElement()`, `dispose()`, `[Symbol.asyncDispose]` | Supported | |

## Network, events, and helpers

| Class | Supported | Partial / Notes | Not supported |
| --- | --- | --- | --- |
| `Request` | `url`, `method`, `headers`, `allHeaders`, `headerValue`, `postData`, `postDataBuffer`, `postDataJSON`, `resourceType`, `isNavigationRequest`, `response`, `failure`, `redirectedFrom`, `redirectedTo` | `frame()` (main frame), `timing()` (`-1`) | `headersArray`, `sizes`, `serviceWorker` |
| `Response` | `url`, `status`, `statusText`, `ok`, `headers`, `allHeaders`, `headerValue`, `request`, `frame`, `finished` | `body`/`text`/`json` (not on redirects/fulfilled routes; brief retention) | `headersArray`, `headerValues`, `securityDetails`, `serverAddr`, `fromServiceWorker` |
| `Route` | `request`, `continue`, `abort`, `fallback`, `fulfill` | `fetch()` (test-process `fetch`; `timeout` ignored) | |
| `Download` | `page`, `url`, `suggestedFilename`, `path`, `saveAs`, `failure`, `createReadStream`, `delete` | `cancel()` is no-op; `acceptDownloads: false` fails file reads | |
| `Dialog` | `type`, `message`, `defaultValue`, `page`, `accept`, `dismiss` | Auto-dismissed without listener | |
| `ConsoleMessage` | `type`, `text`, `location`, `page` | `args()` always `[]` | |
| `Worker` | `url`, `evaluate`, `evaluateHandle`, `isClosed`, `on('close')`, `waitForEvent` | Dedicated workers only | |
| `FileChooser` | `page`, `element`, `isMultiple`, `setFiles` | | |
| `WebSocket` | `url`, `isClosed`, `waitForEvent`, `waitForFrameSent`, `waitForFrameReceived`, `on/once/off` | Events: `framesent`, `framereceived`, `socketerror`, `close` | |
| `APIRequestContext` & `APIResponse` | `dispose`; all `APIResponse` methods (`url`, `status`, `statusText`, `ok`, `headers`, `headersArray`, `body`, `text`, `json`, `dispose`) | `get`/`post`/`put`/`patch`/`delete`/`head`/`fetch` (`maxRetries` ignored); `storageState` (cookies only) | |
| `Keyboard` & `Mouse` | `keyboard.down/up`; all `Mouse` (`click`, `dblclick`, `move`, `down`, `up`, `wheel`) | `keyboard.press/type/insertText` (`delay` ignored) | `Touchscreen.tap()` |
| `Clock` & `Coverage` | All `Clock` methods; `startCSSCoverage`/`stopCSSCoverage` (URL sheets only) | `startJSCoverage`/`stopJSCoverage` ([caveats](/playwright/advanced#coverage)) | |
| `CDPSession` | `send`, `on`, `once`, `off`, `addListener`, `removeListener`, `detach` | Pyro CDP domains ([CDP coverage](/reference/cdp)) | |

**Not present at all**: Tracing files, HTML/JSON/JUnit/blob reporters, trace viewer, codegen, inspector, UI mode, component testing, Android/Electron automation, Firefox/WebKit browsers.

## Next

- [Triage the first red run](/recipes/playwright-triage-first-failures)
- [Behaviour differences](/playwright/differences)
- [Migrating a suite](/playwright/migration)
