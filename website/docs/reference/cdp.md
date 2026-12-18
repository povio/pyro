# CDP coverage

Pyro implements the Chrome DevTools Protocol subset used by Playwright's Chromium driver, Puppeteer, and raw CDP clients over its own engine (JavaScriptCore, Rust DOM, Blitz layout). Unimplemented methods return explicit errors (never silent fakes). For Pyro's own domain, see [Pyro CDP domain](/reference/cdp-domain) and [Pyro.run](/reference/pyro-run).

**Status key:** **implemented** (engine-backed; notes list Chrome deltas), **partial** (common case works; notes list limits), **accepted** (returns `{}`, no engine state applies).

## Connecting {#connecting}

Start [`pyro serve`](/reference/serve) (default `ws://127.0.0.1:9222/`). Requests require a `Host` header that is an IP literal or `localhost` (`403` otherwise); WebSocket upgrades with an `Origin` header return `403`. `PUT` acts like `GET`; unknown paths return `404`; other methods return `405`.

| Endpoint | Response |
| --- | --- |
| `GET /json/version` | Chrome/124 version metadata and `webSocketDebuggerUrl` (`--advertise-host` or `--host`). |
| `GET /json`, `GET /json/list` | `[]` (fresh connection starts with no pages). |
| WS upgrade (any path) | Isolated browser thread + contexts; `?profile=N` for fork ([details](/reference/cdp-domain#connecting-to-a-profile-s-fork)). |

```ts
const browser = await chromium.connectOverCDP('http://127.0.0.1:9222'); // Playwright
const browser2 = await puppeteer.connect({ browserWSEndpoint: 'ws://127.0.0.1:9222/' }); // Puppeteer
```

Flat sessions only (`flatten: true`; otherwise fails with `Only flatten mode is supported`). Per-connection caps: **256** contexts, **256** targets, **512** sessions.

## Unknown and unsupported methods {#unknown-and-unsupported-methods}

| Condition | Error |
| --- | --- |
| Unimplemented method, page method on browser session, or unknown `Pyro.*` on page | `-32000 <Method> is not supported by pyro` |
| Unknown `Pyro.*` on browser session, or method without `.` | `-32601 '<Method>' wasn't found` |
| Unknown `sessionId` | `-32001 Session with given id not found.` |
| Invalid params | `-32602 <reason>` |

Explicitly unsupported Playwright/inspector methods: `Browser.getWindowBounds`, `Browser.setDockTile`, `HeapProfiler.collectGarbage`, `Network.loadNetworkResource`, `Page.setFontFamilies`, `Tracing.start`, `Tracing.end`, `Runtime.queryObjects` (JSC has no heap iteration); ≤0.0.33 also refuses `Browser.cancelDownload`, `Emulation.setScriptExecutionDisabled`, `Page.startScreencast`.

## Browser-level methods {#browser-level-methods}

Sent without `sessionId` (or on `Target.attachToBrowserTarget`).

### Target {#target}

| Method | Status | Notes |
| --- | --- | --- |
| `Target.setDiscoverTargets` | implemented | Honors `page` and `tab` filters. |
| `Target.setAutoAttach` | implemented | Flat mode (`page`/`tab`); popups pause until `runIfWaitingForDebugger`. |
| `Target.getTargets` / `getTargetInfo` | implemented | Lists or inspects active targets. |
| `Target.getBrowserContexts` | implemented | Default context omitted (matches Chrome). |
| `Target.createBrowserContext` | implemented | Isolated jar/storage; `proxyServer`, `proxyBypassList`, `userAgent`, `serviceWorkers`. |
| `Target.disposeBrowserContext` | implemented | Default context cannot be disposed. |
| `Target.createTarget` | implemented | Page targets only; popups get `openerId` and minimal `window.open` proxy. |
| `Target.closeTarget` / `activateTarget` | implemented | `activateTarget` validates target (no window focus change). |
| `Target.attachToTarget` / `detachFromTarget` | implemented | Flat mode only; detach accepts `sessionId` or `targetId`. |
| `Target.attachToBrowserTarget` | implemented | Flat browser session; requires explicit page attach (no auto-attach). |

- `Target.setAutoAttach`: not supported on `attachToBrowserTarget` sessions.
- `Target.createBrowserContext`: `proxyServer` supports HTTP or `direct://` (no SOCKS/`https://`/per-scheme lists); `userAgent` (>0.0.33) applies to layout fetches; `serviceWorkers: "block"` disables SWs.
- `Target.createTarget`: `window.open` returns a minimal proxy (`closed`, `close()`, `focus()`, `blur()`, `location`).

### Browser, Storage, Security {#browser-storage-security}

| Method | Status | Notes |
| --- | --- | --- |
| `Browser.getVersion` | implemented | `Chrome/124.0.6367.29`, protocol `1.3`; empty `revision`/`jsVersion`. |
| `Browser.setDownloadBehavior` | implemented | Per-context (`deny`, `default`, `allow`, `allowAndName`); emits download events. |
| `Browser.cancelDownload` | implemented | (>0.0.33) Succeeds `{}` for announced GUIDs; else `-32602`. |
| `Browser.grantPermissions` / `resetPermissions` / `setPermission` | implemented | Per-context permissions and clipboard (`resetPermissions` grants `clipboard-write`). |
| `Browser.setStorageAccess` | implemented | Pyro extension: `{ origin, embeddingOrigin, blocked }` controls unpartitioned cookies. |
| `Storage.getCookies` / `setCookies` / `clearCookies` | implemented | Per-context cookie jar with `partitionKey` (rejects `SameParty`/priority overrides). |
| `Security.enable` / `disable` | accepted | No security state events. |
| `Security.setIgnoreCertificateErrors` | implemented | Browser or context scope; handshake signatures still verified. |
| `Runtime.runIfWaitingForDebugger` | accepted | Browser session. |

- `Browser.setDownloadBehavior`: emits `downloadWillBegin`/`downloadProgress` when `eventsEnabled` (>0.0.33 also emits canceled events for `deny`/`default`; download-only popups auto-close).

### Pyro {#pyro}

`Pyro.capabilities`, `registerPreparedPage`, `acquirePreparedPage`, `preparedPages`, `unregisterPreparedPage`, `adoptPreparedPage`, `preparedProfiles`, `preparedProfileStatus` (>0.0.33). See [Pyro CDP domain](/reference/cdp-domain).

## Page-session methods {#page-session-methods}

Sent with an attached page's `sessionId`.

### Page {#page}

| Method | Status | Notes |
| --- | --- | --- |
| `Page.enable` / `disable` | implemented | Enables or disables `Page` domain events. |
| `Page.navigate` / `reload` | implemented | `about:blank`, `data:`, `file:` (unless `PYRO_FILE_URLS=0`), `http(s):`; `frameId` supported. |
| `Page.getFrameTree` | implemented | Nested frames, loader IDs, security origins (`unreachableUrl` >0.0.33). |
| `Page.setLifecycleEventsEnabled` | implemented | Per-frame events; replays reached milestones. |
| `Page.addScriptToEvaluateOnNewDocument` / `remove...` | implemented | Runs before page scripts. |
| `Page.createIsolatedWorld` | implemented | Named worlds per frame. |
| `Page.getNavigationHistory` / `navigateToHistoryEntry` | implemented | Main frame only; non-same-doc entries re-fetch (no bfcache). |
| `Page.getLayoutMetrics` | implemented | CSS px; no pinch zoom (>0.0.33 mobile visual viewport). |
| `Page.captureScreenshot` | implemented | CPU Blitz render: `png`, `jpeg`, `clip`+`scale`, `captureBeyondViewport`, Pyro raw formats. |
| `Page.startScreencast` / `stopScreencast` / `screencastFrameAck` | implemented | (>0.0.33) Emits `screencastFrame` on change (`png`/`jpeg` or raw `yuv420p`). |
| `Page.printToPDF` | implemented | Paper size, margins, `scale`, `printBackground`, `pageRanges`, tagged PDF, `.pz-page`. |
| `Page.handleJavaScriptDialog` | implemented | Blocks when `Page` enabled; auto-dismisses in `Pyro.*` unless `Pyro.dialogs {block: true}`. |
| `Page.setInterceptFileChooserDialog` | implemented | Emits `Page.fileChooserOpened`. |
| `Page.setDocumentContent` | implemented | `document.open`/`write`/`close` keeping URL/contexts (no `frameNavigated`). |
| `Page.close` | implemented | Fires `beforeunload` (can trigger dialog). |
| `Page.setBypassCSP` | implemented | (>0.0.33) Lifts CSP `nonce` attribute hiding from next document. |
| `Page.bringToFront` | accepted | Headless pages are always foreground. |

- `Page.navigate`: download responses fail with `net::ERR_ABORTED`. Failed new-window navs (>0.0.33) commit `chrome-error://chromewebdata/` with `unreachableUrl`; `reload` retries failed URLs.
- `Page.captureScreenshot`: supports `rgba`, `rgb24`, `yuv420p`, `path`, 4:2:0 JPEG (>0.0.33), extra `pyro` report (`lp` ≤0.0.33); no `webp` or `fromSurface: false`.
- `Page.startScreencast`: max 1 frame per 40 ms × `everyNthFrame`, supports Unix `socket` for `recordVideo`; animations show end state; iframe contents omitted.
- `Page.printToPDF`: ignores `displayHeaderFooter`, `preferCSSPageSize`, `generateDocumentOutline`; uses current emulated media.

### Runtime, DOM, Input {#runtime}

<span id="dom"></span><span id="input"></span>

| Method | Status | Notes |
| --- | --- | --- |
| `Runtime.enable` / `disable` | implemented | Execution context, console, and exception events. |
| `Runtime.evaluate` / `callFunctionOn` | implemented | `returnByValue`, `awaitPromise`, `generatePreview`, `objectGroup`. |
| `Runtime.getProperties` | implemented | `ownProperties`, `accessorPropertiesOnly`, `nonIndexedPropertiesOnly`, `generatePreview`. |
| `Runtime.releaseObject` / `releaseObjectGroup` | implemented | Releases remote object handles. |
| `Runtime.addBinding` / `removeBinding` | implemented | Survives navigation; emits `Runtime.bindingCalled`. |
| `Runtime.runIfWaitingForDebugger` / `terminateExecution` | implemented | Unpauses popup / stops running script (`"Execution was terminated"`). |
| `Runtime.setAsyncCallStackDepth` / `queryObjects` | accepted / unsupported | No async stacks / `queryObjects` returns explicit error. |
| `DOM.enable` / `disable` | implemented | Emits `DOM.documentUpdated` only (no mutation events). |
| `DOM.describeNode` | partial | Backend IDs, depth `0–32`, max `1024` nodes (no `nodeId`, depth `-1`, or `pierce`). |
| `DOM.resolveNode` / `focus` / `getFrameOwner` | implemented | Maps backend nodes to JS objects, focuses elements, or resolves iframes. |
| `DOM.getBoxModel` / `getContentQuads` / `scrollIntoViewIfNeeded` | implemented | Layout boxes/quads from Blitz (inline = 1 quad/line). |
| `DOM.setFileInputFiles` | implemented | Max 64 MiB/file; fires `input` and `change` events. |
| `Input.dispatchMouseEvent` / `dispatchKeyEvent` / `insertText` | implemented | Hit-tests iframes; no pen/pressure; basic macOS editing commands. |
| `Input.dispatchTouchEvent` | implemented | Touch taps click (no touch scroll). |
| `Input.dispatchDragEvent` / `setInterceptDrags` | partial | Drag ignores `files` and child-frame targets; emits `dragIntercepted`. |

- `DOM.getDocument`, `DOM.querySelector*`, and `DOM.getOuterHTML` are unsupported. `Runtime.getProperties` omits Proxy internal slots, `[[Scopes]]`, and `[[FunctionLocation]]`.

### Emulation, Network, Fetch {#emulation}

<span id="network"></span><span id="fetch"></span>

| Method | Status | Notes |
| --- | --- | --- |
| `Emulation.setDeviceMetricsOverride` / `clear...` | partial | Size, DPR, orientation, `mobile` (>0.0.33); child frames ignore; transforms refused. |
| `Emulation.setScriptExecutionDisabled` | implemented | (>0.0.33) Disables page scripts & parses `<noscript>` on next document. |
| `Emulation.setEmulatedMedia` | implemented | `print`/`screen`, `prefers-color-scheme`, `prefers-reduced-motion`. |
| `Emulation.setUserAgentOverride` | implemented | Sets UA, `userAgentData`, and `Sec-CH-UA*` headers. |
| `Emulation.setLocaleOverride` / `setTimezoneOverride` | partial | Locale sets `navigator.language(s)`/`Accept-Language` only; timezone is connection-wide. |
| `Emulation.setGeolocationOverride` / `clear...` / `setPressure*` | implemented | Per context; pressure emulates virtual `cpu` source. |
| `Emulation.setTouchEmulationEnabled` / `setDefaultBackgroundColorOverride` | implemented | Touch flags and transparent PNGs (`a: 0`). |
| `Emulation.setVirtualTimePolicy` / `setFocusEmulationEnabled` | partial / accepted | `advance` / `pauseIfNetworkFetchesPending` + `budget` (thread-wide). |
| `Network.enable` / `disable` | implemented | Overflow closes connection (no per-session buffer options). |
| `Network.getResponseBody` / `getRequestPostData` | implemented | Caps: 8 MiB/body (64 MiB process), 1 MiB POST (8 MiB/page). |
| `Network.setExtraHTTPHeaders` / `setUserAgentOverride` | implemented | Per-session extra headers and UA overrides. |
| `Network.setCacheDisabled` / `clearBrowserCache` / `setBypassServiceWorker` | implemented | Cache toggle, shared asset cache clear, and SW bypass. |
| `Network.getCookies` / `setCookies` / `deleteCookies` / `clearBrowserCookies` | implemented | Per-context cookie management. |
| `Network.emulateNetworkConditions` | partial | `offline` only (per context); latency and throughput ignored. |
| `Fetch.enable` / `disable` | implemented | One intercepting session per page; sync XHR skipped. |
| `Fetch.continueRequest` / `fulfillRequest` / `failRequest` / `continueResponse` | implemented | Modifies, fulfills, or fails paused requests and responses. |
| `Fetch.getResponseBody` / `continueWithAuth` | implemented | Reads paused bodies; Basic auth only (`Fetch.authRequired`). |

### Accessibility, Coverage, Other domains {#accessibility}

<span id="coverage-profiler-debugger-css"></span><span id="other-domains"></span>

| Method | Status | Notes |
| --- | --- | --- |
| `Accessibility.enable` / `disable` / `getFullAXTree` | implemented | Max 16384 nodes; no `InlineTextBox` or inlined shadow/frames. |
| `Accessibility.getPartialAXTree` / `queryAXTree` | partial | Uses `backendNodeId`/`objectId` (no frontend `nodeId`). |
| `Profiler.*` / `Debugger.*` / `CSS.*` | implemented / accepted | JSC block coverage, `scriptParsed`/source (never pauses), CSS rule usage. |
| `Browser.getWindowForTarget` / `setWindowBounds` | partial / accepted | Reports `setWindowBounds` or viewport (`1920×1080`). |
| `Performance.enable` / `disable` / `getMetrics` | accepted / implemented | Returns DOM/layout/style counts & durations (no JS heap metrics). |
| `IO.read` / `IO.close` | implemented | Streams PDF `ReturnAsStream` handles. |
| `Log.*` / `Audits.*` | accepted | Accepted no-ops (emit no events). |
| `Target.getTargets` / `getTargetInfo` / `setAutoAttach` (page) | implemented | Attaches dedicated workers (iframes are frames, not targets). |
| `Pyro.run` / `act` / `expect` / `query` | implemented | Native driver commands ([wire format](/reference/pyro-run)). |
| `Pyro.idle` / `dialogs` / `cancelRun` / `geometryStats` | implemented | Idle wait, dialog blocking, run cancellation, layout stats. |

### Worker and tab sessions {#worker-sessions}

<span id="tab-sessions-puppeteer"></span>

- **Dedicated workers:** Accept `Runtime.enable`/`disable`/`evaluate`/`callFunctionOn`/`releaseObject`/`releaseObjectGroup`, `setAsyncCallStackDepth`/`discardConsoleEntries`/`terminateExecution` (accepted), `Target.getTargetInfo`/`setAutoAttach`, `Runtime.runIfWaitingForDebugger`. Never pause.
- **Tab targets (Puppeteer):** Accept `Target.setAutoAttach`, `Target.getTargetInfo`, `Target.detachFromTarget`, `Runtime.runIfWaitingForDebugger`.

## Events {#events}

- **`Target`:** `targetCreated`, `targetDestroyed`, `attachedToTarget`, `detachedFromTarget`
- **`Page`:** `frameAttached`, `frameDetached`, `frameNavigated`, `frameStartedNavigating`, `frameStartedLoading`, `frameStoppedLoading`, `frameRequestedNavigation`, `frameScheduledNavigation`, `frameClearedScheduledNavigation`, `navigatedWithinDocument`, `lifecycleEvent`, `domContentEventFired`, `loadEventFired`, `javascriptDialogOpening`, `javascriptDialogClosed`, `fileChooserOpened`, `screencastFrame` (>0.0.33)
- **`Runtime`:** `executionContextCreated`, `executionContextDestroyed`, `executionContextsCleared`, `consoleAPICalled`, `exceptionThrown`, `bindingCalled`
- **`Network`:** `requestWillBeSent`, `responseReceived`, `dataReceived`, `loadingFinished`, `loadingFailed`, `webSocketCreated`, `webSocketWillSendHandshakeRequest`, `webSocketHandshakeResponseReceived`, `webSocketFrameSent`, `webSocketFrameReceived`, `webSocketFrameError`, `webSocketClosed` (`hasExtraInfo: false`)
- **`Fetch`:** `requestPaused`, `authRequired`
- **`Browser`:** `downloadWillBegin`, `downloadProgress`
- **`DOM` / `CSS` / `Debugger` / `Input` / `Emulation`:** `documentUpdated` / `styleSheetAdded` / `scriptParsed` / `dragIntercepted` / `virtualTimeBudgetExpired`

## Differences from Chrome {#differences-from-chrome-worth-knowing}

- Multiple isolated browser contexts coexist per connection and dispose on close.
- `Target.setAutoAttach` does not attach a placeholder startup page; `about:blank` has a JS realm.
- Child frames are frames of the page (`frameId`), never separate out-of-process targets.
- Rendering (screenshots, PDFs) is CPU-only via Blitz (Stylo, Taffy, Parley, `vello_cpu`).

See also [Web platform support](/reference/web-platform) and [Playwright API coverage](/playwright/api-coverage).
