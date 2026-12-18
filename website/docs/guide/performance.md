# Performance

> Explore interactive charts and full scenario tables across Browser, PDF, Agents, and E2E on the [Benchmarks dashboard →](/benchmarks/overview).

All published measurements below were captured on Apple silicon Macs (no Linux numbers have been published yet).

```sh
/usr/bin/time -l bunx pyro e2e e2e --concurrency 8
```

## Published measurements

### Per test (TOS close-position flow)

Measured in `bench/results/pyro-tos-e501cef` (M1 Max, 10 cores, release build, 5 rounds × 15 samples, load ~13 — differences `< 10–15%` are noise) and the package README:

| Driver | Median / test | Source |
| --- | ---: | --- |
| Native `Pyro.run`, booted page, 4 connections | **2.75 ms** | `pyro-tos-e501cef` |
| Native `Pyro.run`, fresh page | **8.6 ms** | `pyro-tos-e501cef` |
| Stock Playwright over CDP (same browser) | **34.2 ms** | `pyro-tos-e501cef` |
| Playwright module (`@povio/pyro/wright`), fresh page | **14.7 ms** | Package README |
| Stock Playwright over CDP (same flow) | **41–44 ms** | Package README |

### Fork mode, memory, and Lightpanda comparison

| Workload | Result | Source |
| --- | ---: | --- |
| Fork handoff of 0.8 s-boot app (`fork()` dropped from 12–18 ms to 3.5 ms with 32 MB JIT pool) | **~20 ms** | `docs/ARCHITECTURE.md` (M1 Max) |
| Connect + eval on booted page with waiting spare (8 MB app) | **3.6 ms** | `docs/ARCHITECTURE.md` (M1 Max) |
| Module precompilation across 2,160 TOS tests (instructions/page) | **3,079 M → 2,816 M (-8.5%)** | `docs/ARCHITECTURE.md` (M1 Max) |
| 20-test loop on 2 MB app with release-on-close | **275 MB** (vs 323 MB) | Repository README |

Matched HTTP workload (`bench/results/http-cpu-d673567`, 50 navigations + 20 context cycles, median of 3, M1 8 GB, no DOM/TLS):

| Metric | Lightpanda (upstream) | Pyro |
| --- | ---: | ---: |
| 50 navigations (browser CPU) | 283.5 ms | **77.9 ms** |
| 20 context cycles (browser CPU) | 73.2 ms | **49.5 ms** |
| Peak resident memory | 32,032 KiB | **15,904 KiB** |

## Measuring your own suite

1. **Alternate A/B runs** (`A, B, A, B`) under identical concurrency to average out machine load.
2. **Compare `RunResult.ms`** (browser time) against wall time to isolate test-runner, seeding, and network cost.
3. **Watch `pyro.stats`** (`prepared`, `preparedBooting`, `fresh`) — high `fresh` counts mean `pool` or `connections` is too small.
4. **Measure CPU & forks:** `/usr/bin/time -l` on macOS, or `PYRO_FORK_STATS=<file>` for per-fork CPU, page faults, and instructions.

## Optimization levers

| Lever | Eliminates | How |
| --- | --- | --- |
| Native `page.run` | Per-step IPC & polling | Port slow specs from Playwright ([Porting](/e2e/porting)) |
| [Profiles](/guide/profiles) | Per-test app boot | `pyro.profile()` + `page({ as, route })` or `use.pyro.boot` |
| [Fork mode](/guide/fork-mode) | Boot cost & test cleanup | `serve --fork` or `pyro e2e` |
| Multiple connections | Boot contention on one thread | `Pyro.connect(ws, { connections: 4 })` (thread mode) |
| `--static` | Dev server latency & CPU | `--static http://localhost:3000=dist` ([Serving a build](/e2e/static)) |
| `setup` / `base` & API seeding | Repeated login & form setup | Snapshot setup in fork mode; seed via HTTP API |

Raising timeouts, adding sleeps, or splitting scenarios into one `run` per step only hurts speed (and isolates `check.request`).

**Profile-guided optimization (PGO):** Releases `> 0.0.33` ship macOS arm64 and Linux browsers built with PGO (source builds on M1 Max measured 5–7% less CPU on Playwright and 5–16% on DOM/layout loops, with byte-identical PDFs).
