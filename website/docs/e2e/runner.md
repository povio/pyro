# Suite runner: pyro e2e

`pyro e2e` executes all spec files in a single Bun process with a shared work queue and one fork-mode browser, avoiding per-worker browser launches (`bun test --parallel`). Requires [Bun](https://bun.sh) on `PATH`.

```sh
bunx pyro e2e e2e --setup e2e/setup.ts -j 4 --timeout 10000 --junit junit.xml
```

## Spec files & setup module

### Spec file

Import test primitives from `@povio/pyro/e2e` and call `await browser()` for the shared `Pyro` instance (auto-closed on exit/`SIGINT`/`SIGTERM`/`SIGHUP`; `--parent-pid` cleans up on hard kills).

```ts
// e2e/todos.test.ts
import { beforeAll, browser, defer, describe, expect, test } from '@povio/pyro/e2e';
import { button, check, label, text } from '@povio/pyro';
import { setupResult } from '@povio/pyro/e2e';

const app = () => setupResult<{ app: string }>().app;

describe('todos', () => {
  beforeAll(async () => {
    const pyro = await browser();
    await pyro.profile('app', { url: `${app()}/`, localStorage: { token: 't' } });
    defer(() => pyro.releaseProfile('app'));
  });

  test('adds a todo', async () => {
    await using page = await (await browser()).page({ as: 'app' });
    const r = await page.run([label('New todo').fill('Buy milk'), button('Add').click(), text(/^Added /).read('status')]);
    expect(r.values.status).toBe('Added Buy milk');
  });
});
```

Keep `--timeout` (default `30000` ms) above the step timeout (`5000` ms) so failing steps report `RunError` instead of `TimeoutError: test timed out`. Note: `bunx` splits quoted args on spaces (`-t 'a b'`), so invoke via a `package.json` script or `./node_modules/.bin/pyro`.

### Setup module (`--setup`)

Export `setup`, `browser`, and `teardown` (typed with `satisfies Setup<T>`):

```ts
// e2e/setup.ts
import type { Setup } from '@povio/pyro/e2e';
import { startServer } from '../server';

export default {
  async setup() {
    const server = startServer();
    return { app: server.url.origin, stop: () => server.stop(true) };
  },
  browser: () => ({ args: [] }), // { args?: string[]; bin?: string } (default $PYRO_BIN)
  teardown: (rt) => rt.stop(),
} satisfies Setup<{ app: string; stop: () => void }>;
```

The runner passes `--fork` (if `pyro version` reports `fork: true`) and `--cdp-max-connections` ≥ `max(64, 4 * concurrency + 8)`, sets `NODE_ENV=test` if unset, and reads `$PYRO_BIN` when `browser()` omits `bin`.

## CLI options & paths

`pyro e2e [options] [path | dir | glob | filter ...]` discovers `*.{test,spec}.*` / `*_{test,spec}.*` (`js/ts/jsx/tsx/mjs/cjs/mts/cts`) in directories (or cwd if omitted), runs explicit files, expands globs (`*`, `?`, `[`, `{`), or filters paths by substring. Unknown options exit `2`; no files or any test/hook/load failure exits `1`.

```sh
pyro e2e [options] [path | dir | glob | filter ...]
  -j, --concurrency <n>           max concurrent tests across all files (default: CPU count)
  --max-concurrency <n>           max concurrent tests per file (default: unlimited)
  --timeout <ms>                  timeout for tests, hooks, and defer cleanups (default: 30000)
  -t, --test-name-pattern <re>    filter tests by full-name regex
  --only                          run only .only groups/tests
  --shard <i>/<n>                 run shard i of n (balanced by --timings)
  --timings <file>                read/write {"version":1,"files":{"<path>":ms}} durations
  --update-timings                update timings file (skips if filtered or interrupted)
  --setup <module>                setup module before specs (repeatable)
  --preload <module>              preload module before specs (repeatable)
  --browser-arg <arg>             extra pyro serve flag after setup.browser().args (repeatable)
  --reporter junit                enable JUnit XML reporter (default: console)
  --reporter-outfile <file>       write reporter output to file
  --junit <file>                  write JUnit XML (shorthand for --reporter junit --reporter-outfile)
  -u, --update-snapshots          update matchScreenshot baselines (or PYRO_UPDATE_SNAPSHOTS=1)
  --bail [n]                      stop starting tests after n failures (default: 1; runs cleanups)
  --retries <n>                   retry failed tests (default: 0; { retries } overrides; >0.0.39)
  --screenshot <mode>             failure screenshots: only-on-failure (default) | off (>0.0.39)
  --output <dir>                  directory for failure screenshots (default: test-results; >0.0.39)
```

## Spec API (`@povio/pyro/e2e`)

| Export | Description |
| --- | --- |
| `describe` | Synchronous test grouping (`.serial`, `.skip`, `.todo`, `.only`, `.if(c)`, `.skipIf(c)`) |
| `test`, `it` | Concurrent by default; `test(name, fn, ms \| { timeout, retries })` |
| `test` / `it` modifiers | `.serial`, `.concurrent`, `.skip`, `.todo`, `.only`, `.if(c)`, `.skipIf(c)` |
| `test.skip(cond?, reason?)` | Skips dynamically inside a test or `beforeEach` (newer than 0.0.39) |
| `beforeAll`, `afterAll`, `beforeEach`, `afterEach` | Lifecycle hooks (`beforeEach` outer-first, `afterEach` inner-first) |
| `setDefaultTimeout(ms)` | Overrides default test/hook timeout |
| `browser()`, `setupResult<T>()` | Shared `Pyro` instance / `setup()` return value |
| `defer(fn)` | LIFO cleanup after current test/hook or `describe`'s `afterAll` |
| `testInfo()`, `currentFile()`, `expect` | `{ file, name, titlePath }`, relative spec path, and Bun `expect` |

### Serial tests

`test.serial` runs alone inside its `describe` (after preceding tests finish and before following tests start), while other describes/files keep running concurrently. `describe.serial` marks all tests in the group serial. Prefer independent tests with API seeding and `defer`.

## Migrating from `bun test --parallel`

Replace `bun:test` imports with `@povio/pyro/e2e`, swap `Pyro.launch()` for `await browser()` (remove `pyro.close()`), move server startup/args into `--setup`, memoize shared profile registration in one module (all files share one module graph), and release per-describe profiles via `defer()`. No watch mode, coverage, or HTML report is built in.
