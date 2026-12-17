# Changelog and versions

`@povio/pyro` bundles the TypeScript SDK, the `pyro` CLI, and prebuilt native browser binaries in one npm tarball (no install scripts).

```sh
bunx pyro version
# pyro X.Y.Z
# engine: JavaScriptCore; capabilities: Capabilities { ..., fork: true, ... }
```

| Field | Value |
| --- | --- |
| Package / License | `@povio/pyro` (`AGPL-3.0-only`), binary `pyro` |
| Entry points | `@povio/pyro`, `@povio/pyro/e2e`, `@povio/pyro/wright`, `@povio/pyro/test`, `@povio/pyro/agent` (>0.0.33) |
| Fork mode check | `fork: true` in `pyro version` confirms patched JavaScriptCore ([`--fork`](/reference/serve#fork)) |

## Release channels and pinning {#channels}

<span id="pinning"></span>

| npm dist-tag | Git tag | Notes |
| --- | --- | --- |
| `latest` | `vX.Y.Z` | Stable releases (`bun add @povio/pyro`). |
| `next` | `vX.Y.Z-rc.N` | Release candidates (`bun add @povio/pyro@next`; does not move when `latest` publishes). |

```sh
bun add --exact @povio/pyro@X.Y.Z
```

Releases ≤ `0.0.33` are published as `@povio/lightning-panda` (`latest` `0.0.33`, `next` `0.0.17-rc.1`). On 2026-11-13, npm `@povio/pyro` holds `0.0.34-rc.1` (`latest` and `next`, pre-`#323` without `@povio/pyro/agent`); see [Before the first `@povio/pyro` release](/guide/installation#binary-resolution-order). Because `0.0.x` releases may change behavior and the binary is bundled, pin exact versions in `package.json`. Fresh npm releases can take up to an hour to propagate.

## Platforms, runtimes, and release assets {#platforms}

<span id="release-notes"></span>

Supports **Node.js 22+** (`engines.node: ">=22"`) and **Bun** (tested with 1.4.0). On unsupported OSes, connect remotely with [`Pyro.connect()`](/reference/sdk) or set [`PYRO_BIN`](/reference/env).

| Platform | Bundled binary | Fork mode |
| --- | --- | --- |
| macOS 14+ arm64 | `native/darwin-arm64` (patched JSC) | Yes |
| macOS 14+ x64 (Intel) | `native/darwin-x64` (system JSC, cross-compiled) | No |
| Linux x64 / arm64 (glibc 2.39+) | `native/linux-{x64,arm64}` (patched JSC + `lib/` ICU, since v0.0.27/0.0.28) | Yes |

GitHub releases (`Pyro vX.Y.Z` in `povio/pyro`) attach: `pyro-rust-vX.Y.Z-macos-arm64.tar.gz`, `pyro-rust-vX.Y.Z-macos-x64.tar.gz`, `pyro-rust-vX.Y.Z-macos-arm64-fork.tar.gz`, `pyro-rust-vX.Y.Z-linux-{x64,arm64}.tar.gz`, `povio-pyro-X.Y.Z.tgz`, `pyro-jsc-source-vX.Y.Z.tar.gz` (LGPL), and `SHA256SUMS.txt`.

## Newer than 0.0.33 {#unreleased}

Changes on `main` after `0.0.33` (not yet in a stable `@povio/pyro` release):

- **Rename & breaking reply key:** Renamed to `@povio/pyro` ([table](#renamed-from-lightningpanda)); `Page.captureScreenshot` and `Page.printToPDF` report metadata moved from `lp` to `pyro` (#332).
- **Engine, caching, & PGO:** Lazy JS realm + server-forked template (#303); `--engine-reuse` defaulting to `always` + static JSC on macOS arm64 (#304, #307); `--bytecode-cache` (#307); Blitz/Taffy/Stylo 0.24.0 (#302); PGO release builds (#309, #310).
- **Playwright & runners:** Context options (`userAgent`, `proxy`, `locale`, `timezoneId`, `bypassCSP`, `serviceWorkers`, `acceptDownloads`, layout fetches) (#313, #316, #318, #321); `pyro run` `dependencies`/`teardown`/`--shard`/`testInfo`/`screenshot`/timeout page retention (#315, #319); `recordVideo` & `Page.startScreencast` (#320, #326); `isMobile` `<meta name="viewport">` (#322); `pyro e2e` 30 s default timeout & `RunError` (#311).
- **Agents, screenshots, & steps:** `pyro mcp`, `@povio/pyro/agent`, `pyro profile` (#323, #325); 4:2:0 JPEG, multi-thread raster, `page.captureFrame()` (#326); `ProfileSetupError` + profile `userAgent`/proxy (#316); `fetch --wait-ms` request waiting (#312); tighter settle + `Pyro.cancelRun` (#297); popup downloads & error docs (#324, #328); placeholder/ellipsis/inline-SVG/table/line-height rendering fixes (#327, #334, #337).

## Renamed from Lightningpanda {#renamed-from-lightningpanda}

`0.0.33` and earlier used Lightningpanda names (no compatibility aliases exist):

| Up to 0.0.33 | From `@povio/pyro` |
| --- | --- |
| `@povio/lightning-panda`, `…/playwright` | `@povio/pyro`, `@povio/pyro/wright` |
| `lightningpanda` (`test`, `e2e`, `serve`, `fetch`, `eval`, `version`) | `pyro` (`run`, `e2e`, `serve`, `fetch`, `run-js`/`eval`, `version`) |
| `Lightningpanda` class, `lightningpanda.config.*`, `use: { lightningpanda }` | `Pyro`, `pyro.config.*` (`playwright.config.*` works), `use: { pyro }`, `PyroOptions` |
| `LIGHTNINGPANDA_*` / `LP_*` env vars | `PYRO_*` |
| `LP.*` & `Lightningpanda.*` CDP domains | `Pyro.*` |
| `data-lp-*` attributes / UA `lightningpanda/X.Y.Z` | `data-pyro-*` / `pyro/X.Y.Z` |
| `lightningpanda-rust-v*`, `povio-lightning-panda-*`, `lightning-panda/` | `pyro-rust-v*`, `povio-pyro-*`, `pyro-client/` |

```sh
grep -rlE 'lightning-?panda|Lightningpanda|LIGHTNINGPANDA|data-lp-|\bLP[_.][A-Za-z]' --exclude-dir=node_modules --exclude-dir=.git . | xargs perl -pi -e '
  s#\@povio/lightning-panda/playwright#\@povio/pyro/wright#g; s#lightningpanda test#pyro run#g;
  s#lightning-panda#pyro#g; s#LIGHTNINGPANDA_#PYRO_#g; s#\bLP_(?=[A-Z])#PYRO_#g;
  s#\bLP\.(?=[a-z])#Pyro.#g; s#data-lp-#data-pyro-#g; s#Lightningpanda#Pyro#g; s#lightningpanda#pyro#g'
```

After replacing: rename `lightningpanda.config.*` to `pyro.config.*`, run `bun add -d @povio/pyro` (to update version and lockfile), and review the diff for over-matched `LP_` or `lightning-panda/` archive paths.

## Version history {#history}

Releases ≤ `0.0.33` shipped as `@povio/lightning-panda` (notes use current names):

| Version | Date | Highlights |
| --- | --- | --- |
| `0.0.33` | 2026-11-11 | Fork template precompiles static ES modules once (#301); fork timer thread & per-child watchdogs (#300). |
| `0.0.32` | 2026-11-11 | `serve --hyphen-digit-breaks` (`PYRO_HYPHEN_DIGIT_BREAKS`) (#299). |
| `0.0.31` | 2026-11-10 | PDF variable font weights & OpenType text extraction (#292, #294); `@font-face` `unicode-range` (#293); XML script stops (#296); PR WPT gate (#276, #295). |
| `0.0.30` | 2026-11-10 | `pyro e2e` runner & shared fork profiles (#289); fork CPU optimizations (fast exit, 32 MB JIT, JSC heap growth) (#291). |
| `0.0.29` | 2026-11-10 | Exact float round-trip over CDP (#290). |
| `0.0.27–0.0.28` | 2026-11-10 | Linux x64/arm64 builds (#288, on npm in `0.0.28`); unstyled node viewport invalidation fix. |
| `0.0.23–0.0.26` | 2026-11-09 | Shared module fetches & SW ownership (`0.0.26`); fork IPC EINTR retry (`0.0.25`); click stability frames (`0.0.24`, #287); cached resource burst fix (`0.0.23`). |
| `0.0.22` | 2026-11-08 | Playwright drop-in (#278); WPT parity fixes; fast PDF pagination (#282); incremental tables & Blitz/Taffy/Stylo update (#279, #283–#286). |
| `0.0.17–0.0.21` | 2026-11-02–06 | Mutation-time DOM/CDP sync & masked passwords (`0.0.21`, #272, #274); CI fix (`0.0.20`); fork-capable arm64 npm build (`0.0.19`, #270, #271); JIT DOM & lazy startup (`0.0.18`, #268, #269); first npm release (`0.0.17`). |
| `0.0.1–0.0.16` | 2026-10-20–11-02 | GitHub releases only. |
