# Your first test

Install `@povio/pyro` (which bundles the native browser for macOS 14+, Linux x64/arm64 glibc 2.39+, and Windows x64), register a pre-authenticated profile, and run scenarios in a single `page.run([...])` call.

```sh
bun add --dev @povio/pyro
```

## Minimal test file

```ts
// todos.test.ts
import { afterAll, beforeAll, expect, test } from 'bun:test';
import { Pyro, button, check, label, testId, text } from '@povio/pyro';

const APP = 'http://127.0.0.1:3000';
let pyro: Pyro;

beforeAll(async () => {
  pyro = await Pyro.launch();
  await pyro.profile('user', {
    url: `${APP}/`,
    localStorage: { token: 'test-token' },
    viewport: { width: 1280, height: 800 },
  });
});

afterAll(() => pyro?.close());

test.concurrent('adds a todo', async () => {
  await using page = await pyro.page({ as: 'user' });
  const r = await page.run([
    label('New todo').fill('Buy milk'),
    button('Add').click(),
    check.request('POST', '/api/items').status(201),
    check(text('Added Buy milk')).visible(),
    text(/^Added /).read('status'),
  ]);
  expect(r.values.status).toBe('Added Buy milk');
});

test.concurrent('shows a todo seeded via API', async () => {
  const res = await fetch(`${APP}/api/items`, { method: 'POST', body: JSON.stringify({ title: 'Walk the dog' }) });
  const item = (await res.json()) as { id: number };
  await using page = await pyro.page({ as: 'user', url: `${APP}/` });
  await page.run([check(testId(`item-${item.id}`)).text('Walk the dog')]);
});
```

Run with a test timeout larger than the 5,000 ms default step timeout so failing steps report their `RunError` reason instead of `this test timed out after 5000ms`:

```sh
bun test --timeout 10000 todos.test.ts
```

## Lifecycle & API

| API | Purpose | Notes |
| --- | --- | --- |
| `Pyro.launch(opts?)` | Starts `pyro serve` and connects | Uses `opts.bin`, `$PYRO_BIN`, or bundled binary; passes `--parent-pid` so it exits with the test process. Pass `{ args: ['--fork'] }` or `{ connections: 4 }` for parallelism |
| `Pyro.connect(wsUrl, opts?)` | Connects to an existing server | Start server with `bunx pyro serve --port 9222` |
| `pyro.profile(name, opts)` | Pre-boots pages with `localStorage` and viewport | See [Profiles and page pools](/e2e/profiles) |
| `pyro.page({ as, route, url })` | Acquires a page (blank context if `as` omitted) | `route` uses `pushState` + `popstate` (no reboot); `url` performs a full navigation. Runs as step 0 of the first `run` |
| `await using page` | Auto-closes the page and context | Required (`Symbol.asyncDispose`) so connections refill their pools; otherwise call `page.close()` in `finally` |
| `pyro.close()` | Stops the launched browser server | Call in `afterAll` |

## `page.run(steps)` return value

| Field | Contents |
| --- | --- |
| `values` | Map of values captured by `read(as)`, `evaluate(expr, as)`, `download({ as })`, `downloadCount(as)`, and `popup(as)` |
| `results` | Per-step results (`{ actual }`, matched request, `{ settleMs }`, etc.) |
| `requests` | Every request made during the run (`method`, `url`, `status`, `error`, `ms`, `requestHeaders`, `responseHeaders`, `postData`) |
| `screenshots` | Results of `matchScreenshot` steps, keyed by name |
| `ms` | Total execution time in the browser |

## Failure output & concurrency

A failing step throws `RunError` (`error.step` is the 0-based index):

```text
RunError: step 3 (expect Visible {"text":"Added Buy bread"}): timed out after 5000 ms: expect Visible {"text":"Added Buy bread"}: expected Visible null, got false
```

Read from the right: the reason (`expected Visible null, got false`) explains why `step 3` failed. See [Debugging failures](/e2e/debugging) for all messages.

- **`test.concurrent`:** Tests in one file share `pyro` and interleave on one thread by default, across `connections` threads if configured, or in isolated processes under [`--fork`](/e2e/fork).
- **Multi-file suites:** Use [`pyro e2e`](/e2e/runner) to queue all files in one process against one shared browser, and [`--static`](/e2e/static) to serve your built frontend without a dev server.

## Next

- [Locators](/e2e/locators) · [Steps and checks](/e2e/steps) · [Requests and mocks](/e2e/network) · [Project layout](/recipes/e2e-project-layout)
