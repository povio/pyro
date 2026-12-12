# Booting pages ahead

Most of an E2E test's time often goes into booting the app: downloading and parsing its JavaScript, running its startup code and its first requests. With `use.pyro.boot`, the browser keeps pages that have already loaded your app, and a test's first `goto` becomes a route change inside one of them. The test code does not change.

## Configure it

```ts
// playwright.config.ts
import { defineConfig } from '@povio/pyro/wright';

export default defineConfig({
  use: {
    baseURL: 'http://localhost:3000',
    pyro: {
      boot: [{ url: '/platform', routes: '/platform/**' }],
    },
  },
});
```

```ts
// unchanged test
test('opens a position', async ({ page }) => {
  await page.goto('/platform/positions/42');   // a route change in a booted app
  await expect(page.getByRole('heading', { name: 'Position 42' })).toBeVisible();
});
```

Each `boot` entry is a `BootSpec`:

| Field | Meaning |
| --- | --- |
| `url` | The page to boot, resolved against `baseURL`. |
| `routes` | A glob, RegExp or predicate, or a list of them. A first `goto` to a matching URL on the same origin as `url` takes a booted page. Optional: without it, only a `goto` to `url` itself does. |
| `pool` | How many booted pages to keep ready. Default 2. |

`boot` can be set per file with `test.use({ pyro: { boot: [...] } })`, since `pyro` is a worker option. Each distinct `pyro` value gets its own browser in the worker.

## When goto becomes a route change

A page has no browser target until its first command. That first command decides what the page gets. A page takes a booted page when all of these hold:

1. It is the **first page of its context** to get a target. Later pages of the same context, and popups, are fresh.
2. Its **first call is `page.goto(url)`**. Any other first call that talks to the page (`evaluate`, `setContent`, `setViewportSize`, a locator action) gives a fresh page. Calls that only register state, such as `page.route()`, `page.on()`, `waitForResponse()` and `addInitScript()`, do not count as the first call.
3. The target URL **equals a spec's `url`, or matches its `routes` on the same origin**.
4. The context has **no cookies** (from `storageState` or `addCookies`), **no `extraHTTPHeaders`**, **no `userAgent`**, **no media emulation** beyond the defaults (`colorScheme` other than `light`, `reducedMotion` other than `no-preference`), and **no option that changes how a page loads**: `proxy`, `locale`, `timezoneId`, `geolocation`, `permissions`, `httpCredentials`, `isMobile`, `hasTouch`, `screen`, a `deviceScaleFactor` other than 1, `offline`, `javaScriptEnabled: false`, `ignoreHTTPSErrors`, `bypassCSP`, `serviceWorkers: 'block'` or `acceptDownloads: false`.

Then:

- The booted page has already loaded `url` with the context's init scripts (`context.addInitScript`, `page.addInitScript` called before `goto`, and the `localStorage` part of `storageState`) and the context's viewport.
- If the target is `url` itself, nothing else happens. Otherwise the browser changes the route in place: `history.pushState` to the target, then a `popstate` event, then it waits for the page to settle. Your router renders the target route without booting the app again.
- `waitUntil: 'networkidle'` also waits for network idle.
- **`goto` returns `null`**, not a `Response`. Code that checks `(await page.goto(url))!.ok()` fails on booted pages.

If no booted page can be taken (the browser refuses), the page falls back to a fresh one.

::: warning A signed-in storageState with cookies gets no booted pages
The usual Playwright sign-in, a setup step that saves `storageState` with a session cookie, puts cookies in every context, which rule 4 excludes. With `boot` set on such a suite, `browser._stats` read `{ pooled: 0, fresh: 2 }` after two tests. Booted pages help when the signed-in state lives in `localStorage` only, or for tests that start signed out.
:::

::: warning device descriptors set userAgent
`...devices['Desktop Chrome']` sets `userAgent`, which rule 4 excludes, and the mobile descriptors set `isMobile`, `hasTouch` and `deviceScaleFactor` too. A project that spreads a device descriptor gets no booted pages. Set `viewport` directly instead.
:::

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

## Profiles

The browser keeps one pool per combination of boot URL, init scripts, viewport and pool size. The first context with a new combination registers it, and the browser boots its pages; later contexts with the same combination take from the pool, and the browser boots replacements.

Init scripts must therefore be **the same in every test** to share a pool. A script that embeds a per-test value (a freshly created token, a timestamp) makes a new pool for each test, so each test waits for its own boot and gains nothing. Put per-test data in the requests your routes make after the route change, or seed it on the server.

`page.clock.install()` before `goto` also adds init scripts that record the current time, so a test that installs the clock first gets a pool of its own.

## What it is good for

The booted app ran its startup code **before the test seeded anything**. That suits routes that fetch their data when they mount: the route change triggers those requests after your test's setup.

It does not suit:

- Apps that load per-user data once at startup (a "current user" request at boot). The booted app has whatever it loaded before the test ran. Use a signed-in state that is the same for every test (fixed `storageState` local storage), or skip booting for those tests.
- Apps without client-side routing for the target. `pushState` + `popstate` must make the router render the target.
- Tests that assert on the boot itself (first paint, loading screens).

To see whether pages came from the pool, read `browser._stats` (internal, may change): `{ pooled, fresh }`, counted for the worker's browser.

```ts
test.afterEach(async ({ browser }) => {
  console.log((browser as any)._stats); // { pooled: 4, fresh: 0 } after the fourth test
});
```

Read it in `afterEach` or in a test. In `afterAll` the `browser` fixture is a different browser and shows `{ pooled: 0, fresh: 0 }`.

## Fork mode

Pyro's fork mode (`pyro serve --fork`) serves each connection from a fork of a process that booted the profiles once. The Playwright layer opens one connection per worker and keeps it, so it does not get a fork per test.

Measured with version 0.0.33 and again on the current code: with `use: { pyro: { args: ['--fork'], boot: [...] } }`, every page was fresh (`{ pooled: 0, fresh: 4 }` for four tests that took booted pages without `--fork`). Do not combine `boot` with `--fork`.

Fork mode pays off with the native API, where each test opens its own connection: see [Connections and fork mode](/guide/fork-mode) and [Fork mode in tests](/e2e/fork). Pre-booted pages there are called profiles; see [Profiles and pre-booted pages](/guide/profiles).

## Next

- Check whether booting pays off on your suite: time it with and without `boot`, as in [Run the same suite on Chromium and Pyro](/recipes/playwright-side-by-side#time-both).
- More levers and how to measure: [Performance](/guide/performance).
