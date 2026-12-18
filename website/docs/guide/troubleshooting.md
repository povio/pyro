# Troubleshooting

Common startup, fork-mode, `RunError`, rendering, and connection errors and how to resolve them (see [Debugging failures](/e2e/debugging) for step-level diagnostics).

```sh
bunx pyro version && bunx pyro serve --port 9222   # verify binary, fork support, and server startup
```

## Startup and platform errors

| Error | Cause | Fix |
| --- | --- | --- |
| `Pyro has no bundled browser for <platform>-<arch>` | Unsupported OS/arch for local binary | Connect via `Pyro.connect(ws)` / `PYRO_WS` to a supported host, or set `PYRO_BIN` ([Platforms](/guide/platforms)). |
| `Missing bundled browser: …/native/<platform>-<arch>/pyro` | `node_modules` pruned or `native/` missing | Reinstall `@povio/pyro` or set `PYRO_BIN`. |
| `pyro serve did not start: …` | Binary failed to launch | Run `bunx pyro version` and inspect stderr output. |
| `GLIBC_2.39 not found` | Linux glibc older than 2.39 (e.g. `node:22-bookworm` / `ubuntu:22.04`) | Run on `ubuntu:24.04`, `debian:trixie`, or `node:22-trixie` (glibc 2.39+). |
| `libfontconfig.so.1` not found | Missing fontconfig (`<= 0.0.50-rc.17`) | Install `libfontconfig1` or upgrade `@povio/pyro`. |
| `pyro run: needs Bun` / `pyro e2e: needs Bun` | Bun missing from `PATH` | Install Bun (CI: `oven-sh/setup-bun`). SDK itself works on Node 22+. |
| `Address already in use (os error 48)` (`98` Linux) | Port `9222` occupied (often by Chrome) | Pass `--port <other>` (`Pyro.launch()` picks a free port automatically). |

## Fork mode and slow tests

| Symptom / Error | Cause | Fix |
| --- | --- | --- |
| `pyro serve: --fork needs the patched JavaScriptCore` | Binary lacks fork patch (e.g., Intel Mac) | Drop `--fork`; use [profiles](/guide/profiles) + `connections` (`pyro e2e` falls back automatically). |
| `no profile <name>: adopting a profile needs pyro serve --fork` | `adopt` / unknown `as` used on thread-mode server | Declare the profile on each client with `pyro.profile()`, or run `serve --fork`. |
| Profile definition refused | Conflicting definition for a shared profile name | Give per-worker profiles unique names (e.g., `feature-${process.pid}`). |
| Slow JS on macOS | Stripped/re-signed binary lost JIT | Check `com.apple.security.cs.allow-jit` on `native/darwin-*/pyro` ([restore steps](/guide/platforms#the-jit-entitlement-on-macos)). |
| Slow tests (fresh boots) | Pool or connections exhausted | Check `pyro.stats.fresh`; raise `pool` or `connections`. |
| Slow tests (1 s settle waits) | Polling timers or active streams | Inspect `idle({ timeout: 2000 })` `pending`; use `{ settle: false }` ([Settling](/guide/settling)). |
| Slow tests (dev server) | Unbundled dev rebuilds | Serve a production build with `--static` ([Serving a build](/e2e/static)). |

## `RunError`: a step failed

`page.run` throws `RunError` with `err.step` and the wait reason (do not raise step timeouts — a timeout means the condition never held):

```text
step 0 (Click {"name":"Save","role":"button"}): timed out after 5000 ms: Click {"name":"Save","role":"button"}: {"name":"Save","role":"button"} matched no element
```

| Reason | Meaning | Fix |
| --- | --- | --- |
| `matched no element` | Locator never matched before timeout | Verify locator and preceding step state. |
| `strict mode violation: … matched 3 elements` | Action requires a unique match | Scope (`dialog().button(...)`), filter, `{ exact: true }`, or `.first()`. |
| `<div> intercepts pointer events` | Covered at click point | Dismiss overlay or click the visible target. |
| `element is disabled` / `not editable` / `not visible` | Element cannot accept the action | Wait on precondition with `check(...)` or fix test setup. |
| `no matching request yet` / `last match was {… status: 500 …}` | `check.request` missed or failed | Inspect `result.requests`; `check.request` only sees requests in the same `run`. |
| `test timed out after 5000 ms` (no step reason) | Test timeout equals 5 s step timeout | Set `bun test --timeout 10000` (keep `pyro e2e --timeout` `> 5000`). |
| `expected Visible …, got false` | Assertion never held | Check [transient states](/guide/settling#transient-states) or app state. |

## Web APIs, rendering, and connections

| Issue | Fix |
| --- | --- |
| `ReferenceError: X is not defined` | Missing Web API ([Web platform support](/reference/web-platform)); feature-detect or stub via `initScripts`/`addInitScript`. |
| `… is not supported by pyro` | Unimplemented CDP method ([CDP coverage](/reference/cdp)); adjust call or file an issue. |
| Screenshots fail vs Chromium / CI | Update baselines (`-u` or `PYRO_UPDATE_SNAPSHOTS=1`) and match CI OS/fonts ([Rendering](/guide/rendering)). |
| `pyro was built without the render feature` | Source build lacks `render` feature; use the bundled binary or rebuild with `render`. |
| Missing text in Linux renders | Install a font package (e.g., `fonts-dejavu-core`) in `/usr/share/fonts` or fontconfig paths. |
| PDF ignores `@media print` | Emulate `print` media before printing ([Rendering: PDF](/guide/rendering#pdf)). |
| Clients hang at high concurrency | Raise `--cdp-max-connections 64` (default `16`; `pyro e2e` scales automatically). |
| Leftover `pyro` processes | `Pyro.launch()` exits with parent (`--parent-pid`); manual `pyro serve` stays running (`pgrep -x pyro`). |
