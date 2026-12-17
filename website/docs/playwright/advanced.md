# Clock, coverage, ARIA and more

Playwright's fake clock, V8-format JS/CSS coverage, ARIA snapshots (`mode: 'ai'`), CDP sessions, downloads, popups, dialogs, file choosers, workers, handles, and input devices work with minor differences noted below.

```ts
await page.clock.install({ time: new Date('2026-01-01T09:00:00Z') });
await page.goto('/dashboard');
await page.clock.fastForward('30:00');
await expect(page.getByText('Session expired')).toBeVisible();
```

## Clock

`page.clock` and `context.clock` share one context clock (`install`, `fastForward`, `runFor`, `pauseAt`, `resume`, `setFixedTime`, `setSystemTime`), accepting epoch ms, date strings, `Date`, or `'mm:ss'`/`'hh:mm:ss'` ticks. It patches `Date`, `Intl.DateTimeFormat`, `setTimeout`/`setInterval`, `requestAnimationFrame`, `requestIdleCallback`, `performance.now`, `AbortSignal.timeout`, and `Event.timeStamp` across all frames and future navigations via init scripts.

`runFor`, `fastForward`, `pauseAt`, and real time advance both wall and monotonic clocks; `setSystemTime` / `setFixedTime` affect wall time only. **A paused clock does not block action settling**—actions settle once real page work is idle, and fake timers fire only when advanced.

## Coverage

```ts
await page.coverage.startJSCoverage();
await page.coverage.startCSSCoverage();
await page.goto('/');
const [js, css] = await Promise.all([
  page.coverage.stopJSCoverage(),
  page.coverage.stopCSSCoverage(),
]);
```

Returns Chromium/V8-shaped entries: JS (`{ url, scriptId, source, functions }`, options `resetOnNavigation` default `true`, `reportAnonymousScripts` default `false`, V8 inferred names) and CSS (`{ url, text, ranges }` for URL-backed stylesheets; constructed sheets omitted).

- Start before `goto` for full-script counts; starting later omits already-executed top-level/untriggered functions.
- Async functions/generators already suspended when coverage starts are not reported on resume.
- Calling `stopJSCoverage()` immediately after `goto` can miss `source` while background fetches finish; perform an action/assertion first.
- Toggling JS coverage triggers a one-time script recompile.

## ARIA snapshots

```ts
await expect(page.getByRole('navigation')).toMatchAriaSnapshot(`
  - navigation "Main":
    - link "Home"
    - link /About/
`);
await expect(page.getByRole('main')).toMatchAriaSnapshot({ name: 'main.aria.yml' });
```

`page.ariaSnapshot()` / `locator.ariaSnapshot()` emit Playwright YAML using the browser's role/name engine (including CSS `::before`/`::after` strings, `attr()`, and alt text). `toMatchAriaSnapshot()` supports partial matching, regexes, `/children: contain | equal | deep-equal` (default from `expect.toMatchAriaSnapshot.children`), `/placeholder`, and `[checked]`/`[disabled]`/`[expanded]`/`[level=N]`/`[pressed]`/`[selected]`. External `.aria.yml` files resolve at `snapshotPathTemplate` / `expect.toMatchAriaSnapshot.pathTemplate` (empty files count as missing; `-u` updates to regex form).

### AI mode and `aria-ref`

```ts
const snapshot = await page.ariaSnapshot({ mode: 'ai', depth: 4 });
await page.locator('aria-ref=e5').click();
```

`mode: 'ai'` adds target refs (`e1`, iframe refs `f1e5`), `[active]`, `[cursor=pointer]`, generic containers, and nested `iframe` trees. `locator.ariaSnapshot({ mode: 'ai' })` fails immediately if nothing matches (no wait); `depth` works in both modes. See [Writing tests with AI agents](/e2e/ai-agents).

## CDP sessions

```ts
const cdp = await page.context().newCDPSession(page);
const { result } = await cdp.send('Runtime.evaluate', { expression: '1 + 1', returnByValue: true });
await cdp.detach();
```

`context.newCDPSession(pageOrFrame)` exposes `send`, `on`, `once`, `off`, and `detach` for [Pyro's CDP](/reference/cdp) and the [Pyro CDP domain](/reference/cdp-domain). `browser.newBrowserCDPSession()` is unsupported.

## Downloads, popups, dialogs, file choosers, and workers

| Feature | API & Behaviour |
| --- | --- |
| **Downloads** | `page.waitForEvent('download')` → `page`, `url`, `suggestedFilename`, `path`, `saveAs` (creates dirs), `failure`, `createReadStream`, `delete` (`cancel()` is a no-op). Temp dir cleaned on browser close. `acceptDownloads: false` still fires the event but fails file access. |
| **Popups** | `page.waitForEvent('popup')` / `context.on('page')` fire on document commit with inherited context options, routes, init scripts, and exposed functions. `page.opener()` always returns `null`. Attachment responses become opener downloads; failed navs show `chrome-error://chromewebdata/`. |
| **Dialogs** | `page.on('dialog', d => d.accept(text?))` (`type`, `message`, `defaultValue`, `page`, `dismiss`). Unlistened dialogs are auto-dismissed (`confirm()` → `false`, `prompt()` → `null`; [differences](/playwright/differences#dialogs)). |
| **File choosers** | `page.waitForEvent('filechooser')` → `page`, `element`, `isMultiple`, `setFiles` (or use `locator.setInputFiles()`). |
| **Workers** | `page.on('worker')`, `page.workers()` → `url`, `evaluate`, `evaluateHandle`, `isClosed`, `close`, `waitForEvent` (dedicated workers only). |

## Element/JS handles and input devices

- **Handles**: `page.$`, `page.$$`, `page.$eval`, `page.$$eval`, `evaluateHandle`, `locator.elementHandle()`/`elementHandles()` work across frames. `JSHandle` implements `evaluate`, `evaluateHandle`, `jsonValue`, `getProperty`, `getProperties`, `asElement`, `dispose` / `await using`. `ElementHandle` actions run natively (temporarily setting `data-pyro-handle`), `$`/`$$` accept CSS only, `waitForElementState('stable')` returns immediately, and `waitForSelector` is unsupported. Prefer locators.
- **Keyboard & mouse**: `page.keyboard` (`press`, `type`, `insertText`, `down`, `up`; `delay` ignored; held modifiers apply to clicks/presses) and `page.mouse` (`click`, `dblclick`, `move`, `down`, `up`, `wheel`) are supported. `page.touchscreen` is unsupported.

## Next

- [Behaviour differences](/playwright/differences)
- [API coverage](/playwright/api-coverage)
