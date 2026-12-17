# Web platform support

Web APIs available to pages in Pyro (following headless Chrome where specs differ). See [CDP coverage](/reference/cdp) for protocol APIs and [API coverage](/playwright/api-coverage) for Playwright APIs.

**Status key {#status}:** **Yes** (implemented/tested; edge-case gaps), **Partial** (useful subset; gaps noted), **No** (`undefined` or no-op).

## Web platform tests {#wpt}

Pyro runs all 7 automatable [WPT](https://github.com/web-platform-tests/wpt) suites in CI (`testharness`, `reftest`, `print-reftest`, `crashtest`, `wdspec`, `aamtest`, `test262`). See live Chrome-compared results on the [WPT status dashboard](/status/wpt.html).

Historical 10-directory baseline (`bench/wpt/baseline.json`, WPT `a421f2fe`, `2026-11-10`, patched JSC):

| Directory | Pages | Subtests passing | Directory | Pages | Subtests passing |
| --- | --- | --- | --- | --- | --- |
| `dom` | 625 | 59,689 / 60,737 (98.3%) | `url` | 48 | 9,990 / 9,999 (99.9%) |
| `html/dom` | 246 | 64,067 / 65,412 (97.9%) | `xhr` | 146 | 429 / 469 (91.5%) |
| `css/selectors` | 228 | 5,158 / 5,803 (88.9%) | `fetch/api/basic` | 9 | 90 / 96 (93.8%) |
| `shadow-dom` | 185 | 8,700 / 8,877 (98.0%) | `uievents` | 17 | 115 / 116 (99.1%) |
| `encoding` | 1,258 | 1,139,158 / 1,139,218 (100.0%) | `webstorage` | 51 | 1,271 / 1,288 (98.7%) |

## JavaScript engine {#javascript}

Runs on JavaScriptCore (ES2025+, `Intl`, `Temporal`, `WebAssembly`, `WeakRef`/`FinalizationRegistry`). Patched JSC ships on macOS arm64 and Linux; macOS Intel uses system JSC ([Platforms](/reference/versions#platforms)).

| Feature | Status | Notes |
| --- | --- | --- |
| ES modules | Yes | Static/dynamic `import`, top-level await, `import.meta.url`, `modulepreload`, SRI. Requires JS/JSON/CSS MIME type. |
| Import maps | Partial (patched) | `imports`, `scopes`, trailing-slash, merging, `import.meta.resolve`. Inline parser-inserted maps only; no `integrity` enforcement or error events; system JSC ignores with warning. |
| JSON & CSS modules | Yes (patched) | `with { type: "json" }` and `with { type: "css" }` (`url()` resolves against document); system JSC throws `TypeError`. |
| Timers & `unhandledrejection` | Yes | `setTimeout`/`setInterval` (4 ms HTML clamp in windows, unclamped in workers), `queueMicrotask`, `rAF`, `requestIdleCallback`, `unhandledrejection`. |
| Console / `toString` / Inspector | Partial / Differs / No | Console ignores `%s` formatters; interface `toString()` prints `function () { [native code] }`; `Debugger`/`Profiler` unavailable. |

### Runtime deviations {#runtime-deviations}

| Deviation | Behavior |
| --- | --- |
| Window global | `window` is JSC's global (`Object.getPrototypeOf(window) === Object.prototype`, `window instanceof Window` is true). Patching `EventTarget.prototype.addEventListener` does not affect `window.addEventListener`. |
| Proxy interfaces | Interface objects (`Node`, `HTMLElement`, …) are lazy Proxies; `instanceof`/property ops pay proxy-trap overhead. |
| Termination | Code catching `Runtime.terminateExecution` inside native frames is re-terminated within ~50 ms. |
| Module URLs & timing | Inline modules use `<doc>#inline-module-N`; `DOMContentLoaded` awaits deferred module evaluation (including top-level await); system JSC reports `import "/x.js"` `import.meta.url` as `file:///x.js`. |
| Named window props | `window.foo` resolves `id`/`name` (patched JSC only), omitted from `Object.getOwnPropertyNames`. |

## DOM, HTML, events, and forms {#dom}

<span id="events"></span><span id="forms"></span>

| Area | Status | Notes |
| --- | --- | --- |
| DOM, HTML parser, Selectors | Yes | UTF-8 character data (lone surrogates not preserved); html5ever (`document.write` in parser scripts only); Stylo selectors (`:has()`, `:state()`, `:focus-visible`, `:user-valid`/`:user-invalid`). |
| Custom elements & Shadow DOM | Partial / Yes | `define`, lifecycle callbacks, `ElementInternals`, `CustomStateSet` (no `is=`, no `formStateRestoreCallback`). Declarative shadow DOM, `getHTML`, `setHTMLUnsafe`, `parseHTMLUnsafe`, slots, `delegatesFocus`. |
| Range, Selection, Iterators, Collections | Partial / Yes | `Range`, `StaticRange`, `NodeIterator`, `TreeWalker` (`AbstractRange` missing; `Selection` not live-Range-backed; collection index `enumerable: false`). |
| Reflection, `moveBefore`, Tables, XPath | Yes / Partial | Full HTML attribute reflection (`<track>`/`<frame>` load nothing); `Node.moveBefore`; `insertRow`/`Cell` (no `caption`/`tHead`/`tFoot` setters); XPath 1.0 (32-level cap). |
| `DOMParser`, `XMLSerializer`, XML, XSLT | Partial / No | HTML and bounded XML 1.0 w/ namespaces (DTDs/XML 1.1 return `parsererror`; XML docs pause at scripts); `XSLTProcessor` undefined. |
| Events, input, focus, clipboard | Yes / Partial | Shadow retargeting, `window.event`, `on*` attributes, Pointer/Mouse/Key/Touch/Drag events, tab order + `delegatesFocus`. Editing/clipboard (`ClipboardEvent`, `execCommand`, undo/redo, per-context `navigator.clipboard`; logical lines only, no `execCommand('paste')`). |
| Forms & file inputs | Yes / Partial | Sanitization, `valueAsNumber`/`Date`, `stepUp`/`Down`, full `ValidityState`, `FormData`, `method=dialog`, `accept-charset` (POST to new window fails). Keyboard defaults for controls (no UI pickers/multi-char typeahead). File inputs via CDP/SDK. |

## CSS, layout, and rendering {#css}

Stylo cascade + Blitz/Taffy layout (block, inline, flex, grid, tables) + CPU painting ([Rendering](/guide/rendering)).

| Area | Status | Notes |
| --- | --- | --- |
| Cascade, geometry, `innerText`, top layer | Yes | `getComputedStyle` (incl. pseudo-elements), `matchMedia`, `CSS.supports`, `getBoundingClientRect`, `scrollIntoView`, `::backdrop` dialogs/popovers. |
| CSSOM & linked/`<style>` sheets | Partial / Yes | `cssRules` is a live array (`media`/`disabled` APIs missing); `adoptedStyleSheets` works. Linked sheets cap: 128/doc, 4 MiB/response, 16 MiB total; `<style>` `load`/`error` events (>0.0.33). |
| Web fonts, Web Animations, `visualViewport` | Partial / Yes | `@font-face` + `unicode-range` (`FontFace`/`FontFaceSet` ctors missing; `document.fonts` exists). `Element.animate`/`KeyframeEffect`. `visualViewport` (>0.0.33: mobile scale, `resize` + `MediaQueryList` `change`, `screen.orientation`; no pinch zoom). |

## Networking and storage {#networking}

<span id="storage"></span>

All storage (`localStorage`, `sessionStorage`, IndexedDB, Cache Storage, cookies) is **in-memory** and per-context unless seeded ([`--local-storage`](/reference/serve#local-storage), [Profiles](/guide/profiles)).

| Area | Status | Notes |
| --- | --- | --- |
| HTTP/1.1, HTTP/2, `fetch`, XHR, WS, SSE | Yes | rustls + Mozilla roots; HTTP/2 ALPN (100 streams/conn; no H3/h2c/push; empty `statusText` on H2). Sync XHR skips Fetch interception. WebSocket over H1/H2 (RFC 8441), `EventSource`, `sendBeacon`. |
| Cookies, CORS, cache, auth, proxy | Yes / Partial | RFC 6265bis + PSL (no `CookieStore`), CORS + preflight, Referrer Policy, `Sec-Fetch-*`, per-context HTTP cache, opt-in Basic auth, HTTP forward proxy (no SOCKS/`https://`). |
| URLs, encoding, downloads, CSP | Yes / Partial | `file:` (unless `PYRO_FILE_URLS=0`), `blob:`, `data:`, WHATWG `URL`/`URLSearchParams` (no `URLPattern`), `TextEncoder`/`Decoder`, downloads via `Browser.setDownloadBehavior`, CSP hides `nonce` only, `crossOriginIsolated` always `false`. |
| Web Storage, IndexedDB, Cache, `storage` | Yes / Partial / No | `localStorage`/`sessionStorage` (no cross-doc `storage` events), IndexedDB 3.0 (no Blob/File clone), Cache Storage, `navigator.storage.estimate()` (10 GiB; no `getDirectory()`). `navigator.locks` & File System Access missing. |

## Workers, crypto, and media {#workers}

<span id="crypto"></span><span id="media"></span>

| Area | Status | Notes |
| --- | --- | --- |
| Dedicated & Service workers | Yes / Partial | Dedicated workers (own thread/VM, IndexedDB, WS, OffscreenCanvas, CDP targets; module workers need patched JSC; unclamped timers). Service workers: in-memory, `fetch` for pages/navs/XHR/subresources, Cache API, MSW 2.x (no nested worker fetches, nav preload, or Push/Sync). `SharedWorker` missing. |
| Messaging, streams, `crypto` | Yes | `MessageChannel`/`postMessage` (no port `close`), `BroadcastChannel`, `structuredClone`, Streams + compression (`gzip`/`deflate`), `crypto.getRandomValues`/`randomUUID`/`subtle` (no Ed448/X448; available in insecure contexts). |
| Canvas 2D, images, audio/video | Yes / Partial / No | Canvas 2D + `OffscreenCanvas` + `ImageBitmap` (no `filter`/SVG sources; `WebGL` missing). `<img>` + `decode()`. `<audio>`/`<video>`: metadata + AV1/H.264 frame decode for screenshots/`drawImage` (no VP8/VP9/HEVC, no audio out, `MediaSource.isTypeSupported` false). `OfflineAudioContext` basic nodes + `decodeAudioData`. `MediaRecorder`/WebRTC/speech missing. |

## Observers, navigation, and identity {#observers}

<span id="navigation"></span><span id="identity"></span>

| Area | Status / Default | Notes |
| --- | --- | --- |
| Observers & Performance | Yes / Partial | `MutationObserver`, `IntersectionObserver` (some options throw `NotSupportedError`), `ResizeObserver` (`box` option ignored), `PerformanceObserver` (User/Paint/Resource/Navigation Timing). |
| Navigation, iframes, popups, dialogs | Yes / Partial | Location/History, Navigation API, lifecycle events, same-process iframes (max 128 frames, 32 deep; no `loading=lazy`/joint history), `window.open` popups, dialogs, `<dialog>`/popovers/`commandfor`/`<details>`. |
| User agent & viewport | `Mozilla/5.0 (compatible; pyro/<v>)` / `1920×1080` | `1280×720` default in Wright; override via CDP `Emulation.setUserAgentOverride` / `setDeviceMetricsOverride` or profile options. |
| Locale, timezone, permissions, context | Process locale/tz / `Prompt` | Locale overrides `navigator.language(s)`/`Accept-Language` only; timezone is connection-wide; permissions per context via `Browser.grantPermissions`; `https:`, `localhost`, loopback, `file:`, `about:blank`, `data:` are secure contexts. |

## Not available {#not-available}

`SharedWorker`, `WebGLRenderingContext`/`WebGL2RenderingContext`, `RTCPeerConnection`, `MediaRecorder`, `speechSynthesis`, `XSLTProcessor`, `URLPattern`, `CookieStore`, `WebTransport`, `FontFace`/`FontFaceSet`, `AbstractRange`, `TrustedHTML`, `Sanitizer`, `TextTrack`, `Gamepad`, `EyeDropper`, `navigator.locks`, WebDriver BiDi, Push/Background Sync, persistent disk storage. See [Troubleshooting](/guide/troubleshooting) and [Platforms](/guide/platforms).
