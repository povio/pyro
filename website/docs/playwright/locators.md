# Locators and selectors

Locators are lazy, strict, auto-waiting descriptors resolved inside the browser—each awaited call runs locating, actionability checks, execution, and page settling in a single browser command.

```ts
const row = page.getByRole('row').filter({ hasText: 'INV-1042' });
await row.getByRole('button', { name: 'Edit' }).click();
await expect(row.getByRole('cell').nth(2)).toHaveText('Paid');
```

## `getBy*` locators

| Method | Options / Limits |
| --- | --- |
| `getByRole(role, opts)` | Matches ARIA role; supports `name`, `exact`, and state flags (below). |
| `getByText(text, { exact })` | Case-insensitive substring by default; string or RegExp. |
| `getByLabel(text, { exact })` | Matches `<label>` or `aria-label`; string or RegExp. |
| `getByPlaceholder(text, { exact })` | String or RegExp. |
| `getByAltText(text, { exact })` | String only (RegExp throws `"not supported yet"`). |
| `getByTitle(text, { exact })` | String only (RegExp throws `"not supported yet"`). |
| `getByTestId(id)` | String only (RegExp throws); reads `use.testIdAttribute` (`data-testid`). |

`getByRole` accepts `name` (string or RegExp), `exact`, `checked`, `pressed`, `disabled`, `expanded`, `selected`, `level`, and `includeHidden` (unknown options throw). `selectors.setTestIdAttribute()` is a no-op; configure `use.testIdAttribute` instead. Roles and accessible names use the browser's own computation (shared with `ariaSnapshot()`).

## Narrowing and combining

| Method | Notes |
| --- | --- |
| `locator(selectorOrLocator, opts)` | Searches inside match; accepts `filter` options. |
| `filter({ has, hasNot, hasText, hasNotText, visible })` | `has` and `hasNot` accept locators. |
| `nth(i)`, `first()`, `last()` | Negative `nth` counts from end; chained filters/indices apply to the picked element. |
| `and(locator)`, `or(locator)` | Both locators must belong to the same frame. |
| `all()`, `count()` | `all()` returns one locator per match; `count()` does not wait. |

Actions and single-element reads fail with a strict mode violation if multiple elements match (e.g. `strict mode violation: {"name":"Buy","role":"button"} matched 2 elements: <button> "Buy", <button> "Buy"`).

## Frames

```ts
await page.frameLocator('#payment').getByLabel('Card number').fill('4242...');
await page.locator('#payment').contentFrame().getByRole('button', { name: 'Pay' }).click();
await page.frame({ name: 'payment' })?.getByLabel('Card number').fill('4242...');
```

- `FrameLocator` supports `locator`, `getBy*`, nested `frameLocator`, and `owner()`. Deprecated `first()`, `last()`, `nth()` are omitted (narrow the `<iframe>` locator before `contentFrame()`).
- Calling `page.frames()`, `page.frame()`, `childFrames()`, or `parentFrame()` tags listed `<iframe>` elements with `data-pyro-frame`.
- `Frame` `evaluate`, `content`, `title`, `waitForFunction`, and `waitForLoadState` on child frames run via the `<iframe>` window; cross-origin frames throw `"the frame has no window (cross-origin or detached)"`.

## Selector strings

| Kind | Syntax / Example |
| --- | --- |
| CSS | `button.primary`, `css=button.primary` (`:has()`, `:is()`, `:not()`) |
| Text | `text=Sign in`, `"Sign in"` |
| ID & test ID | `id=main`, `data-testid=save`, `data-test-id=save`, `data-test=save` |
| Role | `role=button[name="Buy"]` (plus `checked`, `pressed`, `disabled`, `level`, etc.) |
| XPath & chains | `xpath=//li` (`//`, `..`, `(//`), `#list >> li >> nth=-1`, `li >> visible=true` |
| ARIA ref | `aria-ref=e5` |
| Pseudo-classes | `:has-text("t")`, `:text("t")`, `:text-is("t")`, `:text-matches("re", "f")` |
| Visibility & match | `:visible`, `:nth-match(sel, n)` (standalone), `:light(sel)` |
| Internal engines | `internal:role`, `internal:text`, `internal:label`, `internal:has` (full list below) |

- **`role=` attributes:** `[checked]`, `[pressed]`, `[disabled]`, `[expanded]`, `[selected]`, `[level=2]`, `[include-hidden]`.
- **Supported `internal:` engines:** `internal:role`, `internal:text`, `internal:label`, `internal:attr`, `internal:testid`, `internal:has`, `internal:has-not`, `internal:has-text`, `internal:has-not-text`, `internal:and`, `internal:or`, `internal:chain`, `internal:control=enter-frame`.

**Unsupported selectors** (all throw): deprecated layout pseudo-classes (`:left-of()`, `:right-of()`, `:above()`, `:below()`, `:near()`), `+` / `~` directly after a Playwright pseudo-class (`li:has-text("A") + li`), `selectors.register()`, unknown `internal:` engines, and RegExp in `getByTestId`/`getByAltText`/`getByTitle`.

## Shadow DOM

`getByText` pierces open shadow roots; CSS selectors, `getByRole`, `getByLabel`, and `getByPlaceholder` do not. Locate shadow DOM elements by text or through the host element.

## Actions and reads

| Method | Supported options | Notes |
| --- | --- | --- |
| `click()`, `dblclick()`, `tap()` | `button`, `clickCount` (1 or 2), `modifiers`, `position`, `force`, `trial`, `timeout` | `clickCount > 2` throws; `delay` ignored; `tap()` is a click. |
| `hover()` | `modifiers`, `position`, `force`, `trial`, `timeout` | |
| `fill(val)`, `clear()`, `press(key)`, `pressSequentially(text)` | `timeout` | `force` and `delay` ignored. |
| `check()`, `uncheck()`, `setChecked(v)` | `trial`, `timeout` | `force` ignored. |
| `selectOption(values)` | `timeout` | Value, label, `{ value, label, index }`, array, or `null`. |
| `setInputFiles(files)` | `timeout` | Paths or `{ name, mimeType, buffer }`. |
| `focus()`, `blur()` | `timeout` | Do not wait for page settling. |
| `dragTo(target)` | `timeout` | Position options ignored. |
| `dispatchEvent(type, init)` | `timeout` | Selects `MouseEvent`, `KeyboardEvent`, `FocusEvent`, etc. |
| `scrollIntoViewIfNeeded()`, `selectText()` | `timeout` | |
| `highlight()` | — | No-op. |

`trial: true` runs visibility/enabled checks only; keys held via `page.keyboard.down()` apply to subsequent clicks and presses.

**Reads**: `textContent`, `innerText`, `innerHTML`, `inputValue`, `getAttribute`, `allTextContents`, `allInnerTexts`, `boundingBox`, `isVisible` (no wait), `isHidden` (no wait), `isEnabled`, `isDisabled`, `isChecked`, `isEditable`, `evaluate`, `evaluateAll`, `evaluateHandle`, `elementHandle`, `elementHandles`, `ariaSnapshot`, `screenshot`, `waitFor({ state })` (`attached`, `detached`, `visible`, `hidden`). `locator.describe()` is not implemented.

## Next

- [Assertions](/playwright/assertions)
- [Triage the first red run](/recipes/playwright-triage-first-failures#elements-inside-a-shadow-root)
