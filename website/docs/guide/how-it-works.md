# How it works

This page explains the parts of Pyro a test author or script writer runs into: the engine, the threads, where a test's steps run, and why that makes tests fast. It is a user's view of the architecture; the full module contract is `docs/ARCHITECTURE.md` in the repository.

## The pieces

<div style="margin: 20px 0; overflow-x: auto;">
<svg viewBox="0 0 860 300" style="width: 100%; max-width: 860px; height: auto; display: block; font-family: var(--vp-font-family-base);" role="img" aria-label="Pyro architecture diagram: clients connect via CLI Unix socket or CDP WebSocket to Pyro's I/O, browser, network, and render threads">
  <defs>
    <marker id="pyro-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
      <path d="M 0 1 L 10 5 L 0 9 z" fill="var(--vp-c-brand-1)" />
    </marker>
  </defs>
  <!-- Left: Clients -->
  <rect x="12" y="28" width="236" height="244" rx="12" fill="var(--vp-c-bg-soft)" stroke="var(--vp-c-divider)" stroke-width="1.5" />
  <text x="130" y="56" text-anchor="middle" font-size="13" font-weight="600" fill="var(--vp-c-text-1)">Clients &amp; Agents</text>
  <rect x="28" y="72" width="204" height="36" rx="8" fill="var(--vp-c-bg)" stroke="var(--vp-c-brand-1)" stroke-width="1.2" />
  <text x="130" y="95" text-anchor="middle" font-size="12.5" font-weight="500" fill="var(--vp-c-text-1)">Agent CLI (pyro open / @e1)</text>
  <rect x="28" y="120" width="204" height="36" rx="8" fill="var(--vp-c-bg)" stroke="var(--vp-c-divider)" stroke-width="1.2" />
  <text x="130" y="143" text-anchor="middle" font-size="12.5" fill="var(--vp-c-text-1)">Playwright (@povio/pyro/wright)</text>
  <rect x="28" y="168" width="204" height="36" rx="8" fill="var(--vp-c-bg)" stroke="var(--vp-c-divider)" stroke-width="1.2" />
  <text x="130" y="191" text-anchor="middle" font-size="12.5" fill="var(--vp-c-text-1)">Native SDK &amp; pyro mcp</text>
  <rect x="28" y="216" width="204" height="36" rx="8" fill="var(--vp-c-bg)" stroke="var(--vp-c-divider)" stroke-width="1.2" />
  <text x="130" y="239" text-anchor="middle" font-size="12.5" fill="var(--vp-c-text-1)">Puppeteer / raw CDP</text>

  <!-- Arrow -->
  <line x1="252" y1="150" x2="366" y2="150" stroke="var(--vp-c-brand-1)" stroke-width="2" marker-end="url(#pyro-arrow)" />
  <text x="309" y="138" text-anchor="middle" font-size="11.5" font-weight="600" fill="var(--vp-c-text-1)">CDP / IPC</text>
  <text x="309" y="168" text-anchor="middle" font-size="11" fill="var(--vp-c-text-2)">WebSocket / Unix sock</text>

  <!-- Right: Pyro process -->
  <rect x="372" y="14" width="476" height="272" rx="12" fill="var(--vp-c-bg-soft)" stroke="var(--vp-c-brand-1)" stroke-width="1.5" />
  <text x="610" y="40" text-anchor="middle" font-size="13.5" font-weight="700" fill="var(--vp-c-brand-1)">pyro (single Rust binary)</text>

  <rect x="392" y="54" width="436" height="38" rx="8" fill="var(--vp-c-bg)" stroke="var(--vp-c-divider)" stroke-width="1.2" />
  <text x="610" y="78" text-anchor="middle" font-size="12.5" fill="var(--vp-c-text-1)">I/O thread — WebSocket / Unix socket accept &amp; HTTP discovery</text>

  <rect x="392" y="104" width="436" height="92" rx="8" fill="var(--vp-c-bg)" stroke="var(--vp-c-brand-1)" stroke-width="1.2" stroke-dasharray="4 3" />
  <text x="410" y="125" font-size="12" font-weight="600" fill="var(--vp-c-text-1)">Browser thread (one per connection, lock-free)</text>
  <text x="410" y="146" font-size="12" fill="var(--vp-c-text-2)">• JavaScriptCore VM (patched JSC, zero V8)</text>
  <text x="410" y="165" font-size="12" fill="var(--vp-c-text-2)">• Rust arena DOM (html5ever) + Stylo CSS cascade</text>
  <text x="410" y="184" font-size="12" fill="var(--vp-c-text-2)">• Event loop, CDP domains, Pyro.run driver &amp; ARIA snapshots</text>

  <rect x="392" y="208" width="212" height="60" rx="8" fill="var(--vp-c-bg)" stroke="var(--vp-c-divider)" stroke-width="1.2" />
  <text x="498" y="232" text-anchor="middle" font-size="12" font-weight="600" fill="var(--vp-c-text-1)">Network thread</text>
  <text x="498" y="251" text-anchor="middle" font-size="11.5" fill="var(--vp-c-text-2)">HTTP/2, cookies, cache, mocks</text>

  <rect x="616" y="208" width="212" height="60" rx="8" fill="var(--vp-c-bg)" stroke="var(--vp-c-divider)" stroke-width="1.2" />
  <text x="722" y="232" text-anchor="middle" font-size="12" font-weight="600" fill="var(--vp-c-text-1)">Render thread</text>
  <text x="722" y="251" text-anchor="middle" font-size="11.5" fill="var(--vp-c-text-2)">Blitz, Taffy, Parley, Vello, PDF</text>
