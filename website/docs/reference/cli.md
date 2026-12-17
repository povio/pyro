# CLI

The `pyro` binary (with `pyro-agent-browser` alias) ships in `@povio/pyro` and combines the native Rust browser binary with Node.js 22+/Bun (`mcp`, `profile`, `video`) and Bun-only (`run`, `e2e`) commands.

```sh
bunx pyro <command> [options]
# or installed locally:
./node_modules/.bin/pyro <command> [options]
```

| Command | Purpose | Runtime |
| --- | --- | --- |
| [`open`, `snapshot`, `click`, `fill`, `eval`, …](/scraping/agents) | `agent-browser`-compatible CLI backed by a per-session daemon | Native |
| [`version`](#version) | Print version and JavaScriptCore capabilities | Native |
| [`run-js`](#run-js) | Run standalone JS in `about:blank` until idle (formerly `eval`) | Native |
| [`serve`](#serve) | Start the CDP WebSocket server | Native |
| [`fetch`](#fetch) | Load a URL, run scripts, print DOM after `load` | Native |
| [`mcp`](#pyro-mcp) | Start an MCP server for AI agents | Node 22+ / Bun |
| [`profile`](#profile) | Manage stored auth identities (`login`, `list`, `show`, `delete`) | Node 22+ / Bun |
| [`video`](#video) | Render narrated walkthrough MP4s from JSON scripts | Node 22+ / Bun |
| [`run`](#run) | Playwright-compatible test runner (`@povio/pyro/wright`) | Bun |
| [`e2e`](#e2e) | Single-process runner for `@povio/pyro/e2e` specs | Bun |
| `help`, `--help`, `-h` | Print native and npm package usage summary | Native |

## Dispatch and binary resolution {#dispatch}

`dist/cli.js` runs `mcp`, `profile`, and `video` in-process (Node 22+ or Bun), runs `run` and `e2e` in Bun (re-launching via `bun` on `PATH`, or exiting `1` with `pyro <cmd>: needs Bun (https://bun.sh) on PATH`), and forwards all other commands and `SIGINT`/`SIGTERM`/`SIGHUP` directly to the native binary.

Native binary lookup order:
1. `$PYRO_BIN` ([env](/reference/env#pyro-bin)).
2. A `pyro` binary adjacent to the package directory (release archive layout).
3. Bundled `native/<platform>-<arch>/pyro` (`darwin-arm64`, `darwin-x64`, `linux-arm64`, `linux-x64`).

Unsupported platforms fail with `pyro: Pyro has no bundled browser for <platform>-<arch>. ...`; missing bundled binaries fail with `pyro: Missing bundled browser: <path>. ...` (exit `1`). See [Platforms and limits](/guide/platforms).

## Exit codes {#exit-codes}

| Code | Native commands | `run`, `e2e`, `mcp`, `profile` |
| --- | --- | --- |
| `0` | Success (including `help`) | All tests passed / success (`run` empty shard exits `0`) |
| `1` | Runtime error, uncaught JS error/rejection (`run-js`), failed navigation (`fetch`), bind/template start error (`serve`) | Any test/hook/load failure (`run`, `e2e`), no tests found, or failed `profile` action |
| `2` | Usage error, bad option, unreadable file, `--fork` on non-fork build | Usage error (`pyro <cmd>: ...`) |
| `124` | `--timeout-ms` exceeded (`run-js`, `fetch`) | — |
| `128+sig` | Forwarded signal | `e2e` interrupted by signal (`130` for `SIGINT`) |

## version {#version}

```sh
pyro version      # or: pyro --version
```

```text
pyro X.Y.Z
engine: JavaScriptCore; capabilities: Capabilities { weak_refs: true, modules: true, import_maps: true, typed_modules: true, unhandled_rejections: true, termination: true, hidden_properties: true, proxy_targets: true, object_global_context: true, fork: true, global_constants: true }
```

`fork: true` indicates [`serve --fork`](/reference/serve#fork) support (`pyro e2e` checks this before adding `--fork`).

## run-js {#run-js}

Runs standalone JS in a fresh `about:blank` page (opaque origin; cross-origin `fetch()`/XHR/`import()` require CORS; network on since >0.0.33) until no task, timer, or request remains. Use `pyro eval <expr>` for persistent browser sessions.

```sh
pyro run-js [--timeout-ms N] (-e CODE | FILE | -)
```

| Option | Default | Description |
| --- | --- | --- |
| `--timeout-ms N` | `30000` | Overall watchdog deadline in ms (terminates loops; exits `124`). |
| `-e CODE` | — | Inline JS source (reported as `eval.js`). |
| `FILE` | — | Read source from file path (if multiple sources given, last wins; unknown flags are treated as file paths). |
| `-` | — | Read source from stdin (reported as `stdin.js`). |

`console.log`/`info`/`debug` write to stdout; `console.error`/`warn`/`assert`, uncaught exceptions, and unhandled rejections write to stderr and set exit code `1` (execution still runs until idle).

```sh
pyro run-js -e 'console.log(1 + 1, { a: 1 }); setTimeout(() => console.log("later"), 10)'
echo 'console.log(navigator.userAgent)' | pyro run-js -
```

## serve {#serve}

Starts the CDP WebSocket server (`ws://127.0.0.1:9222/`, with `GET /json/version` and `GET /json/list`) until killed or `--parent-pid` exits. See [serve options](/reference/serve) for all flags and `pyro serve --help`.

```sh
pyro serve --port 9222
pyro serve --fork --static http://app.test=./dist --prepare http://app.test/
```

Logs `pyro: CDP server listening on ws://127.0.0.1:9222/` (plus `(fork mode)` when `--fork` is active) to stderr unless `--log-level` is above `info`.

## fetch {#fetch}

Loads `URL` with network and scripts enabled, waits for `load`, and prints the serialized DOM to stdout ([guide](/scraping/fetch)). Has no `--help`.

```sh
pyro fetch [--dump html|none] [--wait-ms N] [--timeout-ms N] [--bytecode-cache DIR] URL
```

| Option | Default | Description |
| --- | --- | --- |
| `URL` | required | `http:`, `https:`, `data:`, or `file:` URL. Failed navigation prints `pyro: <url>: <error>` and exits `1`. |
| `--dump html\|none` | `html` | `html`: print doctype + root `outerHTML`; `none`: exit code only. |
| `--wait-ms N` | `0` | Wait after `load` until idle (no tasks, timers, or in-flight requests) or `N` ms (bounded by `--timeout-ms`). |
| `--timeout-ms N` | `30000` | Overall deadline in ms (exits `124` if exceeded). |
| `--bytecode-cache DIR` | `$PYRO_BYTECODE_CACHE`, else off | Persist compiled script/module bytecode in `DIR` across runs (newer than 0.0.33; see [`serve --bytecode-cache`](/reference/serve#bytecode-cache)). |

Exits `0` immediately if stdout closes early (`pyro fetch URL | head -1`).

## mcp {#pyro-mcp}

Starts an MCP server (Node 22+ or Bun; newer than 0.0.33) over stdio or Streamable HTTP (`--port`), launching a browser unless `--ws` is passed. See [AI agents](/scraping/agents) or `pyro mcp --help`.

```sh
pyro mcp --port 8931 --profile work --allowed-origins https://app.example.com
```

## profile {#profile}

Manages stored `storageState` sessions and identity files for `pyro mcp --profile` (Node 22+ or Bun; newer than 0.0.33; [guide](/scraping/agents#stored-identities)). Accepts `--name=value`.

```sh
pyro profile login <name> --url <url> [options]
pyro profile list [--json]
pyro profile show <name> [--json]
pyro profile delete <name> [--all]
```

| Subcommand / Option | Default | Description |
| --- | --- | --- |
| `login <name> --url <url>` | — | Reads sign-in link (no echo/stdin), opens in headless context, verifies in fresh context, writes `<dir>/<name>.json` (`0600`). |
| `list` / `show <name>` | — | Show stored identities, origins, cookie counts, and expiries without secrets. |
| `delete <name> [--all]` | — | Delete saved session; `--all` also deletes `<name>.identity.json`. |
| `--profile-dir <dir>` | `~/.pyro/profiles` | Directory storing session and identity files. |
| `--json` | off | Output JSON for `list` and `show` (secrets omitted). |
| `--url <url>` | required (`login`) | App start URL opened post-login to save `localStorage` and validate session. |
| `--identity <file>` | `<name>.identity.json` | Identity JSON (`userAgent`, `proxy`, `locale`, `timezoneId`, `viewport`, `deviceScaleFactor`, …); saved into profile dir. |
| `--wait-for-url <pattern>` | — | `login`: finish when URL matches glob or `/regex/`. |
| `--wait-for-selector <css>` | — | `login`: finish when selector appears (without either wait option, waits for navigation off link + network idle). |
| `--timeout <ms>` | `60000` | `login` timeout in ms. |
| `--ws <url>` | launch browser | `login`: connect to an existing `pyro serve`. |

## run {#run}

Playwright-compatible test runner for `@povio/pyro/wright` suites using `bun test` workers (requires Bun; [guide](/playwright/runner)). Accepts `--name=value` and regex `test-filter` path args.

```sh
pyro run -j 8 --project chromium login
pyro run --shard 2/4
```

| Option | Default | Description |
| --- | --- | --- |
| `-c`, `--config <file>` | `$PYRO_CONFIG`, `$PLAYWRIGHT_CONFIG`, `pyro.config.*`, `playwright.config.*` | Config file path (sets `PYRO_CONFIG`). |
| `--project <name>` | all | Run matching project(s) (case-insensitive, `*` glob, repeatable) and their `dependencies`. |
| `--no-deps` | off | Skip project dependencies. |
| `-j`, `--workers <n\|n%>` | config or 50% CPUs | Worker count or CPU percentage. |
| `-g`, `--grep <regex>` | — | Run tests whose title path matches regex. |
| `--grep-invert <regex>` | — | Skip tests whose title path matches regex. |
| `--retries <n>` | config | Override retry count (`PYRO_RETRIES`). |
| `--timeout <ms>` | `30000` / config | Override test timeout (`PYRO_TIMEOUT`). |
| `-u`, `--update-snapshots [mode]` | `changed` when set | Rewrite snapshots (`changed` \| `all` \| `missing` \| `none`; sets `PYRO_UPDATE_SNAPSHOTS`). |
| `--fully-parallel` | config | Run tests in each file in parallel across workers. |
| `--shard <i/n>` | config | Run shard `i` of `n` (dependencies run in full per needing shard; empty shard exits `0`). |
| `-x`, `--max-failures <n>` | — | Stop after `1` (`-x`) or `n` failures (`SIGTERM` workers). |
| `--reporter <name>` | `list` | Console reporter: `list` \| `line` \| `dot`. |
| `--list` | off | List tests without launching browsers, webServers, or `globalSetup`. |
| `-q`, `--quiet` | off | Suppress test stdout/stderr. |
| `--headed`, `--debug`, `--ui` | — | Accepted no-ops (prints `has no effect (pyro is headless)`). |

Uses `$PYRO_WS` if set, otherwise launches one browser per worker. Worker output is prefixed `[wN]` (`NO_COLOR` disables ANSI colors). No matching tests prints `pyro run: no tests found` and exits `1`.

## e2e {#e2e}

Single-process runner for `@povio/pyro/e2e` specs sharing one concurrency queue and one fork-mode browser (requires Bun; [guide](/e2e/runner)). Accepts `--name=value`; without paths, runs `*.{test,spec}.*` (and `_{test,spec}.*`) skipping `node_modules` and dotdirs.

```sh
pyro e2e e2e/positions -t 'closes'
pyro e2e --shard 2/4 --timings e2e/timings.json --junit reports/e2e.xml
```

| Option | Default | Description |
| --- | --- | --- |
| `-j`, `--concurrency <n>` | CPU count | Concurrent tests across all files (≥ 1). |
| `--max-concurrency <n>` | unlimited | Max concurrent tests per file (≥ 1). |
| `--timeout <ms>` | `30000` | Default test/hook timeout in ms. |
| `-t`, `--test-name-pattern <re>` | — | Filter tests by full name (`describe` + `test`) regex. |
| `--only` | off | Run only tests/describes marked `.only`. |
| `--shard <i>/<n>` | — | Run shard `i` of `n` (`1 ≤ i ≤ n`), balanced using `--timings`. |
| `--timings <file>` | — | JSON file (`{"version":1,"files":{"<path>":ms}}`); starts longest files first. |
| `--update-timings` | off | Write run durations to `--timings` (skipped with `-t`, `--only`, or aborted runs). |
| `--setup <module>` | — | Module exporting `setup()`, `browser()`, `teardown()`. See [`Setup`](/reference/sdk#e2e-setup). |
| `--preload <module>` | — | Load global hooks before specs (repeatable). |
| `--browser-arg <arg>` | — | Extra `pyro serve` arg (repeatable, e.g. `--browser-arg=--static`). |
| `--reporter junit` | `console` | Also emit JUnit XML (requires `--reporter-outfile`). |
| `--reporter-outfile <file>` | — | JUnit XML output path. |
| `--junit <file>` | — | Shorthand for `--reporter junit --reporter-outfile <file>`. |
| `-u`, `--update-snapshots` | off | Write screenshot baselines (`PYRO_UPDATE_SNAPSHOTS=1`). |
| `--bail [n]` | `1` when set | Stop after `n` failures. |

Launches `pyro serve --fork --cdp-max-connections <max(64, 4 * concurrency + 8)>` (unless `fork: false`, or `--cdp-max-connections` is overridden) plus `setup.browser().args` and `--browser-arg`. Sets `NODE_ENV=test` if unset.

## video {#video}

Renders narrated, sentence-captioned FHD/QHD/4K walkthrough MP4s from a JSON script or directory ([guide](/video/overview), [script schema & flags](/video/script)).

```sh
pyro video docs/videos/checkout/script.json --tts edge --workers 4
```
