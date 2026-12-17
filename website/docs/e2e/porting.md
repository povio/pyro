# Porting from Playwright

Existing Playwright suites run unchanged on `@povio/pyro/wright` via `pyro run` ([Migrating a suite](/playwright/migration)). Port latency-critical tests to the native `page.run([...])` driver to eliminate per-call CDP round trips and per-test app boots (`bench/results/pyro-tos-e501cef`: 34–44 ms stock Playwright → 14.7 ms `@povio/pyro/wright` → 6.8 ms native pre-booted → 2.7 ms over 4 connections).

Keep `@povio/pyro/wright` for HAR replay/recording, `page.clock` (beyond `advanceTime`), ARIA snapshots, JS/element handles, coverage, `page.on(...)` listeners, and `test.step`.

## Before & after

```ts
// Before (@povio/pyro/wright)
test('adds a todo', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('token', 'test-token'));
  await page.goto('/');
  await page.getByLabel('New todo').fill('Buy milk');
  const created = page.waitForResponse((r) => r.url().endsWith('/api/items') && r.request().method() === 'POST');
  await page.getByRole('button', { name: 'Add' }).click();
  expect((await created).status()).toBe(201);
  await expect(page.getByText('Added Buy milk')).toBeVisible();
});

// After (@povio/pyro — profile boots once in beforeAll)
test.concurrent('adds a todo', async () => {
  await using page = await pyro.page({ as: 'user' });
  await page.run([
    label('New todo').fill('Buy milk'),
    button('Add').click(),
    check.request('POST', '/api/items').status(201),
    check(text('Added Buy milk')).visible(),
  ]);
});
```

## API mapping

### Locators & input

| Playwright | Native (`@povio/pyro`) |
| --- | --- |
| `getByRole(role, { name, exact, ...states })` | `role(role, name, opts)` or `button`, `link`, `heading`, `dialog`, `textbox`, `tab` |
| `getByRole('checkbox' \| 'combobox' \| ...)` | `checkbox`, `combobox`, `option`, `row`, `cell`, `menuitem` |
| `getByLabel` / `getByPlaceholder` / `getByText` / `getByTestId` / `locator` | `label` / `placeholder` / `text` / `testId` / `css` |
| `loc.getByRole(...)` / `loc.filter({ hasText, hasNotText, has, hasNot, visible })` | `loc.role(...)` / `.hasText`, `.hasNotText`, `.has`, `.hasNot`, `.visible()` |
| `.first()`, `.last()`, `.nth(i)`, `.and()`, `.or()` | Same (filters after pick apply to the picked element) |
| `frameLocator('#ed').getByRole(...)` | `css('#ed').frame().role(...)` |
| XPath | `new Locator({ xpath })` ([Locators](/e2e/locators#raw-locator-specs-priority)) |
| `click`, `dblclick`, `hover`, `focus`, `blur` | `.click`, `.dblclick`, `.hover`, `.focus`, `.blur` |
| `fill`, `pressSequentially`, `press`, `check`, `uncheck` | `.fill`, `.type`, `.press`, `.check`, `.uncheck` |
| `setInputFiles`, `dragTo` | `.upload`, `.drag` |
| `page.keyboard.press` / `type`, `page.mouse.*` | `keyboard.press` / `type`, `mouse(action, opts)` / `loc.wheel(dx, dy)` |

### Assertions

| Playwright | Native (`@povio/pyro`) |
| --- | --- |
| `toBeVisible()` / `toBeHidden()` / `toHaveCount(n)` | `check(loc).visible()` / `.hidden()` / `.count(n)` |
| `toHaveText(t)` / `toContainText(t)` / `toHaveValue(v)` / `toHaveAttribute(k, v?)` | `.text(t)` / `.containsText(t)` / `.value(v)` / `.attribute(k, v?)` |
| `toBeChecked()` / `toHaveCSS(p, v)` / `toBeFocused()` | `.checked()` / `.css(p, v)` / `.focused()` |
| `toHaveAccessibleName(n)` / `toBeEnabled()` / `toBeDisabled()` | `.name(n)` / `.enabled()` / `.disabled()` |
| `.not.<matcher>` / `expect.poll(() => loc.count()).toBe(1)` | `check(loc).not.<check>` / `check(loc).count(1)` |
| `expect(page).toHaveURL(u)` / `toHaveScreenshot(n)` | `waitForUrl(u)` / `matchScreenshot(n)` |

### Navigation, network & pages

| Playwright | Native (`@povio/pyro`) |
| --- | --- |
| `newContext({ storageState })` + `goto` | `pyro.profile(name, { url, localStorage })` once, then `pyro.page({ as, route })` |
| `goto` / `reload` / `waitForURL` / `waitForLoadState('load' \| 'networkidle')` | `goto` / `reload` / `waitForUrl` / `loaded()` / `idle()` (rarely needed; actions settle) |
| `waitForResponse` + `click` | `loc.click()`, then `check.request(method, path).status(200)` |
| `page.route` (`fulfill`, `abort`, `continue`, `fetch`+`fulfill`), `unroute` | `mock(url, { json \| abort \| passthrough \| patch })`, `unmock(url)` |
| `evaluate(fn)` / `addInitScript` | `evaluate('expr', 'as')` (string) / profile or `page({ initScripts })` |
| `setViewportSize` / `emulateMedia` | `viewport(w, h)` / `media(...)` |
| `waitForEvent('popup' \| 'download')` | `popup('name')` + `switchTo('name')` / `download({ as, saveTo })` |
| `page.clock.runFor(ms)` | Wire step `{ advanceTime: { ms } }` ([Steps](/e2e/steps#wire-only-steps)) |
| `textContent()`, `inputValue()`, `count()`, `isVisible()`, `boundingBox()` | `loc.read(as, 'text' \| 'value' \| 'count' \| 'visible' \| 'box')` |

## Porting checklist

1. Delete `waitForTimeout`, retry loops, UI logins in `beforeEach`, and UI data seeding—move auth to profiles and seeding to API calls.
2. Group UI steps into one `page.run([...])` (split only if test JS/API calls must run mid-flow); move `waitForResponse` after the triggering action as `check.request`.
3. See [Writing tests with AI agents](/e2e/ai-agents) to automate porting with `LLM.md`.