</svg>
</div>

| Part | What it is |
| --- | --- |
| Language | Rust. V8 is forbidden; a script in the repository checks the dependency graph for it. |
| JavaScript | JavaScriptCore. On Apple silicon and Linux, a patched build that ships with the browser; on Intel Macs, macOS's system framework. |
| DOM | A Rust arena DOM parsed with html5ever. JavaScript objects are thin wrappers over Rust nodes. |
| Styles | Stylo, the style engine Firefox and Servo use, computes the cascade (`getComputedStyle`, `:hover`, media queries). |
| Layout | Blitz with Taffy (flex, grid, block) and Parley (text). Layout queries such as `getBoundingClientRect`, scrolling and hit testing are answered from the same layout that screenshots and PDFs paint. |
| Painting | Vello's CPU rasterizer for PNG screenshots; a PDF writer for `Page.printToPDF`. See [Rendering](/guide/rendering). |
| Network | An HTTP client on its own I/O thread: cookies, CORS, redirects, proxies, interception for `page.route` and mocks. |
| Protocol | A CDP server compatible with what Playwright 1.59 sends, plus the `Pyro.*` domain. |

## One browser thread per connection

Each CDP connection gets its own browser thread. That thread owns a JavaScriptCore engine (one VM and heap), the DOM of every page opened on the connection, and an event loop. Nothing in JavaScript or the DOM is shared between threads, so nothing needs locks.

The browser thread also serves its own socket. It reads a command, runs it, and writes the reply and events, all in order, on the same thread. While JavaScript is running, a watchdog keeps reading the socket, so a client that closes or times out stops a runaway script.

Consequences for you:

- **Connections run in parallel.** Two connections are two threads and use two cores. The native SDK's `connect(ws, { connections: 4 })` opens four. A server accepts 16 connections by default (`--cdp-max-connections`).
- **Pages on one connection share a thread.** A page booting on the same connection can delay a test there. Spread work over connections, or use fork mode.
- **A connection's state ends with it.** When a connection closes, its pages, contexts and timers are disposed.

Dedicated workers run on threads of their own, each with its own engine.

## Where `Pyro.run` runs

The native SDK's `page.run([...steps])` is one CDP command, `Pyro.run`. It runs on the page's browser thread, between event loop tasks:

1. Each step's locator is resolved against the Rust DOM, with no JavaScript involved. Role and accessible-name matching, text matching, visibility and hit testing are Rust code.
2. If a step cannot finish yet (the element does not exist, is covered, the text does not match), the run parks. It is tried again only when the page's DOM version changes or its document is replaced. Nothing polls.
3. After an action, the next step waits until the page is quiet: no queued task, no request the action started, no timer due within 50 ms, no pending animation frame, no navigation short of DOMContentLoaded. See [Settling](/guide/settling).
4. When the last step holds, or one fails or times out, the browser replies once with values, per-step results and the requests the page made.

Input is delivered like Chromium delivers it: each input event of a pointer action (the move, the press, the release) is dispatched in its own task, with an event loop turn between them, so handlers that schedule work between press and release see it run.

The Playwright module uses the same machinery: each awaited Playwright call is one `Pyro.run`.

## Why it is fast

A Playwright test against Chrome sends many CDP messages per action: resolve a selector, check visibility, scroll, compute a click point, dispatch mouse events, then poll for an assertion. Each message crosses a socket and wakes two processes. Pyro removes most of that:

- **Fewer round trips.** A native test is usually one command. A Playwright-module test is one command per awaited call.
- **No polling.** Waiting steps resume on DOM changes, from inside the browser.
- **Locators in Rust.** No injected script and no JavaScript per lookup.
- **No app boot per test.** [Profiles](/guide/profiles) keep pages booted ahead; a test that takes one changes the route in place with `pushState`, so the app does not load again.
- **No boot at all with fork mode.** [Fork mode](/guide/fork-mode) boots each profile once in a template process and forks it for every connection, copy-on-write.
- **Small processes.** No GPU process, no renderer processes, no compositor. Screenshots and PDFs are rendered only when asked for.

## Fork mode in one paragraph

With `serve --fork`, the server starts a template process; each profile's page boots once, in a template process of its own forked from it, and waits. Each new connection is handed to the template of the profile it asks for, which calls `fork()`. The child serves that one connection with the profile's page already booted, shares memory with the template until it writes to it, and exits when the connection closes. JavaScriptCore's DFG and FTL optimizing tiers are off in forks, since a connection lives too briefly for them to pay off. Details, numbers and limits are in [Fork mode](/guide/fork-mode).

## Lifetimes

- `Pyro.launch()` passes its own process id with `--parent-pid`. The server exits when that process exits, however it ends, so a crashed test runner does not leave browsers behind.
- A fork-mode server also stops its template and removes its socket files when it exits, and cleans up those of servers that were killed.
- Closed pages are collected and their memory returned to the operating system right away. `PYRO_RELEASE_ON_CLOSE=0` turns that off, for comparisons.

## Where it differs from Chrome

The architecture explains most behaviour differences:

- Layout comes from Blitz, not Blink. Positions and sizes are close to Chrome's for common layouts and can differ in edge cases. Table column widths are a known difference.
- JavaScript runs on JavaScriptCore, not V8.
- Settling means an action returns later than in Chrome, after the app has reacted. A test that wants to see a short-lived state between the action and its result can miss it. See [Settling](/guide/settling#transient-states).

See [Behaviour differences](/playwright/differences) and [Web platform support](/reference/web-platform).
