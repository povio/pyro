# Environment variables

All environment variables read by the `pyro` binary, SDK, and test runners. Releases ≤ 0.0.33 (`@povio/lightning-panda`) used `LIGHTNINGPANDA_*` and `LP_*` names ([rename table](/reference/versions#renamed-from-lightningpanda)).

```sh
PYRO_BIN=$HOME/src/pyro/target/release/pyro bun test
```

## SDK, CLI, and runners {#sdk}

| Variable | Read by | Default | Effect |
| --- | --- | --- | --- |
| <span id="pyro-bin"></span>`PYRO_BIN` | CLI, SDK, runners | bundled binary | Override native `pyro` binary path (`bin` option wins in `Pyro.launch()`). |
| <span id="pyro-ws"></span>`PYRO_WS` | Playwright drop-in, `pyro run` | launch per worker | WebSocket endpoint of a running `pyro serve` (unless `pyro.wsEndpoint` is set). |
| <span id="pyro-config"></span>`PYRO_CONFIG` | Playwright drop-in, `pyro run` | `PLAYWRIGHT_CONFIG`, else `pyro.config.*` / `playwright.config.*` | Config file path (set by `pyro run -c`). |
| <span id="pyro-project"></span>`PYRO_PROJECT` | Playwright drop-in | first / matching project | Config project name (unknown throws). |
| <span id="pyro-retries"></span>`PYRO_RETRIES` | Playwright drop-in | config | Override test retry count (`pyro run --retries`). |
| <span id="pyro-timeout"></span>`PYRO_TIMEOUT` | Playwright drop-in | config | Override test timeout in ms (`pyro run --timeout`). |
| <span id="pyro-update-snapshots"></span>`PYRO_UPDATE_SNAPSHOTS` | SDK, Wright, `pyro e2e` | unset | Write baselines instead of comparing. SDK `updateMode()`: `1`, `true`, `all`, `changed` (or `-u`/`--update-snapshots`); Wright: `all`, `changed`, `missing`, `none`; `pyro e2e -u` sets `1`. |
| <span id="no-color"></span>`NO_COLOR` | `pyro run`, `pyro e2e` | unset | Any value disables ANSI colors in console output. |
| <span id="node-env"></span>`NODE_ENV` | `pyro e2e` | `test` | Set to `test` by `pyro e2e` if unset. |
| <span id="pyro-concurrent"></span>`PYRO_CONCURRENT` | Playwright drop-in | unset | *Experimental.* `1` runs `mode: 'parallel'` describe tests concurrently in one worker. |
| <span id="pyro-ffmpeg"></span>`PYRO_FFMPEG` | Playwright drop-in | `ffmpeg` on `PATH` / Playwright's | Path to `ffmpeg` for `recordVideo` ([video](/playwright/runner#video)). |

<span id="runner-internal"></span>**Internal runner variables** (set by `pyro run` for `bun test` workers, not inherited by nested runs; do not set): `PYRO_WORKER`, `PYRO_PLAN`, `PYRO_WORKER_INDEX`, `PYRO_WORKER_ID`, `PYRO_RESULTS`, `PYRO_RUN_WORKERS`, `PYRO_SHARD`, `PYRO_GREP`, `PYRO_GREP_INVERT`, `PYRO_LIST`.

## serve {#serve}

Flags always override these defaults (`--static` and `--prepare` append to them); invalid env values are ignored. Switches accept `on`/`off`, `1`/`0`, or `true`/`false`. See [serve options](/reference/serve).

| Variable | Default | Effect |
| --- | --- | --- |
| <span id="pyro-local-storage"></span>`PYRO_LOCAL_STORAGE` | unset | JSON file for `--local-storage`. |
| <span id="pyro-static"></span>`PYRO_STATIC` | unset | `;`-separated `ORIGIN=DIR` entries for `--static` (malformed skipped). |
| <span id="pyro-prepare"></span>`PYRO_PREPARE` | unset | `;`-separated URLs for `--prepare`. |
| <span id="pyro-prepare-refill"></span>`PYRO_PREPARE_REFILL` | `quiet` | `after-close` selects `--prepare-refill after-close`. |
| <span id="pyro-bytecode-cache"></span>`PYRO_BYTECODE_CACHE` | off | Directory for `--bytecode-cache` in `serve` and `fetch` (>0.0.33). |
| <span id="pyro-fork"></span>`PYRO_FORK` | off | `1` enables `--fork`. |
| <span id="pyro-fork-spares"></span>`PYRO_FORK_SPARES` | `2` | Pre-forked child processes kept waiting per template (`serve --fork`). |
| <span id="pyro-fork-precompile"></span>`PYRO_FORK_PRECOMPILE` | `modules` | *Tuning.* Root template precompilation of `--static` ES modules: `modules` (top-level), `functions` (all functions; more memory/faults), `off`/`0`. |
| <span id="pyro-spare-engine"></span>`PYRO_SPARE_ENGINE` | `on` w/ `--prepare` | `on`/`off` for `--spare-engine`. |
| <span id="pyro-engine-reuse"></span>`PYRO_ENGINE_REUSE` | `always` | `on` \| `off` \| `thread` \| `always` for `--engine-reuse` (>0.0.33). |
| <span id="pyro-render-prewarm"></span>`PYRO_RENDER_PREWARM` | `on` w/ `--prepare` | `on`/`off` for `--render-prewarm`. |
| <span id="pyro-hyphen-digit-breaks"></span>`PYRO_HYPHEN_DIGIT_BREAKS` | `off` | `on`/`off` for `--hyphen-digit-breaks`. |
| <span id="pyro-parent-pid"></span>`PYRO_PARENT_PID` | set by `launch()` | PID for `--parent-pid` (stripped from fork template env). |

## Browser behavior {#browser}

Read by the browser binary in all modes (`serve`, `fetch`, `run-js`).

| Variable | Default | Effect |
| --- | --- | --- |
| <span id="pyro-virtual-time"></span>`PYRO_VIRTUAL_TIME` | off | `1` jumps the thread clock to the next timer during `Pyro.run` waits when only timers remain (intended for `--fork`). |
| <span id="pyro-file-urls"></span>`PYRO_FILE_URLS` | on | `0` disables `file:` URLs (`net::ERR_UNKNOWN_URL_SCHEME`). |
| <span id="pyro-shared-asset-cache-mb"></span>`PYRO_SHARED_ASSET_CACHE_MB` | off | Positive integer MiB enables process-wide cache of public static assets across contexts (max 16 MiB/entry; read once). |
| <span id="pyro-pdf-shadows"></span>`PYRO_PDF_SHADOWS` | on | `0` skips blurred outset `box-shadow`s in PDF output. |

## Memory and tuning {#tuning}

Benchmark tuning knobs; defaults are the measured optimal choice.

| Variable | Default | Effect when set |
| --- | --- | --- |
| `PYRO_RELEASE_ON_CLOSE` | on | `0`: closing a page skips immediate GC and page release. |
| `PYRO_RELEASE_GROWTH` | `32:25` | `<MB>[:<percent>]`: heap growth threshold before close collects (`0` collects every close). |
| `PYRO_RELEASE_PUT_OFF` | `1` | Deferred closes allowed past growth gate before forcing immediate collection. |
| `PYRO_DECOMMIT` | immediate | `madvise`: use stock JSC page release instead of immediate RSS decommit. |
| `PYRO_HEAP_ARENA` | on (macOS, >0.0.33) | `0`: use mimalloc's own arenas for Rust heap instead of one reserved decommitting arena. |
| `PYRO_FORK_FAST_EXIT` | on | `0`: forked child tears down cleanly instead of exiting immediately. |
| `PYRO_STATIC_DIRECT` | on | `0`: route `--static` hits through the I/O thread instead of the browser thread. |
| `PYRO_IDLE_COLLECT` | on (off in forks, >0.0.33) | `0` disables idle GC on quiet threads; `1` enables it in forked connections. |
| `PYRO_RASTER_THREADS` | `min(cores - 1, 8)` (>0.0.33) | Rasterizer worker threads for frames ≥ 4M device pixels (`0` runs on render thread). |
| `PYRO_BYTECODE_CACHE_MIN_BYTES` | `4096` (>0.0.33) | Minimum source byte length eligible for `--bytecode-cache`. |

## Diagnostics {#diagnostics}

Output formats may change between releases.

| Variable | Output |
| --- | --- |
| `PYRO_FORK_STATS=<file>` | Appends JSON lines per fork, reaped child, child lifecycle step, and precompile (`serve --fork`). |
| `PYRO_ENGINE_REUSE_LOG=1` | (>0.0.33) Logs `pyro: engine reuse: …` to stderr on connection close. |
| `PYRO_BYTECODE_CACHE_LOG` | (>0.0.33, any value) Logs `pyro: bytecode cache: hit/miss …` to stderr. |
| `PYRO_TRACE_MODULES=1` | Logs ES module loading steps to stderr. |
| `PYRO_FLOW_STATS=1` | Prints layout flow statistics. |
| `PYRO_GEOMETRY_PROFILE` | (any value) Prints layout sync, document read, and box read timings to stderr every 250 syncs. |
| `PYRO_GEOMETRY_DEBUG` | (any value) Logs elements with empty layout boxes. |
| `PYRO_MIRROR_FULL_LAYOUT` | (any value) Forces full-document layout in render mirror instead of incremental updates. |
| `PYRO_MIRRORDBG` | (any value) Logs mirror nodes arriving with unknown children. |
| `PYRO_RUN_STEP_TRACE=1` | Records per-step traces for `Pyro.run` (not `Pyro.act`/`expect`). |
| `PYRO_POINTER_WAIT_DIAGNOSTICS` | (any value) Includes wait-readiness reasons in pointer-action timeout errors. |

## JavaScriptCore options {#jsc}

JSC reads `JSC_*` once on first VM creation. Pyro sets these defaults unless already defined in the environment (any other `JSC_*` passes through unchanged):

| Variable | Pyro default | Purpose |
| --- | --- | --- |
| `JSC_usePollingTraps` | `true` | Allows watchdog termination inside JIT loops. |
| `JSC_heapGrowthMaxIncrease` | `1` (`3` in forks) | Reduces peak RSS (`3` reduces GC frequency in short-lived forks). |
| `JSC_smallHeapSize` | `4194304` | 4 MB GC threshold (vs JSC's 1 MB). |
| `JSC_useMachForExceptions` | `false` (forking processes) | Mach exception ports do not survive `fork()`. |
| `JSC_useDFGJIT` | `false` (forked connections) | Skips DFG/FTL tiers for short connections (`true` re-enables). |
| `JSC_jitMemoryReservationSize` | `33554432` (forked connections) | 32 MB JIT pool (vs 512 MB) for faster `fork()` on macOS. |

## Build-time variables {#build}

Used when building from source: `PYRO_JSC=system` (link system JSC framework), `PYRO_JSC_DIR=<dir>` (link patched JSC from `<dir>/lib`), `PYRO_JSC_CACHE` (artifact cache for `scripts/jsc/build.sh`). `PYRO_HEAP_PROFILE` and `PYRO_HEAP_PROFILE_INTERVAL` require building with the `heap-profile` Cargo feature.
