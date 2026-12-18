# Profiles and page pools

A profile pre-boots named, authenticated pages (`url`, `localStorage`, `viewport`, `setup`) before tests ask for them, so `pyro.page({ as })` returns an already-loaded app. See [Fork mode in tests](/e2e/fork) for fork-only options and [Profiles and pre-booted pages](/guide/profiles) for architecture.

```ts
await pyro.profile('employee', {
  url: `${APP}/platform`,
  localStorage: { accessToken: tokens.access, refreshToken: tokens.refresh },
  viewport: { width: 1440, height: 900 },
  pool: 4,
});

await using page = await pyro.page({ as: 'employee', route: `/positions/${id}` });
```

## `pyro.profile(name, options)`

Registers the profile and starts booting its pages (redeclaring the same name replaces it). Resolves immediately on registration, or after `setup` finishes in fork mode (throwing `ProfileSetupError` on failure; see [Setup steps](/e2e/fork#setup-steps)).

| Option | Default | Description |
| --- | --- | --- |
| `url` | required | Initial URL (`string`) where pages boot and wait |
| `localStorage` | — | `Record<string, string>` written before scripts run (reloads included) |
| `initScripts` | — | `string[]` injected in every document after `localStorage` |
| `viewport` | `1920×1080` | `{ width, height }` in CSS px (DSF 1) |
| `pool` | `2` | Pre-booted pages per connection (`1`–`8`; ignored in fork mode) |
| `prepare` | `true` | `false` disables pre-booting; each `pyro.page()` boots fresh |
| `setup` | — | `StepLike[]` run once on template before forks (`--fork` only) |
| `base` | — | Base profile name to fork from (`--fork` only) |
| `userAgent` | Pyro's own | `User-Agent` header and `navigator.userAgent` (newer than 0.0.33) |
| `proxyServer` | `--proxy` | Per-profile HTTP proxy URL (newer than 0.0.33) |
| `proxyBypassList` | `--proxy` | Per-profile proxy bypass list (newer than 0.0.33) |
| `locale` | system | `navigator.language(s)`, `Accept-Language`, `Intl` (newer than 0.0.39) |
| `timezoneId` | system | VM timezone across profiles (newer than 0.0.39) |

Serialize `localStorage` objects to strings yourself. `base` inherits `userAgent`, proxy, `locale`, and `timezoneId`. `proxyServer` accepts `http://[user:pass@]host:port` or `direct://`. `timezoneId` must match across all profiles on the server in fork mode (or per connection otherwise).

Validation errors: `setup`/`base` without `--fork` → `Pyro.registerPreparedPage: setup and base need serve --fork`; invalid `pool` → `pool must be between 1 and 8`; `proxyBypassList` without `proxyServer` → `proxyBypassList needs proxyServer`; mismatched `timezoneId` → `timezoneId X: another profile of this server has Y`. For cookie auth, use fork-mode `setup` or server-wide [`--local-storage`](/e2e/static#request-resolution-options).

## `pyro.page(options)`

| Option | Description |
| --- | --- |
| `as` | Profile name (omitting returns a blank `about:blank` page in a new context) |
| `route` | Same-document `pushState` + `popstate` at step 0 (no reboot; use for mount fetches) |
| `url` | Full `goto` navigation at step 0 (use when data loads only at boot) |
| `initScripts` | Per-page scripts; forces a fresh boot instead of taking a pooled page |

A failure in `route`/`url` is reported as `opening the page (...)`. Taking a still-booting pooled page prepends `loaded()` automatically. `pyro.stats` tracks `{ prepared, preparedBooting, fresh }`.

## Pools, connections & memory

- **Refills:** Each connection keeps `pool` pages per profile and refills when idle (no open page, or 15 ms idle). Always close pages (`await using`), or an open page blocks refilling.
- **Memory:** A pool of `N` holds `N` waiting pages + active pages per connection × profile. Cap waiting pages to `pool` total with `args: ['--prepare-refill', 'after-close']`, or use [`--fork`](/e2e/fork).

### Connections

```ts
const pyro = await Pyro.launch({ connections: 4 });
```

Each connection runs on its own browser thread with its own pools (`pyro.page()` picks the connection with fewest open pages). Ignored in fork mode, where every page gets its own forked process and connection.

### `warm()` and `releaseProfile()`

- `await pyro.warm('employee', timeoutMs = 5000)`: Waits until all pools (or the fork template) finish booting; throws `no booted page for <name> after <ms> ms` on timeout.
- `await pyro.releaseProfile(name)`: Retires waiting pages/templates (or drops this client's hold in [shared-server mode](/e2e/shared-server)).
