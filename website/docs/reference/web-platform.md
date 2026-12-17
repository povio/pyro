# Web platform support

Web APIs available to pages in Pyro (following headless Chrome where specs differ). See [CDP coverage](/reference/cdp) for protocol APIs and [API coverage](/playwright/api-coverage) for Playwright APIs.

**Status key {#status}:** **Yes** (implemented/tested; edge-case gaps), **Partial** (useful subset; gaps noted), **No** (`undefined` or no-op).

## Web platform tests {#wpt}

Pyro runs all 7 automatable [WPT](https://github.com/web-platform-tests/wpt) suites in CI (`testharness`, `reftest`, `print-reftest`, `crashtest`, `wdspec`, `aamtest`, `test262`). See live Chrome-compared results on the [WPT status dashboard](/status/wpt.html).

Historical 10-directory baseline (`bench/wpt/baseline.json`, WPT `a421f2fe`, `2026-11-10`, patched JSC):

| Directory | Pages | Subtests passing |
| --- | --- | --- |
| `dom` | 625 | 59,689 / 60,737 (98.3%) |
| `html/dom` | 246 | 64,067 / 65,412 (97.9%) |
| `css/selectors` | 228 | 5,158 / 5,803 (88.9%) |
| `shadow-dom` | 185 | 8,700 / 8,877 (98.0%) |
| `encoding` | 1,258 | 1,139,158 / 1,139,218 (100.0%) |
| `url` | 48 | 9,990 / 9,999 (99.9%) |
| `xhr` | 146 | 429 / 469 (91.5%) |
| `fetch/api/basic` | 9 | 90 / 96 (93.8%) |
| `uievents` | 17 | 115 / 116 (99.1%) |
| `webstorage` | 51 | 1,271 / 1,288 (98.7%) |

## JavaScript engine {#javascript}

Runs on JavaScriptCore (ES2025+, `Intl`, `Temporal`, `WebAssembly`, `WeakRef`/`FinalizationRegistry`). Patched JSC ships on macOS arm64 and Linux; macOS Intel uses system JSC ([Platforms](/reference/versions#platforms)).

| Feature | Status | Notes |
| --- | --- | --- |
| ES modules | Yes | Static/dynamic `import`, TLA, `import.meta.url`, `modulepreload`, SRI (needs JS/JSON/CSS MIME). |
| Import maps | Partial (patched) | Inline parser-inserted maps (`imports`, `scopes`, `resolve`); no `integrity` or error events. |
| JSON & CSS modules | Yes (patched) | `with { type: "json" \| "css" }` (`url()` uses document base; system JSC throws `TypeError`). |
| Timers & microtasks | Yes | `setTimeout`/`Interval` (4 ms window clamp), `queueMicrotask`, `rAF`, `requestIdleCallback`. |
| `unhandledrejection` & Console | Partial | Unhandled rejections work; `console` ignores `%s`; interface `toString()` prints native code. |
| Inspector | No | `Debugger` and `Profiler` domains unavailable. |

### Runtime deviations {#runtime-deviations}

| Deviation | Behavior |
| --- | --- |
| Window global | `window` is JSC's global (`window instanceof Window`); `EventTarget` patches skip `window`. |
| Proxy interfaces | DOM constructors (`Node`, `HTMLElement`, …) are lazy Proxies with trap overhead. |
| Termination | Code catching `Runtime.terminateExecution` in native frames re-terminates within ~50 ms. |
| Module URLs & timing | Inline modules use `<doc>#inline-module-N`; `DOMContentLoaded` awaits TLA; system JSC uses `file:///x.js`. |
| Named window props | `window.foo` resolves `id`/`name` (patched JSC only), omitted from `getOwnPropertyNames`. |

## DOM, HTML, events, and forms {#dom}

<span id="events"></span><span id="forms"></span>

| Area | Status | Notes |
| --- | --- | --- |
| DOM & HTML parser | Yes | UTF-8 strings (no lone surrogates); html5ever (`document.write` in parser scripts only). |
| Selectors | Yes | Stylo selectors (`:has()`, `:state()`, `:focus-visible`, `:user-valid`/`:user-invalid`). |
| Custom elements | Partial | `define`, lifecycle callbacks, `ElementInternals`, `CustomStateSet` (no `is=` or restore). |
| Shadow DOM | Yes | Declarative shadow DOM, `getHTML`, `setHTMLUnsafe`, `parseHTMLUnsafe`, slots, `delegatesFocus`. |
| Range & iterators | Partial | `Range`, `StaticRange`, `NodeIterator`, `TreeWalker` (`AbstractRange` missing). |
| Selection & collections | Partial | `Selection` not live-Range-backed; collection indices have `enumerable: false`. |
| Reflection & `moveBefore` | Yes | Full HTML attribute reflection (`<track>`/`<frame>` idle); `Node.moveBefore`. |
| Tables & XPath | Partial | `insertRow`/`Cell` (no `caption`/`tHead`/`tFoot` setters); XPath 1.0 (32-level cap). |
| `DOMParser` & XML | Partial | HTML and bounded XML 1.0 + namespaces (no DTDs/XML 1.1; XML pauses at scripts). |
| XSLT | No | `XSLTProcessor` undefined. |
| Events & focus | Yes | Shadow retargeting, `window.event`, `on*`, Pointer/Mouse/Key/Touch/Drag, tab order. |
| Editing & clipboard | Partial | `ClipboardEvent`, `execCommand`, undo/redo, `navigator.clipboard` (no `execCommand('paste')`). |
| Forms & validation | Yes | Sanitization, `valueAs*`, `stepUp`/`Down`, `ValidityState`, `FormData`, `method=dialog`. |
| Form controls | Partial | Keyboard defaults (no UI pickers/multi-char typeahead); file inputs via CDP/SDK. |

## CSS, layout, and rendering {#css}

Stylo cascade + Blitz/Taffy layout (block, inline, flex, grid, tables) + CPU painting ([Rendering](/guide/rendering)).

| Area | Status | Notes |
| --- | --- | --- |
| Cascade & geometry | Yes | `getComputedStyle` (with pseudos), `matchMedia`, `CSS.supports`, `getBoundingClientRect`. |
| Top layer | Yes | `scrollIntoView` and `::backdrop` for modal dialogs and popovers. |
| CSSOM & sheets | Partial | Live `cssRules` array, `adoptedStyleSheets` (`media`/`disabled` APIs missing). |
| Sheet limits & `<style>` | Yes | Linked sheets cap: 128/doc, 4 MiB/resp, 16 MiB total; `<style>` `load`/`error` (>0.0.33). |
| Web fonts & animations | Partial | `@font-face` + `unicode-range` (no `FontFace`/`FontFaceSet` ctors); `Element.animate`. |
| `visualViewport` | Yes | (>0.0.33) Mobile scale, `resize` + `MediaQueryList` `change`, `screen.orientation` (no pinch). |

## Networking and storage {#networking}

<span id="storage"></span>

All storage (`localStorage`, `sessionStorage`, IndexedDB, Cache Storage, cookies) is **in-memory** and per-context unless seeded ([`--local-storage`](/reference/serve#local-storage), [Profiles](/guide/profiles)).

| Area | Status | Notes |
| --- | --- | --- |
| HTTP/1.1 & HTTP/2 | Yes | rustls + Mozilla roots; H2 ALPN 100 streams/conn (no H3/h2c/push or H2 `statusText`). |
| `fetch`, XHR, WS, SSE | Yes | WebSocket H1/H2 (RFC 8441), `EventSource`, `sendBeacon` (sync XHR skips Fetch). |
| Cookies & CORS | Partial | RFC 6265bis + PSL (no `CookieStore`); CORS, Referrer Policy, `Sec-Fetch-*`. |
| Cache, auth, proxy | Partial | Per-context HTTP cache, opt-in Basic auth, HTTP proxy (no SOCKS or `https://`). |
| URLs & encoding | Partial | `file:` (unless `PYRO_FILE_URLS=0`), `blob:`, `data:`, WHATWG `URL` (no `URLPattern`). |
| Downloads & CSP | Partial | `Browser.setDownloadBehavior`, CSP `nonce` hiding; `crossOriginIsolated` always `false`. |
| Web Storage & Cache | Partial | `localStorage`/`sessionStorage` (no cross-doc `storage` events), Cache Storage. |
| IndexedDB & quota | Partial | IndexedDB 3.0 (no Blob/File clone), `storage.estimate()` 10 GiB (no OPFS/locks). |

## Workers, crypto, and media {#workers}

<span id="crypto"></span><span id="media"></span>

| Area | Status | Notes |
| --- | --- | --- |
| Dedicated workers | Yes | Own thread/VM, IDB, WS, OffscreenCanvas, CDP targets; module needs patched JSC. |
| Service workers | Partial | In-memory `fetch`, Cache API, MSW 2.x (no nested fetches, nav preload, or Push/Sync). |
| `SharedWorker` | No | Undefined. |
| Messaging & Streams | Yes | `MessageChannel` (no port `close`), `BroadcastChannel`, `structuredClone`, Streams. |
| Web Crypto | Partial | `getRandomValues`, `randomUUID`, `subtle` (no Ed448/X448; available in insecure ctx). |
| Canvas 2D & images | Partial | Canvas 2D, `OffscreenCanvas`, `ImageBitmap` (no `filter`/SVG); `<img>` `decode()`; no WebGL. |
| Audio & video | Partial | AV1/H.264 frame decode for screenshots; `OfflineAudioContext` (no audio out/WebRTC). |

## Observers, navigation, and identity {#observers}

<span id="navigation"></span><span id="identity"></span>

| Area | Status / Default | Notes |
| --- | --- | --- |
| Observers | Partial | `Mutation`, `Intersection` (partial options), `Resize` (no `box`), `PerformanceObserver`. |
| Navigation & dialogs | Yes | Location/History, Navigation API, popups, dialogs, `<dialog>`, popovers, `<details>`. |
| Iframes | Partial | Same-process (max 128 frames, 32 deep; no `loading=lazy` or joint history). |
| User agent & viewport | `pyro/<v>` / `1920×1080` | `1280×720` in Wright; override via `Emulation.*` or profile options. |
| Locale & timezone | Process locale / tz | Locale sets `navigator`/`Accept-Language` only; timezone is connection-wide. |
| Permissions & context | `Prompt` | Per-context grants; `https:`, `localhost`, loopback, `file:`, `about:blank`, `data:` secure. |

## Not available {#not-available}

`SharedWorker`, `WebGLRenderingContext`/`WebGL2RenderingContext`, `RTCPeerConnection`, `MediaRecorder`, `speechSynthesis`, `XSLTProcessor`, `URLPattern`, `CookieStore`, `WebTransport`, `FontFace`/`FontFaceSet`, `AbstractRange`, `TrustedHTML`, `Sanitizer`, `TextTrack`, `Gamepad`, `EyeDropper`, `navigator.locks`, WebDriver BiDi, Push/Background Sync, persistent disk storage. See [Troubleshooting](/guide/troubleshooting) and [Platforms](/guide/platforms).
