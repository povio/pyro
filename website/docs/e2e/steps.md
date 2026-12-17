# Steps and checks

`page.run(steps, opts?)` runs a sequence of steps inside the browser; each step waits until its condition holds before the next begins. For network steps see [Requests and mocks](/e2e/network); for `matchScreenshot` see [Visual tests](/e2e/screenshots).

```ts
import {
  button, check, label, text, css, goto, route, reload, waitForUrl, loaded, idle,
  evaluate, viewport, media, popup, switchTo, download, downloadCount, mouse, keyboard,
} from '@povio/pyro';
```

## Timeouts & settling

Default step timeout is **5,000 ms** (capped at 600,000 ms by the browser). Override per run (`page.run(steps, { timeout: 10_000 })`) or per step (`{ timeout: 20_000 }`, or `.timeout(20_000)` on `check.request`).

Actions (except `focus`/`blur`), `mouse`, `route`, `viewport`, and `media` **settle** before the next step: waiting up to **1,000 ms** until tasks, action-started requests, timers ≤50 ms, animation frames, scroll/ResizeObserver updates, and navigations (`DOMContentLoaded`) clear. Pass `{ settle: false }` on actions whose requests never finish (e.g. polling or held mocks); if settling hits 1,000 ms, execution continues with `{ settled: false, pending }` in `r.results[i]`.

## Actions

