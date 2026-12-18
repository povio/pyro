# Quick start

Run your first Playwright test, native `page.run` test, or signed-in scrape in under five minutes using `--static` to serve a local directory without a web server.

```sh
mkdir pyro-start && cd pyro-start && bun init -y && bun add --dev @povio/pyro
```

Save this test app as `site/index.html` for all three examples:

```html
<!doctype html><html><head><title>Todo</title></head><body>
  <h1>Todos</h1><p id="user"></p>
  <label>New todo <input id="new" /></label><button id="add">Add</button>
  <ul id="list"></ul>
  <script>
    const token = localStorage.getItem('token');
    document.getElementById('user').textContent = token ? 'Signed in as ' + token : 'Signed out';
    document.getElementById('add').addEventListener('click', async () => {
      const input = document.getElementById('new');
      const li = document.createElement('li');
      li.textContent = input.value;
      await new Promise((r) => setTimeout(r, 20));
      document.getElementById('list').append(li);
      input.value = '';
    });
  </script>
</body></html>
```

## 1. Run a Playwright test unchanged

Swap `@playwright/test` imports for `@povio/pyro/wright` — no Playwright installation needed.

`playwright.config.ts`:
```ts
import { defineConfig } from '@povio/pyro/wright';

export default defineConfig({
  testDir: './e2e',
  use: {
    baseURL: 'http://app.test',
    pyro: { args: ['--static', `http://app.test=${import.meta.dirname}/site`] },
  },
});
```

`e2e/todo.spec.ts`:
```ts
import { test, expect } from '@povio/pyro/wright';

test('adds a todo', async ({ page }) => {
  await page.goto('/');
  await expect(page).toHaveTitle('Todo');
  await page.getByLabel('New todo').fill('Buy milk');
  await page.getByRole('button', { name: 'Add' }).click();
  await expect(page.getByRole('listitem')).toHaveText(['Buy milk']);
});
```

```sh
bunx pyro run
```

`pyro run` requires Bun on `PATH`, defaults to half the CPUs, and supports Playwright flags (`-c`, `--project`, `-j`, `-g`, `--retries`, `-u`). Next: [Migrating a suite](/playwright/migration).

## 2. Write a native `page.run` test

Send an entire scenario in one command with pre-booted [profiles](/guide/profiles) (`localStorage` seeded ahead of time).

`tests/todo.test.ts`:
```ts
import { afterAll, beforeAll, expect, test } from 'bun:test';
import { Pyro, button, check, label, role } from '@povio/pyro';

let pyro: Pyro;

beforeAll(async () => {
  pyro = await Pyro.launch({ args: ['--static', `http://app.test=${import.meta.dirname}/../site`] });
  await pyro.profile('user', { url: 'http://app.test/', localStorage: { token: 'ada' } });
});
afterAll(() => pyro.close());

test('adds a todo', async () => {
  await using page = await pyro.page({ as: 'user' });
  const r = await page.run([
    check(role('paragraph')).text('Signed in as ada'),
    label('New todo').fill('Buy milk'),
    button('Add').click(), // settles: waits for the 20 ms timer
    check(role('listitem')).count(1),
    role('listitem').read('first'),
  ]);
  expect(r.values.first).toBe('Buy milk');
});
```

```sh
bun test --timeout 10000 tests/todo.test.ts
```

Use `--timeout` larger than the 5,000 ms default step timeout so failures throw `RunError` with the failing step instead of a generic test timeout. `await using` closes pages immediately so the pool refills. Next: [Your first test](/e2e/first-test).

## 3. Save a signed-in profile and scrape

`scrape.ts` (works in Bun or Node 22+ `.mjs`):
```ts
import { Pyro, check, css, evaluate } from '@povio/pyro';

const pyro = await Pyro.launch({ args: ['--static', `http://app.test=${import.meta.dirname}/site`] });
try {
  await pyro.profile('signed-in', { url: 'http://app.test/', localStorage: { token: 'ada' } });
  await using page = await pyro.page({ as: 'signed-in' });
  const r = await page.run([
    check(css('#user')).text('Signed in as ada'),
    evaluate(`({ title: document.title, user: document.querySelector('#user').textContent })`, 'data'),
  ]);
  console.log(r.values.data);
} finally {
  pyro.close();
}
```

```sh
bun scrape.ts
```

`evaluate(expr, name)` awaits returned promises and stores JSON under `r.values[name]`. Next: [Choosing an API](/guide/choosing-an-api), [Settling](/guide/settling), [Fork mode](/guide/fork-mode).
