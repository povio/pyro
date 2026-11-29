# Pyro CDP domain

`Pyro.*` is a browser-level CDP domain that Pyro adds to the standard protocol. It manages **prepared pages**: pages booted ahead of a test in their own browser context, so a test takes a page that has already loaded the app instead of waiting for it. In fork mode it also manages **shared profiles** that every client of one server can use.

The SDK ([`pyro.profile()`, `pyro.page()`, `pyro.adopt()`](/reference/sdk)) and the Playwright drop-in ([boot pools](/playwright/boot-pools)) call these commands for you. Use them directly from Puppeteer, raw CDP or another client. For the concepts, see [Profiles and pre-booted pages](/guide/profiles) and [Connections and fork mode](/guide/fork-mode).

The per-page driver commands `Pyro.run`, `Pyro.idle` and the rest of the `Pyro.*` domain are documented in [Pyro.run wire format](/reference/pyro-run).

## Calling convention

- Send these commands on the **browser session**: no `sessionId`, or a session from `Target.attachToBrowserTarget`. Nothing here is page-scoped.
- They are per connection. Without `--fork`, each CDP connection has its own profiles and pools. With [`--fork`](/reference/serve#fork), profiles live in the server's template process and every connection that opens later shares them.
- Errors use the standard CDP error object. Bad parameters return `-32602` (invalid params). Fork-registry failures return `-32000` (server error). An unknown `Pyro.*` method returns `-32601` `'Pyro.x' wasn't found`.

```json
{ "id": 1, "method": "Pyro.capabilities" }
{ "id": 1, "result": { "fork": false, "sharedProfiles": false } }
```

## Methods at a glance

| Method | Needs | Purpose |
| --- | --- | --- |
| [`capabilities`](#capabilities) | — | Is this server in fork mode? Are profiles shared? |
| [`registerPreparedPage`](#registerpreparedpage) | — (`name`, `setup`, `base` need `--fork`) | Declare a profile: start booting its pages. |
| [`acquirePreparedPage`](#acquirepreparedpage) | a profile with a waiting page | Take a booted page as a new target. |
| [`preparedPages`](#preparedpages) | — | List the pages waiting on this connection. |
| [`unregisterPreparedPage`](#unregisterpreparedpage) | — (`name` needs `--fork`) | Retire a profile or release a named one. |
| [`adoptPreparedPage`](#adoptpreparedpage) | `--fork` | Hold a profile another client registered by name. |
| [`preparedProfiles`](#preparedprofiles) | — (empty without `--fork`) | List named profiles, their holders and their state. |
| [`preparedProfileStatus`](#preparedprofilestatus) (newer than 0.0.33) | — | How far a profile is: booting, ready, or failed and why. |

Profiles come from two places:

- [`serve --prepare <URL>`](/reference/serve#prepare) (repeatable): one profile per URL, in order, so the first `--prepare` is `profileId` 0. Each keeps one page booted (`pool: 1`). [`--prepare-refill`](/reference/serve#prepare-refill) sets when the replacement boots.
- `Pyro.registerPreparedPage` at run time. Ids continue after the `--prepare` ones.

## The profile object

`registerPreparedPage` takes a profile, and `adoptPreparedPage` returns one. Its fields:

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `url` | string | required | Absolute URL each page navigates to. Not absolute: `-32602 url is not an absolute URL`. |
| `initScripts` | string[] | `[]` | Scripts run before the document's own scripts in every page of the profile's context, popups included. They replace the `Page.addScriptToEvaluateOnNewDocument` calls a test would otherwise make after the page exists. |
| `viewport` | `{width, height}` (integers) | server default (1920x1080) | Viewport set before the navigation. |
| `pool` | integer 1–8 | `1` | Pages kept booted per profile. Each acquisition starts booting the next one. Outside 1–8: `-32602 pool must be between 1 and 8`. Ignored in fork mode, where the template keeps exactly one page per profile. The SDK sends `2` by default. |
| `refillAfterClose` | boolean | `false` | Boot the replacement only once the acquired page's browser context closes, not as soon as the thread is quiet. You get at most `pool` booted apps instead of `pool` + 1, but the next test waits for the boot when tests run back to back. The per-request form of `--prepare-refill after-close`. Ignored in fork mode. |
| `setup` | object[] | `[]` | [`Pyro.run` steps](/reference/pyro-run) run once on the booted page before any test gets it. **`--fork` only**: the template runs them, and every connection forked afterwards starts from the state they leave. The steps must finish within 60 s. The call returns before they run, with `state: "booting"`: poll [`preparedProfileStatus`](#preparedprofilestatus) for the outcome. A failing step makes the profile `failed` with the error `setup step <i> (<step>): <reason>`, and the server prints `pyro: template: profile <id>: setup step <i> (<step>): <reason>` on its stderr. See [Failed profiles](#failed-profiles). Releases up to 0.0.33 only print the failure on stderr (`pyro: template: setup of profile <id>: step <i> ...`) and still offer the profile. |
| `base` | integer (profile id) | — | Start from another profile's page instead of booting `url`. The template forks that profile's snapshot and runs only this profile's `setup` on it. **`--fork` only.** Pages of a derived profile are never booted from `url`. |
| `name` | string | — | Register as a shared, named profile. **`--fork` only.** Empty: `-32602 name must not be empty`. See [Shared profiles](#shared-profiles). |
| `userAgent` | string | Pyro's own | The `User-Agent` of every request of the profile's pages (the document, subresources, `fetch` and XHR, what layout, screenshots and PDFs load, the `setup` steps' requests) and their `navigator.userAgent`. Empty or not a header value: `-32602 userAgent must be a non-empty header value`. Newer than 0.0.33. |
| `proxyServer` | string | the server's `--proxy` | HTTP proxy of the profile's pages, as `Target.createBrowserContext` takes it: `http://[user:pass@]host:port`, or `direct://` for none. A value that does not parse: `-32602 proxyServer: <reason>`. Newer than 0.0.33. |
| `proxyBypassList` | string | — | Hosts that skip `proxyServer`, in Chrome's `--proxy-bypass-list` syntax. Without `proxyServer`: `-32602 proxyBypassList needs proxyServer`. Newer than 0.0.33. |

Without `--fork`, `setup` or `base` returns `-32602 setup and base need serve --fork`, and `name` returns `-32602 profile names need serve --fork`.

A profile with a `base` has its base's `userAgent` and proxy. `userAgent`, `proxyServer` and `proxyBypassList` are part of the definition that shared names compare.

## capabilities

Reports what the server supports. The SDK calls it once after connecting. An older server without the domain answers with a CDP error, which the SDK treats as "no fork mode".

**Params:** none.

**Result:**

| Field | Type | Description |
| --- | --- | --- |
| `fork` | boolean | The server runs with [`--fork`](/reference/serve#fork): open one connection per test. |
| `sharedProfiles` | boolean | Profiles can have names every client of the server can adopt. Currently equal to `fork`. |

## registerPreparedPage

Declares a profile and starts booting its pages.

- **Without `--fork`:** the profile belongs to this connection. Its `pool` pages start booting on the connection's browser thread right away.
- **With `--fork`:** a template process of the profile's own boots it once (`pool` and `refillAfterClose` are ignored). Connections opened to `?profile=<id>` **after** the call start with its page already booted and share its memory copy-on-write. The registering connection is a fork made earlier, so it does not get the page itself: open a new connection (see [Connecting to a profile's fork](#connecting-to-a-profile-s-fork)). Registering a definition identical to an active profile returns that profile's id; nothing boots again.

**Params:** the [profile object](#the-profile-object).

**Result:** `{ "profileId": number }`. In fork mode (newer than 0.0.33) also `"state"`: `"booting"`, `"ready"` or `"failed"`, and `"error"` when it failed. See [`preparedProfileStatus`](#preparedprofilestatus).

**Errors:** the invalid-params cases in the profile table. In fork mode the registry can also return:

- `profile <name> is registered with a different definition (release it first)`
- `no profile <id> to start from` (`base` is not an active profile)
- `cannot boot a page at <url>` (up to 0.0.49; newer servers report it as the profile's `failed` state)
- `the connection's lease has ended`

```json
{ "id": 2, "method": "Pyro.registerPreparedPage",
  "params": { "url": "http://localhost:5173/app",
              "initScripts": ["localStorage.setItem('token', 'abc')"],
              "viewport": { "width": 1280, "height": 800 },
              "pool": 2 } }
{ "id": 2, "result": { "profileId": 0 } }
```

## acquirePreparedPage

Takes one waiting page and makes it a real target in its own browser context. The page is announced like a new target: `Target.targetCreated` when discovery is on, and `Target.attachedToTarget` under auto-attach. Playwright therefore sees it as a new page of its default context. The profile's next page starts booting once the thread is quiet.

**Params:**

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `profileId` | integer | any | Take a page of this profile. |
| `url` | string | any | Take a page whose profile `url` equals this, exactly. |
| `attach` | boolean | `false` | Attach a flat session in the same call, as `Target.attachToTarget {flatten: true}` would. Ignored when browser-level auto-attach is on, because auto-attach already attaches the page. |

With both filters empty, any waiting page matches. A loaded page is preferred. Otherwise you get the one that has been booting longest.

**Result:**

| Field | Type | Description |
| --- | --- | --- |
| `targetId` | string | The page target. |
| `browserContextId` | string | Its browser context. Each prepared page has its own context, seeded with [`--local-storage`](/reference/serve#local-storage). |
| `sessionId` | string \| null | The session, with `attach: true` or under auto-attach. Otherwise `null`. |
| `url` | string | The profile's URL. |
| `ready` | boolean | `true`: the page has loaded. `false`: the page is still navigating to `url`. Wait for that navigation, for example with a `loaded` step (the SDK prepends one). |

**Errors:**

- No page matches: `-32602 No prepared page for that url: register one with Pyro.registerPreparedPage or serve --prepare`. The SDK catches this code and opens a fresh page instead.
- `profileId` names a [failed profile](#failed-profiles): `-32000 profile <id>: <error>`, with `data: { "setupError": "<error>" }`. It is a server error, not the `-32602` above, so that a client does not boot a fresh page in its place.
- The connection already has 256 targets: `-32000 Too many targets`.

```json
{ "id": 3, "method": "Pyro.acquirePreparedPage", "params": { "profileId": 0, "attach": true } }
{ "id": 3, "result": { "targetId": "…03", "browserContextId": "…01", "sessionId": "…02",
                       "url": "http://localhost:5173/app", "ready": true } }
```

## preparedPages

Lists the pages waiting on this connection, booted or still booting. Acquired pages are not listed. A call to this method does not count as client activity. Replacements boot once the connection has no open page or has gone 15 ms without commands, so polling this method does not hold them back.

**Params:** none.

**Result:** `{ "pages": [{ "profileId": number, "url": string, "ready": boolean }] }`

`ready` is `true` once the page has loaded. The SDK's `pyro.warm(name)` polls this until the profile's pool is ready.

## unregisterPreparedPage

Retires a profile, or, in fork mode, releases this connection's hold on a named profile.

**Params:** exactly one of these:

| Field | Type | Description |
| --- | --- | --- |
| `profileId` | integer | Retire this profile. Its waiting pages close. Pages already acquired stay valid until their owner closes them. In fork mode, this retires an unnamed profile in the template. |
| `name` | string | **`--fork` only.** Drop this connection's hold on the named profile. The profile is retired once no connection holds it and no other profile derives from it. |

**Result:**

- With `profileId`: `{ "removed": boolean }`. `false` means the profile was already retired.
- With `name`: `{ "removed": boolean, "retired": boolean }`. `removed` means this connection held the name. `retired` means the profile went with it.

**Errors:**

- `-32602 profileId or name is required`
- `Unknown prepared profile` (id out of range): `-32602`, or `-32000` in fork mode
- `Prepared profile still has dependent profiles` (another active profile uses it as `base`): `-32602`, or `-32000` in fork mode
- `-32602 profile names need serve --fork` (`name` without fork mode)

## adoptPreparedPage

**`--fork` only.** Holds the profile another client registered as `name`, so this connection can fork pages from it (and derive from it) without registering it again. The hold ends with `unregisterPreparedPage {name}` or when the connection closes.

**Params:** `{ "name": string }` (required)

**Result:**

| Field | Type | Description |
| --- | --- | --- |
| `profileId` | integer | The profile's id in the template. |
| `url` | string | |
| `initScripts` | string[] | |
| `viewport` | `{width, height}` \| null | |
| `setup` | object[] | The profile's setup steps. |
| `base` | integer \| null | The profile it derives from. |
| `userAgent`, `proxyServer`, `proxyBypassList` | string \| null | As registered. Newer than 0.0.33. |
| `state` | string | `"booting"` or `"ready"`. Newer than 0.0.33. |

**Errors:**

- `-32602 adopting a profile needs serve --fork`
- `-32602 name is required`
- `-32000 no profile <name>`
- `-32000 profile <name>: <error>`, with `data: { "setupError": "<error>" }`: the profile's setup failed. The connection does not hold it.

## preparedProfiles

Lists the named (shared) profiles the fork template keeps. Without `--fork`, it returns an empty list.

**Params:** none.

**Result:** `{ "profiles": [{ "name": string, "profileId": number, "holders": number, "url": string, "base"?: number, "state": string, "error"?: string }] }`

`holders` is the number of connections that hold the name. `state` and `error` are as in [`preparedProfileStatus`](#preparedprofilestatus) (newer than 0.0.33).

## preparedProfileStatus

Newer than 0.0.33. Says how far a profile is. In fork mode a profile's page boots and its `setup` runs in the template after `registerPreparedPage` has returned; poll this to learn the outcome. The SDK's `pyro.profile()` does.

**Params:** `{ "profileId": number }` (required)

**Result:**

| Field | Type | Description |
| --- | --- | --- |
| `state` | string | `"booting"`: its page is loading, or its setup has not finished. `"ready"`: loaded and set up; connections start from it. `"failed"`: see below. |
| `error` | string | With `"failed"` only: why. |

Without `--fork` a profile has no setup, so the answer is `ready` (or `failed`), never `booting`; whether its pages have loaded is in [`preparedPages`](#preparedpages).

**Errors:** an id that is not an active profile is an error (without `--fork`: `-32602 Unknown prepared profile`).

```json
{ "id": 4, "method": "Pyro.preparedProfileStatus", "params": { "profileId": 2 } }
{ "id": 4, "result": { "state": "failed",
                       "error": "setup step 2 (Click {\"role\":\"button\",\"name\":\"Sign in\"}): timed out after 5000 ms: ..." } }
```

### Failed profiles

A fork-mode profile fails when:

- a `setup` step fails: `setup step <i> (<step>): <reason>`, where `<i>` is the step's index in `setup` and the rest is [`Pyro.run`'s error](/reference/pyro-run#errors) for it;
- its page does not load within 30 s: `setup: the page did not load within 30 s (<url>: <why>)`;
- the profile it starts from (`base`) failed: `base profile <base> failed: <that profile's error>`.

No page of a failed profile is handed out: `acquirePreparedPage` and `adoptPreparedPage` fail with its error, and profiles derived from it fail with it. It stays registered until it is retired. Registering the same definition again boots it and runs the setup again; under a name, the name and its holders move to the new attempt.

## Shared profiles

With [`--fork`](/reference/serve#fork), several clients can share one server, for example test workers in separate processes ([One server, many workers](/e2e/shared-server)):

1. A client calls `registerPreparedPage { name: "admin", url, … }`. The template boots the profile, and the client holds the name.
2. Registering the **same definition** under the same name finds the profile already booted and adds a holder. A **different definition** (another `userAgent` or proxy included) is refused while another client holds the name. With no holders left, the name moves to the new definition.
3. Another client calls `adoptPreparedPage { name: "admin" }` to hold it without knowing the definition.
4. `unregisterPreparedPage { name }` releases a hold. A connection's holds also end when it closes. A profile is retired once nobody holds it and no other profile is derived from it.

## Connecting to a profile's fork

In fork mode, each WebSocket connection is a `fork()` of a template process that already booted a profile's page. Add `?profile=<id>` to the WebSocket URL to get a fork of that profile's snapshot:

```text
ws://127.0.0.1:9222/?profile=3
```

Every profile registered at run time lives in a template process of its own (newer than 0.0.49; up to then only derived profiles, `base`, did, and a connection without `?profile` had the page of every other profile). On the new connection, `acquirePreparedPage {profileId: 3, attach: true}` returns the booted page at once. The SDK opens one such connection per `pyro.page({ as })`. A connection without `?profile` is a fork of the first template: it has the `--prepare` pages, and asking it for another profile's page fails with `-32602 No prepared page of profile <id> on this connection: connect to ?profile=<id> for a fork of its snapshot`.

## Example: raw CDP

```ts
// bun run prepared.ts  (with `pyro serve` running on 9222)
const ws = new WebSocket('ws://127.0.0.1:9222/');
await new Promise((r) => (ws.onopen = r));
let next = 0;
const waiting = new Map<number, (m: any) => void>();
ws.onmessage = (e) => {
  const m = JSON.parse(e.data);
  waiting.get(m.id)?.(m);
};
const send = (method: string, params = {}, sessionId?: string) =>
  new Promise<any>((resolve) => {
    const id = ++next;
    waiting.set(id, resolve);
    ws.send(JSON.stringify({ id, method, params, sessionId }));
  });

const { result: { profileId } } = await send('Pyro.registerPreparedPage', {
  url: 'https://example.com/',
});
// Wait until it has booted (optional: acquire returns ready: false otherwise).
while (!(await send('Pyro.preparedPages')).result.pages.some((p: any) => p.ready)) {
  await Bun.sleep(10);
}
const { result: page } = await send('Pyro.acquirePreparedPage', { profileId, attach: true });
const title = await send('Runtime.evaluate', { expression: 'document.title', returnByValue: true }, page.sessionId);
console.log(title.result.result.value); // "Example Domain"
ws.close();
```
