# Puppeteer and raw CDP

`pyro serve` exposes a Chrome DevTools Protocol (CDP) WebSocket server usable from `puppeteer-core` or any WebSocket client.

```sh
pyro serve --port 9222
curl -s http://127.0.0.1:9222/json/version
```

## Endpoints

| Endpoint | Response |
| --- | --- |
| `GET /json/version` | Browser metadata (`Chrome/124.0.6367.29` for client compatibility) and `webSocketDebuggerUrl`. |
| `GET /json`, `GET /json/list` | Empty array (fresh connections start with no targets). |
| `ws://host:port/` | CDP WebSocket (each connection gets its own browser thread and JSC engine). |

Requests require a `Host` header of an IP address or `localhost` (`403` otherwise; see [Running as a service](/scraping/service)), and WebSocket upgrades with an `Origin` header are rejected. There is no built-in authentication.

## Puppeteer

Use `puppeteer-core` with `puppeteer.connect()` (full `puppeteer.launch()` starts Chrome):

```ts
import puppeteer from 'puppeteer-core';

const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:9222' });
const context = await browser.createBrowserContext();
const page = await context.newPage();
await page.goto('http://127.0.0.1:4500/products?page=1');
console.log(await page.$$eval('.product .name', (els) => els.map((e) => e.textContent)));
await context.close();
await browser.disconnect();
```

Tested with `puppeteer-core`: navigation (`goto`, `waitForNavigation`), queries (`$`, `$eval`/`$$eval`, `waitForSelector`, `locator()`, `aria/`, `evaluate`), input (`click`, `type`), contexts (`createBrowserContext` with `proxyServer`/`proxyBypassList`), identity (`setUserAgent`, `setExtraHTTPHeaders`, `authenticate`), cookies, interception (`setRequestInterception`, `response.json()`), `screenshot`/`pdf`, and `page.accessibility.snapshot()`.

**Differences from Chrome**: `browser.pages()` is initially empty (call `newPage()`); `browser.version()`/`userAgent()` report the `/json/version` Chrome 124 strings; `disconnect()` disposes created contexts/pages; unsupported commands error with `... is not supported by pyro` (e.g. `DOM.getDocument`, `DOM.querySelector`, `DOM.getOuterHTML`, `Tracing.*`, `HeapProfiler.collectGarbage`; see [CDP coverage](/reference/cdp)).

### Puppeteer habits that change

| Chrome Puppeteer habit | In Pyro |
| --- | --- |
| `puppeteer.launch()` | Start `pyro serve` and call `puppeteer.connect()`. |
| `launch({ userDataDir })` | Save `context.cookies()` + `localStorage` to disk and restore via `context.setCookie()` + `evaluateOnNewDocument()`, or use `@povio/pyro/wright` `storageState` ([Stored profiles](/scraping/profiles)). |
| `--proxy-server` per browser | Use `browser.createBrowserContext({ proxyServer })` + `page.authenticate()` ([Mapping identities to proxies](/scraping/identity#mapping-identities-to-proxies)). |
| `page.pdf({ format: 'A4' })` | Call `await page.emulateMediaType('print')` first; Puppeteer converts formats to inches. |

## Raw CDP over a WebSocket

```ts
const { webSocketDebuggerUrl } = await (await fetch('http://127.0.0.1:9222/json/version')).json();
const ws = new WebSocket(webSocketDebuggerUrl);
await new Promise((res, rej) => ((ws.onopen = res), (ws.onerror = rej)));

let nextId = 0;
const pending = new Map<number, { resolve: (v: any) => void; reject: (e: Error) => void }>();
ws.onmessage = (ev) => {
  const msg = JSON.parse(String(ev.data));
  const p = msg.id !== undefined && pending.get(msg.id);
  if (!p) return;
  pending.delete(msg.id);
  msg.error ? p.reject(new Error(msg.error.message)) : p.resolve(msg.result);
};
const send = (method: string, params: object = {}, sessionId?: string) =>
  new Promise<any>((resolve, reject) => {
    const id = ++nextId;
    pending.set(id, { resolve, reject });
    ws.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
  });

const { browserContextId } = await send('Target.createBrowserContext');
const { targetId } = await send('Target.createTarget', { url: 'about:blank', browserContextId });
const { sessionId } = await send('Target.attachToTarget', { targetId, flatten: true });
const run = await send('Pyro.run', {
  steps: [
    { goto: { url: 'http://127.0.0.1:4500/products?page=1', waitUntil: 'load' } },
    { eval: { expression: "[...document.querySelectorAll('.product .name')].map((e) => e.textContent)", as: 'names' } },
  ],
}, sessionId);
console.log(run.reads.names);
await send('Target.disposeBrowserContext', { browserContextId });
ws.close();
```

Use `flatten: true` sessions; `Runtime.evaluate` supports `returnByValue` and `awaitPromise`; cookies use `Network.*` or `Storage.*` (`partitionKey` supported; `SameParty`, non-default priority, and source overrides refused); `Target.createBrowserContext` accepts `proxyServer`/`proxyBypassList`; browser sessions accept `Browser.grantPermissions`, `Browser.setDownloadBehavior`, and `Security.setIgnoreCertificateErrors`.

## The `Pyro` domain

- **`Pyro.run` / `Pyro.idle`** (page session): execute multi-step navigate/locate/act/check/read/mock/download pipelines in one round trip ([`Pyro.run` wire format](/reference/pyro-run)).

| Browser-session command | Purpose |
| --- | --- |
| `Pyro.capabilities` | Returns `{ fork, sharedProfiles }`. |
| `Pyro.registerPreparedPage` | Register a pre-booted or `--fork` profile (`url`, `initScripts`, `viewport`, `pool`, `refillAfterClose`, `setup`, `base`, `name`). |
| `Pyro.acquirePreparedPage` | Acquire a booted page (`profileId` or `url`, optional `attach: true`). |
| `Pyro.preparedPages` | List pooled pages and `ready` state. |
| `Pyro.unregisterPreparedPage` | Remove a `profileId` or release hold on a named profile. |
| `Pyro.adoptPreparedPage` / `Pyro.preparedProfiles` | Adopt a shared `--fork` profile or list active named profiles and holders. |

In fork mode, connect to `ws://host:port/?profile=<profileId>` to fork from that profile's snapshot ([Pyro CDP domain](/reference/cdp-domain)).
