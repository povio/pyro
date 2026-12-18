# Debugging failures

A failed `page.run` throws `RunError` (`error.step` is the 0-based index, or negative when `pyro.page({ route, url })` fails as `opening the page (...)`). Read the reason after the last colon:

```text
RunError: step 2 (request {"method":"POST","path":"/api/items","status":200}): timed out after 300 ms: request {...}: last match was {"error":null,"method":"POST",...,"status":201,...}
```

If you only see `TimeoutError: test timed out after 5000 ms`, raise the test timeout above the 5,000 ms step timeout (`bun test --timeout 10000`; `pyro e2e` defaults to `30000`). Never raise step timeouts, add `idle()`/`setTimeout` sleeps, or retry failing steps to mask races. Screenshot mismatches throw `ScreenshotMismatchError` ([Visual tests](/e2e/screenshots#baselines-updates-mismatches)).

## Step failure reasons

### Waited until timeout

| Symptom | Meaning / Fix |
| --- | --- |
| `{...} matched no element` | Wrong locator, or prior step never transitioned UI |
| `matched no frame` / `is not an iframe` | Frame locator missed or matched a non-iframe |
| `the frame has no document yet` | Iframe has no loaded document yet |
| `element is detached` | Element re-rendered; retries until timeout |
| `element is not visible (box ... \| not rendered)` | Element hidden or unrendered (`force` does not skip) |
| `outside the viewport` | Element is outside scrollable viewport or zero-sized |
| `<div> intercepts pointer events` | Overlay covers target; dismiss it or pass `force: true` |
| `element is disabled` / `not editable` | Control disabled or readonly (`force` skips enabled) |
| `not a checkbox or radio button` | `check`/`uncheck` targeted a non-checkable element |
| `not an <input type=file>` | `upload` needs file input; use `dropFiles` otherwise |
| `drop target is not visible` | `dropFiles` target is hidden or not rendered |
| `unknown key` / `cannot type` | Unsupported key name; see [Keys](/e2e/steps#files-keys) |
| `malformed time value` | Invalid value for `<input type=time>` |
| `expected Text "A", got "B"` | Assertion saw wrong text within timeout |
| `expected Visible null, got false` | Element missing (`null`) or hidden (`false`) |
| `url is http://…` | `waitForUrl` did not observe the expected URL |
| `no matching request yet` / `still in flight` | Put `check.request` in same `run`; omit query string |
| `last match was {...}` / `status differs` | Path matched, but status, body, or headers differed |
| `N matching requests ..., want n` | Wrong request count (check `.count` / `.state`) |
| `context request history was truncated` | History >2,000 requests; use default `'batch'` scope |
| `the page has no request log` | Page closed or request logging unavailable |
| `nothing is held under "name" yet` | `release` ran before a matching request hit `hold` |
| `held response statuses [...]` | Held passthrough statuses differed from `{ held }` |
| `no popup yet` / `no download yet` | Action did not open a popup or start a download |
| `no page <id> in this context` / `page is gone` | `switchTo` target missing or already closed |
| `still on about:blank, its navigation pending` | Initial navigation never committed before timeout |

### Immediate failures (no wait)

| Message | Cause |
| --- | --- |
| `strict mode violation: {...} matched N elements: ...` | Ambiguous locator; scope, filter, or pick ([Strict mode](/e2e/locators#strict-mode)) |
| `rejected: <msg>` | `evaluate` promise rejected |
| `waiting for the promise to settle` | `evaluate` promise timed out before resolving |
| `waiting for load` / `the navigation failed before its document loaded` | `goto`, `reload`, or `loaded` navigation failed |
| `route needs a document` | `route()` called on `about:blank`; use `goto()` first |
| `invalid css selector` / `invalid xpath` | Malformed CSS or XPath selector |
| `invalid regex` / `unsupported regex flag` | Malformed `RegExp` pattern or flag |
| `unknown variant` | Unrecognized wire step object |
| `no profile X: declare it with pyro.profile()` | Profile not registered on this `Pyro` instance |
| `no profile X on this server` | Shared-server profile missing on `adopt()` |
| `adopting a profile needs pyro serve --fork` | `adopt()` called without `--fork` |
| `setup and base need serve --fork` | `setup` or `base` used without `--fork` |
| `pool must be between 1 and 8` | Profile `pool` outside `1`–`8` |
| `read(as, 'css', property) needs the property` | Missing 3rd `prop` arg for `read(..., 'css', prop)` |
| `screenshot name '...'` | Invalid characters or `..` in `matchScreenshot` name |
| `no booted page for X after N ms` | `warm()` timed out waiting for profile pages |
| `pyro serve did not start` | `Pyro.launch()` failed to start or connect |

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
