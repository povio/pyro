# serve options

`pyro serve` starts the CDP WebSocket server (`ws://HOST:PORT/`), giving each connection its own browser thread and JavaScriptCore engine (or forked process with [`--fork`](#fork)).

```sh
pyro serve [OPTIONS]
```

Options require space-separated values (`--port 9333`, not `--port=9333`); invalid flags exit `2`. Switches (`on`/`off`) also accept `1`/`0` and `true`/`false`. Environment variables set defaults (flags override; `--static` and `--prepare` append to env entries; invalid env values are ignored). See `pyro serve --help` and [Environment variables](/reference/env#serve).

## Summary {#summary}

```sh
pyro serve [options]
  --host <HOST>                     bind IP or localhost (default 127.0.0.1)
  --port <INT>                      listening port; 0 = ephemeral (default 9222)
  --advertise-host <HOST>           host in /json/version webSocketDebuggerUrl
  --cdp-max-connections <INT>       max concurrent connections, >= 1 (default 16)
  --cdp-max-message-size <INT>      max incoming WS frame bytes (default 64 MiB)
  --cdp-max-http-message-size <INT> HTTP head limit bytes, cap 16 KiB (default 1 MiB)
  --log-level <LEVEL>               debug | info (default) | warn | error | fatal
  --experimental-features cors      accepted no-op (repeatable)
  --load-resources <TYPE>           stylesheet | iframe no-op (repeatable)
  --local-storage <FILE>            seed localStorage JSON (PYRO_LOCAL_STORAGE)
  --static <ORIGIN=DIR>             serve static dir (repeatable; PYRO_STATIC)
  --static-fallback <MODE>          spa (default) | network
  --proxy <URL>                     HTTP proxy URL or direct://
  --proxy-bypass <LIST>             Chrome proxy bypass list
  --prepare <URL>                   pre-boot URL per connection (repeatable; PYRO_PREPARE)
  --prepare-refill <MODE>           quiet (default) | after-close (PYRO_PREPARE_REFILL)
  --bytecode-cache <DIR>            cache compiled bytecode (>0.0.33; PYRO_BYTECODE_CACHE)
  --fork                            copy-on-write fork mode (PYRO_FORK=1)
  --spare-engine <on|off>           pre-create idle JSC engine (PYRO_SPARE_ENGINE)
  --engine-reuse <MODE>             always | on | thread | off (>0.0.33; PYRO_ENGINE_REUSE)
  --render-prewarm <on|off>         pre-scan fonts & warm renderer (PYRO_RENDER_PREWARM)
  --hyphen-digit-breaks <on|off>    break lines after hyphens before digits (default off)
  --parent-pid <PID>                exit when PID dies (PYRO_PARENT_PID)
```

## Network, limits, and logging {#network}

| Flag | Default | Description |
| --- | --- | --- |
| <span id="host"></span>`--host <HOST>` | `127.0.0.1` | IPv4, IPv6, or `localhost` (`0.0.0.0` + `--advertise-host` in containers). |
| <span id="port"></span>`--port <INT>` | `9222` | Listening TCP port (`0` picks ephemeral port and logs to stderr). |
| <span id="advertise-host"></span>`--advertise-host <HOST>` | bound addr | Host written to `webSocketDebuggerUrl` in `GET /json/version`. |
| <span id="cdp-max-connections"></span>`--cdp-max-connections <INT>` | `16` | Max concurrent HTTP + WS connections (min `1`; excess queues in backlog). |
| <span id="cdp-max-message-size"></span>`--cdp-max-message-size <INT>` | `67108864` | Max incoming WS frame size in bytes (64 MiB; covers inline `Pyro.run` data). |
| <span id="cdp-max-http-message-size"></span>`--cdp-max-http-message-size <INT>` | `1048576` | HTTP request head limit in bytes (capped at 16 KiB; else `413`). |
| <span id="log-level"></span>`--log-level <LEVEL>` | `info` | `debug` \| `info` \| `warn` \| `error` \| `fatal` (`warn`+ hides startup lines). |

HTTP and WebSocket requests require an IP or `localhost` `Host` header ([details](/reference/cdp#connecting)). `pyro e2e` sets `--cdp-max-connections max(64, 4 * concurrency + 8)`.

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

| Flag | Default | Description |
| --- | --- | --- |
| <span id="proxy"></span>`--proxy <URL>` | — | Forward HTTP proxy (`[http://][user:pass@]host[:port]` or `direct://`). |
| <span id="proxy-bypass"></span>`--proxy-bypass <LIST>` | — | Requires `--proxy`; Chrome `--proxy-bypass-list` syntax (`,`/`;`, `*`, `<local>`). |

- `--proxy` uses `CONNECT` for HTTPS and Basic `Proxy-Authorization` (SOCKS, `https://`, per-scheme lists, paths, and queries exit `2`; overridden by per-context proxies).
- Loopback always bypasses unless `<-loopback>` is present in `--proxy-bypass`.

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

| Flag | Default | Description |
| --- | --- | --- |
| <span id="spare-engine"></span>`--spare-engine <on\|off>` | `on` w/ `--prepare`, else `off` | Pre-create 1 idle thread + JSC engine (~8 ms faster, ~5 MB RAM). |
| <span id="engine-reuse"></span>`--engine-reuse <mode>` | `always` | (>0.0.33) Idle pool 1 thread up to 10 s: `always`, `on`, `thread`, or `off`. |
| <span id="render-prewarm"></span>`--render-prewarm <on\|off>` | `on` w/ `--prepare`, else `off` | Pre-scan system fonts and warm renderer at startup (~3 MB RAM). |

- **`--engine-reuse` modes** (ignored in `--fork`; `PYRO_ENGINE_REUSE_LOG=1` logs): `always` reuses thread, engine, and code cache after proven clean pages; `on` reuses only if no page opened; `thread` keeps thread and recreates engine; `off` drops both. All three warm-up flags are ignored in `--fork`.

### Rendering and process lifetime {#rendering}

| Flag | Default | Description |
| --- | --- | --- |
| <span id="hyphen-digit-breaks"></span>`--hyphen-digit-breaks <on\|off>` | `off` | Allow line breaks after hyphens before digits (`4b87-\|916e`, `10-\|20`). |
| <span id="parent-pid"></span>`--parent-pid <PID>` | — | Exit when `PID` dies (even `SIGKILL`) and clean fork sockets. |
| <span id="signals"></span>`SIGTERM` / `SIGINT` | — | Stop server cleanly and clean fork sockets. |
| <span id="internal"></span>`--template <socket>` | — | Internal flag used by `--fork` templates; do not pass directly. |

- `--hyphen-digit-breaks on` keeps `-120` and `A -5` unbroken; affects layout, screenshots, and PDFs. `Pyro.launch()` sets `--parent-pid` and runs in a process group.
