# Fixtures, hooks and steps

`@povio/pyro/wright` implements Playwright's test API on top of `bun test`, resolving fixtures, hooks, timeouts, and retries identically to `@playwright/test` with minor runner differences noted below.

```ts
import { test as base, expect, type Page } from '@povio/pyro/wright';

type Fixtures = { todoPage: Page; greeting: string; logConsole: void };
type WorkerFixtures = { account: { email: string } };

export const test = base.extend<Fixtures, WorkerFixtures>({
  greeting: ['hello', { option: true }],
  account: [async ({}, use) => {
    await use({ email: `user-${Date.now()}@example.com` });
  }, { scope: 'worker' }],
  todoPage: async ({ page, account }, use) => {
    await page.goto(`/login?as=${account.email}`);
    await use(page);
  },
  logConsole: [async ({ page }, use) => {
    page.on('console', (m) => console.log(m.text()));
    await use();
  }, { auto: true }],
});

test('adds a todo', async ({ todoPage, greeting }, testInfo) => {
  await test.step('submit', async () => {
    await todoPage.getByLabel('New todo').fill(greeting);
    await todoPage.getByRole('button', { name: 'Add' }).click();
  });
  await expect(todoPage.getByRole('listitem')).toHaveText([greeting]);
  expect(testInfo.retry).toBe(0);
});
```

## Built-in fixtures

| Fixture | Scope | Value |
| --- | --- | --- |
| `page` | test | New page in `context`. |
| `context` | test | New `BrowserContext` with test's `use` options; closed after test. |
| `browser` | worker | Worker's `Browser` (one per distinct `pyro` option); kept for worker lifetime. |
| `request` | test | `APIRequestContext` with `baseURL`, `extraHTTPHeaders`, `httpCredentials`, `ignoreHTTPSErrors`, `userAgent`, `storageState`; disposed after test. |
| `playwright` | worker | `{ chromium, request, devices, errors, selectors }`. |
| `browserName` | worker option | `'chromium'` unless `use` sets it. |
| `use` options | test / worker option | `baseURL`, `viewport`, `isMobile`, `locale`, `storageState`, `testIdAttribute`, `actionTimeout`, `screenshot`, `video`, `pyro`, etc. Defaults match Playwright (`isMobile`/`hasTouch`/`offline`/`bypassCSP`/`ignoreHTTPSErrors` = `false`, `javaScriptEnabled`/`acceptDownloads` = `true`, `locale` = `'en-US'`, `colorScheme` = `'light'`). |

`browser.newContext()` inside a test inherits the test's `use` options.

## `test.extend`

- **Test fixtures**: `async ({ deps }, use, testInfo) => { ...; await use(val); ...teardown }`; set up lazily, torn down in reverse order.
- **Worker fixtures**: `[fn, { scope: 'worker' }]`; second arg is worker info (`workerIndex`, `parallelIndex`, `project`, `config`). Live for the whole worker process under `pyro run` (torn down after each file under multi-file plain `bun test`). Teardown errors report outside any test.
- **Options & auto fixtures**: `[defaultVal, { option: true }]` (overridable via `use` / `test.use()`) and `{ auto: true }` (worker-scoped autos also wrap `beforeAll`/`afterAll`).
- **Overrides & dependencies**: Redefining a fixture can request the original by the same name. Dependencies are parsed from destructured parameter names (`async ({ page }, use) =>`, not `async (args, use) =>`). Non-function values work as value fixtures.
- **`{ timeout }`** on a fixture is accepted and ignored; setup/teardown counts against the test timeout.

## Hooks

```ts
test.beforeAll(async ({ browser }) => {});          // once per describe per worker
test.beforeEach(async ({ page }, testInfo) => {});  // outer describe first
test.afterEach(async ({ page }, testInfo) => {});   // inner first; runs even on failure/timeout
test.afterAll(async () => {});                      // after describe's last test in this worker
```

