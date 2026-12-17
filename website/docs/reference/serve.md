# serve options

`pyro serve` starts the CDP WebSocket server (`ws://HOST:PORT/`), giving each connection its own browser thread and JavaScriptCore engine (or forked process with [`--fork`](#fork)).

```sh
pyro serve [OPTIONS]
```

Options require space-separated values (`--port 9333`, not `--port=9333`); invalid flags exit `2`. Switches (`on`/`off`) also accept `1`/`0` and `true`/`false`. Environment variables set defaults (flags override; `--static` and `--prepare` append to env entries; invalid env values are ignored). See `pyro serve --help` and [Environment variables](/reference/env#serve).

## Summary {#summary}

| Option | Value | Default | Env |
| --- | --- | --- | --- |
| [`--host`](#host) | IP or `localhost` | `127.0.0.1` | — |
| [`--port`](#port) | integer (`0` = free port) | `9222` | — |
| [`--advertise-host`](#advertise-host) | host | bound address | — |
| [`--cdp-max-connections`](#cdp-max-connections) | integer (min `1`) | `16` | — |
| [`--cdp-max-message-size`](#cdp-max-message-size) | bytes | `67108864` (64 MiB) | — |
| [`--cdp-max-http-message-size`](#cdp-max-http-message-size) | bytes (capped at 16 KiB) | `1048576` | — |
| [`--log-level`](#log-level) | `debug` \| `info` \| `warn` \| `error` \| `fatal` | `info` | — |
| [`--experimental-features`](#compatibility) | `cors` (repeatable) | — | — |
| [`--load-resources`](#compatibility) | `stylesheet` \| `iframe` (repeatable) | — | — |
| [`--local-storage`](#local-storage) | JSON file | — | `PYRO_LOCAL_STORAGE` |
| [`--static`](#static) | `ORIGIN=DIR` (repeatable) | — | `PYRO_STATIC` (`;`-sep) |
| [`--static-fallback`](#static-fallback) | `spa` \| `network` | `spa` | — |
| [`--proxy`](#proxy) | HTTP URL or `direct://` | — | — |
| [`--proxy-bypass`](#proxy-bypass) | bypass list | — | — |
| [`--prepare`](#prepare) | absolute URL (repeatable) | — | `PYRO_PREPARE` (`;`-sep) |
| [`--prepare-refill`](#prepare-refill) | `quiet` \| `after-close` | `quiet` | `PYRO_PREPARE_REFILL` |
| [`--bytecode-cache`](#bytecode-cache) | directory (>0.0.33) | off | `PYRO_BYTECODE_CACHE` |
| [`--fork`](#fork) | flag | off | `PYRO_FORK=1` |
| [`--spare-engine`](#spare-engine) | `on` \| `off` | `on` w/ `--prepare`, else `off` | `PYRO_SPARE_ENGINE` |
| [`--engine-reuse`](#engine-reuse) | `on` \| `off` \| `thread` \| `always` (>0.0.33) | `always` | `PYRO_ENGINE_REUSE` |
| [`--render-prewarm`](#render-prewarm) | `on` \| `off` | `on` w/ `--prepare`, else `off` | `PYRO_RENDER_PREWARM` |
| [`--hyphen-digit-breaks`](#hyphen-digit-breaks) | `on` \| `off` | `off` | `PYRO_HYPHEN_DIGIT_BREAKS` |
| [`--parent-pid`](#parent-pid) | positive integer PID | — | `PYRO_PARENT_PID` |

## Network, limits, and logging {#network}

| Option | Behavior |
| --- | --- |
| <span id="host"></span>`--host <HOST>` | IPv4, IPv6, or `localhost` (`127.0.0.1`). Other hostnames fail. Use `0.0.0.0` with `--advertise-host` in containers. HTTP/WS requests require an IP or `localhost` `Host` header ([details](/reference/cdp#connecting)). |
| <span id="port"></span>`--port <INT>` | Listening TCP port. `0` binds an ephemeral port and logs it on stderr. |
| <span id="advertise-host"></span>`--advertise-host <HOST>` | Host written to `webSocketDebuggerUrl` in `GET /json/version` (keeps the bound port). |
| <span id="cdp-max-connections"></span>`--cdp-max-connections <INT>` | Max concurrent HTTP + WebSocket connections; excess wait in kernel backlog (`pyro e2e` sets `max(64, 4 × concurrency + 8)`). |
| <span id="cdp-max-message-size"></span>`--cdp-max-message-size <INT>` | Max incoming WS frame size (includes inline base64 baselines/uploads in `Pyro.run`). |
| <span id="cdp-max-http-message-size"></span>`--cdp-max-http-message-size <INT>` | HTTP request head limit, internally capped at 16 KiB (`413 request head too large`). |
| <span id="log-level"></span>`--log-level <LEVEL>` | `warn`+ suppresses startup lines (`listening`, `--local-storage`, `--static`, `--prepare`). Fatal errors always log to stderr. |

### Compatibility flags {#compatibility}

<span id="experimental-features"></span>`--experimental-features cors` and <span id="load-resources"></span>`--load-resources stylesheet|iframe` are accepted no-ops for Lightpanda compatibility; other values exit `2`.

## Static files and storage seeding {#seeding}

### `--local-storage` {#local-storage}

Preloads `localStorage` into every connection and `Target.createBrowserContext` (`PYRO_LOCAL_STORAGE`). Unreadable/invalid JSON exits `2`. Top-level keys are origins (or URLs); non-string values are JSON-stringified.

```json
{
  "http://localhost:5173": { "token": "abc", "settings": { "theme": "dark" } }
}
```

### `--static` and `--static-fallback` {#static}

<span id="static-fallback"></span>Serves GET/HEAD for `ORIGIN` from `DIR` (`index.html` for directories; `..` refused; invalid entry exits `2`; `PYRO_STATIC` `;`-separated).

```sh
pyro serve --static http://app.test=./dist --static-fallback spa
```

- Files are preloaded up to a memory budget at startup (new files fall back to disk).
- Runs after `Fetch`/Playwright/`mock` interception and before HTTP cache (responses are uncached).
- Non-matching files, non-GET/HEAD requests, and other origins hit the network as usual.
- Missing paths on GET/HEAD return `DIR/index.html` under `spa` (default), or pass through to the network under `network`.
- In `--fork` mode, static ES modules are precompiled once in the template (`PYRO_FORK_PRECOMPILE`, [guide](/e2e/static)).

## Proxy {#proxy-section}

| Option | Behavior |
| --- | --- |
| <span id="proxy"></span>`--proxy <URL>` | Forward HTTP proxy (`[http://][user:pass@]host[:port]` or `direct://`). Uses `CONNECT` for HTTPS and Basic `Proxy-Authorization`. SOCKS, `https://`, per-scheme lists, paths, and queries exit `2`. Overridden by per-context proxies. |
| <span id="proxy-bypass"></span>`--proxy-bypass <LIST>` | Requires `--proxy`. Chrome `--proxy-bypass-list` syntax (`,` or `;`, `*`, `<local>`). Loopback always bypasses unless `<-loopback>` is present. |

## Prepared pages and fork mode {#prepared-pages}

### `--prepare` and `--prepare-refill` {#prepare}

`--prepare <URL>` (`PYRO_PREPARE`, repeatable, absolute URLs else exit `2`) pre-boots one context+page per URL per connection (seeded with `--local-storage`) and defaults `--spare-engine` and `--render-prewarm` to `on`. Clients acquire pages via [`Pyro.acquirePreparedPage`](/reference/cdp-domain#acquirepreparedpage) and register runtime profiles via `Pyro.registerPreparedPage` (including `userAgent`, `proxyServer`, `proxyBypassList`).

<span id="prepare-refill"></span>`--prepare-refill <quiet|after-close>` (`PYRO_PREPARE_REFILL`): `quiet` (default) boots replacements once no page is open or after 15 ms idle (keeps 1 extra booted app); `after-close` waits until the acquired context closes.

### `--fork` {#fork}

Serves every connection from a copy-on-write `fork()` of a template process (`PYRO_FORK=1`; requires patched JavaScriptCore with `fork: true`, else exit `2`). Guides: [Fork mode](/guide/fork-mode), [One server, many workers](/e2e/shared-server).

- **Templates & isolation:** Root template boots `--prepare` URLs; each runtime `Pyro.registerPreparedPage` forks its own template (parallel since >0.0.49). Connections to `ws://HOST:PORT/?profile=<id>` fork that profile's snapshot (`?profile` omitted gets `--prepare` pages only); connection process exits on close.
- **`setup` & `base`:** `setup` (`Pyro.run` steps) runs once in the template; `base` derives from another profile's snapshot (inheriting its `userAgent` and proxy). Keeps `PYRO_FORK_SPARES` (default `2`) pre-forked spares; DFG/FTL JIT disabled in forks unless `JSC_useDFGJIT=true`.
- **Failure & status:** Failed template startup exits `1`. `Pyro.preparedProfileStatus` reports `booting` | `ready` | `failed`; failed profiles reject `acquirePreparedPage` (SDK throws [`ProfileSetupError`](/reference/sdk#profilesetuperror)). `--render-prewarm` is ignored.
- **Shared profiles:** `registerPreparedPage { name }` shares profiles across clients (identical definitions reuse; conflicting definitions fail while held). Manage holds with `adoptPreparedPage`, `unregisterPreparedPage`, and `preparedProfiles`.

## Engine, rendering, and lifetime {#warm-up}

### `--bytecode-cache` {#bytecode-cache}

> Newer than 0.0.33 (requires patched JavaScriptCore). Also accepted by [`pyro fetch`](/reference/cli#fetch).

Caches compiled script/module bytecode ≥ 4096 bytes in `<DIR>` (`PYRO_BYTECODE_CACHE`). Creates `<DIR>` at `0700` (must be user-owned, non-symlink, private, else exit `2`). Entries are build-specific and shared across fork templates/children; first write prunes entries unused for 14 days.

### Engine and render warm-up {#engine-warmup}

| Option | Behavior |
| --- | --- |
| <span id="spare-engine"></span>`--spare-engine <on\|off>` | Pre-creates 1 idle thread + JSC engine (~8 ms faster first command, ~5 MB RAM). Ignored in `--fork`. |
| <span id="engine-reuse"></span>`--engine-reuse <mode>` | (>0.0.33) Idle pool for 1 thread up to 10 s on disconnect (ignored in `--fork`; `PYRO_ENGINE_REUSE_LOG=1` logs): `always` (default: reuse thread + engine + code cache after proven clean pages), `on` (reuse only if no page opened), `thread` (keep thread, recreate engine), `off` (drop both). |
| <span id="render-prewarm"></span>`--render-prewarm <on\|off>` | Pre-scans system fonts and warms renderer at startup (~3 MB RAM). Ignored in `--fork`. |

### Rendering and process lifetime {#rendering}

| Option | Behavior |
| --- | --- |
| <span id="hyphen-digit-breaks"></span>`--hyphen-digit-breaks <on\|off>` | Default `off`. When `on`, breaks lines after hyphens before digits (`4b87-\|916e`, `10-\|20`) like Chrome (keeps `-120`, `A -5`); affects layout, screenshots, and PDFs. |
| <span id="parent-pid"></span>`--parent-pid <PID>` | Exits when `PID` dies (even `SIGKILL`) and cleans fork sockets (`Pyro.launch()` sets this). |
| <span id="signals"></span>Signals | Stop via `SIGTERM`/`SIGINT`; cleans fork sockets. `Pyro.launch()` uses a process group. |
| <span id="internal"></span>`--template <socket>` | Internal flag used by `--fork` templates; do not pass directly. |
