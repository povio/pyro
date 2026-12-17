# Run a large suite in CI with --shard

Size workers on one CI job first, then split across a GitHub Actions matrix with `pyro run --shard i/n` or `--grep` tags.

## Playwright feature support

| Feature | Behavior in `pyro run` |
| --- | --- |
| `--shard=1/4`, `shard: { current, total }` | Supported, using Playwright's split logic. |
| `--workers` / `-j` | Number or `%` of CPUs (default: config `workers`, else 50% of CPUs). |
| `--grep`, `--grep-invert`, `{ tag }` | Supported; use to split slow/custom jobs. |
| `--retries`, `--max-failures`, `-x` | Supported. |
| Project `dependencies`, `teardown` | Supported; each shard runs its own dependencies in full. |
| `--reporter=html`, `junit`, `json`, `blob`, `merge-reports` | Not supported. Built-in reporters: `list`, `line`, `dot`. |
| `trace` | Ignored (accepted, records nothing). |
| `screenshot`, `video` | Supported in `test-results/` (`video` requires `ffmpeg` on the runner). |
| `npx playwright install --with-deps` | Not needed; binaries ship in `@povio/pyro`. |
| Exit status | `0` pass, `1` test fail or worker crash, `2` unknown flag. |

For native tests (`pyro e2e`) with `--shard` and `--junit`, see [CI recipes](/e2e/ci).

## Step 1: size workers on one runner

Each worker is a `bun test` process with its own Pyro browser. Measure default vs `100%` before adding matrix shards:

```sh
bunx pyro run --reporter dot             # half of CPUs (nproc)
bunx pyro run --reporter dot -j 100%     # one worker per CPU
```

Files are assigned whole (largest first), so split huge files or use `fullyParallel` / `describe.configure({ mode: 'parallel' })` first.

## Step 2: shard across jobs

```sh
bunx pyro run --shard 1/4                 # run part 1 of 4
bunx pyro run --shard 2/4 --list          # preview tests in shard 2 without running
```

- Splits by **test count** across the deterministically ordered test list (parallel tests split individually; sequential files stay together).
- Every shard must pass identical `--project`, `--grep`, and file filters.
- Empty shards print `pyro run: shard 4 of 4 has no tests` and exit `0`.

## GitHub Actions workflow

```yaml
# .github/workflows/e2e.yml
name: E2E
on:
  pull_request:
  push:
    branches: [main]

jobs:
  e2e:
    runs-on: ubuntu-24.04               # Linux binary requires glibc 2.39+
    timeout-minutes: 30
    strategy:
      fail-fast: false
      matrix:
        shard: [1, 2, 3, 4]
    steps:
      - uses: actions/checkout@v4
      - uses: oven-sh/setup-bun@v2
      - uses: actions/cache@v4
        with:
          path: ~/.bun/install/cache    # or ~/.npm keyed on package-lock.json
          key: bun-${{ runner.os }}-${{ runner.arch }}-${{ hashFiles('bun.lock') }}
      - run: bun install --frozen-lockfile
      - name: E2E (shard ${{ matrix.shard }} of 4)
        run: bunx pyro run --shard ${{ matrix.shard }}/4 --reporter dot --retries 2 -j 100%
      - uses: actions/upload-artifact@v4
        if: failure()
        with:
          name: test-results-${{ matrix.shard }}
          path: test-results/
          if-no-files-found: ignore
```

Add `sudo apt-get install -y ffmpeg` if `video` is enabled and missing on the runner. Each job runs `webServer`, `globalSetup`, and setup projects independently.

## Splitting by tag

Tag slow specs (`test('...', { tag: '@slow' }, ...)`) and run them in a separate job:

```sh
bunx pyro run -g @slow
bunx pyro run --grep-invert @slow
```

## Screenshot baselines in CI

Baselines include the OS (`-linux`, `-darwin`) and render with OS fonts. Record Linux baselines on `ubuntu-24.04`, commit them, and pass `-u none` in CI so missing baselines fail instead of being created (see [Screenshots and snapshots](/playwright/snapshots#re-baselining-on-migration)).

## Next

- [Side by side](/recipes/playwright-side-by-side) — verify parity against Chromium before switching CI.
- [Triage the first failures](/recipes/playwright-triage-first-failures) — fix common migration errors.
