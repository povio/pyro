# Assertions (expect)

`expect` from `@povio/pyro/wright` provides Playwright's auto-retrying web-first matchers on locators, pages, and `APIResponse`, delegating synchronous generic matchers to Bun's Jest-compatible `expect`.

```ts
import { test, expect } from '@povio/pyro/wright';

test('cart', async ({ page }) => {
  await page.goto('/cart');
  await expect(page).toHaveTitle(/Cart/);
  await expect(page.getByRole('listitem')).toHaveCount(3);
  await expect(page.getByTestId('total')).toHaveText('$42.00');
  await expect.soft(page.getByRole('button', { name: 'Pay' })).toBeEnabled();
});
```

## How web-first matchers wait

Default timeout is `5,000` ms (`expect.timeout` in config, or per-call `{ timeout }`). Matchers requiring a single element throw a strict mode violation if multiple match.

- **Browser-side (single command, re-checked on DOM mutation)**: `toBeVisible`, `toBeHidden`, `toBeEnabled`, `toBeDisabled`, `toBeFocused`, `toBeChecked`, `toHaveCount`, and plain-string `toHaveText`, `toContainText`, `toHaveValue`, `toHaveAttribute(name, value)`, `toHaveAccessibleName`.
- **Polled (0, 50, 100, 250, 500, 1000 ms intervals)**: all other web-first matchers, plus the ones above when using a RegExp, `ignoreCase`, or `useInnerText`.

## Locator matchers

| Matcher | Options | Notes |
| --- | --- | --- |
| `toBeAttached()` | `attached`, `timeout` | |
| `toBeChecked()` | `checked`, `indeterminate`, `timeout` | Inputs and `aria-checked` roles. |
| `toBeDisabled()` / `toBeEnabled()` | `enabled`, `timeout` | |
| `toBeEditable()` | `editable`, `timeout` | |
| `toBeEmpty()` | `timeout` | Empty value for inputs, else no text. |
| `toBeFocused()` | `timeout` | |
| `toBeHidden()` / `toBeVisible()` | `visible`, `timeout` | |
| `toBeInViewport()` | `ratio`, `timeout` | |
| `toContainClass(names)` | `timeout` | String or array (one per element). |
| `toContainText(text)` | `ignoreCase`, `useInnerText`, `timeout` | String, RegExp, or ordered array. |
| `toHaveAccessibleDescription(text)` | `ignoreCase`, `timeout` | Reads `aria-description`, else `title` (`aria-describedby` not followed). |
| `toHaveAccessibleName(text)` | `ignoreCase`, `timeout` | Plain string uses browser accessible name; RegExp/`ignoreCase` reads `aria-label` else text content. |
| `toHaveAttribute(name, value?)` | `ignoreCase`, `timeout` | Omit `value` to assert attribute existence. |
| `toHaveClass(value)` | `timeout` | String, RegExp, or array. |
| `toHaveCount(n)` | `timeout` | |
| `toHaveCSS(name, value)` | `timeout` | Computed style. |
| `toHaveId(id)` | `timeout` | |
| `toHaveJSProperty(name, value)` | `timeout` | Compared as JSON. |
| `toHaveRole(role)` | `timeout` | Explicit `role` attribute only (ignores implicit HTML roles). |
| `toHaveScreenshot(name?, opts?)` | [Snapshots](/playwright/snapshots) | Rendered by Pyro; `.not` unsupported. |
| `toHaveText(text)` | `ignoreCase`, `useInnerText`, `timeout` | String, RegExp, or ordered array; normalized whitespace. |
| `toHaveValue(value)` / `toHaveValues(values)` | `timeout` | `toHaveValues` is for `<select multiple>`. |
| `toMatchAriaSnapshot(template?)` | `name`, `timeout` | See [ARIA snapshots](/playwright/advanced#aria-snapshots). |

`toHaveAccessibleErrorMessage` is not implemented.

## Page and API response matchers

| Target | Matcher | Notes |
| --- | --- | --- |
| `Page` | `toHaveTitle(text)` | String or RegExp. |
| `Page` | `toHaveURL(url, { ignoreCase })` | String (resolved against `baseURL`), RegExp, or `(url: URL) => boolean`; re-checked on `pushState`. |
| `Page` | `toHaveScreenshot(name?, opts?)` | See [Snapshots](/playwright/snapshots). |
| `APIResponse` | `toBeOK()` | Status 200–299; failure prints status and up to 1,000 chars of body. |

`expect(frame)` has no web-first matchers.

## Generic matchers, modifiers, and `extend`

- **Generic & asymmetric matchers**: All other matchers (`toBe`, `toEqual`, `toContain`, `toMatchObject`, `.resolves`, `expect.any`, `expect.arrayContaining`, `expect.assertions`, `expect.addSnapshotSerializer`, etc.) delegate synchronously to Bun's `expect`. `toMatchSnapshot` is Playwright's file snapshot ([Snapshots](/playwright/snapshots#tomatchsnapshot)).
- **Custom messages**: `expect(locator, 'save confirmation').toBeVisible()` or `expect(val, { message: 'cart total' }).toBe(42)`.
- **`expect.soft` & `expect.configure`**: `expect.soft(loc).toHaveText('Ada')` records errors without aborting (`N soft assertions failed:`). `expect.configure({ timeout, soft, message })` creates a preconfigured `expect`.

```ts
// Poll a value until a matcher passes (defaults: expect timeout, intervals [100, 250, 500, 1000])
await expect.poll(async () => (await page.request.get('/api/jobs/1')).json(), {
  timeout: 10_000,
  intervals: [250, 500],
}).toMatchObject({ state: 'done' });

// Retry a block until it stops throwing (default timeout 0 = test timeout; .not.toPass unsupported)
await expect(async () => {
  expect((await page.request.get('/api/health')).status()).toBe(200);
}).toPass({ timeout: 15_000, intervals: [1_000] });
```

```ts
// Custom async matchers via expect.extend
import { expect as base, type Locator } from '@povio/pyro/wright';

export const expect = base.extend({
  async toHaveAmount(locator: Locator, expected: number) {
    const amount = Number((await locator.textContent())?.replace(/[^0-9.]/g, ''));
    return {
      pass: amount === expected,
      message: () => `expected ${expected}${this.isNot ? ' not' : ''}, got ${amount}`,
    };
  },
});
```

`extend` receives `this.isNot`, `this.timeout`, and `this.utils` (`printReceived`, `printExpected`, `stringify`). At runtime it mutates the shared `expect`; import the extended `expect` for types (note `.not.customMatcher()` on a `Locator` is a TypeScript limitation even though it works at runtime).

## Next

- [Locators and selectors](/playwright/locators)
- [Screenshots and snapshots](/playwright/snapshots)
