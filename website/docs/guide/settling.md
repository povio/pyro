# Settling and auto-waiting

Pyro replaces sleeps, polling loops, and `waitForResponse` with two in-browser rules: steps park on DOM changes until their condition holds, and actions wait until the page settles.

```ts
await page.run([
  button('Save').click(),                // retries on DOM change, then settles until quiet
  check(text('Saved')).visible(),        // parks on DOM change until visible (5 s default)
]);
```

## Steps wait for their condition

Every locator action and check waits up to **5,000 ms** by default (override via `page.run(steps, { timeout })` or `{ timeout }` per step) and re-evaluates only when the DOM or document changes:

| Step | Waits until |
| --- | --- |
| `loc.click()`, `dblclick`, `hover`, ... | Matches 1 visible, enabled, unobstructed element; scrolls into view and acts |
| `loc.fill(v)`, `press`, `type`, `check`, ... | Matches 1 visible, enabled, editable element |
| `check(loc).visible()`, `.text(...)`, `.count(n)`, ... | Assertion holds |
| `check.request(method, path)` | Matching request in this run finished (or started with `.state('started')`) |
| `goto(url)` / `waitForUrl(url)` | New document reaches `load` / URL matches |

## Actions settle

After actions (`click`, `dblclick`, `fill`, `press`, `type`, `check`, `uncheck`, `route`, `viewport`, etc.), the next step starts only when all of the following are clear at the same time (capped at **1 second**, after which the run continues and logs `pending`):

| Quiet condition | Blocks next step when |
| --- | --- |
| No queued task | Task queued on browser thread (including completed network callbacks) |
| No started request | Finite request started by the action is still in flight |
| No imminent timer | `setTimeout` due within **50 ms** |
| No animation frame | Single or double `requestAnimationFrame` callback pending |
| No observer/scroll work | Queued `ResizeObserver` work, pending `scroll` event, or scroll clamp (`> 0.0.33`; flushed immediately without waiting for frame clock) |
| No active navigation | Frame navigation short of `DOMContentLoaded` |

Microtasks always drain before a task ends. **Excluded from settling:** `setInterval`, `setTimeout > 50 ms`, pre-existing in-flight requests (long polls), SSE (`text/event-stream`), open WebSockets, `requestAnimationFrame` loops, paint-only animations (`opacity`, `transform`, colors, shadows, filters; size-changing animations within the limit still settle), and a paused `page.clock`.

### Skipping settle and `idle`

Pass `{ settle: false }` for actions that start streams or infinite polling (`focus()` and `blur()` never settle; `> 0.0.33`, read-only `evaluate` skips the extra turn). All `settle: false` actions still run one event-loop turn.

Use `idle({ timeout })` (or CDP `Pyro.idle {timeout}`) to wait for the same quiet state with zero in-flight requests allowed — it never throws and returns `{ pending, settleMs, settled }`:

```ts
const r = await page.run([evaluate('startWork()', 'ok'), idle({ timeout: 300 })]);
// r.results[1] -> { pending: { timers: 1 }, settleMs: 304.2, settled: false }
```

In `@povio/pyro/wright`, every awaited Playwright call runs as one `Pyro.run`, so `locator.click()` settles after the app reacts (unlike Chrome, which returns on dispatch), making `waitForLoadState('networkidle')` and `waitForResponse` unnecessary.

## Transient states

Because actions settle after requests finish, short-lived states like loading spinners are often gone by the next step. Hold the request with `mock` and disable settling on the trigger:

```ts
await page.run([
  mock('/api/save', { hold: 'save', json: { ok: true } }),
  button('Save').click({ settle: false }),
  check(role('progressbar')).visible(),
  release('save'), // next step starts once the page receives the reply (> 0.0.33)
  check(role('progressbar')).hidden(),
  check(text('Saved')).visible(),
]);
```

In `@povio/pyro/wright`, hold a `page.route` handler on a promise resolved after the assertion.

## Debugging hangs

Add `idle({ timeout: 2000 })` to inspect `pending` (`timers` = `< 50 ms` `setTimeout` polling loop; `requests` = long-lived request; `navigations` = stalled load), or set `PYRO_RUN_STEP_TRACE=1` to log step stages to stderr. See [Debugging failures](/e2e/debugging).
