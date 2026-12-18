# Locators

Locators are plain JSON descriptors exported from `@povio/pyro` that the browser resolves in Rust against the live DOM on each attempt.

```ts
import { button, dialog, row, label, css, text } from '@povio/pyro';

const confirm = dialog().hasText('will be closed').button('Close Position', { exact: true });
const editExport = row('Export').button('Edit');
```

## Builders & chaining

`name` and `text` accept a `string` or `RegExp`.

| Top-level builder | Scope method | Matches |
| --- | --- | --- |
| `role(r, name?, opts?)` | `loc.role(...)` | Explicit/implicit ARIA role; `opts` accepts `exact` and role states |
| `button`, `link`, `textbox`, `heading` | `loc.button`, `loc.link`, `loc.textbox`, `loc.heading` | Role shortcuts (the only roles with method shortcuts on `loc`) |
| `dialog`, `checkbox`, `combobox`, `option`, `row`, `cell`, `tab`, `menuitem` | Use `loc.role(r, ...)` | Top-level role shortcuts |
| `label(text, { exact? })` | `loc.label(...)` | `aria-label` or `<label>` associated with `input`/`textarea`/`select`/`button` |
| `placeholder(text, { exact? })` | `loc.placeholder(...)` | `input` or `textarea` with matching `placeholder` |
| `text(text, { exact? })` | `loc.text(...)` | Smallest elements matching text (inner `text()` may match the scope element itself) |
| `testId(id, attr = 'data-testid')` | `loc.testId(id)` | Matching attribute (scope method uses `data-testid`) |
| `css(selector)` | `loc.locator(selector)` | CSS selector (`:scope` refers to the outer scope element) |
| `inFrame(frameLoc)` | `loc.frame()` / `loc.inFrame(frameLoc)` | Searches inside an iframe's document |

## Filters, picks & combinators

Methods return a new locator and apply in call order (`css('li').hasText('a').first()` ≠ `css('li').first().hasText('a')`).

| Method | Behavior |
| --- | --- |
| `.visible(visible = true)` | Layout box has non-zero width and height (or `false` for invisible) |
| `.hasText(text)` / `.hasNotText(text)` | Case-insensitive substring (no `exact` option) or `RegExp` anywhere inside; multiple calls stack |
| `.has(loc)` / `.hasNot(loc)` | Contains (or omits) at least one match of `loc` |
| `.first()` / `.last()` / `.nth(i)` | Pick by 0-based index (negative counts from end; out-of-range waits) |
| `a.or(b)` / `a.and(b)` | Union in document order / intersection of `a` and `b` |

## Role states

`role()` and role shortcuts accept Playwright `getByRole` options in addition to `exact`:

| Option | Matches |
| --- | --- |
| `level` | Heading level (`<h2>`, `aria-level`) |
| `checked` / `pressed` | `true`, `false`, or `'mixed'` |
| `selected` / `expanded` | `true` or `false` (`aria-selected` / `<option>`, `aria-expanded`) |
| `disabled` | Natively disabled or `aria-disabled` on element or ancestor |
| `includeHidden` | Include elements hidden from the accessibility tree |

## Text matching & hidden elements

- **Strings:** Case-insensitive substring after whitespace normalization; `{ exact: true }` requires exact case-sensitive normalized equality.
- **`RegExp`:** Tested against normalized text (ignores `exact`); keeps `i`, `m`, `s` flags and drops `g`, `y`, `u`. Runs with JS semantics.
- **`text()` semantics:** Matches an element whose normalized text matches when no child matches. Ignores `<script>`, `<style>`, `<noscript>`, `<head>`; `<input type=submit|button|reset>` uses its `value`.
- **Hidden elements:** Role locators skip elements hidden from the accessibility tree (`display: none`, `visibility: hidden`, `aria-hidden="true"`). `text`, `css`, `testId`, `label`, `placeholder` match hidden elements too—chain `.visible()` when duplicate hidden DOM exists.

## Strict mode

All actions, `read()` (except `'count'`), and all `check()` assertions (except `.count()`) require **exactly one match**. Multiple matches fail immediately without waiting for timeout (listing up to 5 elements). Scope, filter, or pick to disambiguate.

## Iframes

`loc.frame()` returns a scope exposing `locator`, `role`, `button`, `link`, `textbox`, `text`, `label`, `placeholder`, `testId`, and nested `frame()`:

```ts
css('#editor').frame().button('Bold');
css('#outer').frame().frame(css('#inner')).button('OK');
```

## Raw `Locator` specs & priority

Prefer `role` + accessible name → `label`/`placeholder`/`text` → `testId` → `css`. For wire-only fields (`xpath`, `of`), instantiate `Locator` directly (`new Locator({ xpath: '//h2' })` or `new Locator({ of: { role: 'button', nth: 0 }, filter: { hasText: 'Bold' } })`). See [SDK: locators and steps](/reference/steps) and [Pyro.run wire format](/reference/pyro-run).
