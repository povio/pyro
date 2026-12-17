# Network, routes and HAR

Request interception, network events, HAR replay/recording, `APIRequestContext`, WebSockets, and `storageState` use Playwright's API; `page.route()` / `context.route()` intercept inside the browser via CDP `Fetch`.

```ts
await page.route('**/api/todos', (route) => route.fulfill({ status: 200, json: [] }));
await page.goto('/');
await expect(page.getByText('Nothing to do')).toBeVisible();
```

## Routes

`page.route(url, handler, { times })` and `context.route(...)` match globs (resolved against `baseURL`), RegExps, or `URL` predicates—newest route first, page before context. Each handler must call one of:

| Method | Options |
| --- | --- |
| `route.fulfill()` | `status`, `headers`, `contentType`, `body`, `json`, `path`, `response` |
| `route.continue()` | `url`, `method`, `headers`, `postData` (string, Buffer, or object) |
| `route.abort(code?)` | Optional error code (defaults to `failed`; see codes below) |
| `route.fallback()` | Same overrides as `continue()`; passes to next route or network |
| `route.fetch()` | `url`, `method`, `headers`, `postData`, `maxRedirects` → `APIResponse` |
| `route.request()` | Intercepted `Request` |

`route.abort()` error codes: `aborted`, `accessdenied`, `addressunreachable`, `blockedbyclient`, `blockedbyresponse`, `connectionaborted`, `connectionclosed`, `connectionfailed`, `connectionrefused`, `connectionreset`, `internetdisconnected`, `namenotresolved`, `timedout`, `failed`. `route.fulfill()` `body` accepts string or `Buffer`.

```ts
await page.route('**/api/user', async (route) => {
  const response = await route.fetch();
  await route.fulfill({ response, json: { ...(await response.json()), plan: 'pro' } });
});
```

::: warning `route.fetch()` runs in the test process
`route.fetch()` executes via `fetch` in Bun/Node, not in the browser, so it carries intercepted request headers but not browser-jar cookies.
:::

`unroute()` and `unrouteAll()` remove routes (`unrouteAll`'s `behavior` option is ignored). `--static` responses ([Serving a build](/e2e/static)) still pass through routes.

## Waiting and network events

```ts
const saved = page.waitForResponse((r) => r.url().endsWith('/api/todos') && r.status() === 201);
await page.getByRole('button', { name: 'Add' }).click();
await saved;
```

Start `waitForRequest` / `waitForResponse` (default timeout 30 s) before the action; because actions settle before returning, the response is usually already complete when `click()` resolves.

| Event | Target | Payload |
| --- | --- | --- |
| `request`, `requestfinished` | `page`, `context` | `Request` |
| `response` | `page`, `context` | `Response` |
| `requestfailed` | `page`, `context` | `Request` (`failure().errorText`) |
| `websocket` | `page` | `WebSocket` |

Network tracking starts on the first listener, wait, or recorder (in-flight requests aren't captured). `Request.frame()` is always the main frame, and `Request.timing()` fields are `-1`. `page.goto()` / `page.reload()` return the document `Response` (register a `request`/`response` listener to include `set-cookie`/`authorization` headers); `response.body()` is unavailable on redirects or route-fulfilled responses and is retained only briefly.

## API requests

`request` fixture, `page.request`, `context.request`, and `playwright.request.newContext()` return an `APIRequestContext` running `fetch` in the test process with its own cookie jar (cookies are **not** shared with the browser context).

- **`get`, `post`, `put`, `patch`, `delete`, `head`, `fetch`:** accept `params`, `headers`, `data`, `form`, `multipart`, `timeout` (30 s), `failOnStatusCode`, `ignoreHTTPSErrors`, and `maxRedirects` (`0` disables; others follow). `maxRetries` is ignored.
- **`newContext(opts)`:** accepts `baseURL`, `extraHTTPHeaders`, `storageState` (cookies), `timeout`, `failOnStatusCode`, `ignoreHTTPSErrors`, `userAgent`, and `httpCredentials` (`origin`, `send: 'always'`). `proxy` and client certs are unsupported.
- **`storageState({ path })`, `dispose()`:** saves cookies only.

## HAR replay and recording

```ts
await page.routeFromHAR('e2e/hars/catalog.har', { url: '**/api/**', notFound: 'fallback' });
// Record on context.close(): update: true, updateContent: 'attach' | 'embed' | 'omit', updateMode: 'minimal'
const ctx = await browser.newContext({ recordHar: { path: 'out/session.har', content: 'embed', urlFilter: '**/api/**' } });
```

Matches by method, URL, and (on ties) request body; `notFound` defaults to `'abort'`. Outputs HAR 1.2 JSON only (no `.zip` archives). `context.routeFromHAR` covers all context pages.

## WebSockets and `exposeFunction`

- **WebSockets**: `page.on('websocket', ws => ...)` supports `url()`, `isClosed()`, `waitForEvent()`, and `framesent`, `framereceived` (string or Buffer; empty frames omitted), `socketerror`, `close`. Open sockets don't block action settling. `routeWebSocket()` is not implemented.
- **`exposeFunction` / `exposeBinding`**: Available on `page` and `context` across navigations (JSON-serializable return, `frame` is main frame, duplicate registration throws).

## Headers, credentials, proxy, offline

| Feature | Support |
| --- | --- |
| `extraHTTPHeaders`, `setExtraHTTPHeaders()` | Supported on pages and `request`. |
| `userAgent`, `ignoreHTTPSErrors` | Supported on pages and `request`. |
| `offline`, `setOffline()` | Supported on browser contexts. |
| `httpCredentials` | Basic auth once on 401 (`origin` scoped); `request` supports `send: 'always'`. |
| `proxy` | HTTP only (`server`, `bypass`, `username`, `password`); SOCKS/HTTPS error. |
| `context.setHTTPCredentials()` | Not supported (deprecated). |

`request` bypasses context `proxy`; for a browser-wide proxy, pass `use: { pyro: { args: ['--proxy', ...] } }`.

## `storageState` and cookies

```ts
await context.storageState({ path: 'e2e/.auth/user.json' });
// playwright.config.ts: use: { storageState: 'e2e/.auth/user.json' }
```

- `storageState` (path relative to cwd, or object) seeds cookies and `localStorage` via a once-per-origin init script (leaves `__pyroStorageState` marker key in `localStorage`).
- `context.storageState({ path })` saves cookies and `localStorage` only for origins with open pages (`indexedDB` is omitted); creates missing parent dirs.
- Contexts with `storageState` or `addCookies` cookies bypass [booted pages](/playwright/boot-pools#when-goto-becomes-a-route-change).
- `addCookies` (requires `url` or `domain`), `cookies(urls?)`, and `clearCookies()` (ignores filter options and clears all) are supported.

## Next

- [Sign in once with a setup project](/recipes/playwright-setup-project-auth)
- [Behaviour differences](/playwright/differences#network)
- [Screenshots and snapshots](/playwright/snapshots)
