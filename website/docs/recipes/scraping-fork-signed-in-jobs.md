# Fork-mode signed-in jobs

Boot and sign in once per identity on `pyro serve --fork`, then spawn signed-in job pages in a few milliseconds using the native SDK (`@povio/pyro`).

Available on macOS Apple silicon and Linux x64/arm64 (not Intel Macs).

## State files vs fork profiles

| | State files ([identity pool](/recipes/scraping-identity-pool)) | Fork profiles (this recipe) |
| --- | --- | --- |
| Cost per job | New context + page load + app boot | Fork of booted page (~5 ms) |
| Survives restart | Yes (stored on disk) | No; re-register profiles on start |
| State preserved | Cookies + `localStorage` | Cookies, all storage, IndexedDB, live JS |
| Sessions per account | One per file | One per profile, shared across forks |
| Per-identity proxy | Context `proxy` option | Profile `proxyServer` (≤0.0.33: one fork server per `--proxy`) |
| Per-identity UA | Context option (sent at sign-in too) | Profile `userAgent` (≤0.0.33: set per fork via CDP) |
| API / Platforms | Playwright or native SDK / All | Native SDK only / macOS Apple silicon, Linux x64/arm64 |

## Fork job runner (`fork-jobs.ts`)

```ts
// fork-jobs.ts: PASSWORD_ALICE=... PASSWORD_BOB=... bun fork-jobs.ts
import { Pyro, RunError, button, css, evaluate, goto, label, waitForUrl, type Page } from '@povio/pyro';

const BASE = process.env.BASE ?? 'http://127.0.0.1:4601';
const IDENTITIES: Record<string, { userAgent: string }> = {
  alice: { userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Safari/537.36' },
  bob: { userAgent: 'MyCrawler/1.0 (+https://example.com/bot)' },
};

const pyro = await Pyro.launch({ args: ['--fork', '--cdp-max-connections', '32'] });

async function signIn(name: string) {
  const password = process.env[`PASSWORD_${name.toUpperCase()}`];
  if (!password) throw new Error(`set PASSWORD_${name.toUpperCase()}`);
  await pyro.releaseProfile(name);
  await pyro.profile(name, {
    url: `${BASE}/login`,
    setup: [
      label('User').fill(name),
      label('Password').fill(password),
      button('Sign in').click(),
      waitForUrl('/account'),
      css('.order').first().read('firstOrder'),
    ],
  });
  await pyro.warm(name, 10_000);
}

async function pageAs(name: string): Promise<Page> {
  const page = await pyro.page({ as: name });
  await page.send('Emulation.setUserAgentOverride', { userAgent: IDENTITIES[name].userAgent });
  return page;
}

const signingIn = new Map<string, Promise<void>>();
async function job(name: string, url: string) {
  for (let attempt = 0; ; attempt++) {
    await using page = await pageAs(name);
    try {
      const r = await page.run(
        [
          goto(url),
          waitForUrl('/account', { timeout: 300 }), // fails at step 1 if redirected to /login
          css('.order').first().read('first'),
          evaluate(`fetch('/whoami').then((r) => r.json())`, 'seen'),
        ],
        { timeout: 2_000 },
      );
      return { name, first: r.values.first, ua: (r.values.seen as { ua: string }).ua.slice(0, 24), ms: Math.round(r.ms) };
    } catch (e) {
      if (!(e instanceof RunError) || e.step !== 1 || attempt > 0) throw e;
      if (!signingIn.has(name)) signingIn.set(name, signIn(name).finally(() => signingIn.delete(name)));
      await signingIn.get(name);
    }
  }
}

try {
  await Promise.all(Object.keys(IDENTITIES).map(signIn));
  const names = Object.keys(IDENTITIES);
  console.table(await Promise.all(Array.from({ length: 8 }, (_, i) => job(names[i % names.length], `${BASE}/account`))));
} finally {
  pyro.close();
}
```

## How the parts work

- **Setup errors:** Failing `setup` steps reject `pyro.profile()` with `ProfileSetupError` and withhold the profile. (In releases up to 0.0.33, failures only log to stderr and the profile remains usable in its partial state.)
- **Re-sign-in & multi-process adoption:** `releaseProfile(name)` retires the snapshot once all clients release it. If separate worker processes adopted the profile via `Pyro.connect(pyro.wsEndpoint)`, register the refreshed session under a new name (e.g., `alice-2`).
- **User agent & proxies:** Newer than 0.0.33, pass `userAgent` and `proxyServer` (`http://user:pass@host:port`) directly to `pyro.profile()` so both `setup` and forks use them ([Proxy and user agent per identity](/scraping/fork-profiles#proxy-and-user-agent-per-identity)). On 0.0.33 and earlier, launch one fork server per `--proxy` (`Pyro.launch({ args: ['--fork', '--proxy', '...'] })`) and apply UA per fork via `Emulation.setUserAgentOverride`.
- **Server operations:** Set `--cdp-max-connections` (default `16`) to match peak concurrent jobs. Refresh profiles on a timer shorter than session TTL, and re-register profiles if the service restarts (see [Running as a service](/scraping/service)).

## Next

- [Profiles booted once (fork)](/scraping/fork-profiles) — multi-worker architecture and memory model.
- [A pool of signed-in identities](/recipes/scraping-identity-pool) — disk-persisted sessions.
