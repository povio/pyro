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

## Starting from a prepared profile

Boot pools boot your app for you. When something else already prepared the page, use `pyroProfile`: the id of a profile on a running `pyro serve --fork` (the `profileId` that `Pyro.registerPreparedPage` answers, with its `setup`: a sign-in, mocks, a filled form). Each test then gets a fork of that profile's page, in milliseconds, instead of replaying the set-up itself.

```ts
import { test, expect } from '@povio/pyro/test';

test.use({
  pyro: { wsEndpoint: 'ws://127.0.0.1:9222/' },   // the fork server; default: $PYRO_WS
  pyroProfile: 7,                                 // the profile prepared on it
  viewport: { width: 390, height: 844 },
  deviceScaleFactor: 3,
});

test('starts signed in', async ({ page }) => {
  await expect(page.getByText('Welcome back')).toBeVisible();  // already there: no goto
});
```

- The test's connection is opened as `ws://…/?profile=<id>`, one per test, and closes with the context. A server that is not in fork mode, or an id it does not know, fails the test with that message.
- The `page` fixture is the profile's page, already at its URL (`page.url()` is the profile's) and in its state. With `context.newPage()` the first page to run a command takes it; further pages are new pages in the same browser context.
- **The test's options apply to the taken page**: `viewport`, `deviceScaleFactor`, `isMobile`, `hasTouch`, `colorScheme`, `reducedMotion`, `locale`, `userAgent`, `extraHTTPHeaders`, `geolocation`, `permissions`, `offline`, `javaScriptEnabled`, `storageState` cookies, and `addInitScript` scripts. The profile's document loaded before them, so they change what happens from now on (layout, media queries, later requests and documents), not what the profile's page already ran. `locale` and `userAgent` therefore reach new documents only.
- `page.route()` and `context.route()` work as on any page (the test's handlers answer the requests the page makes from then on). A `goto` is a real navigation (not a route change as with `boot`), and returns a `Response`.
- **What is shared with the profile and what is not.** The page is a copy-on-write fork: its DOM, JavaScript heap, `localStorage`, cookies and the browser context's other state start as the profile left them, and nothing a test does reaches the profile or another test. The browser context (`context`) is the fork's own, not a new one: `proxy`, `timezoneId` and `serviceWorkers: 'block'` cannot be applied to it and throw. Requests the app made while the profile booted (and the server-side effects of its set-up) happened once, before the test.
- `pyroProfile` takes the place of `boot` for those tests. Without it, nothing changes.

## Fork mode

Do **not** combine `boot` with `args: ['--fork']`: the Playwright layer holds one persistent connection per worker, so `--fork` serves every page fresh (`{ pooled: 0, fresh: 4 }`). Fork mode is designed for the native driver ([Connections and fork mode](/guide/fork-mode)).

## Next

- [Run the same suite on Chromium and Pyro](/recipes/playwright-side-by-side#time-both)
- [Performance](/guide/performance)
