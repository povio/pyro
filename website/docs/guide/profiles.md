# Profiles and pre-booted pages

A **profile** keeps signed-in pages of your app booted ahead in the background so tests skip app startup and run immediately.

```ts
const pyro = await Pyro.launch();
await pyro.profile('employee', {
  url: 'http://localhost:3000/platform',
  localStorage: { token: process.env.TOKEN! },
  initScripts: ['window.__E2E__ = true'],
  viewport: { width: 1440, height: 900 },
  pool: 2,
});
await using page = await pyro.page({ as: 'employee', route: '/positions/42' });
```

## Profile options (`pyro.profile`)

| Field | Description |
| --- | --- |
| `url` | Boot URL where prepared pages wait. |
| `localStorage` | Seeded as the first init script across every document loaded. |
| `initScripts` | Scripts run before page scripts in every document and popup. |
| `viewport` | `{ width, height }`. |
| `pool` | Warm pages kept per connection (`1`–`8`, default `2`). |
| `prepare` | Set `false` to boot on demand instead of ahead of time. |
| `setup` / `base` | Pre-snapshot steps / parent profile ([Fork mode](/guide/fork-mode#setup-and-snapshots)). |
| `userAgent` | Overrides `User-Agent` header and `navigator.userAgent` (`> 0.0.33`). |
| `proxyServer` / `proxyBypassList` | Per-profile proxy (`http://[user:pass@]host:port` or `direct://`) and bypass list (`> 0.0.33`). |

Server CLI / CDP equivalents:
- **Server flag:** `pyro serve --prepare <url> --local-storage auth.json` (repeatable; env `PYRO_PREPARE`, `;`-separated) + `Pyro.acquirePreparedPage {url}`.
- **Raw CDP:** `Pyro.registerPreparedPage`, `Pyro.preparedPages`, `Pyro.unregisterPreparedPage` ([Pyro CDP domain](/reference/cdp-domain)).
- **Playwright module:** `use: { pyro: { boot: [...] } }` ([Booting pages ahead](/playwright/boot-pools)).

## `route` vs `url` and refill policies

| `pyro.page(...)` option | First step | Behavior |
| --- | --- | --- |
| `route: '/positions/42'` | `route` | Same-document `pushState` + `popstate` (settled); app does not reboot. |
| `url: 'http://…/positions/42'` | `goto` | Full navigation (reboots app; keeps only context setup). |
| neither | — | Uses the booted page at its profile `url`. |

::: warning Boot-time data vs test seeding
Booted pages ran startup requests before your test seeded data — use `route` when views fetch on mount, or `url`/reload when startup data depends on test state. Passing `initScripts` to `pyro.page()` bypasses the pool and boots a fresh page.
:::

When a test takes a page, the server boots a replacement according to `--prepare-refill` (`PYRO_PREPARE_REFILL`, or `refillAfterClose: true` in `Pyro.registerPreparedPage`):

| Refill policy | Replacement boots | Pages in memory per profile & connection |
| --- | --- | --- |
| `quiet` (default) | When no page is open, or after 15 ms idle | `pool + 1` |
| `after-close` | After the taken page's context closes | At most `pool` |

Spread load across browser threads with `Pyro.connect(ws, { connections: 4 })`. Monitor `pyro.stats` (`prepared`, `preparedBooting`, `fresh`) — rising `fresh` counts mean `pool` or `connections` is too low.

## Memory

A pool of `N` on `C` connections with `P` profiles holds up to `C × P × (N + 1)` app copies under `quiet`. To reduce RAM: lower `pool`, set `--prepare-refill after-close`, reduce per-connection profiles, or use [fork mode](/guide/fork-mode) for copy-on-write sharing.

Closed pages immediately return memory (`PYRO_RELEASE_ON_CLOSE=0` disables; README 20-test benchmark on a 2 MB app plateaued at 275 MB vs 323 MB). Always close pages (e.g., `await using page`) so pools refill; call `pyro.releaseProfile(name)` to drop unused profiles.
