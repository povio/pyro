# Connections and fork mode

By default Pyro runs one browser thread per connection and boots profiles per thread; **fork mode** (`--fork`) boots each profile once in a template process and clones it via copy-on-write `fork()` in ~20 ms per test.

```sh
pyro serve --fork --prepare http://localhost:3000/   # or PYRO_FORK=1 pyro serve
```

## Thread mode vs fork mode

| | Thread mode (default) | Fork mode (`--fork`) |
| --- | --- | --- |
| **Execution** | 1 browser thread per connection (`--cdp-max-connections` 16) | 1 template process per profile; `fork()` child per connection |
| **State & memory** | Per-connection profile pools; shared process | Copy-on-write from template; child exits on close |
| **SDK tuning** | Tune `connections` and `pool` | `connections`/`pool` ignored; raise `--cdp-max-connections` |
| **JIT tiers** | Full JavaScriptCore JIT | Baseline JIT only (DFG/FTL off; `JSC_useDFGJIT=true` overrides) |

In fork mode, profiles boot concurrently in separate templates (`> 0.0.49`), keep `2` pre-forked spares by default (`PYRO_FORK_SPARES`), and precompile ES modules when `--static` is active (`PYRO_FORK_PRECOMPILE=off` disables). A `?profile=<id>` connection (sent automatically by `pyro.page({ as })`) is handed directly to a waiting spare.

Measured on M1 Max (`docs/ARCHITECTURE.md`): handing off an 0.8 s-boot app takes **~20 ms** (and `fork()` itself dropped from 12–18 ms to **~3.5 ms** with the 32 MB JIT pool); spare handoff on an 8 MB app takes **3.6 ms**.

```ts
const pyro = await Pyro.launch({ args: ['--fork'] });
await pyro.profile('employee', { url: 'http://localhost:3000/platform', localStorage: { token } });
await using page = await pyro.page({ as: 'employee', route: '/positions/42' });
```

## Setup and snapshots

Fork mode adds `setup` (runs steps once in the template before any test forks) and `base` (forks a derived template from another profile's snapshot):

```ts
await pyro.profile('signed-in', {
  url: 'http://localhost:3000/login',
  setup: [label('Email').fill('ada@example.com'), label('Password').fill('secret'), button('Sign in').click(), check(text('Dashboard')).visible()],
});

await pyro.profile('positions', {
  base: 'signed-in',
  url: 'http://localhost:3000/positions',
  setup: [link('Positions').click(), check(text('Open positions')).visible()],
});
```

`pyro.profile()` resolves once `setup` passes or rejects with `ProfileSetupError` (blocks dependents too; `<= 0.0.33` only logs to stderr).

## Shared profiles

A fork-mode server shares profiles by name across all clients so a launcher can warm profiles once for worker processes ([One server, many workers](/e2e/shared-server)):

```ts
// Launcher
const pyro = await Pyro.launch({ args: ['--fork', '--cdp-max-connections', '64'] });
await pyro.profile('app', { url: 'http://localhost:3000/', setup: signIn });
await pyro.warm('app');

// Worker
const worker = await Pyro.connect(process.env.PYRO_WS!);
await using page = await worker.page({ as: 'app' }); // adopts 'app'
```

- Same-name, same-definition reuses the warm profile; conflicting definitions fail while another client holds the name (use unique names like `feature-${process.pid}` for per-worker profiles).
- `pyro.adopt(name)` holds explicitly (`page({ as })` and `base` auto-adopt); profiles retire when all holders release (`releaseProfile`) or disconnect and no child `base` depends on them.

## Platform availability

| Platform | `pyro version` | Fork mode |
| --- | --- | --- |
| macOS Apple silicon | `fork: true` | Yes |
| Linux x64 / arm64 | `fork: true` | Yes |
| macOS Intel | `fork: false` | No (`--fork` exits with error; `pyro e2e` falls back to thread mode) |
| Windows x64 (final releases) | — | Thread-mode fork emulation (`setup`/`base`/shared profiles work without OS COW) |

Skip fork mode on Intel Macs, for single long-lived scraper sessions that need persistent state or DFG/FTL JIT, or when opening only one page. Inspect per-fork CPU, page faults, and instructions with `PYRO_FORK_STATS=<file>` ([Environment variables](/reference/env)).
