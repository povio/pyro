# CDP coverage

Pyro implements the Chrome DevTools Protocol subset used by Playwright's Chromium driver, Puppeteer, and raw CDP clients over its own engine (JavaScriptCore, Rust DOM, Blitz layout). Unimplemented methods return explicit errors (never silent fakes). For Pyro's own domain, see [Pyro CDP domain](/reference/cdp-domain) and [Pyro.run](/reference/pyro-run).

**Status key:** **implemented** (engine-backed; notes list Chrome deltas), **partial** (common case works; notes list limits), **accepted** (returns `{}`, no engine state applies).

## Connecting {#connecting}

Start [`pyro serve`](/reference/serve) (default `ws://127.0.0.1:9222/`). Requests require a `Host` header that is an IP literal or `localhost` (`403` otherwise); WebSocket upgrades with an `Origin` header return `403`. `PUT` acts like `GET`; unknown paths return `404`; other methods return `405`.

| Endpoint | Response |
| --- | --- |
| `GET /json/version` | `{"Browser": "Chrome/124.0.6367.29", "Protocol-Version": "1.3", "User-Agent": "…", "V8-Version": "", "WebKit-Version": "", "webSocketDebuggerUrl": "ws://HOST:PORT/"}` (`--advertise-host` or `--host`) |
| `GET /json`, `GET /json/list` | `[]` (fresh connection has no pages) |
| WS upgrade (any path) | Opens isolated browser thread + contexts (disposed on close). Fork mode supports `?profile=N` ([details](/reference/cdp-domain#connecting-to-a-profile-s-fork)). |

```ts
const browser = await chromium.connectOverCDP('http://127.0.0.1:9222'); // Playwright
const browser2 = await puppeteer.connect({ browserWSEndpoint: 'ws://127.0.0.1:9222/' }); // Puppeteer
```

Flat sessions only (`flatten: true`; otherwise fails with `Only flatten mode is supported`). Per-connection caps: **256** contexts, **256** targets, **512** sessions.

## Unknown and unsupported methods {#unknown-and-unsupported-methods}

| Condition | Error |
| --- | --- |
| Unimplemented method, page method on browser session, or unknown `Pyro.*` on page session | `-32000 <Method> is not supported by pyro` |
| Unknown `Pyro.*` on browser session (e.g. `Pyro.run` without `sessionId`), or no `.` | `-32601 '<Method>' wasn't found` |
| Unknown `sessionId` / invalid params | `-32001 Session with given id not found.` / `-32602 <reason>` |

Explicitly unsupported Playwright/inspector methods: `Browser.getWindowBounds`, `Browser.setDockTile`, `HeapProfiler.collectGarbage`, `Network.loadNetworkResource`, `Page.setFontFamilies`, `Tracing.start`, `Tracing.end`, `Runtime.queryObjects` (JSC has no heap iteration); ≤0.0.33 also refuses `Browser.cancelDownload`, `Emulation.setScriptExecutionDisabled`, `Page.startScreencast`.

## Browser-level methods {#browser-level-methods}

Sent without `sessionId` (or on `Target.attachToBrowserTarget`).

### Target {#target}

| Method | Status | Notes |
| --- | --- | --- |
| `Target.setDiscoverTargets` | implemented | Honors page and `tab` filters. |
| `Target.setAutoAttach` | implemented | Flat mode only; attaches `page` or `tab` targets. Popups pause (`waitingForDebugger`) until `Runtime.runIfWaitingForDebugger`. Not on `attachToBrowserTarget` sessions. |
| `Target.getTargets` / `getTargetInfo` | implemented | — |
| `Target.getBrowserContexts` | implemented | Default context omitted (matches Chrome). |
| `Target.createBrowserContext` | implemented | Isolated network client, cookies, storage. Supports HTTP `proxyServer` (`direct://` for none; no SOCKS/`https://`/per-scheme lists), `proxyBypassList`, `userAgent` (>0.0.33, covers layout fetches too), `serviceWorkers: "block"`. |
| `Target.disposeBrowserContext` | implemented | Default context cannot be disposed. |
| `Target.createTarget` | implemented | Page targets only. Popups get `openerId`; `window.open` returns minimal proxy (`closed`, `close()`, `focus()`, `blur()`, `location`). |
| `Target.closeTarget` / `activateTarget` | implemented | `activateTarget` validates target (no window focus change). |
| `Target.attachToTarget` / `detachFromTarget` | implemented | Flat mode only; detach accepts `sessionId` or `targetId`. |
| `Target.attachToBrowserTarget` | implemented | Flat browser session with explicit page attach; no nested browser sessions or per-session auto-attach/discovery. |

### Browser, Storage, Security {#browser-storage-security}

| Method | Status | Notes |
| --- | --- | --- |
| `Browser.getVersion` | implemented | `Chrome/124.0.6367.29`, protocol `1.3`, empty `revision`/`jsVersion`. |
| `Browser.setDownloadBehavior` | implemented | Per context (`deny`, `default`, `allow`, `allowAndName` w/ `downloadPath`). Emits `downloadWillBegin`/`downloadProgress` when `eventsEnabled` (>0.0.33 also emits canceled events for `deny`/`default`; download-only popups auto-close). |
| `Browser.cancelDownload` | implemented | (>0.0.33) Succeeds `{}` for announced GUIDs; otherwise `-32602 No download item found for the given GUID`. |
| `Browser.grantPermissions` / `resetPermissions` / `setPermission` | implemented | Per context; drives `navigator.permissions.query`, change events, clipboard (`resetPermissions` grants `clipboard-write`, others `prompt`). |
| `Browser.setStorageAccess` | implemented | Non-standard Pyro method: `{ origin, embeddingOrigin, blocked }` controls unpartitioned cookies. |
| `Storage.getCookies` / `setCookies` / `clearCookies` | implemented | Real context cookie jar (`partitionKey` supported; rejects `SameParty`, non-default priority/source overrides). |
| `Security.enable` / `disable` | accepted | No security state events. |
| `Security.setIgnoreCertificateErrors` | implemented | Browser session covers all contexts; page session covers its context. Handshake signatures still verified. |
| `Runtime.runIfWaitingForDebugger` | accepted | Browser session. |

### Pyro {#pyro}

`Pyro.capabilities`, `registerPreparedPage`, `acquirePreparedPage`, `preparedPages`, `unregisterPreparedPage`, `adoptPreparedPage`, `preparedProfiles`, `preparedProfileStatus` (>0.0.33). See [Pyro CDP domain](/reference/cdp-domain).

## Page-session methods {#page-session-methods}

Sent with an attached page's `sessionId`.

### Page {#page}

| Method | Status | Notes |
| --- | --- | --- |
| `Page.enable` / `disable` | implemented | — |
| `Page.navigate` / `reload` | implemented | `about:blank`, `data:`, `file:` (unless `PYRO_FILE_URLS=0`), `http(s):`; supports `frameId`. Download responses fail with `net::ERR_ABORTED`. (>0.0.33: failed new-window navs commit `chrome-error://chromewebdata/` with `unreachableUrl`; `reload` retries failed URL). |
| `Page.getFrameTree` | implemented | Nested frames, loader IDs, security origins (`unreachableUrl` >0.0.33). |
| `Page.setLifecycleEventsEnabled` | implemented | Per-frame events; replays reached milestones. |
| `Page.addScriptToEvaluateOnNewDocument` / `remove...` | implemented | Runs before page scripts. |
| `Page.createIsolatedWorld` | implemented | Named worlds per frame. |
| `Page.getNavigationHistory` / `navigateToHistoryEntry` | implemented | Main frame; only current entry has `title`; `transitionType: "other"`; non-same-doc entries re-fetch (no bfcache). |
| `Page.getLayoutMetrics` | implemented | CSS px; no pinch zoom (>0.0.33: mobile emulation separates layout vs scaled visual viewport). |
| `Page.captureScreenshot` | implemented | CPU Blitz render: `png`, `jpeg` (`quality`, 4:2:0 >0.0.33), `clip`+`scale`, `captureBeyondViewport`, plus Pyro raw formats (`rgba`, `rgb24`, `yuv420p`, `path`). Extra report in `pyro` (`lp` ≤0.0.33). No `webp`/`fromSurface:false`. |
| `Page.startScreencast` / `stopScreencast` / `screencastFrameAck` | implemented | (>0.0.33) Emits `screencastFrame` on change (max 1 per 40 ms × `everyNthFrame`; `png`/`jpeg`, or Pyro `yuv420p` + Unix `socket` for `recordVideo`). Animations show end state; iframe contents omitted. |
| `Page.printToPDF` | implemented | Paper size, `landscape`, margins, `scale` (0.1–2), `printBackground`, `pageRanges`, `generateTaggedPDF`, links, `ReturnAsStream`, `.pz-page` pagination. Ignores `displayHeaderFooter`, `preferCSSPageSize`, `generateDocumentOutline`; uses current emulated media. Extra report in `pyro` (`lp` ≤0.0.33). |
| `Page.handleJavaScriptDialog` | implemented | Blocks while `Page` enabled; auto-dismisses during `Pyro.*` steps unless `Pyro.dialogs {block: true}`. |
| `Page.setInterceptFileChooserDialog` | implemented | Emits `Page.fileChooserOpened`. |
| `Page.setDocumentContent` | implemented | `document.open`/`write`/`close` keeping URL/contexts (no `frameNavigated`). |
| `Page.close` | implemented | Fires `beforeunload` (can trigger dialog). |
| `Page.setBypassCSP` | implemented | (>0.0.33) Lifts CSP `nonce` attribute hiding from next document. |
| `Page.bringToFront` | accepted | Headless pages are always foreground. |

### Runtime, DOM, Input {#runtime}

<span id="dom"></span><span id="input"></span>

| Method | Status | Notes |
| --- | --- | --- |
| `Runtime.enable` / `disable` | implemented | Execution context, console, exception events. |
| `Runtime.evaluate` / `callFunctionOn` | implemented | `returnByValue`, `awaitPromise`, `generatePreview` (Proxies preview as target), `objectGroup`. |
| `Runtime.getProperties` | implemented | `ownProperties`, `accessorPropertiesOnly`, `nonIndexedPropertiesOnly`, `generatePreview` (no Proxy `[[Target]]`/`[[Handler]]`, `[[Scopes]]`, `[[FunctionLocation]]`). |
| `Runtime.releaseObject` / `releaseObjectGroup` | implemented | — |
| `Runtime.addBinding` / `removeBinding` | implemented | Survives navigation; emits `Runtime.bindingCalled`. |
| `Runtime.runIfWaitingForDebugger` / `terminateExecution` | implemented | Unpauses popup / stops running script (`"Execution was terminated"`). |
| `Runtime.setAsyncCallStackDepth` / `queryObjects` | accepted / unsupported | No async stacks / `queryObjects` returns explicit error. |
| `DOM.enable` / `disable` | implemented | Emits `DOM.documentUpdated` only (no mutation events). |
| `DOM.describeNode` | partial | Backend node IDs, depth `0–32`, max `1024` nodes (no frontend `nodeId`, depth `-1`, or `pierce`). `DOM.getDocument`/`querySelector*`/`getOuterHTML` unsupported. |
| `DOM.resolveNode`, `getBoxModel`, `getContentQuads`, `scrollIntoViewIfNeeded`, `focus`, `getFrameOwner`, `setFileInputFiles` | implemented | Layout boxes/quads from Blitz (inline = 1 quad/line); `setFileInputFiles` max 64 MiB/file, fires `input`/`change`. |
| `Input.dispatchMouseEvent` / `dispatchKeyEvent` / `insertText` | implemented | Hit-tests iframes; no pen/pressure; macOS `commands` advisory (arrows/Home/End/Backspace/Delete/Meta+A work; no clipboard/undo/word-move commands). |
| `Input.dispatchTouchEvent` / `dispatchDragEvent` / `setInterceptDrags` | implemented / partial | Touch taps click (no touch scroll); drag ignores `files` and child-frame targets; emits `dragIntercepted`. |

### Emulation, Network, Fetch {#emulation}

<span id="network"></span><span id="fetch"></span>

| Method | Status | Notes |
| --- | --- | --- |
| `Emulation.setDeviceMetricsOverride` / `clear...` | partial | Width, height, DPR, `screenOrientation`, resize events (`mobile: true` >0.0.33 uses `<meta name="viewport">`/980px + scale; child frames ignore; transforms refused). |
| `Emulation.setScriptExecutionDisabled` | implemented | (>0.0.33) Disables page scripts & parses `<noscript>` from next document (`Runtime.evaluate` still runs; stock Playwright waits time out). |
| `Emulation.setEmulatedMedia` | implemented | `print`/`screen`, `prefers-color-scheme`, `prefers-reduced-motion`. |
| `Emulation.setUserAgentOverride` / `setLocaleOverride` / `setTimezoneOverride` | implemented / partial | `userAgentMetadata` drives `userAgentData` + `Sec-CH-UA*`. Locale affects `navigator.language(s)`/`Accept-Language` only (not `Intl`/`Date`). Timezone is connection-wide. |
| `Emulation.setGeolocationOverride` / `clear...` / `setPressure*` | implemented | Per context; pressure emulates virtual `cpu` source. |
| `Emulation.setTouchEmulationEnabled` / `setDefaultBackgroundColorOverride` | implemented | `a: 0` enables transparent PNG screenshots. |
| `Emulation.setVirtualTimePolicy` / `setFocusEmulationEnabled` | partial / accepted | `advance` / `pauseIfNetworkFetchesPending` + `budget` (thread-wide, cannot disable). |
| `Network.enable` / `disable` / `getResponseBody` / `getRequestPostData` | implemented | Overflow closes connection (no per-session buffer options). Bodies capped at 8 MiB/body (64 MiB process) and 1 MiB POST (8 MiB/page). |
| `Network.setExtraHTTPHeaders`, `setUserAgentOverride`, `setCacheDisabled`, `clearBrowserCache`, `setBypassServiceWorker`, `*Cookies` | implemented | `clearBrowserCache` also clears shared asset cache when enabled. |
| `Network.emulateNetworkConditions` | partial | `offline` only (per context); latency/throughput ignored. |
| `Fetch.enable` / `disable` / `continueRequest` / `fulfillRequest` / `failRequest` / `continueResponse` / `getResponseBody` / `continueWithAuth` | implemented | One intercepting session per page; sync XHR skipped; Basic auth only (`Fetch.authRequired`). |

### Accessibility, Coverage, Other domains {#accessibility}

<span id="coverage-profiler-debugger-css"></span><span id="other-domains"></span>

| Method | Status | Notes |
| --- | --- | --- |
| `Accessibility.enable` / `disable` / `getFullAXTree` / `getPartialAXTree` / `queryAXTree` | implemented / partial | Max 16384 nodes; no `InlineTextBox`/synthesized nodes; shadow/frames not inlined. `getPartialAXTree` uses `backendNodeId`/`objectId` (no frontend `nodeId`). |
| `Profiler.*`, `Debugger.*`, `CSS.*` | implemented / accepted | JSC block coverage (`startPreciseCoverage`/`takePreciseCoverage`), `Debugger.scriptParsed`/`getScriptSource` (never pauses), `CSS.styleSheetAdded`/`getStyleSheetText`/rule usage. |
| `Browser.getWindowForTarget` / `setWindowBounds` | partial / accepted | Reports `setWindowBounds` or viewport (`1920×1080`). |
| `Performance.enable` / `disable` / `getMetrics` | accepted / implemented | Returns DOM/layout/style counts & durations (no JS heap metrics). |
| `IO.read` / `IO.close`, `Log.*`, `Audits.*` | implemented / accepted | `IO.*` streams PDF `ReturnAsStream`; `Log`/`Audits` emit nothing. |
| `Target.getTargets`, `getTargetInfo`, `setAutoAttach` (page session) | implemented | Attaches dedicated workers (iframes are frames, not targets). |
| `Pyro.run`, `idle`, `act`, `expect`, `query`, `dialogs`, `cancelRun`, `geometryStats` | implemented | Native driver; see [Pyro.run wire format](/reference/pyro-run). |

### Worker and tab sessions {#worker-sessions}

<span id="tab-sessions-puppeteer"></span>

- **Dedicated workers:** Accept `Runtime.enable`/`disable`/`evaluate`/`callFunctionOn`/`releaseObject`/`releaseObjectGroup`, `setAsyncCallStackDepth`/`discardConsoleEntries`/`terminateExecution` (accepted), `Target.getTargetInfo`/`setAutoAttach`, `Runtime.runIfWaitingForDebugger`. Never pause.
- **Tab targets (Puppeteer):** Accept `Target.setAutoAttach`, `Target.getTargetInfo`, `Target.detachFromTarget`, `Runtime.runIfWaitingForDebugger`.

## Events {#events}

| Domain | Emitted events |
| --- | --- |
| `Target` | `targetCreated`, `targetDestroyed`, `attachedToTarget`, `detachedFromTarget` |
| `Page` | `frameAttached`, `frameDetached`, `frameNavigated`, `frameStartedNavigating`, `frameStartedLoading`, `frameStoppedLoading`, `frameRequestedNavigation`, `frameScheduledNavigation`, `frameClearedScheduledNavigation`, `navigatedWithinDocument`, `lifecycleEvent`, `domContentEventFired`, `loadEventFired`, `javascriptDialogOpening`, `javascriptDialogClosed`, `fileChooserOpened`, `screencastFrame` (>0.0.33) |
| `Runtime` | `executionContextCreated`, `executionContextDestroyed`, `executionContextsCleared`, `consoleAPICalled`, `exceptionThrown`, `bindingCalled` |
| `Network` | `requestWillBeSent`, `responseReceived`, `dataReceived`, `loadingFinished`, `loadingFailed`, `webSocketCreated`, `webSocketWillSendHandshakeRequest`, `webSocketHandshakeResponseReceived`, `webSocketFrameSent`, `webSocketFrameReceived`, `webSocketFrameError`, `webSocketClosed` (`hasExtraInfo: false`) |
| `Fetch` / `Browser` | `requestPaused`, `authRequired` / `downloadWillBegin`, `downloadProgress` |
| `DOM` / `CSS` / `Debugger` / `Input` / `Emulation` | `documentUpdated` / `styleSheetAdded` / `scriptParsed` / `dragIntercepted` / `virtualTimeBudgetExpired` |

## Differences from Chrome {#differences-from-chrome-worth-knowing}

- Multiple isolated browser contexts coexist per connection and dispose on close.
- `Target.setAutoAttach` does not attach a placeholder startup page; `about:blank` has a JS realm.
- Child frames are frames of the page (`frameId`), never separate out-of-process targets.
- Rendering (screenshots, PDFs) is CPU-only via Blitz (Stylo, Taffy, Parley, `vello_cpu`).

See also [Web platform support](/reference/web-platform) and [Playwright API coverage](/playwright/api-coverage).
