# How it works

Pyro is a single Rust binary that runs one lock-free JavaScriptCore browser thread per CDP connection, resolves `Pyro.run` locators directly in Rust without polling, and renders via Blitz on demand.

```sh
pyro serve --fork --port 9222   # template-forked server; or Pyro.launch() from the SDK
```

## Architecture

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

| Subsystem | Implementation |
| --- | --- |
| **Runtime & JS** | Rust (V8 forbidden in dependency graph) + JavaScriptCore (patched on Apple silicon & Linux; system framework on Intel Mac). |
| **DOM & Styles** | Rust arena DOM (`html5ever`) + Stylo CSS cascade (`getComputedStyle`, `:hover`, media queries). |
| **Layout & Paint** | Blitz + Taffy (flex, grid, block) + Parley (text) + Vello CPU rasterizer + PDF writer ([Rendering](/guide/rendering)). |
| **Network & Protocol** | Dedicated HTTP/2 network thread (cookies, CORS, proxies, mocks) + Playwright 1.59-compatible CDP + `Pyro.*`. |

*(Full module contract: `docs/ARCHITECTURE.md` in the repository.)*

## Threading and `Pyro.run`

Each CDP connection gets one dedicated browser thread owning its JSC VM, DOMs, and event loop (dedicated Web Workers get their own threads). A socket watchdog aborts runaway JS if the client disconnects or times out.

- **Concurrency:** Open multiple connections (`Pyro.connect(ws, { connections: 4 })`, up to `--cdp-max-connections` 16 by default) or use [fork mode](/guide/fork-mode) so booting pages don't block other tests. State is disposed when the connection closes.
- **In-browser `Pyro.run`:** Both `page.run([...steps])` and each awaited `@povio/pyro/wright` call send `Pyro.run`. Locators, visibility, and hit tests run in Rust; unmet steps park until the DOM version changes (no polling); pointer events (`move`, `press`, `release`) dispatch on separate event-loop turns; actions [settle](/guide/settling) before the next step starts; one reply returns all values, step results, and requests.
- **Why it is fast:** One round trip per scenario, zero polling, Rust locators, `pushState` navigation on [pre-booted profiles](/guide/profiles), copy-on-write `fork()` (with DFG/FTL JIT disabled for short-lived forks), and no GPU/compositor processes.

## Lifetimes and Chrome differences

- **Cleanup:** `Pyro.launch()` passes `--parent-pid` so the server exits with the caller; fork mode cleans up templates and stale sockets; closing pages immediately returns memory (`PYRO_RELEASE_ON_CLOSE=0` disables).
- **Differences from Chrome:** Layout uses Blitz (table column widths can differ), JS runs on JavaScriptCore, and action settling can skip [transient states](/guide/settling#transient-states) like short-lived spinners. See [Behaviour differences](/playwright/differences) and [Web platform support](/reference/web-platform).