Every locator action enforces [strict mode](/e2e/locators#strict-mode), waits for attached + visible, scrolls into view, and checks pointer cover (`click`, `dblclick`, `hover`, `drag`). `click`, `dblclick`, `fill`, `check`, `uncheck` also require enabled. All accept `{ settle?: boolean; timeout?: number }`.

| Step | Behavior | Result |
| --- | --- | --- |
| `loc.click(opts?)`, `loc.dblclick(opts?)`, `loc.hover(opts?)` | Pointer move + click/dblclick/hover (`opts`: `button`: `'left'\|'right'\|'middle'`, `position`: `{x,y}`, `force`: `boolean`) | `{ settleMs }` |
| `loc.fill(value, opts?)` | Selects all and replaces text in input, textarea, or contenteditable (`''` clears; rejects malformed `<input type=time>`) | `{ settleMs }` |
| `loc.type(text, opts?)` | Focuses and sends individual key presses | `{ settleMs }` |
| `loc.press(key, opts?)` | Focuses and sends key or chord | `{ settleMs }` |
| `loc.check(opts?)`, `loc.uncheck(opts?)` | Toggles checkbox/radio to target state (clicks visible `<label>` if native input is visually hidden) | `{ settleMs }` |
| `loc.focus()`, `loc.blur()` | Moves focus without settling | `{}` |
| `loc.upload(files, opts?)`, `loc.dropFiles(files, opts?)` | Sets `<input type=file>` or dispatches drag/drop (`File` data) | `{ files, settleMs }` |
| `loc.drag(target, opts?)` | Native drag-and-drop if drag source, else pointer drag | `{ native, settleMs }` |
| `loc.wheel(deltaX, deltaY, opts?)` | Hovers and dispatches `wheel` / scrolls container | `{ settleMs }` |

### Files & keys

- **Files** (`upload`, `dropFiles`): pass `'/path/file.pdf'` (browser-local path, newline-separated for multiple) or `[{ name, text | base64, mimeType? }]` (max 64 MiB per file).
- **Keys** (`press`): single chars (`a`, `A`, `/`), named keys (`Enter`, `Tab`, `Escape`, `Backspace`, `Delete`, `Space`, `ArrowLeft/Up/Right/Down`, `Home`, `End`, `PageUp`, `PageDown`, `F1`–`F12`), and chords (`Shift+Tab`, `ControlOrMeta+A` using `Shift`, `Control`, `Alt`, `Meta`, `ControlOrMeta`).
- **Focused keyboard:** `keyboard.press(key, opts?)` and `keyboard.type(text, opts?)` accept `{ modifiers?, settle?, timeout? }` and target the currently focused element (or `body`).

## Checks & reads

`check(loc)` retries on DOM changes until it holds; negate any check with `check(loc).not`. All except `count` enforce strict mode.

| Check | Holds when | Read (`loc.read(as, what, prop?)`) |
| --- | --- | --- |
| `.visible()` / `.hidden()` | Visible box exists / no match or no visible box | `'visible'` (`boolean`) |
| `.text(s \| re)` / `.containsText(s \| re)` | Normalized text equals `s` (case-sensitive) or matches `re` / contains `s` | `'text'` (default) |
| `.value(s \| re)` | Form control value equals `s` or matches `re` | `'value'` |
| `.attribute(name, val?)` | Attribute exists (and equals `val` or matches `re` if given) | — |
| `.count(n)` | Matches exactly `n` elements (no strict mode) | `'count'` (immediate, no wait) |
| `.checked(b = true)` | Checkbox/radio checked state matches | — |
| `.css(prop, val)` | Computed style property equals `val` (colors as `rgb(r, g, b)`) | `'css'` (3rd arg `prop` required) |
| `.focused(b = true)` | Element focus matches | `'focused'` |
| `.name(s)` | Normalized accessible name equals `s` | `'name'` |
| `.enabled(b = true)` / `.disabled()` | Enabled state matches | `'enabled'` |
| — | — | `'box'` (`{ x, y, width, height } \| null`) |

## Navigation, JS evaluation, viewport & media

| Step | Behavior | Options / Result |
| --- | --- | --- |
| `goto(url, opts?)` | Navigates and waits for `'load'` or `'domcontentloaded'` | `{ waitUntil?, timeout? }` or `waitUntil` string / `{}` |
| `route(url, opts?)` | Same-document `pushState` + `popstate` (fails on `about:blank`) | `{ settle?, timeout? }` / `{ settleMs }` |
| `reload(opts?)` / `loaded(opts?)` | Reloads or waits for current document `load` | `{ timeout? }` / `{}` |
| `waitForUrl(s \| re, opts?)` | Waits for URL substring or `RegExp` | `{ timeout? }` / `{ url }` |
| `idle(opts?)` | Waits until page quiet + no requests in flight; never fails | `{ timeout? }` / `{ settleMs, settled?, pending? }` |
| `evaluate(expr, as?, opts?)` | Evaluates JS string in page, awaits promises, stores JSON in `values[as]` | `{ timeout? }` / value |
| `viewport(w, h)` | Resizes viewport mid-run and settles | `{ width, height, settleMs }` |
| `media({ colorScheme, reducedMotion?, media? })` | Emulates media (`light`\|`dark`\|`no-preference`, `reduce`\|`no-preference`, `screen`\|`print`); omitted fields reset | `{ settleMs }` |

## Popups, downloads & raw mouse

| Step | Behavior |
| --- | --- |
| `popup(as?, opts?)` / `switchTo(target)` | Waits for `window.open`/`_blank` (`values[as]` = `{ targetId, url }`); switches subsequent steps (`check.request`, `download`, etc.) to `as`, target ID, or `'main'` (`r.requests` stays on `'main'`) |
| `download({ as?, saveTo?, timeout? })` | Waits for download; `values[as]` = `{ url, filename, size, text?, path? }` (`text` for UTF-8 ≤64 KiB; `saveTo` dir writes file) |
| `downloadCount(as)` | Stores cumulative download count for this page in `values[as]` |
| `mouse(action, opts?)` | Viewport coordinates without actionability checks: `'click'`, `'dblclick'`, `'move'` (`steps`: 1–1000), `'down'`, `'up'`, `'wheel'` with `{ x?, y?, button?, deltaX?, deltaY?, steps?, settle?, timeout? }` |

## Wire-only steps

Any `{ toStep: () => step }` object passes straight to `Pyro.run` (untyped in SDK; see [Pyro.run wire format](/reference/pyro-run)):

| Wire step / field | Behavior |
| --- | --- |
| `{ advanceTime: { ms } }` | Jumps `Date` forward and fires timers due within `ms` (max 1 day; real network `delay` mocks unaffected) |
| `act.modifiers: ['Shift', ...]` | Modifiers held during pointer actions |
| `check` with `assert: 'description'` | Checks accessible description (`aria-describedby`, `aria-description`, `title`) |
| `eval` with `call`, `locator`, `all`, `arg` | Invokes function expression with matched element(s) and JSON arg |
| `{ held: { hold, count, status, as? } }` | Waits for `count` responses parked under `hold` with given statuses |
| `release.body` | Overrides body of a held passthrough response on release |
