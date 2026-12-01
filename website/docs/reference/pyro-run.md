# Pyro.run wire format

`Pyro.run` is a CDP command that sends a whole test scenario to the browser in one message: a list of steps (navigate, act, check, read, mock, ...). The browser runs them in order and replies once, when the last step holds or the first one fails. Locators are resolved against the DOM in Rust, and actionability checks and waiting happen in the browser, so a scenario costs one round trip. The SDK's `page.run()` sends this command. Any CDP client can send it too. Step semantics (waiting, settling, strictness) are described in [SDK: locators and steps](/reference/steps#semantics). This page is the JSON reference.

## The Pyro domain {#domain}

The `Pyro.*` commands on this page are page-session commands: send them with the `sessionId` of an attached page (flat mode, `Target.attachToTarget {flatten: true}`). Without a session they reach the browser-level [Pyro domain](/reference/cdp-domain), which answers `-32601 'Pyro.run' wasn't found`. An unknown `Pyro.*` method on a page session fails with `-32000 Pyro.<method> is not supported by pyro`.

| Command | Params | Result |
| --- | --- | --- |
| [`Pyro.run`](#pyro-run) | `{steps, timeout?}` | `{results, reads, requests, ms}` |
| [`Pyro.act`](#pyro-act) | one [`act`](#act) step body | the step's result |
| [`Pyro.expect`](#pyro-expect) | one [`check`](#check) step body | the step's result |
| [`Pyro.query`](#pyro-query) | one [`read`](#read) step body | `{value}` |
| [`Pyro.idle`](#pyro-idle) | `{timeout?}` | the [`idle`](#idle) step's result |
| [`Pyro.dialogs`](#pyro-dialogs) | `{block}` | `{}` |
| [`Pyro.cancelRun`](#pyro-cancel-run) | none | `{cancelled}` |
| [`Pyro.geometryStats`](#pyro-geometry-stats) | none | layout counters (diagnostic) |

## Pyro.run {#pyro-run}

### Params {#params}

```json
{ "steps": [ { "goto": { "url": "http://app.test/" } }, { "check": { "locator": { "role": "heading" }, "assert": "visible" } } ],
  "timeout": 10000 }
```

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `steps` | array of [step objects](#steps) | required | At most 10000 steps. |
| `timeout` | integer (ms) | `5000` | Per-step timeout for steps without their own `timeout`. Values are capped at 600000. |

Each step is an object with exactly one key, the step kind, whose value is the step's body. Unknown keys are rejected everywhere: in steps, bodies and locators.

### Result {#result}

```json
{
  "results": [ {}, { "actual": true } ],
  "reads": { "title": "Hello" },
  "requests": [ { "method": "GET", "url": "http://app.test/", "status": 200, "error": null, "ms": 3.1, "requestHeaders": {}, "responseHeaders": {} } ],
  "ms": 104.26
}
```

| Field | Description |
| --- | --- |
| `results` | One entry per step, in order. See [step results](#step-results). |
| `reads` | Values of steps that have an `as` key (`read`, `eval`, `download`, `downloadCount`, `popup`, `held`, `matchScreenshot`), keyed by `as`. The SDK returns this as `values`. |
| `requests` | Requests the run's starting page made from the start of the run on. See [request log](#request-log). |
| `ms` | Time the run took in the browser, in ms (float). |

### Errors {#errors}

The run fails at the first failing step. The JSON-RPC error has:

| Code | When | Message |
| --- | --- | --- |
| `-32602` | A step does not parse or validate. Nothing has run. | `step <i>: <reason>`, e.g. `step 0: locator needs exactly one of css, xpath, testId, text, role, label, placeholder, ariaRef, of`; an unknown step kind gives `step 0: unknown variant …, expected one of …` with the list of step kinds |
| `-32602` | More than 10000 steps | `too many steps` |
| `-32000` | A step failed or timed out while running | `step <i> (<what>): <reason>` |
| `-32000` | Over 1024 commands are already waiting on this connection | `too many waiting Pyro commands` |

`<i>` is the zero-based index in `steps` and `<what>` describes the step. Typical reasons:

```text
step 0 (expect Visible {"css":"#nope"}): timed out after 100 ms: expect Visible {"css":"#nope"}: expected Visible null, got false
step 2 (Click {"name":"Save","role":"button"}): strict mode violation: {"name":"Save","role":"button"} matched 2 elements: <button> "Save", <button> "Save"
step 1 (goto http://app.test/): the navigation failed before its document loaded
step 3 (eval): rejected: boom
step 4 (matchScreenshot home): matchScreenshot 'home': 812 pixels differ (1920x1080); the actual image and the diff are in error.data
```

A failed `matchScreenshot` step carries `error.data`: its [result object](#match-screenshot-result) with `actual` and `diff` (base64 PNGs). Steps before the failing one have taken effect. Mocks they registered stay registered.

## Locator {#locator}

A locator names elements. It needs **exactly one** base kind, can be scoped and combined, and is narrowed by `filter` and `nth`.

```json
{ "role": "button", "name": "Close Position",
  "within": { "role": "dialog", "filter": { "hasText": "will be closed" } } }
```

| Field | Type | Description |
| --- | --- | --- |
| `css` | string | *Base.* CSS selector. |
| `xpath` | string | *Base.* XPath expression, relative to `within` (else the document). |
| `testId` | string | *Base.* Value of the test-id attribute. |
| `testIdAttribute` | string | Attribute for `testId` (default `data-testid`). |
| `text` | [pattern](#pattern) | *Base.* Elements by their text. |
| `role` | string | *Base.* ARIA role. |
| `name` | pattern | Accessible name for `role`. |
| `label` | pattern | *Base.* Form controls by their label. |
| `placeholder` | pattern | *Base.* Inputs by placeholder. |
| `ariaRef` | string | *Base.* Playwright's `aria-ref=e5`: the element that the document's last AI-mode ARIA snapshot gave this ref (`f1e5` for a child frame). |
| `of` | locator | *Base.* Another locator's matches as the base set, so a `filter` or `nth` can follow an `nth`. |
| `exact` | boolean | Whole-string, case-sensitive match for `text`, `name`, `label` and `placeholder` (after whitespace normalization). Otherwise matching is a case-insensitive substring. Ignored by regex patterns. `text` follows Playwright's `getByText`: an element matches when its whole text does and no child element's text does. |
| `legacyText` | boolean | `text` as Playwright's legacy `text="…"` selector: an exact string also matches an element one of whose own text-node runs equals it, and an element whose child matches too. |
| `within` | locator | Search inside each match of this locator. |
| `frame` | locator | Search inside the document of the `<iframe>` this locator matches (in the parent document; it can have its own `frame`). |
| `or` | locator[] | Add these locators' matches, in document order. |
| `and` | locator[] | Keep only elements that each of these locators matches too. |
| `filter` | object | `{visible?, hasText?, hasNotText?, has?, hasNot?}`: every given condition must hold. `hasText` is a case-insensitive substring (or regex) of the text. `has` and `hasNot` are locators matched inside. |
| `nth` | integer | Pick one match. Negative counts from the end. Applied after `filter`. |
| `checked`, `pressed` | `true` \| `false` \| `"mixed"` | Role state filters (need `role`). |
| `disabled`, `expanded`, `selected` | boolean | Role state filters (need `role`). |
| `level` | integer | Heading level (`aria-level` or `h1`-`h6`; needs `role`). |
| `includeHidden` | boolean | Let hidden elements match a `role`. |

### Pattern {#pattern}

A text pattern is either a string or a regex object:

```json
"Save"
{ "regex": "^Save( all)?$", "flags": "i" }
```

Regexes use ECMAScript semantics (look-around and backreferences work). Only the flags `i`, `m` and `s` are allowed. Any other flag, or an invalid regex, fails validation.

## Steps {#steps}

Every step kind with its body. `timeout` (ms) is accepted where listed and overrides the run's `timeout`.

### goto {#goto}

```json
{ "goto": { "url": "http://app.test/login", "waitUntil": "load", "timeout": 10000 } }
```

| Field | Type | Default |
| --- | --- | --- |
| `url` | string | required |
| `waitUntil` | `"load"` \| `"domcontentloaded"` | `"load"` |
| `timeout` | integer | run timeout |

Navigates as the address bar would and waits for the event. Result `{}`.

### loaded, reload {#loaded}

```json
{ "loaded": {} }
{ "reload": { "timeout": 10000 } }
```

`loaded` waits for the current document's `load`. On a page taken from a pool while it is still booting, it waits for the profile URL's load. `reload` reloads and waits for `load`. Both take only `timeout` and return `{}`.

### idle {#idle}

```json
{ "idle": { "timeout": 2000 } }
```

Waits until the page is quiet, up to its timeout, and never fails. Result: `{settleMs}`, plus `settled: false` and `pending` (`{tasks?, requests?, timers?, frames?, observers?, scrolls?, navigations?}`, nonzero counts only; `scrolls` is newer than 0.0.33) if the timeout passed first.

### url {#url}

```json
{ "url": { "url": "/dashboard", "timeout": 5000 } }
{ "url": { "url": { "regex": "/orders/\\d+$" } } }
```

Waits until the page URL contains (or matches) the pattern. Result `{url}`.

### route {#route}

```json
{ "route": { "url": "/positions/42", "settle": true, "timeout": 5000 } }
```

Same-document navigation: `history.pushState` and a `popstate` event. Settles on the requests it starts unless `settle` is `false`. Result `{settleMs, …}`.

### act {#act}

```json
{ "act": { "locator": { "role": "button", "name": "Save" }, "action": "click" } }
{ "act": { "locator": { "label": "Email" }, "action": "fill", "value": "ann@example.com" } }
{ "act": { "locator": { "css": "#file" }, "action": "upload", "files": [ { "name": "a.csv", "text": "a,b\n1,2" } ] } }
```

| Field | Type | Default | Applies to |
| --- | --- | --- | --- |
| `locator` | [locator](#locator) | required | all |
| `action` | `click` \| `dblclick` \| `hover` \| `fill` \| `type` \| `press` \| `check` \| `uncheck` \| `focus` \| `blur` \| `upload` \| `dropFiles` \| `drag` \| `wheel` | required | |
| `value` | string | `""` | `fill`, `type` (text), `press` (key or chord such as `Shift+Tab`), `upload`/`dropFiles` (paths, one per line). `press` and `type` do not need an enabled element |
| `files` | `[{name, mimeType?, text? \| base64?}]` | `[]` | `upload`, `dropFiles`: inline files, 64 MiB each at most. `mimeType` defaults from the extension. |
| `to` | locator | | `drag` (required) |
| `button` | `left` \| `right` \| `middle` | `left` | pointer actions |
| `position` | `{x, y}` | center of the visible part | `click`, `dblclick`, `hover`, `wheel`: offset from the element's top-left corner |
| `force` | boolean | `false` | `click`, `dblclick`, `hover`, `wheel`: skip the hit test and the enabled check, and aim at the center of the box where it meets the viewport, whatever clips it |
| `deltaX`, `deltaY` | number | `0` | `wheel` |
| `modifiers` | `("Shift" \| "Control" \| "Alt" \| "Meta" \| "ControlOrMeta")[]` | `[]` | pointer actions (`ControlOrMeta` is Meta on macOS) |
| `settle` | boolean | `true` in `Pyro.run`, `false` in `Pyro.act` | wait for the page to go quiet afterwards |
| `timeout` | integer | run timeout | |

Result `{}`, or `{settleMs, settled?, pending?}` after a settle.

### mouse {#mouse}

```json
{ "mouse": { "action": "move", "x": 100, "y": 200, "steps": 5 } }
{ "mouse": { "action": "wheel", "deltaY": 400 } }
```

| Field | Type | Default |
| --- | --- | --- |
| `action` | `click` \| `dblclick` \| `move` \| `down` \| `up` \| `wheel` | required |
| `x`, `y` | number (viewport px) | current position. Required for `click`, `dblclick` and `move`. Give both or neither. |
| `button` | `left` \| `right` \| `middle` | `left` |
| `deltaX`, `deltaY` | number | `0` |
| `steps` | integer 1-1000 | `1` (intermediate `mousemove`s of a `move`) |
| `modifiers` | as for `act` | `[]` |
| `settle` | boolean | `true` |
| `timeout` | integer | run timeout |

### keyboard {#keyboard}

```json
{ "keyboard": { "press": "Escape" } }
{ "keyboard": { "type": "hello" } }
```

Keys at the focused element (the body when none has focus), as Playwright's `page.keyboard`.

| Field | Type | Default |
| --- | --- | --- |
| `press` | string | a key or chord; exactly one of `press` and `type` |
| `type` | string | text, one key press per character |
| `modifiers` | as for `act` | `[]` |
| `settle` | boolean | `true` |
| `timeout` | integer | run timeout |

An unknown key fails validation (`Unknown key: "…"`). Result `{}`, or `{settleMs, …}` after a settle.

### check {#check}

```json
{ "check": { "locator": { "css": ".row" }, "assert": "count", "expected": 3 } }
{ "check": { "locator": { "role": "dialog" }, "assert": "visible", "not": true } }
{ "check": { "locator": { "css": "a.docs" }, "assert": "attribute", "property": "href", "expected": { "regex": "/docs$" } } }
```

| Field | Type | Description |
| --- | --- | --- |
| `locator` | locator | required |
| `assert` | string | See the table below. |
| `expected` | JSON | Expected value. |
| `not` | boolean | Negate. |
| `property` | string | CSS property (`css`) or attribute name (`attribute`). Required for those two. |
| `timeout` | integer | |

| `assert` | `expected` | Holds when |
| --- | --- | --- |
| `visible` | | one match and it is visible |
| `hidden` | | no match, or the one match is not visible |
| `text` | string or regex pattern | text equals (both whitespace-normalized), or the regex matches the normalized text |
| `containsText` | string or regex pattern | text contains (normalized), or the regex matches it |
| `value` | string or regex pattern | form control value equals, or the regex matches it |
| `count` | integer | number of matches equals |
| `checked` | `true` (default) \| `false` \| `"mixed"` | checkbox/radio state equals |
| `css` | string | computed value of `property` equals |
| `attribute` | string (exact), pattern, or `null` (absent) | attribute `property` equals, matches, or is absent |
| `description` | pattern | accessible description (`aria-describedby`, else `aria-description`, else `title`) matches |
| `focused` | boolean (default `true`) | is the focused element |
| `name` | string | accessible name equals (normalized) |
| `enabled` | boolean (default `true`) | is not disabled |

Result `{actual}`: the value it saw last.

### read {#read}

```json
{ "read": { "locator": { "css": "h1" }, "read": "text", "as": "title" } }
{ "read": { "locator": { "css": ".btn" }, "read": "css", "property": "background-color", "as": "bg" } }
```

| Field | Type | Description |
| --- | --- | --- |
| `locator` | locator | required |
| `read` | `text` \| `value` \| `count` \| `visible` \| `box` \| `css` \| `name` \| `focused` \| `enabled` \| `aria` | What to read |
| `as` | string | Key in `reads` |
| `property` | string | `css`: property name (required) |
| `mode` | `"default"` \| `"ai"` | `aria` only: Playwright's AI snapshot with refs |
| `frameSeqs` | `{frameId: n}` | `aria` in AI mode: refs in a frame with seq `n > 0` are named `f<n>e…` |
| `timeout` | integer | |

Result: the value. `text` is a normalized string. `value`, `css` and `name` are strings. `count` is an integer (never waits). `visible`, `focused` and `enabled` are booleans. `box` is `{x, y, width, height}` or `null`. `aria` is the ARIA tree object that the Playwright drop-in uses for `ariaSnapshot()`.

### eval {#eval}

```json
{ "eval": { "expression": "document.title", "as": "title" } }
{ "eval": { "expression": "(el, cls) => el.classList.contains(cls)", "locator": { "css": "#menu" }, "arg": "open", "as": "open" } }
```

| Field | Type | Description |
| --- | --- | --- |
| `expression` | string | Evaluated in the page's main world |
| `as` | string | Key in `reads` |
| `call` | boolean | The expression is a function: call it (Playwright's `evaluate(fn, arg)`) |
| `locator` | locator | Call the function with the element this matches (waits for exactly one). Implies `call`. |
| `all` | boolean | With `locator`: call it with the array of all matches |
| `arg` | JSON | Last argument of the call. Implies `call`. |
| `timeout` | integer | How long to wait for a returned promise |

Result: the JSON value (a returned promise is awaited). A rejection fails the step with `rejected: <message>`.

### request {#request}

```json
{ "request": { "method": "POST", "path": "/api/orders", "status": [200, 201], "bodyKeys": ["sku", "qty"] } }
```

Waits until the run's request log has a match. All fields are optional.

| Field | Type | Description |
| --- | --- | --- |
| `method` | string | Case-insensitive |
| `path` | string | Exact path, no query |
| `url` | pattern | Substring of, or regex on, the full URL |
| `status` | integer or integer[] | One status, or any of a non-empty list |
| `count` | integer | Exactly this many matches (default: at least one) |
| `body` | pattern | Request body (as sent, UTF-8) contains or matches |
| `bodyJson` | JSON | Request body parsed as JSON equals this value |
| `bodyKeys` | string[] | Body is a JSON object with exactly these top-level keys |
| `headers` | `{name: pattern}` | Request headers present (names case-insensitive) whose values contain or match |
| `state` | `"finished"` (default) \| `"started"` | `finished`: with a response or an error. `started`: also in flight |
| `scope` | `"batch"` (default) \| `"context"` | `context` also includes earlier runs of this page (never sibling pages) |
| `timeout` | integer | |

Result: the matched [request log entry](#request-log), or `{count}` when `count` is given.

### mock {#mock}

```json
{ "mock": { "url": "/api/items", "json": [] } }
{ "mock": { "url": { "regex": "/api/slow" }, "delay": 2000, "status": 503, "body": "busy" } }
{ "mock": { "url": "/api/profile", "patch": { "json": { "plan": "pro" } } } }
```

Registers a mock on the page's browser context. It applies to every page of the context and stays registered across runs until [`unmock`](#unmock).

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `url` | pattern | required | Substring of, or regex on, the URL |
| `method` | string | any | |
| `status` | integer | `200` | |
| `body` | string | `""` | Content type `text/plain; charset=utf-8` |
| `json` | JSON | | Serialized body. Content type `application/json`. Not with `body`. |
| `contentType` | string | | Overrides the content type |
| `headers` | `{name: string}` | | Response headers. Values must be strings. |
| `delay` | integer (ms) | `0` | Before the response (capped at 600000) |
| `abort` | string | | `Network.ErrorReason` (`Failed`, `ConnectionRefused`, ...). Not with `status`, `body` or `json`. |
| `times` | integer ≥ 1 | unlimited | Uses |
| `passthrough` | boolean | `false` | The request reaches the real server. `patch`, `delay` and `hold` apply to its response. A response field (`status`, `body`, `json`, `abort`, `contentType`, `headers`) is not allowed. |
| `hold` | string | | Park the request (with `passthrough`, its response) under this name until a [`release`](#release) step or until `delay` elapses |
| `patch` | `{status?, headers?, json?, body?}` | | Rewrites the real response. `json` is a JSON merge patch (RFC 7396) when the real body is a JSON object, else the new body. Not both `json` and `body`. Implies `passthrough`, so it cannot be combined with `passthrough: false`. |

Result `{mockId, mocks}`: the new mock's id and the number of mocks on the context.

### unmock {#unmock}

```json
{ "unmock": { "url": "/api/items" } }
{ "unmock": {} }
```

Removes the mocks whose `url` pattern text equals the given one, or all mocks of the context. Result `{removed}`.

### release {#release}

```json
{ "release": { "hold": "save", "body": "{\"ok\":false}", "timeout": 5000 } }
```

Lets go of what a mock holds under `hold`. It waits until at least one request or response is held there. `body` replaces the response body (32 MiB at most). Result `{released: n}`. Newer than 0.0.33, the next step starts once the page has the replies that were released to it.

### held {#held}

```json
{ "held": { "hold": "save", "count": 1, "status": 200, "as": "held" } }
```

Waits until exactly `count` responses are held under `hold`, all with an accepted `status` (an integer or a list). Result `{count, statuses, responses}`. This step has no SDK builder.

### advanceTime {#advance-time}

```json
{ "advanceTime": { "ms": 30000 } }
```

Advances the clock of the page's browser thread by `ms` (at most one day per step). `Date` follows the page clock from then on, and timers that come due fire. This does not need `PYRO_VIRTUAL_TIME`. Result `{advanced: ms}`. This step has no SDK builder.

### viewport {#viewport}

```json
{ "viewport": { "width": 390, "height": 844 } }
```

Resizes the viewport in CSS px and settles. Result `{width, height}`.

### media {#media}

```json
{ "media": { "colorScheme": "dark", "reducedMotion": "reduce", "media": "print" } }
```

`colorScheme` is `light`, `dark` or `no-preference`. `reducedMotion` is `reduce` or `no-preference`. `media` is `screen` or `print`. The step replaces the page's media emulation: omitted fields reset to the default (light, no-preference, screen). It settles. Result `{}`.

### download, downloadCount, popup, page {#download}

```json
{ "download": { "saveTo": "/tmp/downloads", "as": "file", "timeout": 10000 } }
{ "downloadCount": { "as": "n" } }
{ "popup": { "as": "report", "timeout": 5000 } }
{ "page": { "target": "report" } }
```

| Step | Result |
| --- | --- |
| `download` | Waits for the next download started during the run: `{url, filename, size?, text?, path?, error?}`. `text` is set for UTF-8 files of at most 64 KiB. `path` is set when the file was saved under its suggested name in `saveTo`. |
| `downloadCount` | The page's count of started downloads (an integer). Download records are not consumed. |
| `popup` | Waits for the next popup this page opened during the run: `{targetId, url}`. |
| `page` | The following steps drive another page of the context. `target` is a popup's `as` key, a target id, or `"main"` (the page the run started on). Result `{targetId, url}`. |

### matchScreenshot {#match-screenshot}

```json
{ "matchScreenshot": { "name": "home", "baseline": "<base64 PNG>", "sceneHash": "9f2c0a1b3d4e5f60", "threshold": 0.1, "fullPage": true } }
```

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `name` | string | required | Also the key under which this connection caches the baseline |
| `baseline` | base64 PNG | the last baseline sent under `name` on this connection | The connection keeps each baseline it was sent, so a client sends it once. Omitted with none sent: the render is returned (`recorded: true`); a returned render is not kept as the baseline |
| `sceneHash` | hex string | | Display-list hash stored with the baseline. If it matches, the step passes without rasterizing (`hashHit`). |
| `threshold` | number 0-1 | `0` | Per-channel difference a pixel may have and still match |
| `maxDiffPixels` | integer | | Differing pixels allowed |
| `maxDiffPixelRatio` | number 0-1 | | Differing pixels allowed, as a fraction of the image |
| `clip` | `{x, y, width, height}` | | CSS px of the document. Width and height must be positive. |
| `fullPage` | boolean | `false` | Whole document |
| `locator` | locator | | This element's box |
| `update` | boolean | `false` | Ignore the baseline (and drop the one kept under `name`): render and return the image |
| `captureOnly` | boolean | `false` | Return the page's render snapshot instead of an image: no raster, no compare (see below) |
| `as` | string | | Key in `reads` |
| `timeout` | integer | | Wait for the render |

Give at most one of `clip`, `fullPage` and `locator`. `name` must not be empty, `threshold` and `maxDiffPixelRatio` must be within 0-1, and `sceneHash` must be hex; each violation is a `-32602` validation error.

#### Result {#match-screenshot-result}

`{name, pass, hashHit, recorded, diffPixels, sceneHash, width, height, ms, actual?, diff?}`. `sceneHash` is 16 hex digits. `ms` holds the timings of the stages (`snapshot`, `layout`, `scene`, `raster`, `compare`, `encode`, `decode`, `fetch`, `total`, and `mirror` with layout-mirror counters). `actual` (base64 PNG) is included when the render is returned. On a mismatch the step fails, and the same object, with `actual` and `diff`, is the error's `data`.

With `captureOnly: true` the result is `{captured: true, snapshotMs, snapshot: {html, baseUrl, sheets, width, height, deviceScaleFactor, dark, scrollX, scrollY}}`: the serialized document and its stylesheets as the renderer would take them, for rendering elsewhere.

## Step results {#step-results}

| Step | Result |
| --- | --- |
| `goto`, `loaded`, `reload`, `media` | `{}` |
| `act`, `route`, `mouse`, `viewport` (settling) | `{settleMs, settled?: false, pending?}` (`act`: `{}` with `settle: false`) |
| `idle` | `{settleMs, settled?: false, pending?}` |
| `url` | `{url}` |
| `check` | `{actual}` |
| `read`, `eval`, `downloadCount` | the value |
| `request` | a request log entry, or `{count}` |
| `mock` / `unmock` / `release` | `{mockId, mocks}` / `{removed}` / `{released}` |
| `held` | `{count, statuses, responses}` |
| `advanceTime` | `{advanced}` |
| `download` / `popup` / `page` | see [above](#download) |
| `matchScreenshot` | see [above](#match-screenshot-result) |

## Request log {#request-log}

From the first `Pyro.run` on, the page records its requests. `requests` in a run's result holds the entries made during that run, including requests still in flight.

```json
{
  "method": "POST",
  "url": "http://app.test/api/orders",
  "status": 201,
  "error": null,
  "ms": 12.4,
  "requestHeaders": { "content-type": "application/json", "authorization": "[REDACTED]" },
  "responseHeaders": { "content-type": "application/json" },
  "postData": "{\"sku\":\"A1\",\"qty\":2}"
}
```

| Field | Description |
| --- | --- |
| `status` | HTTP status, or `null` (failed or still in flight) |
| `error` | Network error text such as `net::ERR_CONNECTION_REFUSED`, or `null` |
| `ms` | Duration, or `null` while in flight |
| `requestHeaders`, `responseHeaders` | Header objects (`responseHeaders` is `null` without a response). Values of `authorization`, `proxy-authorization`, `cookie`, `cookie2`, `set-cookie`, `set-cookie2`, `x-api-key`, `x-auth-token`, `x-csrf-token` and `x-xsrf-token` are `[REDACTED]`. |
| `postData` | Request body: text, or base64 with `postDataBase64: true`. Bodies over 1 MiB are cut off and marked `postDataTruncated: true`. |
| `urlTruncated` | `true` when `url` is the `data:` URL of a subresource (an image, a font) longer than 1,024 bytes: the first 1,024 bytes are reported. A document's URL is always whole. |

## Pyro.act, Pyro.expect, Pyro.query {#single-step}

### Pyro.act {#pyro-act}

Params: one [`act`](#act) body. Runs it as a one-step run and replies with the step's result. `settle` defaults to `false`.

### Pyro.expect {#pyro-expect}

Params: one [`check`](#check) body. Result: `{actual}`.

### Pyro.query {#pyro-query}

Params: one [`read`](#read) body (`as` is ignored). It reads **at once, without waiting**: `{value}`. With no match it fails with `-32000 <locator> matched no element`, except for `count`.

Errors of these commands carry the bare reason, without the `step <i>` prefix.

## Pyro.idle {#pyro-idle}

```json
{ "method": "Pyro.idle", "params": { "timeout": 2000 }, "sessionId": "…" }
```

Runs one [`idle`](#idle) step: it waits until the page is quiet, with no requests in flight, for up to `timeout` (default 5000). It never fails. Result `{settleMs}`, plus `settled: false` and `pending` if it timed out.

## Pyro.dialogs {#pyro-dialogs}

```json
{ "method": "Pyro.dialogs", "params": { "block": true }, "sessionId": "…" }
```

With `block: true`, dialogs (`alert`, `confirm`, `prompt`) opened by this page's driver steps wait for `Page.handleJavaScriptDialog`, like other dialogs. By default they return what a dismissed dialog gives. Result `{}`.

## Pyro.cancelRun {#pyro-cancel-run}

Newer than 0.0.33.

```json
{ "method": "Pyro.cancelRun", "sessionId": "…" }
```

Cancels what the session still waits on. Its runs (`Pyro.run`, `Pyro.act`, `Pyro.expect`, `Pyro.idle`) and its `Runtime.evaluate` calls with `awaitPromise` that are still waiting each reply at once with an error. The error says that the command was cancelled, at which step, and what the step was still waiting for, as a timeout would:

```text
step 0 (Click {...}): cancelled: Click {...}: {...} matched no element
```

Other forms of the text after `cancelled: ` are `waiting for load`, `waiting for DOMContentLoaded`, `waiting for the page to go quiet (pending {...})`, `waiting for the replies it released to reach the page`, `waiting for the screenshot` and, for an evaluation, `waiting for the promise to settle`.

The page stays as it is. A navigation, a render or a promise that is under way goes on. A script of a run that does not return (`while (true) {}` in an `eval` step or in an event handler of an action) is stopped first, and the page stays usable. That run fails with `cancelled: ... the script it ran was still running and was stopped`.

Result `{cancelled: n}`: how many commands it answered or stopped, `0` when nothing was in flight. The replies of the cancelled commands arrive before this one.

`pyro e2e` and `pyro run` send it when a test times out, so the test's after hooks find the page as it was at the timeout.

## Pyro.geometryStats {#pyro-geometry-stats}

*Diagnostic.* Layout counters of the page's browser thread since the previous call (`layouts`, `deltas`, `snapshotMs`, `layoutMs`, `readMs`, `mirrorMs`, `settleMs`, `resolveMs`), plus cumulative renderer counters under `blitzCumulative` and the `processId`. The first call starts the timers. The shape may change between releases.

## Raw CDP example {#example}

A complete client with nothing but a WebSocket (Bun or Node 22+), against `pyro serve --port 9222`:

```ts
const version = await (await fetch('http://127.0.0.1:9222/json/version')).json();
const ws = new WebSocket(version.webSocketDebuggerUrl);
await new Promise((r) => (ws.onopen = r));

let id = 0;
const pending = new Map<number, (m: any) => void>();
ws.onmessage = (e) => {
  const m = JSON.parse(String(e.data));
  if (m.id) pending.get(m.id)?.(m), pending.delete(m.id);
};
const send = (method: string, params = {}, sessionId?: string) =>
  new Promise<any>((resolve) => {
    const i = ++id;
    pending.set(i, resolve);
    ws.send(JSON.stringify({ id: i, method, params, ...(sessionId ? { sessionId } : {}) }));
  });

const { result: { browserContextId } } = await send('Target.createBrowserContext');
const { result: { targetId } } = await send('Target.createTarget', { url: 'about:blank', browserContextId });
const { result: { sessionId } } = await send('Target.attachToTarget', { targetId, flatten: true });

const reply = await send('Pyro.run', {
  timeout: 10_000,
  steps: [
    { mock: { url: '/api/items', json: [{ id: 1, name: 'Panda' }] } },
    { goto: { url: 'http://localhost:5173/' } },
    { act: { locator: { role: 'button', name: 'Load' }, action: 'click' } },
    { check: { locator: { css: 'li' }, assert: 'count', expected: 1 } },
    { read: { locator: { css: 'li' }, read: 'text', as: 'first' } },
    { request: { method: 'GET', path: '/api/items', status: 200 } },
  ],
}, sessionId);

if (reply.error) throw new Error(reply.error.message); // "step 3 (expect Count {...}): timed out after ..."
console.log(reply.result.reads.first, reply.result.ms);
ws.close();
```

For pages booted ahead (`Pyro.acquirePreparedPage`), see [Pyro CDP domain](/reference/cdp-domain).
