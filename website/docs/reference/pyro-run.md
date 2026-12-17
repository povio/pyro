# Pyro.run wire format

`Pyro.run` executes a batch of browser steps (navigation, actions, assertions, reads, mocks) inside Rust in one CDP round trip. Semantics (waiting, settling, strictness) are in [SDK: locators and steps](/reference/steps#semantics).

## Page-session Pyro commands {#domain}

Send these with a page `sessionId` (`Target.attachToTarget { flatten: true }`). Without `sessionId`, browser-level [Pyro domain](/reference/cdp-domain) returns `-32601 'Pyro.run' wasn't found`; unknown `Pyro.*` methods on a page session return `-32000 Pyro.<method> is not supported by pyro`.

| Method | Params | Result |
| --- | --- | --- |
| [`Pyro.run`](#pyro-run) | `{ steps, timeout? }` | `{ results, reads, requests, ms }` |
| [`Pyro.act`](#pyro-act) | [`act`](#act) body (`settle` defaults `false`) | Step result |
| [`Pyro.expect`](#pyro-expect) | [`check`](#check) body | `{ actual }` |
| [`Pyro.query`](#pyro-query) | [`read`](#read) body (immediate, no wait) | `{ value }` |
| [`Pyro.idle`](#pyro-idle) | `{ timeout? }` | `{ settleMs, settled?, pending? }` |
| [`Pyro.dialogs`](#pyro-dialogs) | `{ block: boolean }` | `{}` |
| [`Pyro.cancelRun`](#pyro-cancel-run) | none (>0.0.33) | `{ cancelled }` |
| [`Pyro.geometryStats`](#pyro-geometry-stats) | none (diagnostic) | Layout/mirror counters + `processId` |

## Pyro.run {#pyro-run}

<span id="params"></span><span id="result"></span>

```json
{
  "steps": [
    { "goto": { "url": "http://app.test/" } },
    { "check": { "locator": { "role": "heading" }, "assert": "visible" } }
  ],
  "timeout": 10000
}
```

- **Params:** `steps` (array of 1-key step objects, max `10000`; unknown keys rejected everywhere), `timeout` (ms per step without its own `timeout`; default `5000`, cap `600000`).
- **Result:** `{ results, reads, requests, ms }` — `results` (per-step array), `reads` (keyed by `as` from `read`, `eval`, `download`, `downloadCount`, `popup`, `held`, `matchScreenshot`), `requests` ([log](#request-log)), `ms` (float).

### Errors {#errors}

| Code | When | Message / behavior |
| --- | --- | --- |
| `-32602` | Validation error (nothing runs) or `> 10000` steps | `step <i>: <reason>` or `too many steps` |
| `-32000` | Step failed or timed out | `step <i> (<what>): <reason>` (prior steps & mocks persist) |
| `-32000` | `> 1024` commands waiting on connection | `too many waiting Pyro commands` |

Failed `matchScreenshot` steps include `error.data` with `actual` and `diff` base64 PNGs.

## Locator {#locator}

Requires **exactly one** base field (`css`, `xpath`, `testId`, `text`, `role`, `label`, `placeholder`, `ariaRef`, `of`).

| Field | Type | Description |
| --- | --- | --- |
| `css` / `xpath` / `testId` | `string` | *Base.* CSS selector, XPath (`within`-relative), or `data-testid` value. |
| `text` / `label` / `placeholder` | [pattern](#pattern) | *Base.* Text, label, or placeholder (`exact` for whole match; `legacyText` for `text="…"`). |
| `role` + `name?` | `string`, pattern | *Base.* ARIA role + accessible name (accepts role state filters below). |
| `ariaRef` | `string` | *Base.* Snapshot ref (`e5`, or `f1e5` in child frame). |
| `of` | `locator` | *Base.* Another locator's matches (lets `filter`/`nth` follow `nth`). |
| `within` / `frame` | `locator` | Scope inside parent matches / `<iframe>` document. |
| `or` / `and` | `locator[]` | Union (document order) / intersection. |
| `filter` | `object` | `{ visible?, hasText?, hasNotText?, has?, hasNot? }`. |
| `nth` | `integer` | Zero-based index (negative from end), applied after `filter`. |

- **Role state filters:** `checked` / `pressed` (`bool | "mixed"`), `disabled` / `expanded` / `selected` (`bool`), `level` (`int`), `includeHidden` (`bool`).

### Pattern {#pattern}

Either `"Save"` (case-insensitive substring unless `exact: true`) or `{"regex": "^Save( all)?$", "flags": "i"}` (ECMAScript regex; only `i`, `m`, `s` flags allowed).

## Steps {#steps}

All steps accept optional `timeout` (ms) unless noted.

### Navigation, idle, and time {#goto}

<span id="loaded"></span><span id="idle"></span><span id="url"></span><span id="route"></span><span id="advance-time"></span>

| Step | Body fields | Result / notes |
| --- | --- | --- |
| `goto` | `{ url, waitUntil?: "load" \| "domcontentloaded", timeout? }` | `{}`. Fails on navigation error. |
| `loaded` / `reload` | `{ timeout? }` | `{}`. `loaded` waits for target URL load on booting pool pages. |
| `idle` | `{ timeout? }` | `{ settleMs, settled?: false, pending? }`. Never fails (`scrolls` >0.0.33). |
| `url` | `{ url: pattern, timeout? }` | `{ url }`. Waits until page URL matches. |
| `route` | `{ url: string, settle?: true, timeout? }` | `{ settleMs, ... }`. `history.pushState` + `popstate`. |
| `advanceTime` | `{ ms: integer }` (max 1 day/step, no SDK builder) | `{ advanced }`. Advances thread clock & `Date` (no `PYRO_VIRTUAL_TIME` needed). |

### act, mouse, and keyboard {#act}

<span id="mouse"></span><span id="keyboard"></span>

- **`act`:** `{ locator, action, value?, files?, to?, button?, position?, force?, deltaX?, deltaY?, modifiers?, settle?, timeout? }`
  - `action`: `click` \| `dblclick` \| `hover` \| `fill` \| `type` \| `press` \| `check` \| `uncheck` \| `focus` \| `blur` \| `upload` \| `dropFiles` \| `drag` \| `wheel`.
  - `value`: text (`fill`/`type`), key/chord (`press`), or newline-separated host paths (`upload`/`dropFiles`); `files`: `[{ name, mimeType?, text? | base64? }]` (max 64 MiB/file); `to`: drag target locator; `button`: `left`\|`right`\|`middle`; `position`: `{ x, y }` from top-left; `force`: skip hit test & enabled check; `modifiers`: `("Shift"|"Control"|"Alt"|"Meta"|"ControlOrMeta")[]`; `settle`: default `true` (`false` in `Pyro.act`).
- **`mouse`:** `{ action: "click"|"dblclick"|"move"|"down"|"up"|"wheel", x?, y?, button?, deltaX?, deltaY?, steps? (1-1000), modifiers?, settle?, timeout? }`. `click`/`dblclick`/`move` require both `x` and `y`; `down`/`up`/`wheel` require both or neither.
- **`keyboard`:** `{ press?, type?, modifiers?, settle?, timeout? }` (exactly one of `press` or `type`; unknown key fails validation).

### check, read, and eval {#check}

<span id="read"></span><span id="eval"></span>

- **`check`:** `{ locator, assert, expected?, not?, property?, timeout? }` → `{ actual }`.
  - `assert`: `visible`, `hidden`, `text`, `containsText`, `value`, `count` (`int`), `checked` (`true|false|"mixed"`), `css` (`property`), `attribute` (`property`, `expected`: string/pattern/`null`), `description` (pattern), `focused` (`bool`), `name` (`string`), `enabled` (`bool`).
- **`read`:** `{ locator, read, as?, property?, mode?, frameSeqs?, timeout? }` → value (also in `reads[as]`).
  - `read`: `text` \| `value` \| `count` \| `visible` \| `box` \| `css` (`property`) \| `name` \| `focused` \| `enabled` \| `aria` (`mode: "default"|"ai"`, `frameSeqs: {frameId: n}` for `f<n>e…` refs).
- **`eval`:** `{ expression, as?, call?, locator?, all?, arg?, timeout? }` → awaited JSON value (rejects with `rejected: <msg>`). `locator`/`arg` imply `call`; `all: true` passes array of all matches.

### request, mock, unmock, release, and held {#request}

<span id="mock"></span><span id="unmock"></span><span id="release"></span><span id="held"></span>

- **`request`:** `{ method?, path?, url?, status?, count?, body?, bodyJson?, bodyKeys?, headers?, state?: "finished"|"started", scope?: "batch"|"context", responseBody?, as?, timeout? }` → matched [request entry](#request-log) or `{ count }`.
- **`mock`:** `{ url, method?, status? (200), body?, json?, contentType?, headers?, delay? (max 600000), abort?, times? (≥1), passthrough?, hold?, patch? ({status?, headers?, json?, body?}) }` → `{ mockId, mocks }`. `patch` uses RFC 7396 merge patch on JSON objects and implies `passthrough`.
- **`unmock`:** `{ url? }` → `{ removed }`.
- **`release`:** `{ hold, body? (max 32 MiB), timeout? }` → `{ released }`. Next step waits until released replies reach page (>0.0.33).
- **`held`:** `{ hold, count, status? (int|int[]), as?, timeout? }` (no SDK builder) → `{ count, statuses, responses }`.

### viewport, media, download, popup, and page {#viewport}

<span id="media"></span><span id="download"></span>

| Step | Body | Result |
| --- | --- | --- |
| `viewport` | `{ width, height }` | `{ width, height }` (settles) |
| `media` | `{ colorScheme, reducedMotion?, media? }` | `{}` (settles; omitted fields reset) |
| `download` | `{ saveTo?, as?, timeout? }` | `{ url, filename, size?, text?, path?, error? }` |
| `downloadCount` | `{ as? }` | Integer count of started downloads |
| `popup` | `{ as?, timeout? }` | `{ targetId, url }` |
| `page` | `{ target: string }` (`"main"`, `as`, `targetId`) | `{ targetId, url }` (switches active target) |

### matchScreenshot {#match-screenshot}

<span id="match-screenshot-result"></span>

`{ name, baseline?, sceneHash?, threshold?, maxDiffPixels?, maxDiffPixelRatio?, clip?, fullPage?, locator?, update?, captureOnly?, as?, timeout? }`

- Give at most one of `clip` (`{x,y,width,height}` > 0), `fullPage`, or `locator`. `baseline` (base64 PNG) is cached per connection under `name`.
- **Result:** `{ name, pass, hashHit, recorded, diffPixels, sceneHash, width, height, ms, actual?, diff? }` (returned in `error.data` on mismatch). `captureOnly: true` returns `{ captured: true, snapshotMs, snapshot }` without rasterizing.

## Step results and request log {#step-results}

<span id="request-log"></span>

- **Step results:** `goto`/`loaded`/`reload`/`media` → `{}`; settling steps (`act`/`route`/`mouse`/`keyboard`/`viewport`/`idle`) → `{ settleMs, settled?: false, pending? }`; `url` → `{ url }`; `check` → `{ actual }`; `read`/`eval`/`downloadCount` → value; `mock`/`unmock`/`release` → `{ mockId, mocks }` / `{ removed }` / `{ released }`; `advanceTime` → `{ advanced }`.
- **Request log (`requests`):** `[{ method, url, urlTruncated? (>1024B data:), status, error, ms, requestHeaders, responseHeaders, postData?, postDataBase64?, postDataTruncated? (>1 MiB) }]`. Sensitive headers (`authorization`, `proxy-authorization`, `cookie`, `cookie2`, `set-cookie`, `set-cookie2`, `x-api-key`, `x-auth-token`, `x-csrf-token`, `x-xsrf-token`) are `[REDACTED]`.

## Single-step and session control {#single-step}

<span id="pyro-act"></span><span id="pyro-expect"></span><span id="pyro-query"></span><span id="pyro-idle"></span><span id="pyro-dialogs"></span><span id="pyro-cancel-run"></span><span id="pyro-geometry-stats"></span>

- **`Pyro.act` / `Pyro.expect` / `Pyro.query`:** Single-step equivalents (errors omit `step <i>` prefix). `Pyro.act` defaults `settle: false`. `Pyro.query` reads immediately without waiting (`-32000 <locator> matched no element`).
- **`Pyro.idle` / `Pyro.dialogs`:** Wait until quiet (`{ timeout? }`), or set `{ block: true }` so JS dialogs wait for `Page.handleJavaScriptDialog` during driver steps instead of auto-dismissing.
- **`Pyro.cancelRun` (>0.0.33):** Cancels in-flight `Pyro.run`/`act`/`expect`/`idle` and `Runtime.evaluate(awaitPromise)` on the session, terminating stuck scripts and leaving the page intact (`{ cancelled: n }`). Used by `pyro run` and `pyro e2e` on test timeouts.
- **`Pyro.geometryStats`:** Diagnostic layout counters (`layouts`, `deltas`, `snapshotMs`, `layoutMs`, `readMs`, `mirrorMs`, `settleMs`, `resolveMs`, `blitzCumulative`, `processId`).

## Raw CDP example {#example}

```ts
const { webSocketDebuggerUrl } = await (await fetch('http://127.0.0.1:9222/json/version')).json();
const ws = new WebSocket(webSocketDebuggerUrl);
await new Promise((r) => (ws.onopen = r));
let id = 0;
const pending = new Map<number, (m: any) => void>();
ws.onmessage = (e) => { const m = JSON.parse(String(e.data)); pending.get(m.id)?.(m); pending.delete(m.id); };
const send = (method: string, params = {}, sessionId?: string) =>
  new Promise<any>((r) => { const i = ++id; pending.set(i, r); ws.send(JSON.stringify({ id: i, method, params, sessionId })); });

const { result: { browserContextId } } = await send('Target.createBrowserContext');
const { result: { targetId } } = await send('Target.createTarget', { url: 'about:blank', browserContextId });
const { result: { sessionId } } = await send('Target.attachToTarget', { targetId, flatten: true });
const reply = await send('Pyro.run', { steps: [{ goto: { url: 'http://localhost:5173/' } }, { read: { locator: { css: 'h1' }, read: 'text', as: 'h1' } }] }, sessionId);
ws.close();
```
