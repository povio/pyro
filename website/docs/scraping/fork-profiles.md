# Profiles booted once (fork)

With `pyro serve --fork` (`PYRO_FORK=1`), the server boots a page and runs `setup` steps once in a template process, then gives every `pyro.page({ as })` call a copy-on-write forked process in ~20 ms.

```sh
pyro serve --fork
```

Requires `@povio/pyro` (native SDK) on macOS Apple silicon or Linux x64/arm64 (not supported on Intel macOS). See [Fork-mode signed-in jobs](/recipes/scraping-fork-signed-in-jobs) for a full multi-identity example.

## How fork mode works

1. `pyro.profile(name, def)` opens `url` in a template process and runs `setup` once.
2. Each `pyro.page({ as })` opens a CDP connection (`ws://host:port/?profile=<id>`) backed by a copy-on-write `fork()` of that template.
3. Closing the page exits the forked process and immediately returns memory to the OS.

## Sign in once, fork per job

```ts
import { Pyro, button, css, evaluate, goto, label, waitForUrl } from '@povio/pyro';

const BASE = 'http://127.0.0.1:4500';
const pyro = await Pyro.launch({ args: ['--fork'] });
try {
  await pyro.profile('alice', {
    url: `${BASE}/login`,
    setup: [
      label('User').fill('alice'),
      label('Password').fill(process.env.PASSWORD_ALICE ?? ''),
      button('Sign in').click(),
      waitForUrl('/account'),
      css('.order').first().read('ready'),
    ],
  });
  await pyro.warm('alice', 10_000); // optional: await template readiness

  await using page = await pyro.page({ as: 'alice' }); // starts on /account; pass `url` or `route` to navigate
  const r = await page.run([
    goto(`${BASE}/products?page=1`),
    evaluate(`[...document.querySelectorAll('.product .name')].map((e) => e.textContent)`, 'names'),
  ]);
  console.log(r.values.names);
} finally {
  pyro.close();
}
```

| Option | Description |
| --- | --- |
| `url` | Required absolute URL where the template boots. |
| `setup` | Steps run once in the template (`--fork` required). End with a `check()`/`read()` confirming sign-in. |
| `base` | Fork from another profile's snapshot before running this profile's `setup` (`--fork` required). |
| `localStorage` / `initScripts` | `localStorage` entries or scripts injected before document scripts run. |
| `viewport` | `{ width, height }` of the template page. |
| `pool` / `prepare` | Pre-booted pool size (`1–8`, default `2`) and `prepare: false` (non-fork mode only). |
| `userAgent` | `User-Agent` header and `navigator.userAgent` for `setup` and all forks (default `Mozilla/5.0 (compatible; pyro/<version>)`). |
| `proxyServer` / `proxyBypassList` | Per-profile HTTP proxy (`http://[user:pass@]host:port` or `direct://`) overriding `--proxy`, and bypass list (`proxyBypassList` requires `proxyServer`; loopback bypassed unless `<-loopback>`). |

::: warning Shared session across forks
Every fork of a profile sends the same session cookies. Register one profile per account to avoid concurrent-session limits or rotating-token conflicts.
:::

### Proxy and user agent per identity

```ts
await pyro.profile('alice', {
  url: 'https://example.com/login',
  userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Safari/537.36',
  proxyServer: 'http://user:pass@proxy-de.example.net:3128',
  proxyBypassList: '*.internal',
  setup: [/* ... */],
});
```

`base` profiles inherit their base's `userAgent` and proxy. On shared servers, registering an existing profile name with a mismatched `userAgent` or proxy is rejected.

### When `setup` fails

`pyro.profile()` rejects with `ProfileSetupError` (`e.profile`, 0-based `e.step` or `undefined` on base failure / 30 s load timeout, `e.message`). Failed profiles serve no pages (`page()`, `warm()`, `adopt()` throw the same error); re-registering re-runs `setup`.

## Base chains and refreshing sessions

Chain derived views off one sign-in with `base`, and release derived profiles first when refreshing expired sessions:

```ts
await pyro.profile('alice-products', { url: `${BASE}/login`, base: 'alice', setup: [goto(`${BASE}/products?page=3`)] });

// Refresh on expiry (or register under a new name like 'alice-2' if other clients still hold 'alice')
await pyro.releaseProfile('alice-products');
await pyro.releaseProfile('alice');
await pyro.profile('alice', { url: `${BASE}/login`, setup: signInSteps });
```

Check `RunError.step` on an immediate post-`goto` guard (e.g. `waitForUrl('/account', { timeout: 300 })`) to detect mid-run expiry.

## One server, many worker processes

Register profiles in a launcher, pass `pyro.wsEndpoint` (or connect to `pyro serve --fork --port 9222`), and let workers call `pyro.page({ as })` or `pyro.adopt(name)`:

```ts
// worker.ts
const pyro = await Pyro.connect(process.argv[2]);
await using page = await pyro.page({ as: 'alice' }); // adopts launcher's profile without booting
const r = await page.run([goto('http://127.0.0.1:4500/products?page=1'), css('h1').read('h')]);
```

Inspect active profiles and holder counts with `await pyro.cdp.send('Pyro.preparedProfiles')`. Without `--fork`, `pyro.profile()` keeps `pool` booted pages per connection (`setup` and `base` are refused; seed sessions via `localStorage` or `initScripts`).

## Fork profiles vs. stored profiles

| Aspect | Stored profiles (`storageState`) | Fork profiles (`--fork`) |
| --- | --- | --- |
| Persistence | JSON file (survives restarts) | Server memory (lost on restart) |
| Per-job startup | New context + full app boot | ~20 ms CoW fork, already booted |
| State kept | Cookies + `localStorage` | Cookies, all storage, IndexedDB, live JS state |
| Platforms / API | All / Playwright or SDK | Apple silicon & Linux / native SDK |

## Limits and tuning

- `--cdp-max-connections` (default `16`): caps concurrent forked pages; raise to match peak concurrency.
- `PYRO_FORK_SPARES` (default `2`): pre-forked spares kept ready per template.
- `JSC_useDFGJIT=true`: re-enables JSC DFG/FTL JIT tiers (disabled by default in forks for short jobs).
