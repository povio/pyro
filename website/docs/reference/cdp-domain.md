# Pyro CDP domain

Browser-level `Pyro.*` CDP commands manage **prepared pages** (pre-booted pages in isolated contexts) and, with [`--fork`](/reference/serve#fork), **shared profiles**. Page-level commands (`Pyro.run`, etc.) are in [Pyro.run wire format](/reference/pyro-run).

Send these without a `sessionId` (or on `Target.attachToBrowserTarget`). Errors return `-32602` (invalid params), `-32000` (fork/registry failure), or `-32601` (unknown method).

```json
{ "id": 1, "method": "Pyro.capabilities" }
{ "id": 1, "result": { "fork": false, "sharedProfiles": false } }
```

## Methods at a glance

| Method | Requires | Purpose |
| --- | --- | --- |
| [`Pyro.capabilities`](#capabilities) | — | Report `fork` and `sharedProfiles` support |
| [`Pyro.registerPreparedPage`](#registerpreparedpage) | `--fork` for `name`/`setup`/`base` | Register a profile and start booting |
| [`Pyro.acquirePreparedPage`](#acquirepreparedpage) | Waiting page | Claim a booted page as a target |
| [`Pyro.preparedPages`](#preparedpages) | — | List waiting pages on this connection |
| [`Pyro.unregisterPreparedPage`](#unregisterpreparedpage) | `--fork` for `name` | Retire a profile or release a named hold |
| [`Pyro.adoptPreparedPage`](#adoptpreparedpage) | `--fork` | Hold a named profile registered by another client |
| [`Pyro.preparedProfiles`](#preparedprofiles) | — | List named shared profiles, holders, and state |
| [`Pyro.preparedProfileStatus`](#preparedprofilestatus) | — (>0.0.33) | Poll `booting`, `ready`, or `failed` state |

[`serve --prepare <URL>`](/reference/serve#prepare) assigns `profileId` `0..N-1` (`pool: 1`); `registerPreparedPage` IDs follow after them.

## The profile object {#the-profile-object}

| Field | Type | Default | Description / validation |
| --- | --- | --- | --- |
| `url` | `string` | required | Absolute URL (`-32602 url is not an absolute URL`). |
| `initScripts` | `string[]` | `[]` | Scripts run before document scripts in all pages/popups of the context. |
| `viewport` | `{ width, height }` | `1920×1080` | Set before navigation. |
| `pool` | `1..8` | `1` (SDK sends `2`) | Pre-booted pages per connection (`-32602 pool must be between 1 and 8`; ignored in `--fork`). |
| `refillAfterClose` | `boolean` | `false` | Refill only after acquired context closes (per-profile `--prepare-refill after-close`; ignored in `--fork`). |
| `setup` | `object[]` | `[]` | `--fork` only: [`Pyro.run` steps](/reference/pyro-run) run once in template (60 s limit; ≤0.0.33 ignored failure). |
| `base` | `integer` | — | `--fork` only: fork from another `profileId`'s snapshot (inherits its `userAgent`/proxy). |
| `name` | `string` | — | `--fork` only: shared name (`-32602 name must not be empty`). |
| `userAgent` | `string` | Pyro's UA | (>0.0.33) Context `User-Agent` header and `navigator.userAgent` (must be non-empty header value). |
| `proxyServer` | `string` | server `--proxy` | (>0.0.33) `http://[user:pass@]host:port` or `direct://`. |
| `proxyBypassList` | `string` | — | (>0.0.33) Chrome `--proxy-bypass-list` syntax (requires `proxyServer`). |

Without `--fork`, `setup`/`base` return `-32602 setup and base need serve --fork` and `name` returns `-32602 profile names need serve --fork`.

## Methods

### `Pyro.capabilities` {#capabilities}

Returns `{ fork: boolean, sharedProfiles: boolean }` (older servers without the domain return a CDP error).

### `Pyro.registerPreparedPage` {#registerpreparedpage}

- **Non-fork:** Connection-local; starts booting `pool` pages immediately.
- **Fork:** Boots once in a dedicated template process (`pool` and `refillAfterClose` ignored). Identical definitions return the existing `profileId`. Connect to `?profile=<id>` afterward to fork from it.
- **Result:** `{ profileId }` (plus `state: "booting"|"ready"|"failed"` and `error?` in `--fork` >0.0.33).
- **Fork errors:** `profile <name> is registered with a different definition (release it first)`, `no profile <id> to start from`, `the connection's lease has ended` (and `cannot boot a page at <url>` ≤0.0.49).

### `Pyro.acquirePreparedPage` {#acquirepreparedpage}

Claims a waiting page and emits `Target.targetCreated` / `Target.attachedToTarget` (preferring `ready: true`, else longest-booting).

- **Params:** `{ profileId?, url?, attach? (default false; ignored if auto-attach is on) }`.
- **Result:** `{ targetId, browserContextId, sessionId: string | null, url, ready: boolean }` (if `ready: false`, wait with a `loaded` step).
- **Errors:** `-32602 No prepared page for that url...` (none available), `-32000 profile <id>: <error>` with `data: { setupError }` (failed profile), `-32000 Too many targets` (256-target cap).

### `Pyro.preparedPages` {#preparedpages}

Returns `{ pages: [{ profileId, url, ready }] }` for waiting pages on this connection (polling does not reset the 15 ms idle refill timer).

### `Pyro.unregisterPreparedPage` {#unregisterpreparedpage}

Params: `{ profileId }` or (`--fork` only) `{ name }`. Retires an unnamed profile (`{ removed }`) or releases this connection's hold on a named profile (`{ removed, retired }`, retiring once no holders or `base` dependents remain). Errors: `-32602 profileId or name is required`, `Unknown prepared profile`, `Prepared profile still has dependent profiles`, `-32602 profile names need serve --fork`.

### `Pyro.adoptPreparedPage` {#adoptpreparedpage}

`--fork` only. Params: `{ name }`. Holds an existing shared profile and returns `{ profileId, url, initScripts, viewport, setup, base, userAgent, proxyServer, proxyBypassList, state }`. Errors: `-32602 adopting a profile needs serve --fork`, `-32602 name is required`, `-32000 no profile <name>`, or `-32000 profile <name>: <error>` (`data: { setupError }`).

### `Pyro.preparedProfiles` {#preparedprofiles}

Returns `{ profiles: [{ name, profileId, holders, url, base?, state, error? }] }` (empty without `--fork`).

### `Pyro.preparedProfileStatus` {#preparedprofilestatus}

> Newer than 0.0.33.

Params: `{ profileId }`. Returns `{ state: "booting" | "ready" | "failed", error? }`. Without `--fork`, never returns `"booting"`.

#### Failed profiles {#failed-profiles}

A fork profile enters `"failed"` when `setup` fails (`setup step <i> (<step>): <reason>`), initial load exceeds 30 s (`setup: the page did not load within 30 s (<url>: <why>)`), or its `base` failed (`base profile <base> failed: <error>`). Failed profiles reject `acquirePreparedPage` and `adoptPreparedPage`; re-registering retries.

## Shared profiles {#shared-profiles}

Under `--fork`, multiple clients share profiles by `name` ([guide](/e2e/shared-server)): registering the exact same definition adds a holder; differing definitions (including `userAgent`/proxy) are refused while held; `adoptPreparedPage` holds without knowing the definition; `unregisterPreparedPage { name }` or closing the connection releases the hold.

## Connecting to a profile's fork {#connecting-to-a-profile-s-fork}

In `--fork` mode (>0.0.49), every runtime profile runs in its own template. Connect to `ws://127.0.0.1:9222/?profile=<id>` and call `Pyro.acquirePreparedPage { profileId, attach: true }`. Connections without `?profile` only contain `--prepare` pages and fail other IDs with `-32602 No prepared page of profile <id> on this connection: connect to ?profile=<id> for a fork of its snapshot`.

## Example: raw CDP

```ts
const ws = new WebSocket('ws://127.0.0.1:9222/');
await new Promise((r) => (ws.onopen = r));
let next = 0;
const waiting = new Map<number, (m: any) => void>();
ws.onmessage = (e) => { const m = JSON.parse(e.data); waiting.get(m.id)?.(m); };
const send = (method: string, params = {}, sessionId?: string) =>
  new Promise<any>((r) => { const id = ++next; waiting.set(id, r); ws.send(JSON.stringify({ id, method, params, sessionId })); });

const { result: { profileId } } = await send('Pyro.registerPreparedPage', { url: 'https://example.com/' });
while (!(await send('Pyro.preparedPages')).result.pages.some((p: any) => p.ready)) await Bun.sleep(10);
const { result: page } = await send('Pyro.acquirePreparedPage', { profileId, attach: true });
const title = await send('Runtime.evaluate', { expression: 'document.title', returnByValue: true }, page.sessionId);
ws.close();
```
