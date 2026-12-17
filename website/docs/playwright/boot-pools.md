# Booting pages ahead

`use.pyro.boot` keeps pre-loaded app pages ready in the browser so each test's first `page.goto()` becomes an in-app route change without re-downloading or re-booting your JS bundle.

```ts
// playwright.config.ts
export default defineConfig({
  use: {
    baseURL: 'http://localhost:3000',
    pyro: { boot: [{ url: '/platform', routes: '/platform/**' }] },
  },
});

// unchanged test: goto becomes an in-app route change
test('opens a position', async ({ page }) => {
  await page.goto('/platform/positions/42');
  await expect(page.getByRole('heading', { name: 'Position 42' })).toBeVisible();
});
```

| `BootSpec` field | Default | Description |
| --- | --- | --- |
| `url` | required | Boot URL resolved against `baseURL`. |
| `routes` | `url` only | Glob, RegExp, predicate, or array matching same-origin `goto` targets that may claim a booted page. |
| `pool` | `2` | Pre-booted pages kept ready per pool. |

`pyro` is a worker option (`test.use({ pyro: { boot: [...] } })`); each distinct value gets its own browser.

## When `goto` becomes a route change

The first page in a context claims a booted page (otherwise falls back to a fresh page) only when **all** of these hold:

1. **First page in context**: later pages and popups are fresh.
2. **First page command is `page.goto(url)`**: state-only calls (`route()`, `on()`, `waitForResponse()`, `addInitScript()`) do not disqualify it, but `evaluate`, `setContent`, `setViewportSize`, or locator actions do.
3. **Target matches** a spec's `url` or same-origin `routes`.
4. **Clean context**: no cookies (`storageState` or `addCookies`), `extraHTTPHeaders`, `userAgent`, non-default `colorScheme`/`reducedMotion`, `proxy`, `locale`, `timezoneId`, `geolocation`, `permissions`, `httpCredentials`, `isMobile`, `hasTouch`, `screen`, `deviceScaleFactor !== 1`, `offline`, `javaScriptEnabled: false`, `ignoreHTTPSErrors`, `bypassCSP`, `serviceWorkers: 'block'`, or `acceptDownloads: false`.

When claimed, `url` is already loaded with the context's viewport, init scripts, and `localStorage` from `storageState`; non-boot targets switch via `history.pushState` + `popstate` + settling (`waitUntil: 'networkidle'` also waits for idle), and **`goto()` returns `null`** (so `(await page.goto(url))!.ok()` will fail).

::: warning Cookie `storageState` and `devices` descriptors disable pooling
Standard cookie-based auth in `storageState` and `...devices['Desktop Chrome']` (which sets `userAgent`) violate rule 4 and yield `0` pooled pages. Store auth in `localStorage` and set `viewport` directly if using `boot`.
:::

## Profiles, suitability, and diagnostics

- **One pool per `(url, initScripts, viewport, pool)`**: init scripts must be identical across tests—per-test tokens or `page.clock.install()` before `goto` fragment pools and negate the speedup.
- **Best for** client-side-routed apps whose routes fetch data on mount; **not suited for** one-time per-user startup fetches, non-SPA routes, or first-paint/loading-screen tests.
- Inspect `(browser as any)._stats` (`{ pooled, fresh }`) in a test or `afterEach` (in `afterAll`, `browser` is a separate instance returning `{ pooled: 0, fresh: 0 }`).

## Fork mode

Do **not** combine `boot` with `args: ['--fork']`: the Playwright layer holds one persistent connection per worker, so `--fork` serves every page fresh (`{ pooled: 0, fresh: 4 }`). Fork mode is designed for the native driver ([Connections and fork mode](/guide/fork-mode)).

## Next

- [Run the same suite on Chromium and Pyro](/recipes/playwright-side-by-side#time-both)
- [Performance](/guide/performance)
