# Scripting a browser

`@povio/pyro` provides two Node.js 22+ / Bun APIs over the same browser: the Playwright-compatible `@povio/pyro/wright` module and the single-round-trip `@povio/pyro` native SDK.

```sh
bun add @povio/pyro   # or: npm install @povio/pyro
```

```ts
import { chromium } from '@povio/pyro/wright';

const browser = await chromium.launch();
const page = await browser.newPage();
await page.goto('https://example.com');
console.log(await page.title());
await browser.close();
```

## Launch or connect

- **Launch** (`chromium.launch({ args })` / `Pyro.launch({ args })`): starts `pyro serve` as a child process and stops it on `browser.close()` / `pyro.close()`.
- **Connect** (`chromium.connectOverCDP(url)` / `Pyro.connect(ws)`): attaches to an existing `pyro serve --port 9222` (`http://` resolves `/json/version`; `ws://` connects directly). `close()` only disconnects.

Each connection opens a dedicated browser thread and JavaScriptCore engine; open multiple connections to scale across CPU cores ([Concurrency at scale](/scraping/concurrency)).

## Contexts and pages

`browser.newContext(options)` creates an isolated session (separate cookies, storage, cache). `browser.newPage()` creates a single-page context. Always call `context.close()` to release server memory.

Supported context options: `storageState`, `userAgent`, `viewport`, `extraHTTPHeaders`, `baseURL`, `colorScheme`, `reducedMotion`, `recordHar`, `locale`, `timezoneId`, `geolocation`, `permissions`, `proxy`, `httpCredentials`, `offline`, `deviceScaleFactor`, `isMobile`, `hasTouch`, `javaScriptEnabled`, `ignoreHTTPSErrors`, `acceptDownloads`, `recordVideo` ([option limits](/scraping/identity#quick-reference), [Chromium differences](/playwright/differences#context-options)).

## Navigate, wait, read (`@povio/pyro/wright`)

```ts
import { chromium } from '@povio/pyro/wright';

const browser = await chromium.launch();
const page = await browser.newPage();
const rows: unknown[] = [];
let url: string | null = 'http://127.0.0.1:4500/products?page=1';

while (url) {
  const res = await page.goto(url);
  if (!res?.ok()) throw new Error(`${url}: ${res?.status()}`);
  rows.push(...(await page.$$eval('.product', (els) => els.map((e) => e.textContent))));
  const next = page.getByRole('link', { name: 'Next' });
  url = (await next.count()) ? new URL((await next.getAttribute('href'))!, url).href : null;
}
await browser.close();
```

- **`goto` returns at `load`**: it does not wait for post-load `fetch`/XHR calls; wait on a target locator, `waitForResponse`, or `waitUntil: 'networkidle'` ([SPA data recipe](/recipes/scraping-spa-data)). Actions (`click`, `fill`) auto-settle ([Settling](/guide/settling)).
- **Locators**: `getByRole`, `getByText`, `getByLabel`, `getByTestId`, CSS/XPath, `filter`, `nth`, `and`/`or` auto-wait on single-element reads; `count()`, `allTextContents()`, and `allInnerTexts()` read immediately (call `.first().waitFor()` first).
- **Page utilities**: `page.evaluate(fn, arg)` (awaits promises), `page.content()`, `page.setDefaultTimeout(ms)`.

## The native SDK: one round trip per job {#the-native-sdk-one-round-trip-per-job}

`@povio/pyro` sends an array of steps in one `page.run()` call—navigating, settling, reading, and returning everything in one reply.

```ts
import { Pyro, css, evaluate, goto } from '@povio/pyro';

const pyro = await Pyro.launch({ connections: 4 }); // or Pyro.connect('ws://127.0.0.1:9222/', { connections: 4 })
try {
  await using page = await pyro.page();
  const r = await page.run([
    goto('http://127.0.0.1:4500/products?page=1'),
    css('h1').read('heading'),
    css('.product').read('count', 'count'),
    evaluate(`[...document.querySelectorAll('.product .name')].map((e) => e.textContent)`, 'names'),
  ], { timeout: 15_000 }); // per-step timeout (default 5000 ms)
  console.log(r.values, r.ms);
} finally {
  pyro.close();
}
```

| Result field | Description |
| --- | --- |
| `values` | Map of `read(as)` and `evaluate(expr, as)` outputs by name. |
| `results` | Per-step execution details and settle times. |
| `requests` | All network requests made during the run (`method`, `url`, `status`, `error`, time). |
| `ms` | Total browser execution time. |

- **Locators & reads**: `css`, `text`, `role` (`button`, `link`, `heading`, `row`, `cell`, ...), `label`, `placeholder`, `testId`, chained/filtered (`.hasText()`, `.visible()`, `.first()`, `.nth(i)`). `locator.read(as, what)` supports `'text'` (default), `'value'`, `'count'`, `'visible'`, `'box'`, `'css'` (with property), `'name'`, `'focused'`, `'enabled'`. Failing steps throw `RunError`. See [SDK steps](/reference/steps).
- **Connections & raw CDP**: `connections` spreads `pyro.page()` across browser threads (ignored under `--fork`, where each page forks a process). Send raw CDP via `page.send(method, params)` and `pyro.cdp.send(method, params)`.

## Which API to use

| Capability | Playwright (`@povio/pyro/wright`) | Native SDK (`@povio/pyro`) |
| --- | --- | --- |
| Round trips | One per awaited call | One per `page.run()` |
| Stored `storageState` profiles | `newContext({ storageState })` | No (`localStorage` seeds + `setup` steps instead) |
| Fork mode pre-booted pages | No | Yes ([Profiles booted once](/scraping/fork-profiles)) |
| Network / interception | Events, `route()`, HAR | `mock()` steps + `r.requests` |
| Per-identity proxy | `newContext({ proxy })` | Profile `proxyServer` or `Target.createBrowserContext` |

You can mix both: sign in and persist `storageState` with `@povio/pyro/wright`, or run bulk crawls with `@povio/pyro`. See [Choosing an API](/guide/choosing-an-api) and [Extracting data](/scraping/extracting).
