# Extracting data

Extract data from loaded pages via in-page JS, Playwright locators, native SDK `read` steps, `ariaSnapshot()`, or intercepted JSON responses.

```ts
const products = await page.$$eval('.product', (els) =>
  els.map((e) => ({ name: e.querySelector('.name')?.textContent?.trim() })),
);
```

## Run JavaScript in the page

| Method | Description |
| --- | --- |
| `page.$$eval(sel, fn)` | Runs `fn(elements)` on all matches in one round trip (`page.$eval` for the first match). |
| `page.evaluate(fn, arg)` | Runs `fn(arg)` in page context; awaits returned promises; returns JSON-serializable values. |
| `locator.evaluateAll(fn)` | Runs `fn(elements)` on all elements matching a locator. |

## Read through locators & native steps

**Playwright (`@povio/pyro/wright`)**: `innerText()` respects CSS (`display: none` hidden, layout line breaks); `textContent()` reads raw descendant text. Single-element reads throw on multiple matches—use `.first()`, `.nth(i)`, or `allTextContents()` / `allInnerTexts()` / `count()`. See [Locators and selectors](/playwright/locators).

**Native SDK (`@povio/pyro`)**: `read` steps auto-wait and return all values in one reply (`kind`: `text`, `value`, `count`, `visible`, `box`, `css`, `name`, `focused`, `enabled`):

```ts
const r = await page.run([
  goto('http://127.0.0.1:4500/products?page=1'),
  heading().read('title'),
  css('.product').read('count', 'count'),
  css('h1').read('color', 'css', 'color'),
  evaluate(`[...document.querySelectorAll('.product .name')].map((e) => e.textContent)`, 'names'),
]);
```

## Accessibility snapshot (`ariaSnapshot`)

`page.ariaSnapshot()` returns a compact YAML accessibility tree (shared with `getByRole`). Pass `{ mode: 'ai' }` for `[ref=eN]` refs (nested iframes use `f1eN`) usable with `page.locator('aria-ref=e4').click()`. Also works on `locator.ariaSnapshot()`. Over raw CDP, use `Accessibility.getFullAXTree`.

## Waiting for data

`goto()` resolves at `load` (before post-load `fetch`/XHR calls). Actions (`click`, `fill`) auto-settle ([Settling](/guide/settling)), though long timers, polls, and WebSockets may fire later. Prefer waiting in this order:

| Priority | Method | Notes |
| --- | --- | --- |
| 1. Element | `page.locator('.order').first().waitFor()` / native `read` or `check` | Waits until present/matching. |
| 2. Response | `page.waitForResponse((r) => r.url().includes('/api/orders'))` | Register before triggering navigation/action. |
| 3. Condition | `page.waitForFunction(() => window.__APP_READY__ === true)` | Polls page predicate. |
| 4. Network idle | `page.waitForLoadState('networkidle')` / `idle()` | Misses requests started by later timers. |
| 5. Fixed delay | `page.waitForTimeout(ms)` | Last resort only. |

See [Data from single-page apps](/recipes/scraping-spa-data) for full examples.

## Intercepting JSON APIs {#intercepting-json-apis}

```ts
// 1. Wait for a single API response
const resPromise = page.waitForResponse((r) => r.url().includes('/api/items') && r.status() === 200);
await page.goto('http://127.0.0.1:4500/late');
const data = await (await resPromise).json();

// 2. Collect multiple responses (push promises before networkidle; server body buffer is 8 MiB/body, 64 MiB total)
const captured: Promise<unknown>[] = [];
page.on('response', (res) => {
  if (res.url().includes('/api/') && res.ok()) captured.push(res.json().catch(() => null));
});
await page.goto('http://127.0.0.1:4500/late');
await page.waitForLoadState('networkidle');
const bodies = await Promise.all(captured);
```

- **Call APIs directly**: `page.evaluate(() => fetch(url).then((r) => r.json()))` uses page cookies/origin; `context.request.get(url)` runs from Node.js/Bun with `storageState` cookies.
- **Modify/mock routes**: `page.route()` / `context.route()` (`route.fulfill()`, `route.fetch()`, `route.abort()`). In the native SDK, use `mock(url, opts)` (`json`, `body`, `status`, `abort`, `passthrough`, `patch`, `hold`/`release`) and inspect `r.requests`. See [Requests and mocks](/e2e/network) and [Network, routes, HAR](/playwright/network).

## Cut what you do not need {#cut-what-you-do-not-need}

Abort images, fonts, media, and analytics to save bandwidth and settle faster:

```ts
await context.route(/\.(png|jpe?g|gif|webp|avif|svg|woff2?|ttf|mp4|webm)(\?|$)/, (r) => r.abort());
```

## Pagination and infinite scroll

- **Next links**: loop `goto(nextHref)` until `a[rel=next]` is absent, or click "Load more" while `.isVisible()` (clicks settle on triggered requests).
- **Infinite scroll**: wheel-scroll or `scrollIntoViewIfNeeded()` on a sentinel until `.count()` stops growing. In the native SDK, chain `mouse('wheel', ...)` steps in one run:

```ts
const r = await page.run([
  goto('http://127.0.0.1:4500/feed'),
  ...Array.from({ length: 8 }, () => mouse('wheel', { x: 100, y: 100, deltaY: 3000 })),
  css('.row').read('rows', 'count'),
]);
```

## Downloads

Downloads are enabled by default (`acceptDownloads: false` disables them). For direct file URLs, `context.request.get(url)` skips the browser entirely.

```ts
// Playwright
const [dl] = await Promise.all([page.waitForEvent('download'), page.getByText('Export CSV').click()]);
await dl.saveAs('out/items.csv');

// Native SDK (`saveTo` writes on the browser host; `r.values.file` also includes `.text`)
const r = await page.run([goto('http://127.0.0.1:4500/downloads'), css('#dl').click(), download({ saveTo: 'out/dl', as: 'file' })]);
```
