# Installation

Pyro ships as one npm package (`@povio/pyro`) containing the native browser binaries, `pyro` CLI, and TypeScript client — with zero postinstall scripts or extra downloads.

```sh
bun add --dev @povio/pyro && bunx pyro version
# or: npm install --save-dev @povio/pyro && npx pyro version
```

Use `@povio/pyro@next` for release candidates (`next` is not updated on stable `latest` releases; check [Versions](/reference/versions) before pinning).

::: info Formerly Lightningpanda
Releases `<= 0.0.33` used `@povio/lightning-panda` / `lightningpanda`. All names moved to `Pyro` / `PYRO_*` / `Pyro.*` / `@povio/pyro/wright` / `pyro run`; see [Versions](/reference/versions#renamed-from-lightningpanda).
:::

## Requirements and bundled binaries

| Component | Requirement |
| --- | --- |
| Browser (macOS) | macOS 14+ (Apple silicon or Intel) |
| Browser (Linux) | x64 or arm64 with glibc 2.39+ (Ubuntu 24.04, Debian 13 / `trixie`, Fedora 40+; excludes `node:22` / `node:22-bookworm` (glibc 2.36) and `ubuntu:22.04` (glibc 2.35)) |
| Client SDK | Node.js 22+ or Bun |
| `pyro run` / `pyro e2e` | [Bun](https://bun.sh) on `PATH` |

Every bundled binary ships under `native/` with rendering enabled (~168 MB unpacked install on Linux: ~131 MB binary + ICU `lib/`):

| Directory | Platform | JavaScriptCore | Fork mode |
| --- | --- | --- | --- |
| `native/darwin-arm64/` | macOS Apple silicon | Patched, statically linked | Yes |
| `native/darwin-x64/` | macOS Intel | macOS system framework | No |
| `native/linux-x64/` | Linux x64 | Patched, statically linked (+ `lib/` ICU) | Yes |
| `native/linux-arm64/` | Linux arm64 | Patched, statically linked (+ `lib/` ICU) | Yes |

The package has no `os` restriction in `package.json` so it installs anywhere for [remote browser](#remote-browsers) use. Verify with:

```sh
bunx pyro version
# pyro X.Y.Z
# engine: JavaScriptCore; capabilities: Capabilities { ..., fork: true, ... }
bunx pyro run-js -e 'console.log(navigator.userAgent)'
```

## Binary resolution order

`Pyro.launch()`, `@povio/pyro/wright`, and the CLI resolve the binary in order (never searching `PATH`):

1. `bin` option (`Pyro.launch({ bin })` or `use: { pyro: { bin } }`)
2. `PYRO_BIN` environment variable (`PYRO_BIN=/opt/pyro/pyro bunx pyro run`)
3. A `pyro` binary beside `pyro-client/` (GitHub release archive layout)
4. Bundled `native/<platform>/pyro`

::: warning Copying macOS/Linux binaries
Copy the entire `native/<platform>/` directory (Linux needs `lib/`). On macOS, re-signing or stripping removes the `com.apple.security.cs.allow-jit` entitlement and forces slow interpreter-only JS; see [JIT entitlement on macOS](/guide/platforms#the-jit-entitlement-on-macos).
:::

## Remote browsers

Run `pyro serve` on a supported host (macOS/Linux) and connect from any machine (e.g., Windows or older containers):

```sh
# Browser host (no auth — use a trusted network only)
pyro serve --host 0.0.0.0 --port 9222 --advertise-host browser.internal
```

```ts
import { Pyro } from '@povio/pyro';
const pyro = await Pyro.connect('ws://browser.internal:9222/');
```

For Playwright tests, set `PYRO_WS=ws://browser.internal:9222/` or `use: { pyro: { wsEndpoint } }`. `--advertise-host` controls the host written to `/json/version`; `--static` and upload paths resolve on the browser host.

## CI

GitHub-hosted `ubuntu-24.04`, `ubuntu-24.04-arm`, `macos-15`, and `macos-15-intel` runners work out of the box (no Linux performance numbers are published yet). For containers (`ubuntu:24.04`, `debian:trixie`, or `node:22-trixie` — not `node:22-bookworm` or `ubuntu:22.04`), install `ca-certificates` and a font package (`libfontconfig1` too for `<= 0.0.50-rc.17`):

```dockerfile
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends \
  ca-certificates fonts-dejavu-core && rm -rf /var/lib/apt/lists/*
```

See [CI recipes](/e2e/ci) for GitHub Actions and sharding, or the [repository README](https://github.com/povio/pyro) for Cargo source builds and optional PGO.