- Hooks accept an optional title as first argument (`test.beforeEach('sign in', fn)`).
- `beforeAll`/`afterAll` reject `page` and `context` (`"context" and "page" fixtures are not supported in "beforeAll"...`); create pages from `browser`. They run only in workers that execute at least one test in that `describe`.
- A `beforeAll` error fails the first test and prevents the rest of the `describe` from running; an `afterAll` error fails the last test; `afterEach` errors fail the test while all `afterEach` hooks still run.
- Hooks use the project timeout (`"beforeAll" hook timeout of <ms>ms exceeded.`). `afterEach` runs even after a test timeout ([Timeouts](/playwright/runner#timeouts)).

## `test.step`

```ts
const id = await test.step('create order', async (step) => {
  if (!ready) step.skip();
  return (await (await page.request.post('/api/orders', { data: { sku: 'A1' } })).json()).id;
}, { timeout: 5_000 });
```

`step.skip()` and `test.step.skip(title, fn)` skip the step and return `undefined`. Exceeding `timeout` throws `TimeoutError: Step timeout of <ms>ms exceeded: <title>`. `box: true` is a no-op, and steps are not shown in `pyro run` output.

## `test.info()`

| Member | Notes |
| --- | --- |
| `title`, `titlePath`, `file`, `testId` | `titlePath` starts with the relative file path. |
| `project`, `config` | Resolved `FullProject` and `FullConfig`. |
| `retry`, `workerIndex`, `parallelIndex` | Worker indices are `0` under plain `bun test`. |
| `timeout`, `setTimeout(ms)` | Re-arms the running test's timer. |
| `annotations` | Populated by `skip`, `fixme`, `fail`, `slow`. |
| `attach(name, { body, path, contentType })` | Attached files are listed under failures in `pyro run`. |
| `outputDir`, `outputPath(...parts)` | `<outputDir>/<title path slug>[-retryN]`; `outputPath` creates the directory. |
| `snapshotDir`, `snapshotPath(name, { kind })`, `snapshotSuffix` | Snapshot paths ([Snapshots](/playwright/snapshots)). |
| `skip()`, `fixme()`, `fail()`, `slow()` | Same as `test.*` modifiers. |
| `expectedStatus`, `status`, `error`, `errors`, `duration` | `status` flips to `'failed'` / `'timedOut'` on first error (including soft assertions). |
| `repeatEachIndex`, `line`, `column` | Always `0`. |

## Modifiers, `describe` modes, retries, and timeouts

```ts
test.skip('not ready', async ({ page }) => {});
test.fixme(process.env.STAGE === 'prod');
test.fail('known bug #123', async ({ page }) => {});
test('with flag', async ({ page }) => {
  test.skip(!process.env.FEATURE_X, 'needs FEATURE_X'); // runtime skip (plain bun test counts as pass)
  test.slow();                                           // timeout x3; test.slow(title, fn) is an error
});
test.describe.configure({ mode: 'serial', retries: 1, timeout: 60_000 });
```

- **Describe modes**: `default` (sequential in worker; failures don't skip siblings), `serial` (remaining tests marked "did not run" on failure; unlike Playwright, retries only the failed test), `parallel` (`test.describe.parallel` spreads across workers, sequential within a worker unless `PYRO_CONCURRENT=1`). `only`, `skip`, and `fixme` work on `test.describe.*`.
- **Retries & tags**: Priority is innermost `describe.configure` → project → config → `--retries`. Passing on retry reports as flaky; missing snapshots in `missing` mode do not retry. `test('title', { tag: ['@a', '@b'] }, fn)` appends tags for `--grep`; `annotation` is ignored.

| Timeout | Default | Set via |
| --- | --- | --- |
| Test | 30,000 ms | config/project `timeout`, `--timeout`, `test.setTimeout()`, `describe.configure({ timeout })`, `testInfo.setTimeout()` |
| `expect` | 5,000 ms | `expect.timeout`, `expect.configure({ timeout })`, per matcher `{ timeout }` |
| Action / navigation | 30,000 ms cap | `actionTimeout`, `navigationTimeout`, `page.setDefaultTimeout()`, per call `{ timeout }` |

## Next

- [Config and the test runner](/playwright/runner)
- [Assertions](/playwright/assertions)
- [Run the same suite on Chromium and Pyro](/recipes/playwright-side-by-side)
