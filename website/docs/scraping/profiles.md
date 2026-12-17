# Stored profiles

Save a signed-in context's cookies and `localStorage` to JSON with `@povio/pyro/wright` (`context.storageState()`) so later runs start already signed in.

```ts
await context.storageState({ path: 'profiles/alice.json' });
// Later run:
const context = await browser.newContext({ storageState: 'profiles/alice.json' });
```

::: warning No persistent profile directory
All Pyro storage is in memory. There is no `--user-data-dir` or `launchPersistentContext`. For server-side pre-booted pages that keep full JS/IndexedDB state, see [Profiles booted once (fork)](/scraping/fork-profiles).
:::

## What a profile file holds

| Saved | Not saved |
| --- | --- |
| All cookies (including `httpOnly`) and `expires` (`-1` = session cookie) | `sessionStorage` |
| `localStorage` for origins of currently open pages | IndexedDB (`indexedDB: true` is ignored), HTTP cache, service workers, permissions |

- Open a page on each origin whose `localStorage` you need before calling `storageState()`.
- Apps storing sessions in `sessionStorage` or IndexedDB must re-authenticate per run or use [fork profiles](/scraping/fork-profiles).

## Directory layout

Keep credentials (`*.json`, mode `600`) separate from identity settings (`*.identity.json`) in a `chmod 700` directory:

```text
profiles/
  alice.json            # storageState JSON (mode 600)
  alice.identity.json   # { userAgent, viewport, extraHTTPHeaders, locale, timezoneId, proxy }
```

`browser.newContext()` accepts `userAgent`, `viewport`, `extraHTTPHeaders`, `locale`, `timezoneId`, and `proxy: { server, username, password, bypass }` directly (see [Proxies, user agents, headers](/scraping/identity)).

## A profile store

Load an existing state, verify the session, sign in and save atomically (`0o600`) on expiry, and close contexts after use:

```ts
import { chromium, type BrowserContext, type Page } from '@povio/pyro/wright';
import { existsSync } from 'node:fs';
import { mkdir, readFile, rename, writeFile } from 'node:fs/promises';

export async function saveProfile(context: BrowserContext, dir: string, name: string) {
  await mkdir(dir, { recursive: true, mode: 0o700 });
  const path = `${dir}/${name}.json`;
  await writeFile(`${path}.tmp`, JSON.stringify(await context.storageState(), null, 2), { mode: 0o600 });
  await rename(`${path}.tmp`, path);
}

export async function openProfile(
  browser: Awaited<ReturnType<typeof chromium.launch>>,
  dir: string,
  name: string,
  opts: { signIn: (page: Page) => Promise<void>; isSignedIn: (page: Page) => Promise<boolean> },
) {
  const identity = existsSync(`${dir}/${name}.identity.json`)
    ? JSON.parse(await readFile(`${dir}/${name}.identity.json`, 'utf8'))
    : {};
  const statePath = `${dir}/${name}.json`;

  if (existsSync(statePath)) {
    const context = await browser.newContext({ ...identity, storageState: statePath });
    const page = await context.newPage();
    if (await opts.isSignedIn(page)) return { context, page, reused: true };
    await context.close();
  }
  const context = await browser.newContext(identity);
  const page = await context.newPage();
  await opts.signIn(page);
  await saveProfile(context, dir, name);
  return { context, page, reused: false };
}
```

For sites with captchas or 2FA, sign in once via headed Playwright/Chrome and load the exported `storageState` JSON in Pyro.

## Expiry, refresh, and rotation

- **Fast cookie check**: `const r = await context.request.get(url, { maxRedirects: 0 })` checks cookie validity without booting a page (ignores `localStorage` tokens).
- **Pre-flight expiry check**: inspect `cookies[].expires` (`expires > 0 && expires < Date.now() / 1000 + marginSeconds`) before long runs.
- **Rolling sessions**: call `saveProfile()` while a target-origin page is still open (merge prior `origins` if navigating away), and never overwrite a valid file when mid-run sign-out occurs.
- **One active session & sticky proxy per identity**: run one job per identity at a time and rotate jobs across identities—not proxies under one identity ([Identity pool recipe](/recipes/scraping-identity-pool)).

## Running profiles in parallel

Contexts on the same connection share one thread (and one timezone if overridden over raw CDP, where conflicting zones throw `Cannot set timezone`). Open separate connections to parallelize CPU work ([Concurrency at scale](/scraping/concurrency)).

## Shared `localStorage`: `serve --local-storage` {#the-same-localstorage-for-every-context-serve-local-storage}

Seed identical `localStorage` entries into every new context across the server (non-string values are JSON-stringified; does not seed cookies):

```json
{ "https://app.example.com": { "token": "eyJhbGciOi...", "settings": { "theme": "dark" } } }
```

```sh
pyro serve --local-storage seed.json        # or: PYRO_LOCAL_STORAGE=seed.json pyro serve
# With launch(): chromium.launch({ args: ['--local-storage', 'seed.json'] })
```

## Security

- **Git & permissions**: add `profiles/*.json` (and identity files if they hold proxy passwords) to `.gitignore`; enforce `chmod 700 profiles` and `chmod 600 profiles/*.json`.
- **Encrypt at rest**: use `age`, `sops`, or `node:crypto` ([Moving profiles securely](/recipes/scraping-move-profiles-securely)) and pass the decrypted object directly to `newContext({ storageState })`.
- **Never log state contents**: log profile names only; revoke on the site if leaked; bind CDP to `127.0.0.1` ([Securing it](/scraping/service#securing-it)).
