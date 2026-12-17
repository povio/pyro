# Debugging failures

A failed `page.run` throws `RunError` (`error.step` is the 0-based index, or negative when `pyro.page({ route, url })` fails as `opening the page (...)`). Read the reason after the last colon:

```text
RunError: step 2 (request {"method":"POST","path":"/api/items","status":200}): timed out after 300 ms: request {...}: last match was {"error":null,"method":"POST",...,"status":201,...}
```

If you only see `TimeoutError: test timed out after 5000 ms`, raise the test timeout above the 5,000 ms step timeout (`bun test --timeout 10000`; `pyro e2e` defaults to `30000`). Never raise step timeouts, add `idle()`/`setTimeout` sleeps, or retry failing steps to mask races. Screenshot mismatches throw `ScreenshotMismatchError` ([Visual tests](/e2e/screenshots#baselines-updates-mismatches)).

## Step failure reasons

### Waited until timeout

| Category | Reason | Meaning / Fix |
| --- | --- | --- |
| **Locators** | `{...} matched no element` / `matched no frame` / `is not an iframe` / `the frame has no document yet` / `element is detached` | Wrong locator/frame or prior step never transitioned UI; `detached` retries until timeout |
| **Actionability** | `element is not visible (box ... \| not rendered)` / `outside the viewport` / `<div> intercepts pointer events` / `element is disabled` / `not editable` / `not a checkbox or radio button` / `not an <input type=file>` / `drop target is not visible` / `unknown key` / `cannot type` / `malformed time value` | Fix UI overlay/state or locator (`force: true` skips cover/enabled checks); verify [Keys](/e2e/steps#files-keys) |
| **Checks** | `expected Text "A", got "B"` / `expected Visible null, got false` / `url is http://…` | Assertion saw wrong text, hidden/missing element, or URL |
| **Network** | `no matching request yet` / `still in flight` / `last match was {...}` / `N matching requests (M finished), want n` / `N matching requests started, want n` / `matching request status differs` / `context request history was truncated` / `the page has no request log` | Put `check.request` in the same `run` as the triggering action; verify exact path without query string |
| **Holds/Pages** | `nothing is held under "name" yet` / `held response statuses [...]` / `no popup yet` / `no download yet` / `no page <id> in this context` / `page is gone` / `still on about:blank, its navigation pending` | Missing mock hold, popup/download, or `switchTo` target |

### Immediate failures (no wait)

| Message | Cause |
| --- | --- |
| `strict mode violation: {...} matched N elements: ...` | Ambiguous locator; scope, filter, or pick ([Strict mode](/e2e/locators#strict-mode)) |
| `rejected: <msg>` / `waiting for the promise to settle` | `evaluate` promise rejected or timed out |
| `waiting for load` / `the navigation failed before its document loaded` / `route needs a document` | `goto`/`reload`/`loaded` failed, or `route` called on `about:blank` |
| `invalid css selector` / `invalid xpath` / `invalid regex` / `unsupported regex flag` / `unknown variant` | Malformed selector, regex, or wire step |
| `no profile X: declare it with pyro.profile()` / `no profile X on this server` / `adopting a profile needs pyro serve --fork` | Missing profile or `adopt()` without `--fork` |
| `read(as, 'css', property) needs the property` / `screenshot name '...'` / `no booted page for X after N ms` / `pyro serve did not start` / `setup and base need serve --fork` / `pool must be between 1 and 8` | Builder, `warm()`, `launch()`, or profile validation error |

## Reading results and requests

```ts
const r = await page.run(steps);
console.log(JSON.stringify(r.results, null, 2));
console.log(r.requests.map((q) => `${q.method} ${q.url} ${q.status ?? q.error}`));
```

Look for `settled: false` + `pending` in `r.results[i]` when tests flake under load, and inspect `r.requests` for missed `check.request` paths.

## Inspecting pages, CDP & logs

Pages stay open after `RunError`, so you can inspect DOM/URL in `catch` (or take a throwaway `matchScreenshot`, or use `read(..., 'box' | 'visible' | 'name' | 'count')`):

```ts
try {
  await page.run(steps);
} catch (e) {
  if (e instanceof RunError) {
    const r = await page.run([evaluate('location.href', 'url'), evaluate('document.body.innerText', 'text')]);
    console.log(r.values);
  }
  throw e;
}
```

- **CDP & permissions:** `page.send(method, params)` sends raw CDP commands (`page.send('DOM.getDocument')`); use `page.grantPermissions(['clipboardSanitizedWrite'], { origin })` and `page.resetPermissions()` for browser-level permissions (works in fork mode too).
- **Page console (non-fork only):** Subscribe on `pyro.cdp.on('Runtime.consoleAPICalled', ...)` filtered by `page.sessionId` after `await page.send('Runtime.enable')`.
- **Server stderr:** `pyro serve --log-level <debug|info|warn|error|fatal>` (default `info`) prints `--static`, `--local-storage`, `--prepare`, and template `setup` errors (`ProfileSetupError`). Keep stderr visible in CI.
