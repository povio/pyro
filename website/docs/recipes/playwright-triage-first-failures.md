# Triage the first red run

Catch unsupported APIs before running, group failures from the first `pyro run`, and fix the most common migration errors while keeping tests valid on Chromium.

## Pre-flight checks

```sh
npx tsc --noEmit                                                                              # catches removed page.* methods
grep -rnE "animations|mask|maskColor|caret|scale|stylePath" e2e --include='*.ts' | grep -i screenshot
grep -rn "show-report\|merge-reports\|\-\-ui\|\-\-trace\|\-\-headed\|\-\-debug" package.json .github
grep -rn "reporter\|trace" playwright.config.ts
```

- `--trace` exits with code `2`; `--ui`, `--headed`, `--debug` warn and no-op; `show-report`/`merge-reports` do not exist; `use.trace` records nothing (use `screenshot` and `video` instead—see [Config and the test runner](/playwright/runner#screenshots-of-failed-tests)).
- Before the first npm release, if you get `Missing bundled browser`, set `PYRO_BIN` (see [Installation](/guide/installation#binary-resolution-order)).

## Group errors and iterate

```sh
bunx pyro run --reporter dot > run.txt 2>&1
grep -E '^    [A-Za-z]*Error' run.txt | cut -c1-120 | sort | uniq -c | sort -rn
```

Fix the largest group first, iterating on slices with `bunx pyro run e2e/checkout`, `-g "adds a todo"`, or `-x` (stop on first failure).

## Top migration failures and fixes

### Selector-first page methods

`TypeError: page.fill is not a function` (also `page.click`, `page.check`, `page.hover`, `page.press`, `page.textContent(sel)`, `page.getAttribute`, `page.isVisible(sel)`, `page.selectOption`, `page.dispatchEvent`, and `frame.*` equivalents). Note `page.$()`, `page.$$()`, `page.$eval()`, and `page.waitForSelector()` still work.

```ts
// Fix: call the method on a locator
await page.locator('input[name=text]').fill('Call mum');
```

### Elements inside a shadow root

`TimeoutError: ... matched no element` on visible elements inside web components. Pyro's CSS, `getByRole`, `getByLabel`, and `getByPlaceholder` locators do not enter open shadow roots; `getByText` does.

```ts
// Fix: locate by text
await page.getByText('Sign out').click();
```

### Transient states

`click()` waits for the page to settle (including triggered requests), so assertions on intermediate UI like `"Saving..."` or spinners fail after `5000ms` with the final state (`"Saved"`).

```ts
// Fix A: assert the response and final state
const saved = page.waitForResponse((r) => r.url().endsWith('/api/todos') && r.request().method() === 'POST');
await page.getByRole('button', { name: 'Add' }).click();
expect((await saved).status()).toBe(201);
await expect(page.getByRole('status')).toHaveText('Saved');

// Fix B: if testing the intermediate state itself, delay the route
await page.route('**/api/todos', async (route) => {
  if (route.request().method() === 'POST') await new Promise((r) => setTimeout(r, 1000));
  await route.continue();
});
```

### Screenshot options Pyro rejects

`Error: Pyro.run: step 0: unknown field 'animations'` (or `mask`, `caret`, etc.). Pyro renders still frames, so remove `animations`/`caret`, and replace `mask` with `clip` or a locator screenshot. Supported options: `threshold`, `maxDiffPixels`, `maxDiffPixelRatio`, `clip`, `fullPage`, `omitBackground`, `timeout`.

### Screenshot baselines from Chromium

`pixels differ` on every `toHaveScreenshot` against a Chromium baseline because Pyro uses its own CPU renderer. Remove unsupported options, inspect `-actual.png` in `test-results/`, and re-baseline on your CI OS (writes `.png` + `.json` metadata):

```sh
bunx pyro run -u all -g "login page"
```

## Other failures to check

| Symptom | Cause & link |
| --- | --- |
| `confirm()` acts as Cancel | Register `page.on('dialog', ...)` before the action. |
| `toHaveRole('button')` fails on `<button>` | Pyro's `toHaveRole` reads the explicit `role` attribute only. |
| `getByTestId(/regex/)` or `click({ clickCount: 3 })` throws | Reported as `"not supported yet"` ([API coverage](/playwright/api-coverage)). |
| "Unsupported browser" or `undefined` web API | Check [Web platform support](/reference/web-platform). |
| `page.goto()` returns `null` | Expected on a [booted page](/playwright/boot-pools) (client-side route change). |
| Video/recording error mentioning `ffmpeg` | Install `ffmpeg` or set `PYRO_FFMPEG` ([Video](/playwright/runner#video)). |
| Stack-trace parser fails | Pyro uses JavaScriptCore stack format, not V8. |

## Next

- [Side by side](/recipes/playwright-side-by-side) — diff Chromium vs Pyro automatically.
- [Behaviour differences](/playwright/differences) and [Typical first failures](/playwright/migration#typical-first-failures).
