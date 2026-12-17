# CI recipes

`@povio/pyro` bundles the native browser for all platforms (no separate browser install), so CI only needs Bun, your built frontend, and your API.

| Runner | Support | Fork mode |
| --- | --- | --- |
| `ubuntu-24.04` (x64) / `ubuntu-24.04-arm` (arm64) | glibc ≥2.39 (Ubuntu 22.04 is too old) | Yes |
| `macos-15` (Apple silicon) / `macos-15-intel` (x64) | Bundled macOS builds | Apple silicon: Yes · Intel: No (boots per page) |

## A complete workflow

Serve the built frontend with [`--static`](/e2e/static) and start/stop your API in `--setup` (which runs `teardown` even if interrupted):

```yaml
# .github/workflows/e2e.yml
name: E2E
on: [pull_request, { push: { branches: [main] } }]
jobs:
  e2e:
    runs-on: ubuntu-24.04 # or matrix: [ubuntu-24.04, macos-15]
    timeout-minutes: 30
    steps:
      - uses: actions/checkout@v6
      - uses: oven-sh/setup-bun@v2
      - uses: actions/cache@v4
        with:
          path: ~/.bun/install/cache
          key: bun-${{ runner.os }}-${{ runner.arch }}-${{ hashFiles('bun.lock') }}
      - run: bun install --frozen-lockfile
      - run: bun run build
      - run: bunx pyro e2e e2e --setup e2e/setup.ts --timeout 30000 --junit junit.xml
      - uses: actions/upload-artifact@v4
        if: always()
        with: { name: junit, path: junit.xml }
```

```ts
// e2e/setup.ts
import type { Setup } from '@povio/pyro/e2e';

export default {
  async setup() {
    const api = Bun.spawn(['bun', 'run', 'api:start'], { stdout: 'inherit', stderr: 'inherit' });
    await waitFor('http://localhost:3000/api/health');
    return { origin: 'http://localhost:3000', api };
  },
  browser: (rt) => ({ args: ['--static', `${rt.origin}=${process.cwd()}/apps/web/dist`] }),
  teardown: (rt) => rt.api.kill(),
} satisfies Setup<{ origin: string; api: ReturnType<typeof Bun.spawn> }>;
```

## Sharding, concurrency & JUnit

- **Sharding:** Record durations on a full run (`--timings e2e/timings.json --update-timings`, commit the file), then pass <code v-pre>--shard ${{ matrix.shard }}/4 --timings e2e/timings.json</code> (splits longest-first onto least-loaded shard; files missing from timings use the average).
- **Concurrency:** `-j` defaults to CPU count (`pyro e2e` raises `--cdp-max-connections` to `max(64, 4 * -j + 8)` automatically). Use `--max-concurrency 1` if files share backend state; lower `-j` on `macos-15-intel`.
- **JUnit & logs:** `--junit <file>` writes one `testsuite` per file (including hook, load, and teardown failures). Keep server stderr visible for template `ProfileSetupError` details.
- **Without `pyro e2e`:** Run `bun test --reporter=junit --reporter-outfile=junit.xml` ([One server, many workers](/e2e/shared-server)), or `pyro run` for Playwright suites ([Config and the test runner](/playwright/runner)).

## Screenshot baselines

Store per-OS baselines (`join(import.meta.dir, '__screenshots__', process.platform)`), record Linux baselines on the same CI image (`pyro e2e e2e/visual --setup e2e/setup.ts -u`), and upload `**/*.actual.png` / `**/*.diff.png` on failure. See [Visual tests](/e2e/screenshots) and [Visual regression in CI](/recipes/e2e-visual-regression-ci).
