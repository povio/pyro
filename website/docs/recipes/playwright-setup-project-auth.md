# Sign in once with a setup project's storageState

Reuse your Playwright `setup` project, `storageState`, `teardown`, or `globalSetup` flow directly on `pyro run`.

## Setup project (`dependencies`)

```ts
// playwright.config.ts
import { defineConfig } from '@povio/pyro/wright';

const port = Number(process.env.PORT ?? 4517);

export default defineConfig({
  testDir: './e2e',
  use: { baseURL: `http://localhost:${port}` },
  projects: [
    { name: 'setup', testMatch: /.*\.setup\.ts/, teardown: 'cleanup' },
    { name: 'cleanup', testMatch: /.*\.teardown\.ts/ },
    { name: 'app', use: { storageState: 'e2e/.auth/user.json' }, dependencies: ['setup'] },
  ],
  webServer: { command: 'bun app/server.ts', url: `http://localhost:${port}/login`, env: { PORT: String(port) } },
});
```

```ts
// e2e/auth.setup.ts
import { test as setup, expect } from '@povio/pyro/wright';

setup('sign in', async ({ page }) => {
  await page.goto('/login');
  await page.getByLabel('Email').fill('ana@example.com');
  await page.getByLabel('Password').fill('secret');
  await page.getByRole('button', { name: 'Sign in' }).click();
  await page.waitForURL('/todos');
  await expect(page.getByRole('heading', { name: 'Todos' })).toBeVisible();
  await page.context().storageState({ path: 'e2e/.auth/user.json' });
});
```

`e2e/auth.teardown.ts` deletes `e2e/.auth` (`rmSync('e2e/.auth', { recursive: true, force: true })`), and signed-out specs override `test.use({ storageState: { cookies: [], origins: [] } })`. Add `e2e/.auth/` and `test-results/` to `.gitignore`. If `setup` fails, dependent projects do not run and exit status is `1`.

## How flags treat setup projects

| Command | Behavior |
| --- | --- |
| `bunx pyro run` | Runs `setup`, then `app`, then `cleanup`. |
| `bunx pyro run --project app` | Runs `setup` (dependency), then `app`, then `cleanup`. |
| `bunx pyro run --project app --no-deps` | Runs `app` only against an existing `storageState` file. |
| `bunx pyro run todos` | Runs `setup` in full, then `app` files matching `todos` (filters/grep skip dependencies). |
| `bunx pyro run --shard 1/3` | Runs `setup` in full on each shard, then one-third of `app`. |
| `PYRO_CONFIG=playwright.config.ts bun test ./e2e/todos.spec.ts` | Runs that file only; dependencies are skipped (`storageState` must already exist and survive server restarts). |

## Variant: `globalSetup`

Use `globalSetup` when sign-in must run once before all projects (or under plain `bun test`):

```ts
// e2e/global-setup.ts
import { chromium } from '@povio/pyro/wright';

export default async function globalSetup() {
  const browser = await chromium.launch();
  const context = await browser.newContext({ baseURL: `http://localhost:${process.env.PORT ?? 4517}` });
  const page = await context.newPage();
  await page.goto('/login');
  await page.getByLabel('Email').fill('ana@example.com');
  await page.getByLabel('Password').fill('secret');
  await page.getByRole('button', { name: 'Sign in' }).click();
  await page.waitForURL('/todos');
  await context.storageState({ path: 'e2e/.auth/user.json' });
  await browser.close();
}
```

Set `globalSetup: './e2e/global-setup.ts'` and `use: { baseURL, storageState: 'e2e/.auth/user.json' }` in `playwright.config.ts`. `globalSetup(config)` receives Playwright's resolved `FullConfig`.

## Things to know

- **Relative paths:** `storageState` paths resolve from the current working directory—run `pyro run` from the config's directory.
- **Setup tests count as tests:** Setup/teardown projects appear in summaries, `--list`, and obey `retries`.
- **Booted pages caveat:** Contexts with cookies from `storageState` or a custom `userAgent` (including `...devices['Desktop Chrome']`) never pull from [booted pages](/playwright/boot-pools) (`browser._stats` shows `pooled: 0`); booted pages require `localStorage`-only auth.

Next: [Sharding in CI](/recipes/playwright-ci-without-sharding) · [Side by side](/recipes/playwright-side-by-side) · [Network: storageState and cookies](/playwright/network#storagestate-and-cookies)
