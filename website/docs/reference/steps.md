# SDK: locators and steps

Builders exported from `@povio/pyro` construct plain data passed to [`page.run([...])`](/reference/sdk#run), which executes the whole batch in Rust via [`Pyro.run`](/reference/pyro-run) in one CDP round trip. Guides: [Locators](/e2e/locators), [Steps and checks](/e2e/steps), [Network](/e2e/network).

```ts
import { button, check, css, dialog, goto, mock, textbox } from '@povio/pyro';

await page.run([
  mock('/api/items', { json: [] }),
  goto('http://app.test/items'),
  textbox('Search').fill('panda'),
  button('Add').click(),
  dialog().hasText('Saved').button('OK').click(),
  check(css('.item')).count(1),
]);
```

## Execution semantics {#semantics}

- **Order & waiting:** Steps execute sequentially; non-matching/unready steps retry on DOM mutations or document navigations (no polling) until their timeout expires.
- **Timeouts:** Step `timeout` → `page.run(..., { timeout })` → `5000` ms (max `600000` ms).
- **Strictness:** Actions, `read` (except `count`), and single-element checks fail immediately with `strict mode violation` if multiple elements match; use `nth`, `first`, or `last`.
- **Actionability:** Actions require 1 visible, unoccluded match (`fill`/`type` also require editable; `click`/`dblclick`/`fill`/`check`/`uncheck` require enabled; `press`/`type`/`hover`/`focus`/`blur`/`wheel`/`drag` do not).
- **Settle:** Actions (`settle: true` default), `route`, `viewport`, `media`, `mouse`, and `keyboard` wait up to 1 s until quiet (no queued tasks, timers <50 ms, pending rAF, scroll/ResizeObserver callbacks, navigations <DOMContentLoaded, or requests started by the action); on cap, step continues with `settled: false` and `pending` ([guide](/guide/settling)).
- **Input timing:** Pointer action events dispatch in separate event-loop tasks, matching Chromium.

## Text matching {#text-match}

```ts
type TextMatch = string | RegExp;
```

| Input | Behavior |
| --- | --- |
| `'Save'` | Case-insensitive substring match after whitespace normalization. |
| `'Save', { exact: true }` | Case-sensitive whole-string match after normalization. For `text()`, matches only where no child also matches. |
| `/^Save( all)?$/i` | ECMAScript RegExp (`i`, `m`, `s` sent; `g`, `y`, `u` dropped; other flags rejected; `exact` ignored). |

## Top-level locators {#locators}

| Builder | Matches |
| --- | --- |
| `css(selector)` | CSS selector |
| `testId(id, attribute?)` | `[data-testid="id"]` or custom attribute |
| `text(t, opts?)` | Elements by text (`{ exact?: boolean }`) |
| `label(t, opts?)` / `placeholder(t, opts?)` | Form controls by `<label>`/`aria-label`/`aria-labelledby` or placeholder |
| `role(role, name?, opts?)` | ARIA role with optional accessible name and `RoleOptions` |
| `button`, `link`, `dialog`, `heading`, `textbox`, `checkbox`, `combobox`, `option`, `row`, `cell`, `tab`, `menuitem` | Shorthand `(name?, opts?)` for `role('<kind>', name, opts)` |
| `inFrame(frame: Locator)` | [`FrameScope`](#frame-scope) inside matching `<iframe>` |

```ts
type RoleOptions = {
  exact?: boolean; checked?: boolean | 'mixed'; pressed?: boolean | 'mixed';
  disabled?: boolean; expanded?: boolean; selected?: boolean; level?: number; includeHidden?: boolean;
};
```

For wire-only locators (`xpath`, `of`, `ariaRef`), use `new Locator({ xpath: '//h2' })` ([wire format](/reference/pyro-run#locator)).

## Locator {#locator}

Immutable builder (`new Locator(spec)`): every method returns a new `Locator` or step.

### Narrowing, scoping, and frames {#narrowing}

<span id="inner"></span><span id="frames"></span><span id="frame-scope"></span>

| Method | Effect |
| --- | --- |
| `visible(v = true)` | Filter to visible (or hidden when `false`) matches. |
| `hasText(t)` / `hasNotText(t)` | Filter by descendant text match (case-insensitive substring or regex). |
| `has(inner)` / `hasNot(inner)` | Filter by presence/absence of `inner` match inside. |
| `nth(i)` / `first()` / `last()` | Pick index (`-1` from end). Subsequent filters apply to the picked match (`of`). |
| `or(other)` / `and(other)` | Union (document order) or intersection with `other`. |
| `locator(css)` / `role` / `button` / `link` / `textbox` / `heading` / `text` / `label` / `placeholder` / `testId` | Search inside each match (`within`; `:scope` refers to scope element). |
| `frame()` / `inFrame(frame)` | Scope inside matched `<iframe>` document (`FrameScope` supports inner selectors + nested `.frame(inner)`). |

### Actions {#actions}

```ts
type ActOptions = { settle?: boolean; timeout?: number };
type PointerOptions = ActOptions & { button?: 'left' | 'right' | 'middle'; position?: { x: number; y: number }; force?: boolean };
type UploadFile = { name: string; text?: string; base64?: string; mimeType?: string };
```

| Method | Behavior |
| --- | --- |
| `click(opts?)` / `dblclick(opts?)` / `hover(opts?)` | Pointer events (`position` relative to element top-left; `force` skips hit test & enabled check). |
| `fill(value, opts?)` | Focuses editable element, selects all, inserts `value` (`Input.insertText`; `""` clears). |
| `type(text, opts?)` | Focuses element and sends key presses per character. |
| `press(key, opts?)` | Focuses element and presses key (`Enter`) or chord (`Shift+Tab`, `Control+a`). |
| `check(opts?)` / `uncheck(opts?)` | Toggles checkbox/radio if needed (clicks visible label if native control is hidden). |
| `focus()` / `blur()` | Focuses or blurs element (does not settle). |
| `upload(files, opts?)` / `dropFiles(files, opts?)` | Sets `<input type=file>` or dispatches drag-drop files (`UploadFile[]` or newline-separated browser-host paths; max 64 MiB/file). |
| `drag(to: Locator, opts?)` | Native drag-and-drop if draggable, else pointer drag. |
| `wheel(dx, dy, opts?)` | Moves pointer to element and scrolls nearest scrollable container. |
| `matchScreenshot(name, opts?)` | Compares element box against baseline ([details](#matchscreenshot)). |

Action results return `{}` or `{ settleMs, settled?, pending? }`. Pointer actions accept wire `modifiers` ([`act`](/reference/pyro-run#act)).

### read() {#read}

`locator.read(as: string, what: ReadWhat = 'text', property?: string)` stores into `RunResult.values[as]` (waits for 1 match except `count`):

| `what` | Returned value |
| --- | --- |
| `text` / `value` / `name` | Normalized text / form control value / accessible name |
| `count` | Match count (`0` included; does not wait) |
| `visible` / `focused` / `enabled` | `boolean` |
| `box` | `{ x, y, width, height }` in CSS px, or `null` if hidden |
| `css` | Computed value of `property` (required) |

## Assertions (`check`) {#check}

`check(locator)` waits until the condition holds (`opts?: { timeout?: number }`); `.not` negates the next assertion.

| Assertion | Holds when |
| --- | --- |
| `.visible(opts?)` / `.hidden(opts?)` | 1 visible match / 0 matches or 1 hidden match (`{ actual: boolean }`) |
| `.text(exp, opts?)` / `.containsText(exp, opts?)` | Normalized text equals or matches / contains `exp` |
| `.value(exp, opts?)` / `.name(exp, opts?)` | Form value or accessible name equals/matches `exp` |
| `.attribute(attr, val?, opts?)` | Attribute exists (if `val` omitted) or equals/matches `val` |
| `.css(prop, exp, opts?)` | Computed style equals `exp` |
| `.count(n, opts?)` | Exactly `n` matches |
| `.checked(exp = true, opts?)` | Checkbox/radio state matches (`"mixed"` supported on wire) |
| `.focused(exp = true, opts?)` / `.enabled(exp = true, opts?)` / `.disabled(opts?)` | Focus or enabled state matches |

### check.request() {#check-request}

`check.request(method, path: string | RegExp)` matches the request log (case-insensitive `method`; exact URL pathname for string `path`, full URL for `RegExp`) and waits for a finished request by default.

| Chained method | Effect |
| --- | --- |
| `.status(code \| codes[])` | Match HTTP status (e.g. `[200, 304]`). |
| `.count(n)` | Wait for exactly `n` matches (returns `{ count }` instead of request entry). |
| `.body(t)` / `.bodyKeys(keys)` | Match UTF-8 body (`TextMatch`) or exact top-level JSON object keys (wire also has `bodyJson`). |
| `.headers(map)` | Match request headers (case-insensitive keys, `TextMatch` values). |
| `.state('started' \| 'finished')` | `finished` (default) waits for response/error; `started` matches in-flight too. |
| `.scope('batch' \| 'context')` | `batch` (default: current `run()`) or `context` (includes prior runs on page). |
| `.responseBody(as?)` | Include `responseBody` (or base64 if `responseBodyBase64: true`) and store in `values[as]`. |
| `.as(name)` / `.timeout(ms)` | Store matched request in `values[name]` / set step timeout. |

## Navigation, scripts, and idle {#navigation}

| Step | Behavior |
| --- | --- |
| <span id="goto"></span>`goto(url, opts?)` | Full navigation waiting for `'load'` (default) or `'domcontentloaded'` (`opts`: event or `{ waitUntil?, timeout? }`). |
| <span id="route"></span>`route(url, opts?: ActOptions)` | Same-document `history.pushState` + `popstate`; settles unless `settle: false`. |
| <span id="reload"></span>`reload(opts?)` | Reloads document and waits for `load`. |
| <span id="loaded"></span>`loaded(opts?)` | Waits for current document `load` (skips initial `about:blank` on booting pool pages). |
| <span id="waitforurl"></span>`waitForUrl(url: TextMatch, opts?)` | Waits until URL matches; returns `{ url }`. |
| <span id="idle"></span>`idle(opts?)` | Waits until quiet (same criteria as settle, including `scrolls` >0.0.33); never fails (`settled: false, pending` on timeout). |
| <span id="evaluate"></span>`evaluate(expr, as?, opts?)` | Evaluates in main world, awaits returned promise, stores JSON in `values[as]` (wire supports `call`/`locator`/`all`/`arg`; [`eval`](/reference/pyro-run#eval)). |

## Network mocks {#mocks}

<span id="mock"></span><span id="unmock"></span><span id="release"></span>

- **`mock(url: TextMatch, opts?)`:** Persists on browser context across runs (`{ mockId, mocks }`).
- **`unmock(url?)`:** Removes mocks matching `url`, or all mocks if omitted (`{ removed }`).
- **`release(hold)`:** Waits for ≥ 1 held request/response and releases (`{ released }`; wire supports replacement `body`).

| `MockOptions` field | Description |
| --- | --- |
| `method`, `status` | Filter HTTP method; response status (default `200`). |
| `json` / `body` / `contentType` / `headers` | JSON (`application/json`) or text (`text/plain; charset=utf-8`) body (mutually exclusive), override type, headers. |
| `delay`, `abort`, `times` | Delay ms; `Network.ErrorReason` (`Failed`, `ConnectionRefused`, …; no response fields); max uses (≥ 1). |
| `passthrough`, `hold`, `patch` | Forward to network; park request/response under `hold`; rewrite `{ status?, headers?, json?, body? }` (`json` uses RFC 7396 merge patch on objects, implies `passthrough`). |

## Emulation, downloads, popups, and input {#emulation}

<span id="downloads-popups-mouse"></span>

| Builder | Behavior |
| --- | --- |
| `viewport(width, height)` | Resizes viewport (CSS px), fires `resize`, settles (`{ width, height }`). |
| `media({ colorScheme, reducedMotion?, media? })` | Replaces media emulation (omitted reset to `light`, `no-preference`, `screen`); settles. |
| <span id="download"></span>`download({ saveTo?, as?, timeout? })` | Waits for next download (`values[as]`: `{ url, filename, size, text?, path?, error? }`; `text` if UTF-8 ≤ 64 KiB). |
| <span id="downloadcount"></span>`downloadCount(as)` | Reads started download count without consuming records. |
| <span id="popup"></span>`popup(as?, opts?)` / <span id="switchto"></span>`switchTo(target)` | Waits for popup (`{ targetId, url }`) / targets `'main'`, `as` name, or `targetId` for subsequent steps. |
| <span id="mouse"></span>`mouse(action, opts?)` | Raw viewport mouse (`'click' \| 'dblclick' \| 'move' \| 'down' \| 'up' \| 'wheel'`, `{ x?, y?, button?, deltaX?, deltaY?, steps?, settle?, timeout? }`). `click`/`dblclick`/`move` require `x` and `y`; `steps` 1–1000. |
| <span id="keyboard"></span>`keyboard.press(key, opts?)` / `.type(text, opts?)` | Dispatches to focused element (`{ modifiers?, settle?, timeout? }`; unknown key fails immediately). |

## Screenshots and custom steps {#screenshots}

### matchScreenshot() {#matchscreenshot}

<span id="screenshot-step"></span>

`matchScreenshot(name, opts?)` and `locator.matchScreenshot(name, opts?)` compare against `<dir>/<name>.png` + `<name>.json` (display-list hash skips rasterization on hit). Names allow `[A-Za-z0-9._-@/]` (no `..`). Pass at most one of `clip`, `fullPage`, or a locator. Returns [`ScreenshotStep`](/reference/sdk#screenshot-result) (`name`, `opts`, `testDir`, `wire`).

| Option | Default | Description |
| --- | --- | --- |
| `threshold` / `maxDiffPixels` / `maxDiffPixelRatio` | `0` / `0` / — | Per-channel tolerance (0–1), allowed differing pixels, or fraction (0–1). |
| `clip` / `fullPage` | — / `false` | Document CSS px `{ x, y, width, height }` or full page. |
| `dir` / `timeout` | `__screenshots__` / step timeout | Baseline directory (relative to test file) / render timeout. |

### Custom wire steps {#types}

```ts
interface StepLike { toStep(): Record<string, unknown> }
const advance = (ms: number): StepLike => ({ toStep: () => ({ advanceTime: { ms } }) });
```

See [Pyro.run wire format](/reference/pyro-run) for all wire steps (`held`, `advanceTime`, etc.) and `LocatorSpec`.
