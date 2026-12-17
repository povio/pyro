# Requests and mocks

Every request a page makes is logged in-browser so you can assert on traffic with `check.request` and intercept or park responses with `mock`, `unmock`, and `release`.

```ts
import { check, mock, unmock, release } from '@povio/pyro';
```

## Checking requests

`check.request(method, path)` matches requests made in the **current run** (case-insensitive `method`; `path` string matches URL pathname without query/fragment, or `RegExp` matches full URL):

```ts
await page.run([
  label('New todo').fill('Buy milk'),
  button('Add').click(),
  check.request('POST', '/api/items').status(201).responseBody('created'),
]);
```

| Modifier | Behavior |
| --- | --- |
| `.status(n \| n[])` | Matches response status or list of statuses |
| `.count(n)` | Requires exactly `n` matching finished requests (result becomes `{ count: n }`) |
| `.body(str \| re)` | Raw request body contains `str` (case-sensitive) or matches `re` |
| `.bodyKeys(keys)` | Request body is a JSON object with these exact top-level keys (skipped if >1 MiB) |
| `.headers(map)` | Request headers match string substring (case-sensitive) or `RegExp` (header names case-insensitive) |
| `.state('started' \| 'finished')` | `'started'` counts in-flight requests too; default `'finished'` waits for response/error |
| `.scope('batch' \| 'context')` | `'context'` includes prior runs on this page; default `'batch'` is current run only |
| `.timeout(ms)` | Step timeout override |
| `.responseBody(as?)` | Stores response body in step result and `values[as]` (text for text/JSON/JS/XML, else base64 + `responseBodyBase64: true`; max 4 MiB kept per body, 32 MiB per page; enabled from the first run using `.responseBody()`). Newer than 0.0.39 |
| `.as(name)` | Stores matched request object in `values[name]`. Newer than 0.0.39 |

Common failure reasons: `no matching request yet`, `the matching request is still in flight`, `last match was {...}`, `N matching requests (M finished), want n`, `N matching requests started, want n`, `matching request status differs: {...}`, `context request history was truncated; an exact assertion is unavailable`, `the matching response's body was not kept`.

## Request log (`r.requests`)

`r.requests` lists requests started during the run (`method`, `url`, `status`, `error`, `ms`, `requestHeaders`, `responseHeaders`, `postData`, `postDataBase64`, `postDataTruncated` >1 MiB, `urlTruncated` >1,024 B for `data:` subresources; keeps last 2,000 entries, dropping oldest half). Sensitive header values (`authorization`, `proxy-authorization`, `cookie`, `cookie2`, `set-cookie`, `set-cookie2`, `x-api-key`, `x-auth-token`, `x-csrf-token`, `x-xsrf-token`) are `[REDACTED]` in logs/errors (`.headers()` still checks real values). Only `method`, `url`, `status`, `error`, `ms` are typed on `RunResult`.

## Mocks

`mock(url, options?)` registers a context-scoped interception rule (`{ mockId, mocks }`). String `url` matches a case-insensitive substring of the full URL; `RegExp` tests the full URL (`i`, `m`, `s` kept; `g`, `y`, `u` dropped). When multiple rules match, **the most recently added rule wins**.

| Option | Default | Behavior |
| --- | --- | --- |
| `method` | any | Restricts to HTTP method (case-insensitive) |
| `status` | `200` | Response status |
| `json` / `body` | — | JSON body (`application/json`) or text body (`text/plain; charset=utf-8`); mutually exclusive |
| `contentType` / `headers` | — | Override `Content-Type` or add string response headers |
| `delay` | `0` | Delay in ms before responding (or auto-releasing a `hold`) |
| `abort` | — | Fail with CDP `Network.ErrorReason` (e.g. `'Failed'`, `'ConnectionRefused'`) |
| `times` | unlimited | Auto-remove rule after `n` matches (must be ≥1) |
| `passthrough` | `false` | Let matching requests reach network unchanged (exception to broader mock) |
| `patch` | — | Send to real backend and rewrite response: `{ status?, headers?, json?, body? }` (`patch.json` applies RFC 7396 merge patch to JSON objects) |
| `hold` | — | Park matching requests/responses under `name` until `release(name)` |

Contradictory options (`body` + `json`, `abort` with response fields, `times: 0`, `patch` with `passthrough: false`, `passthrough`/`patch` with response fields, `hold: ''`) fail immediately at run start.

### Holding a request

Use `hold` + `release(name)` to freeze transient UI states (like spinners), passing `{ settle: false }` on the triggering action:

```ts
await page.run([
  mock('/api/items', { method: 'POST', hold: 'save', json: { id: 99, title: 'held' } }),
  label('New todo').fill('X'),
  button('Add').click({ settle: false }),
  check.request('POST', '/api/items').count(1).state('started'),
  check(text('Added X')).not.visible(),
  release('save'),
  check.request('POST', '/api/items').status(200),
  check(text('Added X')).visible(),
]);
```

Without `passthrough`, the request stays unsent until `release(name)`; with `passthrough: true` or `patch`, the real response is held. `release(name)` waits for at least one held item (`{ released: n }`).

### Removing mocks

`unmock(url)` removes rules registered with that exact string or `RegExp` source; `unmock()` clears all context rules (`{ removed: n }`).

### Mocks across the stack

Mocks sit ahead of Playwright `page.route` and [`--static`](/e2e/static) files, and apply only to requests sent **after** the `mock` step. For a pre-booted [profile](/e2e/profiles) page, either open it on an idle route (`{ as: 'user', route: '/settings' }`), register the `mock`, then `route('/')` to trigger a refetch—or boot a fresh page (`pyro.page({ initScripts })`) and register the `mock` before `goto(...)`.
